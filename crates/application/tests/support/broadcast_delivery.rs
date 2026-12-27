
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    sync::{Arc, Mutex},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    commands::{
        CommandHistoryAvailability, CommandHistoryClearRequest, CommandHistoryDraft,
        CommandHistoryRepository, CommandSuggestionProvider, CommandsService,
        SnippetImportBatchRequest, SnippetImportBatchState, SnippetRepository,
        VersionedCommandDefinition, WorkflowRepository,
    },
    sessions::{
        CreateSessionRequest, PlainTextSnapshot, PlainTextSnapshotRequest, RenderSnapshot,
        RenderSnapshotRequest, ScrollRequest, SessionDeadline, SessionFilter,
        SessionRuntimeMetadata, SessionService, SessionSubscription, ShellCommandOutcome,
        ShellCommandRequest, TerminalCommandAvailability, TerminalCommandContext,
        TerminalCommandUnavailableReason, TerminalInputEvent, TerminalPalette,
        TerminalSearchRequest, TerminalSearchResult, TerminalSelection, UiCommandLineRequest,
        UiSessionBinding, UiSnippetCommandLineRequest,
    },
};
use dustterm_domain::{
    commands::{
        CommandHistoryEntry, CommandHistoryListRequest, CommandHistoryTarget,
        CommandSuggestionCandidate, CommandSuggestionRequest, CommandWorkflow, SnippetCatalogItem,
        SnippetCatalogListRequest, SnippetCatalogOrigin, SnippetDefinition, SuggestionProviderKind,
        WorkflowListRequest,
    },
    identity::{PaneId, SessionId, TabId},
    preferences::ConfigRevision,
    sessions::{
        LocalSessionTarget, SessionInfo, SessionLifecycle, SessionOwner, SessionTarget,
        TerminalSize,
    },
};
use tokio_util::sync::CancellationToken;

fn unused_port<T>() -> AppResult<T> {
    Err(AppError::unsupported(
        "broadcast delivery fixture received an unrelated port call",
    ))
}

struct BroadcastHistory(Arc<Mutex<usize>>);

#[async_trait]
impl CommandHistoryRepository for BroadcastHistory {
    fn availability(&self) -> CommandHistoryAvailability {
        CommandHistoryAvailability::Available
    }

    async fn list(
        &self,
        _request: CommandHistoryListRequest,
    ) -> AppResult<Vec<CommandHistoryEntry>> {
        unused_port()
    }

    async fn append(&self, draft: CommandHistoryDraft) -> AppResult<CommandHistoryEntry> {
        *self
            .0
            .lock()
            .expect("broadcast history counter should not be poisoned") += 1;
        Ok(CommandHistoryEntry {
            id: "broadcast-test-history".to_owned(),
            command: draft.command,
            source: draft.source,
            target: draft.target,
            session_id: draft.session_id,
            pane_id: draft.pane_id,
            tab_id: draft.tab_id,
            profile_id: draft.profile_id,
            remote_host_id: draft.remote_host_id,
            cwd: draft.cwd,
            shell: draft.shell,
            created_at: "2026-10-22T00:00:00Z".to_owned(),
        })
    }

    async fn delete(&self, _entry_id: String) -> AppResult<bool> {
        unused_port()
    }

    async fn clear(&self, _request: CommandHistoryClearRequest) -> AppResult<u64> {
        unused_port()
    }
}

struct UnusedSnippets;

#[async_trait]
impl SnippetRepository for UnusedSnippets {
    async fn list(
        &self,
        _request: SnippetCatalogListRequest,
    ) -> AppResult<Vec<SnippetCatalogItem>> {
        unused_port()
    }

    async fn catalog_identity_exists(
        &self,
        _origin: SnippetCatalogOrigin,
        _snippet_id: String,
    ) -> AppResult<bool> {
        unused_port()
    }

    async fn commit_import_batch(
        &self,
        _request: SnippetImportBatchRequest,
    ) -> AppResult<SnippetImportBatchState> {
        unused_port()
    }

    async fn import_batch_status(&self, _batch_id: String) -> AppResult<SnippetImportBatchState> {
        unused_port()
    }

    async fn get_user(&self, _snippet_id: String) -> AppResult<Option<SnippetDefinition>> {
        unused_port()
    }

    async fn save_user(&self, _definition: SnippetDefinition) -> AppResult<SnippetDefinition> {
        unused_port()
    }

    async fn delete_user(&self, _snippet_id: String) -> AppResult<bool> {
        unused_port()
    }

