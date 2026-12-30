//! Ports for remote connections. Every channel lives on its own, so terminals, commands and
//! transfers do not block each other.

pub mod android;
pub mod credentials;
pub mod leased_session_transport;
pub mod management;
pub mod master_password;
pub mod probe;
pub mod reachability;
pub mod serial_port_hosts;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use async_trait::async_trait;
use dustterm_domain::{
    connections::{
        ConnectionCapabilities, CredentialRef, HostConnectionProfile, HostEndpoint,
        TunnelEndpoint,
    },
    identity::HostId,
    sessions::TerminalSize,
};

pub use dustterm_domain::connections::{ChannelLane, RemoteShellDialect};
pub use leased_session_transport::LeasedSessionTransportControl;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::{AppError, AppResult, sessions::SessionTransport};

pub trait AsyncDuplex: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> AsyncDuplex for T {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConnectionIntent {
    Terminal,
    Exec,
    Sftp,
    Tunnel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteShellKind {
    Bash,
    Zsh,
    Fish,
    PowerShell,
    Other,
    Unknown,
}

#[derive(Clone, Eq, PartialEq)]
pub struct HostKeyIdentity {
    pub algorithm: String,
    pub fingerprint_sha256: String,
    pub public_key_openssh: String,
}

impl std::fmt::Debug for HostKeyIdentity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HostKeyIdentity")
            .field("algorithm", &self.algorithm)
            .field("fingerprint_sha256", &self.fingerprint_sha256)
            .field("public_key_openssh", &"[omitted]")
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostKeyStatus {
    Unknown,
    Changed { previous_fingerprint_sha256: String },
    Known,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownHostKey {
    pub endpoint: HostEndpoint,
    pub identity: HostKeyIdentity,
}

impl std::fmt::Display for UnknownHostKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "SSH host {}:{}: the {} key fingerprint {} is not trusted; verify it independently, then confirm",
            self.endpoint.host,
            self.endpoint.port,
            self.identity.algorithm,
            self.identity.fingerprint_sha256
        )
    }
}

impl std::error::Error for UnknownHostKey {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChangedHostKey {
    pub endpoint: HostEndpoint,
    pub identity: HostKeyIdentity,
    pub previous_fingerprint_sha256: String,
}

impl std::fmt::Display for ChangedHostKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "SSH host {}:{}: the {} key fingerprint {} changed and the connection was refused; verify the server's identity",
            self.endpoint.host,
            self.endpoint.port,
            self.identity.algorithm,
            self.identity.fingerprint_sha256
        )
    }
}

