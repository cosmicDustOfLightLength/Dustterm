//! Prepares the snippet text: variables, with or without shell escaping.

use std::collections::{BTreeMap, HashMap};

use dustterm_domain::{
    commands::{
        SnippetCatalogItem, SnippetContextBindingKind, SnippetDefinition, SnippetScope,
        SnippetVariable, SnippetVariableKind, SnippetVariableRenderStrategy,
    },
    connections::RemoteShellDialect,
    identity::SessionId,
    sessions::{SessionInfo, SessionTarget},
};
use regex::Regex;

use super::{AppError, AppResult, CommandsService};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnippetRenderDialect {
    Posix,
    Fish,
    PowerShell,
}

impl SnippetRenderDialect {
    pub fn from_trusted_shell(dialect: RemoteShellDialect) -> AppResult<Self> {
        match dialect {
            RemoteShellDialect::Posix => Ok(Self::Posix),
            RemoteShellDialect::Fish => Ok(Self::Fish),
            RemoteShellDialect::PowerShell => Ok(Self::PowerShell),
            RemoteShellDialect::Unknown => Err(AppError::capability_not_supported(
                "The current shell has no safe snippet escaping rule",
            )),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnippetRenderResult {
    pub command: String,
    pub sensitive: bool,
}

pub fn direct_snippet_command(
    definition: &SnippetDefinition,
    values: &BTreeMap<String, String>,
) -> SnippetRenderResult {
    let mut command = String::with_capacity(definition.command.len());
    let mut remaining = definition.command.as_str();
    let mut sensitive = false;

    while let Some(open) = remaining.find("{{") {
        command.push_str(&remaining[..open]);
        let after_open = &remaining[open + 2..];
        let Some(close) = after_open.find("}}") else {
            command.push_str(&remaining[open..]);
            remaining = "";
            break;
        };

        let placeholder_end = open + 2 + close + 2;
        let placeholder = &remaining[open..placeholder_end];
        let name = after_open[..close].trim();
        let variable = definition
            .variables
            .iter()
            .find(|variable| variable.name == name);
        let replacement = variable.and_then(|variable| {
            values
                .get(&variable.name)
                .or(variable.default_value.as_ref())
                .map(|value| {
                    sensitive |= variable.sensitive || variable.kind == SnippetVariableKind::Secret;
                    value.as_str()
                })
        });

        if let Some(replacement) = replacement {
            command.push_str(replacement);
        } else {
            command.push_str(placeholder);
        }
        remaining = &remaining[placeholder_end..];
    }
    command.push_str(remaining);

    SnippetRenderResult { command, sensitive }
}

pub fn direct_snippet_catalog_command(
    item: &SnippetCatalogItem,
    values: &BTreeMap<String, String>,
) -> SnippetRenderResult {
    let definition = super::snippet_catalog::definition_from_catalog_item(item);
    let mut rendered = direct_snippet_command(&definition, values);
    rendered.sensitive |= item.sensitive;
    rendered
}

impl CommandsService {
    pub async fn render_user_snippet(
        &self,
        snippet_id: String,
        values: BTreeMap<String, String>,
        dialect: SnippetRenderDialect,
    ) -> AppResult<SnippetRenderResult> {
        let definition = self
            .get_user_snippet(snippet_id)
            .await?
            .ok_or_else(|| AppError::not_found("The user snippet does not exist"))?;
        render_snippet_definition(&definition, &values, dialect)
    }

    pub async fn render_snippet_for_session(
        &self,
        snippet_id: String,
        session_id: SessionId,
        values: BTreeMap<String, String>,
    ) -> AppResult<SnippetRenderResult> {
        let definition = self
            .get_user_snippet(snippet_id)
            .await?
            .ok_or_else(|| AppError::not_found("The user snippet does not exist"))?;
        let session = self.session_info(session_id).await?;
        validate_snippet_session(&definition, &session)?;
        let dialect = self.trusted_render_dialect(&session).await?;
        render_snippet_definition(&definition, &values, dialect)
    }

    pub async fn render_definition_for_session(
        &self,
        definition: SnippetDefinition,
        session_id: SessionId,
        values: BTreeMap<String, String>,
    ) -> AppResult<SnippetRenderResult> {
        let session = self.session_info(session_id).await?;
        validate_snippet_session(&definition, &session)?;
        let dialect = self.trusted_render_dialect(&session).await?;
        render_snippet_definition(&definition, &values, dialect)
    }

    pub async fn render_snippet_for_binding(
        &self,
        definition: &SnippetDefinition,
        binding: &crate::sessions::UiSessionBinding,
        values: &BTreeMap<String, String>,
    ) -> AppResult<SnippetRenderResult> {
        let session = self.session_info(binding.session_id.clone()).await?;
        if session.lifecycle != dustterm_domain::sessions::SessionLifecycle::Running
            || session.owner != binding.owner
        {
            return Err(AppError::conflict("The snippet target session changed or was closed"));
        }
        validate_snippet_session(definition, &session)?;
        let context = self
            .sessions
            .terminal_command_context(binding.session_id.clone())
            .await?;
        if context.session_id != binding.session_id
            || context.owner != binding.owner
            || context.session_generation != binding.session_generation
        {
            return Err(AppError::conflict("The snippet target session generation changed"));
        }
        let dialect = SnippetRenderDialect::from_trusted_shell(context.shell_dialect)?;
        render_snippet_definition(definition, values, dialect)
    }

    async fn trusted_render_dialect(
        &self,
        session: &SessionInfo,
    ) -> AppResult<SnippetRenderDialect> {
        let context = self
            .sessions
            .terminal_command_context(session.session_id.clone())
            .await?;
        if context.session_id != session.session_id || context.owner != session.owner {
            return Err(AppError::conflict("The snippet target session state changed"));
        }
        SnippetRenderDialect::from_trusted_shell(context.shell_dialect)
    }
}

fn validate_snippet_session(
    definition: &SnippetDefinition,
    session: &SessionInfo,
) -> AppResult<()> {
    let host_id = match &session.target {
        SessionTarget::Local(_) => {
            if definition.scope == SnippetScope::Ssh {
                return Err(AppError::conflict("The snippet does not apply to local terminals"));
            }
            None
        }
        SessionTarget::Ssh(target) => {
            if definition.scope == SnippetScope::Local {
                return Err(AppError::conflict("The snippet does not apply to SSH terminals"));
            }
            Some(target.host_id.as_str())
        }
        SessionTarget::Telnet(_) | SessionTarget::Serial(_) => {
            if definition.scope != SnippetScope::Any {
                return Err(AppError::conflict("The snippet does not apply to the current terminal protocol"));
            }
            None
        }
        SessionTarget::Container(target) => {
            if definition.scope != SnippetScope::Any {
                return Err(AppError::conflict("The snippet does not apply to the current terminal protocol"));
            }
            target.host_id.as_ref().map(|host_id| host_id.as_str())
        }
    };
    for binding in &definition.context_bindings {
        let matches = match binding.kind {
            SnippetContextBindingKind::Global => true,
            SnippetContextBindingKind::Host => {
                host_id.is_some_and(|id| binding.target_id.as_deref() == Some(id))
            }
            SnippetContextBindingKind::Workspace | SnippetContextBindingKind::HostGroup => false,
        };
        if !matches {
            return Err(AppError::conflict("The snippet's context binding does not match the current session"));
        }
    }
    Ok(())
}

pub fn render_snippet_definition(
    definition: &SnippetDefinition,
    values: &BTreeMap<String, String>,
    dialect: SnippetRenderDialect,
) -> AppResult<SnippetRenderResult> {
    definition
        .validate()
        .map_err(|_| AppError::invalid("The snippet definition failed validation"))?;
    let known_names = definition
        .variables
        .iter()
        .map(|variable| variable.name.as_str())
        .collect::<std::collections::HashSet<_>>();
    if values
        .keys()
        .any(|name| !known_names.contains(name.as_str()))
    {
        return Err(AppError::invalid("The snippet has input for an undeclared variable"));
    }

    let mut resolved = HashMap::with_capacity(definition.variables.len());
    let mut sensitive = false;
    for variable in &definition.variables {
        let value = values
            .get(&variable.name)
            .or(variable.default_value.as_ref())
            .cloned()
            .unwrap_or_default();
        if variable.required && value.is_empty() {
            return Err(AppError::invalid("The snippet is missing a required variable"));
        }
        if value.is_empty() && !variable.required {
            let rendered = match variable.render_strategy {
                SnippetVariableRenderStrategy::ValidatedRaw => String::new(),
                SnippetVariableRenderStrategy::ShellArg
                | SnippetVariableRenderStrategy::Literal => quote_shell_argument(&value, dialect),
            };
            sensitive |= variable.sensitive || variable.kind == SnippetVariableKind::Secret;
            resolved.insert(variable.name.as_str(), rendered);
            continue;
        }
        validate_variable_value(variable, &value)?;
        let rendered = match variable.render_strategy {
            SnippetVariableRenderStrategy::ValidatedRaw => value,
            SnippetVariableRenderStrategy::ShellArg | SnippetVariableRenderStrategy::Literal => {
                quote_shell_argument(&value, dialect)
            }
        };
        sensitive |= variable.sensitive || variable.kind == SnippetVariableKind::Secret;
        resolved.insert(variable.name.as_str(), rendered);
    }

    let placeholders = Regex::new(r"\{\{\s*([A-Za-z_][A-Za-z0-9_]*)\s*\}\}")
        .map_err(|_| AppError::infrastructure("The snippet placeholder parser is unavailable"))?;
    let mut rendered = String::with_capacity(definition.command.len());
    let mut last_end = 0;
    for captures in placeholders.captures_iter(&definition.command) {
        let Some(matched) = captures.get(0) else {
            return Err(AppError::invalid("A snippet placeholder is incomplete"));
        };
        let Some(name) = captures.get(1).map(|value| value.as_str()) else {
            return Err(AppError::invalid("A snippet placeholder is incomplete"));
        };
        rendered.push_str(&definition.command[last_end..matched.start()]);
        let replacement = resolved
            .get(name)
            .ok_or_else(|| AppError::invalid("The snippet refers to an unknown variable"))?;
        rendered.push_str(replacement);
        last_end = matched.end();
    }
    rendered.push_str(&definition.command[last_end..]);
    if rendered.chars().count() > 16_000 {
        return Err(AppError::invalid("The rendered command is too long"));
    }
    Ok(SnippetRenderResult {
        command: rendered,
        sensitive,
    })
}

fn validate_variable_value(variable: &SnippetVariable, value: &str) -> AppResult<()> {
    if value.chars().count() > 4_000 || value.chars().any(char::is_control) {
        return Err(AppError::invalid("A snippet variable is too long or contains control characters"));
    }
    let type_valid = match variable.kind {
        SnippetVariableKind::Text | SnippetVariableKind::Path | SnippetVariableKind::Secret => true,
        SnippetVariableKind::Port => value.parse::<u16>().is_ok_and(|port| port > 0),
        SnippetVariableKind::Integer => value.parse::<i64>().is_ok(),
        SnippetVariableKind::Host => {
            !value.is_empty()
                && value
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | ':'))
        }
        SnippetVariableKind::Url => value.split_once("://").is_some_and(|(scheme, rest)| {
            !scheme.is_empty()
                && scheme
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '.' | '-'))
                && !rest.is_empty()
                && !rest.chars().any(char::is_whitespace)
        }),
        SnippetVariableKind::Service | SnippetVariableKind::Container => {
            !value.is_empty()
                && value
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'))
        }
        SnippetVariableKind::Enum => variable.suggestions.iter().any(|item| item == value),
        SnippetVariableKind::Raw => value.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(ch, '_' | '.' | '/' | ':' | '@' | '+' | ',' | '=' | '-')
        }),
    };
    if !type_valid {
        return Err(AppError::invalid("A snippet variable does not match its type"));
    }
    if let Some(pattern) = variable.validation.as_deref() {
        let expression = Regex::new(&format!("^(?:{pattern})$"))
            .map_err(|_| AppError::invalid("The snippet variable validation rule is invalid"))?;
        if !expression.is_match(value) {
            return Err(AppError::invalid("A snippet variable failed validation"));
        }
    }
    if variable.render_strategy == SnippetVariableRenderStrategy::ValidatedRaw
        && !value.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(ch, '_' | '.' | '/' | ':' | '@' | '+' | ',' | '=' | '-')
        })
    {
        return Err(AppError::invalid("A raw variable contains shell characters that are not allowed"));
    }
    Ok(())
}

fn quote_shell_argument(value: &str, dialect: SnippetRenderDialect) -> String {
    match dialect {
        SnippetRenderDialect::Posix => format!("'{}'", value.replace('\'', "'\\''")),
        SnippetRenderDialect::Fish => {
            let escaped = value.replace('\\', "\\\\").replace('\'', "\\'");
            format!("'{escaped}'")
        }
        SnippetRenderDialect::PowerShell => format!("'{}'", value.replace('\'', "''")),
    }
}
