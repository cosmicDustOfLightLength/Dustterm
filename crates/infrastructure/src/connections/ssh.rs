//! SSH service. Connection rules live here; features only open their own channels.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult, AuthenticationFailureDetail, AuthenticationFailureReason,
    connections::{
        AsyncDuplex, ChangedHostKey, CommandEvent, CommandStreamHandle, ConnectionIntent,
        CredentialResolver, HostConnectionRepository, HostKeyIdentity, HostKeyStatus,
        KnownHostsRepository, OpenSftpRequest, RemoteConnectionHandle, RemoteConnectionLease,
        RemoteConnectionService, RemoteForwardHandle, RemoteForwardListener, RemoteShellDialect,
        RemoteShellKind, ResolvedCredential, SftpChannelHandle, ShellScriptRequest,
        TerminalOpenRequest, TunnelChannelHandle, TunnelRequest, UnknownHostKey,
    },
    sessions::SessionTransport,
};
use dustterm_domain::{
    connections::{
        ConnectionCapabilities, HostConnectionProfile, HostEndpoint, RemoteProtocol,
        SshAuthentication, SshHostKeyPolicy,
        is_valid_private_key_path,
    },
    identity::HostId,
};
use russh::{
    ChannelMsg, MethodKind,
    client::{self, AuthResult, Handle, Msg},
    keys::{
        HashAlg, PrivateKeyWithHashAlg,
        agent::client::{AgentClient, AgentStream},
    },
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    sync::{Mutex, OnceCell, RwLock, mpsc},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    exec::{encode_exec_command, encode_shell_script},
    sftp_over_shell::{self, ShellRunner},
    terminal::{SshTerminalOwner, make_ssh_terminal_transport},
};

mod agent_forward;
pub(super) use agent_forward::AgentGrant;
mod command_stream;
#[path = "ssh_cleanup.rs"]
mod ssh_cleanup;
pub use ssh_cleanup::RusshConnectionCleanupStatus;
use ssh_cleanup::{
    HandshakeRegistrationGuard, PendingHandshakeCleanup, PendingRusshCleanup,
    RusshCleanupReservation, RusshPeerLifetimeOwner, SessionSetGuard,
};

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const CLOSE_OPERATION_TIMEOUT: Duration = Duration::from_secs(5);
const RUNTIME_CLEANUP_REAP_BUDGET: Duration = Duration::from_millis(250);
const CANCELLED_HANDSHAKE_JOIN_GRACE: Duration = Duration::from_millis(150);
const DEFAULT_SSH_KEEPALIVE_MAX: usize = 3;
const TCP_KEEPALIVE_IDLE: Duration = Duration::from_secs(30);
const TCP_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
const MAX_SUBSYSTEM_SETUP_BYTES: usize = 1024 * 1024;
const MAX_PRIVATE_KEY_BYTES: usize = 1024 * 1024;
const MAX_SHELL_PROBE_OUTPUT_BYTES: usize = 16 * 1024;
const SHELL_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const POSIX_SHELL_PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const FALLBACK_SHELL_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const LOGIN_MESSAGE_TIMEOUT: Duration = Duration::from_secs(3);
const SHELL_PROBE_CLOSE_TIMEOUT: Duration = Duration::from_millis(100);
const UNKNOWN_DYNAMIC_REMOTE_FORWARD_MESSAGE: &str =
    "The result of the earlier dynamic forward is unknown; close this connection, reconnect and try again";

pub struct RusshRemoteConnectionDependencies {
    pub hosts: Arc<dyn HostConnectionRepository>,
    pub credentials: Arc<dyn CredentialResolver>,
    pub known_hosts: Arc<dyn KnownHostsRepository>,
}

pub struct RusshRemoteConnectionService {
    dependencies: Arc<RusshRemoteConnectionDependencies>,
    pending_cleanup: Arc<PendingRusshCleanup>,
    accepting_connections: AtomicBool,
    intake_gate: RwLock<()>,
}

impl RusshRemoteConnectionService {
    pub fn new(dependencies: RusshRemoteConnectionDependencies) -> Self {
        Self {
            dependencies: Arc::new(dependencies),
            pending_cleanup: PendingRusshCleanup::new(),
            accepting_connections: AtomicBool::new(true),
            intake_gate: RwLock::new(()),
        }
    }

    pub fn cleanup_status(&self) -> RusshConnectionCleanupStatus {
        self.pending_cleanup
            .status(self.accepting_connections.load(Ordering::Acquire))
    }

    pub async fn shutdown_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.accepting_connections.store(false, Ordering::Release);
        let _gate = tokio::time::timeout_at(deadline, self.intake_gate.write())
            .await
            .map_err(|_| AppError::timeout("SSH service intake shutdown"))?;
        drop(_gate);
        self.pending_cleanup.drain_until(deadline).await
    }

    /// Serialize shutdown against in-flight connection setup while allowing independent operations.
    async fn enter(&self) -> AppResult<tokio::sync::RwLockReadGuard<'_, ()>> {
        let guard = self.intake_gate.read().await;
        if !self.accepting_connections.load(Ordering::Acquire) {
            return Err(AppError::cancelled("SSH service is shutting down"));
        }
        Ok(guard)
    }
}

#[async_trait]
impl RemoteConnectionService for RusshRemoteConnectionService {
    fn activity(&self) -> AppResult<dustterm_application::connections::RemoteConnectionActivity> {
        let status = self.cleanup_status();
        Ok(
            dustterm_application::connections::RemoteConnectionActivity {
                routes: status.reserved_route_owners,
                generation: status.route_generation,
            },
        )
    }
    async fn connect(
        &self,
        host_id: HostId,
        intent: ConnectionIntent,
        cancel: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        let _intake = self.enter().await?;
        let profile = self.dependencies.hosts.load(&host_id).await?;
        let capabilities = ConnectionCapabilities::for_protocol(profile.protocol);
        require_capability(capabilities, intent)?;
        require_ssh_protocol(&profile)?;
        validate_profile(&profile)?;
        if self.pending_cleanup.has_pending() {
            self.pending_cleanup.reap_finished_now().await;
        }
        let reservation = match self.pending_cleanup.reserve() {
            Ok(reservation) => reservation,
            Err(error) if self.pending_cleanup.has_pending() => {
                let reap_deadline = tokio::time::Instant::now() + RUNTIME_CLEANUP_REAP_BUDGET;
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(AppError::cancelled("The SSH connection was cancelled")),
                    _ = self.pending_cleanup.reap_pending_until(reap_deadline) => {}
                }
                self.pending_cleanup.reserve().map_err(|_| error)?
            }
            Err(error) => return Err(error),
        };
        let forward_router = Arc::new(ForwardRouter {
            host_key_policy: profile.host_key_policy,
            agent: profile
                .forward_agent
                .then(|| agent_forward::AgentForward::new(true)),
            ..Default::default()
        });
        let target = connect_route(
            &profile,
            &self.dependencies,
            Arc::clone(&forward_router),
            Arc::clone(&self.pending_cleanup),
            Arc::clone(&reservation),
            &cancel,
        )
        .await?;
        let closed = Arc::new(AtomicBool::new(false));
        let lifetime_owner = RusshPeerLifetimeOwner::new(
            Arc::clone(&self.pending_cleanup),
            Arc::clone(&reservation),
            vec![Arc::clone(&target)],
            Arc::clone(&closed),
        );
        let operation_timeout = connect_timeout(profile.connect_timeout_ms);
        let probe_shell = intent == ConnectionIntent::Terminal
            || (intent == ConnectionIntent::Exec
                && profile.shell_dialect == RemoteShellDialect::Unknown);
        let (shell_kind, shell_dialect) = if probe_shell {
            let probe_timeout = SHELL_PROBE_TIMEOUT.min(operation_timeout);
            match probe_remote_shell(&target, profile.shell_dialect, probe_timeout, &cancel).await {
                Ok(ShellProbeOutcome::Detected(detected)) => (detected.kind, detected.dialect),
                Ok(ShellProbeOutcome::Unrecognized(reason)) => {
                    tracing::warn!(
                        host_id = %profile.host_id,
                        reason,
                        "SSH shell probe did not identify a managed shell; falling back to default shell"
                    );
                    (RemoteShellKind::Unknown, profile.shell_dialect)
                }
                Err(_) if cancel.is_cancelled() => {
                    let _ = disconnect_sessions(
                        std::slice::from_ref(&target),
                        &self.pending_cleanup,
                        &reservation,
                        "Dustterm shell probe cancelled",
                    )
                    .await;
                    return Err(AppError::cancelled("SSH shell capability probe cancelled"));
                }
                Err(error) => {
                    tracing::warn!(
                        host_id = %profile.host_id,
                        error_code = error.public_code().as_str(),
                        "SSH shell probe failed; falling back to default shell"
                    );
                    (RemoteShellKind::Unknown, profile.shell_dialect)
                }
            }
        } else {
            (RemoteShellKind::Unknown, profile.shell_dialect)
        };
        let peer = Arc::new(RusshPeer {
            host_id: profile.host_id.clone(),
            capabilities,
            shell_dialect,
            shell_kind,
            operation_timeout,
            target,
            forward_router,
            closing: Arc::new(AtomicBool::new(false)),
            closed,
            close_lock: Arc::new(Mutex::new(())),
            shutdown: CancellationToken::new(),
            lifetime_owner,
        });
        Ok(RemoteConnectionLease::new(peer))
    }
}

#[derive(Clone, Copy)]
struct DetectedShell {
    kind: RemoteShellKind,
    dialect: RemoteShellDialect,
}

enum ShellProbeOutcome {
    Detected(DetectedShell),
    Unrecognized(&'static str),
}

enum ShellProbeCommandOutcome {
    Output(Vec<u8>),
    TimedOut,
    OutputLimitExceeded,
    Rejected,
    NonZeroExit,
    ChannelFailed,
}

impl ShellProbeCommandOutcome {
    const fn failure_reason(&self) -> &'static str {
        match self {
            Self::Output(_) => "marker_not_found",
            Self::TimedOut => "timeout",
            Self::OutputLimitExceeded => "output_limit_exceeded",
            Self::Rejected => "exec_rejected",
            Self::NonZeroExit => "non_zero_exit",
            Self::ChannelFailed => "channel_open_failed",
        }
    }
}

