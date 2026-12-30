//! Runs all terminal sessions: input, output, the terminal engine and the life cycle.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{
    Arc, Mutex as StdMutex,
    atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering},
};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use dustterm_application::sessions::logging::{OutputRecordResult, SessionOutputRecorder};
use dustterm_application::sessions::{
    AttachTransportRequest, COMMAND_BLOCK_RETENTION_LIMIT, CommandBlock, CommandBlockId,
    CommandBlockOutputIncompleteReason, CommandBlockOutputSnapshot, CommandBlockOutputState,
    CommandBlockOutputText, CommandBlockSnapshot, CommandBlockState, CommandBlockText,
    CommandBlockTextUnknownReason, CommandBlockUnknownReason, CreateSessionRequest,
    DEFAULT_SESSION_CLOSE_BUDGET, MAX_COMMAND_BLOCK_OUTPUT_BYTES, OutputRevision, ScrollRequest,
    SelectionViewport, SessionChange, SessionChangeKind, SessionCleanupPending, SessionFilter,
    SessionOpenCleanupOwner, SessionReconnectStatus, SessionRuntimeMetadata, SessionService,
    SessionSubscription, SessionTransport, SessionTransportControl, SessionTransportFactory,
    SessionTransportOpenError, ShellCommandOutcome, ShellCommandRequest, ShellCommandUnknownReason,
    TerminalCommandAvailability, TerminalCommandContext, TerminalCommandContextVersion,
    TerminalCommandUnavailableReason, TerminalHostSignal, TerminalResizeCapability,
    TerminalWriteAdmission, TerminalWriteReceipt, UiCommandLineRequest, UiInputProjection,
    UiSessionBinding, UiSnippetCommandLineRequest, UiTerminalCommandSubmissionReceipt,
    UiTerminalCommandSubmissionRequest, UiTerminalInputRequest, UiTerminalSearchRequest,
    UiTerminalSearchResult, UiTerminalSearchViewport,
    classify_command_block_text, io_transport_error, is_plain_command_enter,
};
use dustterm_domain::connections::RemoteShellDialect;
use dustterm_domain::identity::SessionId;
use dustterm_domain::sessions::{
    SessionExitStatus, SessionInfo, SessionLifecycle, SessionLifecycleEvent, SessionOwner,
    SessionTarget, TerminalSize,
};
use dustterm_terminal::ShellIntegrationMarker;
use dustterm_terminal::engine::{
    TerminalEngine, TerminalEngineError, TerminalLimits, TerminalResizePolicy,
};
use dustterm_terminal::input::{
    InputModifiers, KeyPhase, TerminalInputEvent, TerminalKey, TerminalKeyEvent, encode_input,
};
use dustterm_terminal::output_capture::{
    TerminalOutputEvent, TerminalTranscriptState, TranscriptCaptureId, TranscriptIncompleteReason,
    TranscriptUnavailableReason,
};
use dustterm_terminal::snapshot::{
    FilteredLines, PlainTextSnapshot, PlainTextSnapshotRequest, RenderSnapshot, RenderSnapshotRequest,
    TerminalPalette, TerminalSearchRequest, TerminalSearchResult, TerminalSelection,
};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{
    Mutex, Notify, OwnedSemaphorePermit, RwLock, Semaphore, broadcast, oneshot, watch,
};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::local_pty::resize_diagnostics_enabled;
use dustterm_application::{AppError, AppResult};

#[path = "sessions/auto_reconnect.rs"]
mod auto_reconnect;

#[path = "sessions/conpty_output_coalescer.rs"]
mod conpty_output_coalescer;
#[path = "sessions/editing_runtime.rs"]
mod editing_runtime;
#[path = "sessions/host_signals.rs"]
mod host_signals;

use auto_reconnect::{
    AutoReconnectContext, AutoReconnectDecision, AutoReconnectPolicy, HostReconnectCoordinator,
};
use conpty_output_coalescer::{ReaderEvent, SessionOutputReader};
use host_signals::HostSignalPublisher;

const SHELL_EVENT_CAPACITY: usize = 64;
const HOST_SIGNAL_CAPACITY: usize = 256;
const COMMAND_INTERRUPT_NONE: u8 = 0;
const COMMAND_INTERRUPT_USER_INPUT: u8 = 1;
const COMMAND_INTERRUPT_DISCONNECT: u8 = 2;
const AUTO_RECONNECT_STABILITY_WINDOW: Duration = Duration::from_secs(30);
const TERMINAL_INPUT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
static NEXT_RESIZE_DIAGNOSTIC_SESSION_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const MAX_RESIZE_DIAGNOSTIC_READER_CHUNKS: u64 = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionRuntimeConfig {
    pub terminal_limits: TerminalLimits,
    pub maximum_sessions: usize,
    pub read_chunk_bytes: usize,
    pub close_wait: Duration,
}

