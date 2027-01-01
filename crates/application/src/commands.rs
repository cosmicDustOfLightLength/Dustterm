//! Use cases for command history, snippets, workflows, suggestions and broadcast. File paths,
//! SQLite and terminal sessions come in through ports.

use std::{
    sync::{Arc, RwLock},
    time::SystemTime,
};

use async_trait::async_trait;
use dustterm_domain::{
    commands::{
        BroadcastAnalysis, BroadcastTarget, CommandHistoryEntry, CommandHistoryListRequest,
        CommandHistoryRecordRequest, CommandHistoryRecordResult, CommandHistorySource,
        CommandHistoryTarget, CommandSuggestionCandidate, CommandSuggestionFeedbackRequest,
        CommandSuggestionRequest, CommandSuggestionResult, CommandWorkflow,
        NormalizedCommandHistory, SnippetCatalogItem, SnippetCatalogListRequest,
        SnippetCatalogOrigin, SnippetDefinition, SuggestionProviderKind, SuggestionSourceState,
        SuggestionSourceStatus, WorkflowListRequest, WorkflowStepInput, WorkflowUpdateRequest,
        validate_history_context, validate_workflow,
    },
    identity::{HostId, PaneId, SessionId},
    preferences::ConfigRevision,
    sessions::{SessionInfo, SessionLifecycle, SessionOwner, SessionTarget},
};

use crate::{
    AppError, AppResult, PublicErrorCode,
    configuration_changes::{ConfigurationChangeService, ConfigurationChangeSubscription},
    preferences::{
        PreferencesService, TerminalCommandSuggestionRemoteRefresh,
        TerminalInlineSuggestionSettings,
    },
    sessions::{SessionFilter, SessionService, UiSessionBinding, UiSnippetCommandLineRequest},
};
use tokio_util::sync::CancellationToken;

mod coordinator;
mod execution;
mod snippet_catalog;
mod snippet_execution;
mod snippet_preferences;
mod snippet_transfer;
mod snippet_transfer_file;
mod snippets;
mod submission;
mod suggestions;
mod terminal_suggestions;
mod versioned;
mod workflow_execution;

pub const MAX_SNIPPET_TRANSFER_ITEMS: usize = 1_000;
pub const MAX_SNIPPET_TRANSFER_BYTES: usize = 32 * 1024 * 1024;