async fn probe_remote_shell(
    session: &Arc<RusshPeerSession>,
    preferred_dialect: RemoteShellDialect,
    timeout: Duration,
    cancel: &CancellationToken,
) -> AppResult<ShellProbeOutcome> {
    let deadline = tokio::time::Instant::now() + timeout;
    let cleanup_deadline = deadline + SHELL_PROBE_CLOSE_TIMEOUT;
    let nonce = Uuid::new_v4().simple().to_string();
    let bash_marker = format!("DUSTTERM_BASH_{nonce}");
    let zsh_marker = format!("DUSTTERM_ZSH_{nonce}");
    let posix_marker = format!("DUSTTERM_POSIX_{nonce}");
    let fish_marker = format!("DUSTTERM_FISH_{nonce}");
    let powershell_marker = format!("DUSTTERM_POWERSHELL_{nonce}");
    let posix_command = format!(
        "if [ -n \"${{BASH_VERSION-}}\" ]; then printf '%s\\n' '{bash_marker}'; elif [ -n \"${{ZSH_VERSION-}}\" ]; then printf '%s\\n' '{zsh_marker}'; else printf '%s\\n' '{posix_marker}'; fi"
    );
    let posix_deadline = if preferred_dialect == RemoteShellDialect::Posix {
        deadline
    } else {
        (tokio::time::Instant::now() + POSIX_SHELL_PROBE_TIMEOUT).min(deadline)
    };
    let posix_outcome = run_shell_probe_command(
        session,
        &posix_command,
        cancel,
        posix_deadline,
        cleanup_deadline,
    )
    .await?;
    let mut last_reason = posix_outcome.failure_reason();
    if let ShellProbeCommandOutcome::Output(output) = posix_outcome {
        if output_has_exact_marker(&output, &bash_marker) {
            return Ok(ShellProbeOutcome::Detected(DetectedShell {
                kind: RemoteShellKind::Bash,
                dialect: RemoteShellDialect::Posix,
            }));
        }
        if output_has_exact_marker(&output, &zsh_marker) {
            return Ok(ShellProbeOutcome::Detected(DetectedShell {
                kind: RemoteShellKind::Zsh,
                dialect: RemoteShellDialect::Posix,
            }));
        }
        if output_has_exact_marker(&output, &posix_marker) {
            return Ok(ShellProbeOutcome::Detected(DetectedShell {
                kind: RemoteShellKind::Other,
                dialect: RemoteShellDialect::Posix,
            }));
        }
    }

    if tokio::time::Instant::now() >= deadline {
        return Ok(ShellProbeOutcome::Unrecognized(last_reason));
    }
    let fish_command = format!("if set -q FISH_VERSION; printf '%s\\n' '{fish_marker}'; end");
    let fish_deadline = (tokio::time::Instant::now() + FALLBACK_SHELL_PROBE_TIMEOUT).min(deadline);
    let fish_outcome = run_shell_probe_command(
        session,
        &fish_command,
        cancel,
        fish_deadline,
        cleanup_deadline,
    )
    .await?;
    if let ShellProbeCommandOutcome::Output(output) = &fish_outcome
        && output_has_exact_marker(output, &fish_marker)
    {
        return Ok(ShellProbeOutcome::Detected(DetectedShell {
            kind: RemoteShellKind::Fish,
            dialect: RemoteShellDialect::Fish,
        }));
    }
    if last_reason == "non_zero_exit" || last_reason == "marker_not_found" {
        last_reason = fish_outcome.failure_reason();
    }
    if tokio::time::Instant::now() >= deadline {
        return Ok(ShellProbeOutcome::Unrecognized(last_reason));
    }
    let powershell_command =
        format!("if ($PSVersionTable) {{ [Console]::Out.WriteLine('{powershell_marker}') }}");
    let powershell_outcome = run_shell_probe_command(
        session,
        &powershell_command,
        cancel,
        deadline,
        cleanup_deadline,
    )
    .await?;
    if let ShellProbeCommandOutcome::Output(output) = &powershell_outcome
        && output_has_exact_marker(output, &powershell_marker)
    {
        Ok(ShellProbeOutcome::Detected(DetectedShell {
            kind: RemoteShellKind::PowerShell,
            dialect: RemoteShellDialect::PowerShell,
        }))
    } else {
        if last_reason == "non_zero_exit" || last_reason == "marker_not_found" {
            last_reason = powershell_outcome.failure_reason();
        }
        Ok(ShellProbeOutcome::Unrecognized(last_reason))
    }
}

async fn run_shell_probe_command(
    session: &Arc<RusshPeerSession>,
    command: &str,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
    cleanup_deadline: tokio::time::Instant,
) -> AppResult<ShellProbeCommandOutcome> {
    let handle = tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::cancelled("SSH shell probe cancelled")),
        result = tokio::time::timeout_at(deadline, session.handle.lock()) => match result {
            Ok(handle) => handle,
            Err(_) => return Ok(ShellProbeCommandOutcome::TimedOut),
        },
    };
    let mut channel = tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::cancelled("SSH shell probe cancelled")),
        result = tokio::time::timeout_at(deadline, handle.channel_open_session()) => match result {
            Ok(Ok(channel)) => channel,
            Ok(Err(_)) => return Ok(ShellProbeCommandOutcome::ChannelFailed),
            Err(_) => return Ok(ShellProbeCommandOutcome::TimedOut),
        },
    };
    drop(handle);
    let request = tokio::select! {
        _ = cancel.cancelled() => {
            close_probe_channel(&mut channel, cleanup_deadline).await;
            return Err(AppError::cancelled("SSH shell probe cancelled"));
        }
        result = tokio::time::timeout_at(deadline, channel.exec(true, command.as_bytes().to_vec())) => result,
    };
    match request {
        Ok(Ok(())) => {}
        Ok(Err(_)) => {
            close_probe_channel(&mut channel, cleanup_deadline).await;
            return Ok(ShellProbeCommandOutcome::ChannelFailed);
        }
        Err(_) => {
            close_probe_channel(&mut channel, cleanup_deadline).await;
            return Ok(ShellProbeCommandOutcome::TimedOut);
        }
    }

    let mut accepted = false;
    let mut exit_code = None;
    let mut saw_signal = false;
    let mut output = Vec::new();
    let mut total_bytes = 0usize;
    let mut exit_received = false;
    let mut eof_received = false;
    let mut remote_closed = false;
    loop {
        let message = tokio::select! {
            _ = cancel.cancelled() => {
                close_probe_channel(&mut channel, cleanup_deadline).await;
                return Err(AppError::cancelled("SSH shell probe cancelled"));
            }
            result = tokio::time::timeout_at(deadline, channel.wait()) => match result {
                Ok(message) => message,
                Err(_) => {
                    close_probe_channel(&mut channel, cleanup_deadline).await;
                    return Ok(ShellProbeCommandOutcome::TimedOut);
                }
            },
        };
        match message {
            Some(ChannelMsg::Success) => accepted = true,
            Some(ChannelMsg::Failure) => {
                close_probe_channel(&mut channel, cleanup_deadline).await;
                return Ok(ShellProbeCommandOutcome::Rejected);
            }
            Some(ChannelMsg::Data { data }) => {
                total_bytes = total_bytes.saturating_add(data.len());
                if total_bytes > MAX_SHELL_PROBE_OUTPUT_BYTES {
                    close_probe_channel(&mut channel, cleanup_deadline).await;
                    return Ok(ShellProbeCommandOutcome::OutputLimitExceeded);
                }
                output.extend_from_slice(&data);
            }
            Some(ChannelMsg::ExtendedData { data, .. }) => {
                total_bytes = total_bytes.saturating_add(data.len());
                if total_bytes > MAX_SHELL_PROBE_OUTPUT_BYTES {
                    close_probe_channel(&mut channel, cleanup_deadline).await;
                    return Ok(ShellProbeCommandOutcome::OutputLimitExceeded);
                }
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => {
                exit_code = Some(exit_status);
                exit_received = true;
            }
            Some(ChannelMsg::ExitSignal { .. }) => {
                saw_signal = true;
                exit_received = true;
            }
            Some(ChannelMsg::Close) | None => {
                remote_closed = true;
                break;
            }
            Some(ChannelMsg::Eof) => {
                eof_received = true;
            }
            Some(_) => {}
        }
        if accepted && exit_received && eof_received {
            break;
        }
    }
    if !remote_closed {
        close_probe_channel(&mut channel, cleanup_deadline).await;
    }
    if !accepted || !exit_received || exit_code != Some(0) || saw_signal {
        return Ok(ShellProbeCommandOutcome::NonZeroExit);
    }
    Ok(ShellProbeCommandOutcome::Output(output))
}

async fn close_probe_channel(channel: &mut russh::Channel<Msg>, deadline: tokio::time::Instant) {
    let close_deadline = (tokio::time::Instant::now() + SHELL_PROBE_CLOSE_TIMEOUT).min(deadline);
    if tokio::time::Instant::now() < close_deadline {
        let _ = tokio::time::timeout_at(close_deadline, channel.close()).await;
    }
}

fn output_has_exact_marker(output: &[u8], marker: &str) -> bool {
    output.split(|byte| *byte == b'\n').any(|line| {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        line == marker.as_bytes()
    })
}

pub(super) struct RusshPeer {
    pub(super) host_id: HostId,
    pub(super) capabilities: ConnectionCapabilities,
    pub(super) shell_dialect: RemoteShellDialect,
    shell_kind: RemoteShellKind,
    operation_timeout: Duration,
    target: Arc<RusshPeerSession>,
    forward_router: Arc<ForwardRouter>,
    closing: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    close_lock: Arc<Mutex<()>>,
    shutdown: CancellationToken,
    lifetime_owner: Arc<RusshPeerLifetimeOwner>,
}

struct RusshPeerSession {
    handle: Mutex<Handle<RusshHandler>>,
    endpoint: HostEndpoint,
    disconnected: AtomicBool,
    disconnect_requested: AtomicBool,
    transport_cancel: CancellationToken,
    agent: StdMutex<Option<Arc<agent_forward::AgentForward>>>,
    /// Whether the server has SFTP. Empty until it is known.
    has_sftp: OnceCell<bool>,
}

#[derive(Debug)]
struct LocalSshTransportCancelled;

impl std::fmt::Display for LocalSshTransportCancelled {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SSH transport was cancelled locally")
    }
}

impl std::error::Error for LocalSshTransportCancelled {}

fn local_ssh_transport_cancelled_error() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, LocalSshTransportCancelled)
}

struct CancellablePeerStream {
    inner: Box<dyn AsyncDuplex>,
    cancel: CancellationToken,
    cancel_wait: Pin<Box<dyn Future<Output = ()> + Send>>,
    cancelled: bool,
}

impl CancellablePeerStream {
    fn new(inner: Box<dyn AsyncDuplex>, cancel: CancellationToken) -> Self {
        Self {
            inner,
            cancel_wait: Box::pin(cancel.clone().cancelled_owned()),
            cancel,
            cancelled: false,
        }
    }

    fn poll_cancelled(&mut self, context: &mut Context<'_>) -> bool {
        if self.cancelled || self.cancel.is_cancelled() {
            self.cancelled = true;
            return true;
        }
        if self.cancel_wait.as_mut().poll(context).is_ready() {
            self.cancelled = true;
            return true;
        }
        false
    }
}

impl AsyncRead for CancellablePeerStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.poll_cancelled(context) {
            return Poll::Ready(Err(local_ssh_transport_cancelled_error()));
        }
        Pin::new(&mut self.inner).poll_read(context, buffer)
    }
}

impl AsyncWrite for CancellablePeerStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.poll_cancelled(context) {
            return Poll::Ready(Err(local_ssh_transport_cancelled_error()));
        }
        Pin::new(&mut self.inner).poll_write(context, buffer)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.poll_cancelled(context) {
            return Poll::Ready(Err(local_ssh_transport_cancelled_error()));
        }
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.poll_cancelled(context) {
            return Poll::Ready(Err(local_ssh_transport_cancelled_error()));
        }
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}

#[async_trait]
impl RemoteConnectionHandle for RusshPeer {
    fn host_id(&self) -> &HostId {
        &self.host_id
    }

    fn capabilities(&self) -> ConnectionCapabilities {
        self.capabilities
    }

    fn shell_dialect(&self) -> RemoteShellDialect {
        self.shell_dialect
    }