impl Default for SessionRuntimeConfig {
    fn default() -> Self {
        Self {
            terminal_limits: TerminalLimits::default(),
            maximum_sessions: 256,
            read_chunk_bytes: 16 * 1024,
            close_wait: DEFAULT_SESSION_CLOSE_BUDGET,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SessionTargetKind {
    Local,
    Ssh,
    Telnet,
    Serial,
    Container,
}

impl SessionTargetKind {
    const fn from_target(target: &SessionTarget) -> Self {
        match target {
            SessionTarget::Local(_) => Self::Local,
            SessionTarget::Ssh(_) => Self::Ssh,
            SessionTarget::Telnet(_) => Self::Telnet,
            SessionTarget::Serial(_) => Self::Serial,
            SessionTarget::Container(_) => Self::Container,
        }
    }
}

pub struct CompositeSessionTransportFactory {
    providers: HashMap<SessionTargetKind, Arc<dyn SessionTransportFactory>>,
}

impl CompositeSessionTransportFactory {
    pub fn new(local: Arc<dyn SessionTransportFactory>) -> Self {
        Self {
            providers: HashMap::from([(SessionTargetKind::Local, local)]),
        }
    }

    pub fn with_provider(
        mut self,
        kind: SessionTargetKind,
        provider: Arc<dyn SessionTransportFactory>,
    ) -> Self {
        self.providers.insert(kind, provider);
        self
    }
}

#[async_trait]
impl SessionTransportFactory for CompositeSessionTransportFactory {
    async fn open(
        &self,
        target: &SessionTarget,
        size: TerminalSize,
        cancel: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        let kind = SessionTargetKind::from_target(target);
        let provider = self.providers.get(&kind).ok_or(AppError::unsupported(
            "The current session target has no registered transport provider",
        ))?;
        provider.open(target, size, cancel).await
    }
}

#[derive(Clone)]
pub struct SessionManager {
    factory: Arc<dyn SessionTransportFactory>,
    runtime: tokio::runtime::Handle,
    config: SessionRuntimeConfig,
    sessions: Arc<StdMutex<SessionRegistry>>,
    lifecycle_gate: Arc<RwLock<()>>,
    shutdown_gate: Arc<Mutex<()>>,
    shutting_down: Arc<AtomicBool>,
    shutdown_complete: Arc<AtomicBool>,
    shutdown_cancel: CancellationToken,
    pending_creates: Arc<AtomicUsize>,
    pending_create_changed: Arc<Notify>,
    session_slots: Arc<Semaphore>,
    output_recorder: Option<Arc<dyn SessionOutputRecorder>>,
    pending_cleanup: Arc<Mutex<HashMap<SessionId, PendingCleanupOwner>>>,
    pending_cleanup_gate: Arc<Mutex<()>>,
    create_tasks: TaskTracker,
    auto_reconnect_enabled: Arc<AtomicBool>,
    auto_reconnect_policy: AutoReconnectPolicy,
    host_reconnect_coordinator: HostReconnectCoordinator,
    host_signals: broadcast::Sender<TerminalHostSignal>,
}

#[derive(Default)]
struct SessionRegistry {
    live: HashMap<SessionId, Arc<ManagedSession>>,
    creating: HashSet<SessionId>,
    pending_cleanup: HashSet<SessionId>,
    published_ids: HashSet<SessionId>,
}

struct SessionIdReservation {
    registry: Arc<StdMutex<SessionRegistry>>,
    session_id: SessionId,
    armed: AtomicBool,
}

impl SessionIdReservation {
    fn publish(&self, session: Arc<ManagedSession>) -> AppResult<()> {
        let mut registry = self
            .registry
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if !registry.creating.contains(&self.session_id)
            || registry.live.contains_key(&self.session_id)
            || registry.pending_cleanup.contains(&self.session_id)
            || registry.published_ids.contains(&self.session_id)
        {
            return Err(AppError::conflict("The terminal session ID is taken"));
        }
        registry.creating.remove(&self.session_id);
        registry.published_ids.insert(self.session_id.clone());
        registry.live.insert(self.session_id.clone(), session);
        self.armed.store(false, Ordering::Release);
        Ok(())
    }
}

impl Drop for SessionIdReservation {
    fn drop(&mut self) {
        if self.armed.swap(false, Ordering::AcqRel) {
            self.registry
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .creating
                .remove(&self.session_id);
        }
    }
}

struct SessionOpenCancellation<T> {
    runtime: T,
    caller: T,
}

struct SessionOpenContext {
    session_id: SessionId,
    reservation: Option<Arc<SessionIdReservation>>,
    slot: Option<OwnedSemaphorePermit>,
    cancellations: SessionOpenCancellation<CancellationToken>,
}

impl SessionManager {
    pub fn new(
        factory: Arc<dyn SessionTransportFactory>,
        runtime: tokio::runtime::Handle,
        config: SessionRuntimeConfig,
    ) -> Self {
        let maximum_sessions = config.maximum_sessions;
        let (host_signals, _) = broadcast::channel(HOST_SIGNAL_CAPACITY);
        Self {
            factory,
            runtime,
            config,
            sessions: Arc::new(StdMutex::new(SessionRegistry::default())),
            lifecycle_gate: Arc::new(RwLock::new(())),
            shutdown_gate: Arc::new(Mutex::new(())),
            shutting_down: Arc::new(AtomicBool::new(false)),
            shutdown_complete: Arc::new(AtomicBool::new(false)),
            shutdown_cancel: CancellationToken::new(),
            pending_creates: Arc::new(AtomicUsize::new(0)),
            pending_create_changed: Arc::new(Notify::new()),
            session_slots: Arc::new(Semaphore::new(maximum_sessions)),
            output_recorder: None,
            pending_cleanup: Arc::new(Mutex::new(HashMap::new())),
            pending_cleanup_gate: Arc::new(Mutex::new(())),
            create_tasks: TaskTracker::new(),
            auto_reconnect_enabled: Arc::new(AtomicBool::new(false)),
            auto_reconnect_policy: AutoReconnectPolicy::default(),
            host_reconnect_coordinator: HostReconnectCoordinator::default(),
            host_signals,
        }
    }

    pub fn with_output_recorder(mut self, recorder: Arc<dyn SessionOutputRecorder>) -> Self {
        self.output_recorder = Some(recorder);
        self
    }

    pub async fn create(&self, request: CreateSessionRequest) -> AppResult<SessionInfo> {
        self.create_cancellable(request, CancellationToken::new())
            .await
    }

    pub async fn create_cancellable(
        &self,
        request: CreateSessionRequest,
        caller_cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        self.create_with_transport_factory(request, Arc::clone(&self.factory), caller_cancellation)
            .await
    }

    pub async fn create_with_session_id(
        &self,
        request: CreateSessionRequest,
        session_id: SessionId,
        caller_cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        self.create_with_transport_factory_and_id(
            request,
            Arc::clone(&self.factory),
            caller_cancellation,
            Some(session_id),
        )
        .await
    }

    pub async fn create_with_transport_factory(
        &self,
        request: CreateSessionRequest,
        factory: Arc<dyn SessionTransportFactory>,
        caller_cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        self.create_with_transport_factory_and_id(request, factory, caller_cancellation, None)
            .await
    }

    async fn create_with_transport_factory_and_id(
        &self,
        request: CreateSessionRequest,
        factory: Arc<dyn SessionTransportFactory>,
        caller_cancellation: CancellationToken,
        requested_session_id: Option<SessionId>,
    ) -> AppResult<SessionInfo> {
        if caller_cancellation.is_cancelled() {
            return Err(AppError::cancelled("Creating the terminal session was cancelled"));
        }
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(AppError::conflict("The terminal runtime is closing"));
        }
        TerminalEngine::validate_size(request.size, self.config.terminal_limits)
            .map_err(engine_error)?;
        let cancel = self.shutdown_cancel.child_token();
        let pending = self.register_pending_creation(cancel.clone()).await?;
        let session_id = requested_session_id.unwrap_or_default();
        let reservation = self.reserve_session_id(session_id.clone())?;
        let cleanup_deadline = Instant::now() + self.config.close_wait;
        tokio::select! {
            biased;
            _ = caller_cancellation.cancelled() => return Err(AppError::cancelled("Creating the terminal session was cancelled")),
            _ = cancel.cancelled() => return Err(AppError::conflict("The terminal runtime is closing")),
            result = self.retry_all_pending_cleanup(cleanup_deadline) => result?,
        }
        let permit = Arc::clone(&self.session_slots)
            .try_acquire_owned()
            .map_err(|_| AppError::conflict("The number of terminal sessions reached its limit"))?;
        let (mut result_sender, mut result_receiver) = oneshot::channel();
        let (ack_sender, ack_receiver) = oneshot::channel();
        let manager = self.clone();
        let worker_token = caller_cancellation.child_token();
        let open_context = SessionOpenContext {
            session_id,
            reservation: Some(reservation),
            slot: Some(permit),
            cancellations: SessionOpenCancellation {
                runtime: cancel,
                caller: worker_token.clone(),
            },
        };
        let _publication = self.lifecycle_gate.read().await;
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(AppError::conflict("The terminal runtime is closing"));
        }
        self.create_tasks.spawn_on(async move {
            let mut operation =
                Box::pin(manager.create_with_permit(request, factory, open_context, pending));
            let result = tokio::select! {
                biased;
                result = &mut operation => result,
                _ = result_sender.closed() => {
                    worker_token.cancel();
                    operation.await
                }
            };
            let abandoned_session = result
                .as_ref()
                .ok()
                .map(|info| info.session_id.clone());
            match result_sender.send(result) {
                Ok(()) => {
                    let acknowledged = tokio::select! {
                        biased;
                        result = ack_receiver => result.is_ok(),
                        _ = manager.shutdown_cancel.cancelled() => false,
                    };
                    if !acknowledged
                        && let Some(session_id) = abandoned_session
                        && let Err(error) = manager
                            .close_until(
                                session_id.clone(),
                                Instant::now() + manager.config.close_wait,
                            )
                            .await
                    {
                        tracing::error!(
                            session_id = %session_id,
                            error = %error,
                            "terminal create response was abandoned and cleanup remains pending"
                        );
                    }
                }
                Err(Ok(info)) => {
                    if let Err(error) = manager
                        .close_until(info.session_id, Instant::now() + manager.config.close_wait)
                        .await
                    {
                        tracing::error!(error = %error, "abandoned terminal create could not be closed");
                    }
                }
                Err(Err(error)) => {
                    tracing::debug!(error = %error, "terminal create caller dropped before result");
                }
            }
        }, &self.runtime);
        drop(_publication);

        tokio::select! {
            biased;
            result = &mut result_receiver => {
                let result = result.map_err(|_| AppError::infrastructure("The terminal create task ended unexpectedly"))?;
                let _ = ack_sender.send(());
                if let Ok(info) = &result
                    && let SessionTarget::Ssh(target) = &info.target
                {
                    self.host_reconnect_coordinator
                        .clear_cooldown(&target.host_id);
                }
                result
            }
            _ = caller_cancellation.cancelled() => Err(AppError::cancelled("Creating the terminal session was cancelled")),
        }
    }

    fn reserve_session_id(&self, session_id: SessionId) -> AppResult<Arc<SessionIdReservation>> {
        let mut registry = self
            .sessions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if registry.live.contains_key(&session_id)
            || registry.creating.contains(&session_id)
            || registry.pending_cleanup.contains(&session_id)
            || registry.published_ids.contains(&session_id)
        {
            return Err(AppError::conflict("The terminal session ID is taken or still being cleaned up"));
        }
        registry.creating.insert(session_id.clone());
        Ok(Arc::new(SessionIdReservation {
            registry: Arc::clone(&self.sessions),
            session_id,
            armed: AtomicBool::new(true),
        }))
    }

    async fn create_with_permit(
        &self,
        request: CreateSessionRequest,
        factory: Arc<dyn SessionTransportFactory>,
        open_context: SessionOpenContext,
        mut pending: PendingCreationGuard,
    ) -> AppResult<SessionInfo> {
        let (transport, open_context) = self
            .open_transport_cancellable(
                factory.as_ref(),
                &request.target,
                request.size,
                open_context,
            )
            .await?;
        let result = self
            .attach_with_permit(
                AttachTransportRequest {
                    target: request.target,
                    owner: request.owner,
                    size: request.size,
                    initial_palette: request.initial_palette,
                },
                transport,
                open_context,
            )
            .await;
        if result.is_ok() {
            pending.disarm();
        }
        result
    }

    async fn cleanup_unpublished_transport(
        &self,
        session_id: SessionId,
        control: Arc<dyn SessionTransportControl>,
        slot: Option<OwnedSemaphorePermit>,
        primary: AppError,
    ) -> AppError {
        self.cleanup_unpublished_transport_with_reservation(
            session_id, control, slot, primary, None,
        )
        .await
    }

    async fn cleanup_unpublished_transport_with_reservation(
        &self,
        session_id: SessionId,
        control: Arc<dyn SessionTransportControl>,
        slot: Option<OwnedSemaphorePermit>,
        primary: AppError,
        reservation: Option<Arc<SessionIdReservation>>,
    ) -> AppError {
        let deadline = Instant::now() + self.config.close_wait;
        match close_unpublished_transport(&control, deadline).await {
            Ok(()) => primary,
            Err(cleanup) => {
                tracing::error!(session_id = %session_id, error = %cleanup, "unpublished terminal transport cleanup remains pending");
                self.mark_pending_cleanup(&session_id);
                self.pending_cleanup.lock().await.insert(
                    session_id,
                    PendingCleanupOwner::Transport {
                        control,
                        _slot: slot,
                        identity: Arc::new(()),
                        _id_reservation: reservation,
                    },
                );
                AppError::infrastructure_with_source(
                    "The terminal action failed; the runtime still cleans up its resources",
                    SessionCleanupPending {
                        primary_code: primary.public_code(),
                        cleanup_code: cleanup.public_code(),
                    },
                )
            }
        }
    }

    async fn cleanup_failed_open(
        &self,
        session_id: SessionId,
        open_error: SessionTransportOpenError,
        slot: Option<OwnedSemaphorePermit>,
        cancellation_error: Option<AppError>,
        reservation: Option<Arc<SessionIdReservation>>,
    ) -> AppError {
        let (provider_error, cleanup_owner) = open_error.into_parts();
        let primary = cancellation_error
            .map(|error| error.with_source(provider_error.clone()))
            .unwrap_or(provider_error);
        let Some(owner) = cleanup_owner else {
            return primary;
        };

        let deadline = Instant::now() + self.config.close_wait;
        let cleanup_result = tokio::time::timeout_at(deadline, owner.close_until(deadline)).await;
        let cleanup_error = match cleanup_result {
            Ok(Ok(())) => return primary,
            Ok(Err(error)) => error,
            Err(_) => AppError::timeout("Clean up undelivered resources of the terminal provider"),
        };
        tracing::error!(session_id = %session_id, error = %cleanup_error, "failed-open resource cleanup remains pending");
        self.mark_pending_cleanup(&session_id);
        self.pending_cleanup.lock().await.insert(
            session_id,
            PendingCleanupOwner::Open {
                owner,
                _slot: slot,
                identity: Arc::new(()),
                _id_reservation: reservation,
            },
        );
        AppError::infrastructure_with_source(
            "Creating the terminal session failed; the runtime still cleans up its resources",
            OpenCleanupFailure {
                primary,
                cleanup: cleanup_error,
            },
        )
    }

    async fn cleanup_unpublished_session(
        &self,
        session: Arc<ManagedSession>,
        primary: AppError,
        reservation: Option<Arc<SessionIdReservation>>,
    ) -> AppError {
        let session_id = session.session_id.clone();
        let deadline = Instant::now() + self.config.close_wait;
        match close_managed_session(Arc::clone(&session), deadline, None, None).await {
            Ok(_) => primary,
            Err(cleanup) => {
                tracing::error!(session_id = %session_id, error = %cleanup, "unpublished terminal session cleanup remains pending");
                self.mark_pending_cleanup(&session_id);
                self.pending_cleanup.lock().await.insert(
                    session_id,
                    PendingCleanupOwner::Session {
                        session,
                        identity: Arc::new(()),
                        _id_reservation: reservation,
                    },
                );
                AppError::infrastructure_with_source(
                    "The terminal action failed; the runtime still cleans up its resources",
                    SessionCleanupPending {
                        primary_code: primary.public_code(),
                        cleanup_code: cleanup.public_code(),
                    },
                )
            }
        }
    }

    fn mark_pending_cleanup(&self, session_id: &SessionId) {
        self.sessions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .pending_cleanup
            .insert(session_id.clone());
    }

    fn clear_pending_cleanup(&self, session_id: &SessionId) {
        self.sessions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .pending_cleanup
            .remove(session_id);
    }

    async fn retry_pending_cleanup(
        &self,
        session_id: &SessionId,
        deadline: Instant,
    ) -> AppResult<()> {
        let _gate = tokio::time::timeout_at(deadline, self.pending_cleanup_gate.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the lock of pending terminal resources"))?;
        let attempt = self
            .pending_cleanup
            .lock()
            .await
            .get(session_id)
            .map(PendingCleanupOwner::attempt);
        let Some(attempt) = attempt else {
            return Ok(());
        };
        let identity = Arc::clone(&attempt.identity);
        match attempt.cleanup(deadline).await {
            Ok(()) => {
                let mut pending = self.pending_cleanup.lock().await;
                let removed = if pending
                    .get(session_id)
                    .is_some_and(|owner| Arc::ptr_eq(owner.identity(), &identity))
                {
                    pending.remove(session_id);
                    true
                } else {
                    false
                };
                drop(pending);
                if removed {
                    self.clear_pending_cleanup(session_id);
                }
                Ok(())
            }
            Err(error) => Err(AppError::infrastructure_with_source(
                "The terminal resources are still being cleaned up; retry at shutdown",
                SessionCleanupPending {
                    primary_code: AppError::infrastructure("The terminal action waits for cleanup").public_code(),
                    cleanup_code: error.public_code(),
                },
            )),
        }
    }

    async fn retry_all_pending_cleanup(&self, deadline: Instant) -> AppResult<()> {
        let _gate = tokio::time::timeout_at(deadline, self.pending_cleanup_gate.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the lock of pending terminal resources"))?;
        let attempts = self
            .pending_cleanup
            .lock()
            .await
            .iter()
            .map(|(session_id, owner)| (session_id.clone(), owner.attempt()))
            .collect::<Vec<_>>();
        if attempts.is_empty() {
            return Ok(());
        }

        let mut cleanups = tokio::task::JoinSet::new();
        for (session_id, attempt) in attempts {
            cleanups.spawn(async move {
                let identity = Arc::clone(&attempt.identity);
                (session_id, identity, attempt.cleanup(deadline).await)
            });
        }

        let mut failures = Vec::new();
        while !cleanups.is_empty() {
            let joined = tokio::time::timeout_at(deadline, cleanups.join_next()).await;
            match joined {
                Ok(Some(Ok((session_id, identity, Ok(()))))) => {
                    let mut pending = self.pending_cleanup.lock().await;
                    let removed = if pending
                        .get(&session_id)
                        .is_some_and(|owner| Arc::ptr_eq(owner.identity(), &identity))
                    {
                        pending.remove(&session_id);
                        true
                    } else {
                        false
                    };
                    drop(pending);
                    if removed {
                        self.clear_pending_cleanup(&session_id);
                    }
                }
                Ok(Some(Ok((session_id, _identity, Err(error))))) => {
                    tracing::error!(session_id = %session_id, error = %error, "pending terminal cleanup retry failed before create");
                    failures.push(error);
                }
                Ok(Some(Err(error))) => {
                    tracing::error!(error = %error, "pending terminal cleanup retry task failed before create");
                    failures.push(AppError::infrastructure_with_source(
                        "The pending terminal cleanup task failed",
                        error,
                    ));
                }
                Ok(None) => break,
                Err(_) => {
                    cleanups.abort_all();
                    while cleanups.join_next().await.is_some() {}
                    failures.push(AppError::timeout("Clean up pending terminal resources before creating"));
                    break;
                }
            }
        }

        if failures.is_empty() {
            return Ok(());
        }
        let pending_count = self.pending_cleanup.lock().await.len();
        tracing::error!(
            pending_count,
            "terminal create blocked by pending cleanup owners"
        );
        let first_failure = failures.remove(0);
        Err(AppError::infrastructure_with_source(
            "The terminal still has resources waiting for cleanup; creating it did not start",
            PendingCleanupRetryFailure {
                pending_count,
                failures,
                first_failure,
            },
        ))
    }

    async fn attach_with_permit(
        &self,
        request: AttachTransportRequest,
        transport: SessionTransport,
        mut open_context: SessionOpenContext,
    ) -> AppResult<SessionInfo> {
        let session_id = open_context.session_id.clone();
        let reservation = match open_context.reservation.clone() {
            Some(reservation) => reservation,
            None => {
                return Err(self
                    .cleanup_unpublished_transport_with_reservation(
                        session_id,
                        Arc::clone(&transport.control),
                        open_context.slot.take(),
                        AppError::infrastructure("The terminal create context has no ID reservation"),
                        None,
                    )
                    .await);
            }
        };
        let permit = match open_context.slot.take() {
            Some(permit) => permit,
            None => {
                return Err(self
                    .cleanup_unpublished_transport_with_reservation(
                        session_id,
                        Arc::clone(&transport.control),
                        None,
                        AppError::infrastructure("The terminal create context has no capacity permit"),
                        Some(reservation),
                    )
                    .await);
            }
        };
        let cancellation = open_context.cancellations.runtime.clone();
        let caller_cancellation = open_context.cancellations.caller.clone();
        if cancellation.is_cancelled()
            || caller_cancellation.is_cancelled()
            || self.shutting_down.load(Ordering::Acquire)
        {
            let primary = if caller_cancellation.is_cancelled() {
                AppError::cancelled("Creating the terminal session was cancelled")
            } else {
                AppError::conflict("The terminal runtime is closing")
            };
            cancellation.cancel();
            return Err(self
                .cleanup_unpublished_transport_with_reservation(
                    session_id,
                    Arc::clone(&transport.control),
                    Some(permit),
                    primary,
                    Some(Arc::clone(&reservation)),
                )
                .await);
        }
        let resize_policy = match transport.control.terminal_resize_capability() {
            TerminalResizeCapability::Generic => TerminalResizePolicy::Generic,
            TerminalResizeCapability::WindowsConPty => TerminalResizePolicy::ConPty,
        };
        let engine = match TerminalEngine::new_with_resize_policy(
            session_id.clone(),
            request.size,
            self.config.terminal_limits,
            resize_policy,
        ) {
            Ok(engine) => engine,
            Err(error) => {
                return Err(self
                    .cleanup_unpublished_transport_with_reservation(
                        session_id,
                        Arc::clone(&transport.control),
                        Some(permit),
                        engine_error(error),
                        Some(Arc::clone(&reservation)),
                    )
                    .await);
            }
        };
        let mut engine = engine;
        if let Some(palette) = request.initial_palette {
            engine.set_palette(palette);
        }
        let resized = tokio::select! {
            _ = caller_cancellation.cancelled() => {
                cancellation.cancel();
                return Err(self.cleanup_unpublished_transport_with_reservation(
                    session_id,
                    Arc::clone(&transport.control),
                    Some(permit),
                    AppError::cancelled("Creating the terminal session was cancelled"),
                    Some(Arc::clone(&reservation)),
                ).await);
            }
            _ = cancellation.cancelled() => {
                return Err(self.cleanup_unpublished_transport_with_reservation(
                    session_id,
                    Arc::clone(&transport.control),
                    Some(permit),
                    AppError::conflict("The terminal runtime is closing"),
                    Some(Arc::clone(&reservation)),
                ).await);
            }
            result = transport.control.resize(request.size) => result,
        };
        if let Err(error) = resized {
            return Err(self
                .cleanup_unpublished_transport_with_reservation(
                    session_id,
                    Arc::clone(&transport.control),
                    Some(permit),
                    error,
                    Some(Arc::clone(&reservation)),
                )
                .await);
        }

        let info = SessionInfo {
            session_id: session_id.clone(),
            target: request.target,
            owner: request.owner,
            size: request.size,
            lifecycle: SessionLifecycle::Running,
            exit_status: None,
        };
        let (changes, receiver) = watch::channel(SessionChange {
            revision: 0,
            kind: SessionChangeKind::Lifecycle,
        });
        drop(receiver);
        let (shell_events, unused_shell_receiver) = broadcast::channel(SHELL_EVENT_CAPACITY);
        drop(unused_shell_receiver);
        let coalesce_cursor = conpty_output_coalescer::enabled(&info.target, &transport);
        let shell_dialect = transport.shell_dialect;
        let process_id = transport.process_id;
        let shell_integration_enabled = transport.shell_integration_enabled;
        let session = Arc::new(ManagedSession {
            session_id: session_id.clone(),
            transport_generation: AtomicU64::new(1),
            retiring_transport_generation: Mutex::new(None),
            resize_diagnostic_session_sequence: NEXT_RESIZE_DIAGNOSTIC_SESSION_SEQUENCE
                .fetch_add(1, Ordering::Relaxed),
            resize_diagnostic_generation: AtomicU64::new(0),
            resize_diagnostic_cpr_generation: AtomicU64::new(0),
            resize_diagnostic_reader_budget: AtomicU64::new(0),
            native_exit_deadline: Mutex::new(None),
            process_id: RwLock::new(process_id),
            shell_integration_enabled: RwLock::new(shell_integration_enabled),
            state: Mutex::new(SessionState {
                engine,
                info: info.clone(),
                close_history_proof: None,
            }),
            writer: Mutex::new(transport.writer),
            writer_shutdown: AtomicBool::new(false),
            control: RwLock::new(Arc::clone(&transport.control)),
            cancellation: Mutex::new(cancellation.clone()),
            changes,
            host_signals: HostSignalPublisher::new(self.host_signals.clone()),
            input_gate: Mutex::new(()),
            shell_integration: Mutex::new(ShellIntegrationState::default()),
            shell_editing: Arc::new(StdMutex::new(editing_runtime::EditingRuntime::new(
                1,
                transport.shell_editing_nonce,
            ))),
            shell_events,
            shell_dialect: RwLock::new(shell_dialect),
            operation_gate: Mutex::new(()),
            child_exit_task: Mutex::new(None),
            reader_task: Mutex::new(None),
            output_sequence: AtomicU64::new(0),
            auto_reconnect: Mutex::new(AutoReconnectRuntime::default()),
            auto_reconnect_changed: Notify::new(),
            _slot: permit,
        });
        let generation = session.transport_generation.load(Ordering::Acquire);
        let child_exit_task = self.spawn_child_exit_observer(
            Arc::clone(&session),
            Arc::clone(&transport.control),
            generation,
        );
        *session.child_exit_task.lock().await = Some(child_exit_task);
        let reader_task = self.spawn_reader(
            Arc::clone(&session),
            transport.reader,
            cancellation.clone(),
            Arc::clone(&transport.control),
            generation,
            coalesce_cursor,
        );
        *session.reader_task.lock().await = Some(reader_task);
        let publication = tokio::select! {
            _ = caller_cancellation.cancelled() => None,
            _ = cancellation.cancelled() => None,
            guard = self.lifecycle_gate.read() => Some(guard),
        };
        let Some(_publication) = publication else {
            cancellation.cancel();
            let primary = if caller_cancellation.is_cancelled() {
                AppError::cancelled("Creating the terminal session was cancelled")
            } else {
                AppError::conflict("The terminal runtime is closing")
            };
            return Err(self
                .cleanup_unpublished_session(session, primary, Some(Arc::clone(&reservation)))
                .await);
        };
        if self.shutting_down.load(Ordering::Acquire)
            || cancellation.is_cancelled()
            || caller_cancellation.is_cancelled()
        {
            drop(_publication);
            cancellation.cancel();
            let primary = if caller_cancellation.is_cancelled() {
                AppError::cancelled("Creating the terminal session was cancelled")
            } else {
                AppError::conflict("The terminal runtime is closing")
            };
            return Err(self
                .cleanup_unpublished_session(session, primary, Some(Arc::clone(&reservation)))
                .await);
        }
        if self.shutting_down.load(Ordering::Acquire)
            || cancellation.is_cancelled()
            || caller_cancellation.is_cancelled()
        {
            drop(_publication);
            cancellation.cancel();
            let primary = if caller_cancellation.is_cancelled() {
                AppError::cancelled("Creating the terminal session was cancelled")
            } else {
                AppError::conflict("The terminal runtime is closing")
            };
            return Err(self
                .cleanup_unpublished_session(session, primary, Some(Arc::clone(&reservation)))
                .await);
        }
        if let Err(error) = reservation.publish(Arc::clone(&session)) {
            drop(_publication);
            cancellation.cancel();
            return Err(self
                .cleanup_unpublished_session(session, error, Some(reservation))
                .await);
        }
        let shell_generation = session.shell_integration.lock().await.session_generation;
        transport
            .control
            .bind_session(&session_id, shell_generation);
        drop(_publication);
        Ok(session.state.lock().await.info.clone())
    }

    async fn register_pending_creation(
        &self,
        cancellation: CancellationToken,
    ) -> AppResult<PendingCreationGuard> {
        let _publication = self.lifecycle_gate.read().await;
        if self.shutting_down.load(Ordering::Acquire) || cancellation.is_cancelled() {
            return Err(AppError::conflict("The terminal runtime is closing"));
        }
        self.pending_creates.fetch_add(1, Ordering::AcqRel);
        if self.shutting_down.load(Ordering::Acquire) || cancellation.is_cancelled() {
            self.pending_creates.fetch_sub(1, Ordering::AcqRel);
            self.pending_create_changed.notify_waiters();
            return Err(AppError::conflict("The terminal runtime is closing"));
        }
        Ok(PendingCreationGuard {
            manager: self.clone(),
            cancellation,
            armed: true,
        })
    }

    async fn open_transport_cancellable(
        &self,
        factory: &dyn SessionTransportFactory,
        target: &SessionTarget,
        size: TerminalSize,
        mut open_context: SessionOpenContext,
    ) -> AppResult<(SessionTransport, SessionOpenContext)> {
        let cancellation = open_context.cancellations.runtime.clone();
        let caller_cancellation = open_context.cancellations.caller.clone();
        let session_id = open_context.session_id.clone();
        let reservation = open_context.reservation.clone();
        let mut slot = open_context.slot.take();
        if caller_cancellation.is_cancelled() {
            cancellation.cancel();
            return Err(AppError::cancelled("Creating the terminal session was cancelled"));
        }
        if cancellation.is_cancelled() {
            return Err(AppError::conflict("The terminal runtime is closing"));
        }
        let provider_cancellation = CancellationToken::new();
        let mut opening = Box::pin(factory.open(target, size, provider_cancellation.clone()));
        let cancelled = tokio::select! {
            biased;
            result = &mut opening => {
                return match result {
                    Ok(transport) if !caller_cancellation.is_cancelled() && !cancellation.is_cancelled() => {
                        open_context.slot = slot.take();
                        Ok((transport, open_context))
                    }
                    Ok(transport) => {
                        let primary = if caller_cancellation.is_cancelled() {
                            AppError::cancelled("Creating the terminal session was cancelled")
                        } else {
                            AppError::conflict("The terminal runtime is closing")
                        };
                        cancellation.cancel();
                        Err(self.cleanup_unpublished_transport_with_reservation(
                            session_id.clone(),
                            Arc::clone(&transport.control),
                            slot.take(),
                            primary,
                            reservation.clone(),
                        ).await)
                    }
                    Err(error) if caller_cancellation.is_cancelled() => Err(self.cleanup_failed_open(
                        session_id.clone(),
                        error,
                        slot.take(),
                        Some(AppError::cancelled("Creating the terminal session was cancelled")),
                        reservation.clone(),
                    ).await),
                    Err(error) if cancellation.is_cancelled() => Err(self.cleanup_failed_open(
                        session_id.clone(),
                        error,
                        slot.take(),
                        Some(AppError::conflict("The terminal runtime is closing")),
                        reservation.clone(),
                    ).await),
                    Err(error) => Err(self.cleanup_failed_open(
                        session_id.clone(), error, slot.take(), None, reservation.clone(),
                    ).await),
                };
            }
            _ = caller_cancellation.cancelled() => AppError::cancelled("Creating the terminal session was cancelled"),
            _ = cancellation.cancelled() => AppError::conflict("The terminal runtime is closing"),
        };
        cancellation.cancel();
        provider_cancellation.cancel();
        match opening.await {
            Ok(transport) => Err(self
                .cleanup_unpublished_transport_with_reservation(
                    session_id.clone(),
                    Arc::clone(&transport.control),
                    slot.take(),
                    cancelled,
                    reservation.clone(),
                )
                .await),
            Err(error) => Err(self
                .cleanup_failed_open(
                    session_id.clone(),
                    error,
                    slot.take(),
                    Some(cancelled),
                    reservation,
                )
                .await),
        }
    }

    async fn wait_for_pending_creates(&self, deadline: Instant) -> bool {
        loop {
            let changed = self.pending_create_changed.notified();
            if self.pending_creates.load(Ordering::Acquire) == 0 {
                return true;
            }
            if tokio::time::timeout_at(deadline, changed).await.is_err() {
                return self.pending_creates.load(Ordering::Acquire) == 0;
            }
        }
    }

    async fn update_auto_reconnect_setting(&self, enabled: bool) -> AppResult<()> {
        self.auto_reconnect_enabled
            .store(enabled, Ordering::Release);
        if enabled {
            return Ok(());
        }

        let sessions = {
            let registry = self
                .sessions
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            registry.live.values().cloned().collect::<Vec<_>>()
        };
        for session in sessions {
            let state = session.auto_reconnect.lock().await;
            if let Some(cancellation) = &state.cancellation {
                cancellation.cancel();
            }
            drop(state);
            session.auto_reconnect_changed.notify_one();
        }
        Ok(())
    }

    async fn schedule_auto_reconnect(&self, session: Arc<ManagedSession>, failure: AppError) {
        if !self.auto_reconnect_enabled.load(Ordering::Acquire)
            || self.shutting_down.load(Ordering::Acquire)
            || !failure.is_retryable_remote_disconnect()
        {
            return;
        }

        let (info, generation, command_active) = {
            let state = session.state.lock().await;
            let shell = session.shell_integration.lock().await;
            (
                state.info.clone(),
                shell.session_generation,
                shell.active_command.is_some(),
            )
        };
        if info.lifecycle != SessionLifecycle::Failed || command_active {
            return;
        }

        let mut runtime = session.auto_reconnect.lock().await;
        let decision = self.auto_reconnect_policy.decide(
            self.auto_reconnect_enabled.load(Ordering::Acquire),
            AutoReconnectContext {
                owner: &info.owner,
                target: &info.target,
                failure: &failure,
                manually_closed: false,
                exit_status: info.exit_status.as_ref(),
                attempts_started: runtime.attempts_started,
                session_generation: generation,
            },
        );
        if !matches!(decision, AutoReconnectDecision::Retry(_)) {
            return;
        }

        runtime.active = true;
        runtime.max_attempts = self.auto_reconnect_policy.max_attempts();
        runtime.last_error = Some(failure.public_message().to_owned());
        runtime.pending_failure = Some(failure);
        if !runtime
            .task
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            let cancellation = self.shutdown_cancel.child_token();
            runtime.cancellation = Some(cancellation.clone());
            let manager = self.clone();
            let task_session = Arc::clone(&session);
            runtime.task = Some(self.runtime.spawn(async move {
                manager
                    .run_auto_reconnect_supervisor(task_session, cancellation)
                    .await;
            }));
        }
        drop(runtime);
        session.auto_reconnect_changed.notify_one();
        notify_lifecycle_change(&session);
    }

    async fn run_auto_reconnect_supervisor(
        &self,
        session: Arc<ManagedSession>,
        cancellation: CancellationToken,
    ) {
        'supervisor: loop {
            loop {
                if cancellation.is_cancelled() || self.shutting_down.load(Ordering::Acquire) {
                    break;
                }
                let pending = session.auto_reconnect.lock().await.pending_failure.take();
                let Some(failure) = pending else {
                    let changed = session.auto_reconnect_changed.notified();
                    tokio::pin!(changed);
                    if session
                        .auto_reconnect
                        .lock()
                        .await
                        .pending_failure
                        .is_some()
                    {
                        continue;
                    }
                    tokio::select! {
                        _ = cancellation.cancelled() => break,
                        _ = changed => continue,
                    }
                };

                let (info, generation, command_active) = {
                    let state = session.state.lock().await;
                    let shell = session.shell_integration.lock().await;
                    (
                        state.info.clone(),
                        shell.session_generation,
                        shell.active_command.is_some(),
                    )
                };
                if info.lifecycle != SessionLifecycle::Failed {
                    tracing::debug!(
                        session_id = %session.session_id,
                        lifecycle = ?info.lifecycle,
                        "automatic reconnect ignored a stale failure"
                    );
                    break;
                }
                if command_active {
                    tracing::debug!(
                        session_id = %session.session_id,
                        "automatic reconnect suppressed while a managed shell command is active"
                    );
                    break;
                }
                let attempts_started = session.auto_reconnect.lock().await.attempts_started;
                let decision = self.auto_reconnect_policy.decide(
                    self.auto_reconnect_enabled.load(Ordering::Acquire),
                    AutoReconnectContext {
                        owner: &info.owner,
                        target: &info.target,
                        failure: &failure,
                        manually_closed: false,
                        exit_status: info.exit_status.as_ref(),
                        attempts_started,
                        session_generation: generation,
                    },
                );
                let plan = match decision {
                    AutoReconnectDecision::Retry(plan) => plan,
                    AutoReconnectDecision::Suppressed(reason) => {
                        tracing::debug!(
                            session_id = %session.session_id,
                            ?reason,
                            "automatic reconnect suppressed"
                        );
                        break;
                    }
                };
                {
                    let mut runtime = session.auto_reconnect.lock().await;
                    runtime.active = true;
                    runtime.attempts_started = plan.attempt;
                    runtime.max_attempts = self.auto_reconnect_policy.max_attempts();
                    runtime.last_error = Some(failure.public_message().to_owned());
                }
                notify_lifecycle_change(&session);

                tokio::select! {
                    _ = cancellation.cancelled() => break,
                    _ = tokio::time::sleep(plan.delay) => {}
                }
                let host_id = match &info.target {
                    SessionTarget::Ssh(target) => Some(target.host_id.clone()),
                    _ => None,
                };
                let host_permit = if let Some(host_id) = host_id.as_ref() {
                    let Some(permit) = self
                        .host_reconnect_coordinator
                        .acquire(host_id, &cancellation)
                        .await
                    else {
                        break;
                    };
                    Some(permit)
                } else {
                    None
                };
                let (current_lifecycle, current_generation) = {
                    let state = session.state.lock().await;
                    let shell = session.shell_integration.lock().await;
                    (state.info.lifecycle, shell.session_generation)
                };
                let plan_is_current = self
                    .auto_reconnect_policy
                    .validate_plan(
                        plan,
                        self.auto_reconnect_enabled.load(Ordering::Acquire),
                        cancellation.is_cancelled() || self.shutting_down.load(Ordering::Acquire),
                        current_generation,
                    )
                    .is_ok()
                    && current_lifecycle == SessionLifecycle::Failed;
                if !plan_is_current {
                    drop(host_permit);
                    break;
                }

                let recovery_result = self
                    .recover_session_cancellable_mode(
                        session.session_id.clone(),
                        cancellation.clone(),
                        SessionRecoveryMode::AutomaticReconnect,
                    )
                    .await;
                if let Some(host_id) = host_id.as_ref() {
                    match &recovery_result {
                        Ok(_) => self.host_reconnect_coordinator.record_auto_success(host_id),
                        Err(error)
                            if error.public_code()
                                != dustterm_application::PublicErrorCode::Cancelled =>
                        {
                            self.host_reconnect_coordinator.record_auto_failure(host_id);
                        }
                        Err(_) => {}
                    }
                }
                drop(host_permit);

                match recovery_result {
                    Ok(_) => {
                        let connected_generation = {
                            let shell = session.shell_integration.lock().await;
                            shell.session_generation
                        };
                        let stability_deadline = Instant::now() + AUTO_RECONNECT_STABILITY_WINDOW;
                        loop {
                            tokio::select! {
                                _ = cancellation.cancelled() => break,
                                _ = session.auto_reconnect_changed.notified() => {
                                    if session
                                        .auto_reconnect
                                        .lock()
                                        .await
                                        .pending_failure
                                        .is_some()
                                    {
                                        break;
                                    }
                                }
                                _ = tokio::time::sleep_until(stability_deadline) => break,
                            }
                        }
                        if cancellation.is_cancelled() {
                            break;
                        }
                        let (lifecycle, generation) = {
                            let state = session.state.lock().await;
                            let shell = session.shell_integration.lock().await;
                            (state.info.lifecycle, shell.session_generation)
                        };
                        if lifecycle == SessionLifecycle::Running
                            && generation == connected_generation
                        {
                            let mut runtime = session.auto_reconnect.lock().await;
                            if runtime.pending_failure.is_none() {
                                runtime.attempts_started = 0;
                                break;
                            }
                        } else if lifecycle != SessionLifecycle::Failed {
                            break;
                        }
                    }
                    Err(error)
                        if error.is_retryable_remote_disconnect()
                            || matches!(
                                error.public_code(),
                                dustterm_application::PublicErrorCode::Timeout
                                    | dustterm_application::PublicErrorCode::Infrastructure
                            ) =>
                    {
                        tracing::debug!(
                            event = "TERMINAL_AUTO_RECONNECT_ATTEMPT_FAILED",
                            session_id = %session.session_id,
                            attempt = plan.attempt,
                            code = error.public_code().as_str(),
                            "automatic reconnect attempt failed; retry remains eligible"
                        );
                        let mut runtime = session.auto_reconnect.lock().await;
                        runtime.last_error = Some(error.public_message().to_owned());
                        runtime.pending_failure = Some(error);
                        drop(runtime);
                        session.auto_reconnect_changed.notify_one();
                    }
                    Err(error) => {
                        tracing::debug!(
                            event = "TERMINAL_AUTO_RECONNECT_ATTEMPT_STOPPED",
                            session_id = %session.session_id,
                            attempt = plan.attempt,
                            code = error.public_code().as_str(),
                            "automatic reconnect stopped after a non-retryable failure"
                        );
                        if error.public_code() != dustterm_application::PublicErrorCode::Cancelled {
                            session.auto_reconnect.lock().await.last_error =
                                Some(error.public_message().to_owned());
                        }
                        break;
                    }
                }
            }

            let session_failed =
                session.state.lock().await.info.lifecycle == SessionLifecycle::Failed;
            let mut runtime = session.auto_reconnect.lock().await;
            let has_retry_to_process = session_failed
                && self.auto_reconnect_enabled.load(Ordering::Acquire)
                && !self.shutting_down.load(Ordering::Acquire)
                && runtime.pending_failure.is_some();
            if has_retry_to_process {
                drop(runtime);
                session.auto_reconnect_changed.notify_one();
                continue 'supervisor;
            }
            let was_active = runtime.active;
            runtime.active = false;
            runtime.attempts_started = 0;
            runtime.pending_failure = None;
            runtime.cancellation = None;
            runtime.task = None;
            drop(runtime);
            session.auto_reconnect_changed.notify_one();
            if was_active {
                notify_lifecycle_change(&session);
            }
            return;
        }
    }

    async fn cancel_auto_reconnect_until(
        session: &ManagedSession,
        deadline: Instant,
    ) -> AppResult<()> {
        {
            let runtime = tokio::time::timeout_at(deadline, session.auto_reconnect.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the automatic reconnect state lock"))?;
            if let Some(cancellation) = &runtime.cancellation {
                cancellation.cancel();
            }
            session.auto_reconnect_changed.notify_one();
        }

        loop {
            let changed = session.auto_reconnect_changed.notified();
            tokio::pin!(changed);
            let finished = {
                let mut runtime = tokio::time::timeout_at(deadline, session.auto_reconnect.lock())
                    .await
                    .map_err(|_| AppError::timeout("Wait for the automatic reconnect cleanup lock"))?;
                if let Some(cancellation) = &runtime.cancellation {
                    cancellation.cancel();
                }
                let has_task = runtime.task.is_some();
                let task_finished = runtime.task.as_ref().is_some_and(|task| task.is_finished());
                match (has_task, task_finished) {
                    (true, true) => {
                        runtime.cancellation = None;
                        runtime.pending_failure = None;
                        runtime.task.take()
                    }
                    (true, false) => None,
                    (false, _) => {
                        runtime.cancellation = None;
                        runtime.pending_failure = None;
                        return Ok(());
                    }
                }
            };
            if let Some(task) = finished {
                tokio::time::timeout_at(deadline, task)
                    .await
                    .map_err(|_| AppError::timeout("Wait for the automatic reconnect task to join"))?
                    .map_err(|error| {
                        AppError::infrastructure_with_source("The automatic reconnect task failed", error)
                    })?;
                return Ok(());
            }
            tokio::time::timeout_at(deadline, changed)
                .await
                .map_err(|_| AppError::timeout("Wait for the automatic reconnect to be cancelled"))?;
        }
    }

    fn spawn_reader(
        &self,
        session: Arc<ManagedSession>,
        reader: std::pin::Pin<Box<dyn AsyncRead + Send + 'static>>,
        cancellation: CancellationToken,
        control: Arc<dyn SessionTransportControl>,
        transport_generation: u64,
        coalesce_cursor: bool,
    ) -> JoinHandle<()> {
        let maximum_chunk = self.config.read_chunk_bytes.clamp(1, 1024 * 1024);
        let close_wait = self.config.close_wait;
        let output_recorder = self.output_recorder.clone();
        let manager = self.clone();
        self.runtime.spawn(async move {
            let session_generation = session.shell_integration.lock().await.session_generation;
            let bell_stop = CancellationToken::new();
            let _bell_stop_guard = bell_stop.clone().drop_guard();
            let bell_worker = tokio::spawn({
                let publisher = session.host_signals.clone();
                let session_id = session.session_id.clone();
                let cancellation = bell_stop.clone();
                async move {
                    publisher
                        .run_bells(session_id, session_generation, cancellation)
                        .await
                }
            });
            let mut buffer = vec![0_u8; maximum_chunk];
            let bash_probe = editing_runtime::BashProbeGate::new(
                Arc::clone(&session.shell_editing),
                transport_generation,
            );
            let mut reader =
                SessionOutputReader::new(reader, cancellation.clone(), coalesce_cursor)
                    .with_bash_probe(Some(bash_probe));
            let mut exit_confirmation_deadline: Option<Instant> = None;
            loop {
                let event = match exit_confirmation_deadline {
                    Some(deadline) => {
                        match tokio::time::timeout_at(deadline, reader.read(&mut buffer)).await {
                            Ok(event) => event,
                            Err(_) => {
                                cancellation.cancel();
                                mark_writer_failure(&session, transport_generation).await;
                                break;
                            }
                        }
                    }
                    None => reader.read(&mut buffer).await,
                };
                match event {
                    ReaderEvent::Cancelled => break,
                    ReaderEvent::End => {
                        let remaining = reader.finish();
                        let write_responses = exit_confirmation_deadline.is_none();
                        let mut confirmation_deadline = exit_confirmation_deadline;
                        let context = ReaderDeliveryContext {
                            output_recorder: output_recorder.as_ref(),
                            control: control.as_ref(),
                            transport_generation,
                            close_wait,
                            editing_invalidated: false,
                            write_responses,
                        };
                        if deliver_reader_batch(&session, &remaining, &[], context)
                            .await
                            .is_err()
                        {
                            if !ssh_parser_failure_keeps_reader(&session, transport_generation)
                                .await
                            {
                                cancellation.cancel();
                                mark_writer_failure(&session, transport_generation).await;
                                break;
                            }
                            confirmation_deadline.get_or_insert(Instant::now() + close_wait);
                        }
                        if let Some(error) = mark_reader_exit(
                            &session,
                            control.as_ref(),
                            transport_generation,
                            close_wait,
                            confirmation_deadline,
                        )
                        .await
                        {
                            tracing::debug!(
                                session_id = %session.session_id,
                                error = %error,
                                "terminal reader ended without a confirmed exit status"
                            );
                            let lifecycle = session.state.lock().await.info.lifecycle;
                            if lifecycle != SessionLifecycle::Exited {
                                manager
                                    .schedule_auto_reconnect(Arc::clone(&session), error)
                                    .await;
                            }
                        }
                        break;
                    }
                    ReaderEvent::Failed(error) => {
                        let remaining = reader.finish();
                        let write_responses = exit_confirmation_deadline.is_none();
                        let context = ReaderDeliveryContext {
                            output_recorder: output_recorder.as_ref(),
                            control: control.as_ref(),
                            transport_generation,
                            close_wait,
                            editing_invalidated: false,
                            write_responses,
                        };
                        if deliver_reader_batch(&session, &remaining, &[], context)
                            .await
                            .is_err()
                            && !ssh_parser_failure_keeps_reader(&session, transport_generation)
                                .await
                        {
                            cancellation.cancel();
                            mark_writer_failure(&session, transport_generation).await;
                            break;
                        }
                        mark_reader_failure(&session, transport_generation, error).await;
                        break;
                    }
                    ReaderEvent::Data(filtered) => {
                        let write_responses = exit_confirmation_deadline.is_none();
                        let editing_invalidated = filtered.overflowed
                            && editing_runtime::invalidate(&session, transport_generation);
                        let context = ReaderDeliveryContext {
                            output_recorder: output_recorder.as_ref(),
                            control: control.as_ref(),
                            transport_generation,
                            close_wait,
                            editing_invalidated,
                            write_responses,
                        };
                        if deliver_reader_batch(
                            &session,
                            &filtered.visible,
                            &filtered.frames,
                            context,
                        )
                        .await
                        .is_err()
                        {
                            if !ssh_parser_failure_keeps_reader(&session, transport_generation)
                                .await
                            {
                                cancellation.cancel();
                                mark_writer_failure(&session, transport_generation).await;
                                break;
                            }
                            if exit_confirmation_deadline.is_none() {
                                reader.disable_coalescing();
                                exit_confirmation_deadline = Some(Instant::now() + close_wait);
                            }
                        }
                    }
                }
            }
            bell_stop.cancel();
            if let Err(error) = bell_worker.await {
                tracing::warn!(%error, "terminal bell worker failed");
            }
        })
    }

    fn spawn_child_exit_observer(
        &self,
        session: Arc<ManagedSession>,
        control: Arc<dyn SessionTransportControl>,
        transport_generation: u64,
    ) -> JoinHandle<()> {
        let close_wait = self.config.close_wait;
        self.runtime.spawn(async move {
            match control.observe_child_exit().await {
                Ok(Some(status)) => {
                    let candidate_deadline = Instant::now() + close_wait;
                    let Some(deadline) = publish_native_child_exit(
                        &session,
                        transport_generation,
                        status,
                        candidate_deadline,
                    )
                    .await
                    else {
                        return;
                    };
                    match tokio::time::timeout_at(
                        deadline,
                        control.release_after_child_exit_until(deadline),
                    )
                    .await
                    {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => tracing::debug!(
                            event = "LOCAL_PTY_NATURAL_RELEASE_UNAVAILABLE_OR_FAILED",
                            code = error.public_code().as_str(),
                            "native child exited; output reader retains its owner"
                        ),
                        Err(_) => tracing::warn!(
                            event = "LOCAL_PTY_NATURAL_RELEASE_TIMEOUT",
                            code = "timeout",
                            "native child exited; PTY release owner remains pending"
                        ),
                    }
                }
                Ok(None) => {}
                Err(error) => tracing::warn!(
                    event = "SESSION_NATIVE_EXIT_OBSERVATION_FAILED",
                    code = error.public_code().as_str(),
                    "transport could not confirm a native child exit"
                ),
            }
        })
    }

    async fn session(&self, session_id: &SessionId) -> AppResult<Arc<ManagedSession>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .live
            .get(session_id)
            .cloned()
            .ok_or_else(|| AppError::not_found("The terminal session does not exist"))
    }

    pub async fn close_all_until(&self, deadline: Instant) -> AppResult<()> {
        close_all_until(self, deadline).await
    }
}

struct PendingCreationGuard {
    manager: SessionManager,
    cancellation: CancellationToken,
    armed: bool,
}

impl PendingCreationGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingCreationGuard {
    fn drop(&mut self) {
        if self.armed {
            self.cancellation.cancel();
        }
        self.manager.pending_creates.fetch_sub(1, Ordering::AcqRel);
        self.manager.pending_create_changed.notify_waiters();
    }
}

struct RestartAbandonGuard {
    cancellation: CancellationToken,
}

impl Drop for RestartAbandonGuard {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

enum PendingCleanupOwner {
    Transport {
        control: Arc<dyn SessionTransportControl>,
        _slot: Option<OwnedSemaphorePermit>,
        identity: Arc<()>,
        _id_reservation: Option<Arc<SessionIdReservation>>,
    },
    Open {
        owner: Arc<dyn SessionOpenCleanupOwner>,
        _slot: Option<OwnedSemaphorePermit>,
        identity: Arc<()>,
        _id_reservation: Option<Arc<SessionIdReservation>>,
    },
    Session {
        session: Arc<ManagedSession>,
        identity: Arc<()>,
        _id_reservation: Option<Arc<SessionIdReservation>>,
    },
}

struct PendingCleanupAttempt {
    identity: Arc<()>,
    operation: PendingCleanupOperation,
}

enum PendingCleanupOperation {
    Transport(Arc<dyn SessionTransportControl>),
    Open(Arc<dyn SessionOpenCleanupOwner>),
    Session(Arc<ManagedSession>),
}

impl PendingCleanupOwner {
    fn attempt(&self) -> PendingCleanupAttempt {
        match self {
            Self::Transport {
                control, identity, ..
            } => PendingCleanupAttempt {
                identity: Arc::clone(identity),
                operation: PendingCleanupOperation::Transport(Arc::clone(control)),
            },
            Self::Open {
                owner, identity, ..
            } => PendingCleanupAttempt {
                identity: Arc::clone(identity),
                operation: PendingCleanupOperation::Open(Arc::clone(owner)),
            },
            Self::Session {
                session, identity, ..
            } => PendingCleanupAttempt {
                identity: Arc::clone(identity),
                operation: PendingCleanupOperation::Session(Arc::clone(session)),
            },
        }
    }

