//! Ports for settings and configuration files.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use dustterm_domain::preferences::{
    ConfigDocument, ConfigDocumentPath, ConfigRevision, ConfigurationRecoveryState, TerminalProfile,
};
use dustterm_domain::sessions::LocalSessionTarget;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::{
    AppError, AppResult,
    local_shells::{LocalShellCandidate, LocalShellDiscovery, MAX_LOCAL_SHELL_CANDIDATES},
};

pub mod builtin_keyword_highlights;
pub mod color_sampler;
mod profile_scan;
pub mod settings;
pub use builtin_keyword_highlights::{
    KEYWORD_HIGHLIGHT_PRESET_GROUPS, KeywordHighlightPresetGroup, KeywordHighlightPresetGroupId,
    KeywordHighlightPresetImportOutcome, KeywordHighlightPresetImportPlan,
    KeywordHighlightPresetRule, keyword_highlight_preset_group, keyword_highlight_preset_groups,
    plan_keyword_highlight_preset_import,
};
pub use profile_scan::{ProfileScanConflict, ProfileScanReport};
pub use settings::{
    AppColorScheme, BackgroundFit, DesktopNotificationSettings,
    InterfaceDensity, InterfaceLanguage, KeybindingPreference,
    KeybindingScope, MAX_KEYWORD_HIGHLIGHT_RULES, SettingsSnapshot, SftpPerformanceSettings,
    TerminalColorScheme, TerminalCommandSuggestionMenuShortcut,
    TerminalCommandSuggestionPresentation, TerminalCommandSuggestionRemoteRefresh,
    TerminalCursorStyle, TerminalFontWeight, TerminalInlineSuggestionAcceptKey,
    TerminalInlineSuggestionProviderSettings, TerminalInlineSuggestionSettings,
    TerminalKeywordHighlightColorPair, TerminalKeywordHighlightCustomColors,
    TerminalKeywordHighlightMatchMode, TerminalKeywordHighlightRule,
    TerminalKeywordHighlightSettings, TerminalKeywordHighlightStyle, TerminalRightClickBehavior,
    TerminalSettings, ThemeMode, ToolRailPanelPlacement, ToolRailSettings, ToolRailToolId,
    ToolbarItemId, ToolbarZone, VersionedSettings, WindowBackdrop, WorkbenchActionItemId,
    WorkbenchLayoutSettings,
};

pub const CONFIG_GUIDE: &str = include_str!("../resources/config-guide.md");

pub const CONFIG_GUIDE_REVISION: u32 = 28;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ConfigurationGuideStatus {
    Created,
    Current,
    Updated { previous_revision: u32 },
    UserModified,
    FutureRevision { revision: u32 },
    UpdateDeferred,
    Unavailable,
}

impl ConfigurationGuideStatus {
    pub const fn needs_notice(self) -> bool {
        !matches!(self, Self::Created | Self::Current)
    }
}

pub const MAX_THEME_IMPORT_BYTES: usize = 256 * 1024;

#[async_trait]
pub trait ThemeImportFileLoader: Send + Sync + 'static {
    async fn load_theme_file(&self, path: &Path, max_bytes: usize) -> AppResult<Vec<u8>>;
}

#[async_trait]
pub trait SettingsRepository: Send + Sync + 'static {
    async fn load_settings(&self) -> AppResult<VersionedSettings>;

    async fn save_settings(
        &self,
        settings: SettingsSnapshot,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedSettings>;
}

#[async_trait]
pub trait ConfigurationRepository: SettingsRepository + Send + Sync + 'static {
    fn recovery_state(&self) -> ConfigurationRecoveryState;

    fn configuration_guide_status(&self) -> ConfigurationGuideStatus {
        ConfigurationGuideStatus::Current
    }

    async fn read(&self, path: ConfigDocumentPath) -> AppResult<Option<ConfigDocument>>;

    async fn write(
        &self,
        path: ConfigDocumentPath,
        source: String,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ConfigRevision>;
}

/// Profile persistence port; implementations parse supported schema while retaining raw TOML separately.
#[async_trait]
pub trait ProfileRepository: Send + Sync + 'static {
    async fn list_profiles(&self) -> AppResult<Vec<TerminalProfile>>;

    async fn list_versioned_profiles(&self) -> AppResult<Vec<VersionedProfile>>;

    async fn get_profile(&self, id: &str) -> AppResult<Option<VersionedProfile>>;

    async fn save_profile(
        &self,
        draft: ProfileDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedProfile>;

    async fn delete_profile(&self, id: &str, expected_revision: ConfigRevision) -> AppResult<bool>;

    async fn set_default_profile(
        &self,
        id: &str,
        expected_revisions: Vec<ProfileRevision>,
    ) -> AppResult<VersionedProfile>;
}

