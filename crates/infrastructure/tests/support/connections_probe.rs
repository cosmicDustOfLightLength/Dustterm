
use super::*;
use std::sync::{
    Mutex as StdMutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use dustterm_application::{
    AppError,
    connections::{
        CommandStreamHandle, ConnectionIntent, ExecRequest, HostKeyIdentity, HostKeyStatus,
        OpenSftpRequest, RemoteConnectionHandle, RemoteConnectionLease, RemoteConnectionService,
        RemoteForwardHandle, RemoteForwardRequest, SftpChannelHandle, ShellScriptRequest,
        TerminalOpenRequest, TunnelChannelHandle, TunnelRequest,
    },
    sessions::{
        SessionOpenCleanupOwner, SessionTransport, SessionTransportControl,
        SessionTransportFactory, SessionTransportOpenError,
    },
};
use dustterm_domain::{
    connections::{ConnectionCapabilities, HostEndpoint, RemoteShellDialect},
    files::RemotePath,
    identity::HostId,
    sessions::{SerialSessionTarget, SessionExitStatus, SessionTarget, TerminalSize},
};
use tokio::{sync::Notify, time::Instant};
use tokio_util::sync::CancellationToken;

struct FixedKnownHosts {
    status: HostKeyStatus,
    trust_calls: AtomicUsize,
}

#[async_trait]
impl KnownHostsRepository for FixedKnownHosts {
    async fn inspect(
        &self,
        _endpoint: &HostEndpoint,
        _identity: &HostKeyIdentity,
    ) -> AppResult<HostKeyStatus> {
        Ok(self.status.clone())
    }

    async fn record(&self, _endpoint: &HostEndpoint, _identity: &HostKeyIdentity) -> AppResult<()> {
        self.trust_calls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

struct UnusedCredentials;

#[async_trait]
impl CredentialResolver for UnusedCredentials {
    async fn resolve(
        &self,
        _reference: &dustterm_domain::connections::CredentialRef,
        _cancel: &CancellationToken,
    ) -> AppResult<ResolvedCredential> {
        Err(AppError::infrastructure("SSH"))
    }
}

struct ProbeControl {
    close_calls: AtomicUsize,
    failing_closes: usize,
}

#[async_trait]
impl SessionTransportControl for ProbeControl {
    async fn resize(&self, _size: TerminalSize) -> AppResult<()> {
        Ok(())
    }

    async fn close_until(&self, _deadline: Instant) -> AppResult<()> {
        let call = self.close_calls.fetch_add(1, Ordering::AcqRel);
        if call < self.failing_closes {
            Err(AppError::infrastructure("Test transport cleanup"))
        } else {
            Ok(())
        }
    }

    async fn wait_exit(&self) -> AppResult<SessionExitStatus> {
        Ok(SessionExitStatus {
            code: Some(0),
            signal: None,
            success: true,
        })
    }
}

struct FakeTransportFactory {
    control: Arc<ProbeControl>,
    open_calls: AtomicUsize,
    last_target: StdMutex<Option<SessionTarget>>,
}

#[async_trait]
impl SessionTransportFactory for FakeTransportFactory {
    async fn open(
        &self,
        target: &SessionTarget,
        _size: TerminalSize,
        _cancel: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        self.open_calls.fetch_add(1, Ordering::AcqRel);
        *self.last_target.lock().expect("fake target mutex") = Some(target.clone());
        Ok(SessionTransport {
            reader: Box::pin(tokio::io::empty()),
            writer: Box::pin(tokio::io::sink()),
            control: self.control.clone(),
            shell_dialect: RemoteShellDialect::Unknown,
            process_id: None,
            shell_integration_enabled: false,
            shell_editing_nonce: None,
        })
    }
}

struct RetryableOpenCleanup {
    close_calls: AtomicUsize,
}

#[async_trait]
impl SessionOpenCleanupOwner for RetryableOpenCleanup {
    async fn close_until(&self, _deadline: Instant) -> AppResult<()> {
        if self.close_calls.fetch_add(1, Ordering::AcqRel) == 0 {
            Err(AppError::infrastructure("Test open cleanup"))
        } else {
            Ok(())
        }
    }
}

struct FailedOpenFactory {
    cleanup: Arc<RetryableOpenCleanup>,
}

#[async_trait]
impl SessionTransportFactory for FailedOpenFactory {
    async fn open(
        &self,
        _target: &SessionTarget,
        _size: TerminalSize,
        _cancel: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        let cleanup: Arc<dyn SessionOpenCleanupOwner> = self.cleanup.clone();
        Err(SessionTransportOpenError::with_cleanup(
            AppError::infrastructure("Test transport open failure"),
            cleanup,
        ))
    }
}

struct CancellationWaitingFactory {
    started: Notify,
}

#[async_trait]
impl SessionTransportFactory for CancellationWaitingFactory {
    async fn open(
        &self,
        _target: &SessionTarget,
        _size: TerminalSize,
        cancellation: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        self.started.notify_one();
        cancellation.cancelled().await;
        Err(SessionTransportOpenError::new(AppError::cancelled(
            "Test probe",
        )))
    }
}

struct DelayedOpenFactory {
    started: Notify,
    release: Notify,
    control: Arc<ProbeControl>,
}

#[async_trait]
impl SessionTransportFactory for DelayedOpenFactory {
    async fn open(
        &self,
        _target: &SessionTarget,
        _size: TerminalSize,
        _cancel: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        self.started.notify_one();
        self.release.notified().await;
        Ok(SessionTransport {
            reader: Box::pin(tokio::io::empty()),
            writer: Box::pin(tokio::io::sink()),
            control: self.control.clone(),
            shell_dialect: RemoteShellDialect::Unknown,
            process_id: None,
            shell_integration_enabled: false,
            shell_editing_nonce: None,
        })
    }
}

fn transient_target(protocol: RemoteProtocol) -> ConnectionProbeTarget {
    let serial = (protocol == RemoteProtocol::Serial)
        .then(|| SerialSessionTarget::new(std::path::PathBuf::from("probe-device")));
    ConnectionProbeTarget {
        profile: HostConnectionProfile {
            host_id: HostId::new(),
            protocol,
            endpoint: HostEndpoint {
                host: "127.0.0.1".to_owned(),
                port: 2323,
                username: String::new(),
            },
            authentication: None,
            shell_dialect: RemoteShellDialect::Unknown,
            connect_timeout_ms: 1_000,
            keepalive_interval_ms: None,
            forward_agent: false,
            host_key_policy: Default::default(),
        },
        sftp_remote_start_directory: (protocol == RemoteProtocol::Sftp)
            .then(|| RemotePath::parse("/").expect("static SFTP root path")),
        check_optional_sftp: false,
        serial,
        timeout: Duration::from_secs(5),
        transient_credentials: Vec::new(),
    }
}

#[tokio::test]
async fn telnet_probe_reuses_factory_and_closes_transient_transport() {
    let control = Arc::new(ProbeControl {
        close_calls: AtomicUsize::new(0),
        failing_closes: 0,
    });
    let factory = Arc::new(FakeTransportFactory {
        control: control.clone(),
        open_calls: AtomicUsize::new(0),
        last_target: StdMutex::new(None),
    });
    let backend = SystemConnectionProbe::new(
        Arc::new(UnusedCredentials),
        Arc::new(FixedKnownHosts {
            status: HostKeyStatus::Unknown,
            trust_calls: AtomicUsize::new(0),
        }),
        factory.clone(),
    );

    let outcome = backend
        .probe(
            transient_target(RemoteProtocol::Telnet),
            CancellationToken::new(),
        )
        .await
        .expect("fake Telnet transport should open and close");

    assert_eq!(
        outcome,
        ConnectionProbeOutcome::Verified(ProbeVerificationLevel::TelnetTransportConnected)
    );
    assert_eq!(factory.open_calls.load(Ordering::Acquire), 1);
    let target = factory
        .last_target
        .lock()
        .expect("fake target mutex")
        .clone();
    let Some(SessionTarget::Telnet(target)) = target else {
        panic!("Telnet probe must route through the injected terminal factory");
    };
    assert_eq!(target.host, "127.0.0.1");
    assert_eq!(target.port, 2323);
    assert_eq!(control.close_calls.load(Ordering::Acquire), 1);
}

#[tokio::test]
async fn failed_transport_close_is_retained_for_shutdown_retry() {
    let control = Arc::new(ProbeControl {
        close_calls: AtomicUsize::new(0),
        failing_closes: 1,
    });
    let factory = Arc::new(FakeTransportFactory {
        control: control.clone(),
        open_calls: AtomicUsize::new(0),
        last_target: StdMutex::new(None),
    });
    let backend = SystemConnectionProbe::new(
        Arc::new(UnusedCredentials),
        Arc::new(FixedKnownHosts {
            status: HostKeyStatus::Unknown,
            trust_calls: AtomicUsize::new(0),
        }),
        factory.clone(),
    );

    assert!(
        backend
            .probe(
                transient_target(RemoteProtocol::Serial),
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert_eq!(backend.pending_cleanup.owners.lock().await.len(), 1);
    let target = factory
        .last_target
        .lock()
        .expect("fake target mutex")
        .clone();
    let Some(SessionTarget::Serial(target)) = target else {
        panic!("Serial probe must route through the injected terminal factory");
    };
    assert_eq!(target.device, std::path::PathBuf::from("probe-device"));
    assert_eq!(target.baud_rate, 9600);
    assert_eq!(
        target.data_bits,
        dustterm_domain::sessions::SerialDataBits::Eight
    );
    assert_eq!(
        target.stop_bits,
        dustterm_domain::sessions::SerialStopBits::One
    );
    assert_eq!(target.parity, dustterm_domain::sessions::SerialParity::None);
    assert_eq!(
        target.flow_control,
        dustterm_domain::sessions::SerialFlowControl::None
    );

    backend
        .shutdown_until(Instant::now() + Duration::from_secs(2))
        .await
        .expect("shutdown retry should release the retained control");
    assert_eq!(control.close_calls.load(Ordering::Acquire), 2);
    assert!(backend.pending_cleanup.owners.lock().await.is_empty());
}

#[tokio::test]
async fn failed_open_owner_is_retained_until_shutdown() {
    let cleanup = Arc::new(RetryableOpenCleanup {
        close_calls: AtomicUsize::new(0),
    });
    let backend = SystemConnectionProbe::new(
        Arc::new(UnusedCredentials),
        Arc::new(FixedKnownHosts {
            status: HostKeyStatus::Unknown,
            trust_calls: AtomicUsize::new(0),
        }),
        Arc::new(FailedOpenFactory {
            cleanup: cleanup.clone(),
        }),
    );

    assert!(
        backend
            .probe(
                transient_target(RemoteProtocol::Telnet),
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert_eq!(cleanup.close_calls.load(Ordering::Acquire), 1);
    assert_eq!(backend.pending_cleanup.owners.lock().await.len(), 1);

    backend
        .shutdown_until(Instant::now() + Duration::from_secs(2))
        .await
        .expect("shutdown should retry the open cleanup owner");
    assert_eq!(cleanup.close_calls.load(Ordering::Acquire), 2);
    assert!(backend.pending_cleanup.owners.lock().await.is_empty());
}

#[tokio::test]
async fn shutdown_cancels_and_joins_probe_workers_before_draining_cleanup() {
    let factory = Arc::new(CancellationWaitingFactory {
        started: Notify::new(),
    });
    let backend = Arc::new(SystemConnectionProbe::new(
        Arc::new(UnusedCredentials),
        Arc::new(FixedKnownHosts {
            status: HostKeyStatus::Unknown,
            trust_calls: AtomicUsize::new(0),
        }),
        factory.clone(),
    ));
    let worker = {
        let backend = backend.clone();
        tokio::spawn(async move {
            backend
                .probe(
                    transient_target(RemoteProtocol::Telnet),
                    CancellationToken::new(),
                )
                .await
        })
    };
    factory.started.notified().await;

    backend
        .shutdown_until(Instant::now() + Duration::from_secs(2))
        .await
        .expect("shutdown should wait for cancelled probe worker");
    assert!(worker.await.expect("probe join").is_err());
    assert!(
        backend
            .probe(
                transient_target(RemoteProtocol::Telnet),
                CancellationToken::new(),
            )
            .await
            .is_err(),
        "closed intake must reject new probes"
    );
}

#[tokio::test]
async fn shutdown_timeout_keeps_worker_tracked_for_a_later_drain() {
    let control = Arc::new(ProbeControl {
        close_calls: AtomicUsize::new(0),
        failing_closes: 0,
    });
    let factory = Arc::new(DelayedOpenFactory {
        started: Notify::new(),
        release: Notify::new(),
        control: control.clone(),
    });
    let backend = Arc::new(SystemConnectionProbe::new(
        Arc::new(UnusedCredentials),
        Arc::new(FixedKnownHosts {
            status: HostKeyStatus::Unknown,
            trust_calls: AtomicUsize::new(0),
        }),
        factory.clone(),
    ));
    let worker = {
        let backend = backend.clone();
        tokio::spawn(async move {
            backend
                .probe(
                    transient_target(RemoteProtocol::Telnet),
                    CancellationToken::new(),
                )
                .await
        })
    };
    factory.started.notified().await;

    assert!(
        backend.shutdown_until(Instant::now()).await.is_err(),
        "shutdown must report its expired absolute deadline"
    );
    factory.release.notify_one();
    assert!(worker.await.expect("probe join").is_err());

    backend
        .shutdown_until(Instant::now() + Duration::from_secs(2))
        .await
        .expect("a later shutdown call should join the still tracked worker");
    assert_eq!(control.close_calls.load(Ordering::Acquire), 1);
}

#[derive(Clone, Copy)]
enum SftpDirectoryFixtureMode {
    Accessible,
    Inaccessible,
    WaitForCancellation,
}

struct SftpDirectoryFixtureState {
    mode: SftpDirectoryFixtureMode,
    expected_path: String,
    requested_paths: StdMutex<Vec<String>>,
    read_directory_calls: AtomicUsize,
    read_directory_started: Notify,
    release_read_directory: Notify,
    handler_drop_count: AtomicUsize,
    handler_dropped: Notify,
    lease_close_count: AtomicUsize,
}

struct SftpDirectoryFixtureHandler {
    state: Arc<SftpDirectoryFixtureState>,
}

impl Drop for SftpDirectoryFixtureHandler {
    fn drop(&mut self) {
        self.state.handler_drop_count.fetch_add(1, Ordering::AcqRel);
        self.state.handler_dropped.notify_one();
    }
}

impl russh_sftp::server::Handler for SftpDirectoryFixtureHandler {
    type Error = russh_sftp::server::StatusReply;

    fn unimplemented(&self) -> Self::Error {
        russh_sftp::protocol::StatusCode::OpUnsupported.into()
    }

    async fn opendir(
        &mut self,
        id: u32,
        path: String,
    ) -> Result<russh_sftp::protocol::Handle, Self::Error> {
        self.state
            .requested_paths
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(path.clone());
        if path != self.state.expected_path {
            return Err(russh_sftp::protocol::StatusCode::NoSuchFile.into());
        }
        if matches!(self.state.mode, SftpDirectoryFixtureMode::Inaccessible) {
            return Err(russh_sftp::protocol::StatusCode::PermissionDenied.into());
        }
        Ok(russh_sftp::protocol::Handle {
            id,
            handle: "fixture-directory".to_owned(),
        })
    }

    async fn readdir(
        &mut self,
        _id: u32,
        _handle: String,
    ) -> Result<russh_sftp::protocol::Name, Self::Error> {
        self.state
            .read_directory_calls
            .fetch_add(1, Ordering::AcqRel);
        if matches!(
            self.state.mode,
            SftpDirectoryFixtureMode::WaitForCancellation
        ) {
            self.state.read_directory_started.notify_one();
            self.state.release_read_directory.notified().await;
        }
        Err(russh_sftp::protocol::StatusCode::Eof.into())
    }

    async fn close(
        &mut self,
        id: u32,
        _handle: String,
    ) -> Result<russh_sftp::protocol::Status, Self::Error> {
        Ok(russh_sftp::protocol::Status {
            id,
            status_code: russh_sftp::protocol::StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}

struct SftpDirectoryFixtureHandle {
    host_id: HostId,
    state: Arc<SftpDirectoryFixtureState>,
}

#[async_trait]
impl RemoteConnectionHandle for SftpDirectoryFixtureHandle {
    fn host_id(&self) -> &HostId {
        &self.host_id
    }

    fn capabilities(&self) -> ConnectionCapabilities {
        ConnectionCapabilities::for_protocol(RemoteProtocol::Sftp)
    }

    fn shell_dialect(&self) -> RemoteShellDialect {
        RemoteShellDialect::Unknown
    }

    async fn open_terminal(
        &self,
        _request: TerminalOpenRequest,
        _cancel: CancellationToken,
    ) -> AppResult<SessionTransport> {
        Err(AppError::unsupported(
            "SFTP probe fixture terminal is unavailable",
        ))
    }

    async fn exec_stream(
        &self,
        _request: ExecRequest,
        _cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        Err(AppError::unsupported(
            "SFTP probe fixture exec is unavailable",
        ))
    }

    async fn exec_shell(
        &self,
        _request: ShellScriptRequest,
        _cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        Err(AppError::unsupported(
            "SFTP probe fixture shell is unavailable",
        ))
    }

    async fn open_sftp(
        &self,
        _request: OpenSftpRequest,
        cancel: CancellationToken,
    ) -> AppResult<SftpChannelHandle> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("SFTP probe fixture open cancelled"));
        }
        let (client, server) = tokio::io::duplex(64 * 1024);
        russh_sftp::server::run(
            server,
            SftpDirectoryFixtureHandler {
                state: Arc::clone(&self.state),
            },
        )
        .await;
        Ok(SftpChannelHandle::new(Box::new(client)))
    }

    async fn open_tunnel(
        &self,
        _request: TunnelRequest,
        _cancel: CancellationToken,
    ) -> AppResult<TunnelChannelHandle> {
        Err(AppError::unsupported(
            "SFTP probe fixture tunnel is unavailable",
        ))
    }

    async fn request_remote_forward(
        &self,
        _request: RemoteForwardRequest,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteForwardHandle> {
        Err(AppError::unsupported(
            "SFTP probe fixture forwarding is unavailable",
        ))
    }

    async fn close_until(&self, _deadline: Instant, _reason: &str) -> AppResult<()> {
        self.state.lease_close_count.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }
}

struct SftpDirectoryFixtureService {
    handle: Arc<SftpDirectoryFixtureHandle>,
}

#[async_trait]
impl RemoteConnectionService for SftpDirectoryFixtureService {
    async fn connect(
        &self,
        _host_id: HostId,
        _intent: ConnectionIntent,
        cancel: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("SFTP probe fixture connect cancelled"));
        }
        let handle: Arc<dyn RemoteConnectionHandle> = Arc::clone(&self.handle) as _;
        Ok(RemoteConnectionLease::new(handle))
    }
}

fn sftp_directory_fixture(
    mode: SftpDirectoryFixtureMode,
    expected_path: &str,
) -> (
    Arc<SftpDirectoryFixtureService>,
    Arc<SftpDirectoryFixtureState>,
) {
    let state = Arc::new(SftpDirectoryFixtureState {
        mode,
        expected_path: expected_path.to_owned(),
        requested_paths: StdMutex::new(Vec::new()),
        read_directory_calls: AtomicUsize::new(0),
        read_directory_started: Notify::new(),
        release_read_directory: Notify::new(),
        handler_drop_count: AtomicUsize::new(0),
        handler_dropped: Notify::new(),
        lease_close_count: AtomicUsize::new(0),
    });
    let handle = Arc::new(SftpDirectoryFixtureHandle {
        host_id: HostId::new(),
        state: Arc::clone(&state),
    });
    (Arc::new(SftpDirectoryFixtureService { handle }), state)
}

#[tokio::test]
async fn sftp_probe_requires_listable_start_directory_and_releases_resources() {
    let path = RemotePath::parse("/srv/dustterm").expect("valid fixture path");
    let (service, state) =
        sftp_directory_fixture(SftpDirectoryFixtureMode::Accessible, path.as_str());
    let target = transient_target(RemoteProtocol::Sftp);
    let result = connect_and_check_sftp(
        service.as_ref(),
        &target.profile,
        Some(&path),
        false,
        &CancellationToken::new(),
        ProbeDeadlines::from_timeout(Duration::from_secs(2)),
    )
    .await
    .expect("listable directory proves SFTP is ready");

    assert_eq!(
        result,
        ConnectionProbeOutcome::Verified(ProbeVerificationLevel::SftpDirectoryAccessible)
    );
    assert_eq!(
        *state
            .requested_paths
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()),
        [path.as_str()]
    );
    assert_eq!(state.read_directory_calls.load(Ordering::Acquire), 1);
    assert_eq!(state.lease_close_count.load(Ordering::Acquire), 1);
    wait_for_sftp_fixture_channel_close(&state).await;
}

#[tokio::test]
async fn ssh_probe_reports_optional_sftp_success_separately() {
    let path = RemotePath::parse("/srv/ssh-files").expect("valid fixture path");
    let (service, state) =
        sftp_directory_fixture(SftpDirectoryFixtureMode::Accessible, path.as_str());
    let target = transient_target(RemoteProtocol::Ssh);
    let result = connect_and_check_sftp(
        service.as_ref(),
        &target.profile,
        Some(&path),
        true,
        &CancellationToken::new(),
        ProbeDeadlines::from_timeout(Duration::from_secs(2)),
    )
    .await
    .expect("SSH authentication result remains successful");

    assert_eq!(
        result,
        ConnectionProbeOutcome::SshAuthenticated {
            sftp: SftpProbeStatus::Available,
        }
    );
    assert_eq!(state.read_directory_calls.load(Ordering::Acquire), 1);
    assert_eq!(state.lease_close_count.load(Ordering::Acquire), 1);
    wait_for_sftp_fixture_channel_close(&state).await;
}

#[tokio::test]
async fn ssh_probe_keeps_authentication_success_when_optional_sftp_fails() {
    let path = RemotePath::parse("/srv/private").expect("valid fixture path");
    let (service, state) =
        sftp_directory_fixture(SftpDirectoryFixtureMode::Inaccessible, path.as_str());
    let target = transient_target(RemoteProtocol::Ssh);
    let result = connect_and_check_sftp(
        service.as_ref(),
        &target.profile,
        Some(&path),
        true,
        &CancellationToken::new(),
        ProbeDeadlines::from_timeout(Duration::from_secs(2)),
    )
    .await
    .expect("optional SFTP failure must not fail SSH authentication");

    assert_eq!(
        result,
        ConnectionProbeOutcome::SshAuthenticated {
            sftp: SftpProbeStatus::Failed {
                code: dustterm_application::PublicErrorCode::Conflict,
                message: "The SFTP start directory is not accessible",
            },
        }
    );
    assert_eq!(state.lease_close_count.load(Ordering::Acquire), 1);
    wait_for_sftp_fixture_channel_close(&state).await;
}

#[tokio::test]
async fn sftp_probe_rejects_inaccessible_start_directory_and_releases_resources() {
    let path = RemotePath::parse("/srv/private").expect("valid fixture path");
    let (service, state) =
        sftp_directory_fixture(SftpDirectoryFixtureMode::Inaccessible, path.as_str());
    let target = transient_target(RemoteProtocol::Sftp);
    let error = connect_and_check_sftp(
        service.as_ref(),
        &target.profile,
        Some(&path),
        false,
        &CancellationToken::new(),
        ProbeDeadlines::from_timeout(Duration::from_secs(2)),
    )
    .await
    .expect_err("permission denied directory must fail the probe");

    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Conflict
    );
    assert_eq!(state.read_directory_calls.load(Ordering::Acquire), 0);
    assert_eq!(state.lease_close_count.load(Ordering::Acquire), 1);
    wait_for_sftp_fixture_channel_close(&state).await;
}

#[tokio::test]
async fn sftp_probe_cancellation_closes_session_and_lease() {
    let path = RemotePath::parse("/srv/waiting").expect("valid fixture path");
    let (service, state) =
        sftp_directory_fixture(SftpDirectoryFixtureMode::WaitForCancellation, path.as_str());
    let target = transient_target(RemoteProtocol::Sftp);
    let cancellation = CancellationToken::new();
    let worker_cancellation = cancellation.clone();
    let worker_path = path.clone();
    let worker = tokio::spawn(async move {
        connect_and_check_sftp(
            service.as_ref(),
            &target.profile,
            Some(&worker_path),
            false,
            &worker_cancellation,
            ProbeDeadlines::from_timeout(Duration::from_secs(3)),
        )
        .await
    });
    tokio::time::timeout(
        Duration::from_secs(2),
        state.read_directory_started.notified(),
    )
    .await
    .expect("fixture reached READDIR");
    cancellation.cancel();

    let error = tokio::time::timeout(Duration::from_secs(2), worker)
        .await
        .expect("cancelled SFTP probe finishes cleanup")
        .expect("probe worker joins")
        .expect_err("cancellation must not report directory success");
    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Cancelled
    );
    assert_eq!(state.lease_close_count.load(Ordering::Acquire), 1);

    assert_eq!(state.read_directory_calls.load(Ordering::Acquire), 1);
    state.release_read_directory.notify_one();
    wait_for_sftp_fixture_channel_close(&state).await;
}

async fn wait_for_sftp_fixture_channel_close(state: &SftpDirectoryFixtureState) {
    tokio::time::timeout(Duration::from_secs(2), state.handler_dropped.notified())
        .await
        .expect("closing the SFTP session releases its server-side channel");
    assert_eq!(state.handler_drop_count.load(Ordering::Acquire), 1);
}