    fn identity(&self) -> &Arc<()> {
        match self {
            Self::Transport { identity, .. }
            | Self::Open { identity, .. }
            | Self::Session { identity, .. } => identity,
        }
    }
}

impl PendingCleanupAttempt {
    async fn cleanup(self, deadline: Instant) -> AppResult<()> {
        match self.operation {
            PendingCleanupOperation::Transport(control) => {
                close_unpublished_transport(&control, deadline).await
            }
            PendingCleanupOperation::Open(owner) => owner.close_until(deadline).await,
            PendingCleanupOperation::Session(session) => {
                close_managed_session(session, deadline, None, None)
                    .await
                    .map(|_| ())
            }
        }
    }
}

#[derive(Debug)]
struct OpenCleanupFailure {
    primary: AppError,
    cleanup: AppError,
}

impl std::fmt::Display for OpenCleanupFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "open={}; cleanup={}",
            self.primary.public_code().as_str(),
            self.cleanup.public_code().as_str()
        )
    }
}

impl std::error::Error for OpenCleanupFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.primary)
    }
}

#[derive(Debug)]
struct PendingCleanupRetryFailure {
    pending_count: usize,
    first_failure: AppError,
    failures: Vec<AppError>,
}

impl std::fmt::Display for PendingCleanupRetryFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} pending cleanup owner(s); first failure={}; additional failures={}",
            self.pending_count,
            self.first_failure.public_code().as_str(),
            self.failures.len()
        )
    }
}

impl std::error::Error for PendingCleanupRetryFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.first_failure)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionRecoveryMode {
    AutomaticReconnect,
    ExplicitReconnect,
    ExplicitRestart,
    /// Only the first half of a restart: the old connection ends and no new one is opened.
    Disconnect,
}

impl SessionRecoveryMode {
    fn cancelled_error(self) -> AppError {
        AppError::cancelled(match self {
            Self::AutomaticReconnect => "The automatic reconnect was cancelled",
            Self::ExplicitReconnect => "Reconnecting the terminal was cancelled",
            Self::ExplicitRestart => "Restarting the terminal was cancelled",
            Self::Disconnect => "Disconnecting the terminal was cancelled",
        })
    }

    fn runtime_closing_error(self) -> AppError {
        AppError::conflict(match self {
            Self::AutomaticReconnect => "The runtime is closing during the terminal's automatic reconnect",
            Self::ExplicitReconnect => "The runtime is closing during the terminal reconnect",
            Self::ExplicitRestart => "The runtime is closing during the terminal restart",
            Self::Disconnect => "The runtime is closing while the terminal disconnects",
        })
    }

    fn started_event(self) -> SessionLifecycleEvent {
        match self {
            Self::ExplicitRestart | Self::Disconnect => SessionLifecycleEvent::RestartStarted,
            Self::AutomaticReconnect | Self::ExplicitReconnect => {
                SessionLifecycleEvent::ReconnectStarted
            }
        }
    }

    fn accepts_unknown_exit_status(self, previous: SessionLifecycle) -> bool {
        matches!(self, Self::ExplicitRestart | Self::Disconnect)
            || matches!(
                previous,
                SessionLifecycle::Exited | SessionLifecycle::Failed
            )
    }
}

impl SessionManager {
    async fn recover_session_cancellable_mode(
        &self,
        session_id: SessionId,
        caller_cancellation: CancellationToken,
        mode: SessionRecoveryMode,
    ) -> AppResult<SessionInfo> {
        if caller_cancellation.is_cancelled() {
            return Err(mode.cancelled_error());
        }
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(mode.runtime_closing_error());
        }
        let session = self.session(&session_id).await?;
        let deadline = Instant::now() + self.config.close_wait;
        if mode != SessionRecoveryMode::AutomaticReconnect {
            Self::cancel_auto_reconnect_until(&session, deadline).await?;
            session.auto_reconnect.lock().await.attempts_started = 0;
        }
        self.retry_pending_cleanup(&session_id, deadline).await?;
        interrupt_active_shell_command(&session, COMMAND_INTERRUPT_DISCONNECT).await;
        let _operation = tokio::select! {
            _ = caller_cancellation.cancelled() => return Err(mode.cancelled_error()),
            result = tokio::time::timeout_at(deadline, session.operation_gate.lock()) => {
                result.map_err(|_| AppError::infrastructure("Waiting for the terminal reconnect lock timed out"))?
            }
        };
        let _input = tokio::select! {
            _ = caller_cancellation.cancelled() => return Err(mode.cancelled_error()),
            result = tokio::time::timeout_at(deadline, session.input_gate.lock()) => {
                result.map_err(|_| AppError::infrastructure("Waiting for the terminal input lock timed out"))?
            }
        };
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(mode.runtime_closing_error());
        }
        let retiring_transport_generation = session.transport_generation.load(Ordering::Acquire);
        let previous = {
            // Gate and lifecycle use the same lock order as failure callbacks: retirement first, state second.
            // Installing the generation before `Starting` makes any racing old-reader error either finish
            // before recovery starts or observe retirement and leave the new owner untouched.
            let mut retirement = session.retiring_transport_generation.lock().await;
            let previous_retirement = *retirement;
            *retirement = Some(retiring_transport_generation);
            let mut state = session.state.lock().await;
            let previous = state.info.clone();
            let event = mode.started_event();
            let conflict = match mode {
                SessionRecoveryMode::ExplicitRestart => "The terminal cannot restart in place in its current state",
                SessionRecoveryMode::Disconnect => "The terminal cannot disconnect in its current state",
                SessionRecoveryMode::AutomaticReconnect
                | SessionRecoveryMode::ExplicitReconnect => "The terminal cannot reconnect in place in its current state",
            };
            if transition_session_lifecycle(&mut state, event).is_err() {
                *retirement = previous_retirement;
                return Err(AppError::conflict(conflict));
            }
            session.changes.send_replace(SessionChange {
                revision: state.engine.revision().wrapping_add(1),
                kind: SessionChangeKind::Lifecycle,
            });
            previous
        };

        let was_disconnected = mode.accepts_unknown_exit_status(previous.lifecycle);
        let retirement = async {
            shutdown_session_writer(&session, deadline).await?;
            let old_control = tokio::time::timeout_at(deadline, session.control.read())
                .await
                .map_err(|_| AppError::infrastructure("Waiting for the terminal transport control lock timed out"))?
                .clone();
            old_control.close_until(deadline).await?;
            wait_for_closed_transport_exit(
                old_control.as_ref(),
                &session.session_id,
                deadline,
                was_disconnected,
            )
            .await?;
            join_reader(&session, deadline).await?;
            join_child_exit_observer(&session, deadline).await?;
            Ok::<(), AppError>(())
        }
        .await;
        if let Err(error) = retirement {
            mark_reconnect_failed(&session, Some(&error)).await;
            return Err(error);
        }
        if let Ok(current_cancellation) =
            tokio::time::timeout_at(deadline, session.cancellation.lock()).await
        {
            current_cancellation.cancel();
        }

        if mode == SessionRecoveryMode::Disconnect {
            session.auto_reconnect.lock().await.last_error = None;
            mark_reconnect_failed(&session, None).await;
            return Ok(session.state.lock().await.info.clone());
        }
        if caller_cancellation.is_cancelled() {
            mark_reconnect_failed(&session, None).await;
            return Err(mode.cancelled_error());
        }
        let cancellation = self.shutdown_cancel.child_token();
        let mut pending = match self.register_pending_creation(cancellation.clone()).await {
            Ok(pending) => pending,
            Err(error) => {
                mark_reconnect_failed(&session, Some(&error)).await;
                return Err(error);
            }
        };
        let transport = match self
            .open_transport_cancellable(
                self.factory.as_ref(),
                &previous.target,
                previous.size,
                SessionOpenContext {
                    session_id: session_id.clone(),
                    reservation: None,
                    slot: None,
                    cancellations: SessionOpenCancellation {
                        runtime: cancellation.clone(),
                        caller: caller_cancellation.clone(),
                    },
                },
            )
            .await
        {
            Ok((transport, _open_context)) => transport,
            Err(error) => {
                mark_reconnect_failed(&session, Some(&error)).await;
                return Err(error);
            }
        };
        let resized = tokio::select! {
            _ = caller_cancellation.cancelled() => {
                cancellation.cancel();
                let cleanup = self.cleanup_unpublished_transport(
                    session_id.clone(),
                    Arc::clone(&transport.control),
                    None,
                    mode.cancelled_error(),
                ).await;
                mark_reconnect_failed(&session, Some(&cleanup)).await;
                return Err(cleanup);
            }
            _ = cancellation.cancelled() => {
                let cleanup = self.cleanup_unpublished_transport(
                    session_id.clone(),
                    Arc::clone(&transport.control),
                    None,
                    mode.runtime_closing_error(),
                ).await;
                mark_reconnect_failed(&session, Some(&cleanup)).await;
                return Err(cleanup);
            }
            result = transport.control.resize(previous.size) => result,
        };
        if let Err(error) = resized {
            let error = self
                .cleanup_unpublished_transport(
                    session_id.clone(),
                    Arc::clone(&transport.control),
                    None,
                    error,
                )
                .await;
            mark_reconnect_failed(&session, Some(&error)).await;
            return Err(error);
        }

        let publication = tokio::select! {
            _ = caller_cancellation.cancelled() => None,
            _ = cancellation.cancelled() => None,
            guard = self.lifecycle_gate.read() => Some(guard),
        };
        let Some(_publication) = publication else {
            let primary = if caller_cancellation.is_cancelled() {
                mode.cancelled_error()
            } else {
                mode.runtime_closing_error()
            };
            let cleanup = self
                .cleanup_unpublished_transport(
                    session_id.clone(),
                    Arc::clone(&transport.control),
                    None,
                    primary,
                )
                .await;
            mark_reconnect_failed(&session, Some(&cleanup)).await;
            return Err(cleanup);
        };
        if cancellation.is_cancelled()
            || caller_cancellation.is_cancelled()
            || self.shutting_down.load(Ordering::Acquire)
        {
            drop(_publication);
            let primary = if caller_cancellation.is_cancelled() {
                mode.cancelled_error()
            } else {
                mode.runtime_closing_error()
            };
            let cleanup = self
                .cleanup_unpublished_transport(
                    session_id.clone(),
                    Arc::clone(&transport.control),
                    None,
                    primary,
                )
                .await;
            mark_reconnect_failed(&session, Some(&cleanup)).await;
            return Err(cleanup);
        }

        {
            let mut state = session.state.lock().await;
            if cancellation.is_cancelled()
                || caller_cancellation.is_cancelled()
                || self.shutting_down.load(Ordering::Acquire)
            {
                drop(state);
                drop(_publication);
                let primary = if caller_cancellation.is_cancelled() {
                    mode.cancelled_error()
                } else {
                    mode.runtime_closing_error()
                };
                let cleanup = self
                    .cleanup_unpublished_transport(
                        session_id.clone(),
                        Arc::clone(&transport.control),
                        None,
                        primary,
                    )
                    .await;
                mark_reconnect_failed(&session, Some(&cleanup)).await;
                return Err(cleanup);
            }
            let reset = if matches!(previous.target, SessionTarget::Serial(_)) {
                state.engine.continue_after_reconnect();
                Ok(())
            } else {
                state.engine.reset_for_reconnect()
            };
            if let Err(error) = reset {
                drop(state);
                drop(_publication);
                let error = self
                    .cleanup_unpublished_transport(
                        session_id.clone(),
                        Arc::clone(&transport.control),
                        None,
                        engine_error(error),
                    )
                    .await;
                mark_reconnect_failed(&session, Some(&error)).await;
                return Err(error);
            }
            let mut shell = session.shell_integration.lock().await;
            shell.reset_for_reconnect();
            session.changes.send_replace(SessionChange {
                revision: state.engine.revision(),
                kind: SessionChangeKind::Output,
            });
        }
        *session.shell_dialect.write().await = transport.shell_dialect;
        *session.process_id.write().await = transport.process_id;
        *session.shell_integration_enabled.write().await = transport.shell_integration_enabled;
        let coalesce_cursor = conpty_output_coalescer::enabled(&previous.target, &transport);
        let new_control = Arc::clone(&transport.control);
        let transport_generation = session
            .transport_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        *session
            .shell_editing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            editing_runtime::EditingRuntime::new(
                transport_generation,
                transport.shell_editing_nonce,
            );
        *session.native_exit_deadline.lock().await = None;
        *session.writer.lock().await = transport.writer;
        session.writer_shutdown.store(false, Ordering::Release);
        *session.control.write().await = Arc::clone(&new_control);
        {
            let mut current_cancellation = session.cancellation.lock().await;
            *current_cancellation = cancellation.clone();
        }
        {
            let mut state = session.state.lock().await;
            if cancellation.is_cancelled()
                || caller_cancellation.is_cancelled()
                || self.shutting_down.load(Ordering::Acquire)
            {
                let _ =
                    transition_session_lifecycle(&mut state, SessionLifecycleEvent::CloseRequested);
                drop(state);
                drop(_publication);
                let primary = if caller_cancellation.is_cancelled() {
                    mode.cancelled_error()
                } else {
                    mode.runtime_closing_error()
                };
                let cleanup = self
                    .cleanup_unpublished_transport(
                        session_id.clone(),
                        Arc::clone(&new_control),
                        None,
                        primary,
                    )
                    .await;
                mark_reconnect_failed(&session, Some(&cleanup)).await;
                return Err(cleanup);
            }
            if transition_session_lifecycle(&mut state, SessionLifecycleEvent::ReconnectSucceeded)
                .is_err()
            {
                drop(state);
                drop(_publication);
                let cleanup = self
                    .cleanup_unpublished_transport(
                        session_id.clone(),
                        Arc::clone(&new_control),
                        None,
                        AppError::conflict("The terminal session restore result expired; a closed session cannot be revived"),
                    )
                    .await;
                mark_reconnect_failed(&session, Some(&cleanup)).await;
                return Err(cleanup);
            }
            state.info.exit_status = None;
            let shell_generation = session.shell_integration.lock().await.session_generation;
            new_control.bind_session(&session_id, shell_generation);
            {
                let mut runtime = session.auto_reconnect.lock().await;
                runtime.active = false;
                runtime.last_error = None;
            }
            session.changes.send_replace(SessionChange {
                revision: state.engine.revision(),
                kind: SessionChangeKind::Lifecycle,
            });
        }
        {
            // The old reader has been joined before publication; clear only its marker before the new
            // reader is spawned, so a new-generation write failure is never treated as retirement noise.
            let mut retirement = session.retiring_transport_generation.lock().await;
            if *retirement == Some(retiring_transport_generation) {
                *retirement = None;
            }
        }
        let child_exit_task = self.spawn_child_exit_observer(
            Arc::clone(&session),
            Arc::clone(&new_control),
            transport_generation,
        );
        *session.child_exit_task.lock().await = Some(child_exit_task);
        let reader_task = self.spawn_reader(
            Arc::clone(&session),
            transport.reader,
            cancellation,
            new_control,
            transport_generation,
            coalesce_cursor,
        );
        *session.reader_task.lock().await = Some(reader_task);
        if mode != SessionRecoveryMode::AutomaticReconnect
            && let SessionTarget::Ssh(target) = &previous.target
        {
            self.host_reconnect_coordinator
                .clear_cooldown(&target.host_id);
        }
        pending.disarm();
        drop(_publication);
        Ok(session.state.lock().await.info.clone())
    }
}

#[derive(Default)]
struct ReaderBatchDelivery {
    writes: Vec<Vec<u8>>,
    close_requested: bool,
    title_changed: bool,
    had_events: bool,
}

#[derive(Clone, Copy)]
struct ReaderDeliveryContext<'a> {
    output_recorder: Option<&'a Arc<dyn SessionOutputRecorder>>,
    control: &'a dyn SessionTransportControl,
    transport_generation: u64,
    close_wait: Duration,
    editing_invalidated: bool,
    write_responses: bool,
}

async fn deliver_reader_batch(
    session: &ManagedSession,
    visible: &[u8],
    frames: &[dustterm_terminal::shell_editing::ShellEditingFrame],
    context: ReaderDeliveryContext<'_>,
) -> AppResult<()> {
    let mut delivery = ReaderBatchDelivery::default();
    let mut delivered = false;
    let mut accepted = false;
    {
        let mut state = session.state.lock().await;
        let mut offset = 0;
        for frame in frames {
            let boundary = frame.visible_offset.min(visible.len());
            delivered |= deliver_visible_segment(
                session,
                &mut state,
                &visible[offset..boundary],
                context.output_recorder,
                context.transport_generation,
                &mut delivery,
            )
            .await;
            accepted |= editing_runtime::accept_frame_locked(
                session,
                &state,
                context.transport_generation,
                &frame.payload,
            )
            .await;
            offset = boundary;
        }
        delivered |= deliver_visible_segment(
            session,
            &mut state,
            &visible[offset..],
            context.output_recorder,
            context.transport_generation,
            &mut delivery,
        )
        .await;
        if delivered || accepted || context.editing_invalidated {
            let output_change = accepted || context.editing_invalidated || delivery.had_events;
            session.changes.send_replace(SessionChange {
                revision: state.engine.revision(),
                kind: if delivery.title_changed && !output_change {
                    SessionChangeKind::Title
                } else {
                    SessionChangeKind::Output
                },
            });
        }
    }
    if context.write_responses {
        write_parser_responses(session, delivery.writes, context.close_wait).await?;
    }
    if delivery.close_requested
        && let Err(error) = context
            .control
            .close_until(Instant::now() + context.close_wait)
            .await
    {
        tracing::warn!(error = %error, "terminal parser close request failed");
    }
    Ok(())
}

async fn deliver_visible_segment(
    session: &ManagedSession,
    state: &mut SessionState,
    bytes: &[u8],
    output_recorder: Option<&Arc<dyn SessionOutputRecorder>>,
    transport_generation: u64,
    delivery: &mut ReaderBatchDelivery,
) -> bool {
    if bytes.is_empty() {
        return false;
    }
    let sequence = session
        .output_sequence
        .fetch_add(1, Ordering::Relaxed)
        .wrapping_add(1);
    if let Some(recorder) = output_recorder
        && let OutputRecordResult::Failed {
            first_missing_sequence,
            reason,
        } = recorder.try_record_output(&session.session_id, sequence, bytes)
    {
        tracing::warn!(session_id = %session.session_id, first_missing_sequence, ?reason,
            "terminal session log stopped at bounded output queue boundary");
    }
    let diagnostic = if resize_diagnostics_enabled()
        && matches!(&state.info.target, SessionTarget::Ssh(_))
        && claim_resize_reader_diagnostic_chunk(&session.resize_diagnostic_reader_budget)
    {
        Some(ResizeReaderDiagnosticContext {
            session_sequence: session.resize_diagnostic_session_sequence,
            transport_generation,
            resize_generation: session.resize_diagnostic_generation.load(Ordering::Acquire),
            reader_sequence: sequence,
            chunk_bytes: bytes.len() as u64,
        })
    } else {
        None
    };
    let before = diagnostic.map(|_| (state.engine.size(), state.engine.revision()));
    let output = state.engine.process_output(bytes);
    let after = diagnostic.map(|_| (state.engine.size(), state.engine.revision()));
    let session_generation = session.shell_integration.lock().await.session_generation;
    session.host_signals.publish_output(
        &session.session_id,
        session_generation,
        output.host_events,
        output.bell_count,
    );
    apply_terminal_output_events(
        session,
        &output.events,
        state.info.lifecycle == SessionLifecycle::Running,
    )
    .await;
    if let Some(((context, before), after)) = diagnostic.zip(before).zip(after) {
        log_resize_reader_diagnostic(context, 20, before.0, before.1);
        log_resize_reader_diagnostic(context, 21, after.0, after.1);
    }
    delivery.title_changed |= output.title_changed.is_some();
    delivery.had_events |= !output.events.is_empty();
    delivery.close_requested |= output.close_requested;
    delivery.writes.extend(output.pty_writes);
    true
}

#[async_trait]
impl SessionService for SessionManager {
    fn subscribe_host_signals(&self) -> broadcast::Receiver<TerminalHostSignal> {
        self.host_signals.subscribe()
    }