    fn shell_kind(&self) -> RemoteShellKind {
        self.shell_kind
    }

    fn is_alive(&self) -> bool {
        if self.closing.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire) {
            return false;
        }
        !self.target.disconnected.load(Ordering::Acquire)
            && !self.target.transport_cancel.is_cancelled()
            && self
                .target
                .handle
                .try_lock()
                .map_or(true, |handle| !handle.is_closed())
    }

    async fn open_terminal(
        &self,
        request: TerminalOpenRequest,
        cancel: CancellationToken,
    ) -> AppResult<SessionTransport> {
        self.ensure_open()?;
        let login_message = self.login_message(&request, &cancel).await?;
        let mut channel = self.open_session_channel(&cancel).await?;
        let agent = self
            .target
            .agent
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        let grant = if let Some(agent) = agent {
            let sent = tokio::select! {
                _ = self.shutdown.cancelled() => Err(AppError::cancelled("SSH lease is closing")),
                _ = cancel.cancelled() => Err(AppError::cancelled("The SSH Agent forwarding request was cancelled")),
                result = tokio::time::timeout(self.operation_timeout, channel.agent_forward(true)) => match result {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(error)) => Err(russh_error("Sending the SSH Agent forwarding request failed", error)),
                    Err(_) => Err(AppError::timeout("SSH Agent forwarding request")),
                },
            };
            if let Err(error) = sent {
                close_channel_best_effort(&mut channel).await;
                return Err(error);
            }
            await_agent_forward_reply(
                &mut channel,
                &cancel,
                &self.shutdown,
                self.operation_timeout,
            )
            .await?;
            match agent.arm() {
                Some(grant) => Some(grant),
                None => {
                    close_channel_best_effort(&mut channel).await;
                    return Err(AppError::cancelled("SSH Agent forwarding is closing"));
                }
            }
        } else {
            None
        };
        let result = make_ssh_terminal_transport(
            channel,
            request,
            login_message,
            self.shell_dialect,
            self.shell_kind,
            self.operation_timeout,
            SshTerminalOwner {
                peer: Arc::new(self.clone_for_channel()),
                agent_grant: grant.clone(),
            },
            cancel,
        )
        .await;
        match result {
            Ok(transport) => Ok(transport),
            Err(error) => {
                if let Some(grant) = grant {
                    let deadline = tokio::time::Instant::now() + CLOSE_OPERATION_TIMEOUT;
                    if let Err(cleanup) = grant.close_until(deadline).await {
                        return Err(error.with_source(cleanup));
                    }
                }
                Err(error)
            }
        }
    }

    async fn exec_stream(
        &self,
        request: dustterm_application::connections::ExecRequest,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        let command =
            encode_exec_command(&request, self.shell_dialect).map_err(exec_encoding_error)?;
        self.open_exec_stream(command, cancel).await
    }

    async fn exec_shell(
        &self,
        request: ShellScriptRequest,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        let command =
            encode_shell_script(&request, self.shell_dialect).map_err(exec_encoding_error)?;
        self.open_exec_stream(command, cancel).await
    }

    async fn open_sftp(
        &self,
        _request: OpenSftpRequest,
        cancel: CancellationToken,
    ) -> AppResult<SftpChannelHandle> {
        let known = self.target.has_sftp.get().copied();
        if known == Some(false) {
            return Ok(self.open_sftp_over_shell());
        }
        if known.is_none() && self.forward_router.is_dropbear.load(Ordering::Acquire) {
            let found =
                self.sftp_server_answers(&cancel).await? || !self.has_file_commands(&cancel).await?;
            let _ = self.target.has_sftp.set(found);
            if !found {
                return Ok(self.open_sftp_over_shell());
            }
        }
        match self.open_sftp_subsystem(&cancel).await {
            Err(error)
                if matches!(error, AppError::CapabilityNotSupported { .. })
                    && self.has_file_commands(&cancel).await? =>
            {
                Ok(self.open_sftp_over_shell())
            }
            result => result,
        }
    }

    async fn open_tunnel(
        &self,
        request: TunnelRequest,
        cancel: CancellationToken,
    ) -> AppResult<TunnelChannelHandle> {
        validate_tunnel_endpoint(&request.destination)?;
        let deadline = tokio::time::Instant::now() + self.operation_timeout;
        let channel = {
            let handle = tokio::select! {
                biased;
                _ = self.shutdown.cancelled() => return Err(AppError::cancelled("SSH lease is closing")),
                _ = cancel.cancelled() => return Err(AppError::cancelled("The SSH tunnel request was cancelled")),
                result = tokio::time::timeout_at(deadline, self.target.handle.lock()) => match result {
                    Ok(handle) => handle,
                    Err(_) => return Err(AppError::timeout("SSH tunnel channel")),
                },
            };
            self.ensure_open()?;
            if tokio::time::Instant::now() >= deadline {
                return Err(AppError::timeout("SSH tunnel channel"));
            }
            tokio::select! {
                biased;
                _ = self.shutdown.cancelled() => return Err(AppError::cancelled("SSH lease is closing")),
                _ = cancel.cancelled() => return Err(AppError::cancelled("The SSH tunnel request was cancelled")),
                result = tokio::time::timeout_at(deadline, handle.channel_open_direct_tcpip(request.destination.host.clone(), u32::from(request.destination.port), "127.0.0.1", 0)) => match result {
                    Ok(Ok(channel)) => channel,
                    Ok(Err(error)) => return Err(russh_error("Opening the SSH direct-tcpip channel failed", error)),
                    Err(_) => return Err(AppError::timeout("SSH tunnel channel")),
                },
            }
        };
        let stream = OwnedPeerStream::new(
            Box::new(channel.into_stream()),
            Arc::new(self.clone_for_channel()),
        );
        Ok(TunnelChannelHandle::new(Box::new(stream)))
    }

    async fn request_remote_forward(
        &self,
        request: dustterm_application::connections::RemoteForwardRequest,
        cancel: CancellationToken,
    ) -> AppResult<RemoteForwardHandle> {
        if request.bind_host.trim().is_empty() || request.bind_host.chars().any(char::is_control) {
            return Err(AppError::invalid(
                "SSH remote-forward bind address is invalid",
            ));
        }
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("The SSH remote-forward request was cancelled"));
        }
        self.ensure_open()?;
        let (sender, receiver) = mpsc::channel(16);
        if request.bind_port == 0 {
            self.forward_router.register_pending(sender.clone())?;
        } else {
            self.forward_router
                .register(u32::from(request.bind_port), sender.clone())?;
        }
        let deadline = tokio::time::Instant::now() + self.operation_timeout;
        let port = {
            let handle = tokio::select! {
                biased;
                _ = self.shutdown.cancelled() => {
                    self.forward_router.remove_request(request.bind_port);
                    return Err(AppError::cancelled("SSH lease is closing"));
                }
                _ = cancel.cancelled() => {
                    self.forward_router.remove_request(request.bind_port);
                    return Err(AppError::cancelled("The SSH remote-forward request was cancelled"));
                }
                result = tokio::time::timeout_at(deadline, self.target.handle.lock()) => match result {
                    Ok(handle) => handle,
                    Err(_) => {
                        self.forward_router.remove_request(request.bind_port);
                        return Err(AppError::timeout("SSH remote-forward"));
                    }
                },
            };
            if let Err(error) = self.ensure_open() {
                self.forward_router.remove_request(request.bind_port);
                return Err(error);
            }
            if tokio::time::Instant::now() >= deadline {
                self.forward_router.remove_request(request.bind_port);
                return Err(AppError::timeout("SSH remote-forward"));
            }
            let result = tokio::select! {
                biased;
                _ = self.shutdown.cancelled() => Err(RemoteForwardRequestFailure::Unknown(AppError::cancelled("SSH lease is closing"))),
                _ = cancel.cancelled() => Err(RemoteForwardRequestFailure::Unknown(AppError::cancelled("The SSH remote-forward request was cancelled"))),
                result = tokio::time::timeout_at(deadline, handle.tcpip_forward(request.bind_host.clone(), u32::from(request.bind_port))) => match result {
                    Ok(Ok(port)) => Ok(port),
                    Ok(Err(error)) => {
                        let definitive = is_definitive_remote_forward_request_failure(&error);
                        let error = russh_error("The SSH remote-forward request failed", error);
                        Err(if definitive {
                            RemoteForwardRequestFailure::Definitive(error)
                        } else {
                            RemoteForwardRequestFailure::Unknown(error)
                        })
                    },
                    Err(_) => Err(RemoteForwardRequestFailure::Unknown(AppError::timeout("SSH remote-forward"))),
                },
            };
            match result {
                Ok(port) => port,
                Err(RemoteForwardRequestFailure::Definitive(error)) => {
                    self.forward_router.remove_request(request.bind_port);
                    return Err(error);
                }
                Err(RemoteForwardRequestFailure::Unknown(error)) => {
                    drop(handle);
                    self.isolate_unknown_remote_forward_setup(
                        &request.bind_host,
                        request.bind_port,
                    )
                    .await;
                    return Err(error);
                }
            }
        };
        let bind_port = match effective_remote_forward_port(request.bind_port, port) {
            Ok(bind_port) => bind_port,
            Err(error) => {
                self.isolate_unknown_remote_forward_setup(&request.bind_host, request.bind_port)
                    .await;
                return Err(error);
            }
        };
        if request.bind_port == 0
            && let Err(error) = self
                .forward_router
                .promote_pending(u32::from(bind_port), sender)
        {
            self.cancel_remote_forward_best_effort(request.bind_host.clone(), u32::from(bind_port))
                .await;
            return Err(error);
        }
        Ok(RemoteForwardHandle::new(Box::new(
            RusshRemoteForwardListener {
                session: Arc::clone(&self.target),
                router: Arc::clone(&self.forward_router),
                receiver,
                bind_host: request.bind_host,
                bind_port,
                closed: false,
                peer: Arc::new(self.clone_for_channel()),
                operation_timeout: self.operation_timeout,
            },
        )))
    }

    async fn close_until(&self, deadline: tokio::time::Instant, reason: &str) -> AppResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        self.closing.store(true, Ordering::Release);
        self.shutdown.cancel();
        let now = tokio::time::Instant::now();
        let remaining = deadline.saturating_duration_since(now);
        if remaining.is_zero() {
            self.cancel_session_transports();
            return Err(AppError::timeout("SSH lease close deadline"));
        }
        let force_close_budget = (remaining / 2).min(Duration::from_millis(500));
        let graceful_deadline = deadline - force_close_budget;
        let _close_guard =
            match tokio::time::timeout_at(graceful_deadline, self.close_lock.lock()).await {
                Ok(guard) => guard,
                Err(_) => {
                    self.cancel_session_transports();
                    return Err(AppError::timeout("SSH lease close lock"));
                }
            };
        if self.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        self.forward_router.clear();
        let mut first_error = None;
        if !self.target.disconnected.load(Ordering::Acquire) {
            first_error =
                disconnect_one_session_until(&self.target, reason, graceful_deadline, deadline)
                    .await
                    .err();
        }
        if self.target.disconnected.load(Ordering::Acquire) {
            self.closed.store(true, Ordering::Release);
            self.lifetime_owner.mark_closed();
        }
        if !self.closed.load(Ordering::Acquire) && tokio::time::Instant::now() >= deadline {
            self.cancel_session_transports();
        }
        if let Some(error) = first_error {
            Err(error)
        } else if self.closed.load(Ordering::Acquire) {
            Ok(())
        } else {
            Err(AppError::timeout("SSH lease task shutdown"))
        }
    }
}

