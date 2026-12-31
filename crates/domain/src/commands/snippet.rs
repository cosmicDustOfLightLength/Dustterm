//! User snippets: definition, variables and limits.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

use crate::connections::RemoteShellDialect;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetScope {
    #[default]
    Any,
    Local,
    Ssh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetCatalogOrigin {
    User,
    Builtin,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetPreferenceKey {
    pub origin: SnippetCatalogOrigin,
    pub snippet_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetUsageAction {
    Insert,
    Run,
    CopyRendered,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetPreference {
    pub key: SnippetPreferenceKey,
    pub favorite: bool,
    pub use_count: u64,
    pub last_action: Option<SnippetUsageAction>,
    pub last_used_at_unix_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetUsageRecordRequest {
    pub receipt_id: String,
    pub key: SnippetPreferenceKey,
    pub action: SnippetUsageAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetUsageReceipt {
    pub receipt_id: String,
    pub key: SnippetPreferenceKey,
    pub action: SnippetUsageAction,
    pub occurred_at_unix_ms: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetUsageClearResult {
    pub receipts_removed: u64,
    pub preferences_reset: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetRisk {
    Inspect,
    Change,
    Destructive,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetDefaultAction {
    Insert,
    Run,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetContextBindingKind {
    Global,
    Workspace,
    Host,
    HostGroup,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetContextBinding {
    pub kind: SnippetContextBindingKind,
    pub target_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetVariableKind {
    Text,
    Path,
    Port,
    Integer,
    Host,
    Url,
    Service,
    Container,
    Enum,
    Secret,
    Raw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetVariableRenderStrategy {
    ShellArg,
    ValidatedRaw,
    Literal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetVariable {
    pub name: String,
    pub label: String,
    pub description: String,
    pub kind: SnippetVariableKind,
    pub required: bool,
    pub default_value: Option<String>,
    pub suggestions: Vec<String>,
    pub validation: Option<String>,
    pub render_strategy: SnippetVariableRenderStrategy,
    pub sensitive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetDefinition {
    pub id: String,
    pub title: String,
    pub command: String,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub sort_order: i64,
    pub scope: SnippetScope,
    pub category: Option<String>,
    pub risk: SnippetRisk,
    pub default_action: SnippetDefaultAction,
    pub variables: Vec<SnippetVariable>,
    pub context_bindings: Vec<SnippetContextBinding>,
    pub derived_from: Option<String>,
}

impl SnippetDefinition {
    pub fn validate(&self) -> Result<(), SnippetValidationError> {
        if self.title.trim().is_empty() {
            return Err(SnippetValidationError::EmptyTitle);
        }
        if self.title.chars().count() > 80 {
            return Err(SnippetValidationError::TitleTooLong);
        }
        if self.command.trim().is_empty() {
            return Err(SnippetValidationError::EmptyCommand);
        }
        if self.command.chars().count() > 8_000 {
            return Err(SnippetValidationError::CommandTooLong);
        }
        if self.tags.len() > 12 || self.tags.iter().any(|tag| tag.chars().count() > 32) {
            return Err(SnippetValidationError::InvalidTags);
        }
        if self.variables.len() > 32 {
            return Err(SnippetValidationError::TooManyVariables);
        }
        let mut names = HashSet::with_capacity(self.variables.len());
        for variable in &self.variables {
            if !valid_variable_name(&variable.name) || variable.label.trim().is_empty() {
                return Err(SnippetValidationError::InvalidVariableName);
            }
            if !names.insert(variable.name.as_str()) {
                return Err(SnippetValidationError::DuplicateVariable);
            }
            if (variable.kind == SnippetVariableKind::Secret || variable.sensitive)
                && (variable
                    .default_value
                    .as_deref()
                    .is_some_and(|value| !value.is_empty())
                    || !variable.suggestions.is_empty())
            {
                return Err(SnippetValidationError::SensitiveDefaultsForbidden);
            }
            if variable.render_strategy == SnippetVariableRenderStrategy::ValidatedRaw
                && !matches!(
                    variable.kind,
                    SnippetVariableKind::Port
                        | SnippetVariableKind::Integer
                        | SnippetVariableKind::Host
                        | SnippetVariableKind::Service
                        | SnippetVariableKind::Container
                        | SnippetVariableKind::Enum
                )
            {
                return Err(SnippetValidationError::UnsafeRawVariable);
            }
            if variable
                .validation
                .as_deref()
                .is_some_and(invalid_validation_pattern)
            {
                return Err(SnippetValidationError::InvalidValidationPattern);
            }
        }
        if self.context_bindings.iter().any(|binding| {
            binding.kind != SnippetContextBindingKind::Global
                && binding
                    .target_id
                    .as_deref()
                    .is_none_or(|target| target.trim().is_empty())
        }) {
            return Err(SnippetValidationError::MissingContextTarget);
        }
        if !placeholders_are_declared(&self.command, &names) {
            return Err(SnippetValidationError::UndeclaredPlaceholder);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetCatalogItem {
    pub id: String,
    pub origin: SnippetCatalogOrigin,
    pub title: String,
    pub description: String,
    pub template: String,
    pub category: String,
    pub pack: String,
    pub tags: Vec<String>,
    pub scope: SnippetScope,
    pub platforms: Vec<String>,
    pub shells: Vec<String>,
    pub capabilities: Vec<String>,
    pub risk: SnippetRisk,
    pub sensitive: bool,
    pub duration: String,
    pub default_action: SnippetDefaultAction,
    pub variables: Vec<SnippetVariable>,
    pub context_bindings: Vec<SnippetContextBinding>,
    pub derived_from: Option<String>,
    pub catalog_version: Option<String>,
    pub command_spec: Option<String>,
    pub owner: Option<String>,
    pub tested_version: Option<String>,
    pub source_name: Option<String>,
    pub source_url: Option<String>,
    pub deprecated: bool,
    pub favorite: bool,
    pub use_count: u64,
    pub last_used_at_unix_ms: Option<i64>,
    pub sort_order: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetApplicabilityStatus {
    Unrestricted,
    Compatible,
    Unknown,
    Incompatible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SnippetApplicabilityReason {
    TargetNotAvailable,
    PlatformNotReported,
    ExactShellNotReported,
    ShellDialectMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetApplicabilityAssessment {
    pub status: SnippetApplicabilityStatus,
    pub reason: Option<SnippetApplicabilityReason>,
}

pub fn assess_snippet_applicability(
    origin: SnippetCatalogOrigin,
    platforms: &[String],
    shells: &[String],
    shell_dialect: Option<RemoteShellDialect>,
) -> SnippetApplicabilityAssessment {
    if origin == SnippetCatalogOrigin::User || (platforms.is_empty() && shells.is_empty()) {
        return SnippetApplicabilityAssessment {
            status: SnippetApplicabilityStatus::Unrestricted,
            reason: None,
        };
    }

    if !shells.is_empty() {
        let Some(dialect) = shell_dialect else {
            return unknown_applicability(SnippetApplicabilityReason::TargetNotAvailable);
        };
        match assess_shell_dialect(shells, dialect) {
            ShellApplicability::Incompatible => {
                return SnippetApplicabilityAssessment {
                    status: SnippetApplicabilityStatus::Incompatible,
                    reason: Some(SnippetApplicabilityReason::ShellDialectMismatch),
                };
            }
            ShellApplicability::Unknown => {
                return unknown_applicability(SnippetApplicabilityReason::ExactShellNotReported);
            }
            ShellApplicability::Compatible => {}
        }
    }

    if !platforms.is_empty() {
        return unknown_applicability(SnippetApplicabilityReason::PlatformNotReported);
    }

    SnippetApplicabilityAssessment {
        status: SnippetApplicabilityStatus::Compatible,
        reason: None,
    }
}

fn assess_shell_dialect(shells: &[String], dialect: RemoteShellDialect) -> ShellApplicability {
    let declared = shells
        .iter()
        .map(|shell| declared_shell_family(shell))
        .collect::<Vec<_>>();
    let has_unknown_name = declared.iter().any(Option::is_none);
    let families = declared.into_iter().flatten().collect::<Vec<_>>();

    match dialect {
        RemoteShellDialect::Unknown => ShellApplicability::Unknown,
        RemoteShellDialect::Posix => {
            if families.contains(&DeclaredShellFamily::Posix) || has_unknown_name {
                ShellApplicability::Unknown
            } else {
                ShellApplicability::Incompatible
            }
        }
        RemoteShellDialect::Fish => {
            assess_named_shell_family(&families, has_unknown_name, DeclaredShellFamily::Fish)
        }
        RemoteShellDialect::PowerShell => {
            assess_named_shell_family(&families, has_unknown_name, DeclaredShellFamily::PowerShell)
        }
    }
}

fn assess_named_shell_family(
    families: &[DeclaredShellFamily],
    has_unknown_name: bool,
    current: DeclaredShellFamily,
) -> ShellApplicability {
    if families.contains(&current) {
        ShellApplicability::Compatible
    } else if has_unknown_name {
        ShellApplicability::Unknown
    } else {
        ShellApplicability::Incompatible
    }
}

fn declared_shell_family(shell: &str) -> Option<DeclaredShellFamily> {
    let normalized = shell
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect::<String>();
    match normalized.as_str() {
        "bash" | "zsh" | "sh" => Some(DeclaredShellFamily::Posix),
        "fish" => Some(DeclaredShellFamily::Fish),
        "powershell" | "powershellcore" | "pwsh" => Some(DeclaredShellFamily::PowerShell),
        "cmd" | "cmdexe" => Some(DeclaredShellFamily::WindowsCommand),
        _ => None,
    }
}

fn unknown_applicability(reason: SnippetApplicabilityReason) -> SnippetApplicabilityAssessment {
    SnippetApplicabilityAssessment {
        status: SnippetApplicabilityStatus::Unknown,
        reason: Some(reason),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeclaredShellFamily {
    Posix,
    Fish,
    PowerShell,
    WindowsCommand,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShellApplicability {
    Compatible,
    Unknown,
    Incompatible,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnippetCatalogListRequest {
    pub query: Option<String>,
    pub origin: Option<SnippetCatalogOrigin>,
    pub scope: Option<SnippetScope>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnippetValidationError {
    EmptyTitle,
    TitleTooLong,
    EmptyCommand,
    CommandTooLong,
    InvalidTags,
    InvalidVariableName,
    DuplicateVariable,
    SensitiveDefaultsForbidden,
    UnsafeRawVariable,
    InvalidValidationPattern,
    MissingContextTarget,
    UndeclaredPlaceholder,
    TooManyVariables,
}

fn valid_variable_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|character| character == '_' || character.is_ascii_alphabetic())
        && characters.all(|character| character == '_' || character.is_ascii_alphanumeric())
}

fn placeholders_are_declared(command: &str, declared: &HashSet<&str>) -> bool {
    let mut remaining = command;
    loop {
        let Some(open) = remaining.find("{{") else {
            return !remaining.contains("}}");
        };
        if remaining[..open].contains("}}") {
            return false;
        }
        let after_open = &remaining[open + 2..];
        let Some(close) = after_open.find("}}") else {
            return false;
        };
        let name = after_open[..close].trim();
        // Other text in braces belongs to the command, as in `docker ps --format '{{.Names}}'`.
        if valid_variable_name(name) && !declared.contains(name) {
            return false;
        }
        remaining = &after_open[close + 2..];
    }
}

fn invalid_validation_pattern(pattern: &str) -> bool {
    pattern.len() > 128
        || pattern
            .chars()
            .any(|value| matches!(value, '(' | ')' | '{' | '}' | '|' | '\r' | '\n'))
        || pattern.contains("(?")
        || (1..=9).any(|digit| pattern.contains(&format!("\\{digit}")))
}