    async fn clear_scrollback(&self, session_id: SessionId) -> AppResult<()> {
        let session = self.session(&session_id).await?;
        let mut state = session.state.lock().await;
        state.engine.clear_history();
        session.shell_integration.lock().await.host_command_started = None;
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision(),
            kind: SessionChangeKind::Output,
        });
        Ok(())
    }

    async fn clear_scrollback_ui(&self, binding: UiSessionBinding) -> AppResult<()> {
        let session = self.session(&binding.session_id).await?;
        let mut state = session.state.lock().await;
        let mut shell = session.shell_integration.lock().await;
        if !ui_history_access_is_current(&session, &state, &shell, &binding) {
            return Err(AppError::conflict("The visible terminal clear target or generation expired"));
        }

        state.engine.clear_history();
        shell.host_command_started = None;
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision(),
            kind: SessionChangeKind::Output,
        });
        Ok(())
    }

    async fn jump_prompt(&self, session_id: SessionId, previous: bool) -> AppResult<Option<usize>> {
        let session = self.session(&session_id).await?;
        let mut state = session.state.lock().await;
        let offset = if previous {
            state.engine.previous_prompt_scroll_offset()
        } else {
            state.engine.next_prompt_scroll_offset()
        };
        if let Some(offset) = offset {
            state.engine.scroll_to_offset(offset);
            session.changes.send_replace(SessionChange {
                revision: state.engine.revision(),
                kind: SessionChangeKind::Output,
            });
        }
        Ok(offset)
    }

    async fn last_command_output(
        &self,
        session_id: SessionId,
        max_bytes: usize,
    ) -> AppResult<Option<String>> {
        let session = self.session(&session_id).await?;
        let state = session.state.lock().await;
        Ok(state.engine.last_command_output(max_bytes))
    }

    async fn create(&self, request: CreateSessionRequest) -> AppResult<SessionInfo> {
        SessionManager::create(self, request).await
    }

    async fn create_cancellable(
        &self,
        request: CreateSessionRequest,
        cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        SessionManager::create_cancellable(self, request, cancellation).await
    }

    async fn create_with_session_id(
        &self,
        request: CreateSessionRequest,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        SessionManager::create_with_session_id(self, request, session_id, cancellation).await
    }

    async fn create_with_transport_factory(
        &self,
        request: CreateSessionRequest,
        factory: Arc<dyn SessionTransportFactory>,
        cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        SessionManager::create_with_transport_factory(self, request, factory, cancellation).await
    }

    async fn list(&self, filter: SessionFilter) -> AppResult<Vec<SessionInfo>> {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .live
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut result = Vec::new();
        for session in sessions {
            let state = session.state.lock().await;
            if filter
                .owner
                .as_ref()
                .is_some_and(|owner| owner != &state.info.owner)
                || filter
                    .target
                    .as_ref()
                    .is_some_and(|target| target != &state.info.target)
            {
                continue;
            }
            result.push(state.info.clone());
        }
        Ok(result)
    }

    async fn runtime_metadata(&self, session_id: SessionId) -> AppResult<SessionRuntimeMetadata> {
        let session = self.session(&session_id).await?;
        let shell_dialect = *session.shell_dialect.read().await;
        let process_id = *session.process_id.read().await;
        let shell_integration_enabled = *session.shell_integration_enabled.read().await;
        let shell = session.shell_integration.lock().await;
        Ok(SessionRuntimeMetadata {
            process_id,
            shell_dialect,
            shell_integration_enabled,
            shell_integration_observed: shell.observed,
            prompt_ready: shell.prompt_ready,
        })
    }

    async fn terminal_command_context(
        &self,
        session_id: SessionId,
    ) -> AppResult<TerminalCommandContext> {
        let session = self.session(&session_id).await?;
        Ok(terminal_command_context_for(&session).await.1)
    }

    async fn terminal_view_context(
        &self,
        session_id: SessionId,
        owner: SessionOwner,
    ) -> AppResult<Option<(SessionLifecycle, Option<TerminalCommandContext>)>> {
        let session = match self.session(&session_id).await {
            Ok(session) => session,
            Err(error)
                if error.public_code() == dustterm_application::PublicErrorCode::NotFound =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let (lifecycle, context) = terminal_command_context_for(&session).await;
        Ok((context.owner == owner).then(|| {
            let context = matches!(
                lifecycle,
                SessionLifecycle::Running | SessionLifecycle::Failed | SessionLifecycle::Exited
            )
            .then_some(context);
            (lifecycle, context)
        }))
    }

    async fn shell_editing_availability(
        &self,
        binding: UiSessionBinding,
    ) -> AppResult<dustterm_application::sessions::ShellEditingAvailability> {
        let session = self.session(&binding.session_id).await?;
        Ok(editing_runtime::availability(&session, &binding).await)
    }

    async fn request_shell_editing_snapshot(
        &self,
        binding: UiSessionBinding,
        cancellation: CancellationToken,
    ) -> AppResult<dustterm_application::sessions::ShellEditingSnapshot> {
        let session = self.session(&binding.session_id).await?;
        editing_runtime::request(session, binding, cancellation).await
    }

    async fn append_shell_editing_suffix(
        &self,
        snapshot: dustterm_application::sessions::ShellEditingSnapshot,
        suffix: String,
        cancellation: CancellationToken,
    ) -> AppResult<dustterm_application::sessions::ShellEditingSnapshot> {
        let session = self.session(&snapshot.binding.session_id).await?;
        editing_runtime::append(session, snapshot, suffix, cancellation).await
    }

    async fn write(&self, session_id: SessionId, bytes: Vec<u8>) -> AppResult<()> {
        let session = self.session(&session_id).await?;
        write_session_input_with_receipt(session, bytes)
            .await
            .map(|_| ())
    }

    async fn write_with_receipt(
        &self,
        session_id: SessionId,
        bytes: Vec<u8>,
    ) -> AppResult<TerminalWriteReceipt> {
        let session = self.session(&session_id).await?;
        write_session_input_with_receipt(session, bytes).await
    }

    async fn set_auto_reconnect_enabled(&self, enabled: bool) -> AppResult<()> {
        self.update_auto_reconnect_setting(enabled).await
    }

    async fn write_input(&self, session_id: SessionId, event: TerminalInputEvent) -> AppResult<()> {
        let session = self.session(&session_id).await?;
        let modes = session.state.lock().await.engine.input_modes();
        if let Some(bytes) = encode_input(&event, modes) {
            self.write(session_id, bytes).await?;
        }
        Ok(())
    }

    async fn write_ui_input(
        &self,
        request: UiTerminalInputRequest,
    ) -> AppResult<TerminalCommandContext> {
        let session = self.session(&request.binding.session_id).await?;
        write_ui_input_inner(
            session,
            UiInputWriteRequest {
                binding: request.binding,
                expected_context: request.expected_context,
                projection: request.projection,
                payload: UiInputPayload::Event(request.event),
                command_submission: None,
                require_valid_context: true,
                allow_unbracketed_multiline: false,
            },
        )
        .await
    }

    async fn submit_ui_command_line(
        &self,
        request: UiCommandLineRequest,
    ) -> AppResult<TerminalCommandContext> {
        let session = self.session(&request.binding.session_id).await?;
        write_ui_input_inner(
            session,
            UiInputWriteRequest {
                binding: request.binding,
                expected_context: None,
                projection: UiInputProjection::Invalidates,
                payload: UiInputPayload::CommandLine(request.command),
                command_submission: None,
                require_valid_context: false,
                allow_unbracketed_multiline: false,
            },
        )
        .await
    }

    async fn submit_ui_snippet_command_line(
        &self,
        request: UiSnippetCommandLineRequest,
    ) -> AppResult<TerminalCommandContext> {
        let session = self.session(&request.binding.session_id).await?;
        write_ui_input_inner(
            session,
            UiInputWriteRequest {
                binding: request.binding,
                expected_context: None,
                projection: UiInputProjection::Invalidates,
                payload: UiInputPayload::CommandLine(request.command),
                command_submission: None,
                require_valid_context: false,
                allow_unbracketed_multiline: true,
            },
        )
        .await
    }

    async fn write_ui_command_submission(
        &self,
        request: UiTerminalCommandSubmissionRequest,
    ) -> AppResult<TerminalCommandContext> {
        let session = self.session(&request.input.binding.session_id).await?;
        let command = classify_command_block_text(&request.command);
        write_ui_input_inner(
            session,
            UiInputWriteRequest {
                binding: request.input.binding,
                expected_context: request.input.expected_context,
                projection: request.input.projection,
                payload: UiInputPayload::Event(request.input.event),
                command_submission: Some(command),
                require_valid_context: false,
                allow_unbracketed_multiline: false,
            },
        )
        .await
    }

    async fn write_ui_command_submission_with_receipt(
        &self,
        request: UiTerminalCommandSubmissionRequest,
    ) -> AppResult<UiTerminalCommandSubmissionReceipt> {
        let session = self.session(&request.input.binding.session_id).await?;
        let command = classify_command_block_text(&request.command);
        write_ui_input_inner_with_receipt(
            session,
            UiInputWriteRequest {
                binding: request.input.binding,
                expected_context: request.input.expected_context,
                projection: request.input.projection,
                payload: UiInputPayload::Event(request.input.event),
                command_submission: Some(command),
                require_valid_context: false,
                allow_unbracketed_multiline: false,
            },
        )
        .await
    }

    async fn command_block_snapshot(
        &self,
        session_id: SessionId,
        cancellation: &CancellationToken,
    ) -> AppResult<CommandBlockSnapshot> {
        let session = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("The command block snapshot query was cancelled")),
            result = self.session(&session_id) => result?,
        };
        let shell = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("The command block snapshot query was cancelled")),
            guard = session.shell_integration.lock() => guard,
        };
        Ok(CommandBlockSnapshot {
            session_id,
            session_generation: shell.session_generation,
            revision: shell.command_block_revision,
            blocks: shell.command_blocks.iter().cloned().collect(),
        })
    }

    async fn command_block_output(
        &self,
        session_id: SessionId,
        block_id: CommandBlockId,
        max_bytes: usize,
        cancellation: &CancellationToken,
    ) -> AppResult<CommandBlockOutputSnapshot> {
        if max_bytes > MAX_COMMAND_BLOCK_OUTPUT_BYTES {
            return Err(AppError::invalid("The command block output query exceeds the byte limit"));
        }
        let session = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("The command block output query was cancelled")),
            result = self.session(&session_id) => result?,
        };
        let state = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("The command block output query was cancelled")),
            guard = session.state.lock() => guard,
        };
        let shell = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("The command block output query was cancelled")),
            guard = session.shell_integration.lock() => guard,
        };
        let mut snapshot = CommandBlockOutputSnapshot {
            session_id,
            block_id,
            state: CommandBlockOutputState::NotCaptured,
            capture_revision: None,
            text: None,
            captured_bytes: 0,
            returned_bytes: 0,
            truncated: false,
        };
        if !shell
            .command_blocks
            .iter()
            .any(|block| block.id == block_id)
        {
            if shell.evicted_command_blocks.contains(&block_id) {
                snapshot.state = CommandBlockOutputState::Evicted;
                return Ok(snapshot);
            }
            return Err(AppError::not_found("The command block is outside the range the session keeps"));
        }
        match shell.command_block_captures.get(&block_id).copied() {
            Some(CommandBlockCapture::Evicted) => {
                snapshot.state = CommandBlockOutputState::Evicted;
            }
            Some(CommandBlockCapture::Captured(capture_id)) => {
                if cancellation.is_cancelled() {
                    return Err(AppError::cancelled("The command block output query was cancelled"));
                }
                let captured = match state.engine.transcript_snapshot(capture_id, max_bytes) {
                    Ok(captured) => captured,
                    Err(TranscriptUnavailableReason::Evicted) => {
                        snapshot.state = CommandBlockOutputState::Evicted;
                        return Ok(snapshot);
                    }
                    Err(TranscriptUnavailableReason::UnknownCapture) => {
                        return Err(AppError::infrastructure("The command block transcript does not belong to the current terminal engine"));
                    }
                };
                snapshot.state = match captured.state {
                    TerminalTranscriptState::Capturing => CommandBlockOutputState::Capturing,
                    TerminalTranscriptState::Complete { exit_code } => {
                        CommandBlockOutputState::Complete { exit_code }
                    }
                    TerminalTranscriptState::Incomplete(reason) => {
                        CommandBlockOutputState::Incomplete(match reason {
                            TranscriptIncompleteReason::Superseded => {
                                CommandBlockOutputIncompleteReason::Superseded
                            }
                            TranscriptIncompleteReason::Closed => {
                                CommandBlockOutputIncompleteReason::Closed
                            }
                            TranscriptIncompleteReason::Disconnected => {
                                CommandBlockOutputIncompleteReason::Disconnected
                            }
                            TranscriptIncompleteReason::Reconnected => {
                                CommandBlockOutputIncompleteReason::Reconnected
                            }
                        })
                    }
                };
                snapshot.capture_revision = Some(captured.revision);
                snapshot.text = Some(CommandBlockOutputText::from_capture(captured.text));
                snapshot.captured_bytes = captured.captured_bytes;
                snapshot.returned_bytes = captured.returned_bytes;
                snapshot.truncated = captured.truncated;
            }
            None => {}
        }
        Ok(snapshot)
    }

    async fn resize(&self, session_id: SessionId, size: TerminalSize) -> AppResult<()> {
        let session = self.session(&session_id).await?;
        let _operation =
            tokio::time::timeout(self.config.close_wait, session.operation_gate.lock())
                .await
                .map_err(|_| AppError::infrastructure("Waiting for the terminal resize lock timed out"))?;
        resize_session_locked(&session, size, self.config.terminal_limits).await
    }

    async fn resize_ui_view(&self, binding: UiSessionBinding, size: TerminalSize) -> AppResult<()> {
        let session = self.session(&binding.session_id).await?;
        let _operation =
            tokio::time::timeout(self.config.close_wait, session.operation_gate.lock())
                .await
                .map_err(|_| AppError::infrastructure("Waiting for the terminal resize lock timed out"))?;
        let _input = tokio::time::timeout(self.config.close_wait, session.input_gate.lock())
            .await
            .map_err(|_| AppError::infrastructure("Waiting for the terminal input lock timed out"))?;
        TerminalEngine::validate_size(size, self.config.terminal_limits).map_err(engine_error)?;

        {
            let mut state = session.state.lock().await;
            let shell = session.shell_integration.lock().await;
            if !ui_history_access_is_current(&session, &state, &shell, &binding) {
                return Err(AppError::conflict(
                    "The visible terminal resize target or generation expired",
                ));
            }

            match state.info.lifecycle {
                SessionLifecycle::Running => {}
                SessionLifecycle::Exited | SessionLifecycle::Failed | SessionLifecycle::Closed => {
                    state.engine.resize(size).map_err(engine_error)?;
                    state.info.size = size;
                    session.changes.send_replace(SessionChange {
                        revision: state.engine.revision(),
                        kind: SessionChangeKind::Resized,
                    });
                    return Ok(());
                }
                _ => return Err(AppError::conflict("The terminal session cannot be resized right now")),
            }
        }

        resize_session_locked(&session, size, self.config.terminal_limits).await
    }

    async fn render_snapshot(
        &self,
        session_id: SessionId,
        request: RenderSnapshotRequest,
    ) -> AppResult<RenderSnapshot> {
        let session = self.session(&session_id).await?;
        let mut state = session.state.lock().await;
        Ok(state.engine.render_snapshot(request))
    }

    async fn render_snapshot_ui(
        &self,
        binding: UiSessionBinding,
        request: RenderSnapshotRequest,
    ) -> AppResult<RenderSnapshot> {
        let session = self.session(&binding.session_id).await?;
        let mut state = session.state.lock().await;
        if state.info.lifecycle == SessionLifecycle::Starting
            && matches!(state.info.owner, SessionOwner::Ui { .. })
            && state.info.owner == binding.owner
        {
            return Err(AppError::cancelled("Wait for the snapshot refresh after the terminal reconnects"));
        }
        let shell = session.shell_integration.lock().await;
        if !ui_history_access_is_current(&session, &state, &shell, &binding) {
            return Err(AppError::conflict("The visible terminal snapshot target or generation expired"));
        }
        Ok(state.engine.render_snapshot(request))
    }

    async fn filtered_lines(
        &self,
        binding: UiSessionBinding,
        query: String,
        limit: usize,
        shown: Option<u64>,
    ) -> AppResult<Option<FilteredLines>> {
        let session = self.session(&binding.session_id).await?;
        let state = session.state.lock().await;
        let shell = session.shell_integration.lock().await;
        if !ui_history_access_is_current(&session, &state, &shell, &binding) {
            return Err(AppError::conflict("The visible terminal target or generation expired"));
        }
        drop(shell);
        if shown == Some(state.engine.revision()) {
            return Ok(None);
        }
        Ok(Some(state.engine.filtered_lines(&query, limit)))
    }

    async fn set_palette(&self, session_id: SessionId, palette: TerminalPalette) -> AppResult<()> {
        let session = self.session(&session_id).await?;
        let mut state = session.state.lock().await;
        state.engine.set_palette(palette);
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision(),
            kind: SessionChangeKind::Output,
        });
        Ok(())
    }

    async fn set_scrollback_limit(&self, session_id: SessionId, lines: usize) -> AppResult<usize> {
        let session = self.session(&session_id).await?;
        let mut state = session.state.lock().await;
        let applied = state.engine.set_scrollback_limit(lines);
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision(),
            kind: SessionChangeKind::Output,
        });
        Ok(applied)
    }

    async fn plaintext_snapshot(
        &self,
        session_id: SessionId,
        request: PlainTextSnapshotRequest,
    ) -> AppResult<PlainTextSnapshot> {
        let session = self.session(&session_id).await?;
        Ok(session
            .state
            .lock()
            .await
            .engine
            .plaintext_snapshot(request))
    }

    async fn scroll(&self, session_id: SessionId, request: ScrollRequest) -> AppResult<()> {
        let session = self.session(&session_id).await?;
        let mut state = session.state.lock().await;
        state.engine.scroll(request.lines);
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision(),
            kind: SessionChangeKind::Output,
        });
        Ok(())
    }

    async fn scroll_ui(&self, binding: UiSessionBinding, request: ScrollRequest) -> AppResult<()> {
        let session = self.session(&binding.session_id).await?;
        let mut state = session.state.lock().await;
        let shell = session.shell_integration.lock().await;
        if !ui_history_access_is_current(&session, &state, &shell, &binding) {
            return Err(AppError::conflict("The visible terminal scroll target or generation expired"));
        }

        state.engine.scroll(request.lines);
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision(),
            kind: SessionChangeKind::Output,
        });
        Ok(())
    }

    async fn scroll_ui_to_offset(&self, binding: UiSessionBinding, offset: usize) -> AppResult<()> {
        let session = self.session(&binding.session_id).await?;
        let mut state = session.state.lock().await;
        let shell = session.shell_integration.lock().await;
        if !ui_history_access_is_current(&session, &state, &shell, &binding) {
            return Err(AppError::conflict("The visible terminal jump target or generation expired"));
        }

        let previous_revision = state.engine.revision();
        state.engine.scroll_to_offset(offset);
        let revision = state.engine.revision();
        if revision != previous_revision {
            session.changes.send_replace(SessionChange {
                revision,
                kind: SessionChangeKind::Output,
            });
        }
        Ok(())
    }

    async fn set_selection(
        &self,
        session_id: SessionId,
        selection: Option<TerminalSelection>,
    ) -> AppResult<()> {
        let session = self.session(&session_id).await?;
        let mut state = session.state.lock().await;
        state.engine.set_selection(selection);
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision(),
            kind: SessionChangeKind::Output,
        });
        Ok(())
    }

    async fn select_all_ui(&self, binding: UiSessionBinding) -> AppResult<()> {
        let session = self.session(&binding.session_id).await?;
        let mut state = session.state.lock().await;
        let shell = session.shell_integration.lock().await;
        if !ui_history_access_is_current(&session, &state, &shell, &binding) {
            return Err(AppError::conflict("The visible terminal select-all target or generation expired"));
        }

        state.engine.select_all();
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision(),
            kind: SessionChangeKind::Output,
        });
        Ok(())
    }

    async fn set_ui_selection(
        &self,
        binding: UiSessionBinding,
        selection: Option<TerminalSelection>,
        gesture_id: Option<u64>,
    ) -> AppResult<()> {
        self.set_ui_selection_cancellable(binding, selection, gesture_id, CancellationToken::new())
            .await
    }

    async fn set_ui_selection_cancellable(
        &self,
        binding: UiSessionBinding,
        selection: Option<TerminalSelection>,
        gesture_id: Option<u64>,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        self.set_ui_selection_cancellable_with_revision(
            binding,
            selection,
            gesture_id,
            None,
            cancellation,
        )
        .await
    }

    async fn set_ui_selection_cancellable_with_revision(
        &self,
        binding: UiSessionBinding,
        selection: Option<TerminalSelection>,
        gesture_id: Option<u64>,
        expected_revision: Option<OutputRevision>,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        let session = self.session(&binding.session_id).await?;
        apply_ui_selection(
            &session,
            &binding,
            selection,
            gesture_id,
            UiSelectionCoordinates::Revision(expected_revision),
            cancellation,
        )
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
        let session = self.session(&binding.session_id).await?;
        apply_ui_selection(
            &session,
            &binding,
            selection,
            gesture_id,
            UiSelectionCoordinates::Viewport(viewport),
            cancellation,
        )
        .await
    }

    async fn selected_text(&self, session_id: SessionId) -> AppResult<Option<String>> {
        let session = self.session(&session_id).await?;
        Ok(session.state.lock().await.engine.selected_text())
    }

    /// Reads a visible selection under the same ended-history owner/generation proof used by other UI view operations.
    async fn selected_text_ui(&self, binding: UiSessionBinding) -> AppResult<Option<String>> {
        let session = self.session(&binding.session_id).await?;
        let state = session.state.lock().await;
        let shell = session.shell_integration.lock().await;
        if !ui_history_access_is_current(&session, &state, &shell, &binding) {
            return Err(AppError::conflict("The visible terminal copy target or generation expired"));
        }
        Ok(state.engine.selected_text())
    }

    async fn export_terminal_text_ui(
        &self,
        binding: UiSessionBinding,
        max_bytes: usize,
    ) -> AppResult<String> {
        let session = self.session(&binding.session_id).await?;
        let state = session.state.lock().await;
        let shell = session.shell_integration.lock().await;
        if !ui_history_access_is_current(&session, &state, &shell, &binding) {
            return Err(AppError::conflict("The visible terminal export target or generation expired"));
        }
        Ok(state.engine.export_text(max_bytes))
    }

    async fn search(
        &self,
        session_id: SessionId,
        request: TerminalSearchRequest,
    ) -> AppResult<TerminalSearchResult> {
        self.search_cancellable(session_id, request, CancellationToken::new())
            .await
    }

    async fn search_cancellable(
        &self,
        session_id: SessionId,
        request: TerminalSearchRequest,
        cancellation: CancellationToken,
    ) -> AppResult<TerminalSearchResult> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The terminal search was cancelled"));
        }
        let session = self.session(&session_id).await?;
        let state = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                return Err(AppError::cancelled("The terminal search was cancelled"));
            }
            state = session.state.lock() => state,
        };
        state
            .engine
            .search_cancellable(&request, || cancellation.is_cancelled())
            .map_err(|error| match error {
                TerminalEngineError::SearchCancelled => AppError::cancelled("The terminal search was cancelled"),
                error => AppError::invalid("The terminal search expression is invalid").with_source(error),
            })
    }

    async fn search_ui_cancellable(
        &self,
        binding: UiSessionBinding,
        request: UiTerminalSearchRequest,
        cancellation: CancellationToken,
    ) -> AppResult<UiTerminalSearchResult> {
        if cancellation.is_cancelled() || request.commit_gate.is_cancelled() {
            return Err(AppError::cancelled("The terminal search was cancelled"));
        }
        let session = self.session(&binding.session_id).await?;
        let mut state = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                return Err(AppError::cancelled("The terminal search was cancelled"));
            }
            state = session.state.lock() => state,
        };
        let shell = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                return Err(AppError::cancelled("The terminal search was cancelled"));
            }
            shell = session.shell_integration.lock() => shell,
        };

        if !ui_history_access_is_current(&session, &state, &shell, &binding) {
            return Err(AppError::conflict("The visible terminal search target or generation expired"));
        }
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The terminal search was cancelled"));
        }

        let mut engine_request = request.request.clone();
        engine_request.backwards = false;
        let mut result = state
            .engine
            .search_cancellable(&engine_request, || {
                cancellation.is_cancelled() || request.commit_gate.is_cancelled()
            })
            .map_err(|error| match error {
                TerminalEngineError::SearchCancelled => AppError::cancelled("The terminal search was cancelled"),
                error => AppError::invalid("The terminal search expression is invalid").with_source(error),
            })?;
        if cancellation.is_cancelled() || request.commit_gate.is_cancelled() {
            request.commit_gate.cancel();
            return Err(AppError::cancelled("The terminal search was cancelled"));
        }

        let match_count = result.matches.len();
        let selected_match = match (request.viewport, match_count) {
            (_, 0) => None,
            (UiTerminalSearchViewport::PreserveViewport, _) => request
                .selected_match
                .map(|index| index.min(match_count - 1)),
            (UiTerminalSearchViewport::Reveal { .. }, _) => Some(
                request
                    .selected_match
                    .unwrap_or_else(|| {
                        if request.request.backwards {
                            match_count - 1
                        } else {
                            result.selected_match.unwrap_or(0)
                        }
                    })
                    .min(match_count - 1),
            ),
        };
        result.selected_match = selected_match;

        let revision_before_scroll = state.engine.revision();
        let mut reveal_safe_margin_reached = None;
        if let (UiTerminalSearchViewport::Reveal { safe_top_rows }, Some(selected_match)) =
            (request.viewport, selected_match)
        {
            let match_line = result.matches[selected_match].range.start.line;
            let viewport = state
                .engine
                .render_snapshot(RenderSnapshotRequest::default());
            let current_offset = i128::try_from(viewport.scrollback_offset).unwrap_or(i128::MAX);
            let visible_row = i128::from(match_line) + current_offset;
            let last_row = i128::from(viewport.size.rows().saturating_sub(1));
            let requested_safe_row = i128::from(safe_top_rows);
            let safe_row = requested_safe_row.min(last_row);
            let desired_offset = if visible_row < safe_row {
                current_offset + (safe_row - visible_row)
            } else if visible_row > last_row {
                current_offset - (visible_row - last_row)
            } else {
                current_offset
            };
            let history_limit = i128::try_from(viewport.history_size).unwrap_or(i128::MAX);
            let target_offset = desired_offset.clamp(0, history_limit) as usize;
            if cancellation.is_cancelled() {
                request.commit_gate.cancel();
                return Err(AppError::cancelled("The terminal search was cancelled"));
            }
            if !request.commit_gate.try_commit() {
                return Err(AppError::cancelled("Jumping to the terminal search result was cancelled"));
            }
            state
                .engine
                .scroll_to_offset_preserving_search_projection(target_offset, &mut result);
            let actual_row =
                i128::from(match_line) + i128::try_from(target_offset).unwrap_or(i128::MAX);
            reveal_safe_margin_reached = Some(
                requested_safe_row < i128::from(viewport.size.rows())
                    && actual_row >= requested_safe_row
                    && actual_row <= last_row,
            );
        }

        let revision = state.engine.revision();
        if revision != revision_before_scroll {
            session.changes.send_replace(SessionChange {
                revision,
                kind: SessionChangeKind::Output,
            });
        }
        Ok(UiTerminalSearchResult {
            result,
            revision,
            reveal_safe_margin_reached,
        })
    }

    async fn reconnect_cancellable(
        &self,
        session_id: SessionId,
        caller_cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        self.recover_session_cancellable_mode(
            session_id,
            caller_cancellation,
            SessionRecoveryMode::ExplicitReconnect,
        )
        .await
    }

    async fn reconnect_status(&self, session_id: SessionId) -> AppResult<SessionReconnectStatus> {
        let session = self.session(&session_id).await?;
        let runtime = session.auto_reconnect.lock().await;
        Ok(SessionReconnectStatus {
            active: runtime.active,
            attempt: runtime.attempts_started,
            max_attempts: if runtime.max_attempts > 0 {
                runtime.max_attempts
            } else {
                self.auto_reconnect_policy.max_attempts()
            },
            last_error: runtime.last_error.clone(),
        })
    }

    async fn cancel_auto_reconnect(&self, session_id: SessionId) -> AppResult<()> {
        let session = self.session(&session_id).await?;
        let deadline = Instant::now() + self.config.close_wait;
        Self::cancel_auto_reconnect_until(&session, deadline).await?;
        {
            let mut runtime = session.auto_reconnect.lock().await;
            runtime.active = false;
            runtime.attempts_started = 0;
        }
        notify_lifecycle_change(&session);
        Ok(())
    }

    async fn disconnect(&self, session_id: SessionId) -> AppResult<()> {
        self.recover_session_cancellable_mode(
            session_id,
            CancellationToken::new(),
            SessionRecoveryMode::Disconnect,
        )
        .await
        .map(|_| ())
    }

    async fn restart_cancellable(
        &self,
        session_id: SessionId,
        caller_cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        if caller_cancellation.is_cancelled() {
            return Err(SessionRecoveryMode::ExplicitRestart.cancelled_error());
        }
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(SessionRecoveryMode::ExplicitRestart.runtime_closing_error());
        }

        let abandoned = CancellationToken::new();
        let _abandonment = RestartAbandonGuard {
            cancellation: abandoned.clone(),
        };
        let pending = self
            .register_pending_creation(self.shutdown_cancel.child_token())
            .await?;
        let publication = self.lifecycle_gate.read().await;
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(SessionRecoveryMode::ExplicitRestart.runtime_closing_error());
        }

        let manager = self.clone();
        let recovery_cancel = CancellationToken::new();
        let worker_caller_cancellation = caller_cancellation.clone();
        let (sender, receiver) = oneshot::channel();
        self.create_tasks.spawn_on(
            async move {
                let cancellation = recovery_cancel.clone();
                let shutdown = manager.shutdown_cancel.clone();
                let watcher = manager.runtime.spawn(async move {
                    tokio::select! {
                        _ = worker_caller_cancellation.cancelled() => cancellation.cancel(),
                        _ = abandoned.cancelled() => cancellation.cancel(),
                        _ = shutdown.cancelled() => cancellation.cancel(),
                    }
                });
                let result = manager
                    .recover_session_cancellable_mode(
                        session_id,
                        recovery_cancel,
                        SessionRecoveryMode::ExplicitRestart,
                    )
                    .await;
                watcher.abort();
                let mut pending = pending;
                if result.is_ok() {
                    pending.disarm();
                }
                let _ = sender.send(result);
                drop(pending);
            },
            &self.runtime,
        );
        drop(publication);

        tokio::select! {
            biased;
            result = receiver => {
                result.map_err(|_| AppError::infrastructure("The terminal restart task ended unexpectedly"))?
            }
            _ = caller_cancellation.cancelled() => {
                Err(SessionRecoveryMode::ExplicitRestart.cancelled_error())
            }
        }
    }

    async fn close(&self, session_id: SessionId) -> AppResult<()> {
        SessionService::close_until(self, session_id, Instant::now() + self.config.close_wait).await
    }

    async fn close_until(&self, session_id: SessionId, deadline: Instant) -> AppResult<()> {
        if Instant::now() >= deadline {
            return Err(AppError::infrastructure(
                "The shared deadline for closing the terminal session expired",
            ));
        }
        self.retry_pending_cleanup(&session_id, deadline).await?;
        let session = tokio::time::timeout_at(deadline, self.session(&session_id))
            .await
            .map_err(|_| AppError::infrastructure("Waiting for the terminal session lookup timed out"))??;
        close_managed_session(Arc::clone(&session), deadline, None, None).await?;
        if let Some(recorder) = &self.output_recorder
            && let Err(error) =
                finish_output_recording(recorder.as_ref(), &session.session_id, deadline).await
        {
            mark_closed_history_recording_failure(&session).await;
            return Err(error);
        }
        let mut registry = self
            .sessions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if registry
            .live
            .get(&session_id)
            .is_some_and(|current| Arc::ptr_eq(current, &session))
        {
            registry.live.remove(&session_id);
        }
        Ok(())
    }

    async fn close_all(&self) -> AppResult<()> {
        SessionManager::close_all_until(self, Instant::now() + self.config.close_wait).await
    }

    async fn subscribe(&self, session_id: SessionId) -> AppResult<SessionSubscription> {
        Ok(SessionSubscription::from_receiver(
            self.session(&session_id).await?.changes.subscribe(),
        ))
    }

    async fn execute_shell_command(
        &self,
        request: ShellCommandRequest,
        cancellation: CancellationToken,
    ) -> AppResult<ShellCommandOutcome> {
        validate_shell_command_request(&request)?;
        let deadline = Instant::now() + request.timeout;
        if cancellation.is_cancelled() {
            return Ok(shell_command_unknown(
                &request,
                ShellCommandUnknownReason::Cancelled,
            ));
        }
        let session = self.session(&request.session_id).await?;
        let _operation =
            match tokio::time::timeout_at(deadline, session.operation_gate.lock()).await {
                Ok(guard) => guard,
                Err(_) => {
                    return Ok(shell_command_unknown(
                        &request,
                        ShellCommandUnknownReason::TimedOut,
                    ));
                }
            };
        let _input = match session.input_gate.try_lock() {
            Ok(guard) => guard,
            Err(_) => return Err(AppError::conflict("Input is being written to the terminal; the command was not injected")),
        };
        let dialect = *session.shell_dialect.read().await;
        let command_line = encode_managed_shell_command(request.command.trim(), dialect)?;

        let command_cancellation = cancellation.child_token();
        let interruption = Arc::new(AtomicU8::new(COMMAND_INTERRUPT_NONE));
        let (mut events, baseline_sequence) = {
            let state = session.state.lock().await;
            if state.info.lifecycle != SessionLifecycle::Running {
                return Ok(shell_command_unknown(
                    &request,
                    ShellCommandUnknownReason::Disconnected,
                ));
            }
            let mut shell = session.shell_integration.lock().await;
            if let Some(binding) = &request.expected_ui_binding
                && (binding.session_id != request.session_id
                    || binding.owner != state.info.owner
                    || binding.session_generation != shell.session_generation)
            {
                return Err(AppError::conflict("The terminal UI binding expired; the managed command was not injected"));
            }
            if shell
                .active_command
                .as_ref()
                .is_some_and(|active| active.cancellation.is_cancelled())
            {
                shell.active_command = None;
            }
            if shell.active_command.is_some() {
                return Err(AppError::conflict("The terminal already has a managed command"));
            }
            if !shell.observed || !shell.prompt_started || !shell.prompt_ready {
                return Err(AppError::capability_not_supported(
                    "OSC 133 shell prompt tracking",
                ));
            }
            if shell.prompt_line_dirty {
                return Err(AppError::conflict("The terminal prompt already has input; the command was not injected"));
            }
            let receiver = session.shell_events.subscribe();
            let baseline = shell.sequence;
            shell.active_command = Some(ActiveShellCommand {
                command_id: request.command_id.clone(),
                cancellation: command_cancellation.clone(),
                interruption: Arc::clone(&interruption),
                injected: true,
                started: false,
            });
            shell.input_generation = shell.input_generation.wrapping_add(1);
            shell.prompt_ready = false;
            shell.prompt_line_dirty = true;
            (receiver, baseline)
        };
        let mut cancel_on_drop = CancelShellCommandOnDrop {
            cancellation: command_cancellation.clone(),
            armed: true,
        };
        let mut changes = session.changes.subscribe();
        let mut command_bytes = command_line.into_bytes();
        command_bytes.push(b'\r');
        let write_result = tokio::time::timeout_at(deadline, async {
            let mut writer = session.writer.lock().await;
            writer
                .write_all(&command_bytes)
                .await
                .map_err(io_transport_error)?;
            writer.flush().await.map_err(io_transport_error)
        })
        .await;
        match write_result {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                command_cancellation.cancel();
                tracing::warn!(error = %error, "shell command input transport failed");
                clear_active_shell_command(&session, &request.command_id).await;
                cancel_on_drop.disarm();
                if matches!(error, AppError::Conflict { .. }) {
                    return Err(error);
                }
                return Ok(shell_command_unknown(
                    &request,
                    ShellCommandUnknownReason::Disconnected,
                ));
            }
            Err(_) => {
                command_cancellation.cancel();
                clear_active_shell_command(&session, &request.command_id).await;
                cancel_on_drop.disarm();
                return Ok(shell_command_unknown(
                    &request,
                    ShellCommandUnknownReason::TimedOut,
                ));
            }
        }

        let outcome = loop {
            tokio::select! {
                _ = cancellation.cancelled() => {
                    break shell_command_unknown(&request, ShellCommandUnknownReason::Cancelled);
                }
                _ = command_cancellation.cancelled() => {
                    let reason = if cancellation.is_cancelled() {
                        ShellCommandUnknownReason::Cancelled
                    } else if interruption.load(Ordering::Acquire) == COMMAND_INTERRUPT_USER_INPUT {
                        ShellCommandUnknownReason::InputInterrupted
                    } else {
                        ShellCommandUnknownReason::Disconnected
                    };
                    break shell_command_unknown(&request, reason);
                }
                _ = tokio::time::sleep_until(deadline) => {
                    let started = session.shell_integration.lock().await.active_command.as_ref()
                        .is_some_and(|active| active.command_id == request.command_id && active.started);
                    let reason = if started {
                        ShellCommandUnknownReason::MissingCompletion
                    } else {
                        ShellCommandUnknownReason::MissingCommandStart
                    };
                    break shell_command_unknown(&request, reason);
                }
                changed = changes.changed() => {
                    if changed.is_err() || session.state.lock().await.info.lifecycle != SessionLifecycle::Running {
                        break shell_command_unknown(&request, ShellCommandUnknownReason::Disconnected);
                    }
                }
                event = events.recv() => match event {
                    Ok(event) if event.sequence > baseline_sequence && event.command_id.as_deref() == Some(request.command_id.as_str()) => {
                        match event.marker {
                            ShellIntegrationMarker::CommandStart => {}
                            ShellIntegrationMarker::CommandFinished { exit_code: Some(exit_code) } => {
                                break ShellCommandOutcome::Finished {
                                    command_id: request.command_id.clone(),
                                    exit_code,
                                };
                            }
                            ShellIntegrationMarker::CommandFinished { exit_code: None } => {
                                break shell_command_unknown(&request, ShellCommandUnknownReason::MissingCompletion);
                            }
                            ShellIntegrationMarker::PromptStart | ShellIntegrationMarker::PromptEnd => {}
                        }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        break shell_command_unknown(&request, ShellCommandUnknownReason::EventLagged);
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        break shell_command_unknown(&request, ShellCommandUnknownReason::Disconnected);
                    }
                }
            }
        };
        clear_active_shell_command(&session, &request.command_id).await;
        cancel_on_drop.disarm();
        Ok(outcome)
    }
}