impl std::error::Error for ChangedHostKey {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshConfigImportEntry {
    pub name: String,
    pub endpoint: HostEndpoint,
    pub identity_file: Option<PathBuf>,
    pub forward_agent: bool,
    pub keepalive_interval_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshConfigImportConflict {
    pub entry: SshConfigImportEntry,
    pub reason: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SshConfigImportSkipped {
    pub name: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SshConfigImportPreview {
    pub candidates: Vec<SshConfigImportEntry>,
    pub conflicts: Vec<SshConfigImportConflict>,
    pub skipped: Vec<SshConfigImportSkipped>,
}

#[derive(Clone, Debug)]
pub struct SshConfigImportFailure {
    pub name: String,
    pub host_id: Option<HostId>,
    pub error: AppError,
}

#[derive(Clone, Debug, Default)]
pub struct SshConfigImportReport {
    pub imported: Vec<management::ManagedHost>,
    pub skipped: Vec<SshConfigImportSkipped>,
    pub failed: Vec<SshConfigImportFailure>,
}

#[async_trait]
pub trait SshConfigImportService: Send + Sync {
    async fn preview(
        &self,
        path: Option<&Path>,
        existing_hosts: &[management::ManagedHost],
    ) -> AppResult<SshConfigImportPreview>;
    async fn import(
        &self,
        entries: Vec<SshConfigImportEntry>,
        hosts: &management::HostManagementService,
        group_id: Option<String>,
    ) -> AppResult<SshConfigImportReport>;
}

pub enum ResolvedCredential {
    Password(Zeroizing<String>),
    PrivateKey(Zeroizing<Vec<u8>>),
    KeyPassphrase(Zeroizing<String>),
}

#[async_trait]
pub trait HostConnectionRepository: Send + Sync {
    async fn load(&self, host_id: &HostId) -> AppResult<HostConnectionProfile>;
}

#[async_trait]
pub trait CredentialResolver: Send + Sync {
    /// Makes saved credentials readable. May ask the user for a security key, so it is called
    /// before a connection starts to count its time.
    async fn unlock(&self, _cancel: &CancellationToken) -> AppResult<()> {
        Ok(())
    }

    async fn resolve(
        &self,
        reference: &CredentialRef,
        cancel: &CancellationToken,
    ) -> AppResult<ResolvedCredential>;
}

#[async_trait]
pub trait KnownHostsRepository: Send + Sync {
    async fn inspect(
        &self,
        endpoint: &HostEndpoint,
        identity: &HostKeyIdentity,
    ) -> AppResult<HostKeyStatus>;
    async fn inspect_strict(
        &self,
        endpoint: &HostEndpoint,
        identity: &HostKeyIdentity,
    ) -> AppResult<HostKeyStatus> {
        self.inspect(endpoint, identity).await
    }
    async fn record(&self, endpoint: &HostEndpoint, identity: &HostKeyIdentity) -> AppResult<()>;
    async fn record_unknown(
        &self,
        _endpoint: &HostEndpoint,
        _identity: &HostKeyIdentity,
    ) -> AppResult<()> {
        Err(AppError::unsupported(
            "This known_hosts store does not support a safe first-trust write",
        ))
    }
    /// Stores a changed key after the user confirmed it. `previous_fingerprint_sha256` is the
    /// fingerprint shown to the user; implementations must refuse if the stored key differs.
    async fn record_changed(
        &self,
        _endpoint: &HostEndpoint,
        _identity: &HostKeyIdentity,
        _previous_fingerprint_sha256: &str,
    ) -> AppResult<()> {
        Err(AppError::unsupported(
            "This known_hosts store does not support confirming a changed host key",
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SerialPortDescriptor {
    pub name: String,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub vendor_id: Option<u16>,
    pub product_id: Option<u16>,
    /// Another program has the port. Only what is known without opening the port: opening it would
    /// keep it from other programs for a moment and reset many boards through DTR and RTS.
    pub busy: bool,
}

#[async_trait]
pub trait SerialPortRepository: Send + Sync {
    async fn list(&self, cancel: CancellationToken) -> AppResult<Vec<SerialPortDescriptor>>;
}

#[derive(Clone)]
pub struct SerialPortService {
    repository: Arc<dyn SerialPortRepository>,
}

impl SerialPortService {
    pub fn new(repository: Arc<dyn SerialPortRepository>) -> Self {
        Self { repository }
    }

    pub async fn list(&self, cancel: CancellationToken) -> AppResult<Vec<SerialPortDescriptor>> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Listing serial devices was cancelled"));
        }
        let ports = self.repository.list(cancel.clone()).await?;
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Listing serial devices was cancelled"));
        }
        Ok(ports)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RemoteConnectionActivity {
    pub routes: usize,
    pub generation: u64,
}

#[async_trait]
pub trait RemoteConnectionService: Send + Sync {
    fn activity(&self) -> AppResult<RemoteConnectionActivity> {
        Err(AppError::unsupported("The SSH connection state is unavailable"))
    }
    async fn connect(
        &self,
        host_id: HostId,
        intent: ConnectionIntent,
        cancel: CancellationToken,
    ) -> AppResult<RemoteConnectionLease>;
}

#[derive(Clone)]
pub struct RemoteConnectionLease {
    inner: Arc<dyn RemoteConnectionHandle>,
}

impl RemoteConnectionLease {
    pub fn new(inner: Arc<dyn RemoteConnectionHandle>) -> Self {
        Self { inner }
    }
    pub fn host_id(&self) -> &HostId {
        self.inner.host_id()
    }
    pub fn capabilities(&self) -> ConnectionCapabilities {
        self.inner.capabilities()
    }
    pub fn shell_dialect(&self) -> RemoteShellDialect {
        self.inner.shell_dialect()
    }

    pub fn shell_kind(&self) -> RemoteShellKind {
        self.inner.shell_kind()
    }

    pub fn is_alive(&self) -> bool {
        self.inner.is_alive()
    }

    pub async fn open_terminal(
        &self,
        request: TerminalOpenRequest,
        cancel: CancellationToken,
    ) -> AppResult<SessionTransport> {
        self.require(ConnectionIntent::Terminal)?;
        self.inner.open_terminal(request, cancel).await
    }

    pub async fn exec_stream(
        &self,
        request: ExecRequest,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        self.require(ConnectionIntent::Exec)?;
        self.inner.exec_stream(request, cancel).await
    }

    pub async fn exec_shell(
        &self,
        request: ShellScriptRequest,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        self.require(ConnectionIntent::Exec)?;
        self.inner.exec_shell(request, cancel).await
    }

    pub async fn open_sftp(
        &self,
        request: OpenSftpRequest,
        cancel: CancellationToken,
    ) -> AppResult<SftpChannelHandle> {
        self.require(ConnectionIntent::Sftp)?;
        self.inner.open_sftp(request, cancel).await
    }

    pub async fn open_tunnel(
        &self,
        request: TunnelRequest,
        cancel: CancellationToken,
    ) -> AppResult<TunnelChannelHandle> {
        self.require(ConnectionIntent::Tunnel)?;
        self.inner.open_tunnel(request, cancel).await
    }

    pub async fn request_remote_forward(
        &self,
        request: RemoteForwardRequest,
        cancel: CancellationToken,
    ) -> AppResult<RemoteForwardHandle> {
        self.require(ConnectionIntent::Tunnel)?;
        self.inner.request_remote_forward(request, cancel).await
    }

    pub async fn close(&self, reason: &str) -> AppResult<()> {
        self.close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(5),
            reason,
        )
        .await
    }

    pub async fn close_until(&self, deadline: tokio::time::Instant, reason: &str) -> AppResult<()> {
        self.inner.close_until(deadline, reason).await
    }

    fn require(&self, intent: ConnectionIntent) -> AppResult<()> {
        let c = self.capabilities();
        let allowed = match intent {
            ConnectionIntent::Terminal => c.terminal,
            ConnectionIntent::Exec => c.exec,
            ConnectionIntent::Sftp => c.sftp,
            ConnectionIntent::Tunnel => c.tunnel,
        };
        if allowed {
            Ok(())
        } else {
            let capability = match intent {
                ConnectionIntent::Terminal => "terminal",
                ConnectionIntent::Exec => "exec",
                ConnectionIntent::Sftp => "sftp",
                ConnectionIntent::Tunnel => "tunnel",
            };
            Err(AppError::capability_not_supported(capability))
        }
    }
}

#[async_trait]
pub trait RemoteConnectionHandle: Send + Sync {
    fn host_id(&self) -> &HostId;
    fn capabilities(&self) -> ConnectionCapabilities;
    fn shell_dialect(&self) -> RemoteShellDialect;
    fn shell_kind(&self) -> RemoteShellKind {
        RemoteShellKind::Unknown
    }
    fn is_alive(&self) -> bool {
        true
    }
    async fn open_terminal(
        &self,
        request: TerminalOpenRequest,
        cancel: CancellationToken,
    ) -> AppResult<SessionTransport>;
    async fn exec_stream(
        &self,
        request: ExecRequest,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle>;
    async fn exec_shell(
        &self,
        request: ShellScriptRequest,
        cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle>;
    async fn open_sftp(
        &self,
        request: OpenSftpRequest,
        cancel: CancellationToken,
    ) -> AppResult<SftpChannelHandle>;
    async fn open_tunnel(
        &self,
        request: TunnelRequest,
        cancel: CancellationToken,
    ) -> AppResult<TunnelChannelHandle>;
    async fn request_remote_forward(
        &self,
        request: RemoteForwardRequest,
        cancel: CancellationToken,
    ) -> AppResult<RemoteForwardHandle>;
    async fn close_until(&self, deadline: tokio::time::Instant, reason: &str) -> AppResult<()>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalOpenRequest {
    pub term: String,
    pub size: TerminalSize,
    pub environment: BTreeMap<String, String>,
    pub command: Option<String>,
    pub program: Option<String>,
    pub args: Vec<String>,
    pub working_directory: Option<String>,
    /// Asks the server for its usual shell; a shell started this way has no integration.
    pub plain_shell: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecRequest {
    pub program: String,
    pub args: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub working_directory: Option<String>,
}

#[derive(Clone, Eq, PartialEq)]
pub struct ShellScriptRequest {
    pub script: String,
    pub environment: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Exited {
        code: Option<u32>,
        signal: Option<String>,
    },
}

#[async_trait]
pub trait RemoteCommandInput: Send + Sync {
    async fn write_stdin(&self, bytes: Vec<u8>) -> AppResult<()>;
    async fn close_stdin(&self) -> AppResult<()>;
}

#[derive(Clone)]
pub struct CommandInputHandle {
    inner: Arc<dyn RemoteCommandInput>,
}

impl CommandInputHandle {
    pub fn new(inner: Arc<dyn RemoteCommandInput>) -> Self {
        Self { inner }
    }

    pub async fn write_stdin(&self, bytes: impl Into<Vec<u8>>) -> AppResult<()> {
        self.inner.write_stdin(bytes.into()).await
    }

    pub async fn close_stdin(&self) -> AppResult<()> {
        self.inner.close_stdin().await
    }
}

#[async_trait]
pub trait RemoteCommandStream: Send + Sync {
    async fn next_event(&mut self) -> AppResult<Option<CommandEvent>>;
    fn input_handle(&self) -> CommandInputHandle;
    async fn close_until(&mut self, deadline: tokio::time::Instant) -> AppResult<()>;
    async fn close(&mut self) -> AppResult<()> {
        self.close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(5))
            .await
    }
}

pub struct CommandStreamHandle {
    inner: Box<dyn RemoteCommandStream>,
    input: CommandInputHandle,
}
impl CommandStreamHandle {
    pub fn new(inner: Box<dyn RemoteCommandStream>) -> Self {
        let input = inner.input_handle();
        Self { inner, input }
    }
    pub async fn next_event(&mut self) -> AppResult<Option<CommandEvent>> {
        self.inner.next_event().await
    }
    pub async fn write_stdin(&mut self, bytes: &[u8]) -> AppResult<()> {
        self.input.write_stdin(bytes.to_vec()).await
    }
    pub async fn close_stdin(&mut self) -> AppResult<()> {
        self.input.close_stdin().await
    }
    pub fn input_handle(&self) -> CommandInputHandle {
        self.input.clone()
    }
    pub async fn close(&mut self) -> AppResult<()> {
        self.inner.close().await
    }
    pub async fn close_until(&mut self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.inner.close_until(deadline).await
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OpenSftpRequest {
    pub lane: ChannelLane,
}

pub trait RemoteSftpChannelIo: AsyncDuplex {}
impl<T: AsyncDuplex> RemoteSftpChannelIo for T {}

pub struct SftpChannelHandle {
    inner: Pin<Box<dyn RemoteSftpChannelIo>>,
}
impl SftpChannelHandle {
    pub fn new(inner: Box<dyn RemoteSftpChannelIo>) -> Self {
        Self {
            inner: Box::into_pin(inner),
        }
    }
}
impl AsyncRead for SftpChannelHandle {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        self.inner.as_mut().poll_read(cx, buf)
    }
}
impl AsyncWrite for SftpChannelHandle {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.inner.as_mut().poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.inner.as_mut().poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.inner.as_mut().poll_shutdown(cx)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TunnelRequest {
    pub destination: TunnelEndpoint,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteForwardRequest {
    pub bind_host: String,
    pub bind_port: u16,
}

#[async_trait]
pub trait RemoteForwardListener: Send + Sync {
    async fn accept(&mut self, cancel: CancellationToken)
    -> AppResult<Option<TunnelChannelHandle>>;
    async fn close(&mut self) -> AppResult<()>;
    fn bind_endpoint(&self) -> (&str, u16);
}

pub struct RemoteForwardHandle {
    inner: Box<dyn RemoteForwardListener>,
}
impl RemoteForwardHandle {
    pub fn new(inner: Box<dyn RemoteForwardListener>) -> Self {
        Self { inner }
    }
    pub fn bind_endpoint(&self) -> (&str, u16) {
        self.inner.bind_endpoint()
    }
    pub async fn accept(
        &mut self,
        cancel: CancellationToken,
    ) -> AppResult<Option<TunnelChannelHandle>> {
        self.inner.accept(cancel).await
    }
    pub async fn close(&mut self) -> AppResult<()> {
        self.inner.close().await
    }
}
pub trait RemoteTunnelIo: AsyncDuplex {}
impl<T: AsyncDuplex> RemoteTunnelIo for T {}

pub struct TunnelChannelHandle {
    inner: Pin<Box<dyn RemoteTunnelIo>>,
}
impl TunnelChannelHandle {
    pub fn new(inner: Box<dyn RemoteTunnelIo>) -> Self {
        Self {
            inner: Box::into_pin(inner),
        }
    }
}
impl AsyncRead for TunnelChannelHandle {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        self.inner.as_mut().poll_read(cx, buf)
    }
}
impl AsyncWrite for TunnelChannelHandle {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        self.inner.as_mut().poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.inner.as_mut().poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        self.inner.as_mut().poll_shutdown(cx)
    }
}