impl RusshPeer {
    /// The message of the day and the last login; without an answer the terminal opens anyway.
    async fn login_message(
        &self,
        request: &TerminalOpenRequest,
        cancel: &CancellationToken,
    ) -> AppResult<Vec<u8>> {
        if request.command.is_some() || request.program.is_some() {
            return Ok(Vec::new());
        }
        let Some(command) =
            crate::shell_integration::login_message_command(self.shell_kind, request.plain_shell)
        else {
            return Ok(Vec::new());
        };
        let deadline = tokio::time::Instant::now() + LOGIN_MESSAGE_TIMEOUT.min(self.operation_timeout);
        let cleanup_deadline = deadline + SHELL_PROBE_CLOSE_TIMEOUT;
        let outcome =
            run_shell_probe_command(&self.target, &command, cancel, deadline, cleanup_deadline)
                .await?;
        Ok(match outcome {
            ShellProbeCommandOutcome::Output(output) => output,
            _ => Vec::new(),
        })
    }

    fn cancel_session_transports(&self) {
        let session = &self.target;
        session.transport_cancel.cancel();
        if let Some(agent) = session
            .agent
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .as_ref()
        {
            agent.cancel();
        }
    }

    fn clone_for_channel(&self) -> Self {
        Self {
            host_id: self.host_id.clone(),
            capabilities: self.capabilities,
            shell_dialect: self.shell_dialect,
            shell_kind: self.shell_kind,
            operation_timeout: self.operation_timeout,
            target: Arc::clone(&self.target),
            forward_router: Arc::clone(&self.forward_router),
            closing: Arc::clone(&self.closing),
            closed: Arc::clone(&self.closed),
            close_lock: Arc::clone(&self.close_lock),
            shutdown: self.shutdown.clone(),
            lifetime_owner: Arc::clone(&self.lifetime_owner),
        }
    }

    async fn open_sftp_subsystem(&self, cancel: &CancellationToken) -> AppResult<SftpChannelHandle> {
        let mut channel = self.open_session_channel(cancel).await?;
        tokio::select! {
            _ = cancel.cancelled() => { close_channel_best_effort(&mut channel).await; return Err(AppError::cancelled("The SSH SFTP request was cancelled")); }
            result = tokio::time::timeout(self.operation_timeout, channel.request_subsystem(true, "sftp")) => match result {
                Ok(Ok(())) => {},
                Ok(Err(error)) => { close_channel_best_effort(&mut channel).await; return Err(russh_error("Sending the SSH SFTP subsystem request failed", error)); },
                Err(_) => { close_channel_best_effort(&mut channel).await; return Err(AppError::timeout("SSH SFTP subsystem request send")); },
            },
        }
        let (channel, initial_data) =
            await_subsystem_reply(channel, cancel, self.operation_timeout).await?;
        let stream = PrefixedPeerStream::new(
            Box::new(channel.into_stream()),
            initial_data,
            Arc::new(self.clone_for_channel()),
        );
        Ok(SftpChannelHandle::new(Box::new(stream)))
    }

    /// Opens SFTP and waits for an answer to its first message.
    ///
    /// Dropbear agrees to SFTP before it looks for the program that does it. On OpenWrt that
    /// program is missing, so the channel just ends.
    async fn sftp_server_answers(&self, cancel: &CancellationToken) -> AppResult<bool> {
        /// SSH_FXP_INIT for version 3.
        const HELLO: [u8; 9] = [0, 0, 0, 5, 1, 0, 0, 0, 3];
        let mut stream = self.open_sftp_subsystem(cancel).await?;
        let mut answer = [0; 1];
        let exchange = async {
            stream.write_all(&HELLO).await?;
            stream.flush().await?;
            stream.read(&mut answer).await
        };
        tokio::select! {
            _ = cancel.cancelled() => Err(AppError::cancelled("The SSH SFTP request was cancelled")),
            result = tokio::time::timeout(self.operation_timeout, exchange) => match result {
                // A failed write means that the channel has ended already.
                Ok(read) => Ok(read.is_ok_and(|bytes| bytes > 0)),
                Err(_) => Err(AppError::timeout("SSH SFTP answer")),
            },
        }
    }

    /// Whether files can be reached with commands instead. Some devices have no usual shell.
    async fn has_file_commands(&self, cancel: &CancellationToken) -> AppResult<bool> {
        let mut command = self
            .open_exec_stream(sftp_over_shell::CHECK_COMMAND.to_owned(), cancel.child_token())
            .await?;
        let mut success = false;
        while let Some(event) = command.next_event().await? {
            if let CommandEvent::Exited { code, .. } = event {
                success = code == Some(0);
            }
        }
        if success {
            tracing::info!("The server has no SFTP; its files are reached with shell commands");
        }
        Ok(success)
    }

    fn open_sftp_over_shell(&self) -> SftpChannelHandle {
        let _ = self.target.has_sftp.set(false);
        sftp_over_shell::open(Arc::new(self.clone_for_channel()))
    }

    async fn open_exec_stream(
        &self,
        command: String,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        validate_tunnel_target(&self.target.endpoint)?;
        let mut channel = self.open_session_channel(&cancel).await?;
        tokio::select! {
            _ = cancel.cancelled() => { close_channel_best_effort(&mut channel).await; return Err(AppError::cancelled("The SSH exec request was cancelled")); }
            result = tokio::time::timeout(self.operation_timeout, channel.exec(true, command.into_bytes())) => match result {
                Ok(Ok(())) => {},
                Ok(Err(error)) => { close_channel_best_effort(&mut channel).await; return Err(russh_error("Sending the SSH exec request failed", error)); },
                Err(_) => { close_channel_best_effort(&mut channel).await; return Err(AppError::timeout("SSH exec request send")); },
            },
        }
        let (channel, initial_events) =
            await_session_request_reply(channel, &cancel, self.operation_timeout).await?;
        let (reader, writer) = channel.split();
        let pump_cancel = cancel.child_token();
        Ok(command_stream::from_channel(
            reader,
            writer,
            Arc::new(self.clone_for_channel()),
            pump_cancel,
            initial_events,
        ))
    }

    async fn open_session_channel(
        &self,
        cancel: &CancellationToken,
    ) -> AppResult<russh::Channel<Msg>> {
        let deadline = tokio::time::Instant::now() + self.operation_timeout;
        let handle = tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => return Err(AppError::cancelled("SSH lease is closing")),
            _ = cancel.cancelled() => return Err(AppError::cancelled("The SSH session channel request was cancelled")),
            result = tokio::time::timeout_at(deadline, self.target.handle.lock()) => match result {
                Ok(handle) => handle,
                Err(_) => return Err(AppError::timeout("SSH session channel")),
            },
        };
        self.ensure_open()?;
        if tokio::time::Instant::now() >= deadline {
            return Err(AppError::timeout("SSH session channel"));
        }
        tokio::select! {
            biased;
            _ = self.shutdown.cancelled() => Err(AppError::cancelled("SSH lease is closing")),
            _ = cancel.cancelled() => Err(AppError::cancelled("The SSH session channel request was cancelled")),
            result = tokio::time::timeout_at(deadline, handle.channel_open_session()) => match result {
                Ok(Ok(channel)) => Ok(channel),
                Ok(Err(error)) => Err(russh_error("Opening the SSH session channel failed", error)),
                Err(_) => Err(AppError::timeout("SSH session channel")),
            },
        }
    }

    fn ensure_open(&self) -> AppResult<()> {
        if self.closing.load(Ordering::Acquire) || self.closed.load(Ordering::Acquire) {
            Err(AppError::conflict("SSH connection lease is closed"))
        } else {
            Ok(())
        }
    }

    async fn isolate_unknown_remote_forward_setup(&self, address: &str, requested_port: u16) {
        self.forward_router.retain_unknown_request(requested_port);
        if requested_port != 0
            && self
                .cancel_remote_forward_best_effort(address.to_owned(), u32::from(requested_port))
                .await
        {
            self.forward_router.confirm_cancel(requested_port);
        }
    }

    async fn cancel_remote_forward_best_effort(&self, address: String, port: u32) -> bool {
        let result = tokio::time::timeout(CLOSE_OPERATION_TIMEOUT, async {
            self.target
                .handle
                .lock()
                .await
                .cancel_tcpip_forward(address, port)
                .await
        })
        .await;
        matches!(result, Ok(Ok(())))
    }
}

enum RemoteForwardRequestFailure {
    Definitive(AppError),
    Unknown(AppError),
}

#[derive(Default)]
struct ForwardRouter {
    state: StdMutex<ForwardRouterState>,
    host_key_policy: SshHostKeyPolicy,
    agent: Option<Arc<agent_forward::AgentForward>>,
    is_dropbear: AtomicBool,
}

#[derive(Default)]
struct ForwardRouterState {
    senders: HashMap<u16, mpsc::Sender<russh::Channel<Msg>>>,
    retired: HashSet<u16>,
    pending: Option<mpsc::Sender<russh::Channel<Msg>>>,
    pending_blocked: bool,
}

#[async_trait]
impl ShellRunner for RusshPeer {
    async fn start(
        &self,
        command: String,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        self.open_exec_stream(command, cancel).await
    }
}

impl ForwardRouter {
    fn register(&self, port: u32, sender: mpsc::Sender<russh::Channel<Msg>>) -> AppResult<()> {
        let port = checked_remote_forward_route_port(port)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.senders.contains_key(&port) || state.retired.contains(&port) {
            return Err(AppError::conflict(
                "SSH remote-forward port is already registered",
            ));
        }
        state.senders.insert(port, sender);
        Ok(())
    }

    fn register_pending(&self, sender: mpsc::Sender<russh::Channel<Msg>>) -> AppResult<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.pending_blocked {
            return Err(AppError::conflict(UNKNOWN_DYNAMIC_REMOTE_FORWARD_MESSAGE));
        }
        if state.pending.is_some() {
            return Err(AppError::conflict(
                "SSH dynamic remote-forward request is already pending",
            ));
        }
        state.pending = Some(sender);
        Ok(())
    }

    fn promote_pending(
        &self,
        port: u32,
        sender: mpsc::Sender<russh::Channel<Msg>>,
    ) -> AppResult<()> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.pending = None;
        let port = checked_remote_forward_route_port(port)?;
        if state.pending_blocked {
            return Err(AppError::conflict(UNKNOWN_DYNAMIC_REMOTE_FORWARD_MESSAGE));
        }
        if state.senders.contains_key(&port) || state.retired.contains(&port) {
            return Err(AppError::conflict(
                "SSH remote-forward port is already registered",
            ));
        }
        state.senders.insert(port, sender);
        Ok(())
    }

    fn retire(&self, port: u32) -> AppResult<()> {
        let port = checked_remote_forward_route_port(port)?;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.senders.remove(&port);
        state.retired.insert(port);
        Ok(())
    }

    fn confirm_cancel(&self, port: u16) {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .retired
            .remove(&port);
    }

    fn remove_request(&self, requested_port: u16) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if requested_port == 0 {
            state.pending = None;
        } else {
            state.senders.remove(&requested_port);
        }
    }

    fn retain_unknown_request(&self, requested_port: u16) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if requested_port == 0 {
            state.pending = None;
            state.pending_blocked = true;
        } else {
            state.senders.remove(&requested_port);
            state.retired.insert(requested_port);
        }
    }

    fn clear(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.senders.clear();
        state.retired.clear();
        state.pending = None;
        state.pending_blocked = false;
    }

    fn sender(&self, port: u32) -> Option<mpsc::Sender<russh::Channel<Msg>>> {
        let port = checked_remote_forward_route_port(port).ok()?;
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(sender) = state.senders.get(&port) {
            return Some(sender.clone());
        }
        if state.retired.contains(&port) || state.pending_blocked {
            return None;
        }
        state.pending.clone()
    }
}