/// Caller must hold the session operation gate; this helper preserves the engine-first transport ACK and compensation contract.
async fn resize_session_locked(
    session: &ManagedSession,
    size: TerminalSize,
    terminal_limits: TerminalLimits,
) -> AppResult<()> {
    TerminalEngine::validate_size(size, terminal_limits).map_err(engine_error)?;
    let control = session.control.read().await.clone();
    let diagnostics_enabled = resize_diagnostics_enabled();
    let native_process_id = if diagnostics_enabled {
        session.process_id.read().await.unwrap_or_default()
    } else {
        0
    };
    let (old_size, diagnostic_context, cursor_before, cursor_after) = {
        let mut state = session.state.lock().await;
        if state.info.lifecycle != SessionLifecycle::Running {
            return Err(AppError::conflict("The terminal session cannot be resized right now"));
        }
        let old_size = state.info.size;
        let target_kind = SessionTargetKind::from_target(&state.info.target);
        let diagnostics_requested = diagnostics_enabled
            && matches!(
                target_kind,
                SessionTargetKind::Local | SessionTargetKind::Ssh
            );
        let transport_kind = match target_kind {
            SessionTargetKind::Local => 0,
            SessionTargetKind::Ssh => 1,
            _ => 2,
        };
        let reader_sequence_before = session.output_sequence.load(Ordering::Acquire);
        let cursor_before = diagnostics_requested
            .then(|| sample_resize_diagnostic_cursor(&state.engine, reader_sequence_before));
        state.engine.resize(size).map_err(engine_error)?;
        let reader_sequence_after = session.output_sequence.load(Ordering::Acquire);
        let diagnostic_context = diagnostics_requested.then(|| {
            let resize_generation = session
                .resize_diagnostic_generation
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1);
            session
                .resize_diagnostic_cpr_generation
                .store(resize_generation, Ordering::Release);
            if target_kind == SessionTargetKind::Ssh {
                reset_resize_reader_diagnostic_budget(&session.resize_diagnostic_reader_budget);
            }
            ResizeDiagnosticContext {
                session_sequence: session.resize_diagnostic_session_sequence,
                transport_generation: session.transport_generation.load(Ordering::Acquire),
                resize_generation,
                native_process_id,
                transport_kind,
                old_size,
                new_size: size,
            }
        });
        let cursor_after = diagnostics_requested
            .then(|| sample_resize_diagnostic_cursor(&state.engine, reader_sequence_after));
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision(),
            kind: SessionChangeKind::Resized,
        });
        (old_size, diagnostic_context, cursor_before, cursor_after)
    };
    if let (Some(context), Some(before), Some(after)) =
        (diagnostic_context, cursor_before, cursor_after)
    {
        log_resize_engine_diagnostic(context, 0, before);
        log_resize_engine_diagnostic(context, 1, after);
    }

    if let Some(context) = diagnostic_context {
        log_resize_transport_diagnostic(
            context,
            2,
            size,
            None,
            session.output_sequence.load(Ordering::Acquire),
        );
    }
    let primary_started = Instant::now();
    let primary_result = control.resize(size).await;
    if let Some(context) = diagnostic_context {
        log_resize_transport_diagnostic(
            context,
            if primary_result.is_ok() { 3 } else { 4 },
            size,
            Some(primary_started.elapsed()),
            session.output_sequence.load(Ordering::Acquire),
        );
    }
    if let Err(primary_error) = primary_result {
        if let Err(engine_error) = restore_resize_engine(session, old_size).await {
            return Err(AppError::infrastructure_with_source(
                "Restoring the local terminal grid failed; the transport size is not confirmed",
                engine_error.with_source(primary_error),
            ));
        }
        if resize_lifecycle_is_ended(session.state.lock().await.info.lifecycle) {
            return Err(AppError::conflict("The session ended; the size change was not submitted").with_source(primary_error));
        }

        if let Some(context) = diagnostic_context {
            log_resize_transport_diagnostic(
                context,
                5,
                old_size,
                None,
                session.output_sequence.load(Ordering::Acquire),
            );
        }
        let compensation_started = Instant::now();
        let compensation_result = control.resize(old_size).await;
        if let Some(context) = diagnostic_context {
            log_resize_transport_diagnostic(
                context,
                if compensation_result.is_ok() { 6 } else { 7 },
                old_size,
                Some(compensation_started.elapsed()),
                session.output_sequence.load(Ordering::Acquire),
            );
        }
        return match compensation_result {
            Ok(()) => {
                let lifecycle = session.state.lock().await.info.lifecycle;
                if resize_lifecycle_is_ended(lifecycle) {
                    Err(AppError::conflict("The session ended; the size change was not submitted").with_source(primary_error))
                } else {
                    Err(AppError::infrastructure_with_source(
                        "Resizing the terminal failed; the original size was restored",
                        primary_error,
                    ))
                }
            }
            Err(recovery_error) => {
                let lifecycle = session.state.lock().await.info.lifecycle;
                if resize_lifecycle_is_ended(lifecycle) {
                    Err(AppError::conflict("The session ended; the size change was not submitted")
                        .with_source(recovery_error.with_source(primary_error)))
                } else {
                    tracing::error!(
                        session_id = %session.session_id,
                        primary_error = %primary_error,
                        recovery_error = %recovery_error,
                        "terminal resize failed and the confirmed transport size could not be restored"
                    );
                    Err(AppError::infrastructure_with_source(
                        "The terminal size is not confirmed; check the session, then retry",
                        recovery_error.with_source(primary_error),
                    ))
                }
            }
        };
    }

    let lifecycle_after_native = {
        let mut state = session.state.lock().await;
        if state.info.lifecycle != SessionLifecycle::Running {
            state.info.lifecycle
        } else {
            state.info.size = size;
            session.changes.send_replace(SessionChange {
                revision: state.engine.revision(),
                kind: SessionChangeKind::Resized,
            });
            SessionLifecycle::Running
        }
    };
    if lifecycle_after_native == SessionLifecycle::Running {
        return Ok(());
    }

    if let Err(engine_error) = restore_resize_engine(session, old_size).await {
        return Err(AppError::infrastructure_with_source(
            "Restoring the local terminal grid after a session state change failed",
            engine_error,
        ));
    }
    let lifecycle_after_restore = session.state.lock().await.info.lifecycle;
    if resize_lifecycle_is_ended(lifecycle_after_restore) {
        return Err(AppError::conflict("The session ended; the size change was not submitted"));
    }
    if let Some(context) = diagnostic_context {
        log_resize_transport_diagnostic(
            context,
            5,
            old_size,
            None,
            session.output_sequence.load(Ordering::Acquire),
        );
    }
    let compensation_started = Instant::now();
    let compensation_result = control.resize(old_size).await;
    if let Some(context) = diagnostic_context {
        log_resize_transport_diagnostic(
            context,
            if compensation_result.is_ok() { 6 } else { 7 },
            old_size,
            Some(compensation_started.elapsed()),
            session.output_sequence.load(Ordering::Acquire),
        );
    }
    match compensation_result {
        Ok(()) => {
            let lifecycle = session.state.lock().await.info.lifecycle;
            if resize_lifecycle_is_ended(lifecycle) {
                Err(AppError::conflict("The session ended; the size change was not submitted"))
            } else if lifecycle_after_native == SessionLifecycle::Failed
                || lifecycle == SessionLifecycle::Failed
            {
                Err(AppError::infrastructure(
                    "The terminal transport failed; the size was not submitted and the original size is confirmed",
                ))
            } else {
                Err(AppError::conflict(
                    "The terminal session stopped during the resize; the original size was restored",
                ))
            }
        }
        Err(recovery_error) => {
            let lifecycle = session.state.lock().await.info.lifecycle;
            if resize_lifecycle_is_ended(lifecycle) {
                Err(AppError::conflict("The session ended; the size change was not submitted").with_source(recovery_error))
            } else {
                tracing::error!(
                    session_id = %session.session_id,
                    recovery_error = %recovery_error,
                    "terminal stopped during resize and the confirmed transport size could not be restored"
                );
                Err(AppError::infrastructure_with_source(
                    "The terminal session stopped and its size is not confirmed; check the session, then retry",
                    recovery_error,
                ))
            }
        }
    }
}

struct SessionState {
    engine: TerminalEngine,
    info: SessionInfo,
    /// Only proves read access after a close attempt that began from an ended lifecycle.
    close_history_proof: Option<CloseHistoryProof>,
}

/// Binds post-close history access to the exact ended owner and transport generation.
#[derive(Clone, Debug, Eq, PartialEq)]
struct CloseHistoryProof {
    origin: SessionLifecycle,
    owner: SessionOwner,
    shell_session_generation: u64,
    transport_generation: u64,
    recorder_cleanup_failed: bool,
}

#[derive(Clone, Copy)]
struct ResizeDiagnosticContext {
    session_sequence: u64,
    transport_generation: u64,
    resize_generation: u64,
    native_process_id: u32,
    transport_kind: u64,
    old_size: TerminalSize,
    new_size: TerminalSize,
}

#[derive(Clone, Copy)]
struct ResizeDiagnosticCursor {
    row: u16,
    column: u16,
    revision: u64,
    size: TerminalSize,
    reader_sequence: u64,
}

#[derive(Clone, Copy)]
struct ResizeReaderDiagnosticContext {
    session_sequence: u64,
    transport_generation: u64,
    resize_generation: u64,
    reader_sequence: u64,
    chunk_bytes: u64,
}

fn sample_resize_diagnostic_cursor(
    engine: &TerminalEngine,
    reader_sequence: u64,
) -> ResizeDiagnosticCursor {
    let (row, column) = engine.diagnostic_cursor_position();
    ResizeDiagnosticCursor {
        row,
        column,
        revision: engine.revision(),
        size: engine.size(),
        reader_sequence,
    }
}

fn log_resize_engine_diagnostic(
    context: ResizeDiagnosticContext,
    phase: u64,
    cursor: ResizeDiagnosticCursor,
) {
    tracing::info!(
        event = "TERMINAL_RESIZE_DIAGNOSTIC",
        phase,
        session_sequence = context.session_sequence,
        transport_generation = context.transport_generation,
        resize_generation = context.resize_generation,
        transport_kind = context.transport_kind,
        native_process_id = context.native_process_id,
        reader_sequence = cursor.reader_sequence,
        engine_columns = u64::from(cursor.size.columns()),
        engine_rows = u64::from(cursor.size.rows()),
        old_columns = u64::from(context.old_size.columns()),
        old_rows = u64::from(context.old_size.rows()),
        old_pixel_width = u64::from(context.old_size.pixel_width()),
        old_pixel_height = u64::from(context.old_size.pixel_height()),
        new_columns = u64::from(context.new_size.columns()),
        new_rows = u64::from(context.new_size.rows()),
        new_pixel_width = u64::from(context.new_size.pixel_width()),
        new_pixel_height = u64::from(context.new_size.pixel_height()),
        cursor_row = u64::from(cursor.row),
        cursor_column = u64::from(cursor.column),
        engine_revision = cursor.revision,
    );
}

fn log_resize_transport_diagnostic(
    context: ResizeDiagnosticContext,
    phase: u64,
    target: TerminalSize,
    elapsed: Option<Duration>,
    reader_sequence: u64,
) {
    let elapsed_ms = elapsed
        .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or_default();
    tracing::info!(
        event = "TERMINAL_RESIZE_DIAGNOSTIC",
        phase,
        session_sequence = context.session_sequence,
        transport_generation = context.transport_generation,
        resize_generation = context.resize_generation,
        transport_kind = context.transport_kind,
        native_process_id = context.native_process_id,
        reader_sequence,
        old_columns = u64::from(context.old_size.columns()),
        old_rows = u64::from(context.old_size.rows()),
        new_columns = u64::from(context.new_size.columns()),
        new_rows = u64::from(context.new_size.rows()),
        target_columns = u64::from(target.columns()),
        target_rows = u64::from(target.rows()),
        target_pixel_width = u64::from(target.pixel_width()),
        target_pixel_height = u64::from(target.pixel_height()),
        elapsed_present = u64::from(elapsed.is_some()),
        elapsed_ms,
    );
}

fn log_resize_reader_diagnostic(
    context: ResizeReaderDiagnosticContext,
    phase: u64,
    size: TerminalSize,
    revision: u64,
) {
    tracing::info!(
        event = "TERMINAL_RESIZE_DIAGNOSTIC",
        phase,
        transport_kind = 1_u64,
        session_sequence = context.session_sequence,
        transport_generation = context.transport_generation,
        resize_generation = context.resize_generation,
        reader_sequence = context.reader_sequence,
        chunk_bytes = context.chunk_bytes,
        engine_columns = u64::from(size.columns()),
        engine_rows = u64::from(size.rows()),
        engine_revision = revision,
    );
}

fn reset_resize_reader_diagnostic_budget(remaining: &AtomicU64) {
    remaining.store(MAX_RESIZE_DIAGNOSTIC_READER_CHUNKS, Ordering::Release);
}

fn claim_resize_reader_diagnostic_chunk(remaining: &AtomicU64) -> bool {
    remaining
        .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
            current.checked_sub(1)
        })
        .is_ok()
}

fn log_resize_cpr_diagnostic(
    session_sequence: u64,
    transport_generation: u64,
    resize_generation: u64,
    row: u16,
    column: u16,
) {
    tracing::info!(
        event = "TERMINAL_CPR_DIAGNOSTIC",
        session_sequence,
        transport_generation,
        resize_generation,
        cpr_row = u64::from(row),
        cpr_column = u64::from(column),
    );
}

fn parse_cursor_position_report(bytes: &[u8]) -> Option<(u16, u16)> {
    let coordinates = bytes.strip_prefix(b"\x1b[")?.strip_suffix(b"R")?;
    let separator = coordinates.iter().position(|byte| *byte == b';')?;
    if coordinates[separator + 1..].contains(&b';') {
        return None;
    }
    let row = parse_cpr_coordinate(&coordinates[..separator])?;
    let column = parse_cpr_coordinate(&coordinates[separator + 1..])?;
    Some((row, column))
}

fn parse_cpr_coordinate(digits: &[u8]) -> Option<u16> {
    if digits.is_empty() || digits.iter().any(|digit| !digit.is_ascii_digit()) {
        return None;
    }
    let value = digits.iter().try_fold(0_u32, |value, digit| {
        value
            .checked_mul(10)?
            .checked_add(u32::from(digit.saturating_sub(b'0')))
    })?;
    u16::try_from(value)
        .ok()
        .filter(|coordinate| *coordinate > 0)
}