    async fn get_user_versioned(
        &self,
        _snippet_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<SnippetDefinition>>> {
        unused_port()
    }

    async fn save_user_versioned(
        &self,
        _definition: SnippetDefinition,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<SnippetDefinition>> {
        unused_port()
    }

    async fn delete_user_versioned(
        &self,
        _snippet_id: String,
        _expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        unused_port()
    }
}

struct UnusedWorkflows;

#[async_trait]
impl WorkflowRepository for UnusedWorkflows {
    async fn list(&self, _request: WorkflowListRequest) -> AppResult<Vec<CommandWorkflow>> {
        unused_port()
    }

    async fn get(&self, _workflow_id: String) -> AppResult<Option<CommandWorkflow>> {
        unused_port()
    }

    async fn save(&self, _workflow: CommandWorkflow) -> AppResult<CommandWorkflow> {
        unused_port()
    }

    async fn delete(&self, _workflow_id: String) -> AppResult<bool> {
        unused_port()
    }

    async fn get_versioned(
        &self,
        _workflow_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<CommandWorkflow>>> {
        unused_port()
    }

    async fn save_versioned(
        &self,
        _workflow: CommandWorkflow,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<CommandWorkflow>> {
        unused_port()
    }

    async fn delete_versioned(
        &self,
        _workflow_id: String,
        _expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        unused_port()
    }
}

struct UnusedSuggestions;

#[async_trait]
impl CommandSuggestionProvider for UnusedSuggestions {
    fn supported_providers(&self) -> Vec<SuggestionProviderKind> {
        Vec::new()
    }

    async fn suggest(
        &self,
        _request: CommandSuggestionRequest,
        _cancellation: CancellationToken,
    ) -> AppResult<Vec<CommandSuggestionCandidate>> {
        Ok(Vec::new())
    }
}

pub(crate) enum WriteAction {
    Succeed,
    OutcomeUnknown,
    CancelThenSucceed(CancellationToken),
}

pub(crate) struct BroadcastSessions {
    sessions: Vec<SessionInfo>,
    actions: Mutex<VecDeque<WriteAction>>,
    writes: Mutex<Vec<SessionId>>,
    list_calls: Mutex<usize>,
    snippet_submissions: Mutex<Vec<UiSnippetCommandLineRequest>>,
    history_writes: Arc<Mutex<usize>>,
}

impl BroadcastSessions {
    pub(crate) fn new(
        sessions: Vec<SessionInfo>,
        actions: impl IntoIterator<Item = WriteAction>,
    ) -> Self {
        Self {
            sessions,
            actions: Mutex::new(actions.into_iter().collect()),
            writes: Mutex::new(Vec::new()),
            list_calls: Mutex::new(0),
            snippet_submissions: Mutex::new(Vec::new()),
            history_writes: Arc::new(Mutex::new(0)),
        }
    }

    pub(crate) fn writes(&self) -> Vec<SessionId> {
        self.writes
            .lock()
            .expect("broadcast fixture mutex should not be poisoned")
            .clone()
    }

    pub(crate) fn list_calls(&self) -> usize {
        *self
            .list_calls
            .lock()
            .expect("broadcast fixture mutex should not be poisoned")
    }

    pub(crate) fn snippet_submissions(&self) -> Vec<UiSnippetCommandLineRequest> {
        self.snippet_submissions
            .lock()
            .expect("snippet submission mutex should not be poisoned")
            .clone()
    }

    pub(crate) fn history_writes(&self) -> usize {
        *self
            .history_writes
            .lock()
            .expect("broadcast history counter should not be poisoned")
    }
}

#[async_trait]
impl SessionService for BroadcastSessions {
    async fn create(&self, _request: CreateSessionRequest) -> AppResult<SessionInfo> {
        unused_port()
    }

    async fn create_cancellable(
        &self,
        _request: CreateSessionRequest,
        _cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        unused_port()
    }

    async fn list(&self, _filter: SessionFilter) -> AppResult<Vec<SessionInfo>> {
        *self
            .list_calls
            .lock()
            .expect("broadcast fixture mutex should not be poisoned") += 1;
        Ok(self.sessions.clone())
    }

    async fn runtime_metadata(&self, _session_id: SessionId) -> AppResult<SessionRuntimeMetadata> {
        unused_port()
    }

    async fn write(&self, session_id: SessionId, _bytes: Vec<u8>) -> AppResult<()> {
        self.writes
            .lock()
            .expect("broadcast fixture mutex should not be poisoned")
            .push(session_id);
        let action = self
            .actions
            .lock()
            .expect("broadcast fixture mutex should not be poisoned")
            .pop_front()
            .unwrap_or(WriteAction::OutcomeUnknown);
        match action {
            WriteAction::Succeed => Ok(()),
            WriteAction::OutcomeUnknown => Err(AppError::outcome_unknown(
                "broadcast terminal write outcome is unknown",
            )),
            WriteAction::CancelThenSucceed(cancellation) => {
                cancellation.cancel();
                tokio::task::yield_now().await;
                Ok(())
            }
        }
    }

    async fn write_input(
        &self,
        _session_id: SessionId,
        _event: TerminalInputEvent,
    ) -> AppResult<()> {
        unused_port()
    }

    async fn submit_ui_command_line(
        &self,
        _request: UiCommandLineRequest,
    ) -> AppResult<dustterm_application::sessions::TerminalCommandContext> {
        unused_port()
    }

    async fn submit_ui_snippet_command_line(
        &self,
        request: UiSnippetCommandLineRequest,
    ) -> AppResult<TerminalCommandContext> {
        self.writes
            .lock()
            .expect("broadcast write mutex should not be poisoned")
            .push(request.binding.session_id.clone());
        self.snippet_submissions
            .lock()
            .expect("snippet submission mutex should not be poisoned")
            .push(request.clone());
        let action = self
            .actions
            .lock()
            .expect("broadcast action mutex should not be poisoned")
            .pop_front()
            .unwrap_or(WriteAction::OutcomeUnknown);
        match action {
            WriteAction::Succeed | WriteAction::CancelThenSucceed(_) => {
                Ok(TerminalCommandContext {
                    session_id: request.binding.session_id,
                    owner: request.binding.owner,
                    session_generation: request.binding.session_generation,
                    prompt_epoch: 0,
                    input_generation: 0,
                    shell_dialect: dustterm_domain::connections::RemoteShellDialect::Unknown,
                    prompt_ready: false,
                    prompt_line_empty: false,
                    alternate_screen: false,
                    screen_epoch: 0,
                    availability: TerminalCommandAvailability::Unavailable(
                        TerminalCommandUnavailableReason::PromptNotReady,
                    ),
                })
            }
            WriteAction::OutcomeUnknown => Err(AppError::outcome_unknown(
                "snippet terminal write outcome is unknown",
            )),
        }
    }

    async fn resize(&self, _session_id: SessionId, _size: TerminalSize) -> AppResult<()> {
        unused_port()
    }

    async fn render_snapshot(
        &self,
        _session_id: SessionId,
        _request: RenderSnapshotRequest,
    ) -> AppResult<RenderSnapshot> {
        unused_port()
    }

    async fn set_palette(
        &self,
        _session_id: SessionId,
        _palette: TerminalPalette,
    ) -> AppResult<()> {
        unused_port()
    }

    async fn set_scrollback_limit(
        &self,
        _session_id: SessionId,
        _lines: usize,
    ) -> AppResult<usize> {
        unused_port()
    }

    async fn plaintext_snapshot(
        &self,
        _session_id: SessionId,
        _request: PlainTextSnapshotRequest,
    ) -> AppResult<PlainTextSnapshot> {
        unused_port()
    }

    async fn scroll(&self, _session_id: SessionId, _request: ScrollRequest) -> AppResult<()> {
        unused_port()
    }

    async fn scroll_ui(
        &self,
        _binding: UiSessionBinding,
        _request: ScrollRequest,
    ) -> AppResult<()> {
        unused_port()
    }

    async fn set_selection(
        &self,
        _session_id: SessionId,
        _selection: Option<TerminalSelection>,
    ) -> AppResult<()> {
        unused_port()
    }

    async fn selected_text(&self, _session_id: SessionId) -> AppResult<Option<String>> {
        unused_port()
    }

    async fn search(
        &self,
        _session_id: SessionId,
        _request: TerminalSearchRequest,
    ) -> AppResult<TerminalSearchResult> {
        unused_port()
    }

    async fn reconnect_cancellable(
        &self,
        _session_id: SessionId,
        _cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        unused_port()
    }

    async fn close(&self, _session_id: SessionId) -> AppResult<()> {
        unused_port()
    }

    async fn close_until(
        &self,
        _session_id: SessionId,
        _deadline: SessionDeadline,
    ) -> AppResult<()> {
        unused_port()
    }

    async fn close_all(&self) -> AppResult<()> {
        unused_port()
    }

    async fn subscribe(&self, _session_id: SessionId) -> AppResult<SessionSubscription> {
        unused_port()
    }

    async fn execute_shell_command(
        &self,
        _request: ShellCommandRequest,
        _cancellation: CancellationToken,
    ) -> AppResult<ShellCommandOutcome> {
        unused_port()
    }
}

pub(crate) fn commands_service(sessions: Arc<BroadcastSessions>) -> CommandsService {
    CommandsService::new(
        Arc::new(BroadcastHistory(Arc::clone(&sessions.history_writes))),
        Arc::new(UnusedSnippets),
        Arc::new(UnusedWorkflows),
        Arc::new(UnusedSuggestions),
        sessions,
    )
}

pub(crate) fn ui_session(session_id: SessionId, tab_id: TabId, pane_id: PaneId) -> SessionInfo {
    SessionInfo {
        session_id,
        target: SessionTarget::Local(LocalSessionTarget {
            program: OsString::from("test-shell"),
            args: Vec::new(),
            working_directory: None,
            environment: BTreeMap::new(),
        }),
        owner: SessionOwner::Ui { tab_id, pane_id },
        size: TerminalSize::default(),
        lifecycle: SessionLifecycle::Running,
        exit_status: None,
    }
}

pub(crate) fn target_and_binding(
    session_id: SessionId,
    pane_id: PaneId,
    target: CommandHistoryTarget,
    title: &str,
) -> (
    dustterm_domain::commands::BroadcastTarget,
    dustterm_application::commands::BroadcastSessionBinding,
) {
    (
        dustterm_domain::commands::BroadcastTarget {
            pane_id: pane_id.clone(),
            title: title.to_owned(),
            target,
        },
        dustterm_application::commands::BroadcastSessionBinding {
            pane_id,
            session_id,
            target,
        },
    )
}