fn is_definitive_remote_forward_request_failure(error: &russh::Error) -> bool {
    matches!(error, russh::Error::SendError)
}

fn checked_remote_forward_route_port(port: u32) -> AppResult<u16> {
    u16::try_from(port)
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| AppError::invalid("SSH remote-forward route port is invalid"))
}

fn effective_remote_forward_port(requested_port: u16, returned_port: u32) -> AppResult<u16> {
    let effective_port = if requested_port == 0 {
        returned_port
    } else if returned_port == 0 || returned_port == u32::from(requested_port) {
        u32::from(requested_port)
    } else {
        return Err(AppError::infrastructure(
            "SSH server returned a different remote-forward port",
        ));
    };
    if effective_port == 0 || effective_port > u32::from(u16::MAX) {
        return Err(AppError::infrastructure(
            "SSH server returned an invalid remote-forward port",
        ));
    }
    u16::try_from(effective_port)
        .map_err(|_| AppError::infrastructure("SSH server returned an invalid remote-forward port"))
}

struct RusshHandler {
    endpoint: HostEndpoint,
    known_hosts: Arc<dyn KnownHostsRepository>,
    decision_error: Arc<StdMutex<Option<AppError>>>,
    forward_router: Arc<ForwardRouter>,
}

impl client::Handler for RusshHandler {
    type Error = russh::Error;

    async fn kex_done(
        &mut self,
        _shared_secret: Option<&[u8]>,
        _names: &russh::Names,
        session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let name = session.remote_sshid().to_ascii_lowercase();
        self.forward_router.is_dropbear.store(
            name.windows(8).any(|part| part == b"dropbear"),
            Ordering::Release,
        );
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        server_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let key = server_key.public_key();
        let fingerprint = key.fingerprint(russh::keys::HashAlg::Sha256).to_string();
        let algorithm = key.algorithm().to_string();
        let public_key_openssh = match key.to_openssh() {
            Ok(public_key) => public_key,
            Err(error) => {
                *self
                    .decision_error
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) =
                    Some(AppError::infrastructure_with_source(
                        "SSH host key serialization failed",
                        error,
                    ));
                return Ok(false);
            }
        };
        let identity = HostKeyIdentity {
            algorithm,
            fingerprint_sha256: fingerprint,
            public_key_openssh,
        };
        // Both policies check the stored key before any credential is sent. They differ only for a
        // server seen for the first time: Strict asks, AutoTrust remembers the key.
        let mut status = self
            .known_hosts
            .inspect_strict(&self.endpoint, &identity)
            .await;
        if matches!(status, Ok(HostKeyStatus::Unknown))
            && self.forward_router.host_key_policy == SshHostKeyPolicy::AutoTrust
        {
            match self
                .known_hosts
                .record_unknown(&self.endpoint, &identity)
                .await
            {
                Ok(()) => return Ok(true),
                Err(error) => {
                    tracing::warn!(
                        error = %error,
                        "Recording the host key in SSH known_hosts failed"
                    );
                    // Another connection may have stored a different key in the meantime.
                    status = self
                        .known_hosts
                        .inspect_strict(&self.endpoint, &identity)
                        .await;
                    if matches!(status, Ok(HostKeyStatus::Unknown)) {
                        return Ok(true);
                    }
                }
            }
        }
        let error = match status {
            Ok(HostKeyStatus::Known) => return Ok(true),
            Ok(HostKeyStatus::Unknown) => AppError::infrastructure_with_source(
                "The SSH host key is unknown; check the fingerprint and confirm trust",
                UnknownHostKey {
                    endpoint: self.endpoint.clone(),
                    identity,
                },
            ),
            Ok(HostKeyStatus::Changed {
                previous_fingerprint_sha256,
            }) => AppError::infrastructure_with_source(
                "The SSH host key changed and the connection was refused; verify the server's identity",
                ChangedHostKey {
                    endpoint: self.endpoint.clone(),
                    identity,
                    previous_fingerprint_sha256,
                },
            ),
            Err(error) => AppError::infrastructure_with_source(
                "Reading SSH known_hosts failed; the strict check refused the connection",
                error,
            ),
        };
        *self
            .decision_error
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(error);
        Ok(false)
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: russh::Channel<Msg>,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        if let Some(agent) = &self.forward_router.agent {
            agent.accept(channel, reply);
        } else {
            drop(reply);
        }
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<Msg>,
        _connected_address: &str,
        connected_port: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut russh::client::Session,
    ) -> Result<(), Self::Error> {
        if let Some(sender) = self.forward_router.sender(connected_port) {
            match sender.try_reserve() {
                Ok(permit) => {
                    reply.accept().await;
                    permit.send(channel);
                }
                Err(_) => {
                    reply
                        .reject(russh::ChannelOpenFailure::ResourceShortage)
                        .await;
                }
            }
        } else {
            reply
                .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
        }
        Ok(())
    }
}

impl Drop for RusshHandler {
    fn drop(&mut self) {
        if let Some(agent) = &self.forward_router.agent {
            agent.cancel();
        }
    }
}

#[derive(Clone)]
struct PeerSpec {
    endpoint: HostEndpoint,
    authentication: Option<SshAuthentication>,
}

struct PeerConnectionContext {
    forward_router: Arc<ForwardRouter>,
    pending_cleanup: Arc<PendingRusshCleanup>,
    reservation: Arc<RusshCleanupReservation>,
}

fn uses_saved_secret(authentication: &SshAuthentication) -> bool {
    match authentication {
        SshAuthentication::Password { .. } => true,
        SshAuthentication::PrivateKey {
            secret, passphrase, ..
        } => secret.is_some() || passphrase.is_some(),
        SshAuthentication::Agent | SshAuthentication::NoAuth => false,
    }
}

async fn connect_route(
    profile: &HostConnectionProfile,
    dependencies: &RusshRemoteConnectionDependencies,
    forward_router: Arc<ForwardRouter>,
    pending_cleanup: Arc<PendingRusshCleanup>,
    reservation: Arc<RusshCleanupReservation>,
    cancel: &CancellationToken,
) -> AppResult<Arc<RusshPeerSession>> {
    let spec = peer_spec(profile)?;
    if spec.authentication.as_ref().is_some_and(uses_saved_secret) {
        dependencies.credentials.unlock(cancel).await?;
    }
    let stream = connect_tcp(&spec.endpoint, profile.connect_timeout_ms, cancel).await?;
    if cancel.is_cancelled() {
        return Err(AppError::cancelled("SSH connection route cancelled"));
    }
    let authentication = spec
        .authentication
        .clone()
        .ok_or_else(|| AppError::invalid("SSH peer has no authentication method"))?;
    // The guard hands the session over for cleanup when this future is dropped midway.
    let mut guard = SessionSetGuard::new(Arc::clone(&pending_cleanup), Arc::clone(&reservation));
    let session = connect_peer(
        profile,
        dependencies,
        spec,
        stream,
        PeerConnectionContext {
            forward_router,
            pending_cleanup: Arc::clone(&pending_cleanup),
            reservation: Arc::clone(&reservation),
        },
        cancel,
    )
    .await?;
    guard.push(Arc::clone(&session));
    if let Err(error) = authenticate_peer(
        &session,
        &authentication,
        dependencies.credentials.as_ref(),
        cancel,
        profile.connect_timeout_ms,
    )
    .await
    {
        let _ = disconnect_sessions(
            guard.sessions(),
            &pending_cleanup,
            &reservation,
            "Dustterm SSH peer authentication failed",
        )
        .await;
        return Err(error);
    }
    guard.into_sessions();
    Ok(session)
}

async fn connect_peer(
    profile: &HostConnectionProfile,
    dependencies: &RusshRemoteConnectionDependencies,
    spec: PeerSpec,
    stream: Box<dyn AsyncDuplex>,
    context: PeerConnectionContext,
    cancel: &CancellationToken,
) -> AppResult<Arc<RusshPeerSession>> {
    let PeerConnectionContext {
        forward_router,
        pending_cleanup,
        reservation,
    } = context;
    let transport_cancel = CancellationToken::new();
    let stream: Box<dyn AsyncDuplex> =
        Box::new(CancellablePeerStream::new(stream, transport_cancel.clone()));
    let decision_error = Arc::new(StdMutex::new(None));
    let agent = forward_router.agent.clone();
    let handler = RusshHandler {
        endpoint: spec.endpoint.clone(),
        known_hosts: Arc::clone(&dependencies.known_hosts),
        decision_error: Arc::clone(&decision_error),
        forward_router,
    };
    let mut config = russh::client::Config::default();
    config.nodelay = true;
    config.keepalive_interval = profile
        .keepalive_interval_ms
        .filter(|ms| *ms > 0)
        .map(Duration::from_millis);
    config.keepalive_max = DEFAULT_SSH_KEEPALIVE_MAX;
    config.preferred = ssh_algorithms();
    let timeout = connect_timeout(profile.connect_timeout_ms);
    let task = tokio::spawn(client::connect_stream(Arc::new(config), stream, handler));
    let handshake = PendingHandshakeCleanup::new(
        Arc::clone(&reservation),
        spec.endpoint.clone(),
        Arc::clone(&decision_error),
        transport_cancel.clone(),
        task,
    );
    let mut registration =
        HandshakeRegistrationGuard::new(Arc::clone(&pending_cleanup), Arc::clone(&handshake));
    let handshake_deadline = tokio::time::Instant::now() + timeout;
    let connected = tokio::select! {
        _ = cancel.cancelled() => {
            handshake.cancel();
            let reap_deadline = tokio::time::Instant::now() + CANCELLED_HANDSHAKE_JOIN_GRACE;
            if handshake.close_until(reap_deadline).await.is_ok() && handshake.is_complete() {
                registration.disarm();
            } else {
                registration.retain();
            }
            return Err(AppError::cancelled("SSH handshake cancelled"));
        }
        result = handshake.session_until(handshake_deadline) => result,
    };
    let session = match connected {
        Ok(Some(session)) => {
            registration.disarm();
            session
        }
        Ok(None) => {
            registration.disarm();
            return Err(AppError::infrastructure(
                "SSH handshake completed without a session",
            ));
        }
        Err(error) => {
            if handshake.is_complete() {
                registration.disarm();
            } else {
                handshake.cancel();
                let reap_deadline = tokio::time::Instant::now() + CANCELLED_HANDSHAKE_JOIN_GRACE;
                if handshake.close_until(reap_deadline).await.is_ok() && handshake.is_complete() {
                    registration.disarm();
                } else {
                    registration.retain();
                }
            }
            return Err(error);
        }
    };
    *session
        .agent
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = agent;
    Ok(session)
}