fn claim_resize_cpr_diagnostic_generation(pending: &AtomicU64, generation: u64) -> bool {
    generation > 0
        && pending
            .compare_exchange(generation, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
}

async fn restore_resize_engine(
    session: &ManagedSession,
    confirmed_size: TerminalSize,
) -> AppResult<()> {
    let mut state = session.state.lock().await;
    state.engine.resize(confirmed_size).map_err(engine_error)?;
    session.changes.send_replace(SessionChange {
        revision: state.engine.revision(),
        kind: SessionChangeKind::Resized,
    });
    Ok(())
}

fn resize_lifecycle_is_ended(lifecycle: SessionLifecycle) -> bool {
    matches!(
        lifecycle,
        SessionLifecycle::Exited | SessionLifecycle::Closed
    )
}

fn transition_session_lifecycle(
    state: &mut SessionState,
    event: SessionLifecycleEvent,
) -> Result<(), dustterm_domain::sessions::SessionLifecycleTransitionError> {
    let next = state.info.lifecycle.transition(event)?;
    if matches!(
        event,
        SessionLifecycleEvent::ReconnectStarted | SessionLifecycleEvent::RestartStarted
    ) {
        state.close_history_proof = None;
    }
    state.info.lifecycle = next;
    Ok(())
}

/// Captures history eligibility before Closing is published; retries preserve proof, while live closes clear it.
fn prepare_close_history_proof(
    state: &mut SessionState,
    shell_session_generation: Option<u64>,
    transport_generation: u64,
) -> Option<CloseHistoryProof> {
    match state.info.lifecycle {
        SessionLifecycle::Exited | SessionLifecycle::Failed => {
            state.close_history_proof =
                shell_session_generation.map(|generation| CloseHistoryProof {
                    origin: state.info.lifecycle,
                    owner: state.info.owner.clone(),
                    shell_session_generation: generation,
                    transport_generation,
                    recorder_cleanup_failed: false,
                });
        }
        SessionLifecycle::Starting | SessionLifecycle::Running => {
            state.close_history_proof = None;
        }
        SessionLifecycle::Closing | SessionLifecycle::Closed => {}
    }
    state.close_history_proof.clone()
}

/// Centralizes bound history admission; Closed is readable only while its ended-origin cleanup owner remains.
fn ui_history_access_is_current(
    session: &ManagedSession,
    state: &SessionState,
    shell: &ShellIntegrationState,
    binding: &UiSessionBinding,
) -> bool {
    let visible_owner = matches!(&state.info.owner, SessionOwner::Ui { .. });
    if !visible_owner
        || state.info.owner != binding.owner
        || shell.session_generation != binding.session_generation
    {
        return false;
    }

    match state.info.lifecycle {
        SessionLifecycle::Running | SessionLifecycle::Exited | SessionLifecycle::Failed => true,
        SessionLifecycle::Closed => state.close_history_proof.as_ref().is_some_and(|proof| {
            matches!(
                proof.origin,
                SessionLifecycle::Exited | SessionLifecycle::Failed
            ) && proof.recorder_cleanup_failed
                && proof.owner == binding.owner
                && proof.shell_session_generation == binding.session_generation
                && proof.transport_generation
                    == session.transport_generation.load(Ordering::Acquire)
        }),
        SessionLifecycle::Starting | SessionLifecycle::Closing => false,
    }
}

enum UiSelectionCoordinates {
    Revision(Option<OutputRevision>),
    Viewport(SelectionViewport),
}

async fn apply_ui_selection(
    session: &ManagedSession,
    binding: &UiSessionBinding,
    selection: Option<TerminalSelection>,
    gesture_id: Option<u64>,
    coordinates: UiSelectionCoordinates,
    cancellation: CancellationToken,
) -> AppResult<()> {
    let mut state = session.state.lock().await;
    let shell = session.shell_integration.lock().await;
    if !ui_history_access_is_current(session, &state, &shell, binding) {
        return Err(AppError::conflict("The visible terminal selection target or generation expired"));
    }
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("Updating the terminal selection was cancelled"));
    }

    match (gesture_id, selection) {
        (_, None) => state.engine.set_selection(None),
        (Some(gesture_id), Some(selection)) => {
            let accepted = match coordinates {
                UiSelectionCoordinates::Revision(expected_revision) => state
                    .engine
                    .update_selection_gesture_at_revision(gesture_id, selection, expected_revision),
                UiSelectionCoordinates::Viewport(viewport) => state
                    .engine
                    .update_selection_gesture_in_viewport(gesture_id, selection, viewport),
            };
            if !accepted {
                return Err(AppError::conflict("The terminal content or selection changed; select again"));
            }
        }
        (None, Some(selection)) => state.engine.set_selection(Some(selection)),
    }

    session.changes.send_replace(SessionChange {
        revision: state.engine.revision(),
        kind: SessionChangeKind::Output,
    });
    Ok(())
}

struct ManagedSession {
    session_id: SessionId,
    transport_generation: AtomicU64,
    /// Old reader failures are ignored only while their generation remains the retained retirement owner.
    retiring_transport_generation: Mutex<Option<u64>>,
    resize_diagnostic_session_sequence: u64,
    resize_diagnostic_generation: AtomicU64,
    resize_diagnostic_cpr_generation: AtomicU64,
    resize_diagnostic_reader_budget: AtomicU64,
    native_exit_deadline: Mutex<Option<Instant>>,
    process_id: RwLock<Option<u32>>,
    shell_integration_enabled: RwLock<bool>,
    shell_dialect: RwLock<RemoteShellDialect>,
    state: Mutex<SessionState>,
    writer: Mutex<std::pin::Pin<Box<dyn AsyncWrite + Send + 'static>>>,
    writer_shutdown: AtomicBool,
    control: RwLock<Arc<dyn SessionTransportControl>>,
    cancellation: Mutex<CancellationToken>,
    changes: watch::Sender<SessionChange>,
    host_signals: HostSignalPublisher,
    input_gate: Mutex<()>,
    shell_integration: Mutex<ShellIntegrationState>,
    shell_editing: Arc<StdMutex<editing_runtime::EditingRuntime>>,
    shell_events: broadcast::Sender<ShellRuntimeEvent>,
    child_exit_task: Mutex<Option<JoinHandle<()>>>,
    reader_task: Mutex<Option<JoinHandle<()>>>,
    output_sequence: AtomicU64,
    auto_reconnect: Mutex<AutoReconnectRuntime>,
    auto_reconnect_changed: Notify,
    _slot: OwnedSemaphorePermit,
    operation_gate: Mutex<()>,
}

#[derive(Default)]
struct AutoReconnectRuntime {
    active: bool,
    attempts_started: u8,
    max_attempts: u8,
    last_error: Option<String>,
    cancellation: Option<CancellationToken>,
    task: Option<JoinHandle<()>>,
    pending_failure: Option<AppError>,
}

#[derive(Default)]
struct ShellIntegrationState {
    observed: bool,
    prompt_started: bool,
    prompt_end_observed: bool,
    prompt_ready: bool,
    prompt_line_dirty: bool,
    external_input_since_prompt: bool,
    ui_input_projection_valid: bool,
    prompt_submission_sent: bool,
    sequence: u64,
    session_generation: u64,
    prompt_epoch: u64,
    input_generation: u64,
    pending_input_write: Option<PendingTerminalInputWrite>,
    command_blocks: VecDeque<CommandBlock>,
    command_block_captures: HashMap<CommandBlockId, CommandBlockCapture>,
    evicted_command_blocks: VecDeque<CommandBlockId>,
    command_block_revision: u64,
    next_command_block_ordinal: u64,
    active_command_block: Option<CommandBlockId>,
    pending_command_submission: Option<PendingCommandBlockSubmission>,
    active_command: Option<ActiveShellCommand>,
    host_command_started: Option<Instant>,
}

#[derive(Clone, Copy)]
enum CommandBlockCapture {
    Captured(TranscriptCaptureId),
    Evicted,
}

struct PendingTerminalInputWrite {
    generation: u64,
    cancellation: CancellationToken,
    bytes_written: Arc<AtomicUsize>,
    expected_bytes: usize,
    session_generation: u64,
    prompt_epoch: u64,
    block_id: Option<CommandBlockId>,
    command_finished: bool,
    prompt_started_after_command: bool,
    prompt_ended_after_command: bool,
}

struct UnwrittenSuggestionRecovery {
    binding: UiSessionBinding,
    transport_generation: u64,
    prompt_epoch: u64,
    prompt_line_dirty: bool,
}

struct PendingCommandBlockSubmission {
    session_generation: u64,
    prompt_epoch: u64,
    input_generation: u64,
    command: CommandBlockText,
    acknowledged: bool,
    block_id: Option<CommandBlockId>,
}

impl ShellIntegrationState {
    fn bump_command_block_revision(&mut self) {
        self.command_block_revision = self.command_block_revision.wrapping_add(1);
    }

    fn mark_active_command_unknown(&mut self, reason: CommandBlockUnknownReason) -> bool {
        let Some(id) = self.active_command_block.take() else {
            return false;
        };
        if let Some(block) = self.command_blocks.iter_mut().find(|block| block.id == id)
            && block.state == CommandBlockState::Running
        {
            block.state = CommandBlockState::Unknown(reason);
            self.bump_command_block_revision();
            return true;
        }
        false
    }

    fn end_command_tracking(&mut self, reason: CommandBlockUnknownReason) -> bool {
        self.pending_command_submission = None;
        self.host_command_started = None;
        self.mark_active_command_unknown(reason)
    }

    fn reset_for_reconnect(&mut self) {
        if let Some(pending) = self.pending_input_write.take() {
            pending.cancellation.cancel();
        }
        self.mark_active_command_unknown(CommandBlockUnknownReason::Reconnected);
        self.pending_command_submission = None;
        let sequence = self.sequence;
        let session_generation = self.session_generation.wrapping_add(1);
        let prompt_epoch = self.prompt_epoch;
        let input_generation = self.input_generation;
        let command_blocks = std::mem::take(&mut self.command_blocks);
        let command_block_captures = std::mem::take(&mut self.command_block_captures);
        let evicted_command_blocks = std::mem::take(&mut self.evicted_command_blocks);
        let command_block_revision = self.command_block_revision.wrapping_add(1);
        let next_command_block_ordinal = self.next_command_block_ordinal;
        *self = Self::default();
        self.sequence = sequence;
        self.session_generation = session_generation;
        self.prompt_epoch = prompt_epoch;
        self.input_generation = input_generation;
        self.command_blocks = command_blocks;
        self.command_block_captures = command_block_captures;
        self.evicted_command_blocks = evicted_command_blocks;
        self.command_block_revision = command_block_revision;
        self.next_command_block_ordinal = next_command_block_ordinal;
    }

    fn begin_command_block(&mut self) -> Option<CommandBlockId> {
        self.mark_active_command_unknown(CommandBlockUnknownReason::Superseded);
        self.next_command_block_ordinal = self.next_command_block_ordinal.wrapping_add(1);
        let id = CommandBlockId {
            session_generation: self.session_generation,
            prompt_epoch: self.prompt_epoch,
            ordinal: self.next_command_block_ordinal,
        };
        let candidate_matches = self
            .pending_command_submission
            .as_ref()
            .is_some_and(|pending| {
                pending.session_generation == self.session_generation
                    && pending.prompt_epoch == self.prompt_epoch
                    && pending.input_generation == self.input_generation
                    && pending.block_id.is_none()
            });
        let command = match self.pending_command_submission.as_mut() {
            Some(pending) if candidate_matches => {
                pending.block_id = Some(id);
                if pending.acknowledged {
                    pending.command.clone()
                } else {
                    CommandBlockText::Unknown(CommandBlockTextUnknownReason::WriteNotAcknowledged)
                }
            }
            _ => {
                self.pending_command_submission = None;
                CommandBlockText::Unknown(CommandBlockTextUnknownReason::NotCaptured)
            }
        };
        self.command_blocks.push_back(CommandBlock {
            id,
            command,
            state: CommandBlockState::Running,
        });
        while self.command_blocks.len() > COMMAND_BLOCK_RETENTION_LIMIT {
            if let Some(evicted) = self.command_blocks.pop_front() {
                self.command_block_captures.remove(&evicted.id);
                self.remember_evicted_command_block(evicted.id);
            }
        }
        self.active_command_block = Some(id);
        self.bump_command_block_revision();
        let associated_id = candidate_matches.then_some(id);
        if self
            .pending_command_submission
            .as_ref()
            .is_some_and(|pending| pending.acknowledged)
        {
            self.pending_command_submission = None;
        }
        associated_id
    }

    fn finish_command_block(&mut self, exit_code: Option<i32>) {
        let Some(id) = self.active_command_block.take() else {
            if self
                .pending_command_submission
                .as_ref()
                .is_some_and(|pending| pending.block_id.is_none())
            {
                self.pending_command_submission = None;
            }
            return;
        };
        if let Some(block) = self.command_blocks.iter_mut().find(|block| block.id == id) {
            block.state = CommandBlockState::Finished { exit_code };
            self.bump_command_block_revision();
        }
    }

    fn remember_evicted_command_block(&mut self, id: CommandBlockId) {
        if !self.evicted_command_blocks.contains(&id) {
            self.evicted_command_blocks.push_back(id);
        }
        while self.evicted_command_blocks.len() > COMMAND_BLOCK_RETENTION_LIMIT {
            self.evicted_command_blocks.pop_front();
        }
    }
}

struct ActiveShellCommand {
    command_id: String,
    cancellation: CancellationToken,
    interruption: Arc<AtomicU8>,
    injected: bool,
    started: bool,
}

#[derive(Clone, Debug)]
struct ShellRuntimeEvent {
    sequence: u64,
    marker: ShellIntegrationMarker,
    command_id: Option<String>,
}

struct CancelShellCommandOnDrop {
    cancellation: CancellationToken,
    armed: bool,
}

impl CancelShellCommandOnDrop {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelShellCommandOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.cancellation.cancel();
        }
    }
}

async fn apply_terminal_output_events(
    session: &ManagedSession,
    events: &[TerminalOutputEvent],
    running: bool,
) {
    let mut shell = session.shell_integration.lock().await;
    for event in events {
        let (marker, capture_id) = match event {
            TerminalOutputEvent::ShellMarker { marker, capture_id } => (*marker, *capture_id),
            TerminalOutputEvent::TranscriptChanged { .. } => continue,
            TerminalOutputEvent::TranscriptEvicted { capture_id } => {
                for capture in shell.command_block_captures.values_mut() {
                    if matches!(capture, CommandBlockCapture::Captured(id) if id == capture_id) {
                        *capture = CommandBlockCapture::Evicted;
                    }
                }
                continue;
            }
        };
        if marker == ShellIntegrationMarker::PromptEnd
            && shell.prompt_started
            && shell.prompt_end_observed
        {
            continue;
        }
        let keep_command_write = pending_command_write_accepts_marker(&shell, marker);
        let cancelled_input = shell.pending_input_write.as_ref().is_some_and(|pending| {
            if keep_command_write {
                false
            } else {
                pending.cancellation.cancel();
                true
            }
        });
        if cancelled_input
            && shell
                .pending_command_submission
                .as_ref()
                .is_some_and(|pending| pending.block_id.is_none())
        {
            shell.pending_command_submission = None;
        }
        if shell
            .active_command
            .as_ref()
            .is_some_and(|active| active.cancellation.is_cancelled())
        {
            shell.active_command = None;
        }
        let command_id = match marker {
            ShellIntegrationMarker::PromptStart => {
                shell.host_command_started = None;
                shell.mark_active_command_unknown(CommandBlockUnknownReason::Superseded);
                if shell
                    .pending_command_submission
                    .as_ref()
                    .is_some_and(|pending| pending.block_id.is_none())
                {
                    shell.pending_command_submission = None;
                }
                shell.observed = true;
                shell.prompt_started = true;
                shell.prompt_end_observed = false;
                shell.prompt_ready = false;
                shell.prompt_line_dirty = false;
                shell.external_input_since_prompt = false;
                shell.ui_input_projection_valid = true;
                shell.prompt_submission_sent = false;
                shell.prompt_epoch = shell.prompt_epoch.wrapping_add(1);
                if keep_command_write && let Some(input) = shell.pending_input_write.as_mut() {
                    input.prompt_started_after_command = true;
                }
                None
            }
            ShellIntegrationMarker::PromptEnd => {
                if shell.prompt_started {
                    shell.prompt_end_observed = true;
                    shell.prompt_ready = true;
                }
                if keep_command_write && let Some(input) = shell.pending_input_write.as_mut() {
                    input.prompt_ended_after_command = true;
                }
                None
            }
            ShellIntegrationMarker::CommandStart => {
                shell.host_command_started = running.then(Instant::now);
                let submission_block_id = shell.begin_command_block();
                if let (Some(block_id), Some(capture_id)) = (shell.active_command_block, capture_id)
                    && block_id.session_generation == shell.session_generation
                {
                    shell
                        .command_block_captures
                        .insert(block_id, CommandBlockCapture::Captured(capture_id));
                }
                if keep_command_write
                    && let (Some(block_id), Some(input)) =
                        (submission_block_id, shell.pending_input_write.as_mut())
                {
                    input.block_id = Some(block_id);
                }
                shell.prompt_started = false;
                shell.prompt_ready = false;
                shell.prompt_submission_sent = false;
                shell.active_command.as_mut().and_then(|active| {
                    if active.injected && !active.started {
                        active.started = true;
                        Some(active.command_id.clone())
                    } else {
                        None
                    }
                })
            }
            ShellIntegrationMarker::CommandFinished { exit_code } => {
                if let Some(started) = shell.host_command_started.take().filter(|_| running) {
                    let duration_ms = u64::try_from(
                        Instant::now()
                            .saturating_duration_since(started)
                            .as_millis(),
                    )
                    .unwrap_or(u64::MAX);
                    session
                        .host_signals
                        .send(TerminalHostSignal::CommandCompleted {
                            session_id: session.session_id.clone(),
                            session_generation: shell.session_generation,
                            exit_code,
                            duration_ms,
                        });
                }
                shell.finish_command_block(exit_code);
                if keep_command_write && let Some(input) = shell.pending_input_write.as_mut() {
                    input.command_finished = true;
                }
                shell.prompt_started = false;
                shell.prompt_ready = false;
                shell
                    .active_command
                    .as_ref()
                    .and_then(|active| active.started.then(|| active.command_id.clone()))
            }
        };
        if cancelled_input {
            shell.external_input_since_prompt = true;
            shell.ui_input_projection_valid = false;
            shell.prompt_line_dirty = true;
        }
        shell.sequence = shell.sequence.wrapping_add(1);
        let _ = session.shell_events.send(ShellRuntimeEvent {
            sequence: shell.sequence,
            marker,
            command_id,
        });
    }
}

fn pending_command_write_accepts_marker(
    shell: &ShellIntegrationState,
    marker: ShellIntegrationMarker,
) -> bool {
    let Some(input) = shell.pending_input_write.as_ref() else {
        return false;
    };
    if input.cancellation.is_cancelled()
        || input.expected_bytes != 1
        || input.bytes_written.load(Ordering::Acquire) != input.expected_bytes
    {
        return false;
    }
    let Some(submission) = shell.pending_command_submission.as_ref() else {
        return false;
    };
    if input.generation != submission.input_generation
        || input.session_generation != submission.session_generation
        || input.prompt_epoch != submission.prompt_epoch
    {
        return false;
    }
    match marker {
        ShellIntegrationMarker::CommandStart => {
            input.block_id.is_none()
                && submission.block_id.is_none()
                && input.session_generation == shell.session_generation
                && input.prompt_epoch == shell.prompt_epoch
                && submission.session_generation == shell.session_generation
                && submission.prompt_epoch == shell.prompt_epoch
                && submission.input_generation == shell.input_generation
        }
        ShellIntegrationMarker::CommandFinished { .. } => {
            input.block_id.is_some()
                && input.block_id == shell.active_command_block
                && submission.block_id == input.block_id
                && input.session_generation == shell.session_generation
                && input.prompt_epoch == shell.prompt_epoch
                && !input.command_finished
        }
        ShellIntegrationMarker::PromptStart => {
            input.block_id.is_some()
                && submission.block_id == input.block_id
                && input.command_finished
                && input.session_generation == shell.session_generation
                && input.prompt_epoch == shell.prompt_epoch
                && !input.prompt_started_after_command
        }
        ShellIntegrationMarker::PromptEnd => {
            input.block_id.is_some()
                && submission.block_id == input.block_id
                && input.command_finished
                && input.prompt_started_after_command
                && input.session_generation == shell.session_generation
                && input.prompt_epoch.wrapping_add(1) == shell.prompt_epoch
                && !input.prompt_ended_after_command
                && shell.prompt_started
        }
    }
}

async fn terminal_command_context_for(
    session: &ManagedSession,
) -> (SessionLifecycle, TerminalCommandContext) {
    let shell_dialect = *session.shell_dialect.read().await;
    let shell_integration_enabled = *session.shell_integration_enabled.read().await;
    let state = session.state.lock().await;
    let shell = session.shell_integration.lock().await;
    (
        state.info.lifecycle,
        terminal_command_context_from_state(
            session,
            &state,
            &shell,
            shell_dialect,
            shell_integration_enabled,
        ),
    )
}

fn terminal_command_context_from_state(
    session: &ManagedSession,
    state: &SessionState,
    shell: &ShellIntegrationState,
    shell_dialect: RemoteShellDialect,
    shell_integration_enabled: bool,
) -> TerminalCommandContext {
    let owner = state.info.owner.clone();
    let lifecycle = state.info.lifecycle;
    let modes = state.engine.input_modes();
    let alternate_screen = modes.alternate_screen;
    let screen_epoch = modes.screen_epoch;
    let active_command = shell
        .active_command
        .as_ref()
        .is_some_and(|active| !active.cancellation.is_cancelled());
    let prompt_ready = shell.prompt_ready;
    let prompt_line_empty = prompt_ready && !shell.prompt_line_dirty;
    let unavailable_reason =
        if !matches!(&owner, dustterm_domain::sessions::SessionOwner::Ui { .. }) {
            Some(TerminalCommandUnavailableReason::NonUiOwner)
        } else if lifecycle != SessionLifecycle::Running {
            Some(TerminalCommandUnavailableReason::SessionNotRunning)
        } else if !shell_integration_enabled {
            Some(TerminalCommandUnavailableReason::ShellIntegrationDisabled)
        } else if !shell.observed {
            Some(TerminalCommandUnavailableReason::ShellIntegrationNotObserved)
        } else if alternate_screen {
            Some(TerminalCommandUnavailableReason::AlternateScreen)
        } else if shell_dialect == RemoteShellDialect::Unknown {
            Some(TerminalCommandUnavailableReason::UnsupportedShellDialect)
        } else if !prompt_ready {
            Some(TerminalCommandUnavailableReason::PromptNotReady)
        } else if shell.pending_input_write.is_some() {
            Some(TerminalCommandUnavailableReason::InputWritePending)
        } else if shell.external_input_since_prompt {
            Some(TerminalCommandUnavailableReason::ExternalInputObserved)
        } else if shell.prompt_submission_sent {
            Some(TerminalCommandUnavailableReason::PromptNotReady)
        } else if active_command {
            Some(TerminalCommandUnavailableReason::ManagedCommandActive)
        } else if !shell.ui_input_projection_valid {
            Some(TerminalCommandUnavailableReason::UiInputProjectionInvalidated)
        } else {
            None
        };

    TerminalCommandContext {
        session_id: session.session_id.clone(),
        owner,
        session_generation: shell.session_generation,
        prompt_epoch: shell.prompt_epoch,
        input_generation: shell.input_generation,
        shell_dialect,
        prompt_ready,
        prompt_line_empty,
        alternate_screen,
        screen_epoch,
        availability: unavailable_reason.map_or(
            TerminalCommandAvailability::Available,
            TerminalCommandAvailability::Unavailable,
        ),
    }
}

#[derive(Clone, Copy)]
enum ShellInputOrigin {
    Ui {
        projection: UiInputProjection,
        submitted: bool,
    },
    External,
}

fn mark_shell_input(shell: &mut ShellIntegrationState, origin: ShellInputOrigin) -> u64 {
    shell.pending_command_submission = None;
    shell.input_generation = shell.input_generation.wrapping_add(1);
    if shell.prompt_started || shell.prompt_ready {
        shell.prompt_line_dirty = true;
    }
    match origin {
        ShellInputOrigin::External => shell.external_input_since_prompt = true,
        ShellInputOrigin::Ui {
            projection,
            submitted,
        } => {
            if projection == UiInputProjection::Invalidates {
                shell.ui_input_projection_valid = false;
            }
            if submitted {
                shell.prompt_submission_sent = true;
            }
        }
    }
    shell.input_generation
}

async fn write_session_input_with_receipt(
    session: Arc<ManagedSession>,
    bytes: Vec<u8>,
) -> AppResult<TerminalWriteReceipt> {
    let input_gate = match session.input_gate.try_lock() {
        Ok(guard) => guard,
        Err(_) => {
            interrupt_active_shell_command(&session, COMMAND_INTERRUPT_USER_INPUT).await;
            return Err(AppError::conflict("The terminal is running a managed command; the input was not sent"));
        }
    };
    let shell_dialect = *session.shell_dialect.read().await;
    let shell_integration_enabled = *session.shell_integration_enabled.read().await;
    let cancellation = CancellationToken::new();
    let bytes_written = Arc::new(AtomicUsize::new(0));
    let (input_generation, admission) = {
        let state = session.state.lock().await;
        if state.info.lifecycle != SessionLifecycle::Running {
            return Err(AppError::conflict("The terminal session cannot be written to right now"));
        }
        if bytes.is_empty() {
            (None, None)
        } else {
            let mut shell = session.shell_integration.lock().await;
            if shell.pending_input_write.is_some() {
                return Err(AppError::conflict("The previous terminal input is still in the bounded writer queue"));
            }
            let input_generation_before = shell.input_generation;
            let mut admission = TerminalWriteAdmission {
                session_id: session.session_id.clone(),
                owner: state.info.owner.clone(),
                lifecycle: state.info.lifecycle,
                session_generation: shell.session_generation,
                prompt_epoch: shell.prompt_epoch,
                input_generation_before,
                accepted_input_generation: input_generation_before,
                shell_dialect,
                shell_integration_enabled,
                shell_integration_observed: shell.observed,
                prompt_ready: shell.prompt_ready,
                prompt_line_empty: shell.prompt_ready && !shell.prompt_line_dirty,
                alternate_screen: state.engine.input_modes().alternate_screen,
            };
            let session_generation = shell.session_generation;
            let prompt_epoch = shell.prompt_epoch;
            let generation = mark_shell_input(&mut shell, ShellInputOrigin::External);
            admission.accepted_input_generation = generation;
            shell.pending_input_write = Some(PendingTerminalInputWrite {
                generation,
                cancellation: cancellation.clone(),
                bytes_written: Arc::clone(&bytes_written),
                expected_bytes: bytes.len(),
                session_generation,
                prompt_epoch,
                block_id: None,
                command_finished: false,
                prompt_started_after_command: false,
                prompt_ended_after_command: false,
            });
            (Some(generation), Some(admission))
        }
    };
    drop(input_gate);

    let acknowledged_bytes = bytes.len();
    let result = write_input_bytes(&session, &bytes, &cancellation, &bytes_written).await;
    if let Some(generation) = input_generation {
        finish_terminal_input_write(&session, generation, result.is_err()).await;
    }
    result?;
    Ok(TerminalWriteReceipt {
        acknowledged_bytes,
        admission,
    })
}

