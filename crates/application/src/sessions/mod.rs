//! Terminal session use cases and ports.

pub mod broadcast;
pub mod command_blocks;
pub mod logging;
pub mod shell_editing;
mod transport;

#[cfg(test)]
#[path = "../../tests/unit/terminal_notification.rs"]
mod terminal_notification_tests;

pub use command_blocks::{
    COMMAND_BLOCK_RETENTION_LIMIT, CommandBlock, CommandBlockId,
    CommandBlockOutputIncompleteReason, CommandBlockOutputSnapshot, CommandBlockOutputState,
    CommandBlockOutputText, CommandBlockSnapshot, CommandBlockState, CommandBlockText,
    CommandBlockTextUnknownReason, CommandBlockUnknownReason, MAX_COMMAND_BLOCK_OUTPUT_BYTES,
    MAX_COMMAND_BLOCK_TEXT_BYTES, UiTerminalCommandSubmissionRequest, classify_command_block_text,
    is_plain_command_enter,
};
pub use shell_editing::{
    SHELL_EDITING_INPUT_TOO_LONG_CONTEXT, SHELL_EDITING_MAX_INPUT_CHARACTERS,
    SHELL_EDITING_MAX_SUFFIX_BYTES, ShellEditingAvailability, ShellEditingShell,
    ShellEditingSnapshot, ShellEditingUnavailableReason,
};

pub use dustterm_terminal::input::TerminalInputEvent;
pub use dustterm_terminal::snapshot::{
    OutputRevision, PlainTextSnapshot, PlainTextSnapshotRequest, RenderSnapshot,
    FilteredLines, RenderSnapshotRequest, SelectionViewport, TerminalPalette, TerminalSearchRequest,
    TerminalSearchResult, TerminalSelection,
};
pub use tokio::time::Instant as SessionDeadline;
pub use transport::{
    SessionOpenCleanupOwner, SessionTransport, SessionTransportControl, SessionTransportFactory,
    SessionTransportOpenError, TerminalResizeCapability, io_transport_error,
};

use async_trait::async_trait;
use dustterm_domain::sessions::{
    SessionInfo, SessionLifecycle, SessionOwner, SessionTarget, TerminalSize,
};
use dustterm_domain::{connections::RemoteShellDialect, identity::SessionId};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::{AppError, AppResult};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SerialDebugSnapshot {
    pub display: dustterm_domain::sessions::SerialDisplayOptions,
    pub dtr: Option<bool>,
    pub rts: Option<bool>,
    pub baud_rate: u32,
}

#[async_trait]
pub trait SerialDebugControl: Send + Sync {
    fn snapshot(&self) -> AppResult<SerialDebugSnapshot>;
    fn update_display(
        &self,
        options: dustterm_domain::sessions::SerialDisplayOptions,
    ) -> AppResult<()>;
    async fn send_hex(&self, text: &str) -> AppResult<usize>;
    async fn set_line_control(
        &self,
        control: dustterm_domain::sessions::SerialLineControl,
    ) -> AppResult<SerialDebugSnapshot>;
}

pub trait SerialDebugRegistry: Send + Sync {
    fn for_session(
        &self,
        session_id: &SessionId,
        session_generation: u64,
    ) -> Option<Arc<dyn SerialDebugControl>>;

    /// Traffic of an open port since it was opened, or `None` when nobody uses it.
    fn traffic(&self, device: &str) -> Option<SerialTraffic>;
}

/// Bytes that came from the device and went to it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SerialTraffic {
    pub received: u64,
    pub sent: u64,
}

pub const DEFAULT_SESSION_CLOSE_BUDGET: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CreateSessionRequest {
    pub target: SessionTarget,
    pub owner: SessionOwner,
    pub size: TerminalSize,
    pub initial_palette: Option<TerminalPalette>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttachTransportRequest {
    pub target: SessionTarget,
    pub owner: SessionOwner,
    pub size: TerminalSize,
    pub initial_palette: Option<TerminalPalette>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionCleanupPending {
    pub primary_code: crate::PublicErrorCode,
    pub cleanup_code: crate::PublicErrorCode,
}

impl std::fmt::Display for SessionCleanupPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "terminal operation {} failed while cleanup {} remains pending",
            self.primary_code.as_str(),
            self.cleanup_code.as_str()
        )
    }
}