fn make_peer_session(
    handle: Handle<RusshHandler>,
    endpoint: &HostEndpoint,
    transport_cancel: CancellationToken,
) -> Arc<RusshPeerSession> {
    Arc::new(RusshPeerSession {
        handle: Mutex::new(handle),
        endpoint: endpoint.clone(),
        disconnected: AtomicBool::new(false),
        disconnect_requested: AtomicBool::new(false),
        transport_cancel,
        agent: StdMutex::new(None),
        has_sftp: OnceCell::new(),
    })
}

async fn run_auth_step<T, F>(
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
    cancel_message: &'static str,
    timeout_operation: &'static str,
    future: F,
) -> AppResult<T>
where
    F: Future<Output = AppResult<T>>,
{
    if cancel.is_cancelled() {
        return Err(AppError::cancelled(cancel_message));
    }
    if tokio::time::Instant::now() >= deadline {
        return Err(AppError::timeout(timeout_operation));
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AppError::cancelled(cancel_message)),
        result = tokio::time::timeout_at(deadline, future) => match result {
            Ok(result) => result,
            Err(_) => Err(AppError::timeout(timeout_operation)),
        },
    }
}

async fn acquire_auth_handle<'a>(
    session: &'a Arc<RusshPeerSession>,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
) -> AppResult<tokio::sync::MutexGuard<'a, Handle<RusshHandler>>> {
    run_auth_step(
        cancel,
        deadline,
        "SSH authentication cancelled",
        "SSH authentication",
        async { Ok(session.handle.lock().await) },
    )
    .await
}

fn auth_failure_methods(remaining_methods: &russh::MethodSet) -> Vec<String> {
    remaining_methods.iter().map(String::from).collect()
}

fn finish_auth_result(
    result: AuthResult,
    rejected_reason: AuthenticationFailureReason,
) -> AppResult<()> {
    match result {
        AuthResult::Success => Ok(()),
        AuthResult::Failure {
            remaining_methods,
            partial_success,
        } => Err(AppError::authentication_failed_with_detail(
            AuthenticationFailureDetail::new(
                if partial_success {
                    AuthenticationFailureReason::AdditionalAuthenticationRequired
                } else {
                    rejected_reason
                },
                auth_failure_methods(&remaining_methods),
            ),
        )),
    }
}

async fn authenticate_peer(
    session: &Arc<RusshPeerSession>,
    authentication: &SshAuthentication,
    credentials: &dyn CredentialResolver,
    cancel: &CancellationToken,
    timeout_ms: u64,
) -> AppResult<()> {
    let username = session.endpoint.username.clone();
    let deadline = tokio::time::Instant::now() + connect_timeout(timeout_ms);
    match authentication {
        SshAuthentication::NoAuth => {
            let mut handle = acquire_auth_handle(session, cancel, deadline).await?;
            let first = run_auth_step(
                cancel,
                deadline,
                "SSH authentication cancelled",
                "SSH authentication",
                async {
                    handle
                        .authenticate_none(username.clone())
                        .await
                        .map_err(|error| russh_error("SSH none authentication failed", error))
                },
            )
            .await?;
            let AuthResult::Failure {
                remaining_methods,
                partial_success,
            } = first
            else {
                return Ok(());
            };
            if partial_success {
                return Err(AppError::authentication_failed_with_detail(
                    AuthenticationFailureDetail::new(
                        AuthenticationFailureReason::AdditionalAuthenticationRequired,
                        auth_failure_methods(&remaining_methods),
                    ),
                ));
            }
            if !remaining_methods.contains(&MethodKind::Password) {
                return Err(AppError::authentication_failed_with_detail(
                    AuthenticationFailureDetail::new(
                        AuthenticationFailureReason::NoAuthRejected,
                        auth_failure_methods(&remaining_methods),
                    ),
                ));
            }
            let second = run_auth_step(
                cancel,
                deadline,
                "SSH authentication cancelled",
                "SSH authentication",
                async {
                    handle
                        .authenticate_password(username, String::new())
                        .await
                        .map_err(|error| {
                            russh_error("SSH empty-password authentication failed", error)
                        })
                },
            )
            .await?;
            finish_auth_result(second, AuthenticationFailureReason::NoAuthRejected)
        }
        SshAuthentication::Password { secret } => {
            let credential = run_auth_step(
                cancel,
                deadline,
                "SSH authentication cancelled",
                "SSH credential resolution",
                async { credentials.resolve(secret, cancel).await },
            )
            .await?;
            let ResolvedCredential::Password(password) = credential else {
                return Err(AppError::invalid(
                    "SSH password credential has the wrong type",
                ));
            };
            let mut handle = acquire_auth_handle(session, cancel, deadline).await?;
            let result = run_auth_step(
                cancel,
                deadline,
                "SSH authentication cancelled",
                "SSH authentication",
                async {
                    handle
                        .authenticate_password(username, password.as_str().to_owned())
                        .await
                        .map_err(|error| russh_error("SSH password authentication failed", error))
                },
            )
            .await?;
            finish_auth_result(result, AuthenticationFailureReason::Rejected)
        }
        SshAuthentication::PrivateKey {
            path,
            secret,
            passphrase,
        } => {
            let key_bytes = match secret {
                Some(secret) => {
                    let credential = run_auth_step(
                        cancel,
                        deadline,
                        "SSH authentication cancelled",
                        "SSH credential resolution",
                        async { credentials.resolve(secret, cancel).await },
                    )
                    .await?;
                    match credential {
                        ResolvedCredential::PrivateKey(bytes) => bytes,
                        _ => {
                            return Err(AppError::invalid(
                                "SSH private-key credential has the wrong type",
                            ));
                        }
                    }
                }
                None => {
                    let path = path
                        .as_ref()
                        .ok_or_else(|| AppError::invalid("SSH private-key source is missing"))?;
                    let bytes = run_auth_step(
                        cancel,
                        deadline,
                        "SSH private-key loading cancelled",
                        "SSH private-key loading",
                        async {
                            let file = tokio::fs::File::open(path).await.map_err(|error| {
                                AppError::infrastructure_with_source(
                                    "SSH private-key file could not be read",
                                    error,
                                )
                            })?;
                            let mut bytes = Vec::with_capacity(8192);
                            file.take((MAX_PRIVATE_KEY_BYTES + 1) as u64)
                                .read_to_end(&mut bytes)
                                .await
                                .map_err(|error| {
                                    AppError::infrastructure_with_source(
                                        "SSH private-key file could not be read",
                                        error,
                                    )
                                })?;
                            if bytes.len() > MAX_PRIVATE_KEY_BYTES {
                                return Err(AppError::invalid(
                                    "SSH private key exceeds the supported size",
                                ));
                            }
                            Ok(bytes)
                        },
                    )
                    .await?;
                    Zeroizing::new(bytes)
                }
            };
            let passphrase = if let Some(reference) = passphrase {
                let credential = run_auth_step(
                    cancel,
                    deadline,
                    "SSH authentication cancelled",
                    "SSH credential resolution",
                    async { credentials.resolve(reference, cancel).await },
                )
                .await?;
                match credential {
                    ResolvedCredential::KeyPassphrase(value) => Some(value),
                    _ => {
                        return Err(AppError::invalid(
                            "SSH key passphrase credential has the wrong type",
                        ));
                    }
                }
            } else {
                None
            };
            if key_bytes.len() > MAX_PRIVATE_KEY_BYTES {
                return Err(AppError::invalid(
                    "SSH private key exceeds the supported size",
                ));
            }
            let key = run_auth_step(
                cancel,
                deadline,
                "SSH private-key decoding cancelled",
                "SSH private-key decoding",
                async {
                    let decode_cancel = cancel.clone();
                    let key_decode = tokio::task::spawn_blocking(move || {
                        if decode_cancel.is_cancelled() {
                            return Err(AppError::cancelled("SSH private-key decoding cancelled"));
                        }
                        let key_text = std::str::from_utf8(&key_bytes).map_err(|error| {
                            AppError::infrastructure_with_source(
                                "SSH private-key encoding is invalid",
                                error,
                            )
                        })?;
                        let key = russh::keys::decode_secret_key(
                            key_text,
                            passphrase.as_ref().map(|value| value.as_str()),
                        )
                        .map_err(|error| {
                            AppError::infrastructure_with_source(
                                "SSH private key could not be decoded",
                                error,
                            )
                        })?;
                        if decode_cancel.is_cancelled() {
                            return Err(AppError::cancelled("SSH private-key decoding cancelled"));
                        }
                        Ok(key)
                    });
                    match key_decode.await {
                        Ok(result) => result,
                        Err(error) => Err(AppError::infrastructure_with_source(
                            "SSH private-key worker failed",
                            error,
                        )),
                    }
                },
            )
            .await?;
            let mut handle = acquire_auth_handle(session, cancel, deadline).await?;
            let result = run_auth_step(
                cancel,
                deadline,
                "SSH authentication cancelled",
                "SSH authentication",
                async {
                    let rsa_hash = if key.algorithm().is_rsa() {
                        negotiated_rsa_hash(&handle).await?
                    } else {
                        None
                    };
                    let key = PrivateKeyWithHashAlg::new(Arc::new(key), rsa_hash);
                    handle
                        .authenticate_publickey(username, key)
                        .await
                        .map_err(|error| russh_error("SSH public-key authentication failed", error))
                },
            )
            .await?;
            finish_auth_result(result, AuthenticationFailureReason::Rejected)
        }
        SshAuthentication::Agent => authenticate_agent(session, cancel, deadline).await,
    }
}

async fn authenticate_agent(
    session: &Arc<RusshPeerSession>,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
) -> AppResult<()> {
    #[cfg(windows)]
    let mut agent = run_auth_step(
        cancel,
        deadline,
        "SSH agent connection cancelled",
        "SSH agent connection",
        async {
            AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent")
                .await
                .map_err(unavailable_ssh_agent)
        },
    )
    .await?;
    #[cfg(unix)]
    let mut agent = run_auth_step(
        cancel,
        deadline,
        "SSH agent connection cancelled",
        "SSH agent connection",
        async {
            AgentClient::connect_env()
                .await
                .map_err(unavailable_ssh_agent)
        },
    )
    .await?;
    #[cfg(not(any(unix, windows)))]
    return Err(AppError::capability_not_supported(
        "SSH agent on this platform",
    ));

    #[cfg(any(unix, windows))]
    {
        authenticate_agent_identities_until(session, &mut agent, cancel, deadline).await
    }
}