async fn write_ui_input_inner(
    session: Arc<ManagedSession>,
    request: UiInputWriteRequest,
) -> AppResult<TerminalCommandContext> {
    write_ui_input_inner_with_receipt(session, request)
        .await
        .map(|receipt| receipt.context)
}

async fn write_ui_input_inner_with_receipt(
    session: Arc<ManagedSession>,
    request: UiInputWriteRequest,
) -> AppResult<UiTerminalCommandSubmissionReceipt> {
    let focus_report = matches!(
        &request.payload,
        UiInputPayload::Event(TerminalInputEvent::Focus(_))
    );
    let wheel_report = matches!(
        &request.payload,
        UiInputPayload::Event(TerminalInputEvent::Wheel { .. })
    );
    let input_guard = match session.input_gate.try_lock() {
        Ok(guard) => Some(guard),
        Err(_) if focus_report || wheel_report => None,
        Err(_) => {
            interrupt_active_shell_command(&session, COMMAND_INTERRUPT_USER_INPUT).await;
            return Err(AppError::conflict("The terminal is running a managed command; the UI input was not sent"));
        }
    };

    let mut wheel_writer = if wheel_report && input_guard.is_some() {
        tokio::time::timeout(TERMINAL_INPUT_WRITE_TIMEOUT, session.writer.lock())
            .await
            .ok()
    } else {
        None
    };

    let shell_dialect = *session.shell_dialect.read().await;
    let shell_integration_enabled = *session.shell_integration_enabled.read().await;
    let state = session.state.lock().await;
    let mut shell = session.shell_integration.lock().await;
    let current = terminal_command_context_from_state(
        &session,
        &state,
        &shell,
        shell_dialect,
        shell_integration_enabled,
    );
    if matches!(&request.payload, UiInputPayload::CommandLine(_))
        && !matches!(
            &request.binding.owner,
            dustterm_domain::sessions::SessionOwner::Ui { .. }
        )
    {
        return Err(AppError::conflict("Only the owner of the visible UI can submit an ordinary command line"));
    }
    if !matches!(
        &request.binding.owner,
        dustterm_domain::sessions::SessionOwner::Ui { .. }
    ) || request.binding.owner != current.owner
        || request.binding.session_generation != current.session_generation
    {
        return Err(AppError::conflict("The visible terminal input target or generation expired"));
    }
    let expected_context_matches = request
        .expected_context
        .is_some_and(|expected| current.version() == expected);
    if request.require_valid_context
        && request.expected_context.is_some()
        && (!expected_context_matches
            || current.availability != TerminalCommandAvailability::Available
            || request.projection != UiInputProjection::Tracked)
    {
        return Err(AppError::conflict("The terminal command suggestion context changed"));
    }
    if state.info.lifecycle != SessionLifecycle::Running {
        return Err(AppError::conflict("The terminal session cannot be written to right now"));
    }
    if input_guard.is_none() || (wheel_report && wheel_writer.is_none()) {
        return Ok(UiTerminalCommandSubmissionReceipt {
            context: current,
            command_associated: false,
        });
    }
    if shell.pending_input_write.is_some() {
        if focus_report || wheel_report {
            return Ok(UiTerminalCommandSubmissionReceipt {
                context: current,
                command_associated: false,
            });
        }
        return Err(AppError::conflict("The previous terminal input is still in the bounded writer queue"));
    }
    let modes = state.engine.input_modes();
    let text_probe_units = if resize_diagnostics_enabled() {
        match &request.payload {
            UiInputPayload::Event(TerminalInputEvent::Text(text)) => {
                Some(text.encode_utf16().count() as u64)
            }
            _ => None,
        }
    } else {
        None
    };
    if let Some(utf16_units) = text_probe_units {
        tracing::info!(
            event = "TERMINAL_IME_DIAGNOSTIC",
            phase = 30_u64,
            count = utf16_units,
            ime_session_generation = request.binding.session_generation,
            kitty_keyboard_flags = modes.kitty_keyboard_flags
        );
    }
    let encoded = match &request.payload {
        UiInputPayload::Event(event) => encode_input(event, modes),
        UiInputPayload::CommandLine(command) => {
            if (command.contains('\n') || command.contains('\r'))
                && !modes.bracketed_paste
                && !request.allow_unbracketed_multiline
            {
                return Err(AppError::unsupported("Safe multi-line paste mode is not enabled in the target terminal"));
            }
            let mut bytes = encode_input(&TerminalInputEvent::Paste(command.clone()), modes)
                .ok_or_else(|| AppError::unsupported("The current terminal mode does not support pasting text"))?;
            let enter = encode_input(
                &TerminalInputEvent::Key(TerminalKeyEvent {
                    key: TerminalKey::Enter,
                    phase: KeyPhase::Press,
                    modifiers: InputModifiers::default(),
                }),
                modes,
            )
            .ok_or_else(|| AppError::unsupported("The current terminal mode does not support Enter"))?;
            bytes.extend_from_slice(&enter);
            Some(bytes)
        }
    };
    if let Some(utf16_units) = text_probe_units {
        tracing::info!(
            event = "TERMINAL_IME_DIAGNOSTIC",
            phase = 31_u64,
            count = utf16_units,
            kitty_keyboard_flags = modes.kitty_keyboard_flags,
            ime_accepted = u64::from(encoded.is_some()),
            bytes = encoded.as_ref().map_or(0, |bytes| bytes.len() as u64)
        );
    }
    if focus_report {
        let Some(bytes) = encoded.filter(|bytes| !bytes.is_empty()) else {
            return Ok(UiTerminalCommandSubmissionReceipt {
                context: current,
                command_associated: false,
            });
        };
        let cancellation = CancellationToken::new();
        let bytes_written = AtomicUsize::new(0);
        drop(shell);
        drop(state);
        write_input_bytes(&session, &bytes, &cancellation, &bytes_written).await?;
        return Ok(UiTerminalCommandSubmissionReceipt {
            context: terminal_command_context_for(&session).await.1,
            command_associated: false,
        });
    }
    let Some(bytes) = encoded else {
        if !matches!(
            &request.payload,
            UiInputPayload::Event(TerminalInputEvent::Wheel { .. })
        ) {
            shell.pending_command_submission = None;
        }
        return Ok(UiTerminalCommandSubmissionReceipt {
            context: current,
            command_associated: false,
        });
    };
    if bytes.is_empty() {
        shell.pending_command_submission = None;
        return Ok(UiTerminalCommandSubmissionReceipt {
            context: current,
            command_associated: false,
        });
    }

    let first_written = if let Some(writer) = wheel_writer.as_mut() {
        match poll_wheel_first_write(writer, &bytes)
            .await
            .map_err(io_transport_error)?
        {
            None => {
                return Ok(UiTerminalCommandSubmissionReceipt {
                    context: current,
                    command_associated: false,
                });
            }
            Some(0) => return Err(AppError::infrastructure("The terminal input writer accepted no bytes")),
            Some(written) => written,
        }
    } else {
        0
    };

    let capture_command = request.command_submission.is_some()
        && expected_context_matches
        && current.availability == TerminalCommandAvailability::Available
        && request.projection == UiInputProjection::Tracked
        && matches!(
            &request.binding.owner,
            dustterm_domain::sessions::SessionOwner::Ui { .. }
        )
        && matches!(
            &request.payload,
            UiInputPayload::Event(event) if is_plain_command_enter(event)
        )
        && bytes.len() == 1
        && (bytes[0] == b'\r' || bytes[0] == b'\n');
    let projection = ui_input_projection_for_write(&request);
    let cancellation = CancellationToken::new();
    let bytes_written = Arc::new(AtomicUsize::new(first_written));
    let session_generation = shell.session_generation;
    let prompt_epoch = shell.prompt_epoch;
    let generation = mark_shell_input(
        &mut shell,
        ShellInputOrigin::Ui {
            projection,
            submitted: match &request.payload {
                UiInputPayload::Event(event) => input_submits_prompt(event),
                UiInputPayload::CommandLine(_) => true,
            },
        },
    );
    shell.pending_command_submission = if capture_command {
        request
            .command_submission
            .map(|command| PendingCommandBlockSubmission {
                session_generation: shell.session_generation,
                prompt_epoch: shell.prompt_epoch,
                input_generation: generation,
                command,
                acknowledged: false,
                block_id: None,
            })
    } else {
        None
    };
    shell.pending_input_write = Some(PendingTerminalInputWrite {
        generation,
        cancellation: cancellation.clone(),
        bytes_written: Arc::clone(&bytes_written),
        expected_bytes: bytes.len(),
        session_generation,
        prompt_epoch,
        block_id: None,
        command_finished: false,
        prompt_started_after_command: false,
        prompt_ended_after_command: false,
    });
    drop(shell);
    drop(state);
    drop(input_guard);

    let result = if let Some(writer) = wheel_writer.as_mut() {
        write_input_bytes_locked(writer, &bytes, &cancellation, &bytes_written).await
    } else {
        write_input_bytes(&session, &bytes, &cancellation, &bytes_written).await
    };
    drop(wheel_writer);
    if let Some(utf16_units) = text_probe_units {
        tracing::info!(
            event = "TERMINAL_IME_DIAGNOSTIC",
            phase = 32_u64,
            count = utf16_units,
            ime_session_generation = session_generation,
            bytes = bytes.len() as u64,
            ime_accepted = u64::from(result.is_ok())
        );
    }
    finish_terminal_input_write(&session, generation, result.is_err()).await;
    result?;
    Ok(UiTerminalCommandSubmissionReceipt {
        context: terminal_command_context_for(&session).await.1,
        command_associated: capture_command,
    })
}

struct UiInputWriteRequest {
    binding: UiSessionBinding,
    expected_context: Option<TerminalCommandContextVersion>,
    projection: UiInputProjection,
    payload: UiInputPayload,
    command_submission: Option<CommandBlockText>,
    require_valid_context: bool,
    allow_unbracketed_multiline: bool,
}

enum UiInputPayload {
    Event(TerminalInputEvent),
    CommandLine(String),
}

fn ui_input_projection_for_write(request: &UiInputWriteRequest) -> UiInputProjection {
    if matches!(
        &request.payload,
        UiInputPayload::CommandLine(_)
            | UiInputPayload::Event(
                TerminalInputEvent::Mouse(_)
                    | TerminalInputEvent::Wheel { .. }
                    | TerminalInputEvent::Focus(_)
            )
    ) {
        UiInputProjection::Invalidates
    } else {
        request.projection
    }
}

async fn write_input_bytes(
    session: &ManagedSession,
    bytes: &[u8],
    cancellation: &CancellationToken,
    bytes_written: &AtomicUsize,
) -> AppResult<()> {
    let mut writer = tokio::select! {
        biased;
        _ = cancellation.cancelled() => {
            return Err(AppError::conflict("The terminal input context changed while writing"));
        }
        writer = session.writer.lock() => writer,
    };
    write_input_bytes_locked(&mut writer, bytes, cancellation, bytes_written).await
}

async fn poll_wheel_first_write(
    writer: &mut std::pin::Pin<Box<dyn AsyncWrite + Send + 'static>>,
    bytes: &[u8],
) -> std::io::Result<Option<usize>> {
    std::future::poll_fn(|context| {
        std::task::Poll::Ready(match writer.as_mut().poll_write(context, bytes) {
            std::task::Poll::Ready(result) => result.map(Some),
            std::task::Poll::Pending => match writer.as_mut().poll_flush(context) {
                std::task::Poll::Ready(Err(error)) => Err(error),
                std::task::Poll::Ready(Ok(())) | std::task::Poll::Pending => Ok(None),
            },
        })
    })
    .await
}

async fn write_input_bytes_locked(
    writer: &mut std::pin::Pin<Box<dyn AsyncWrite + Send + 'static>>,
    bytes: &[u8],
    cancellation: &CancellationToken,
    bytes_written: &AtomicUsize,
) -> AppResult<()> {
    let mut offset = bytes_written.load(Ordering::Acquire);
    while offset < bytes.len() {
        if cancellation.is_cancelled() {
            return Err(input_write_cancelled(offset));
        }
        let written = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                return Err(input_write_cancelled(offset));
            }
            result = tokio::time::timeout(TERMINAL_INPUT_WRITE_TIMEOUT, writer.write(&bytes[offset..])) => match result {
                Ok(Ok(written)) => written,
                Ok(Err(error)) if offset > 0 => {
                    return Err(AppError::outcome_unknown_with_source(
                        "The terminal input was partly sent; the final result is unknown",
                        error,
                    ));
                }
                Ok(Err(error)) => return Err(io_transport_error(error)),
                Err(_) if offset > 0 => {
                    return Err(AppError::outcome_unknown(
                        "The terminal input was partly sent and writing timed out; the final result is unknown",
                    ));
                }
                Err(_) => return Err(AppError::timeout("Writing the terminal input timed out")),
            },
        };
        if written == 0 {
            return Err(if offset > 0 {
                AppError::outcome_unknown("The terminal input was partly sent; the final result is unknown")
            } else {
                AppError::infrastructure("The terminal input writer accepted no bytes")
            });
        }
        offset += written;
        bytes_written.store(offset, Ordering::Release);
    }
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => {
            Err(input_write_cancelled(offset))
        }
        result = tokio::time::timeout(TERMINAL_INPUT_WRITE_TIMEOUT, writer.flush()) => match result {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) if offset > 0 => Err(AppError::outcome_unknown_with_source(
                "The terminal input was sent but flushing failed; the final result is unknown",
                error,
            )),
            Ok(Err(error)) => Err(io_transport_error(error)),
            Err(_) if offset > 0 => Err(AppError::outcome_unknown(
                "The terminal input was sent but flushing timed out; the final result is unknown",
            )),
            Err(_) => Err(AppError::timeout("Flushing the terminal input timed out")),
        },
    }
}

fn input_write_cancelled(bytes_written: usize) -> AppError {
    if bytes_written == 0 {
        AppError::conflict("The terminal input context changed while writing; the input was not sent")
    } else {
        AppError::outcome_unknown("The terminal input was partly sent; the final result is unknown")
    }
}

async fn finish_terminal_input_write(session: &ManagedSession, generation: u64, failed: bool) {
    finish_terminal_input_write_with_recovery(session, generation, failed, None).await;
}

async fn finish_terminal_input_write_with_recovery(
    session: &ManagedSession,
    generation: u64,
    failed: bool,
    recovery: Option<&UnwrittenSuggestionRecovery>,
) {
    let state = session.state.lock().await;
    let mut shell = session.shell_integration.lock().await;
    let mut command_block_changed = false;
    let recover_unwritten_suggestion = failed
        && recovery.is_some_and(|recovery| {
            state.info.lifecycle == SessionLifecycle::Running
                && state.info.session_id == recovery.binding.session_id
                && state.info.owner == recovery.binding.owner
                && session.transport_generation.load(Ordering::Acquire)
                    == recovery.transport_generation
                && shell.session_generation == recovery.binding.session_generation
                && shell.prompt_epoch == recovery.prompt_epoch
                && shell.input_generation == generation
                && shell.observed
                && shell.prompt_started
                && shell.prompt_ready
                && !shell.prompt_submission_sent
                && !shell.external_input_since_prompt
                && !state.engine.input_modes().alternate_screen
                && shell
                    .active_command
                    .as_ref()
                    .is_none_or(|active| active.cancellation.is_cancelled())
                && shell.pending_input_write.as_ref().is_some_and(|pending| {
                    pending.generation == generation
                        && pending.session_generation == recovery.binding.session_generation
                        && pending.prompt_epoch == recovery.prompt_epoch
                        && pending.cancellation.is_cancelled()
                        && pending.bytes_written.load(Ordering::Acquire) == 0
                })
        });
    let failed_in_current_prompt = shell
        .pending_input_write
        .as_ref()
        .filter(|pending| pending.generation == generation)
        .is_some_and(|pending| {
            pending.session_generation == shell.session_generation
                && pending.prompt_epoch == shell.prompt_epoch
        });
    if shell
        .pending_input_write
        .as_ref()
        .is_some_and(|pending| pending.generation == generation)
    {
        shell.pending_input_write = None;
        if recover_unwritten_suggestion {
            if let Some(recovery) = recovery {
                shell.prompt_line_dirty = recovery.prompt_line_dirty;
            }
            shell.ui_input_projection_valid = false;
        } else if failed && failed_in_current_prompt {
            shell.external_input_since_prompt = true;
            shell.ui_input_projection_valid = false;
        }
    }
    if shell
        .pending_command_submission
        .as_ref()
        .is_some_and(|pending| pending.input_generation == generation)
    {
        if failed {
            if let Some(pending) = shell
                .pending_command_submission
                .take()
                .filter(|pending| pending.input_generation == generation)
                && let Some(id) = pending.block_id
                && let Some(block) = shell.command_blocks.iter_mut().find(|block| block.id == id)
            {
                block.command =
                    CommandBlockText::Unknown(CommandBlockTextUnknownReason::WriteNotAcknowledged);
                command_block_changed = true;
            }
        } else {
            let attached = shell
                .pending_command_submission
                .as_ref()
                .filter(|pending| pending.input_generation == generation)
                .and_then(|pending| pending.block_id.map(|id| (id, pending.command.clone())));
            if let Some(pending) = shell.pending_command_submission.as_mut()
                && pending.input_generation == generation
            {
                pending.acknowledged = true;
            }
            if let Some((id, command)) = attached {
                if let Some(block) = shell.command_blocks.iter_mut().find(|block| block.id == id) {
                    block.command = command;
                    command_block_changed = true;
                }
                shell.pending_command_submission = None;
            }
        }
    }
    if command_block_changed {
        shell.bump_command_block_revision();
        let revision = state.engine.revision();
        drop(shell);
        drop(state);
        session.changes.send_replace(SessionChange {
            revision,
            kind: SessionChangeKind::Output,
        });
    }
}

fn input_submits_prompt(event: &TerminalInputEvent) -> bool {
    let contains_submit = |text: &str| text.contains('\r') || text.contains('\n');
    match event {
        TerminalInputEvent::Text(text) | TerminalInputEvent::Paste(text) => contains_submit(text),
        TerminalInputEvent::Key(event) | TerminalInputEvent::KeyWithText { event, .. } => {
            matches!(
                event.key,
                TerminalKey::Enter | TerminalKey::Character('\r') | TerminalKey::Character('\n')
            )
        }
        TerminalInputEvent::Mouse(_)
        | TerminalInputEvent::Wheel { .. }
        | TerminalInputEvent::Focus(_) => false,
    }
}

async fn interrupt_active_shell_command(session: &ManagedSession, reason: u8) {
    let shell = session.shell_integration.lock().await;
    if let Some(active) = &shell.active_command {
        active.interruption.store(reason, Ordering::Release);
        active.cancellation.cancel();
    }
}

async fn clear_active_shell_command(session: &ManagedSession, command_id: &str) {
    let mut shell = session.shell_integration.lock().await;
    if shell
        .active_command
        .as_ref()
        .is_some_and(|active| active.command_id == command_id)
    {
        shell.active_command = None;
    }
}

fn validate_shell_command_request(request: &ShellCommandRequest) -> AppResult<()> {
    if request.command_id.trim().is_empty()
        || request.command_id.len() > 128
        || request.command_id.chars().any(char::is_control)
    {
        return Err(AppError::invalid("The managed command identifier is invalid"));
    }
    let command = request.command.trim();
    if command.is_empty()
        || command.chars().count() > 8_000
        || command.len() > 32_000
        || request
            .command
            .bytes()
            .any(|byte| matches!(byte, b'\r' | 0x00 | 0x1b))
    {
        return Err(AppError::invalid("The managed command is too long or contains control characters"));
    }
    if request.timeout.is_zero() || request.timeout > Duration::from_secs(24 * 60 * 60) {
        return Err(AppError::invalid("The managed command timeout is invalid"));
    }
    Ok(())
}

fn encode_managed_shell_command(command: &str, dialect: RemoteShellDialect) -> AppResult<String> {
    match dialect {
        RemoteShellDialect::Posix => {
            if !command.chars().any(char::is_control) {
                return Ok(format!("eval {}", quote_posix_literal(command)));
            }
            use std::fmt::Write as _;
            let mut encoded = String::with_capacity(command.len());
            for character in command.chars() {
                if character == '\\' || character.is_control() {
                    let mut bytes = [0; 4];
                    for byte in character.encode_utf8(&mut bytes).bytes() {
                        write!(encoded, "\\0{byte:03o}")
                            .expect("writing a POSIX escape into String cannot fail");
                    }
                } else {
                    encoded.push(character);
                }
            }
            Ok(format!(
                "eval \"$(printf '%b' {})\"",
                quote_posix_literal(&encoded)
            ))
        }
        RemoteShellDialect::PowerShell => {
            let encoded = base64::engine::general_purpose::STANDARD.encode(command.as_bytes());
            Ok(format!(
                "Invoke-Expression ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{encoded}')))"
            ))
        }
        RemoteShellDialect::Fish => Ok(encode_fish_managed_command(command)),
        RemoteShellDialect::Unknown => Err(AppError::capability_not_supported(
            "A managed command needs a verified POSIX, Fish or PowerShell shell dialect",
        )),
    }
}

fn quote_posix_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn encode_fish_managed_command(command: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(command.chars().count().saturating_mul(10));
    for character in command.chars() {
        write!(encoded, "\\U{:08X}", u32::from(character))
            .expect("writing a Fish unicode escape into String cannot fail");
    }
    format!("eval (builtin printf '%b' '{encoded}' | string collect --no-trim-newlines)")
}

fn shell_command_unknown(
    request: &ShellCommandRequest,
    reason: ShellCommandUnknownReason,
) -> ShellCommandOutcome {
    ShellCommandOutcome::Unknown {
        command_id: request.command_id.clone(),
        reason,
    }
}

async fn wait_for_closed_transport_exit(
    control: &dyn SessionTransportControl,
    session_id: &SessionId,
    deadline: Instant,
    was_disconnected: bool,
) -> AppResult<SessionExitStatus> {
    match tokio::time::timeout_at(deadline, control.wait_exit()).await {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(error)) if was_disconnected && error.is_retryable_remote_disconnect() => {
            tracing::debug!(
                error = %error,
                session_id = %session_id,
                "closed terminal transport has no confirmed remote exit status"
            );
            Ok(SessionExitStatus {
                code: None,
                signal: None,
                success: false,
            })
        }
        Ok(Err(error)) => Err(error),
        Err(_) => Err(AppError::infrastructure(
            "Waiting for the terminal exit status or transport worker timed out",
        )),
    }
}

async fn close_managed_session(
    session: Arc<ManagedSession>,
    deadline: Instant,
    disconnected_before_batch: Option<bool>,
    notified_close: Option<AppResult<()>>,
) -> AppResult<SessionExitStatus> {
    SessionManager::cancel_auto_reconnect_until(&session, deadline).await?;
    tokio::time::timeout_at(
        deadline,
        interrupt_active_shell_command(&session, COMMAND_INTERRUPT_DISCONNECT),
    )
    .await
    .map_err(|_| AppError::infrastructure("Waiting for the managed command interrupt timed out"))?;
    let _operation = tokio::time::timeout_at(deadline, session.operation_gate.lock())
        .await
        .map_err(|_| AppError::infrastructure("Waiting for the terminal session operation lock timed out"))?;
    let _input = tokio::time::timeout_at(deadline, session.input_gate.lock())
        .await
        .map_err(|_| AppError::infrastructure("Waiting for the terminal input lock timed out"))?;
    // Read shell generation before taking the state lock so this short proof capture never reverses lock order.
    let shell_session_generation =
        tokio::time::timeout_at(deadline, session.shell_integration.lock())
            .await
            .map_err(|_| AppError::infrastructure("Waiting for the terminal input state lock timed out"))?
            .session_generation;
    let transport_generation = session.transport_generation.load(Ordering::Acquire);
    let (was_disconnected, existing_status, close_history_proof) = {
        let mut state = tokio::time::timeout_at(deadline, session.state.lock())
            .await
            .map_err(|_| AppError::infrastructure("Waiting for the terminal session state lock timed out"))?;
        if state.info.lifecycle == SessionLifecycle::Closed {
            return Ok(state.info.exit_status.clone().unwrap_or(SessionExitStatus {
                code: None,
                signal: None,
                success: false,
            }));
        }
        state
            .engine
            .invalidate_active_transcript(TranscriptIncompleteReason::Closed);
        let was_disconnected = disconnected_before_batch.unwrap_or_else(|| {
            matches!(
                state.info.lifecycle,
                SessionLifecycle::Exited | SessionLifecycle::Failed
            ) || state.info.exit_status.is_some()
        });
        let existing_status = state.info.exit_status.clone();
        let close_history_proof = prepare_close_history_proof(
            &mut state,
            Some(shell_session_generation),
            transport_generation,
        );
        transition_session_lifecycle(&mut state, SessionLifecycleEvent::CloseRequested)
            .map_err(|_| AppError::conflict("The terminal cannot close in its current state"))?;
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision().wrapping_add(1),
            kind: SessionChangeKind::Lifecycle,
        });
        (was_disconnected, existing_status, close_history_proof)
    };
    let close_attempt: AppResult<SessionExitStatus> = async {
        let mut shell = tokio::time::timeout_at(deadline, session.shell_integration.lock())
            .await
            .map_err(|_| AppError::infrastructure("Waiting for the terminal input state lock timed out"))?;
        let command_block_changed = shell.end_command_tracking(CommandBlockUnknownReason::Closed);
        if let Some(pending) = shell.pending_input_write.take() {
            pending.cancellation.cancel();
        }
        drop(shell);
        if command_block_changed {
            let revision = tokio::time::timeout_at(deadline, session.state.lock())
                .await
                .map_err(|_| AppError::infrastructure("Waiting for the terminal session state lock timed out"))?
                .engine
                .revision();
            session.changes.send_replace(SessionChange {
                revision,
                kind: SessionChangeKind::Lifecycle,
            });
        }
        shutdown_session_writer(&session, deadline).await?;
        let control = tokio::time::timeout_at(deadline, session.control.read())
            .await
            .map_err(|_| AppError::infrastructure("Waiting for the terminal transport control lock timed out"))?
            .clone();
        let close_result = match notified_close {
            Some(result) => result,
            None => control.close_until(deadline).await,
        };
        close_result?;
        let observed_status = match wait_for_closed_transport_exit(
            control.as_ref(),
            &session.session_id,
            deadline,
            was_disconnected,
        )
        .await
        {
            Ok(status) => status,
            Err(error)
                if error.public_code() == dustterm_application::PublicErrorCode::Cancelled =>
            {
                tracing::debug!(
                    session_id = %session.session_id,
                    "transport close was confirmed; exit status ended through intentional cancellation"
                );
                SessionExitStatus {
                    code: None,
                    signal: None,
                    success: false,
                }
            }
            Err(error) => return Err(error),
        };
        if let Err(error) = join_reader(&session, deadline).await {
            if let Ok(cancellation) =
                tokio::time::timeout_at(deadline, session.cancellation.lock()).await
            {
                cancellation.cancel();
            }
            return Err(error);
        }
        join_child_exit_observer(&session, deadline).await?;
        let status = existing_status.unwrap_or(observed_status);
        if let Ok(cancellation) =
            tokio::time::timeout_at(deadline, session.cancellation.lock()).await
        {
            cancellation.cancel();
        }
        let mut state = tokio::time::timeout_at(deadline, session.state.lock())
            .await
            .map_err(|_| AppError::infrastructure("Waiting for the final terminal session state lock timed out"))?;
        transition_session_lifecycle(&mut state, SessionLifecycleEvent::CloseSucceeded)
            .map_err(|_| AppError::conflict("The terminal session close state expired"))?;
        state.info.exit_status = Some(status.clone());
        let revision = state.engine.revision().wrapping_add(1);
        session.changes.send_replace(SessionChange {
            revision,
            kind: SessionChangeKind::Closed,
        });
        Ok(status)
    }
    .await;
    if let Err(error) = close_attempt {
        // Only restore an ended history lifecycle if this same owner and transport generation still prove it.
        if let Some(proof) = close_history_proof {
            let mut state = session.state.lock().await;
            if state.info.lifecycle == SessionLifecycle::Closing
                && state.info.owner == proof.owner
                && state.close_history_proof.as_ref() == Some(&proof)
                && session.transport_generation.load(Ordering::Acquire)
                    == proof.transport_generation
                && transition_session_lifecycle(
                    &mut state,
                    SessionLifecycleEvent::CloseFailedToHistory {
                        previous: proof.origin,
                    },
                )
                .is_ok()
            {
                session.changes.send_replace(SessionChange {
                    revision: state.engine.revision().wrapping_add(1),
                    kind: SessionChangeKind::Lifecycle,
                });
            }
        }
        return Err(error);
    }
    close_attempt
}