pub trait DefaultLocalShellProvider: Send + Sync + 'static {
    fn resolve_default(&self) -> AppResult<LocalSessionTarget>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedProfile {
    pub profile: TerminalProfile,
    pub revision: ConfigRevision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileDraft {
    /// Icon chosen for a local host; other profiles have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub id: Option<String>,
    pub name: String,
    pub shell: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub sidebar_group_id: Option<String>,
    pub sort_order: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileRevision {
    pub profile_id: String,
    pub revision: ConfigRevision,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigurationValidationScope {
    All,
    Settings,
    Profiles,
    Hosts,
    Snippets,
    Workflows,
}

impl ConfigurationValidationScope {
    pub fn parse(value: Option<&str>) -> AppResult<Self> {
        match value.map(str::trim).filter(|value| !value.is_empty()) {
            None | Some("all") => Ok(Self::All),
            Some("settings") => Ok(Self::Settings),
            Some("profiles") => Ok(Self::Profiles),
            Some("hosts") => Ok(Self::Hosts),
            Some("snippets") => Ok(Self::Snippets),
            Some("workflows") => Ok(Self::Workflows),
            Some(_) => Err(AppError::invalid("The configuration check scope is invalid")),
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Settings => "settings",
            Self::Profiles => "profiles",
            Self::Hosts => "hosts",
            Self::Snippets => "snippets",
            Self::Workflows => "workflows",
        }
    }

    pub const fn includes(self, scope: Self) -> bool {
        matches!(
            (self, scope),
            (Self::All, _)
                | (Self::Settings, Self::Settings)
                | (Self::Profiles, Self::Profiles)
                | (Self::Hosts, Self::Hosts)
                | (Self::Snippets, Self::Snippets)
                | (Self::Workflows, Self::Workflows)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigurationValidationCheck {
    pub scope: ConfigurationValidationScope,
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConfigurationValidationSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigurationValidationDiagnostic {
    pub severity: ConfigurationValidationSeverity,
    pub scope: ConfigurationValidationScope,
    pub path: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigurationValidationReport {
    pub valid: bool,
    pub scope: ConfigurationValidationScope,
    pub error_count: usize,
    pub warning_count: usize,
    pub checked: Vec<ConfigurationValidationCheck>,
    pub diagnostics: Vec<ConfigurationValidationDiagnostic>,
}

impl ConfigurationValidationReport {
    pub fn new(scope: ConfigurationValidationScope) -> Self {
        Self {
            valid: true,
            scope,
            error_count: 0,
            warning_count: 0,
            checked: Vec::new(),
            diagnostics: Vec::new(),
        }
    }

    pub fn record_checked(
        &mut self,
        scope: ConfigurationValidationScope,
        path: impl Into<String>,
        message: impl Into<String>,
    ) {
        self.checked.push(ConfigurationValidationCheck {
            scope,
            path: path.into(),
            message: message.into(),
        });
    }

    pub fn record(&mut self, diagnostic: ConfigurationValidationDiagnostic) {
        match diagnostic.severity {
            ConfigurationValidationSeverity::Error => {
                self.valid = false;
                self.error_count += 1;
            }
            ConfigurationValidationSeverity::Warning => self.warning_count += 1,
        }
        self.diagnostics.push(diagnostic);
    }
}

#[async_trait]
pub trait ConfigurationValidationRepository: Send + Sync + 'static {
    async fn validate_configuration(
        &self,
        scope: ConfigurationValidationScope,
    ) -> AppResult<ConfigurationValidationReport>;
}

#[derive(Clone)]
pub struct ConfigurationValidationService {
    repository: Arc<dyn ConfigurationValidationRepository>,
}

impl ConfigurationValidationService {
    pub fn new(repository: Arc<dyn ConfigurationValidationRepository>) -> Self {
        Self { repository }
    }

    pub async fn validate(
        &self,
        scope: ConfigurationValidationScope,
    ) -> AppResult<ConfigurationValidationReport> {
        self.repository.validate_configuration(scope).await
    }
}

#[derive(Clone)]
pub struct PreferencesService {
    repository: Arc<dyn ConfigurationRepository>,
}

impl PreferencesService {
    pub fn new(repository: Arc<dyn ConfigurationRepository>) -> Self {
        Self { repository }
    }

    pub fn recovery_state(&self) -> ConfigurationRecoveryState {
        self.repository.recovery_state()
    }

    pub fn configuration_guide_status(&self) -> ConfigurationGuideStatus {
        self.repository.configuration_guide_status()
    }

    pub async fn read(&self, path: ConfigDocumentPath) -> AppResult<Option<ConfigDocument>> {
        self.repository.read(path).await
    }

    pub async fn write(
        &self,
        path: ConfigDocumentPath,
        source: String,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ConfigRevision> {
        if source.trim().is_empty() {
            return Err(AppError::invalid("The configuration document cannot be empty"));
        }
        self.repository.write(path, source, expected_revision).await
    }

    pub async fn load_settings(&self) -> AppResult<VersionedSettings> {
        let mut settings = self.repository.load_settings().await?;
        settings.settings = settings.settings.validated()?;
        Ok(settings)
    }

    pub async fn save_settings(
        &self,
        settings: SettingsSnapshot,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedSettings> {
        let settings = settings.validated()?;
        self.repository
            .save_settings(settings, expected_revision)
            .await
    }
}

#[derive(Clone)]
pub struct ProfileService {
    repository: Arc<dyn ProfileRepository>,
    default_shell: Arc<dyn DefaultLocalShellProvider>,
    shell_discovery: Option<Arc<dyn LocalShellDiscovery>>,
}

impl ProfileService {
    pub fn new(
        repository: Arc<dyn ProfileRepository>,
        default_shell: Arc<dyn DefaultLocalShellProvider>,
    ) -> Self {
        Self {
            repository,
            default_shell,
            shell_discovery: None,
        }
    }

    pub fn with_shell_discovery(mut self, discovery: Arc<dyn LocalShellDiscovery>) -> Self {
        self.shell_discovery = Some(discovery);
        self
    }

    pub async fn discover_local_shells(
        &self,
        cancellation: CancellationToken,
    ) -> AppResult<Vec<LocalShellCandidate>> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Local shell discovery was cancelled"));
        }
        let discovery =
            self.shell_discovery.as_ref().cloned().ok_or_else(|| {
                AppError::unsupported("Local shell discovery is unavailable; enter the program path manually")
            })?;
        let worker_cancellation = cancellation.clone();
        let discovery_result =
            tokio::task::spawn_blocking(move || discovery.discover(&worker_cancellation))
                .await
                .map_err(|source| {
                    AppError::infrastructure_with_source("The background local shell discovery failed", source)
                })?;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Local shell discovery was cancelled"));
        }
        let candidates = discovery_result?;
        if candidates.len() > MAX_LOCAL_SHELL_CANDIDATES {
            return Err(AppError::invalid("There are too many local shell candidates"));
        }
        let mut ids = std::collections::HashSet::with_capacity(candidates.len());
        if candidates
            .iter()
            .any(|candidate| !ids.insert(candidate.id().to_owned()))
        {
            return Err(AppError::invalid("The identity of a local shell candidate is duplicated"));
        }
        Ok(candidates)
    }

    pub async fn default_local_session_target(&self) -> AppResult<LocalSessionTarget> {
        let profiles = self.repository.list_profiles().await?;
        let mut defaults = profiles.into_iter().filter(|profile| profile.is_default);
        match (defaults.next(), defaults.next()) {
            (Some(_), Some(_)) => Err(AppError::conflict("Several local profiles are marked as default")),
            (Some(profile), None) => Ok(profile_target(profile)),
            (None, _) => self.default_shell.resolve_default(),
        }
    }

    pub async fn list_profiles(&self) -> AppResult<Vec<VersionedProfile>> {
        self.repository.list_versioned_profiles().await
    }

    pub async fn get_profile(&self, id: &str) -> AppResult<Option<VersionedProfile>> {
        self.repository.get_profile(id).await
    }

    pub async fn local_session_target(&self, id: &str) -> AppResult<Option<LocalSessionTarget>> {
        Ok(self
            .repository
            .get_profile(id)
            .await?
            .map(|versioned| profile_target(versioned.profile)))
    }

    pub async fn save_profile(
        &self,
        draft: ProfileDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedProfile> {
        validate_profile_draft(&draft)?;
        self.repository.save_profile(draft, expected_revision).await
    }

    pub async fn delete_profile(
        &self,
        id: &str,
        expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        self.repository.delete_profile(id, expected_revision).await
    }

    pub async fn set_default_profile(
        &self,
        id: &str,
        expected_revisions: Vec<ProfileRevision>,
    ) -> AppResult<VersionedProfile> {
        self.repository
            .set_default_profile(id, expected_revisions)
            .await
    }
}

fn profile_target(profile: TerminalProfile) -> LocalSessionTarget {
    LocalSessionTarget {
        program: OsString::from(profile.shell),
        args: profile.args.into_iter().map(OsString::from).collect(),
        working_directory: profile.cwd.map(PathBuf::from),
        environment: profile
            .env
            .into_iter()
            .map(|(key, value)| (OsString::from(key), OsString::from(value)))
            .collect::<BTreeMap<_, _>>(),
    }
}

fn validate_profile_draft(draft: &ProfileDraft) -> AppResult<()> {
    if draft.sidebar_group_id.is_some() {
        return Err(AppError::invalid("Profile templates do not support host groups"));
    }
    if draft.name.trim().is_empty() || draft.name.len() > 256 || draft.name.contains('\0') {
        return Err(AppError::invalid("The profile name is empty or too long"));
    }
    if draft.shell.trim().is_empty() || draft.shell.len() > 1024 || draft.shell.contains('\0') {
        return Err(AppError::invalid("The profile shell path is empty or too long"));
    }
    if draft
        .cwd
        .as_ref()
        .is_some_and(|cwd| cwd.len() > 4096 || cwd.contains('\0'))
        || draft
            .args
            .iter()
            .any(|argument| argument.len() > 16 * 1024 || argument.contains('\0'))
        || draft.env.len() > 256
        || draft.env.iter().any(|(key, value)| {
            key.is_empty()
                || key.len() > 1024
                || key.contains('\0')
                || key.contains('=')
                || value.len() > 16 * 1024
                || value.contains('\0')
        })
    {
        return Err(AppError::invalid("Profile arguments or environment variables exceed the limit"));
    }
    Ok(())
}