async fn authenticate_agent_identities_until<S>(
    session: &Arc<RusshPeerSession>,
    agent: &mut AgentClient<S>,
    cancel: &CancellationToken,
    deadline: tokio::time::Instant,
) -> AppResult<()>
where
    S: AgentStream + Send + Unpin,
{
    let identities = run_auth_step(
        cancel,
        deadline,
        "SSH agent identity request cancelled",
        "SSH agent identity request",
        async {
            agent
                .request_identities()
                .await
                .map_err(unavailable_ssh_agent)
        },
    )
    .await?;
    let mut handle = acquire_auth_handle(session, cancel, deadline).await?;
    let mut rsa_hash: Option<Option<HashAlg>> = None;
    let mut last_methods = Vec::new();
    for identity in identities {
        let public_key = identity.public_key().into_owned();
        let is_rsa = public_key.algorithm().is_rsa();
        let cached_rsa_hash = rsa_hash;
        let (result, used_rsa_hash) = run_auth_step(
            cancel,
            deadline,
            "SSH agent authentication cancelled",
            "SSH agent authentication",
            async {
                let hash_alg = if is_rsa {
                    match cached_rsa_hash {
                        Some(hash) => hash,
                        None => negotiated_rsa_hash(&handle).await?,
                    }
                } else {
                    None
                };
                let result = handle
                    .authenticate_publickey_with(
                        session.endpoint.username.clone(),
                        public_key,
                        hash_alg,
                        agent,
                    )
                    .await
                    .map_err(|error| {
                        AppError::infrastructure_with_source("SSH agent signing failed", error)
                    })?;
                Ok::<_, AppError>((result, hash_alg))
            },
        )
        .await?;
        if is_rsa {
            rsa_hash = Some(used_rsa_hash);
        }
        match result {
            AuthResult::Success => return Ok(()),
            AuthResult::Failure {
                remaining_methods,
                partial_success,
            } => {
                last_methods = auth_failure_methods(&remaining_methods);
                if partial_success {
                    return Err(AppError::authentication_failed_with_detail(
                        AuthenticationFailureDetail::new(
                            AuthenticationFailureReason::AdditionalAuthenticationRequired,
                            last_methods,
                        ),
                    ));
                }
                if !remaining_methods.contains(&MethodKind::PublicKey) {
                    return Err(AppError::authentication_failed_with_detail(
                        AuthenticationFailureDetail::new(
                            AuthenticationFailureReason::Rejected,
                            last_methods,
                        ),
                    ));
                }
            }
        }
    }
    Err(AppError::authentication_failed_with_detail(
        AuthenticationFailureDetail::new(AuthenticationFailureReason::Rejected, last_methods),
    ))
}

/// Every method without a known weakness is offered, slow ones last. SHA-1, CBC, 3DES and DSA are
/// not offered at all. Keep the list in README.md ("SSH security") in step with this function.
fn ssh_algorithms() -> russh::Preferred {
    use russh::{cipher, keys::Algorithm, kex};
    let mut preferred = russh::Preferred::DEFAULT;
    preferred.kex.to_mut().extend([
        kex::MLKEM768NISTP256_SHA256,
        kex::MLKEM1024NISTP384_SHA384,
        kex::ECDH_SHA2_NISTP256,
        kex::ECDH_SHA2_NISTP384,
        kex::ECDH_SHA2_NISTP521,
        kex::DH_G16_SHA512,
        kex::DH_G18_SHA512,
        kex::DH_G17_SHA512,
        kex::DH_G15_SHA512,
    ]);
    preferred.cipher.to_mut().push(cipher::AES_128_GCM);
    preferred
        .key
        .to_mut()
        .retain(|key| !matches!(key, Algorithm::Rsa { hash: None }));
    preferred
}

/// RSA signature for signing in. A server that names no method gets SHA-512; SHA-1 is never used.
async fn negotiated_rsa_hash(handle: &Handle<RusshHandler>) -> AppResult<Option<HashAlg>> {
    handle
        .best_supported_rsa_hash()
        .await
        .map(|rsa_hash| Some(rsa_hash.flatten().unwrap_or(HashAlg::Sha512)))
        .map_err(|error| russh_error("SSH RSA signature negotiation failed", error))
}

fn unavailable_ssh_agent(error: impl std::error::Error + Send + Sync + 'static) -> AppError {
    AppError::authentication_failed().with_source(error)
}

pub(super) fn configure_ssh_tcp_socket(stream: &tokio::net::TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(TCP_KEEPALIVE_IDLE)
        .with_interval(TCP_KEEPALIVE_INTERVAL);
    if let Err(error) = socket2::SockRef::from(stream).set_tcp_keepalive(&keepalive) {
        tracing::debug!(error = %error, "SSH TCP keepalive setup skipped on this socket");
    }
    Ok(())
}

async fn connect_tcp(
    endpoint: &HostEndpoint,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> AppResult<Box<dyn AsyncDuplex>> {
    validate_endpoint(endpoint)?;
    let stream = tokio::select! {
        _ = cancel.cancelled() => return Err(AppError::cancelled("SSH TCP connection cancelled")),
        result = tokio::time::timeout(connect_timeout(timeout_ms), tokio::net::TcpStream::connect((endpoint.host.as_str(), endpoint.port))) => match result {
            Ok(Ok(stream)) => stream,
            Ok(Err(error)) => return Err(AppError::infrastructure_with_source("SSH TCP connection failed", error)),
            Err(_) => return Err(AppError::timeout("SSH TCP connection")),
        }
    };
    configure_ssh_tcp_socket(&stream).map_err(|error| {
        AppError::infrastructure_with_source("SSH TCP socket setup failed", error)
    })?;
    Ok(Box::new(stream))
}

fn peer_spec(profile: &HostConnectionProfile) -> AppResult<PeerSpec> {
    let peer = PeerSpec {
        endpoint: profile.endpoint.clone(),
        authentication: profile.authentication.clone(),
    };
    validate_endpoint(&peer.endpoint)?;
    match peer.authentication.as_ref() {
        None => return Err(AppError::invalid("SSH peer has no authentication method")),
        Some(SshAuthentication::PrivateKey { path, secret, .. }) => {
            if path
                .as_deref()
                .is_some_and(|path| !is_valid_private_key_path(path))
            {
                return Err(AppError::invalid("SSH private-key path is invalid"));
            }
            if path.is_none() && secret.is_none() {
                return Err(AppError::invalid("SSH private-key source is missing"));
            }
        }
        Some(
            SshAuthentication::Password { .. }
            | SshAuthentication::Agent
            | SshAuthentication::NoAuth,
        ) => {}
    }
    Ok(peer)
}

async fn disconnect_sessions(
    sessions: &[Arc<RusshPeerSession>],
    pending_cleanup: &PendingRusshCleanup,
    reservation: &Arc<RusshCleanupReservation>,
    reason: &str,
) -> AppResult<()> {
    let deadline = tokio::time::Instant::now() + CLOSE_OPERATION_TIMEOUT;
    let graceful_deadline = deadline
        .checked_sub(Duration::from_millis(500))
        .unwrap_or(deadline);
    let mut first_error = None;
    for session in sessions.iter().rev() {
        if let Err(error) =
            disconnect_one_session_until(session, reason, graceful_deadline, deadline).await
        {
            first_error.get_or_insert(error);
        }
    }
    pending_cleanup.retain_sessions(sessions, reservation);
    if let Some(error) = first_error {
        Err(error)
    } else {
        Ok(())
    }
}

async fn disconnect_one_session_until(
    session: &Arc<RusshPeerSession>,
    reason: &str,
    graceful_deadline: tokio::time::Instant,
    hard_deadline: tokio::time::Instant,
) -> AppResult<()> {
    let agent = session
        .agent
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    if let Some(agent) = agent {
        agent.close_until(hard_deadline).await?;
    }
    if session.disconnected.load(Ordering::Acquire) {
        return Ok(());
    }

    let mut handle = match tokio::time::timeout_at(graceful_deadline, session.handle.lock()).await {
        Ok(handle) => handle,
        Err(_) => {
            session.transport_cancel.cancel();
            tokio::time::timeout_at(hard_deadline, session.handle.lock())
                .await
                .map_err(|_| AppError::timeout("SSH session handle lock"))?
        }
    };
    if session.disconnected.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut first_error = None;
    if !session.transport_cancel.is_cancelled()
        && !session.disconnect_requested.load(Ordering::Acquire)
    {
        match tokio::time::timeout_at(
            graceful_deadline,
            handle.disconnect(russh::Disconnect::ByApplication, reason, ""),
        )
        .await
        {
            Ok(Ok(())) => session.disconnect_requested.store(true, Ordering::Release),
            Ok(Err(error)) => {
                first_error = Some(russh_error("SSH session disconnect request failed", error));
            }
            Err(_) => {
                first_error = Some(AppError::timeout("SSH session disconnect request"));
            }
        }
    }

    let graceful_exit = tokio::time::timeout_at(
        graceful_deadline,
        std::future::poll_fn(|context| Pin::new(&mut *handle).poll(context)),
    )
    .await;
    let exit = match graceful_exit {
        Ok(exit) => Some(exit),
        Err(_) => {
            session.transport_cancel.cancel();
            tokio::time::timeout_at(
                hard_deadline,
                std::future::poll_fn(|context| Pin::new(&mut *handle).poll(context)),
            )
            .await
            .ok()
        }
    };

    if exit.is_some() {
        session.disconnected.store(true, Ordering::Release);
    }
    session_cleanup_result(
        exit,
        session.disconnect_requested.load(Ordering::Acquire),
        session.transport_cancel.is_cancelled(),
        first_error,
    )
}

fn session_cleanup_result(
    exit: Option<Result<(), russh::Error>>,
    disconnect_requested: bool,
    transport_cancelled: bool,
    first_error: Option<AppError>,
) -> AppResult<()> {
    let Some(exit) = exit else {
        return Err(first_error.unwrap_or_else(|| AppError::timeout("SSH session task shutdown")));
    };
    if let Some(error) = first_error {
        tracing::debug!(
            code = error.public_code().as_str(),
            "SSH disconnect request failed before the session task finished"
        );
    }
    if let Err(error) = exit
        && !is_expected_local_disconnect(disconnect_requested, transport_cancelled, &error)
        && !is_confirmed_remote_transport_end(&error)
    {
        let diagnostic = russh_error("SSH session task failed", error);
        tracing::warn!(
            code = diagnostic.public_code().as_str(),
            "SSH session task ended with an error after join; transport resources are released"
        );
    }
    Ok(())
}

fn is_confirmed_remote_transport_end(error: &russh::Error) -> bool {
    match error {
        russh::Error::Disconnect => true,
        russh::Error::IO(error) => {
            !error
                .get_ref()
                .is_some_and(|source| source.is::<LocalSshTransportCancelled>())
                && matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::UnexpectedEof
                )
        }
        _ => false,
    }
}