async fn close_all_until(manager: &SessionManager, deadline: Instant) -> AppResult<()> {
    manager.shutting_down.store(true, Ordering::Release);
    manager.shutdown_cancel.cancel();
    let _shutdown = tokio::time::timeout_at(deadline, manager.shutdown_gate.lock())
        .await
        .map_err(|_| AppError::infrastructure("Waiting for the global terminal shutdown lock timed out"))?;
    if manager.shutdown_complete.load(Ordering::Acquire) {
        return Ok(());
    }

    let publication = tokio::time::timeout_at(deadline, manager.lifecycle_gate.write())
        .await
        .map_err(|_| AppError::infrastructure("Waiting for the terminal publish gate to close timed out"))?;
    manager.create_tasks.close();
    drop(publication);

    let mut failures = Vec::new();
    if !manager.wait_for_pending_creates(deadline).await {
        let pending = manager.pending_creates.load(Ordering::Acquire);
        tracing::error!(
            pending,
            "pending terminal creates did not finish before shutdown deadline"
        );
        failures.push(AppError::infrastructure("Waiting for the unfinished terminal creation cleanup timed out"));
    }
    if tokio::time::timeout_at(deadline, manager.create_tasks.wait())
        .await
        .is_err()
    {
        tracing::error!("manager-owned terminal create tasks remain pending at shutdown deadline");
        failures.push(AppError::infrastructure("Waiting for the terminal creation task cleanup timed out"));
    }

    let open_sessions = manager
        .sessions
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .live
        .values()
        .cloned()
        .collect::<Vec<_>>();
    let mut sessions: Vec<(Arc<ManagedSession>, bool)> = Vec::with_capacity(open_sessions.len());
    for session in open_sessions {
        if tokio::time::timeout_at(
            deadline,
            interrupt_active_shell_command(&session, COMMAND_INTERRUPT_DISCONNECT),
        )
        .await
        .is_err()
        {
            failures.push(AppError::infrastructure("Waiting for the managed command interrupt timed out"));
        }
        let shell_session_generation =
            tokio::time::timeout_at(deadline, session.shell_integration.lock())
                .await
                .ok()
                .map(|shell| shell.session_generation);
        let transport_generation = session.transport_generation.load(Ordering::Acquire);
        let was_disconnected = match tokio::time::timeout_at(deadline, session.state.lock()).await {
            Ok(mut state) => {
                let disconnected = matches!(
                    state.info.lifecycle,
                    SessionLifecycle::Exited | SessionLifecycle::Failed
                ) || state.info.exit_status.is_some();
                let _ = prepare_close_history_proof(
                    &mut state,
                    shell_session_generation,
                    transport_generation,
                );
                if state.info.lifecycle != SessionLifecycle::Closed {
                    if transition_session_lifecycle(
                        &mut state,
                        SessionLifecycleEvent::CloseRequested,
                    )
                    .is_err()
                    {
                        failures.push(AppError::conflict("The bulk close hit an expired terminal lifecycle event"));
                    }
                    session.changes.send_replace(SessionChange {
                        revision: state.engine.revision().wrapping_add(1),
                        kind: SessionChangeKind::Lifecycle,
                    });
                }
                disconnected
            }
            Err(_) => {
                failures.push(AppError::infrastructure("Waiting for the terminal session state lock timed out"));
                false
            }
        };
        sessions.push((session, was_disconnected));
    }

    let mut notifications = tokio::task::JoinSet::new();
    for (session, _) in &sessions {
        let session = Arc::clone(session);
        notifications.spawn(async move {
            let session_id = session.session_id.clone();
            let mut task_failures = Vec::new();
            if let Err(error) =
                SessionManager::cancel_auto_reconnect_until(&session, deadline).await
            {
                task_failures.push(error);
            }
            if let Err(error) = shutdown_session_writer(&session, deadline).await {
                task_failures.push(error);
            }
            let control = match tokio::time::timeout_at(deadline, session.control.read()).await {
                Ok(control) => Arc::clone(&control),
                Err(_) => {
                    task_failures.push(AppError::infrastructure("Waiting for the terminal control lock timed out"));
                    return (session_id, task_failures, None);
                }
            };
            let close_result = control.close_until(deadline).await;
            (session_id, task_failures, Some(close_result))
        });
    }

    let mut close_results = HashMap::with_capacity(sessions.len());
    while let Some(result) = notifications.join_next().await {
        match result {
            Ok((session_id, task_failures, close_result)) => {
                failures.extend(task_failures);
                if let Some(close_result) = close_result {
                    close_results.insert(session_id, close_result);
                }
            }
            Err(error) => {
                tracing::error!(error = %error, "terminal close notification task failed");
                failures.push(AppError::infrastructure_with_source(
                    "The terminal close notification task failed",
                    error,
                ));
            }
        }
    }

    let mut cleanups = tokio::task::JoinSet::new();
    let output_recorder = manager.output_recorder.clone();
    for (session, was_disconnected) in sessions {
        let session_id = session.session_id.clone();
        let close_result = close_results.remove(&session_id);
        let output_recorder = output_recorder.clone();
        cleanups.spawn(async move {
            let result = match close_managed_session(
                Arc::clone(&session),
                deadline,
                Some(was_disconnected),
                close_result,
            )
            .await
            {
                Ok(status) => match output_recorder {
                    Some(recorder) => {
                        match finish_output_recording(recorder.as_ref(), &session_id, deadline)
                            .await
                        {
                            Ok(()) => Ok(status),
                            Err(error) => {
                                mark_closed_history_recording_failure(&session).await;
                                Err(error)
                            }
                        }
                    }
                    None => Ok(status),
                },
                Err(error) => Err(error),
            };
            (session_id, session, result)
        });
    }
    while let Some(result) = cleanups.join_next().await {
        match result {
            Ok((session_id, session, Ok(_))) => {
                let mut registry = manager
                    .sessions
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if registry
                    .live
                    .get(&session_id)
                    .is_some_and(|current| Arc::ptr_eq(current, &session))
                {
                    registry.live.remove(&session_id);
                }
            }
            Ok((session_id, _session, Err(error))) => {
                tracing::error!(session_id = %session_id, error = %error, "terminal session cleanup failed");
                failures.push(error);
            }
            Err(error) => {
                tracing::error!(error = %error, "terminal cleanup task failed");
                failures.push(AppError::infrastructure_with_source(
                    "The terminal cleanup task failed",
                    error,
                ));
            }
        }
    }

    if let Err(error) = manager.retry_all_pending_cleanup(deadline).await {
        failures.push(error);
    }
    let remaining_cleanups = manager.pending_cleanup.lock().await.len();
    if remaining_cleanups > 0 {
        tracing::error!(
            remaining_cleanups,
            "terminal cleanup owners remain after shutdown attempt"
        );
        failures.push(AppError::infrastructure("The terminal still has resources waiting for cleanup"));
    }

    if let Some(recorder) = &manager.output_recorder {
        match tokio::time::timeout_at(deadline, recorder.shutdown_until(deadline.into_std())).await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::error!(error = %error, "terminal output recorder shutdown failed");
                failures.push(error);
            }
            Err(_) => {
                tracing::error!("terminal output recorder shutdown timed out");
                failures.push(AppError::infrastructure("Waiting for the global terminal log flush timed out"));
            }
        }
    }

    if failures.is_empty() {
        manager.shutdown_complete.store(true, Ordering::Release);
        Ok(())
    } else {
        Err(AppError::infrastructure_with_source(
            "Some terminal sessions could not be fully closed",
            SessionCleanupSummary {
                failed_count: failures.len(),
            },
        ))
    }
}

async fn shutdown_session_writer(session: &ManagedSession, deadline: Instant) -> AppResult<()> {
    if session.writer_shutdown.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let mut writer = tokio::time::timeout_at(deadline, session.writer.lock())
        .await
        .map_err(|_| {
            session.writer_shutdown.store(false, Ordering::Release);
            AppError::infrastructure("Waiting for the terminal writer lock timed out")
        })?;
    let result = match tokio::time::timeout_at(deadline, writer.shutdown()).await {
        Ok(result) => result.map_err(io_transport_error),
        Err(_) => Err(AppError::infrastructure("Closing the terminal writer timed out")),
    };
    if result.is_err() {
        session.writer_shutdown.store(false, Ordering::Release);
    }
    result
}

async fn finish_output_recording(
    recorder: &dyn SessionOutputRecorder,
    session_id: &SessionId,
    deadline: Instant,
) -> AppResult<()> {
    let result = tokio::time::timeout_at(
        deadline,
        recorder.finish_session(session_id, deadline.into_std()),
    )
    .await
    .map_err(|_| AppError::infrastructure("Waiting for the terminal log flush timed out"))??;
    if result.active {
        return Err(AppError::conflict("The terminal log writer was still active after closing"));
    }
    if result.truncated {
        tracing::warn!(
            session_id = %session_id,
            first_missing_sequence = ?result.first_missing_sequence,
            failure_reason = ?result.failure_reason,
            "terminal output recording closed with a known gap"
        );
    }
    Ok(())
}

/// Enables only the exact ended-history view after recorder cleanup is known to have failed; transport state stays Closed.
async fn mark_closed_history_recording_failure(session: &ManagedSession) {
    let mut state = session.state.lock().await;
    let current_transport_generation = session.transport_generation.load(Ordering::Acquire);
    let proof_matches = state.close_history_proof.as_ref().is_some_and(|proof| {
        state.info.lifecycle == SessionLifecycle::Closed
            && matches!(
                proof.origin,
                SessionLifecycle::Exited | SessionLifecycle::Failed
            )
            && proof.owner == state.info.owner
            && proof.transport_generation == current_transport_generation
    });
    if proof_matches && let Some(proof) = state.close_history_proof.as_mut() {
        proof.recorder_cleanup_failed = true;
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision(),
            kind: SessionChangeKind::Lifecycle,
        });
    }
}

async fn close_unpublished_transport(
    control: &Arc<dyn SessionTransportControl>,
    deadline: Instant,
) -> AppResult<()> {
    let close = control.close_until(deadline).await;
    let exit = tokio::time::timeout_at(deadline, control.wait_exit()).await;
    if let Err(error) = &close {
        tracing::error!(error = %error, "unpublished terminal transport close failed");
    }
    if let Err(error) = &exit {
        tracing::error!(error = %error, "unpublished terminal transport exit wait failed");
    }
    match (close, exit) {
        (Ok(()), Ok(Ok(_))) => Ok(()),
        (Err(error), _) => Err(error),
        (Ok(()), Ok(Err(error))) => Err(error),
        (Ok(()), Err(_)) => Err(AppError::infrastructure("Waiting for the unpublished terminal to exit timed out")),
    }
}

async fn mark_reconnect_failed(session: &ManagedSession, failure: Option<&AppError>) {
    let mut state = session.state.lock().await;
    if transition_session_lifecycle(&mut state, SessionLifecycleEvent::ReconnectFailed).is_err() {
        tracing::debug!(
            session_id = %session.session_id,
            lifecycle = ?state.info.lifecycle,
            "ignored stale terminal reconnect failure"
        );
        return;
    }
    state
        .engine
        .invalidate_active_transcript(TranscriptIncompleteReason::Disconnected);
    session
        .shell_integration
        .lock()
        .await
        .end_command_tracking(CommandBlockUnknownReason::Disconnected);
    if let Some(error) = failure
        && error.public_code() != dustterm_application::PublicErrorCode::Cancelled
    {
        session.auto_reconnect.lock().await.last_error = Some(error.public_message().to_owned());
    }
    session.changes.send_replace(SessionChange {
        revision: state.engine.revision().wrapping_add(1),
        kind: SessionChangeKind::Lifecycle,
    });
}

async fn join_reader(session: &ManagedSession, deadline: Instant) -> AppResult<()> {
    let mut reader_task = tokio::time::timeout_at(deadline, session.reader_task.lock())
        .await
        .map_err(|_| AppError::infrastructure("Waiting for the terminal reader lock timed out"))?;
    let Some(task) = reader_task.as_mut() else {
        return Ok(());
    };
    match tokio::time::timeout_at(deadline, task).await {
        Ok(result) => {
            reader_task.take();
            result.map_err(|error| {
                AppError::infrastructure_with_source("The terminal reader task failed", error)
            })
        }
        Err(_) => Err(AppError::infrastructure("Waiting for the terminal reader cleanup timed out")),
    }
}

#[derive(Debug)]
struct SessionCleanupSummary {
    failed_count: usize,
}

impl std::fmt::Display for SessionCleanupSummary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} terminal session cleanup operation(s) failed",
            self.failed_count
        )
    }
}

impl std::error::Error for SessionCleanupSummary {}

fn notify_lifecycle_change(session: &ManagedSession) {
    let revision = session.changes.borrow().revision.wrapping_add(1);
    session.changes.send_replace(SessionChange {
        revision,
        kind: SessionChangeKind::Lifecycle,
    });
}

async fn write_parser_responses(
    session: &ManagedSession,
    writes: Vec<Vec<u8>>,
    write_timeout: Duration,
) -> AppResult<()> {
    if writes.is_empty() {
        return Ok(());
    }
    let resize_generation = resize_diagnostics_enabled()
        .then(|| session.resize_diagnostic_generation.load(Ordering::Relaxed))
        .filter(|generation| *generation > 0);
    if let Some(resize_generation) = resize_generation {
        let transport_generation = session.transport_generation.load(Ordering::Acquire);
        for bytes in &writes {
            if let Some((row, column)) = parse_cursor_position_report(bytes)
                && claim_resize_cpr_diagnostic_generation(
                    &session.resize_diagnostic_cpr_generation,
                    resize_generation,
                )
            {
                log_resize_cpr_diagnostic(
                    session.resize_diagnostic_session_sequence,
                    transport_generation,
                    resize_generation,
                    row,
                    column,
                );
            }
        }
    }
    let deadline = Instant::now() + write_timeout;
    let mut writer = tokio::time::timeout_at(deadline, session.writer.lock())
        .await
        .map_err(|_| AppError::timeout("Waiting for the terminal write-back writer lock timed out"))?;
    for bytes in writes {
        tokio::time::timeout_at(deadline, writer.write_all(&bytes))
            .await
            .map_err(|_| AppError::timeout("Writing the terminal VT response timed out"))?
            .map_err(io_transport_error)?;
    }
    tokio::time::timeout_at(deadline, writer.flush())
        .await
        .map_err(|_| AppError::timeout("Flushing the terminal VT response timed out"))?
        .map_err(io_transport_error)
}

async fn publish_native_child_exit(
    session: &ManagedSession,
    transport_generation: u64,
    status: SessionExitStatus,
    candidate_deadline: Instant,
) -> Option<Instant> {
    if session.transport_generation.load(Ordering::Acquire) != transport_generation {
        return None;
    }
    let mut state = session.state.lock().await;
    if session.transport_generation.load(Ordering::Acquire) != transport_generation {
        return None;
    }

    let mut changed = false;
    match state.info.lifecycle {
        SessionLifecycle::Running => {
            if transition_session_lifecycle(&mut state, SessionLifecycleEvent::TransportExited)
                .is_err()
            {
                return None;
            }
            changed = true;
            session.shell_integration.lock().await.host_command_started = None;
        }
        SessionLifecycle::Exited | SessionLifecycle::Failed => {}
        SessionLifecycle::Starting | SessionLifecycle::Closing | SessionLifecycle::Closed => {
            return None;
        }
    }
    if state.info.exit_status.is_none() {
        state.info.exit_status = Some(status);
        changed = true;
    }
    let deadline = {
        let mut stored = session.native_exit_deadline.lock().await;
        *stored.get_or_insert(candidate_deadline)
    };
    if changed {
        session.changes.send_replace(SessionChange {
            revision: state.engine.revision().wrapping_add(1),
            kind: SessionChangeKind::Lifecycle,
        });
    }
    Some(deadline)
}

async fn join_child_exit_observer(session: &ManagedSession, deadline: Instant) -> AppResult<()> {
    let mut observer = tokio::time::timeout_at(deadline, session.child_exit_task.lock())
        .await
        .map_err(|_| AppError::timeout("Wait for the native child observer lock"))?;
    let Some(task) = observer.as_mut() else {
        return Ok(());
    };
    match tokio::time::timeout_at(deadline, task).await {
        Ok(Ok(())) => {
            observer.take();
            Ok(())
        }
        Ok(Err(error)) => {
            observer.take();
            Err(AppError::infrastructure_with_source(
                "The native child observer task failed",
                error,
            ))
        }
        Err(_) => Err(AppError::timeout("Wait for the native child observer to finish")),
    }
}

async fn mark_reader_exit(
    session: &ManagedSession,
    control: &dyn SessionTransportControl,
    transport_generation: u64,
    close_wait: Duration,
    confirmation_deadline: Option<Instant>,
) -> Option<AppError> {
    let fallback_deadline = confirmation_deadline.unwrap_or_else(|| Instant::now() + close_wait);
    let mut failure = None;
    match tokio::time::timeout_at(fallback_deadline, control.observe_child_exit()).await {
        Ok(Ok(Some(status))) => {
            if let Some(deadline) =
                publish_native_child_exit(session, transport_generation, status, fallback_deadline)
                    .await
            {
                if let Err(error) = control.release_after_child_exit_until(deadline).await
                    && error.public_code() != dustterm_application::PublicErrorCode::Unsupported
                {
                    tracing::debug!(
                        event = "LOCAL_PTY_NATURAL_RELEASE_RETRY_FAILED",
                        code = error.public_code().as_str(),
                        "reader reached EOF; final worker join still owns PTY cleanup"
                    );
                }
            }
        }
        Ok(Ok(None)) => {}
        Ok(Err(error)) => {
            failure = Some(error);
        }
        Err(_) => {
            failure = Some(AppError::timeout("Wait to observe the native child exit"));
        }
    }
    let deadline = session
        .native_exit_deadline
        .lock()
        .await
        .unwrap_or(fallback_deadline);

    if let Err(error) = shutdown_session_writer(session, deadline).await {
        failure.get_or_insert(error);
    }
    let observed_status = match tokio::time::timeout_at(deadline, control.wait_exit()).await {
        Ok(Ok(status)) => Some(status),
        Ok(Err(error)) => {
            if confirmation_deadline.is_some() && error.is_retryable_remote_disconnect() {
                failure = Some(error);
            } else {
                failure.get_or_insert(error);
            }
            None
        }
        Err(_) => {
            failure.get_or_insert_with(|| AppError::timeout("Wait for the terminal drain and worker cleanup"));
            None
        }
    };
    if let Err(error) = join_child_exit_observer(session, deadline).await {
        failure.get_or_insert(error);
    }

    let mut state = session.state.lock().await;
    match state.info.lifecycle {
        SessionLifecycle::Running => {
            let event = if observed_status.is_some() {
                SessionLifecycleEvent::TransportExited
            } else {
                SessionLifecycleEvent::TransportFailed
            };
            if let Err(stale) = transition_session_lifecycle(&mut state, event) {
                tracing::debug!(?stale, "ignored stale terminal reader EOF transition");
                return failure;
            }
            if let Some(status) = observed_status {
                state.info.exit_status = Some(status);
            }
        }
        SessionLifecycle::Exited | SessionLifecycle::Failed => {
            if state.info.exit_status.is_none() {
                state.info.exit_status = observed_status;
            }
        }
        SessionLifecycle::Starting | SessionLifecycle::Closing | SessionLifecycle::Closed => {
            tracing::debug!(
                lifecycle = ?state.info.lifecycle,
                "ignored stale terminal reader EOF transition"
            );
            return failure;
        }
    }
    state
        .engine
        .invalidate_active_transcript(TranscriptIncompleteReason::Disconnected);
    session
        .shell_integration
        .lock()
        .await
        .end_command_tracking(CommandBlockUnknownReason::Disconnected);
    if state.info.lifecycle == SessionLifecycle::Failed
        && let Some(error) = &failure
    {
        session.auto_reconnect.lock().await.last_error = Some(error.public_message().to_owned());
    }
    let revision = state.engine.revision().wrapping_add(1);
    session.changes.send_replace(SessionChange {
        revision,
        kind: SessionChangeKind::Lifecycle,
    });
    failure
}

async fn mark_reader_failure(
    session: &ManagedSession,
    transport_generation: u64,
    error: std::io::Error,
) {
    let retirement = session.retiring_transport_generation.lock().await;
    if *retirement == Some(transport_generation)
        || session.transport_generation.load(Ordering::Acquire) != transport_generation
    {
        tracing::debug!(
            session_id = %session.session_id,
            transport_generation,
            "ignored terminal reader failure from stale or retiring transport"
        );
        return;
    }
    let mut state = session.state.lock().await;
    if transition_session_lifecycle(&mut state, SessionLifecycleEvent::TransportFailed).is_err() {
        tracing::debug!(
            session_id = %session.session_id,
            transport_generation,
            lifecycle = ?state.info.lifecycle,
            "ignored stale terminal reader failure"
        );
        return;
    }
    state
        .engine
        .invalidate_active_transcript(TranscriptIncompleteReason::Disconnected);
    session
        .shell_integration
        .lock()
        .await
        .end_command_tracking(CommandBlockUnknownReason::ReaderFailed);
    tracing::debug!(error = %error, "terminal reader failed");
    session.auto_reconnect.lock().await.last_error =
        Some(io_transport_error(error).public_message().to_owned());
    let revision = state.engine.revision().wrapping_add(1);
    session.changes.send_replace(SessionChange {
        revision,
        kind: SessionChangeKind::Lifecycle,
    });
}

async fn ssh_parser_failure_keeps_reader(
    session: &ManagedSession,
    transport_generation: u64,
) -> bool {
    if session.transport_generation.load(Ordering::Acquire) != transport_generation {
        return false;
    }
    {
        let retirement = session.retiring_transport_generation.lock().await;
        if *retirement == Some(transport_generation) {
            return false;
        }
    }
    let state = session.state.lock().await;
    matches!(state.info.target, SessionTarget::Ssh(_))
        && state.info.lifecycle == SessionLifecycle::Running
}

async fn mark_writer_failure(session: &ManagedSession, transport_generation: u64) {
    let retirement = session.retiring_transport_generation.lock().await;
    if *retirement == Some(transport_generation)
        || session.transport_generation.load(Ordering::Acquire) != transport_generation
    {
        tracing::debug!(
            session_id = %session.session_id,
            transport_generation,
            "ignored terminal writer failure from stale or retiring transport"
        );
        return;
    }
    let mut state = session.state.lock().await;
    if transition_session_lifecycle(&mut state, SessionLifecycleEvent::TransportFailed).is_err() {
        tracing::debug!(
            session_id = %session.session_id,
            transport_generation,
            lifecycle = ?state.info.lifecycle,
            "ignored stale terminal writer failure"
        );
        return;
    }
    state
        .engine
        .invalidate_active_transcript(TranscriptIncompleteReason::Disconnected);
    session
        .shell_integration
        .lock()
        .await
        .end_command_tracking(CommandBlockUnknownReason::WriterFailed);
    session.auto_reconnect.lock().await.last_error = Some("Writing to the terminal output channel failed or timed out".to_owned());
    let revision = state.engine.revision().wrapping_add(1);
    session.changes.send_replace(SessionChange {
        revision,
        kind: SessionChangeKind::Lifecycle,
    });
}

fn engine_error(error: TerminalEngineError) -> AppError {
    AppError::invalid("The terminal size or engine request exceeds the allowed capacity").with_source(error)
}

#[cfg(test)]
#[path = "../tests/unit/session_resize_diagnostics.rs"]
mod resize_diagnostic_tests;

#[cfg(test)]
#[path = "../tests/unit/conpty_output_coalescer.rs"]
mod conpty_output_coalescer_tests;

#[cfg(test)]
#[path = "../tests/unit/managed_shell_encoding.rs"]
mod managed_shell_encoding_tests;

#[cfg(test)]
#[path = "../tests/unit/host_signal_tests.rs"]
mod host_signal_tests;

#[cfg(test)]
#[path = "../tests/unit/session_reader_batch.rs"]
mod session_reader_batch_tests;

#[cfg(test)]
#[path = "../tests/unit/session_wheel_writer.rs"]
mod session_wheel_writer_tests;