impl std::error::Error for SessionCleanupPending {}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionFilter {
    pub owner: Option<SessionOwner>,
    pub target: Option<SessionTarget>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalHostSignal {
    ClipboardWrite {
        session_id: SessionId,
        session_generation: u64,
        text: String,
    },
    Bell {
        session_id: SessionId,
        session_generation: u64,
        count: usize,
    },
    DesktopNotification {
        session_id: SessionId,
        session_generation: u64,
        title: Option<String>,
        body: String,
    },
    CommandCompleted {
        session_id: SessionId,
        session_generation: u64,
        exit_code: Option<i32>,
        duration_ms: u64,
    },
}

impl TerminalHostSignal {
    pub fn session_identity(&self) -> (&SessionId, u64) {
        match self {
            Self::ClipboardWrite {
                session_id,
                session_generation,
                ..
            }
            | Self::Bell {
                session_id,
                session_generation,
                ..
            }
            | Self::DesktopNotification {
                session_id,
                session_generation,
                ..
            }
            | Self::CommandCompleted {
                session_id,
                session_generation,
                ..
            } => (session_id, *session_generation),
        }
    }

    pub fn matches_session_context(&self, context: &TerminalCommandContext) -> bool {
        let (session_id, generation) = self.session_identity();
        context.session_id == *session_id && context.session_generation == generation
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionChange {
    pub revision: u64,
    pub kind: SessionChangeKind,
}

pub struct SessionSubscription {
    receiver: watch::Receiver<SessionChange>,
}

impl SessionSubscription {
    pub fn from_receiver(receiver: watch::Receiver<SessionChange>) -> Self {
        Self { receiver }
    }

    pub async fn recv(
        &mut self,
        cancellation: &CancellationToken,
    ) -> AppResult<Option<SessionChange>> {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(AppError::cancelled("The terminal subscription was cancelled")),
            changed = self.receiver.changed() => match changed {
                Ok(()) => Ok(Some(*self.receiver.borrow_and_update())),
                Err(_) => Ok(None),
            },
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionReconnectStatus {
    pub active: bool,
    pub attempt: u8,
    pub max_attempts: u8,
    pub last_error: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionRuntimeMetadata {
    pub process_id: Option<u32>,
    pub shell_dialect: RemoteShellDialect,
    pub shell_integration_enabled: bool,
    pub shell_integration_observed: bool,
    pub prompt_ready: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiSessionBinding {
    pub session_id: SessionId,
    pub owner: SessionOwner,
    pub session_generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalCommandContextVersion {
    pub session_generation: u64,
    pub prompt_epoch: u64,
    pub input_generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiInputProjection {
    Tracked,
    Invalidates,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalCommandAvailability {
    Available,
    Unavailable(TerminalCommandUnavailableReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalCommandUnavailableReason {
    NonUiOwner,
    SessionNotRunning,
    ShellIntegrationDisabled,
    ShellIntegrationNotObserved,
    PromptNotReady,
    AlternateScreen,
    UnsupportedShellDialect,
    ExternalInputObserved,
    InputWritePending,
    UiInputProjectionInvalidated,
    ManagedCommandActive,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalCommandContext {
    pub session_id: SessionId,
    pub owner: SessionOwner,
    pub session_generation: u64,
    pub prompt_epoch: u64,
    pub input_generation: u64,
    pub shell_dialect: RemoteShellDialect,
    pub prompt_ready: bool,
    pub prompt_line_empty: bool,
    pub alternate_screen: bool,
    pub screen_epoch: u64,
    pub availability: TerminalCommandAvailability,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiTerminalCommandSubmissionReceipt {
    pub context: TerminalCommandContext,
    pub command_associated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalWriteAdmission {
    pub session_id: SessionId,
    pub owner: SessionOwner,
    pub lifecycle: SessionLifecycle,
    pub session_generation: u64,
    pub prompt_epoch: u64,
    pub input_generation_before: u64,
    pub accepted_input_generation: u64,
    pub shell_dialect: RemoteShellDialect,
    pub shell_integration_enabled: bool,
    pub shell_integration_observed: bool,
    pub prompt_ready: bool,
    pub prompt_line_empty: bool,
    pub alternate_screen: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalWriteReceipt {
    pub acknowledged_bytes: usize,
    pub admission: Option<TerminalWriteAdmission>,
}

impl TerminalCommandContext {
    pub const fn version(&self) -> TerminalCommandContextVersion {
        TerminalCommandContextVersion {
            session_generation: self.session_generation,
            prompt_epoch: self.prompt_epoch,
            input_generation: self.input_generation,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiTerminalInputRequest {
    pub binding: UiSessionBinding,
    pub expected_context: Option<TerminalCommandContextVersion>,
    pub projection: UiInputProjection,
    pub event: TerminalInputEvent,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiCommandLineRequest {
    pub binding: UiSessionBinding,
    pub command: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiSnippetCommandLineRequest {
    pub binding: UiSessionBinding,
    pub command: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionChangeKind {
    Output,
    Resized,
    Title,
    Lifecycle,
    Closed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScrollRequest {
    pub lines: i32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiTerminalSearchViewport {
    PreserveViewport,
    Reveal { safe_top_rows: u16 },
}

#[derive(Clone, Debug)]
pub struct UiTerminalSearchCommitGate {
    state: Arc<AtomicU8>,
}

impl UiTerminalSearchCommitGate {
    const PENDING: u8 = 0;
    const CANCELLED: u8 = 1;
    const COMMITTED: u8 = 2;

    pub fn new() -> Self {
        Self {
            state: Arc::new(AtomicU8::new(Self::PENDING)),
        }
    }

    pub fn cancel(&self) -> bool {
        self.state
            .compare_exchange(
                Self::PENDING,
                Self::CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub fn try_commit(&self) -> bool {
        self.state
            .compare_exchange(
                Self::PENDING,
                Self::COMMITTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::CANCELLED
    }
}

impl Default for UiTerminalSearchCommitGate {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub struct UiTerminalSearchRequest {
    pub request: TerminalSearchRequest,
    pub selected_match: Option<usize>,
    pub viewport: UiTerminalSearchViewport,
    pub commit_gate: UiTerminalSearchCommitGate,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiTerminalSearchResult {
    pub result: TerminalSearchResult,
    pub revision: OutputRevision,
    pub reveal_safe_margin_reached: Option<bool>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShellCommandRequest {
    pub session_id: SessionId,
    pub expected_ui_binding: Option<UiSessionBinding>,
    pub command_id: String,
    pub command: String,
    pub timeout: Duration,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShellCommandOutcome {
    Finished {
        command_id: String,
        exit_code: i32,
    },
    Unknown {
        command_id: String,
        reason: ShellCommandUnknownReason,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellCommandUnknownReason {
    Cancelled,
    TimedOut,
    Disconnected,
    InputInterrupted,
    MissingCommandStart,
    MissingCompletion,
    EventLagged,
}

#[async_trait]
pub trait SessionService: Send + Sync {
    fn subscribe_host_signals(&self) -> tokio::sync::broadcast::Receiver<TerminalHostSignal> {
        let (sender, receiver) = tokio::sync::broadcast::channel(1);
        drop(sender);
        receiver
    }

    async fn clear_scrollback(&self, _session_id: SessionId) -> AppResult<()> {
        Err(AppError::unsupported("The current session service does not support clearing the scrollback"))
    }

    async fn clear_scrollback_ui(&self, _binding: UiSessionBinding) -> AppResult<()> {
        Err(AppError::unsupported(
            "The current session service does not support clearing the scrollback through a visible terminal binding",
        ))
    }

    async fn jump_prompt(
        &self,
        _session_id: SessionId,
        _previous: bool,
    ) -> AppResult<Option<usize>> {
        Err(AppError::unsupported("The current session service does not support prompt jumps"))
    }

    async fn last_command_output(
        &self,
        _session_id: SessionId,
        _max_bytes: usize,
    ) -> AppResult<Option<String>> {
        Err(AppError::unsupported("The current session service does not support command output transcripts"))
    }

    async fn create(&self, request: CreateSessionRequest) -> AppResult<SessionInfo>;

    async fn create_cancellable(
        &self,
        request: CreateSessionRequest,
        cancellation: CancellationToken,
    ) -> AppResult<SessionInfo>;

    async fn create_with_session_id(
        &self,
        _request: CreateSessionRequest,
        _session_id: SessionId,
        _cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        Err(AppError::unsupported(
            "The current session service does not support creation with a pre-assigned SessionId",
        ))
    }

    async fn create_with_transport_factory(
        &self,
        _request: CreateSessionRequest,
        _factory: Arc<dyn SessionTransportFactory>,
        _cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        Err(AppError::unsupported(
            "The current session service cannot create a manager-owned transport",
        ))
    }

    async fn list(&self, filter: SessionFilter) -> AppResult<Vec<SessionInfo>>;

    async fn runtime_metadata(&self, session_id: SessionId) -> AppResult<SessionRuntimeMetadata>;

    async fn terminal_command_context(
        &self,
        _session_id: SessionId,
    ) -> AppResult<TerminalCommandContext> {
        Err(AppError::unsupported(
            "The current session service has no trusted terminal input context",
        ))
    }

    async fn terminal_view_context(
        &self,
        session_id: SessionId,
        owner: SessionOwner,
    ) -> AppResult<Option<(SessionLifecycle, Option<TerminalCommandContext>)>> {
        let Some(info) = self
            .list(SessionFilter {
                owner: Some(owner),
                target: None,
            })
            .await?
            .into_iter()
            .find(|info| info.session_id == session_id)
        else {
            return Ok(None);
        };
        let context = if matches!(
            info.lifecycle,
            SessionLifecycle::Running | SessionLifecycle::Failed | SessionLifecycle::Exited
        ) {
            Some(self.terminal_command_context(session_id).await?)
        } else {
            None
        };
        Ok(Some((info.lifecycle, context)))
    }

    async fn shell_editing_availability(
        &self,
        _binding: UiSessionBinding,
    ) -> AppResult<ShellEditingAvailability> {
        Ok(ShellEditingAvailability::Unavailable(
            ShellEditingUnavailableReason::Unsupported,
        ))
    }

    async fn request_shell_editing_snapshot(
        &self,
        _binding: UiSessionBinding,
        _cancellation: CancellationToken,
    ) -> AppResult<ShellEditingSnapshot> {
        Err(AppError::unsupported("The current session does not support shell edit snapshots"))
    }

    async fn append_shell_editing_suffix(
        &self,
        _snapshot: ShellEditingSnapshot,
        _suffix: String,
        _cancellation: CancellationToken,
    ) -> AppResult<ShellEditingSnapshot> {
        Err(AppError::unsupported(
            "The current session does not support safe appends to the shell edit buffer",
        ))
    }

    async fn write(&self, session_id: SessionId, bytes: Vec<u8>) -> AppResult<()>;

    async fn write_with_receipt(
        &self,
        session_id: SessionId,
        bytes: Vec<u8>,
    ) -> AppResult<TerminalWriteReceipt> {
        let acknowledged_bytes = bytes.len();
        self.write(session_id, bytes).await?;
        Ok(TerminalWriteReceipt {
            acknowledged_bytes,
            admission: None,
        })
    }

    async fn set_auto_reconnect_enabled(&self, _enabled: bool) -> AppResult<()> {
        Err(AppError::unsupported(
            "The current session service does not support changing autoReconnect at runtime",
        ))
    }

    async fn write_input(&self, session_id: SessionId, event: TerminalInputEvent) -> AppResult<()>;

    ///
    async fn write_ui_input(
        &self,
        _request: UiTerminalInputRequest,
    ) -> AppResult<TerminalCommandContext> {
        Err(AppError::unsupported(
            "The current session service does not support owner-bound terminal UI input",
        ))
    }

    async fn submit_ui_command_line(
        &self,
        request: UiCommandLineRequest,
    ) -> AppResult<TerminalCommandContext>;

    async fn submit_ui_snippet_command_line(
        &self,
        _request: UiSnippetCommandLineRequest,
    ) -> AppResult<TerminalCommandContext> {
        Err(AppError::unsupported(
            "The current session service does not support sending UI snippets directly",
        ))
    }

    async fn write_ui_command_submission(
        &self,
        _request: UiTerminalCommandSubmissionRequest,
    ) -> AppResult<TerminalCommandContext> {
        Err(AppError::unsupported(
            "The current session service does not support UI input with a trusted command projection",
        ))
    }

    async fn write_ui_command_submission_with_receipt(
        &self,
        request: UiTerminalCommandSubmissionRequest,
    ) -> AppResult<UiTerminalCommandSubmissionReceipt> {
        let context = self.write_ui_command_submission(request).await?;
        Ok(UiTerminalCommandSubmissionReceipt {
            context,
            command_associated: false,
        })
    }

    async fn command_block_snapshot(
        &self,
        _session_id: SessionId,
        _cancellation: &CancellationToken,
    ) -> AppResult<CommandBlockSnapshot> {
        Err(AppError::unsupported(
            "The current session service has no OSC 133 command block snapshots",
        ))
    }

    async fn command_block_output(
        &self,
        _session_id: SessionId,
        _block_id: CommandBlockId,
        _max_bytes: usize,
        _cancellation: &CancellationToken,
    ) -> AppResult<CommandBlockOutputSnapshot> {
        Err(AppError::unsupported(
            "The current session service has no output snapshots linked to command blocks",
        ))
    }

    async fn resize(&self, session_id: SessionId, size: TerminalSize) -> AppResult<()>;

    async fn resize_ui_view(&self, binding: UiSessionBinding, size: TerminalSize) -> AppResult<()> {
        self.resize(binding.session_id, size).await
    }

    async fn render_snapshot(
        &self,
        session_id: SessionId,
        request: RenderSnapshotRequest,
    ) -> AppResult<RenderSnapshot>;

    /// Reads a terminal view snapshot under its captured owner and generation for delayed UI refreshes.
    ///
    /// Default adapters retain compatibility; production managers override this to enforce view lifecycle access.
    async fn render_snapshot_ui(
        &self,
        binding: UiSessionBinding,
        request: RenderSnapshotRequest,
    ) -> AppResult<RenderSnapshot> {
        self.render_snapshot(binding.session_id, request).await
    }

    /// Lines of the terminal with a phrase; `None` when nothing came since the revision `shown`.
    async fn filtered_lines(
        &self,
        _binding: UiSessionBinding,
        _query: String,
        _limit: usize,
        _shown: Option<u64>,
    ) -> AppResult<Option<FilteredLines>> {
        Err(AppError::unsupported("Filtering lines is not supported"))
    }

    async fn set_palette(&self, session_id: SessionId, palette: TerminalPalette) -> AppResult<()>;

    async fn set_scrollback_limit(&self, session_id: SessionId, lines: usize) -> AppResult<usize>;

    async fn plaintext_snapshot(
        &self,
        session_id: SessionId,
        request: PlainTextSnapshotRequest,
    ) -> AppResult<PlainTextSnapshot>;

    async fn scroll(&self, session_id: SessionId, request: ScrollRequest) -> AppResult<()>;

    async fn scroll_ui(&self, binding: UiSessionBinding, request: ScrollRequest) -> AppResult<()>;

    async fn scroll_ui_to_offset(
        &self,
        _binding: UiSessionBinding,
        _offset: usize,
    ) -> AppResult<()> {
        Err(AppError::unsupported(
            "The current session service does not support viewport jumps through a visible terminal binding",
        ))
    }

    async fn set_selection(
        &self,
        session_id: SessionId,
        selection: Option<TerminalSelection>,
    ) -> AppResult<()>;

    async fn set_ui_selection(
        &self,
        binding: UiSessionBinding,
        selection: Option<TerminalSelection>,
        gesture_id: Option<u64>,
    ) -> AppResult<()> {
        let _ = gesture_id;
        self.set_selection(binding.session_id, selection).await
    }

    async fn set_ui_selection_cancellable(
        &self,
        binding: UiSessionBinding,
        selection: Option<TerminalSelection>,
        gesture_id: Option<u64>,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Updating the terminal selection was cancelled"));
        }
        self.set_ui_selection(binding, selection, gesture_id).await
    }

    async fn set_ui_selection_cancellable_with_revision(
        &self,
        binding: UiSessionBinding,
        selection: Option<TerminalSelection>,
        gesture_id: Option<u64>,
        expected_revision: Option<OutputRevision>,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Updating the terminal selection was cancelled"));
        }
        let _ = expected_revision;
        self.set_ui_selection_cancellable(binding, selection, gesture_id, cancellation)
            .await
    }

    async fn set_ui_selection_cancellable_in_viewport(
        &self,
        binding: UiSessionBinding,
        selection: Option<TerminalSelection>,
        gesture_id: Option<u64>,
        viewport: SelectionViewport,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Updating the terminal selection was cancelled"));
        }
        let _ = viewport;
        self.set_ui_selection_cancellable(binding, selection, gesture_id, cancellation)
            .await
    }

    async fn select_all_ui(&self, _binding: UiSessionBinding) -> AppResult<()> {
        Err(AppError::unsupported(
            "The current session service does not support select-all through a visible terminal binding",
        ))
    }

    async fn selected_text(&self, session_id: SessionId) -> AppResult<Option<String>>;

    async fn selected_text_ui(&self, binding: UiSessionBinding) -> AppResult<Option<String>> {
        self.selected_text(binding.session_id).await
    }

    async fn export_terminal_text_ui(
        &self,
        _binding: UiSessionBinding,
        _max_bytes: usize,
    ) -> AppResult<String> {
        Err(AppError::unsupported(
            "The current session service does not support output export through a visible terminal binding",
        ))
    }

    async fn search(
        &self,
        session_id: SessionId,
        request: TerminalSearchRequest,
    ) -> AppResult<TerminalSearchResult>;

    async fn search_cancellable(
        &self,
        session_id: SessionId,
        request: TerminalSearchRequest,
        cancellation: CancellationToken,
    ) -> AppResult<TerminalSearchResult> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The terminal search was cancelled"));
        }
        self.search(session_id, request).await
    }

    async fn search_ui_cancellable(
        &self,
        _binding: UiSessionBinding,
        _request: UiTerminalSearchRequest,
        cancellation: CancellationToken,
    ) -> AppResult<UiTerminalSearchResult> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The terminal search was cancelled"));
        }
        Err(AppError::unsupported(
            "The current session service does not support search through a visible terminal binding",
        ))
    }

    async fn reconnect(&self, session_id: SessionId) -> AppResult<SessionInfo> {
        self.reconnect_cancellable(session_id, CancellationToken::new())
            .await
    }

    async fn reconnect_cancellable(
        &self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AppResult<SessionInfo>;

    async fn restart_cancellable(
        &self,
        _session_id: SessionId,
        _cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        Err(AppError::unsupported("The terminal service does not support explicit session restarts"))
    }

    /// Ends the connection and keeps the session with its text, so that it can be connected again.
    async fn disconnect(&self, _session_id: SessionId) -> AppResult<()> {
        Err(AppError::unsupported("The terminal service cannot disconnect a session"))
    }

    async fn reconnect_status(&self, _session_id: SessionId) -> AppResult<SessionReconnectStatus> {
        Ok(SessionReconnectStatus::default())
    }

    async fn cancel_auto_reconnect(&self, _session_id: SessionId) -> AppResult<()> {
        Ok(())
    }

    async fn close(&self, session_id: SessionId) -> AppResult<()>;

    async fn close_until(&self, session_id: SessionId, deadline: SessionDeadline) -> AppResult<()>;

    async fn close_all(&self) -> AppResult<()>;

    async fn subscribe(&self, session_id: SessionId) -> AppResult<SessionSubscription>;

    async fn execute_shell_command(
        &self,
        request: ShellCommandRequest,
        cancellation: CancellationToken,
    ) -> AppResult<ShellCommandOutcome>;
}