fn is_expected_local_disconnect(
    disconnect_requested: bool,
    transport_cancelled: bool,
    error: &russh::Error,
) -> bool {
    match error {
        russh::Error::Disconnect => disconnect_requested,
        russh::Error::IO(error) => {
            transport_cancelled
                && error.kind() == io::ErrorKind::ConnectionAborted
                && error
                    .get_ref()
                    .is_some_and(|source| source.is::<LocalSshTransportCancelled>())
        }
        _ => false,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/ssh_disconnect.rs"]
mod disconnect_tests;

#[cfg(test)]
#[path = "../../tests/unit/ssh_agent_error.rs"]
mod agent_error_tests;

#[cfg(test)]
#[path = "../../tests/support/ssh_test_keys.rs"]
#[allow(dead_code)]
mod ssh_test_keys;

#[cfg(test)]
#[path = "../../tests/unit/ssh_rsa_negotiation.rs"]
mod rsa_negotiation_tests;

#[cfg(test)]
#[path = "../../tests/unit/ssh_remote_forward.rs"]
mod remote_forward_tests;

async fn close_channel_best_effort(channel: &mut russh::Channel<Msg>) {
    let _ = tokio::time::timeout(CLOSE_OPERATION_TIMEOUT, channel.close()).await;
}

async fn await_agent_forward_reply(
    channel: &mut russh::Channel<Msg>,
    cancel: &CancellationToken,
    shutdown: &CancellationToken,
    timeout: Duration,
) -> AppResult<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    let result = loop {
        let message = tokio::select! {
            _ = cancel.cancelled() => break Err(AppError::cancelled("The SSH Agent forwarding request was cancelled")),
            _ = shutdown.cancelled() => break Err(AppError::cancelled("SSH lease is closing")),
            message = tokio::time::timeout_at(deadline, channel.wait()) => match message {
                Ok(message) => message,
                Err(_) => break Err(AppError::timeout("SSH Agent forwarding confirmation")),
            },
        };
        match message {
            Some(ChannelMsg::Success) => break Ok(()),
            Some(ChannelMsg::Failure) => {
                break Err(AppError::unsupported("The remote refused SSH Agent forwarding"));
            }
            Some(
                ChannelMsg::Data { .. }
                | ChannelMsg::ExtendedData { .. }
                | ChannelMsg::ExitStatus { .. }
                | ChannelMsg::ExitSignal { .. }
                | ChannelMsg::Eof
                | ChannelMsg::Close,
            )
            | None => {
                break Err(AppError::infrastructure(
                    "The channel sent data or closed before SSH Agent forwarding was confirmed",
                ));
            }
            Some(_) => {}
        }
    };
    if result.is_err() {
        close_channel_best_effort(channel).await;
    }
    result
}

async fn await_session_request_reply(
    channel: russh::Channel<Msg>,
    cancel: &CancellationToken,
    timeout: Duration,
) -> AppResult<(russh::Channel<Msg>, Vec<CommandEvent>)> {
    let mut channel = channel;
    let mut initial_events = Vec::new();
    let mut initial_bytes = 0usize;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            close_channel_best_effort(&mut channel).await;
            return Err(AppError::timeout("SSH exec request confirmation"));
        }
        let message = tokio::select! {
            _ = cancel.cancelled() => { close_channel_best_effort(&mut channel).await; return Err(AppError::cancelled("SSH session request cancelled")); }
            result = tokio::time::timeout(remaining, channel.wait()) => match result {
                Ok(message) => message,
                Err(_) => { close_channel_best_effort(&mut channel).await; return Err(AppError::timeout("SSH exec request confirmation")); }
            },
        };
        match message {
            Some(ChannelMsg::Success) => return Ok((channel, initial_events)),
            Some(ChannelMsg::Failure) => {
                close_channel_best_effort(&mut channel).await;
                return Err(AppError::unsupported(
                    "Remote server rejected the SSH exec request",
                ));
            }
            Some(ChannelMsg::Data { data }) => {
                initial_bytes = initial_bytes.saturating_add(data.len());
                if initial_bytes > 1024 * 1024 {
                    close_channel_best_effort(&mut channel).await;
                    return Err(AppError::infrastructure(
                        "SSH exec setup output exceeded its buffer limit",
                    ));
                }
                initial_events.push(CommandEvent::Stdout(data.to_vec()));
            }
            Some(ChannelMsg::ExtendedData { data, .. }) => {
                initial_bytes = initial_bytes.saturating_add(data.len());
                if initial_bytes > 1024 * 1024 {
                    close_channel_best_effort(&mut channel).await;
                    return Err(AppError::infrastructure(
                        "SSH exec setup output exceeded its buffer limit",
                    ));
                }
                initial_events.push(CommandEvent::Stderr(data.to_vec()));
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => {
                initial_events.push(CommandEvent::Exited {
                    code: Some(exit_status),
                    signal: None,
                })
            }
            Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                initial_events.push(CommandEvent::Exited {
                    code: None,
                    signal: Some(format!("{signal_name:?}")),
                })
            }
            Some(ChannelMsg::Eof) => {}
            Some(ChannelMsg::Close) | None => {
                return Err(AppError::infrastructure(
                    "SSH exec channel closed before request confirmation",
                ));
            }
            Some(_) => {}
        }
    }
}

async fn await_subsystem_reply(
    mut channel: russh::Channel<Msg>,
    cancel: &CancellationToken,
    timeout: Duration,
) -> AppResult<(russh::Channel<Msg>, Vec<u8>)> {
    let mut initial_data = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            close_channel_best_effort(&mut channel).await;
            return Err(AppError::timeout("SSH SFTP subsystem confirmation"));
        }
        let message = tokio::select! {
            _ = cancel.cancelled() => { close_channel_best_effort(&mut channel).await; return Err(AppError::cancelled("SSH SFTP subsystem request cancelled")); }
            result = tokio::time::timeout(remaining, channel.wait()) => match result {
                Ok(message) => message,
                Err(_) => { close_channel_best_effort(&mut channel).await; return Err(AppError::timeout("SSH SFTP subsystem confirmation")); }
            },
        };
        match message {
            Some(ChannelMsg::Success) => return Ok((channel, initial_data)),
            Some(ChannelMsg::Failure) => {
                close_channel_best_effort(&mut channel).await;
                return Err(AppError::capability_not_supported("SFTP subsystem"));
            }
            Some(ChannelMsg::Data { data }) => {
                if initial_data.len().saturating_add(data.len()) > MAX_SUBSYSTEM_SETUP_BYTES {
                    close_channel_best_effort(&mut channel).await;
                    return Err(AppError::infrastructure(
                        "SSH SFTP setup output exceeded its buffer limit",
                    ));
                }
                initial_data.extend_from_slice(&data)
            }
            Some(ChannelMsg::ExtendedData { .. }) => {}
            Some(ChannelMsg::Close) | None => {
                return Err(AppError::infrastructure(
                    "SSH SFTP channel closed before subsystem confirmation",
                ));
            }
            Some(_) => {}
        }
    }
}

fn connect_timeout(timeout_ms: u64) -> Duration {
    if timeout_ms == 0 {
        DEFAULT_CONNECT_TIMEOUT
    } else {
        Duration::from_millis(timeout_ms)
    }
}

fn require_capability(
    capabilities: ConnectionCapabilities,
    intent: ConnectionIntent,
) -> AppResult<()> {
    let (supported, name) = match intent {
        ConnectionIntent::Terminal => (capabilities.terminal, "terminal"),
        ConnectionIntent::Exec => (capabilities.exec, "exec"),
        ConnectionIntent::Sftp => (capabilities.sftp, "sftp"),
        ConnectionIntent::Tunnel => (capabilities.tunnel, "tunnel"),
    };
    if supported {
        Ok(())
    } else {
        Err(AppError::capability_not_supported(name))
    }
}

fn validate_profile(profile: &HostConnectionProfile) -> AppResult<()> {
    validate_endpoint(&profile.endpoint)?;
    if profile.connect_timeout_ms > 10 * 60 * 1000 {
        return Err(AppError::invalid(
            "SSH connection timeout exceeds the supported limit",
        ));
    }
    peer_spec(profile)?;
    Ok(())
}

fn require_ssh_protocol(profile: &HostConnectionProfile) -> AppResult<()> {
    if matches!(profile.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp) {
        Ok(())
    } else {
        Err(AppError::capability_not_supported("SSH transport"))
    }
}

fn validate_endpoint(endpoint: &HostEndpoint) -> AppResult<()> {
    endpoint
        .validate()
        .map_err(|_| AppError::invalid("SSH endpoint is invalid"))
}

fn validate_tunnel_endpoint(
    endpoint: &dustterm_domain::connections::TunnelEndpoint,
) -> AppResult<()> {
    if endpoint.host.trim().is_empty()
        || endpoint.port == 0
        || endpoint.host.chars().any(char::is_control)
    {
        return Err(AppError::invalid("SSH tunnel destination is invalid"));
    }
    Ok(())
}

fn validate_tunnel_target(endpoint: &HostEndpoint) -> AppResult<()> {
    validate_endpoint(endpoint)
}

fn exec_encoding_error(error: super::exec::ExecEncodingError) -> AppError {
    match error {
        super::exec::ExecEncodingError::UnknownShellDialect => {
            AppError::unsupported("Remote shell dialect is unknown; structured exec is disabled")
        }
        _ => AppError::invalid("Structured SSH exec request is invalid"),
    }
}

struct OwnedPeerStream {
    inner: Box<dyn AsyncDuplex>,
    _peer: Arc<RusshPeer>,
}
impl OwnedPeerStream {
    fn new(inner: Box<dyn AsyncDuplex>, peer: Arc<RusshPeer>) -> Self {
        Self { inner, _peer: peer }
    }
}
impl AsyncRead for OwnedPeerStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}
impl AsyncWrite for OwnedPeerStream {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct PrefixedPeerStream {
    prefix: std::collections::VecDeque<u8>,
    inner: Box<dyn AsyncDuplex>,
    _peer: Arc<RusshPeer>,
}
impl PrefixedPeerStream {
    fn new(inner: Box<dyn AsyncDuplex>, initial_data: Vec<u8>, peer: Arc<RusshPeer>) -> Self {
        Self {
            prefix: initial_data.into(),
            inner,
            _peer: peer,
        }
    }
}
impl AsyncRead for PrefixedPeerStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if buf.remaining() > 0 && !this.prefix.is_empty() {
            let count = {
                let prefix = this.prefix.make_contiguous();
                let count = buf.remaining().min(prefix.len());
                buf.put_slice(&prefix[..count]);
                count
            };
            this.prefix.drain(..count);
            return std::task::Poll::Ready(Ok(()));
        }
        std::pin::Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}
impl AsyncWrite for PrefixedPeerStream {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

struct RusshRemoteForwardListener {
    session: Arc<RusshPeerSession>,
    router: Arc<ForwardRouter>,
    receiver: mpsc::Receiver<russh::Channel<Msg>>,
    bind_host: String,
    bind_port: u16,
    closed: bool,
    peer: Arc<RusshPeer>,
    operation_timeout: Duration,
}

#[async_trait]
impl RemoteForwardListener for RusshRemoteForwardListener {
    async fn accept(
        &mut self,
        cancel: CancellationToken,
    ) -> AppResult<Option<TunnelChannelHandle>> {
        let channel = tokio::select! {
            _ = cancel.cancelled() => return Ok(None),
            channel = self.receiver.recv() => channel,
        };
        Ok(channel.map(|channel| {
            TunnelChannelHandle::new(Box::new(OwnedPeerStream::new(
                Box::new(channel.into_stream()),
                Arc::clone(&self.peer),
            )))
        }))
    }

    async fn close(&mut self) -> AppResult<()> {
        if self.closed {
            return Ok(());
        }
        self.router.retire(u32::from(self.bind_port))?;
        let result = tokio::time::timeout(self.operation_timeout, async {
            self.session
                .handle
                .lock()
                .await
                .cancel_tcpip_forward(self.bind_host.clone(), u32::from(self.bind_port))
                .await
        })
        .await;
        match result {
            Ok(Ok(())) => {
                self.router.confirm_cancel(self.bind_port);
                self.closed = true;
                Ok(())
            }
            Ok(Err(error)) => Err(russh_error("SSH remote-forward cancel failed", error)),
            Err(_) => Err(AppError::timeout("SSH remote-forward cancel")),
        }
    }

    fn bind_endpoint(&self) -> (&str, u16) {
        (&self.bind_host, self.bind_port)
    }
}

pub(super) fn russh_error(
    context: &'static str,
    error: impl std::error::Error + Send + Sync + 'static,
) -> AppError {
    AppError::infrastructure_with_source(context, error)
}