pub use execution::CommandExecutionReceipt;
pub use dustterm_domain::commands::{
    SnippetApplicabilityAssessment, SnippetApplicabilityReason, SnippetApplicabilityStatus,
};
pub use snippet_catalog::{
    SnippetApplicabilityProjection, SnippetCatalogCursor, SnippetCatalogPage,
    SnippetCatalogPageOutcome, SnippetCatalogPageRequest, SnippetCatalogRevision,
    SnippetCatalogSection, SnippetExecutionCatalogSnapshot,
};
pub use snippet_execution::{
    SnippetExecutionService, SnippetFillPlan, SnippetRunConfirmation, SnippetRunConfirmationInfo,
    SnippetRunHistory, SnippetRunPlan, SnippetRunPreparation, SnippetRunResult,
    SnippetRunTargetSummary, SnippetRunUsage,
};
pub use snippet_preferences::{
    SnippetPreferenceAvailability, SnippetPreferenceRepository, SnippetPreferenceUnavailableReason,
};
pub use snippet_transfer::{
    SnippetImportBatchRequest, SnippetImportBatchState, SnippetImportCandidate, SnippetImportIssue,
    SnippetImportPreview, SnippetImportReceipt, export_user_snippets_json,
};
pub use snippet_transfer_file::{
    SnippetTransferFileConfirmation, SnippetTransferFilePort, SnippetTransferFileService,
    SnippetTransferFileWriteReceipt,
};
pub use snippets::{
    SnippetRenderDialect, SnippetRenderResult, direct_snippet_catalog_command,
    direct_snippet_command, render_snippet_definition,
};
pub use submission::{
    TerminalInputSubmissionReceipt, UiTerminalInputSubmissionResult, UiTerminalSubmissionRequest,
};
pub use suggestions::CompositeCommandSuggestionProvider;
pub use suggestions::HistoryCommandSuggestionProvider;
pub use terminal_suggestions::{
    TerminalSuggestionBatch, TerminalSuggestionProgress, TerminalSuggestionProgressPublisher,
    TerminalSuggestionProgressSubscription, TerminalSuggestionQuery,
};
pub use versioned::VersionedCommandDefinition;
pub use workflow_execution::{
    WorkflowExecution, WorkflowExecutionControl, WorkflowExecutionRequest, WorkflowProgressEvent,
    WorkflowProgressPublisher, WorkflowProgressSubscription, WorkflowRunProgress,
    WorkflowStepExecution, WorkflowStepProgress,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CommandSuggestionRetentionResult {
    pub feedback_deleted: u64,
    pub audit_deleted: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandSuggestionFeedbackOutcome {
    Recorded,
    SkippedSensitive,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandHistoryDraft {
    pub command: String,
    pub source: CommandHistorySource,
    pub target: CommandHistoryTarget,
    pub session_id: Option<SessionId>,
    pub pane_id: Option<PaneId>,
    pub tab_id: Option<dustterm_domain::identity::TabId>,
    pub profile_id: Option<String>,
    pub remote_host_id: Option<HostId>,
    pub cwd: Option<String>,
    pub shell: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandHistoryClearRequest {
    pub target: Option<CommandHistoryTarget>,
    pub session_id: Option<SessionId>,
    pub pane_id: Option<PaneId>,
    pub remote_host_id: Option<HostId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandHistoryAvailability {
    Available,
    Unavailable {
        reason: CommandHistoryUnavailableReason,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandHistoryUnavailableReason {
    MigrationRequired(u32),
    UnsupportedSchemaVersion(u32),
    CorruptDatabase,
    StorageUnavailable,
    BackupFailed,
    StorageLockUnavailable,
}

#[async_trait]
pub trait CommandHistoryRepository: Send + Sync + 'static {
    fn availability(&self) -> CommandHistoryAvailability;

    /// The commands of earlier runs are encrypted and the vault with their key is locked.
    fn older_commands_locked(&self) -> bool {
        false
    }

    async fn list(&self, request: CommandHistoryListRequest)
    -> AppResult<Vec<CommandHistoryEntry>>;

    async fn list_prefix(
        &self,
        _request: CommandHistoryListRequest,
        _prefix: String,
    ) -> AppResult<Vec<CommandHistoryEntry>> {
        Err(AppError::unsupported("Command history prefix search is unavailable"))
    }

    async fn append(&self, draft: CommandHistoryDraft) -> AppResult<CommandHistoryEntry>;

    async fn delete(&self, entry_id: String) -> AppResult<bool>;

    async fn clear(&self, request: CommandHistoryClearRequest) -> AppResult<u64>;
}

#[async_trait]
pub trait SnippetRepository: Send + Sync + 'static {
    async fn list(&self, request: SnippetCatalogListRequest) -> AppResult<Vec<SnippetCatalogItem>>;

    async fn get_catalog_item(
        &self,
        origin: SnippetCatalogOrigin,
        snippet_id: String,
    ) -> AppResult<Option<SnippetCatalogItem>> {
        self.list(SnippetCatalogListRequest {
            origin: Some(origin),
            limit: None,
            ..SnippetCatalogListRequest::default()
        })
        .await
        .map(|items| items.into_iter().find(|item| item.id == snippet_id))
    }

    async fn catalog_identity_exists(
        &self,
        origin: dustterm_domain::commands::SnippetCatalogOrigin,
        snippet_id: String,
    ) -> AppResult<bool>;

    async fn commit_import_batch(
        &self,
        request: SnippetImportBatchRequest,
    ) -> AppResult<SnippetImportBatchState>;

    async fn import_batch_status(&self, batch_id: String) -> AppResult<SnippetImportBatchState>;

    async fn get_user(&self, snippet_id: String) -> AppResult<Option<SnippetDefinition>>;

    async fn save_user(&self, definition: SnippetDefinition) -> AppResult<SnippetDefinition>;

    async fn delete_user(&self, snippet_id: String) -> AppResult<bool>;

    async fn get_user_versioned(
        &self,
        snippet_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<SnippetDefinition>>>;

    async fn save_user_versioned(
        &self,
        definition: SnippetDefinition,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<SnippetDefinition>>;

    async fn delete_user_versioned(
        &self,
        snippet_id: String,
        expected_revision: ConfigRevision,
    ) -> AppResult<bool>;
}

#[async_trait]
pub trait WorkflowRepository: Send + Sync + 'static {
    async fn list(&self, request: WorkflowListRequest) -> AppResult<Vec<CommandWorkflow>>;

    async fn get(&self, workflow_id: String) -> AppResult<Option<CommandWorkflow>>;

    async fn save(&self, workflow: CommandWorkflow) -> AppResult<CommandWorkflow>;

    async fn delete(&self, workflow_id: String) -> AppResult<bool>;

    async fn get_versioned(
        &self,
        workflow_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<CommandWorkflow>>>;

    async fn save_versioned(
        &self,
        workflow: CommandWorkflow,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<CommandWorkflow>>;

    async fn delete_versioned(
        &self,
        workflow_id: String,
        expected_revision: ConfigRevision,
    ) -> AppResult<bool>;
}

#[async_trait]
pub trait CommandSuggestionFeedbackRepository: Send + Sync + 'static {
    async fn record_feedback(&self, request: CommandSuggestionFeedbackRequest) -> AppResult<()>;

    async fn prune_expired(
        &self,
        feedback_retention_days: u32,
        audit_retention_days: u32,
    ) -> AppResult<CommandSuggestionRetentionResult>;
}

#[async_trait]
pub trait CommandSuggestionProvider: Send + Sync + 'static {
    fn supported_providers(&self) -> Vec<SuggestionProviderKind>;

    fn supports_provider_target(
        &self,
        _provider: SuggestionProviderKind,
        _target: CommandHistoryTarget,
    ) -> bool {
        true
    }

    async fn suggest(
        &self,
        request: CommandSuggestionRequest,
        cancellation: CancellationToken,
    ) -> AppResult<Vec<CommandSuggestionCandidate>>;

    async fn suggest_with_progress(
        &self,
        request: CommandSuggestionRequest,
        cancellation: CancellationToken,
        updates: Option<tokio::sync::mpsc::Sender<CommandSuggestionResult>>,
    ) -> AppResult<CommandSuggestionResult> {
        let sources = self
            .supported_providers()
            .into_iter()
            .filter(|provider| {
                request
                    .providers
                    .as_ref()
                    .is_none_or(|selected| selected.contains(provider))
                    && self.supports_provider_target(*provider, request.target)
            })
            .map(|provider| SuggestionSourceStatus {
                provider,
                state: SuggestionSourceState::Ready,
            })
            .collect();
        let result = CommandSuggestionResult {
            candidates: self.suggest(request, cancellation).await?,
            sources,
        };
        if let Some(updates) = updates {
            let _ = updates.try_send(result.clone());
        }
        Ok(result)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BroadcastSessionBinding {
    pub pane_id: PaneId,
    pub session_id: SessionId,
    pub target: CommandHistoryTarget,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BroadcastDeliveryResult {
    pub pane_id: PaneId,
    pub session_id: SessionId,
    pub attempted: bool,
    pub sent: bool,
    pub cancelled: bool,
    pub error_code: Option<PublicErrorCode>,
    pub history_recorded: Option<bool>,
    pub history_skip_reason: Option<String>,
    pub history_error_code: Option<PublicErrorCode>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BroadcastExecutionResult {
    pub analysis: BroadcastAnalysis,
    pub deliveries: Vec<BroadcastDeliveryResult>,
}

enum BroadcastBindings {
    Stable(Vec<BroadcastSessionBinding>),
    Ui(Vec<UiSessionBinding>),
}

#[derive(Clone, Copy)]
struct BroadcastMode {
    history_source: CommandHistorySource,
    sensitive: bool,
}

struct ResolvedBroadcastTarget {
    pane_id: PaneId,
    session_id: SessionId,
    ui_binding: Option<UiSessionBinding>,
}

struct BroadcastDeliveryPlan<'a> {
    analysis: BroadcastAnalysis,
    targets: Vec<ResolvedBroadcastTarget>,
    sessions: &'a [SessionInfo],
    cancellations: &'a [CancellationToken],
    mode: BroadcastMode,
}

#[derive(Clone)]
pub struct CommandsService {
    history: Arc<dyn CommandHistoryRepository>,
    snippets: Arc<dyn SnippetRepository>,
    workflows: Arc<dyn WorkflowRepository>,
    suggestions: Arc<dyn CommandSuggestionProvider>,
    sessions: Arc<dyn SessionService>,
    preferences: Option<PreferencesService>,
    suggestion_feedback: Option<Arc<dyn CommandSuggestionFeedbackRepository>>,
    snippet_preferences: Option<Arc<dyn SnippetPreferenceRepository>>,
    configuration_changes: Option<ConfigurationChangeService>,
    suggestion_settings_preview: SuggestionSettingsPreview,
    command_coordinator: coordinator::SessionCommandCoordinator,
}

#[derive(Clone, Default)]
struct SuggestionSettingsPreview {
    settings: Arc<RwLock<Option<TerminalInlineSuggestionSettings>>>,
}

impl SuggestionSettingsPreview {
    fn update(&self, settings: &TerminalInlineSuggestionSettings) {
        *self
            .settings
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(settings.clone());
    }

    fn current(&self) -> Option<TerminalInlineSuggestionSettings> {
        self.settings
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

fn request_has_remote_provider(
    request: &CommandSuggestionRequest,
    supported: &[SuggestionProviderKind],
) -> bool {
    request.target == CommandHistoryTarget::Ssh
        && request
            .providers
            .as_deref()
            .unwrap_or(supported)
            .iter()
            .copied()
            .any(is_remote_suggestion_provider)
}

fn is_remote_suggestion_provider(provider: SuggestionProviderKind) -> bool {
    matches!(
        provider,
        SuggestionProviderKind::RemotePath
            | SuggestionProviderKind::RemoteCommand
            | SuggestionProviderKind::Git
    )
}

fn restrict_remote_providers_to_persisted_settings(
    request: &mut CommandSuggestionRequest,
    supported: Vec<SuggestionProviderKind>,
    settings: Option<&TerminalInlineSuggestionSettings>,
    runtime_available: bool,
) {
    let remote_enabled = runtime_available
        && request.target == CommandHistoryTarget::Ssh
        && request.remote_host_id.is_some()
        && settings.is_some_and(|settings| {
            settings.remote_probe_enabled
                && settings.remote_refresh == TerminalCommandSuggestionRemoteRefresh::Safe
        });
    let requested = request.providers.take().unwrap_or(supported);
    request.providers = Some(
        requested
            .into_iter()
            .filter(|provider| match provider {
                SuggestionProviderKind::RemotePath => {
                    remote_enabled
                        && settings.is_some_and(|settings| settings.providers.remote_path)
                }
                SuggestionProviderKind::RemoteCommand => {
                    remote_enabled
                        && settings.is_some_and(|settings| settings.providers.remote_command)
                }
                SuggestionProviderKind::Git => {
                    request.target == CommandHistoryTarget::Local
                        || (remote_enabled
                            && settings.is_some_and(|settings| settings.providers.git))
                }
                _ => true,
            })
            .collect(),
    );
}

#[cfg(test)]
#[path = "../tests/unit/suggestion_policy.rs"]
mod suggestion_policy_tests;

impl CommandsService {
    pub fn history_availability(&self) -> CommandHistoryAvailability {
        self.history.availability()
    }

    pub fn older_history_locked(&self) -> bool {
        self.history.older_commands_locked()
    }

    pub fn subscribe_configuration_changes(&self) -> Option<ConfigurationChangeSubscription> {
        self.configuration_changes
            .as_ref()
            .map(ConfigurationChangeService::subscribe)
    }

    pub async fn session_info(&self, session_id: SessionId) -> AppResult<SessionInfo> {
        self.sessions
            .list(SessionFilter::default())
            .await?
            .into_iter()
            .find(|session| session.session_id == session_id)
            .ok_or_else(|| AppError::not_found("The chosen terminal session does not exist"))
    }

    pub fn new_definition_id(&self) -> String {
        uuid::Uuid::new_v4().to_string()
    }

    pub async fn list_ui_sessions(&self) -> AppResult<Vec<SessionInfo>> {
        Ok(self
            .sessions
            .list(SessionFilter::default())
            .await?
            .into_iter()
            .filter(|session| {
                session.lifecycle == SessionLifecycle::Running
                    && matches!(&session.owner, SessionOwner::Ui { .. })
            })
            .collect())
    }

    pub fn new(
        history: Arc<dyn CommandHistoryRepository>,
        snippets: Arc<dyn SnippetRepository>,
        workflows: Arc<dyn WorkflowRepository>,
        suggestions: Arc<dyn CommandSuggestionProvider>,
        sessions: Arc<dyn SessionService>,
    ) -> Self {
        Self {
            history,
            snippets,
            workflows,
            suggestions,
            sessions,
            preferences: None,
            suggestion_feedback: None,
            snippet_preferences: None,
            configuration_changes: None,
            suggestion_settings_preview: SuggestionSettingsPreview::default(),
            command_coordinator: coordinator::SessionCommandCoordinator::default(),
        }
    }

    pub fn with_configuration_changes(mut self, service: ConfigurationChangeService) -> Self {
        self.configuration_changes = Some(service);
        self
    }

    pub fn with_preferences(mut self, service: PreferencesService) -> Self {
        self.preferences = Some(service);
        self
    }

    pub fn update_suggestion_settings(&self, settings: &TerminalInlineSuggestionSettings) {
        self.suggestion_settings_preview.update(settings);
    }

    pub fn with_suggestion_feedback_repository(
        mut self,
        repository: Arc<dyn CommandSuggestionFeedbackRepository>,
    ) -> Self {
        self.suggestion_feedback = Some(repository);
        self
    }

    pub async fn list_history(
        &self,
        mut request: CommandHistoryListRequest,
    ) -> AppResult<Vec<CommandHistoryEntry>> {
        if request
            .query
            .as_ref()
            .is_some_and(|query| query.chars().count() > 4_000)
        {
            return Err(AppError::invalid("The history keyword is too long"));
        }
        request.limit = Some(request.limit.unwrap_or(100).clamp(1, 500));
        self.history.list(request).await
    }

    pub async fn record_history(
        &self,
        request: CommandHistoryRecordRequest,
    ) -> AppResult<CommandHistoryRecordResult> {
        if request.record == Some(false) {
            return Ok(skipped_history("History is off for the current session"));
        }
        let normalized = NormalizedCommandHistory::new(&request.command)
            .map_err(|_| AppError::invalid("The history command is empty or too long"))?;
        validate_history_context(
            request.cwd.as_deref(),
            request.shell.as_deref(),
            &[
                request.session_id.as_ref().map(|value| value.as_str()),
                request.pane_id.as_ref().map(|value| value.as_str()),
                request.tab_id.as_ref().map(|value| value.as_str()),
                request.profile_id.as_deref(),
                request.remote_host_id.as_ref().map(|value| value.as_str()),
            ],
        )
        .map_err(|_| AppError::invalid("The history context is too long"))?;
        if let Some(reason) = normalized.sensitive_skip_reason() {
            return Ok(skipped_history(reason));
        }
        let entry = self
            .history
            .append(CommandHistoryDraft {
                command: normalized.command,
                source: request.source,
                target: request.target,
                session_id: request.session_id,
                pane_id: request.pane_id,
                tab_id: request.tab_id,
                profile_id: request.profile_id,
                remote_host_id: request.remote_host_id,
                cwd: request.cwd,
                shell: request.shell,
            })
            .await?;
        Ok(CommandHistoryRecordResult {
            recorded: true,
            entry: Some(entry),
            skip_reason: None,
        })
    }

    pub async fn delete_history(&self, entry_id: String) -> AppResult<bool> {
        if entry_id.is_empty()
            || entry_id.chars().count() > 160
            || entry_id.chars().any(char::is_control)
        {
            return Err(AppError::invalid("The history record identifier is invalid"));
        }
        self.history.delete(entry_id).await
    }

    pub async fn clear_history(&self, request: CommandHistoryClearRequest) -> AppResult<u64> {
        self.history.clear(request).await
    }

    pub async fn list_snippets(
        &self,
        request: SnippetCatalogListRequest,
    ) -> AppResult<Vec<SnippetCatalogItem>> {
        if request
            .query
            .as_ref()
            .is_some_and(|query| query.chars().count() > 256)
        {
            return Err(AppError::invalid("The snippet keyword is too long"));
        }
        let mut request = request;
        request.limit = Some(
            request
                .limit
                .unwrap_or(100)
                .clamp(1, MAX_SNIPPET_TRANSFER_ITEMS),
        );
        let items = self.snippets.list(request).await?;
        snippet_catalog::decorate_catalog_preferences(self, items).await
    }

    pub async fn save_snippet(
        &self,
        definition: SnippetDefinition,
    ) -> AppResult<SnippetDefinition> {
        definition
            .validate()
            .map_err(|_| AppError::invalid("The snippet definition failed validation"))?;
        self.snippets
            .save_user_versioned(definition, None)
            .await
            .map(|saved| saved.definition)
    }

    pub async fn get_user_snippet(
        &self,
        snippet_id: String,
    ) -> AppResult<Option<SnippetDefinition>> {
        validate_catalog_id(&snippet_id)?;
        self.snippets
            .get_user_versioned(snippet_id)
            .await
            .map(|result| result.map(|saved| saved.definition))
    }

    pub async fn delete_snippet(&self, snippet_id: String) -> AppResult<bool> {
        validate_catalog_id(&snippet_id)?;
        let Some(current) = self.snippets.get_user_versioned(snippet_id.clone()).await? else {
            return Ok(false);
        };
        let revision = current
            .revision
            .ok_or_else(|| AppError::conflict("The snippet has no revision and cannot be deleted safely"))?;
        self.snippets
            .delete_user_versioned(snippet_id, revision)
            .await
    }

    pub async fn list_workflows(
        &self,
        request: WorkflowListRequest,
    ) -> AppResult<Vec<CommandWorkflow>> {
        if request
            .query
            .as_ref()
            .is_some_and(|query| query.chars().count() > 256)
        {
            return Err(AppError::invalid("The workflow keyword is too long"));
        }
        self.workflows.list(request).await
    }

    pub async fn get_workflow(&self, workflow_id: String) -> AppResult<Option<CommandWorkflow>> {
        validate_catalog_id(&workflow_id)?;
        self.workflows
            .get_versioned(workflow_id)
            .await
            .map(|result| result.map(|saved| saved.definition))
    }

    pub async fn save_workflow(&self, workflow: CommandWorkflow) -> AppResult<CommandWorkflow> {
        let steps: Vec<_> = workflow
            .steps
            .iter()
            .map(|step| WorkflowStepInput {
                id: Some(step.id.clone()),
                title: step.title.clone(),
                command: step.command.clone(),
                description: step.description.clone(),
                scope: step.scope,
                requires_confirmation: step.requires_confirmation,
            })
            .collect();
        validate_workflow(
            &workflow.title,
            workflow.description.as_deref(),
            &workflow.tags,
            &steps,
        )
        .map_err(|_| AppError::invalid("The workflow definition failed validation"))?;
        self.workflows
            .save_versioned(workflow, None)
            .await
            .map(|saved| saved.definition)
    }

    pub async fn update_workflow(
        &self,
        request: WorkflowUpdateRequest,
    ) -> AppResult<CommandWorkflow> {
        validate_workflow(
            &request.title,
            request.description.as_deref(),
            &request.tags,
            &request.steps,
        )
        .map_err(|_| AppError::invalid("The workflow definition failed validation"))?;
        let current = self
            .workflows
            .get_versioned(request.id.clone())
            .await?
            .ok_or_else(|| AppError::not_found("The workflow does not exist"))?;
        if request.steps.iter().any(|input| {
            input
                .id
                .as_deref()
                .is_some_and(|id| !current.definition.steps.iter().any(|step| step.id == id))
        }) {
            return Err(AppError::invalid("The workflow step identifier does not belong to the current definition"));
        }
        let workflow = apply_workflow_update(current.definition, request)?;
        self.workflows
            .save_versioned(workflow, current.revision)
            .await
            .map(|saved| saved.definition)
    }

    pub async fn delete_workflow(&self, workflow_id: String) -> AppResult<bool> {
        validate_catalog_id(&workflow_id)?;
        let Some(current) = self.workflows.get_versioned(workflow_id.clone()).await? else {
            return Ok(false);
        };
        let revision = current
            .revision
            .ok_or_else(|| AppError::conflict("The workflow has no revision and cannot be deleted safely"))?;
        self.workflows.delete_versioned(workflow_id, revision).await
    }

    pub async fn suggestions(
        &self,
        mut request: CommandSuggestionRequest,
        cancellation: CancellationToken,
    ) -> AppResult<Vec<CommandSuggestionCandidate>> {
        if request.input.chars().count() > 4_000 {
            return Err(AppError::invalid("The suggestion input is too long"));
        }

        if let Some(preferences) = &self.preferences {
            let supported = self.suggestions.supported_providers();
            if request_has_remote_provider(&request, &supported) {
                let runtime_available = preferences.recovery_state().mode
                    == dustterm_domain::preferences::ConfigurationMode::ReadWrite;
                let settings = if runtime_available {
                    Some(
                        preferences
                            .load_settings()
                            .await?
                            .settings
                            .terminal
                            .inline_suggestion,
                    )
                } else {
                    None
                };
                restrict_remote_providers_to_persisted_settings(
                    &mut request,
                    supported,
                    settings.as_ref(),
                    runtime_available,
                );
            }
        }
        self.suggestions.suggest(request, cancellation).await
    }

    pub async fn record_suggestion_feedback(
        &self,
        mut request: CommandSuggestionFeedbackRequest,
    ) -> AppResult<CommandSuggestionFeedbackOutcome> {
        if request.provider == SuggestionProviderKind::Snippet {
            let snippet_id = request
                .source_id
                .as_deref()
                .filter(|value| valid_feedback_source_id(value))
                .unwrap_or("unknown");
            request.input = "@snippet".to_owned();
            request.replacement_text = format!("@snippet:{snippet_id}");
        } else if input_is_sensitive(&request.input)
            || input_is_sensitive(&request.replacement_text)
        {
            return Ok(CommandSuggestionFeedbackOutcome::SkippedSensitive);
        }
        if request.input.chars().count() > 4_000
            || request.replacement_text.chars().count() > 4_000
            || request.input.contains('\0')
            || request.replacement_text.contains('\0')
        {
            return Ok(CommandSuggestionFeedbackOutcome::SkippedSensitive);
        }
        let repository = self
            .suggestion_feedback
            .as_ref()
            .ok_or_else(|| AppError::capability_not_supported("The command suggestion feedback store is not set up"))?;
        repository.record_feedback(request).await?;
        Ok(CommandSuggestionFeedbackOutcome::Recorded)
    }

    pub async fn prune_suggestion_data(&self) -> AppResult<CommandSuggestionRetentionResult> {
        let preferences = self
            .preferences
            .as_ref()
            .ok_or_else(|| AppError::capability_not_supported("Suggestion retention has no settings reader port"))?;
        let repository = self
            .suggestion_feedback
            .as_ref()
            .ok_or_else(|| AppError::capability_not_supported("Suggestion retention has no history store port"))?;
        let settings = preferences
            .load_settings()
            .await?
            .settings
            .terminal
            .inline_suggestion;
        repository
            .prune_expired(
                settings.feedback_retention_days,
                settings.audit_retention_days,
            )
            .await
    }

    pub async fn broadcast(
        &self,
        command: String,
        targets: Vec<BroadcastTarget>,
        bindings: Vec<BroadcastSessionBinding>,
        confirmed: bool,
        cancellation: CancellationToken,
    ) -> AppResult<BroadcastExecutionResult> {
        self.broadcast_inner(
            command,
            targets,
            BroadcastBindings::Stable(bindings),
            confirmed,
            &[cancellation],
            BroadcastMode {
                history_source: CommandHistorySource::Broadcast,
                sensitive: false,
            },
        )
        .await
    }

    async fn broadcast_inner(
        &self,
        command: String,
        targets: Vec<BroadcastTarget>,
        bindings: BroadcastBindings,
        confirmed: bool,
        cancellations: &[CancellationToken],
        mode: BroadcastMode,
    ) -> AppResult<BroadcastExecutionResult> {
        let binding_count = match &bindings {
            BroadcastBindings::Stable(bindings) => bindings.len(),
            BroadcastBindings::Ui(bindings) => bindings.len(),
        };
        if targets.is_empty() || targets.len() > 64 || binding_count != targets.len() {
            return Err(AppError::invalid("The number of broadcast targets is invalid"));
        }
        let mut analysis = BroadcastAnalysis::analyze(&command, targets);
        if !analysis.is_sendable() {
            return Err(AppError::invalid("The broadcast command or target is empty"));
        }
        if analysis.requires_confirmation && !confirmed {
            return Err(AppError::conflict("The broadcast needs your confirmation"));
        }
        if matches!(&bindings, BroadcastBindings::Ui(_)) {
            analysis.command = command;
            analysis.data = format!("{}\r", analysis.command);
        }
        validate_broadcast_binding_shape(&analysis, &bindings)?;
        let sessions = self.sessions.list(SessionFilter::default()).await?;
        let resolved = resolve_broadcast_targets(&analysis, &bindings, &sessions)?;
        self.deliver_broadcast_targets(BroadcastDeliveryPlan {
            analysis,
            targets: resolved,
            sessions: &sessions,
            cancellations,
            mode,
        })
        .await
    }

    async fn deliver_broadcast_targets(
        &self,
        plan: BroadcastDeliveryPlan<'_>,
    ) -> AppResult<BroadcastExecutionResult> {
        let mut deliveries = Vec::with_capacity(plan.targets.len());
        for target in plan.targets {
            let cancelled = plan
                .cancellations
                .iter()
                .any(CancellationToken::is_cancelled);
            if cancelled {
                deliveries.push(BroadcastDeliveryResult {
                    pane_id: target.pane_id,
                    session_id: target.session_id,
                    attempted: false,
                    sent: false,
                    cancelled: true,
                    error_code: None,
                    history_recorded: None,
                    history_skip_reason: None,
                    history_error_code: None,
                });
                continue;
            }
            let session = plan
                .sessions
                .iter()
                .find(|session| session.session_id == target.session_id)
                .ok_or_else(|| AppError::not_found("A broadcast terminal session does not exist"))?;
            let result = match &target.ui_binding {
                Some(binding) => self
                    .sessions
                    .submit_ui_snippet_command_line(UiSnippetCommandLineRequest {
                        binding: binding.clone(),
                        command: plan.analysis.command.clone(),
                    })
                    .await
                    .map(|_| ()),
                None => {
                    self.sessions
                        .write(
                            target.session_id.clone(),
                            plan.analysis.data.as_bytes().to_vec(),
                        )
                        .await
                }
            };
            let (sent, error_code) = match result {
                Ok(()) => (true, None),
                Err(error) => (false, Some(error.public_code())),
            };
            let (history_recorded, history_skip_reason, history_error_code) =
                if sent && plan.mode.sensitive {
                    (
                        Some(false),
                        Some("Sensitive snippets are not written to the command history".to_owned()),
                        None,
                    )
                } else if sent {
                    match self
                        .record_history(CommandHistoryRecordRequest {
                            command: plan.analysis.command.clone(),
                            source: plan.mode.history_source,
                            target: execution::history_target(&session.target),
                            record: Some(true),
                            session_id: Some(session.session_id.clone()),
                            pane_id: execution::owner_pane(&session.owner),
                            tab_id: execution::owner_tab(&session.owner),
                            profile_id: None,
                            remote_host_id: execution::target_host(&session.target),
                            cwd: execution::target_cwd(&session.target),
                            shell: execution::local_shell(&session.target),
                        })
                        .await
                    {
                        Ok(result) => (Some(result.recorded), result.skip_reason, None),
                        Err(error) => (None, None, Some(error.public_code())),
                    }
                } else {
                    (None, None, None)
                };
            deliveries.push(BroadcastDeliveryResult {
                pane_id: target.pane_id,
                session_id: target.session_id,
                attempted: true,
                sent,
                cancelled: false,
                error_code,
                history_recorded,
                history_skip_reason,
                history_error_code,
            });
        }
        Ok(BroadcastExecutionResult {
            analysis: plan.analysis,
            deliveries,
        })
    }

    pub async fn broadcast_with_cancellation(
        &self,
        command: String,
        targets: Vec<BroadcastTarget>,
        bindings: Vec<BroadcastSessionBinding>,
        confirmed: bool,
        user_cancellation: CancellationToken,
        application_cancellation: CancellationToken,
    ) -> AppResult<BroadcastExecutionResult> {
        let cancellation = CancellationToken::new();
        if user_cancellation.is_cancelled() || application_cancellation.is_cancelled() {
            cancellation.cancel();
        }
        let cancellation_sources = [
            cancellation.clone(),
            user_cancellation.clone(),
            application_cancellation.clone(),
        ];
        let mut operation = Box::pin(self.broadcast_inner(
            command,
            targets,
            BroadcastBindings::Stable(bindings),
            confirmed,
            &cancellation_sources,
            BroadcastMode {
                history_source: CommandHistorySource::Broadcast,
                sensitive: false,
            },
        ));
        tokio::select! {
            result = &mut operation => return result,
            _ = user_cancellation.cancelled() => {},
            _ = application_cancellation.cancelled() => {},
        }
        cancellation.cancel();
        operation.await
    }

    pub async fn broadcast_snippet_with_cancellation(
        &self,
        snippet: SnippetRenderResult,
        targets: Vec<BroadcastTarget>,
        bindings: Vec<UiSessionBinding>,
        user_cancellation: CancellationToken,
        application_cancellation: CancellationToken,
    ) -> AppResult<BroadcastExecutionResult> {
        let cancellation = CancellationToken::new();
        if user_cancellation.is_cancelled() || application_cancellation.is_cancelled() {
            cancellation.cancel();
        }
        let cancellation_sources = [
            cancellation.clone(),
            user_cancellation.clone(),
            application_cancellation.clone(),
        ];
        let mut operation = Box::pin(self.broadcast_inner(
            snippet.command,
            targets,
            BroadcastBindings::Ui(bindings),
            true,
            &cancellation_sources,
            BroadcastMode {
                history_source: CommandHistorySource::Snippet,
                sensitive: snippet.sensitive,
            },
        ));
        tokio::select! {
            result = &mut operation => return result,
            _ = user_cancellation.cancelled() => {},
            _ = application_cancellation.cancelled() => {},
        }
        cancellation.cancel();
        operation.await
    }
}

fn skipped_history(reason: &str) -> CommandHistoryRecordResult {
    CommandHistoryRecordResult {
        recorded: false,
        entry: None,
        skip_reason: Some(reason.to_owned()),
    }
}

fn validate_catalog_id(value: &str) -> AppResult<()> {
    if value.trim().is_empty()
        || value.chars().count() > 160
        || value
            .chars()
            .any(|character| character.is_control() || matches!(character, '/' | '\\'))
    {
        Err(AppError::invalid("The directory identifier is invalid"))
    } else {
        Ok(())
    }
}

fn validate_broadcast_bindings(
    analysis: &BroadcastAnalysis,
    bindings: &[BroadcastSessionBinding],
) -> AppResult<()> {
    for target in &analysis.targets {
        let count = bindings
            .iter()
            .filter(|binding| binding.pane_id == target.pane_id && binding.target == target.target)
            .count();
        if count != 1 {
            return Err(AppError::invalid("A broadcast pane binding is missing or duplicated"));
        }
    }
    if bindings.iter().any(|binding| {
        !analysis
            .targets
            .iter()
            .any(|target| target.pane_id == binding.pane_id)
    }) {
        return Err(AppError::invalid("The broadcast contains a pane that was not analysed"));
    }
    Ok(())
}

fn validate_broadcast_binding_shape(
    analysis: &BroadcastAnalysis,
    bindings: &BroadcastBindings,
) -> AppResult<()> {
    match bindings {
        BroadcastBindings::Stable(bindings) => validate_broadcast_bindings(analysis, bindings),
        BroadcastBindings::Ui(bindings) => {
            if bindings
                .iter()
                .any(|binding| !matches!(&binding.owner, SessionOwner::Ui { .. }))
            {
                return Err(AppError::invalid("A snippet broadcast can use only visible panes"));
            }
            for target in &analysis.targets {
                let count = bindings
                    .iter()
                    .filter(|binding| {
                        matches!(
                            &binding.owner,
                            SessionOwner::Ui { pane_id, .. } if pane_id == &target.pane_id
                        )
                    })
                    .count();
                if count != 1 {
                    return Err(AppError::invalid("A snippet broadcast pane binding is missing or duplicated"));
                }
            }
            if bindings.iter().any(|binding| {
                let SessionOwner::Ui { pane_id, .. } = &binding.owner else {
                    return true;
                };
                !analysis
                    .targets
                    .iter()
                    .any(|target| target.pane_id == *pane_id)
            }) {
                return Err(AppError::invalid("The snippet broadcast contains a pane that was not selected"));
            }
            Ok(())
        }
    }
}

fn resolve_broadcast_sessions(
    analysis: &BroadcastAnalysis,
    bindings: &[BroadcastSessionBinding],
    sessions: &[SessionInfo],
) -> AppResult<Vec<(PaneId, SessionId)>> {
    analysis
        .targets
        .iter()
        .map(|target| {
            let binding = bindings
                .iter()
                .find(|binding| binding.pane_id == target.pane_id)
                .ok_or_else(|| AppError::not_found("The broadcast pane binding expired"))?;
            let session = sessions
                .iter()
                .find(|session| session.session_id == binding.session_id)
                .ok_or_else(|| AppError::not_found("A broadcast terminal session does not exist"))?;
            let owned_by_pane = matches!(
                &session.owner,
                SessionOwner::Ui { pane_id, .. } if pane_id == &binding.pane_id
            );
            if !owned_by_pane
                || session.lifecycle != SessionLifecycle::Running
                || !target_matches_session(target.target, &session.target)
            {
                return Err(AppError::conflict("A broadcast terminal target changed"));
            }
            Ok((binding.pane_id.clone(), binding.session_id.clone()))
        })
        .collect()
}

fn resolve_broadcast_targets(
    analysis: &BroadcastAnalysis,
    bindings: &BroadcastBindings,
    sessions: &[SessionInfo],
) -> AppResult<Vec<ResolvedBroadcastTarget>> {
    match bindings {
        BroadcastBindings::Stable(bindings) => {
            resolve_broadcast_sessions(analysis, bindings, sessions).map(|targets| {
                targets
                    .into_iter()
                    .map(|(pane_id, session_id)| ResolvedBroadcastTarget {
                        pane_id,
                        session_id,
                        ui_binding: None,
                    })
                    .collect()
            })
        }
        BroadcastBindings::Ui(bindings) => analysis
            .targets
            .iter()
            .map(|target| {
                let binding = bindings
                    .iter()
                    .find(|binding| {
                        matches!(
                            &binding.owner,
                            SessionOwner::Ui { pane_id, .. } if pane_id == &target.pane_id
                        )
                    })
                    .ok_or_else(|| AppError::not_found("The snippet broadcast pane binding expired"))?;
                let session = sessions
                    .iter()
                    .find(|session| session.session_id == binding.session_id)
                    .ok_or_else(|| AppError::not_found("A snippet broadcast terminal session does not exist"))?;
                if session.owner != binding.owner
                    || session.lifecycle != SessionLifecycle::Running
                    || !target_matches_session(target.target, &session.target)
                {
                    return Err(AppError::conflict("A snippet broadcast terminal target changed"));
                }
                Ok(ResolvedBroadcastTarget {
                    pane_id: target.pane_id.clone(),
                    session_id: binding.session_id.clone(),
                    ui_binding: Some(binding.clone()),
                })
            })
            .collect(),
    }
}

fn target_matches_session(expected: CommandHistoryTarget, actual: &SessionTarget) -> bool {
    matches!(
        (expected, actual),
        (CommandHistoryTarget::Local, SessionTarget::Local(_))
            | (CommandHistoryTarget::Ssh, SessionTarget::Ssh(_))
            | (CommandHistoryTarget::Telnet, SessionTarget::Telnet(_))
            | (CommandHistoryTarget::Serial, SessionTarget::Serial(_))
            | (CommandHistoryTarget::Container, SessionTarget::Container(_))
    )
}

fn apply_workflow_update(
    mut current: CommandWorkflow,
    request: WorkflowUpdateRequest,
) -> AppResult<CommandWorkflow> {
    let mut steps = Vec::with_capacity(request.steps.len());
    for (index, input) in request.steps.into_iter().enumerate() {
        let existing = input
            .id
            .as_deref()
            .and_then(|id| current.steps.iter().find(|step| step.id == id));
        let id = existing.map_or_else(|| uuid::Uuid::new_v4().to_string(), |step| step.id.clone());
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .to_string();
        steps.push(dustterm_domain::commands::CommandWorkflowStep {
            id,
            title: input.title,
            command: input.command,
            description: input.description,
            scope: input.scope,
            requires_confirmation: input.requires_confirmation,
            sort_order: index as i64,
            created_at: existing.map_or_else(|| now.clone(), |step| step.created_at.clone()),
            updated_at: now,
        });
    }
    current.title = request.title;
    current.description = request.description;
    current.tags = request.tags;
    current.scope = request.scope;
    current.sort_order = request.sort_order;
    current.steps = steps;
    current.updated_at = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .to_string();
    Ok(current)
}

fn input_is_sensitive(input: &str) -> bool {
    match NormalizedCommandHistory::new(input) {
        Ok(normalized) => normalized.sensitive_skip_reason().is_some(),
        Err(_) => true,
    }
}

fn valid_feedback_source_id(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.len() <= 160
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}
