use super::*;
use crate::{
    AppError, AppResult,
    commands::{
        CommandHistoryAvailability, CommandHistoryClearRequest, CommandHistoryDraft,
        CommandHistoryRepository, CommandSuggestionProvider, SnippetImportBatchRequest,
        SnippetImportBatchState, SnippetRepository, VersionedCommandDefinition, WorkflowRepository,
    },
    sessions::{
        CreateSessionRequest, PlainTextSnapshot, PlainTextSnapshotRequest, RenderSnapshot,
        RenderSnapshotRequest, SessionChange, SessionChangeKind, SessionFilter,
        SessionRuntimeMetadata, SessionService, SessionSubscription, ShellCommandOutcome,
        ShellCommandRequest, TerminalCommandContext, TerminalSearchRequest, TerminalSearchResult,
        TerminalSelection, TerminalWriteReceipt, UiCommandLineRequest, UiSessionBinding,
        UiTerminalCommandSubmissionReceipt, UiTerminalCommandSubmissionRequest,
    },
};
use async_trait::async_trait;
use dustterm_domain::{
    commands::{
        CommandHistoryEntry, CommandHistoryListRequest, CommandSuggestionCandidate,
        CommandSuggestionRequest, CommandWorkflow, SnippetCatalogItem, SnippetCatalogListRequest,
        SnippetCatalogOrigin, SnippetDefinition, SuggestionProviderKind, WorkflowListRequest,
    },
    identity::SessionId,
    preferences::ConfigRevision,
    sessions::{SessionInfo, TerminalSize},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct CapturingHistoryRepository {
    drafts: Mutex<Vec<CommandHistoryDraft>>,
    append_error: Mutex<Option<AppError>>,
}

impl CapturingHistoryRepository {
    fn drafts(&self) -> Vec<CommandHistoryDraft> {
        self.drafts
            .lock()
            .expect("history test mutex should not be poisoned")
            .clone()
    }
}

#[async_trait]
impl CommandHistoryRepository for CapturingHistoryRepository {
    fn availability(&self) -> CommandHistoryAvailability {
        CommandHistoryAvailability::Available
    }

    async fn list(
        &self,
        _request: CommandHistoryListRequest,
    ) -> AppResult<Vec<CommandHistoryEntry>> {
        Ok(Vec::new())
    }

    async fn append(&self, draft: CommandHistoryDraft) -> AppResult<CommandHistoryEntry> {
        if let Some(error) = self
            .append_error
            .lock()
            .expect("history test mutex should not be poisoned")
            .take()
        {
            return Err(error);
        }
        self.drafts
            .lock()
            .expect("history test mutex should not be poisoned")
            .push(draft.clone());
        Ok(CommandHistoryEntry {
            id: "history-test-entry".to_owned(),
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
            created_at: "2026-10-17T00:00:00Z".to_owned(),
        })
    }

    async fn delete(&self, _entry_id: String) -> AppResult<bool> {
        Ok(false)
    }

    async fn clear(&self, _request: CommandHistoryClearRequest) -> AppResult<u64> {
        Ok(0)
    }
}

struct UnusedSnippetRepository;

#[async_trait]
impl SnippetRepository for UnusedSnippetRepository {
    async fn list(
        &self,
        _request: SnippetCatalogListRequest,
    ) -> AppResult<Vec<SnippetCatalogItem>> {
        unused_endpoint()
    }

    async fn catalog_identity_exists(
        &self,
        _origin: SnippetCatalogOrigin,
        _snippet_id: String,
    ) -> AppResult<bool> {
        unused_endpoint()
    }

    async fn commit_import_batch(
        &self,
        _request: SnippetImportBatchRequest,
    ) -> AppResult<SnippetImportBatchState> {
        unused_endpoint()
    }

    async fn import_batch_status(&self, _batch_id: String) -> AppResult<SnippetImportBatchState> {
        unused_endpoint()
    }

    async fn get_user(&self, _snippet_id: String) -> AppResult<Option<SnippetDefinition>> {
        unused_endpoint()
    }

    async fn save_user(&self, _definition: SnippetDefinition) -> AppResult<SnippetDefinition> {
        unused_endpoint()
    }

    async fn delete_user(&self, _snippet_id: String) -> AppResult<bool> {
        unused_endpoint()
    }

    async fn get_user_versioned(
        &self,
        _snippet_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<SnippetDefinition>>> {
        unused_endpoint()
    }

    async fn save_user_versioned(
        &self,
        _definition: SnippetDefinition,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<SnippetDefinition>> {
        unused_endpoint()
    }

    async fn delete_user_versioned(
        &self,
        _snippet_id: String,
        _expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        unused_endpoint()
    }
}

struct UnusedWorkflowRepository;

#[async_trait]
impl WorkflowRepository for UnusedWorkflowRepository {
    async fn list(&self, _request: WorkflowListRequest) -> AppResult<Vec<CommandWorkflow>> {
        unused_endpoint()
    }

    async fn get(&self, _workflow_id: String) -> AppResult<Option<CommandWorkflow>> {
        unused_endpoint()
    }

    async fn save(&self, _workflow: CommandWorkflow) -> AppResult<CommandWorkflow> {
        unused_endpoint()
    }

    async fn delete(&self, _workflow_id: String) -> AppResult<bool> {
        unused_endpoint()
    }

    async fn get_versioned(
        &self,
        _workflow_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<CommandWorkflow>>> {
        unused_endpoint()
    }

    async fn save_versioned(
        &self,
        _workflow: CommandWorkflow,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<CommandWorkflow>> {
        unused_endpoint()
    }

    async fn delete_versioned(
        &self,
        _workflow_id: String,
        _expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        unused_endpoint()
    }
}

struct UnusedSuggestionProvider;

#[async_trait]
impl CommandSuggestionProvider for UnusedSuggestionProvider {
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

struct ReceiptSessionService {
    session: AsyncMutex<SessionInfo>,
    command_context: AsyncMutex<TerminalCommandContext>,
    write_result: AsyncMutex<Option<AppResult<TerminalWriteReceipt>>>,
    after_write_session: AsyncMutex<Option<SessionInfo>>,
    after_write_context: AsyncMutex<Option<TerminalCommandContext>>,
    writes: Mutex<Vec<Vec<u8>>>,
    ui_command_submissions: Mutex<Vec<UiCommandLineRequest>>,
    ui_input_command_submissions: Mutex<Vec<UiTerminalCommandSubmissionRequest>>,
    ui_command_submission_error: Mutex<Option<AppError>>,
    ui_command_cancel_after_ack: Mutex<Option<CancellationToken>>,
    changes: watch::Sender<SessionChange>,
    list_calls: AtomicUsize,
    context_calls: AtomicUsize,
}

impl ReceiptSessionService {
    fn new(
        session: SessionInfo,
        context: TerminalCommandContext,
        write_result: AppResult<TerminalWriteReceipt>,
        after_write_session: Option<SessionInfo>,
        after_write_context: Option<TerminalCommandContext>,
    ) -> Self {
        Self {
            session: AsyncMutex::new(session),
            command_context: AsyncMutex::new(context),
            write_result: AsyncMutex::new(Some(write_result)),
            after_write_session: AsyncMutex::new(after_write_session),
            after_write_context: AsyncMutex::new(after_write_context),
            writes: Mutex::new(Vec::new()),
            ui_command_submissions: Mutex::new(Vec::new()),
            ui_input_command_submissions: Mutex::new(Vec::new()),
            ui_command_submission_error: Mutex::new(None),
            ui_command_cancel_after_ack: Mutex::new(None),
            changes: watch::channel(SessionChange {
                revision: 0,
                kind: SessionChangeKind::Output,
            })
            .0,
            list_calls: AtomicUsize::new(0),
            context_calls: AtomicUsize::new(0),
        }
    }

    fn ui_command_submissions(&self) -> Vec<UiCommandLineRequest> {
        self.ui_command_submissions
            .lock()
            .expect("session test mutex should not be poisoned")
            .clone()
    }

    fn ui_input_command_submissions(&self) -> Vec<UiTerminalCommandSubmissionRequest> {
        self.ui_input_command_submissions
            .lock()
            .expect("session test mutex should not be poisoned")
            .clone()
    }

    async fn apply_ui_command_submission(
        &self,
        request: UiTerminalCommandSubmissionRequest,
    ) -> AppResult<UiTerminalCommandSubmissionReceipt> {
        let session = self.session.lock().await;
        let mut context = self.command_context.lock().await;
        if session.lifecycle != dustterm_domain::sessions::SessionLifecycle::Running
            || session.session_id != request.input.binding.session_id
            || session.owner != request.input.binding.owner
            || context.session_id != request.input.binding.session_id
            || context.owner != request.input.binding.owner
            || context.session_generation != request.input.binding.session_generation
        {
            return Err(AppError::conflict(
                "test UI command submission binding no longer owns the active generation",
            ));
        }
        let command_associated = request.input.expected_context == Some(context.version())
            && context.availability == crate::sessions::TerminalCommandAvailability::Available
            && request.input.projection == crate::sessions::UiInputProjection::Tracked
            && request.input.event == super::enter_event();
        self.ui_input_command_submissions
            .lock()
            .expect("session test mutex should not be poisoned")
            .push(request);
        if let Some(error) = self
            .ui_command_submission_error
            .lock()
            .expect("session test mutex should not be poisoned")
            .take()
        {
            return Err(error);
        }

        context.input_generation = context
            .input_generation
            .checked_add(1)
            .ok_or_else(|| AppError::outcome_unknown("test input generation overflow"))?;
        context.prompt_epoch = context.prompt_epoch.saturating_add(1);
        context.prompt_line_empty = true;
        if let Some(cancellation) = self
            .ui_command_cancel_after_ack
            .lock()
            .expect("session test mutex should not be poisoned")
            .take()
        {
            cancellation.cancel();
        }
        Ok(UiTerminalCommandSubmissionReceipt {
            context: context.clone(),
            command_associated,
        })
    }
}

#[async_trait]
impl SessionService for ReceiptSessionService {
    async fn create(&self, _request: CreateSessionRequest) -> AppResult<SessionInfo> {
        unused_endpoint()
    }

    async fn create_cancellable(
        &self,
        _request: CreateSessionRequest,
        _cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        unused_endpoint()
    }

    async fn list(&self, _filter: SessionFilter) -> AppResult<Vec<SessionInfo>> {
        self.list_calls.fetch_add(1, Ordering::SeqCst);
        Ok(vec![self.session.lock().await.clone()])
    }

    async fn runtime_metadata(&self, _session_id: SessionId) -> AppResult<SessionRuntimeMetadata> {
        unused_endpoint()
    }

    async fn terminal_command_context(
        &self,
        _session_id: SessionId,
    ) -> AppResult<TerminalCommandContext> {
        self.context_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.command_context.lock().await.clone())
    }

    async fn write(&self, _session_id: SessionId, bytes: Vec<u8>) -> AppResult<()> {
        self.writes
            .lock()
            .expect("session test mutex should not be poisoned")
            .push(bytes);
        Ok(())
    }

    async fn write_with_receipt(
        &self,
        session_id: SessionId,
        bytes: Vec<u8>,
    ) -> AppResult<TerminalWriteReceipt> {
        self.write(session_id, bytes).await?;
        if let Some(session) = self.after_write_session.lock().await.take() {
            *self.session.lock().await = session;
        }
        if let Some(context) = self.after_write_context.lock().await.take() {
            *self.command_context.lock().await = context;
        }
        self.write_result
            .lock()
            .await
            .take()
            .unwrap_or_else(|| Err(AppError::unsupported("test writer has no receipt")))
    }

    async fn write_input(
        &self,
        _session_id: SessionId,
        _event: dustterm_terminal::input::TerminalInputEvent,
    ) -> AppResult<()> {
        unused_endpoint()
    }

    async fn submit_ui_command_line(
        &self,
        request: UiCommandLineRequest,
    ) -> AppResult<TerminalCommandContext> {
        let session = self.session.lock().await;
        let context = self.command_context.lock().await;
        if session.lifecycle != dustterm_domain::sessions::SessionLifecycle::Running
            || session.session_id != request.binding.session_id
            || session.owner != request.binding.owner
            || context.session_id != request.binding.session_id
            || context.owner != request.binding.owner
            || context.session_generation != request.binding.session_generation
        {
            return Err(AppError::conflict(
                "test UI command binding no longer owns the active generation",
            ));
        }
        self.ui_command_submissions
            .lock()
            .expect("session test mutex should not be poisoned")
            .push(request);
        Ok(context.clone())
    }

    async fn write_ui_command_submission(
        &self,
        request: UiTerminalCommandSubmissionRequest,
    ) -> AppResult<TerminalCommandContext> {
        self.apply_ui_command_submission(request)
            .await
            .map(|receipt| receipt.context)
    }

    async fn write_ui_command_submission_with_receipt(
        &self,
        request: UiTerminalCommandSubmissionRequest,
    ) -> AppResult<UiTerminalCommandSubmissionReceipt> {
        self.apply_ui_command_submission(request).await
    }

    async fn resize(&self, _session_id: SessionId, _size: TerminalSize) -> AppResult<()> {
        unused_endpoint()
    }

    async fn render_snapshot(
        &self,
        _session_id: SessionId,
        _request: RenderSnapshotRequest,
    ) -> AppResult<RenderSnapshot> {
        unused_endpoint()
    }

    async fn set_palette(
        &self,
        _session_id: SessionId,
        _palette: dustterm_terminal::snapshot::TerminalPalette,
    ) -> AppResult<()> {
        unused_endpoint()
    }

    async fn set_scrollback_limit(
        &self,
        _session_id: SessionId,
        _lines: usize,
    ) -> AppResult<usize> {
        unused_endpoint()
    }

    async fn plaintext_snapshot(
        &self,
        _session_id: SessionId,
        _request: PlainTextSnapshotRequest,
    ) -> AppResult<PlainTextSnapshot> {
        unused_endpoint()
    }

    async fn scroll(
        &self,
        _session_id: SessionId,
        _request: crate::sessions::ScrollRequest,
    ) -> AppResult<()> {
        unused_endpoint()
    }

    async fn scroll_ui(
        &self,
        _binding: crate::sessions::UiSessionBinding,
        _request: crate::sessions::ScrollRequest,
    ) -> AppResult<()> {
        unused_endpoint()
    }

    async fn set_selection(
        &self,
        _session_id: SessionId,
        _selection: Option<TerminalSelection>,
    ) -> AppResult<()> {
        unused_endpoint()
    }

    async fn selected_text(&self, _session_id: SessionId) -> AppResult<Option<String>> {
        unused_endpoint()
    }

    async fn search(
        &self,
        _session_id: SessionId,
        _request: TerminalSearchRequest,
    ) -> AppResult<TerminalSearchResult> {
        unused_endpoint()
    }

    async fn reconnect_cancellable(
        &self,
        _session_id: SessionId,
        _cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        unused_endpoint()
    }

    async fn close(&self, _session_id: SessionId) -> AppResult<()> {
        unused_endpoint()
    }

    async fn close_until(
        &self,
        _session_id: SessionId,
        _deadline: tokio::time::Instant,
    ) -> AppResult<()> {
        unused_endpoint()
    }

    async fn close_all(&self) -> AppResult<()> {
        unused_endpoint()
    }

    async fn subscribe(&self, _session_id: SessionId) -> AppResult<SessionSubscription> {
        Ok(SessionSubscription::from_receiver(self.changes.subscribe()))
    }

    async fn execute_shell_command(
        &self,
        _request: ShellCommandRequest,
        _cancellation: CancellationToken,
    ) -> AppResult<ShellCommandOutcome> {
        unused_endpoint()
    }
}

fn commands_service(
    history: Arc<CapturingHistoryRepository>,
    sessions: Arc<ReceiptSessionService>,
) -> CommandsService {
    CommandsService::new(
        history,
        Arc::new(UnusedSnippetRepository),
        Arc::new(UnusedWorkflowRepository),
        Arc::new(UnusedSuggestionProvider),
        sessions,
    )
}

fn unused_endpoint<T>() -> AppResult<T> {
    Err(AppError::unsupported(
        "unused command submission test endpoint",
    ))
}

fn ui_input(
    session_id: SessionId,
    owner: dustterm_domain::sessions::SessionOwner,
    version: super::TerminalCommandContextVersion,
) -> UiTerminalInputRequest {
    UiTerminalInputRequest {
        binding: UiSessionBinding {
            session_id,
            owner,
            session_generation: version.session_generation,
        },
        expected_context: Some(version),
        projection: crate::sessions::UiInputProjection::Tracked,
        event: super::enter_event(),
    }
}

#[tokio::test]
async fn ui_typed_submission_history_requires_proven_writer_ack() {
    let session_id = super::session_id();
    let owner = super::ui_owner();
    let session = super::session(session_id.clone(), owner.clone());
    let expected = super::TerminalCommandContextVersion {
        session_generation: 7,
        prompt_epoch: 11,
        input_generation: 20,
    };
    let before = super::context(
        session_id.clone(),
        owner.clone(),
        expected,
        crate::sessions::TerminalCommandAvailability::Available,
        false,
    );
    let history = Arc::new(CapturingHistoryRepository::default());
    let sessions = Arc::new(ReceiptSessionService::new(
        session,
        before.clone(),
        Err(AppError::unsupported(
            "UI writer uses its structured request",
        )),
        None,
        None,
    ));
    let commands = commands_service(history.clone(), sessions.clone());

    let result = commands
        .submit_ui_terminal_command(
            ui_input(session_id.clone(), owner.clone(), expected),
            "dir".to_owned(),
            before,
            true,
            CancellationToken::new(),
        )
        .await
        .expect("structured UI writer should acknowledge the command");

    assert_eq!(
        result.context.input_generation,
        expected.input_generation + 1
    );
    assert!(
        result
            .history
            .history_record
            .is_some_and(|record| record.recorded)
    );
    assert_eq!(result.history.history_error_code, None);
    let drafts = history.drafts();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].command, "dir");
    assert_eq!(
        drafts[0].source,
        dustterm_domain::commands::CommandHistorySource::User
    );
    assert_eq!(
        drafts[0].target,
        dustterm_domain::commands::CommandHistoryTarget::Local
    );
    assert_eq!(drafts[0].session_id.as_ref(), Some(&session_id));
    let expected_pane = match &owner {
        dustterm_domain::sessions::SessionOwner::Ui { pane_id, .. } => pane_id.clone(),
        _ => unreachable!("fixture owner is a UI pane"),
    };
    assert_eq!(drafts[0].pane_id.as_ref(), Some(&expected_pane));
    let submissions = sessions.ui_input_command_submissions();
    assert_eq!(submissions.len(), 1);
    assert_eq!(submissions[0].command, "dir");
    assert_eq!(submissions[0].input.event, super::enter_event());
    assert_eq!(submissions[0].input.expected_context, Some(expected));
}

#[tokio::test]
async fn ui_typed_submission_history_skips_untrusted_shell_context() {
    let session_id = super::session_id();
    let owner = super::ui_owner();
    let expected = super::TerminalCommandContextVersion {
        session_generation: 7,
        prompt_epoch: 11,
        input_generation: 20,
    };
    let before = super::context(
        session_id.clone(),
        owner.clone(),
        expected,
        crate::sessions::TerminalCommandAvailability::Unavailable(
            crate::sessions::TerminalCommandUnavailableReason::ShellIntegrationDisabled,
        ),
        false,
    );
    let history = Arc::new(CapturingHistoryRepository::default());
    let sessions = Arc::new(ReceiptSessionService::new(
        super::session(session_id.clone(), owner.clone()),
        before.clone(),
        Err(AppError::unsupported(
            "UI writer uses its structured request",
        )),
        None,
        None,
    ));
    let commands = commands_service(history.clone(), sessions.clone());

    let result = commands
        .submit_ui_terminal_command(
            ui_input(session_id, owner, expected),
            "dir".to_owned(),
            before,
            true,
            CancellationToken::new(),
        )
        .await
        .expect("shell-integration state must not block ordinary UI input");

    assert_eq!(result.history.history_record, None);
    assert_eq!(result.history.history_error_code, None);
    assert!(history.drafts().is_empty());
    assert_eq!(sessions.ui_input_command_submissions().len(), 1);
}

#[tokio::test]
async fn ui_typed_submission_history_skips_stale_prompt_projection() {
    let session_id = super::session_id();
    let owner = super::ui_owner();
    let expected = super::TerminalCommandContextVersion {
        session_generation: 7,
        prompt_epoch: 11,
        input_generation: 20,
    };
    let before = super::context(
        session_id.clone(),
        owner.clone(),
        expected,
        crate::sessions::TerminalCommandAvailability::Available,
        false,
    );
    let history = Arc::new(CapturingHistoryRepository::default());
    let sessions = Arc::new(ReceiptSessionService::new(
        super::session(session_id.clone(), owner.clone()),
        before.clone(),
        Err(AppError::unsupported(
            "UI writer uses its structured request",
        )),
        None,
        None,
    ));
    let mut actual_context = before.clone();
    actual_context.prompt_epoch += 1;
    *sessions.command_context.lock().await = actual_context;
    let commands = commands_service(history.clone(), sessions.clone());

    let result = commands
        .submit_ui_terminal_command(
            ui_input(session_id, owner, expected),
            "dir".to_owned(),
            before,
            true,
            CancellationToken::new(),
        )
        .await
        .expect("stale projection does not reject ordinary terminal input");

    assert_eq!(
        result.context.input_generation,
        expected.input_generation + 1
    );
    assert!(result.context.prompt_epoch > expected.prompt_epoch);
    assert_eq!(result.history.history_record, None);
    assert_eq!(result.history.history_error_code, None);
    assert!(history.drafts().is_empty());
    assert_eq!(sessions.ui_input_command_submissions().len(), 1);
}

#[tokio::test]
async fn ui_typed_submission_history_respects_record_opt_out() {
    let session_id = super::session_id();
    let owner = super::ui_owner();
    let expected = super::TerminalCommandContextVersion {
        session_generation: 7,
        prompt_epoch: 11,
        input_generation: 20,
    };
    let before = super::context(
        session_id.clone(),
        owner.clone(),
        expected,
        crate::sessions::TerminalCommandAvailability::Available,
        false,
    );
    let history = Arc::new(CapturingHistoryRepository::default());
    let sessions = Arc::new(ReceiptSessionService::new(
        super::session(session_id.clone(), owner.clone()),
        before.clone(),
        Err(AppError::unsupported(
            "UI writer uses its structured request",
        )),
        None,
        None,
    ));
    let commands = commands_service(history.clone(), sessions.clone());

    let result = commands
        .submit_ui_terminal_command(
            ui_input(session_id, owner, expected),
            "dir".to_owned(),
            before,
            false,
            CancellationToken::new(),
        )
        .await
        .expect("record opt-out must not block terminal submission");

    assert_eq!(result.history.history_record, None);
    assert_eq!(result.history.history_error_code, None);
    assert!(history.drafts().is_empty());
    assert_eq!(sessions.ui_input_command_submissions().len(), 1);
}

#[tokio::test]
async fn ui_typed_submission_history_failure_is_separate_from_writer_success() {
    let session_id = super::session_id();
    let owner = super::ui_owner();
    let expected = super::TerminalCommandContextVersion {
        session_generation: 7,
        prompt_epoch: 11,
        input_generation: 20,
    };
    let before = super::context(
        session_id.clone(),
        owner.clone(),
        expected,
        crate::sessions::TerminalCommandAvailability::Available,
        false,
    );
    let history = Arc::new(CapturingHistoryRepository::default());
    *history
        .append_error
        .lock()
        .expect("history test mutex should not be poisoned") =
        Some(AppError::infrastructure("test history storage failure"));
    let sessions = Arc::new(ReceiptSessionService::new(
        super::session(session_id.clone(), owner.clone()),
        before.clone(),
        Err(AppError::unsupported(
            "UI writer uses its structured request",
        )),
        None,
        None,
    ));
    let commands = commands_service(history.clone(), sessions.clone());

    let result = commands
        .submit_ui_terminal_command(
            ui_input(session_id, owner, expected),
            "dir".to_owned(),
            before,
            true,
            CancellationToken::new(),
        )
        .await
        .expect("history failure must not turn a successful writer ACK into a send failure");

    assert_eq!(
        result.context.input_generation,
        expected.input_generation + 1
    );
    assert_eq!(result.history.history_record, None);
    assert_eq!(
        result.history.history_error_code,
        Some(crate::PublicErrorCode::Infrastructure)
    );
    assert!(history.drafts().is_empty());
    assert_eq!(sessions.ui_input_command_submissions().len(), 1);
}

#[tokio::test]
async fn ui_typed_submission_history_skips_unknown_writer_outcome() {
    let session_id = super::session_id();
    let owner = super::ui_owner();
    let expected = super::TerminalCommandContextVersion {
        session_generation: 7,
        prompt_epoch: 11,
        input_generation: 20,
    };
    let before = super::context(
        session_id.clone(),
        owner.clone(),
        expected,
        crate::sessions::TerminalCommandAvailability::Available,
        false,
    );
    let history = Arc::new(CapturingHistoryRepository::default());
    let sessions = Arc::new(ReceiptSessionService::new(
        super::session(session_id.clone(), owner.clone()),
        before.clone(),
        Err(AppError::unsupported(
            "UI writer uses its structured request",
        )),
        None,
        None,
    ));
    *sessions
        .ui_command_submission_error
        .lock()
        .expect("session test mutex should not be poisoned") =
        Some(AppError::outcome_unknown("test writer result is unknown"));
    let commands = commands_service(history.clone(), sessions.clone());

    let error = commands
        .submit_ui_terminal_command(
            ui_input(session_id, owner, expected),
            "dir".to_owned(),
            before,
            true,
            CancellationToken::new(),
        )
        .await
        .expect_err("unknown writer ACK must remain an error");

    assert_eq!(error.public_code(), crate::PublicErrorCode::OutcomeUnknown);
    assert!(history.drafts().is_empty());
    assert_eq!(sessions.ui_input_command_submissions().len(), 1);
}

#[tokio::test]
async fn ui_typed_submission_history_skips_when_cancelled_after_writer_ack() {
    let session_id = super::session_id();
    let owner = super::ui_owner();
    let expected = super::TerminalCommandContextVersion {
        session_generation: 7,
        prompt_epoch: 11,
        input_generation: 20,
    };
    let before = super::context(
        session_id.clone(),
        owner.clone(),
        expected,
        crate::sessions::TerminalCommandAvailability::Available,
        false,
    );
    let history = Arc::new(CapturingHistoryRepository::default());
    let sessions = Arc::new(ReceiptSessionService::new(
        super::session(session_id.clone(), owner.clone()),
        before.clone(),
        Err(AppError::unsupported(
            "UI writer uses its structured request",
        )),
        None,
        None,
    ));
    let cancellation = CancellationToken::new();
    *sessions
        .ui_command_cancel_after_ack
        .lock()
        .expect("session test mutex should not be poisoned") = Some(cancellation.clone());
    let commands = commands_service(history.clone(), sessions.clone());

    let result = commands
        .submit_ui_terminal_command(
            ui_input(session_id, owner, expected),
            "dir".to_owned(),
            before,
            true,
            cancellation,
        )
        .await
        .expect("a completed writer ACK remains successful if cancellation races afterward");

    assert_eq!(
        result.context.input_generation,
        expected.input_generation + 1
    );
    assert_eq!(result.history.history_record, None);
    assert_eq!(result.history.history_error_code, None);
    assert!(history.drafts().is_empty());
    assert_eq!(sessions.ui_input_command_submissions().len(), 1);
}

#[tokio::test]
async fn ui_typed_submission_history_keeps_sensitive_filter() {
    let session_id = super::session_id();
    let owner = super::ui_owner();
    let expected = super::TerminalCommandContextVersion {
        session_generation: 7,
        prompt_epoch: 11,
        input_generation: 20,
    };
    let before = super::context(
        session_id.clone(),
        owner.clone(),
        expected,
        crate::sessions::TerminalCommandAvailability::Available,
        false,
    );
    let history = Arc::new(CapturingHistoryRepository::default());
    let sessions = Arc::new(ReceiptSessionService::new(
        super::session(session_id.clone(), owner.clone()),
        before.clone(),
        Err(AppError::unsupported(
            "UI writer uses its structured request",
        )),
        None,
        None,
    ));
    let commands = commands_service(history.clone(), sessions.clone());

    let result = commands
        .submit_ui_terminal_command(
            ui_input(session_id, owner, expected),
            "curl -H 'Authorization: Bearer fixture-token'".to_owned(),
            before,
            true,
            CancellationToken::new(),
        )
        .await
        .expect("history filtering must not block an acknowledged command");

    assert_eq!(result.history.history_error_code, None);
    assert!(
        result
            .history
            .history_record
            .is_some_and(|record| !record.recorded)
    );
    assert!(history.drafts().is_empty());
    assert_eq!(sessions.ui_input_command_submissions().len(), 1);
}

#[tokio::test]
async fn ui_command_submission_uses_one_generation_bound_writer_request() {
    let session_id = super::session_id();
    let owner = super::ui_owner();
    let session = super::session(session_id.clone(), owner.clone());
    let context = super::context(
        session_id.clone(),
        owner.clone(),
        super::TerminalCommandContextVersion {
            session_generation: 7,
            prompt_epoch: 11,
            input_generation: 20,
        },
        crate::sessions::TerminalCommandAvailability::Unavailable(
            crate::sessions::TerminalCommandUnavailableReason::PromptNotReady,
        ),
        false,
    );
    let binding = UiSessionBinding {
        session_id: session_id.clone(),
        owner,
        session_generation: 7,
    };
    let command = "echo ready".to_owned();
    let session_service = Arc::new(ReceiptSessionService::new(
        session,
        context.clone(),
        Err(AppError::unsupported("raw writer is not used")),
        None,
        None,
    ));
    let history = Arc::new(CapturingHistoryRepository::default());
    let commands = commands_service(history.clone(), session_service.clone());

    let receipt = commands
        .send_ui_command(
            binding.clone(),
            command.clone(),
            true,
            CancellationToken::new(),
        )
        .await
        .expect("the bound UI writer should accept one complete command line");

    assert!(receipt.sent);
    assert!(!receipt.completion_tracked);
    assert_eq!(
        session_service.ui_command_submissions(),
        vec![UiCommandLineRequest {
            binding,
            command: command.clone()
        }]
    );
    assert_eq!(history.drafts().len(), 1);
    assert_eq!(history.drafts()[0].command, command);
    assert_eq!(
        history.drafts()[0].source,
        dustterm_domain::commands::CommandHistorySource::User
    );
}

#[tokio::test]
async fn ui_command_submission_rejects_a_stale_generation_without_history() {
    let session_id = super::session_id();
    let owner = super::ui_owner();
    let session = super::session(session_id.clone(), owner.clone());
    let context = super::context(
        session_id.clone(),
        owner.clone(),
        super::TerminalCommandContextVersion {
            session_generation: 7,
            prompt_epoch: 11,
            input_generation: 20,
        },
        crate::sessions::TerminalCommandAvailability::Unavailable(
            crate::sessions::TerminalCommandUnavailableReason::PromptNotReady,
        ),
        false,
    );
    let binding = UiSessionBinding {
        session_id,
        owner,
        session_generation: 8,
    };
    let session_service = Arc::new(ReceiptSessionService::new(
        session,
        context,
        Err(AppError::unsupported("raw writer is not used")),
        None,
        None,
    ));
    let history = Arc::new(CapturingHistoryRepository::default());
    let commands = commands_service(history.clone(), session_service.clone());

    let error = commands
        .send_ui_command(
            binding,
            "echo stale".to_owned(),
            true,
            CancellationToken::new(),
        )
        .await
        .expect_err("stale visible-pane generation must be rejected");

    assert_eq!(error.public_code(), crate::PublicErrorCode::Conflict);
    assert!(session_service.ui_command_submissions().is_empty());
    assert!(history.drafts().is_empty());
}
