
mod support;

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use dustterm_application::{
    AppError, AppResult, AuthenticationFailureReason, PublicErrorCode,
    connections::{
        CommandEvent, CommandStreamHandle, ConnectionIntent, CredentialResolver, ExecRequest,
        HostKeyIdentity, HostKeyStatus, KnownHostsRepository, OpenSftpRequest,
        RemoteConnectionHandle, RemoteConnectionLease, RemoteConnectionService,
        RemoteForwardHandle, RemoteForwardRequest, RemoteShellKind, ResolvedCredential,
        SftpChannelHandle, ShellScriptRequest, TerminalOpenRequest, TunnelChannelHandle,
        TunnelRequest,
    },
    sessions::{
        CreateSessionRequest, SessionService, SessionTransport, SessionTransportFactory,
        UiInputProjection, UiSessionBinding, UiTerminalInputRequest,
    },
};
use dustterm_domain::{
    connections::{
        ChannelLane, ConnectionCapabilities, CredentialRef, HostConnectionProfile, HostEndpoint,
        RemoteProtocol, RemoteShellDialect, SshAuthentication,
        TunnelEndpoint,
    },
    identity::{HostId, PaneId, TabId},
    sessions::{
        SessionExitStatus, SessionLifecycle, SessionOwner, SessionTarget, SshInitialCommand,
        SshSessionTarget, TerminalSize,
    },
};
#[allow(
    dead_code)]
#[path = "../src/connections/exec.rs"]
mod exec;
use exec::encode_exec_command;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use support::ssh_harness::{
    SshServerFixture, SshServerOptions, TestCredentialResolver, TestKnownHostsRepository,
    connection_service,
};

use dustterm_infrastructure::{
    connections::SshSessionTransportFactory,
    sessions::{SessionManager, SessionRuntimeConfig},
};
use dustterm_terminal::input::{
    InputModifiers, KeyPhase, TerminalInputEvent, TerminalKey, TerminalKeyEvent,
};

fn profile_for(
    server: &SshServerFixture,
    protocol: RemoteProtocol,
    authentication: SshAuthentication,
) -> HostConnectionProfile {
    HostConnectionProfile {
        host_id: HostId::new(),
        protocol,
        endpoint: HostEndpoint {
            host: server.address.ip().to_string(),
            port: server.address.port(),
            username: "dustterm".to_owned(),
        },
        authentication: Some(authentication),
        shell_dialect: RemoteShellDialect::Posix,
        connect_timeout_ms: 2_000,
        keepalive_interval_ms: None,
        forward_agent: false,
        host_key_policy: Default::default(),
    }
}

fn trusted_known_hosts(
    server: &SshServerFixture,
    endpoint: &HostEndpoint,
) -> Arc<TestKnownHostsRepository> {
    let known_hosts = Arc::new(TestKnownHostsRepository::default());
    known_hosts.trust_fingerprint(endpoint, "ecdsa-sha2-nistp256", &server.fingerprint_sha256);
    known_hosts
}

fn observed_identity(server: &SshServerFixture) -> HostKeyIdentity {
    HostKeyIdentity {
        algorithm: "ecdsa-sha2-nistp256".to_owned(),
        fingerprint_sha256: server.fingerprint_sha256.clone(),
        public_key_openssh: String::new(),
    }
}

struct ReadOnlyKnownHostsRepository {
    entries: TestKnownHostsRepository,
    trust_attempts: AtomicUsize,
}

impl ReadOnlyKnownHostsRepository {
    fn new() -> Self {
        Self {
            entries: TestKnownHostsRepository::default(),
            trust_attempts: AtomicUsize::new(0),
        }
    }

    fn seed_fingerprint(&self, endpoint: &HostEndpoint, fingerprint: &str) {
        self.entries
            .trust_fingerprint(endpoint, "ecdsa-sha2-nistp256", fingerprint);
    }
}

#[async_trait::async_trait]
impl KnownHostsRepository for ReadOnlyKnownHostsRepository {
    async fn inspect(
        &self,
        endpoint: &HostEndpoint,
        identity: &HostKeyIdentity,
    ) -> AppResult<HostKeyStatus> {
        self.entries.inspect(endpoint, identity).await
    }

    async fn record(&self, _endpoint: &HostEndpoint, _identity: &HostKeyIdentity) -> AppResult<()> {
        self.trust_attempts.fetch_add(1, Ordering::Relaxed);
        Err(AppError::unsupported("test known_hosts is read-only"))
    }

    async fn record_unknown(
        &self,
        endpoint: &HostEndpoint,
        identity: &HostKeyIdentity,
    ) -> AppResult<()> {
        self.record(endpoint, identity).await
    }
}

fn password_setup(
    server: &SshServerFixture,
) -> (HostConnectionProfile, Arc<TestCredentialResolver>) {
    let credential_ref = CredentialRef::new("test:password").expect("static ref is valid");
    let profile = profile_for(
        server,
        RemoteProtocol::Ssh,
        SshAuthentication::Password {
            secret: credential_ref,
        },
    );
    let credentials = Arc::new(TestCredentialResolver::default());
    credentials.insert_password("test:password", "test-password");
    (profile, credentials)
}

fn ssh_session_target(host_id: HostId) -> SessionTarget {
    SessionTarget::Ssh(SshSessionTarget {
        host_id,
        working_directory: None,
        command: None,
    })
}

async fn wait_for_counter(counter: &AtomicUsize, expected: usize) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while counter.load(Ordering::Relaxed) < expected {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("SSH fixture reaches the expected lifecycle event");
}

async fn open_tunnel_lease(server: &SshServerFixture) -> RemoteConnectionLease {
    let (profile, credentials) = password_setup(server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(server, &profile.endpoint);
    connection_service(profile, credentials, known_hosts)
        .connect(host_id, ConnectionIntent::Tunnel, CancellationToken::new())
        .await
        .expect("loopback tunnel lease opens with an explicitly trusted host key")
}

async fn wait_for_all_fixture_connections_closed(server: &SshServerFixture) {
    let accepted = server.accepted_connections.load(Ordering::Relaxed);
    assert!(accepted > 0, "fixture accepted at least one SSH connection");
    wait_for_counter(&server.closed_connections, accepted).await;
}

#[tokio::test]
async fn fixed_remote_forward_uses_requested_port_and_cancels_same_port() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_remote_forward: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let lease = open_tunnel_lease(&server).await;
    let requested_port = 30_471;
    let mut listener = lease
        .request_remote_forward(
            RemoteForwardRequest {
                bind_host: "127.0.0.1".to_owned(),
                bind_port: requested_port,
            },
            CancellationToken::new(),
        )
        .await
        .expect("fixed remote-forward accepts russh's empty success reply");

    assert_eq!(listener.bind_endpoint(), ("127.0.0.1", requested_port));
    listener
        .close()
        .await
        .expect("remote listener is explicitly cancelled");
    assert_eq!(
        *server
            .remote_forward_cancellations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()),
        vec![("127.0.0.1".to_owned(), u32::from(requested_port))]
    );
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "fixed remote-forward test complete",
        )
        .await
        .expect("SSH lease closes after its listener");
    server.shutdown().await;
}

#[tokio::test]
async fn dynamic_remote_forward_uses_server_assigned_port() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_remote_forward: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let lease = open_tunnel_lease(&server).await;
    let assigned_port = 41_321;
    let mut listener = lease
        .request_remote_forward(
            RemoteForwardRequest {
                bind_host: "127.0.0.1".to_owned(),
                bind_port: 0,
            },
            CancellationToken::new(),
        )
        .await
        .expect("server assigns a dynamic remote-forward port");

    assert_eq!(
        listener.bind_endpoint(),
        ("127.0.0.1", assigned_port as u16)
    );
    listener
        .close()
        .await
        .expect("assigned listener is cancelled");
    assert_eq!(
        *server
            .remote_forward_cancellations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()),
        vec![("127.0.0.1".to_owned(), assigned_port)]
    );
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "dynamic remote-forward test complete",
        )
        .await
        .expect("SSH lease closes after its listener");
    server.shutdown().await;
}

#[tokio::test]
async fn rejected_remote_forward_requires_cancel_ack_or_peer_reconnect() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let lease = open_tunnel_lease(&server).await;
    let fixed = RemoteForwardRequest {
        bind_host: "127.0.0.1".to_owned(),
        bind_port: 30_472,
    };
    let dynamic = RemoteForwardRequest {
        bind_host: "127.0.0.1".to_owned(),
        bind_port: 0,
    };

    let mut failure_codes = Vec::new();
    for request in [fixed.clone(), fixed.clone(), dynamic.clone()] {
        let error = lease
            .request_remote_forward(request, CancellationToken::new())
            .await
            .err()
            .expect("rejected request must not publish a listener");
        failure_codes.push(error.public_code());
    }
    let blocked_error = lease
        .request_remote_forward(dynamic.clone(), CancellationToken::new())
        .await
        .err()
        .expect("ambiguous dynamic rejection must block a new pending slot");
    let requests_before_reconnect = server.remote_forward_request_count.load(Ordering::Relaxed);
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "rejected remote-forward test complete",
        )
        .await
        .expect("unknown setup owner closes before reconnect");
    wait_for_all_fixture_connections_closed(&server).await;

    let reconnected_lease = open_tunnel_lease(&server).await;
    let error = reconnected_lease
        .request_remote_forward(dynamic, CancellationToken::new())
        .await
        .err()
        .expect("a new peer reaches the server instead of inheriting blocked pending");
    failure_codes.push(error.public_code());
    reconnected_lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "rejected remote-forward reconnect test complete",
        )
        .await
        .expect("reconnected setup lease closes");
    wait_for_all_fixture_connections_closed(&server).await;
    let request_count = server.remote_forward_request_count.load(Ordering::Relaxed);
    let cancellations = server
        .remote_forward_cancellations
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    server.shutdown().await;

    assert_eq!(
        failure_codes,
        vec![dustterm_application::PublicErrorCode::Infrastructure; 4]
    );
    assert_eq!(
        blocked_error.public_code(),
        dustterm_application::PublicErrorCode::Conflict
    );
    assert_eq!(
        blocked_error.public_message(),
        "The result of the earlier dynamic forward is unknown; close this connection, reconnect and try again"
    );
    assert_eq!(requests_before_reconnect, 3);
    assert_eq!(
        request_count, 4,
        "only reconnect permits another dynamic request"
    );
    assert_eq!(
        cancellations,
        vec![
            ("127.0.0.1".to_owned(), u32::from(fixed.bind_port)),
            ("127.0.0.1".to_owned(), u32::from(fixed.bind_port)),
        ]
    );
}

#[tokio::test]
async fn cancelled_dynamic_remote_forward_closes_setup_lease() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_remote_forward: true,
        remote_forward_first_request_delay: std::time::Duration::from_millis(150),
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let lease = open_tunnel_lease(&server).await;
    let cancel = CancellationToken::new();
    let request_lease = lease.clone();
    let request_cancel = cancel.clone();
    let request_task = tokio::spawn(async move {
        request_lease
            .request_remote_forward(
                RemoteForwardRequest {
                    bind_host: "127.0.0.1".to_owned(),
                    bind_port: 0,
                },
                request_cancel,
            )
            .await
    });
    wait_for_counter(&server.remote_forward_request_count, 1).await;
    cancel.cancel();
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), request_task)
        .await
        .expect("cancelled request returns promptly")
        .expect("request task does not panic");
    let error = result
        .err()
        .expect("cancelled request is not published as a listener");
    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Cancelled
    );
    let retry_error = lease
        .request_remote_forward(
            RemoteForwardRequest {
                bind_host: "127.0.0.1".to_owned(),
                bind_port: 0,
            },
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("unknown dynamic result blocks a new pending slot on this peer");
    assert_eq!(
        retry_error.public_code(),
        dustterm_application::PublicErrorCode::Conflict
    );
    assert_eq!(
        retry_error.public_message(),
        "The result of the earlier dynamic forward is unknown; close this connection, reconnect and try again"
    );
    assert_eq!(
        server.remote_forward_request_count.load(Ordering::Relaxed),
        1,
        "blocked retry must not create another remote listener"
    );

    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "cancelled dynamic remote-forward setup complete",
        )
        .await
        .expect("failed setup closes its dedicated SSH lease");
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn cancelled_fixed_remote_forward_reuses_port_only_after_cancel_ack() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_remote_forward: true,
        remote_forward_first_request_delay: std::time::Duration::from_millis(500),
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let lease = open_tunnel_lease(&server).await;
    let request = RemoteForwardRequest {
        bind_host: "127.0.0.1".to_owned(),
        bind_port: 30_473,
    };
    let cancel = CancellationToken::new();
    let (result, ()) = tokio::join!(
        lease.request_remote_forward(request.clone(), cancel.clone()),
        async {
            wait_for_counter(&server.remote_forward_request_count, 1).await;
            cancel.cancel();
        }
    );
    let error = result
        .err()
        .expect("cancelled setup never publishes a listener");
    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Cancelled
    );
    let mut listener = lease
        .request_remote_forward(request.clone(), CancellationToken::new())
        .await
        .expect("confirmed cancellation releases the fixed port for retry");
    listener.close().await.expect("retried listener cancels");
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "cancelled fixed remote-forward retry complete",
        )
        .await
        .expect("both setup and retry share a fully joined SSH owner");
    wait_for_all_fixture_connections_closed(&server).await;
    let request_count = server.remote_forward_request_count.load(Ordering::Relaxed);
    let cancellations = server
        .remote_forward_cancellations
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    server.shutdown().await;
    assert_eq!(request_count, 2);
    assert_eq!(
        cancellations,
        vec![
            ("127.0.0.1".to_owned(), u32::from(request.bind_port)),
            ("127.0.0.1".to_owned(), u32::from(request.bind_port)),
        ]
    );
}

async fn wait_for_terminal_marker(server: &SshServerFixture, marker: &[u8]) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        loop {
            let captured = server
                .terminal_input
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .iter()
                .flatten()
                .copied()
                .collect::<Vec<_>>();
            if captured
                .windows(marker.len())
                .any(|window| window == marker)
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("terminal marker reaches the SSH fixture");
}

#[tokio::test]
async fn authenticated_probe_distinguishes_supported_shells() {
    let cases = [
        (RemoteShellKind::Bash, RemoteShellDialect::Posix),
        (RemoteShellKind::Zsh, RemoteShellDialect::Posix),
        (RemoteShellKind::Fish, RemoteShellDialect::Fish),
        (RemoteShellKind::PowerShell, RemoteShellDialect::PowerShell),
    ];
    for (expected_kind, expected_dialect) in cases {
        let server = SshServerFixture::spawn(SshServerOptions {
            shell_probe_kind: expected_kind,
            ..SshServerOptions::default()
        })
        .await
        .expect("loopback server starts");
        let (mut profile, credentials) = password_setup(&server);
        profile.shell_dialect = RemoteShellDialect::Unknown;
        let host_id = profile.host_id.clone();
        let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
        let service = connection_service(profile, credentials, known_hosts);
        let lease = service
            .connect(
                host_id,
                ConnectionIntent::Terminal,
                CancellationToken::new(),
            )
            .await
            .expect("trusted SSH connection and bounded probe succeed");

        assert_eq!(lease.shell_kind(), expected_kind);
        assert_eq!(lease.shell_dialect(), expected_dialect);
        lease
            .close_until(
                tokio::time::Instant::now() + std::time::Duration::from_secs(2),
                "shell probe test complete",
            )
            .await
            .expect("all ssh tasks close within one deadline");
        server.shutdown().await;
    }
}

#[tokio::test]
async fn shell_probe_tolerates_wan_latency_beyond_one_second() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        shell_probe_delay: std::time::Duration::from_millis(1_200),
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("trusted SSH connection succeeds");

    assert_eq!(lease.shell_kind(), RemoteShellKind::Bash);
    assert_eq!(lease.shell_dialect(), RemoteShellDialect::Posix);
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "slow shell probe test complete",
        )
        .await
        .expect("all ssh tasks close within one deadline");
    server.shutdown().await;
}

#[tokio::test]
async fn shell_probe_tolerates_startup_chatter_beyond_512_bytes() {
    let mut stdout_prefix = vec![b'B'; 600];
    stdout_prefix.push(b'\n');
    let stderr_prefix = vec![b'E'; 600];
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        shell_probe_stdout_prefix: stdout_prefix,
        shell_probe_stderr_prefix: stderr_prefix,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("trusted SSH connection succeeds");

    assert_eq!(lease.shell_kind(), RemoteShellKind::Bash);
    assert_eq!(lease.shell_dialect(), RemoteShellDialect::Posix);
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "verbose shell probe test complete",
        )
        .await
        .expect("all ssh tasks close within one deadline");
    server.shutdown().await;
}

#[tokio::test]
async fn shell_probe_completes_on_exit_and_eof_without_waiting_for_remote_close() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        shell_probe_omit_close: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("trusted SSH connection succeeds");

    assert_eq!(lease.shell_kind(), RemoteShellKind::Bash);
    assert_eq!(lease.shell_dialect(), RemoteShellDialect::Posix);
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "eof-without-close shell probe test complete",
        )
        .await
        .expect("all ssh tasks close within one deadline");
    server.shutdown().await;
}

#[tokio::test]
async fn shell_probe_still_enforces_bounded_output_limit() {
    let mut stdout_prefix = vec![b'X'; 20 * 1024];
    stdout_prefix.push(b'\n');
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        shell_probe_stdout_prefix: stdout_prefix,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("trusted SSH connection still falls back safely");

    assert_eq!(lease.shell_kind(), RemoteShellKind::Unknown);
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "bounded shell probe test complete",
        )
        .await
        .expect("all ssh tasks close within one deadline");
    server.shutdown().await;
}

#[tokio::test]
async fn expired_lease_close_cancels_transport_and_later_call_joins() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("trusted SSH connection succeeds");

    let error = lease
        .close_until(tokio::time::Instant::now(), "expired close test")
        .await
        .expect_err("an already expired deadline is reported");
    assert!(matches!(error, AppError::Timeout { .. }));
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "retry join after expired close",
        )
        .await
        .expect("the first retry joins the retained locally cancelled transport");
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "confirm joined close",
        )
        .await
        .expect("closed state is set only after Handle completion");
    server.shutdown().await;
}

#[tokio::test]
async fn detected_zsh_fish_and_powershell_receive_their_shell_hook() {
    let cases = [
        (
            RemoteShellKind::Zsh,
            RemoteShellDialect::Posix,
            b"zsh -l -i".as_slice(),
        ),
        (
            RemoteShellKind::Fish,
            RemoteShellDialect::Fish,
            b"fish --login --interactive --init-command".as_slice(),
        ),
        (
            RemoteShellKind::PowerShell,
            RemoteShellDialect::PowerShell,
            b"$__dustterm_args = @('-NoLogo', '-NoExit', '-Command', $__dustterm_child_command)"
                .as_slice(),
        ),
    ];
    for (shell_kind, dialect, expected_startup) in cases {
        let server = SshServerFixture::spawn(SshServerOptions {
            shell_probe_kind: shell_kind,
            ..SshServerOptions::default()
        })
        .await
        .expect("loopback server starts");
        let (mut profile, credentials) = password_setup(&server);
        profile.shell_dialect = RemoteShellDialect::Unknown;
        let host_id = profile.host_id.clone();
        let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
        let service = connection_service(profile, credentials, known_hosts);
        let lease = service
            .connect(
                host_id,
                ConnectionIntent::Terminal,
                CancellationToken::new(),
            )
            .await
            .expect("trusted SSH connection succeeds");
        let terminal = lease
            .open_terminal(
                TerminalOpenRequest {
                    plain_shell: false,
                    term: "xterm-256color".to_owned(),
                    size: TerminalSize::default(),
                    environment: BTreeMap::new(),
                    command: None,
                    program: None,
                    args: Vec::new(),
                    working_directory: None,
                },
                CancellationToken::new(),
            )
            .await
            .expect("PTY and interactive shell exec are acknowledged");
        assert_eq!(terminal.shell_dialect, dialect);
        assert!(terminal.shell_integration_enabled);
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                terminal.control.wait_exit(),
            )
            .await
            .is_err()
        );
        let matching_exec_count = server
            .exec_commands
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .filter(|command| {
                command
                    .windows(expected_startup.len())
                    .any(|window| window == expected_startup)
            })
            .count();
        assert_eq!(
            matching_exec_count, 1,
            "shell startup uses exactly one exec"
        );
        assert!(
            server
                .terminal_input
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .is_empty(),
            "shell hook initialization must not enter PTY stdin"
        );
        let expired = terminal
            .control
            .close_until(tokio::time::Instant::now())
            .await
            .expect_err("expired PTY deadline cancels the read pump but retains its join owner");
        assert!(matches!(expired, AppError::Timeout { .. }));
        terminal
            .control
            .close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(2))
            .await
            .expect("retry sends channel close and joins the retained reader task");
        drop(terminal);
        lease
            .close_until(
                tokio::time::Instant::now() + std::time::Duration::from_secs(2),
                "shell hook test complete",
            )
            .await
            .expect("parent SSH task joins");
        server.shutdown().await;
    }
}

fn exec_request() -> ExecRequest {
    ExecRequest {
        program: "fixture-command".to_owned(),
        args: vec!["argument with spaces".to_owned()],
        environment: BTreeMap::new(),
        working_directory: None,
    }
}

#[tokio::test]
async fn sftp_subsystem_discards_stderr_and_preserves_initial_protocol_bytes() {
    let server = SshServerFixture::spawn(SshServerOptions {
        sftp_setup_stdout: b"sftp-protocol-packet".to_vec(),
        sftp_setup_stderr: b"diagnostic-only".to_vec(),
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(host_id, ConnectionIntent::Sftp, CancellationToken::new())
        .await
        .expect("trusted SSH connection succeeds");
    let mut channel = lease
        .open_sftp(
            OpenSftpRequest {
                lane: ChannelLane::Bulk,
            },
            CancellationToken::new(),
        )
        .await
        .expect("SFTP subsystem accepted");
    let mut actual = vec![0; b"sftp-protocol-packet".len()];
    channel
        .read_exact(&mut actual)
        .await
        .expect("protocol preface is readable");
    assert_eq!(actual, b"sftp-protocol-packet");
    drop(channel);
    lease.close("test complete").await.expect("lease closes");
    server.shutdown().await;
}

#[tokio::test]
async fn unknown_host_key_is_auto_trusted_and_connection_continues() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let endpoint = profile.endpoint.clone();
    let known_hosts = Arc::new(TestKnownHostsRepository::default());
    let service = connection_service(profile, credentials.clone(), known_hosts.clone());

    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("unknown host key is trusted automatically");

    assert_eq!(
        credentials
            .resolve_count
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "credentials are resolved once, after the automatic trust decision"
    );
    assert_eq!(
        known_hosts
            .inspect(&endpoint, &observed_identity(&server))
            .await
            .expect("inspect automatically recorded key"),
        HostKeyStatus::Known,
        "the observed host key is recorded before authentication"
    );
    lease.close("unknown host key test complete").await.ok();
    server.shutdown().await;
}

/// A changed key stops the handshake before any credential is read, and nothing is overwritten.
#[tokio::test]
async fn changed_host_key_is_refused_until_the_user_confirms() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    assert_eq!(
        profile.host_key_policy,
        dustterm_domain::connections::SshHostKeyPolicy::AutoTrust,
        "the default policy must warn as well"
    );
    let host_id = profile.host_id.clone();
    let endpoint = profile.endpoint.clone();
    let known_hosts = Arc::new(TestKnownHostsRepository::default());
    known_hosts.trust_fingerprint(&endpoint, "ecdsa-sha2-nistp256", "SHA256:previous-host-key");
    let service = connection_service(profile, credentials.clone(), known_hosts.clone());

    let error = service
        .connect(
            host_id.clone(),
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("changed host key must not connect");

    let mut source = std::error::Error::source(&error);
    let mut changed = None;
    while let Some(cause) = source {
        if let Some(found) =
            cause.downcast_ref::<dustterm_application::connections::ChangedHostKey>()
        {
            changed = Some(found.clone());
        }
        source = cause.source();
    }
    let changed = changed.expect("the error carries both fingerprints for the dialog");
    assert_eq!(
        changed.previous_fingerprint_sha256,
        "SHA256:previous-host-key"
    );
    assert_eq!(
        changed.identity.fingerprint_sha256,
        server.fingerprint_sha256
    );
    assert_eq!(
        credentials
            .resolve_count
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "no credential may be read before the key is confirmed"
    );
    assert!(matches!(
        known_hosts
            .inspect(&endpoint, &observed_identity(&server))
            .await
            .expect("inspect"),
        HostKeyStatus::Changed { .. }
    ));

    // After the user confirms, the same host connects normally.
    known_hosts
        .record(&endpoint, &changed.identity)
        .await
        .expect("confirm");
    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("confirmed key connects");
    lease.close("changed host key test complete").await.ok();
    server.shutdown().await;
}

#[tokio::test]
async fn read_only_known_hosts_allows_a_known_key() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let endpoint = profile.endpoint.clone();
    let known_hosts = Arc::new(ReadOnlyKnownHostsRepository::new());
    known_hosts.seed_fingerprint(&endpoint, &server.fingerprint_sha256);
    let service = connection_service(profile, credentials.clone(), known_hosts.clone());

    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("known key connects without write access");

    assert_eq!(known_hosts.trust_attempts.load(Ordering::Relaxed), 0);
    assert_eq!(
        credentials
            .resolve_count
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    lease.close("read-only known host test complete").await.ok();
    server.shutdown().await;
}

#[tokio::test]
async fn read_only_known_hosts_unknown_key_is_fail_open() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let endpoint = profile.endpoint.clone();
    let known_hosts = Arc::new(ReadOnlyKnownHostsRepository::new());
    let service = connection_service(profile, credentials.clone(), known_hosts.clone());

    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("unknown key still connects when the recording write fails");

    assert_eq!(
        known_hosts.trust_attempts.load(Ordering::Relaxed),
        1,
        "the failed best-effort write is attempted exactly once per handshake"
    );
    assert_eq!(
        known_hosts
            .inspect(&endpoint, &observed_identity(&server))
            .await
            .expect("inspect unchanged read-only fixture"),
        HostKeyStatus::Unknown,
        "a failed write must not fabricate a trust record"
    );
    assert_eq!(
        credentials
            .resolve_count
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    lease
        .close("read-only unknown host test complete")
        .await
        .ok();
    server.shutdown().await;
}

/// A read-only store cannot remember the key, but a changed key is still refused.
#[tokio::test]
async fn read_only_known_hosts_changed_key_is_refused() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let endpoint = profile.endpoint.clone();
    let known_hosts = Arc::new(ReadOnlyKnownHostsRepository::new());
    known_hosts.seed_fingerprint(&endpoint, "SHA256:previous-host-key");
    let service = connection_service(profile, credentials.clone(), known_hosts.clone());

    assert!(
        service
            .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
            .await
            .is_err()
    );
    assert_eq!(known_hosts.trust_attempts.load(Ordering::Relaxed), 0);
    assert_eq!(
        credentials
            .resolve_count
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    server.shutdown().await;
}

#[tokio::test]
async fn network_failure_is_not_classified_as_host_key_error() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("raw listener binds");
    let address = listener.local_addr().expect("raw listener address");
    let accept = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept test client");
        drop(stream);
    });
    let credential_ref = CredentialRef::new("test:password").expect("static ref is valid");
    let profile = HostConnectionProfile {
        host_id: HostId::new(),
        protocol: RemoteProtocol::Ssh,
        endpoint: HostEndpoint {
            host: address.ip().to_string(),
            port: address.port(),
            username: "dustterm".to_owned(),
        },
        authentication: Some(SshAuthentication::Password {
            secret: credential_ref,
        }),
        shell_dialect: RemoteShellDialect::Posix,
        connect_timeout_ms: 2_000,
        keepalive_interval_ms: None,
        forward_agent: false,
        host_key_policy: Default::default(),
    };
    let host_id = profile.host_id.clone();
    let credentials = Arc::new(TestCredentialResolver::default());
    let service = connection_service(
        profile,
        credentials.clone(),
        Arc::new(TestKnownHostsRepository::default()),
    );

    let error = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .err()
        .expect("closed listener fails the handshake");

    assert_eq!(
        error.public_code(),
        PublicErrorCode::Infrastructure,
        "a network KEX failure must keep its generic SSH classification"
    );
    assert_eq!(
        credentials
            .resolve_count
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "a failed handshake must not reach credential resolution"
    );
    accept.await.expect("listener task completes");
}

#[tokio::test]
async fn cancelled_connection_does_not_resolve_credentials() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials.clone(), known_hosts);
    let cancel = CancellationToken::new();
    cancel.cancel();

    let result = service
        .connect(host_id, ConnectionIntent::Exec, cancel)
        .await;

    assert!(matches!(result, Err(AppError::Cancelled { .. })));
    assert_eq!(
        credentials
            .resolve_count
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    server.shutdown().await;
}

#[tokio::test]
async fn password_and_private_key_authentication_complete_over_russh() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");

    let (password_profile, password_credentials) = password_setup(&server);
    let password_host_id = password_profile.host_id.clone();
    let password_known_hosts = trusted_known_hosts(&server, &password_profile.endpoint);
    let password_service =
        connection_service(password_profile, password_credentials, password_known_hosts);
    let password_lease = password_service
        .connect(
            password_host_id,
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("password authentication succeeds");
    password_lease
        .close("password test complete")
        .await
        .expect("password lease closes");

    let credential_ref = CredentialRef::new("test:private-key").expect("static ref is valid");
    let key_profile = profile_for(
        &server,
        RemoteProtocol::Ssh,
        SshAuthentication::PrivateKey {
            path: None,
            secret: Some(credential_ref),
            passphrase: None,
        },
    );
    let key_host_id = key_profile.host_id.clone();
    let key_credentials = Arc::new(TestCredentialResolver::default());
    key_credentials.insert_private_key(
        "test:private-key",
        &support::ssh_harness::test_client_private_key(),
    );
    let key_known_hosts = trusted_known_hosts(&server, &key_profile.endpoint);
    let key_service = connection_service(key_profile, key_credentials, key_known_hosts);
    let key_lease = key_service
        .connect(
            key_host_id,
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("private-key authentication succeeds");
    key_lease
        .close("private key test complete")
        .await
        .expect("key lease closes");
    server.shutdown().await;
}

#[tokio::test]
async fn rsa_private_key_sources_authenticate_against_sha2_advertising_server() {
    let server = SshServerFixture::spawn(SshServerOptions {
        preferred_key_algorithms: Some(vec![
            russh::keys::Algorithm::Ecdsa {
                curve: russh::keys::EcdsaCurve::NistP256,
            },
            russh::keys::Algorithm::Rsa {
                hash: Some(russh::keys::HashAlg::Sha512),
            },
        ]),
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");

    let rsa_key = support::ssh_test_keys::test_rsa_private_key();

    let vault_ref = CredentialRef::new("test:rsa-vault-key").expect("static ref is valid");
    let vault_profile = profile_for(
        &server,
        RemoteProtocol::Ssh,
        SshAuthentication::PrivateKey {
            path: None,
            secret: Some(vault_ref),
            passphrase: None,
        },
    );
    let vault_host_id = vault_profile.host_id.clone();
    let vault_credentials = Arc::new(TestCredentialResolver::default());
    vault_credentials.insert_private_key("test:rsa-vault-key", &rsa_key);
    let vault_known_hosts = trusted_known_hosts(&server, &vault_profile.endpoint);
    let vault_service = connection_service(vault_profile, vault_credentials, vault_known_hosts);
    let vault_lease = vault_service
        .connect(
            vault_host_id,
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("RSA Vault private-key authentication succeeds");
    vault_lease
        .close("RSA vault key test complete")
        .await
        .expect("vault key lease closes");

    let directory = tempfile::tempdir().expect("create isolated key directory");
    let key_path = directory.path().join("id_rsa");
    std::fs::write(&key_path, &rsa_key).expect("write RSA fixture key");
    let file_profile = profile_for(
        &server,
        RemoteProtocol::Ssh,
        SshAuthentication::PrivateKey {
            path: Some(key_path),
            secret: None,
            passphrase: None,
        },
    );
    let file_host_id = file_profile.host_id.clone();
    let file_known_hosts = trusted_known_hosts(&server, &file_profile.endpoint);
    let file_service = connection_service(
        file_profile,
        Arc::new(TestCredentialResolver::default()),
        file_known_hosts,
    );
    let file_lease = file_service
        .connect(
            file_host_id,
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("RSA file private-key authentication succeeds");
    file_lease
        .close("RSA file key test complete")
        .await
        .expect("file key lease closes");
    server.shutdown().await;
}

#[tokio::test]
async fn common_openssh_private_key_algorithms_authenticate_over_russh() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let cases = [
        (
            "ed25519",
            support::ssh_test_keys::test_ed25519_private_key(),
        ),
        (
            "ecdsa-p256",
            support::ssh_test_keys::test_ecdsa_p256_private_key(),
        ),
    ];
    for (name, key_bytes) in cases {
        let directory = tempfile::tempdir().expect("create isolated key directory");
        let key_path = directory.path().join(format!("id_{name}"));
        std::fs::write(&key_path, &key_bytes).expect("write OpenSSH fixture key");
        let profile = profile_for(
            &server,
            RemoteProtocol::Ssh,
            SshAuthentication::PrivateKey {
                path: Some(key_path),
                secret: None,
                passphrase: None,
            },
        );
        let host_id = profile.host_id.clone();
        let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
        let service = connection_service(
            profile,
            Arc::new(TestCredentialResolver::default()),
            known_hosts,
        );
        let lease = service
            .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
            .await
            .unwrap_or_else(|error| {
                panic!("{name} private-key authentication must succeed: {error:?}")
            });
        lease
            .close_until(
                tokio::time::Instant::now() + std::time::Duration::from_secs(2),
                "common key algorithm test complete",
            )
            .await
            .expect("common key lease closes");
    }
    server.shutdown().await;
}

struct PassphraseCredentialResolver {
    key: Vec<u8>,
    passphrase: StdMutex<String>,
    resolve_count: AtomicUsize,
}

impl PassphraseCredentialResolver {
    fn new(key: Vec<u8>, passphrase: &str) -> Arc<Self> {
        Arc::new(Self {
            key,
            passphrase: StdMutex::new(passphrase.to_owned()),
            resolve_count: AtomicUsize::new(0),
        })
    }

    fn set_passphrase(&self, passphrase: &str) {
        *self
            .passphrase
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = passphrase.to_owned();
    }
}

#[async_trait::async_trait]
impl CredentialResolver for PassphraseCredentialResolver {
    async fn resolve(
        &self,
        reference: &dustterm_domain::connections::CredentialRef,
        cancel: &CancellationToken,
    ) -> AppResult<ResolvedCredential> {
        self.resolve_count.fetch_add(1, Ordering::Relaxed);
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("test credential resolution cancelled"));
        }
        match reference.as_str() {
            "test:encrypted-private-key" => Ok(ResolvedCredential::PrivateKey(Zeroizing::new(
                self.key.clone(),
            ))),
            "test:key-passphrase" => Ok(ResolvedCredential::KeyPassphrase(Zeroizing::new(
                self.passphrase
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .clone(),
            ))),
            _ => Err(AppError::not_found("unexpected test credential reference")),
        }
    }
}

#[tokio::test]
async fn passphrase_private_key_retries_after_wrong_passphrase() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let key_ref = CredentialRef::new("test:encrypted-private-key").expect("static ref is valid");
    let passphrase_ref = CredentialRef::new("test:key-passphrase").expect("static ref is valid");
    let profile = profile_for(
        &server,
        RemoteProtocol::Ssh,
        SshAuthentication::PrivateKey {
            path: None,
            secret: Some(key_ref),
            passphrase: Some(passphrase_ref),
        },
    );
    let host_id = profile.host_id.clone();
    let credentials = PassphraseCredentialResolver::new(
        support::ssh_test_keys::test_passphrase_private_key(),
        "wrong-passphrase",
    );
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials.clone(), known_hosts);

    let error = service
        .connect(
            host_id.clone(),
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("a wrong key passphrase must fail the authentication attempt");
    assert!(
        matches!(error, AppError::Infrastructure { .. }),
        "a key that cannot be decrypted is a local credential failure, not an auth rejection"
    );
    assert_eq!(
        credentials.resolve_count.load(Ordering::Relaxed),
        2,
        "the failed attempt resolves the key and passphrase exactly once"
    );
    assert_eq!(
        server.accepted_connections.load(Ordering::Relaxed),
        1,
        "the failed attempt still completes a real handshake before decryption"
    );

    credentials.set_passphrase(support::ssh_test_keys::TEST_KEY_PASSPHRASE);
    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("the same service connects after the passphrase is corrected");
    assert_eq!(
        credentials.resolve_count.load(Ordering::Relaxed),
        4,
        "the retry resolves a fresh key and passphrase instead of reusing the failure"
    );
    assert_eq!(
        server.accepted_connections.load(Ordering::Relaxed),
        2,
        "the retry opens a new peer after the failed attempt is cleaned up"
    );
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "passphrase retry test complete",
        )
        .await
        .expect("passphrase-protected lease closes");
    server.shutdown().await;
}

#[tokio::test]
async fn exec_reports_streams_and_exit_without_closing_parent_lease() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("trusted SSH connection succeeds");

    let terminal = lease
        .open_terminal(
            TerminalOpenRequest {
                plain_shell: false,
                term: "xterm-256color".to_owned(),
                size: TerminalSize::default(),
                environment: BTreeMap::new(),
                command: None,
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("PTY and shell requests are accepted");
    assert_eq!(terminal.shell_dialect, RemoteShellDialect::Posix);
    assert!(terminal.shell_integration_enabled);
    let started = server
        .exec_commands
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .len();
    let plain = lease
        .open_terminal(
            TerminalOpenRequest {
                plain_shell: true,
                term: "xterm-256color".to_owned(),
                size: TerminalSize::default(),
                environment: BTreeMap::new(),
                command: None,
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("the server starts its usual shell");
    assert!(!plain.shell_integration_enabled);
    let sent = server
        .exec_commands
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())[started..]
        .to_vec();
    assert_eq!(sent.len(), 1, "the server starts a plain shell, not a command");
    let message = String::from_utf8_lossy(&sent[0]).into_owned();
    assert!(message.contains("pam_motd") && message.contains("motd.dynamic"));
    let captured_startup = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        loop {
            let startup = server
                .exec_commands
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .iter()
                .find(|command| {
                    command
                        .windows(b"bash --posix --login -i".len())
                        .any(|window| window == b"bash --posix --login -i")
                })
                .cloned();
            if let Some(startup) = startup {
                break startup;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("login shell startup is sent on the exec channel");
    assert!(
        captured_startup
            .windows(b"ENV=\"$__dustterm_dir/bash-env\" bash --posix --login -i".len())
            .any(|window| window == b"ENV=\"$__dustterm_dir/bash-env\" bash --posix --login -i")
    );
    assert!(
        server
            .terminal_input
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .is_empty(),
        "startup scripts must never be written to PTY stdin"
    );
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            terminal.control.wait_exit(),
        )
        .await
        .is_err(),
        "an active interactive shell must not receive a fabricated timeout exit"
    );
    terminal
        .control
        .close()
        .await
        .expect("only the PTY channel closes");
    let terminal_exit = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        terminal.control.wait_exit(),
    )
    .await
    .expect("explicit channel close resolves wait_exit")
    .expect("confirmed local close returns an unknown process exit");
    assert_eq!(
        terminal_exit,
        SessionExitStatus {
            code: None,
            signal: None,
            success: false,
        }
    );
    drop(terminal);

    let mut command = lease
        .exec_stream(exec_request(), CancellationToken::new())
        .await
        .expect("new exec channel opens after PTY close");
    let mut events = Vec::new();
    while let Some(event) = command.next_event().await.expect("event read succeeds") {
        events.push(event);
    }
    assert!(events.contains(&CommandEvent::Stdout(b"fixture-stdout".to_vec())));
    assert!(events.contains(&CommandEvent::Stderr(b"fixture-stderr".to_vec())));
    assert!(events.contains(&CommandEvent::Exited {
        code: Some(7),
        signal: None,
    }));
    command.close().await.expect("exec channel closes");
    lease
        .close("exec test complete")
        .await
        .expect("lease closes");
    server.shutdown().await;
}

#[tokio::test]
async fn unexpected_remote_pty_close_without_exit_status_is_retryable() {
    let server = SshServerFixture::spawn(SshServerOptions {
        close_shell_without_exit_status: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("trusted SSH connection succeeds");
    let mut terminal = lease
        .open_terminal(
            TerminalOpenRequest {
                plain_shell: false,
                term: "xterm-256color".to_owned(),
                size: TerminalSize::default(),
                environment: BTreeMap::new(),
                command: None,
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("PTY and shell requests are accepted before the server closes it");

    let error = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        terminal.control.wait_exit(),
    )
    .await
    .expect("remote channel close is observed")
    .expect_err("remote close without exit status is an error");
    assert!(error.is_retryable_remote_disconnect());
    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Infrastructure,
        "retryability stays internal and does not change the MCP error code"
    );
    assert!(std::error::Error::source(&error).is_some());

    let mut drained_output = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        terminal.reader.read_to_end(&mut drained_output),
    )
    .await
    .expect("reader consumes the actual remote channel close")
    .expect("reader drain completes");
    terminal
        .writer
        .shutdown()
        .await
        .expect("typed channel end makes only writer shutdown idempotent");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    terminal
        .control
        .close_until(deadline)
        .await
        .expect("confirmed remote disconnect skips dead-channel Close and joins its reader");
    lease
        .close_until(deadline, "unexpected PTY close test complete")
        .await
        .expect("the SSH lease is released");
    server.shutdown().await;
}

#[tokio::test]
async fn remote_exit_status_is_preserved_without_retryable_disconnect() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("trusted SSH connection succeeds");
    let mut terminal = lease
        .open_terminal(
            TerminalOpenRequest {
                plain_shell: false,
                term: "xterm-256color".to_owned(),
                size: TerminalSize::default(),
                environment: BTreeMap::new(),
                command: Some("fixture normal command".to_owned()),
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("PTY exec request is accepted");

    let status = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        terminal.control.wait_exit(),
    )
    .await
    .expect("fixture sends an exit status")
    .expect("actual remote exit status is not converted into a disconnect error");
    assert_eq!(status.code, Some(7));
    assert!(!status.success);
    let mut drained_output = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        terminal.reader.read_to_end(&mut drained_output),
    )
    .await
    .expect("normal exit eventually closes the remote PTY channel")
    .expect("normal exit output drains");
    terminal
        .writer
        .shutdown()
        .await
        .expect("confirmed normal channel end makes writer shutdown idempotent");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    terminal
        .control
        .close_until(deadline)
        .await
        .expect("normal exit skips a second Close and joins the reader");
    lease
        .close_until(deadline, "remote exit status test complete")
        .await
        .expect("the SSH lease is released");
    server.shutdown().await;
}

#[tokio::test]
async fn remote_exit_signal_is_preserved_without_retryable_disconnect() {
    let server = SshServerFixture::spawn(SshServerOptions {
        send_shell_exit_signal: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("trusted SSH connection succeeds");
    let mut terminal = lease
        .open_terminal(
            TerminalOpenRequest {
                plain_shell: false,
                term: "xterm-256color".to_owned(),
                size: TerminalSize::default(),
                environment: BTreeMap::new(),
                command: None,
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("PTY and shell requests are accepted");

    let status = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        terminal.control.wait_exit(),
    )
    .await
    .expect("fixture sends an exit signal")
    .expect("actual remote exit signal is not converted into a disconnect error");
    assert_eq!(status.code, None);
    assert!(status.signal.is_some());
    assert!(!status.success);
    let mut drained_output = Vec::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        terminal.reader.read_to_end(&mut drained_output),
    )
    .await
    .expect("ExitSignal is followed by actual remote channel close")
    .expect("exit-signal output drains");
    terminal
        .writer
        .shutdown()
        .await
        .expect("confirmed ExitSignal channel end makes writer shutdown idempotent");
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    terminal
        .control
        .close_until(deadline)
        .await
        .expect("ExitSignal close ACK joins its reader without a second Close");
    lease
        .close_until(deadline, "remote exit signal test complete")
        .await
        .expect("the SSH lease is released");
    server.shutdown().await;
}

#[tokio::test]
async fn hard_tcp_disconnect_joins_parent_before_close_ack_and_reconnect() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id.clone(),
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("trusted SSH connection succeeds");
    let mut terminal = lease
        .open_terminal(
            TerminalOpenRequest {
                plain_shell: false,
                term: "xterm-256color".to_owned(),
                size: TerminalSize::default(),
                environment: BTreeMap::new(),
                command: None,
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("fixture accepts PTY and interactive shell");

    let marker = b"r34-single-input";
    terminal
        .writer
        .as_mut()
        .write_all(marker)
        .await
        .expect("single test input reaches the active SSH channel");
    wait_for_terminal_marker(&server, marker).await;
    server
        .hard_disconnect_accepted_connections()
        .await
        .expect("fixture drops the accepted TCP task and observes its release");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    lease
        .close_until(deadline, "hard TCP disconnect test")
        .await
        .expect("joined remote transport termination is a close ACK on the first attempt");
    let closed = service.cleanup_status();
    assert_eq!(closed.active_peer_owners, 0);
    assert_eq!(closed.reserved_route_owners, 0);
    assert_eq!(closed.pending_sessions, 0);
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "hard TCP disconnect retry",
        )
        .await
        .expect("the same lease close remains idempotent without sending again");

    drop(terminal);
    let replacement = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("the first reconnect attempt can create a new SSH route");
    assert_eq!(server.accepted_connections.load(Ordering::Relaxed), 2);
    let captured = server
        .terminal_input
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .iter()
        .flatten()
        .copied()
        .collect::<Vec<_>>();
    assert_eq!(
        captured,
        marker.to_vec(),
        "close and reconnect do not replay input"
    );
    replacement
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(3),
            "replacement SSH route test complete",
        )
        .await
        .expect("replacement route closes normally");
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn repeated_tab_stays_on_its_ssh_generation_across_automatic_reconnect() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let target = ssh_session_target(profile.host_id.clone());
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let manager = SessionManager::new(
        Arc::new(SshSessionTransportFactory::new(service.clone())),
        tokio::runtime::Handle::current(),
        SessionRuntimeConfig::default(),
    );
    manager.set_auto_reconnect_enabled(true).await.unwrap();
    let created = manager
        .create(CreateSessionRequest {
            target,
            owner: SessionOwner::Ui {
                tab_id: TabId::new(),
                pane_id: PaneId::new(),
            },
            size: TerminalSize::default(),
            initial_palette: None,
        })
        .await
        .expect("the first interactive SSH session opens");
    let context = manager
        .terminal_command_context(created.session_id.clone())
        .await
        .unwrap();
    let mut input = UiTerminalInputRequest {
        binding: UiSessionBinding {
            session_id: created.session_id.clone(),
            owner: created.owner.clone(),
            session_generation: context.session_generation,
        },
        expected_context: None,
        projection: UiInputProjection::Invalidates,
        event: TerminalInputEvent::Key(TerminalKeyEvent {
            key: TerminalKey::Tab,
            phase: KeyPhase::Repeat,
            modifiers: InputModifiers::default(),
        }),
    };
    let repeated_tabs = [b'\t'; 32];
    for _ in repeated_tabs {
        manager.write_ui_input(input.clone()).await.unwrap();
    }
    wait_for_terminal_marker(&server, &repeated_tabs).await;
    assert_eq!(
        manager.list(Default::default()).await.unwrap()[0].lifecycle,
        SessionLifecycle::Running
    );
    server.hard_disconnect_accepted_connections().await.unwrap();

    let replacement = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let sessions = manager.list(Default::default()).await.unwrap();
            let context = manager
                .terminal_command_context(created.session_id.clone())
                .await
                .unwrap();
            if sessions[0].lifecycle == SessionLifecycle::Running
                && context.session_generation > input.binding.session_generation
            {
                break context;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("automatic recovery reopens the original SSH session");
    assert_eq!(replacement.owner, created.owner);
    assert_eq!(
        manager
            .write_ui_input(input.clone())
            .await
            .unwrap_err()
            .public_code(),
        PublicErrorCode::Conflict
    );
    input.binding.session_generation = replacement.session_generation;
    input.event = TerminalInputEvent::Text("new-generation-input".to_owned());
    manager.write_ui_input(input).await.unwrap();
    wait_for_terminal_marker(&server, b"new-generation-input").await;
    {
        let captured = server.terminal_input.lock().unwrap();
        let expected = [repeated_tabs.as_slice(), b"new-generation-input"].concat();
        assert_eq!(
            captured.concat(),
            expected,
            "recovery must not replay old keys"
        );
    }
    manager
        .close_all_until(tokio::time::Instant::now() + std::time::Duration::from_secs(5))
        .await
        .unwrap();
    wait_for_all_fixture_connections_closed(&server).await;
    assert_eq!(service.cleanup_status().reserved_route_owners, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn raw_shell_script_reaches_ssh_exec_without_dialect_reinterpretation() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("trusted SSH connection succeeds");
    let script = "printf '%s\\n' 'caller script'";
    let mut stream = lease
        .exec_shell(
            ShellScriptRequest {
                script: script.to_owned(),
                environment: BTreeMap::new(),
            },
            CancellationToken::new(),
        )
        .await
        .expect("raw script is sent as SSH exec payload");
    while stream
        .next_event()
        .await
        .expect("exec stream reads successfully")
        .is_some()
    {}
    {
        let recorded = server
            .exec_commands
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        assert_eq!(recorded.last().map(Vec::as_slice), Some(script.as_bytes()));
    }
    stream.close().await.expect("exec channel closes");
    lease.close("raw script test complete").await.ok();
    server.shutdown().await;
}

#[tokio::test]
async fn sftp_only_profile_rejects_terminal_before_secret_lookup() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.protocol = RemoteProtocol::Sftp;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials.clone(), known_hosts);
    let error = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("SFTP-only host has no terminal capability");
    assert!(matches!(error, AppError::CapabilityNotSupported { .. }));
    assert_eq!(
        credentials
            .resolve_count
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    server.shutdown().await;
}

#[tokio::test]
async fn server_channel_request_rejections_are_reported() {
    let pty_server = SshServerFixture::spawn(SshServerOptions {
        reject_pty: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("PTY rejection fixture starts");
    let (profile, credentials) = password_setup(&pty_server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&pty_server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("SSH authentication succeeds");
    let result = lease
        .open_terminal(
            TerminalOpenRequest {
                plain_shell: false,
                term: "xterm-256color".to_owned(),
                size: TerminalSize::default(),
                environment: BTreeMap::new(),
                command: None,
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(
        result.is_err(),
        "server PTY rejection must reach the caller"
    );
    lease.close("PTY rejection test complete").await.ok();
    pty_server.shutdown().await;

    let shell_server = SshServerFixture::spawn(SshServerOptions {
        reject_shell: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("shell rejection fixture starts");
    let (profile, credentials) = password_setup(&shell_server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&shell_server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(
            host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("SSH authentication succeeds");
    let result = lease
        .open_terminal(
            TerminalOpenRequest {
                plain_shell: false,
                term: "xterm-256color".to_owned(),
                size: TerminalSize::default(),
                environment: BTreeMap::new(),
                command: None,
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await;
    assert!(
        result.is_err(),
        "server shell rejection must reach the caller"
    );
    lease.close("shell rejection test complete").await.ok();
    shell_server.shutdown().await;

    let exec_server = SshServerFixture::spawn(SshServerOptions {
        reject_exec: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("exec rejection fixture starts");
    let (profile, credentials) = password_setup(&exec_server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&exec_server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("SSH authentication succeeds");
    let result = lease
        .exec_stream(exec_request(), CancellationToken::new())
        .await;
    assert!(
        result.is_err(),
        "server exec rejection must reach the caller"
    );
    lease.close("exec rejection test complete").await.ok();
    exec_server.shutdown().await;
}

#[tokio::test]
async fn close_cancels_reader_blocked_on_bounded_output_queue() {
    let server = SshServerFixture::spawn(SshServerOptions {
        exec_burst_chunks: 64,
        ..SshServerOptions::default()
    })
    .await
    .expect("burst fixture starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("trusted SSH connection succeeds");
    let mut command = lease
        .exec_stream(exec_request(), CancellationToken::new())
        .await
        .expect("exec channel opens");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    command
        .close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(2))
        .await
        .expect("cancelled reader joins cleanly before the shared deadline");
    lease.close("backpressure test complete").await.ok();
    server.shutdown().await;
}

#[tokio::test]
async fn expired_command_stream_close_can_be_retried() {
    let server = SshServerFixture::spawn(SshServerOptions {
        exec_burst_chunks: 64,
        ..SshServerOptions::default()
    })
    .await
    .expect("burst fixture starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("trusted SSH connection succeeds");
    let mut command = lease
        .exec_stream(exec_request(), CancellationToken::new())
        .await
        .expect("exec channel opens");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let expired = command
        .close_until(tokio::time::Instant::now())
        .await
        .expect_err("expired close must report timeout and retain cleanup owner");
    assert_eq!(
        expired.public_code(),
        dustterm_application::PublicErrorCode::Timeout
    );
    command
        .close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(2))
        .await
        .expect("retained reader task and channel close can be joined on retry");
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(5),
            "expired command stream close retry complete",
        )
        .await
        .expect("parent lease closes");
    server.shutdown().await;
}

#[tokio::test]
async fn cancelled_exec_channel_does_not_close_parent_lease() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("trusted SSH connection succeeds");

    let cancellation = CancellationToken::new();
    let mut cancelled = lease
        .exec_shell(
            ShellScriptRequest {
                script: "sleep 30".to_owned(),
                environment: BTreeMap::new(),
            },
            cancellation.clone(),
        )
        .await
        .expect("long running command channel opens");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    cancellation.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while cancelled
            .next_event()
            .await
            .expect("cancelled command reader must return a valid application result")
            .is_some()
        {}
    })
    .await
    .expect("cancel must drain buffered events and close the command reader");
    cancelled
        .close()
        .await
        .expect("cancelled command reader joins");

    let mut next = lease
        .exec_stream(exec_request(), CancellationToken::new())
        .await
        .expect("parent lease remains usable after command cancellation");
    let mut saw_stdout = false;
    while let Some(event) = next
        .next_event()
        .await
        .expect("subsequent command event read succeeds")
    {
        if matches!(&event, CommandEvent::Stdout(bytes) if bytes.as_slice() == b"fixture-stdout") {
            saw_stdout = true;
        }
        if matches!(event, CommandEvent::Exited { .. }) {
            break;
        }
    }
    next.close()
        .await
        .expect("subsequent command channel closes");
    assert!(
        saw_stdout,
        "the parent lease must still carry command output"
    );
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(5),
            "command cancellation test complete",
        )
        .await
        .expect("parent lease closes");
    server.shutdown().await;
}

#[tokio::test]
async fn ssh_initial_process_is_encoded_from_structured_arguments() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let factory = SshSessionTransportFactory::new(service);
    let request = ExecRequest {
        program: "printf".to_owned(),
        args: vec![
            "arg with spaces".to_owned(),
            "quote' dollar$; $(false)".to_owned(),
        ],
        environment: BTreeMap::new(),
        working_directory: None,
    };
    let target = SessionTarget::Ssh(SshSessionTarget {
        host_id,
        working_directory: None,
        command: Some(SshInitialCommand::Process {
            program: request.program.clone(),
            args: request.args.clone(),
        }),
    });

    let transport = factory
        .open(&target, TerminalSize::default(), CancellationToken::new())
        .await
        .expect("structured SSH initial process opens");
    let status = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        transport.control.wait_exit(),
    )
    .await
    .expect("fixture completes the initial process")
    .expect("fixture exit status is preserved");
    assert_eq!(status.code, Some(7));

    let expected_payload = encode_exec_command(&request, RemoteShellDialect::Posix)
        .expect("POSIX encoder accepts the structured arguments");
    {
        let recorded = server
            .exec_commands
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        assert_eq!(
            recorded.last().map(Vec::as_slice),
            Some(expected_payload.as_bytes()),
            "the SSH adapter must preserve argument data and use the shared encoder"
        );
    }

    transport
        .control
        .close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(3))
        .await
        .expect("initial process channel and its exclusive lease close");
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn ssh_initial_shell_command_preserves_raw_payload() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let factory = SshSessionTransportFactory::new(service);
    let script = "printf '%s\\n' 'caller supplied shell text'";
    let target = SessionTarget::Ssh(SshSessionTarget {
        host_id,
        working_directory: None,
        command: Some(SshInitialCommand::Shell(script.to_owned())),
    });

    let transport = factory
        .open(&target, TerminalSize::default(), CancellationToken::new())
        .await
        .expect("raw shell command remains available for unknown dialect");
    let status = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        transport.control.wait_exit(),
    )
    .await
    .expect("fixture completes the raw shell command")
    .expect("fixture exit status is preserved");
    assert_eq!(status.code, Some(7));

    {
        let recorded = server
            .exec_commands
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        assert_eq!(recorded.last().map(Vec::as_slice), Some(script.as_bytes()));
    }
    transport
        .control
        .close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(3))
        .await
        .expect("raw shell command channel and its exclusive lease close");
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn ssh_initial_process_rejects_unknown_shell_dialect() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.shell_dialect = RemoteShellDialect::Unknown;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let factory = SshSessionTransportFactory::new(service);
    let target = SessionTarget::Ssh(SshSessionTarget {
        host_id,
        working_directory: None,
        command: Some(SshInitialCommand::Process {
            program: "printf".to_owned(),
            args: vec!["literal argument".to_owned()],
        }),
    });

    let error = factory
        .open(&target, TerminalSize::default(), CancellationToken::new())
        .await
        .err()
        .expect("structured argv cannot be encoded without a trusted shell dialect");
    let (primary_error, cleanup_owner) = error.into_parts();
    assert_eq!(
        primary_error.public_code(),
        dustterm_application::PublicErrorCode::Unsupported
    );
    assert!(
        cleanup_owner.is_none(),
        "successful rollback releases the lease"
    );
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn ssh_initial_process_rejects_empty_program() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let factory = SshSessionTransportFactory::new(service);
    let target = SessionTarget::Ssh(SshSessionTarget {
        host_id,
        working_directory: None,
        command: Some(SshInitialCommand::Process {
            program: String::new(),
            args: Vec::new(),
        }),
    });

    let error = factory
        .open(&target, TerminalSize::default(), CancellationToken::new())
        .await
        .err()
        .expect("an empty structured program is invalid");
    let (primary_error, cleanup_owner) = error.into_parts();
    assert_eq!(
        primary_error.public_code(),
        dustterm_application::PublicErrorCode::Invalid
    );
    assert!(
        cleanup_owner.is_none(),
        "successful rollback releases the lease"
    );
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn ordinary_ssh_factory_close_releases_its_lease() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let factory = SshSessionTransportFactory::new(service);
    let target = ssh_session_target(host_id);
    let transport = factory
        .open(&target, TerminalSize::default(), CancellationToken::new())
        .await
        .expect("ordinary SSH PTY opens");

    wait_for_counter(&server.pty_requests, 1).await;
    transport
        .control
        .close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(3))
        .await
        .expect("channel and its exclusive SSH lease close");
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn cancelled_ordinary_ssh_open_releases_its_lease() {
    let server = SshServerFixture::spawn(SshServerOptions {
        pty_request_delay: std::time::Duration::from_millis(250),
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let factory = SshSessionTransportFactory::new(service);
    let target = ssh_session_target(host_id);
    let cancel = CancellationToken::new();
    let open_cancel = cancel.clone();
    let open_task = tokio::spawn(async move {
        factory
            .open(&target, TerminalSize::default(), open_cancel)
            .await
    });

    wait_for_counter(&server.pty_requests, 1).await;
    cancel.cancel();
    let result = tokio::time::timeout(std::time::Duration::from_secs(4), open_task)
        .await
        .expect("cancelled factory open finishes after bounded cleanup")
        .expect("factory open task does not panic");
    let error = result
        .err()
        .expect("cancelled PTY open must not publish a transport");
    let (primary_error, cleanup_owner) = error.into_parts();
    assert_eq!(
        primary_error.public_code(),
        dustterm_application::PublicErrorCode::Cancelled
    );
    assert!(
        !primary_error.is_retryable_remote_disconnect(),
        "an explicitly cancelled open is never a reconnect signal"
    );
    assert!(
        cleanup_owner.is_none(),
        "successful rollback needs no owner"
    );
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn expired_ordinary_ssh_close_retains_owner_for_retry() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let factory = SshSessionTransportFactory::new(service);
    let target = ssh_session_target(host_id);
    let transport = factory
        .open(&target, TerminalSize::default(), CancellationToken::new())
        .await
        .expect("ordinary SSH PTY opens");

    let expired = transport
        .control
        .close_until(tokio::time::Instant::now())
        .await
        .expect_err("expired deadline reports timeout and starts cancellation");
    assert_eq!(
        expired.public_code(),
        dustterm_application::PublicErrorCode::Timeout
    );
    transport
        .control
        .close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(3))
        .await
        .expect("the same control retains both owners for a later join");
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn closing_one_ordinary_ssh_pane_keeps_sibling_pty_usable() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let factory = SshSessionTransportFactory::new(service);
    let target = ssh_session_target(host_id);
    let first = factory
        .open(&target, TerminalSize::default(), CancellationToken::new())
        .await
        .expect("first ordinary SSH PTY opens");
    let mut sibling = factory
        .open(&target, TerminalSize::default(), CancellationToken::new())
        .await
        .expect("sibling ordinary SSH PTY opens on an independent lease");
    wait_for_counter(&server.pty_requests, 2).await;

    first
        .control
        .close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(3))
        .await
        .expect("first pane closes only its channel and lease");
    wait_for_counter(&server.closed_connections, 1).await;
    let marker = b"sibling-pty-still-usable";
    sibling
        .writer
        .write_all(marker)
        .await
        .expect("sibling writer remains connected");
    sibling
        .writer
        .flush()
        .await
        .expect("sibling input reaches the SSH transport");
    wait_for_terminal_marker(&server, marker).await;
    assert!(
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            sibling.control.wait_exit()
        )
        .await
        .is_err()
    );

    sibling
        .control
        .close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(3))
        .await
        .expect("sibling pane closes independently");
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn rejected_ordinary_ssh_pty_releases_its_lease() {
    let server = SshServerFixture::spawn(SshServerOptions {
        reject_pty: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("PTY rejection fixture starts");
    let (profile, credentials) = password_setup(&server);
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let factory = SshSessionTransportFactory::new(service);
    let target = ssh_session_target(host_id);

    let error = factory
        .open(&target, TerminalSize::default(), CancellationToken::new())
        .await
        .err()
        .expect("server PTY rejection must not publish a transport");
    let (primary_error, cleanup_owner) = error.into_parts();
    assert_eq!(
        primary_error.public_code(),
        dustterm_application::PublicErrorCode::Unsupported
    );
    assert!(
        cleanup_owner.is_none(),
        "successful rollback needs no owner"
    );
    wait_for_all_fixture_connections_closed(&server).await;
    server.shutdown().await;
}

#[tokio::test]
async fn auth_none_accepts_terminal_exec_sftp_and_tunnel() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_none: true,
        allow_direct_tcpip: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("no-auth loopback server starts");
    let credentials = Arc::new(TestCredentialResolver::default());

    let terminal_profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
    let terminal_host_id = terminal_profile.host_id.clone();
    let terminal_service = connection_service(
        terminal_profile.clone(),
        credentials.clone(),
        trusted_known_hosts(&server, &terminal_profile.endpoint),
    );
    let terminal_lease = terminal_service
        .connect(
            terminal_host_id,
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("no-auth terminal connection succeeds");
    let terminal = terminal_lease
        .open_terminal(
            TerminalOpenRequest {
                plain_shell: false,
                term: "xterm-256color".to_owned(),
                size: TerminalSize::default(),
                environment: BTreeMap::new(),
                command: None,
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("no-auth terminal PTY and shell open");
    terminal
        .control
        .close()
        .await
        .expect("no-auth terminal closes cleanly");
    drop(terminal);
    terminal_lease
        .close("no-auth terminal test complete")
        .await
        .expect("terminal lease closes");

    let exec_profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
    let exec_host_id = exec_profile.host_id.clone();
    let exec_service = connection_service(
        exec_profile.clone(),
        credentials.clone(),
        trusted_known_hosts(&server, &exec_profile.endpoint),
    );
    let exec_lease = exec_service
        .connect(
            exec_host_id,
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("no-auth exec connection succeeds");
    let mut command = exec_lease
        .exec_stream(exec_request(), CancellationToken::new())
        .await
        .expect("no-auth exec channel opens");
    let mut events = Vec::new();
    while let Some(event) = command.next_event().await.expect("exec event read") {
        events.push(event);
    }
    assert!(events.contains(&CommandEvent::Stdout(b"fixture-stdout".to_vec())));
    command.close().await.expect("exec channel closes");
    exec_lease
        .close("no-auth exec test complete")
        .await
        .expect("exec lease closes");

    let sftp_profile = profile_for(&server, RemoteProtocol::Sftp, SshAuthentication::NoAuth);
    let sftp_host_id = sftp_profile.host_id.clone();
    let sftp_service = connection_service(
        sftp_profile.clone(),
        credentials.clone(),
        trusted_known_hosts(&server, &sftp_profile.endpoint),
    );
    let sftp_lease = sftp_service
        .connect(
            sftp_host_id,
            ConnectionIntent::Sftp,
            CancellationToken::new(),
        )
        .await
        .expect("no-auth SFTP connection succeeds");
    let sftp = sftp_lease
        .open_sftp(
            OpenSftpRequest {
                lane: ChannelLane::Bulk,
            },
            CancellationToken::new(),
        )
        .await
        .expect("no-auth SFTP subsystem opens");
    drop(sftp);
    sftp_lease
        .close("no-auth SFTP test complete")
        .await
        .expect("SFTP lease closes");

    let echo = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("echo listener binds");
    let echo_address = echo.local_addr().expect("echo address");
    let echo_task = tokio::spawn(async move {
        let (mut socket, _) = echo.accept().await.expect("echo accepts tunnel");
        socket.write_all(b"tunnel-ok").await.expect("echo writes");
    });
    let tunnel_profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
    let tunnel_host_id = tunnel_profile.host_id.clone();
    let tunnel_service = connection_service(
        tunnel_profile.clone(),
        credentials.clone(),
        trusted_known_hosts(&server, &tunnel_profile.endpoint),
    );
    let tunnel_lease = tunnel_service
        .connect(
            tunnel_host_id,
            ConnectionIntent::Tunnel,
            CancellationToken::new(),
        )
        .await
        .expect("no-auth tunnel connection succeeds");
    let mut tunnel = tunnel_lease
        .open_tunnel(
            TunnelRequest {
                destination: TunnelEndpoint {
                    host: "127.0.0.1".to_owned(),
                    port: echo_address.port(),
                },
            },
            CancellationToken::new(),
        )
        .await
        .expect("no-auth direct-tcpip tunnel opens");
    let mut payload = [0u8; 9];
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tunnel.read_exact(&mut payload),
    )
    .await
    .expect("tunnel payload arrives in time")
    .expect("tunnel payload reads");
    assert_eq!(&payload, b"tunnel-ok");
    drop(tunnel);
    echo_task.await.expect("echo task completes");
    tunnel_lease
        .close("no-auth tunnel test complete")
        .await
        .expect("tunnel lease closes");

    assert_eq!(server.auth_none_attempts.load(Ordering::Relaxed), 4);
    assert_eq!(server.empty_password_attempts.load(Ordering::Relaxed), 0);
    assert_eq!(credentials.resolve_count.load(Ordering::Relaxed), 0);
    server.shutdown().await;
}

#[tokio::test]
async fn auth_none_rejection_with_password_offer_falls_back_to_empty_password_once() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_none: false,
        none_rejection_methods: Some(vec![russh::MethodKind::Password]),
        accept_empty_password: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("password-fallback fixture starts");
    let profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
    let host_id = profile.host_id.clone();
    let service = connection_service(
        profile.clone(),
        Arc::new(TestCredentialResolver::default()),
        trusted_known_hosts(&server, &profile.endpoint),
    );
    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("empty-password fallback authenticates the session");
    lease
        .close("empty-password fallback complete")
        .await
        .expect("fallback lease closes");
    assert_eq!(server.auth_none_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(server.empty_password_attempts.load(Ordering::Relaxed), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn auth_none_rejection_without_password_offer_does_not_send_empty_password() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_none: false,
        none_rejection_methods: Some(vec![russh::MethodKind::PublicKey]),
        accept_empty_password: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("publickey-only rejection fixture starts");
    let profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
    let host_id = profile.host_id.clone();
    let service = connection_service(
        profile.clone(),
        Arc::new(TestCredentialResolver::default()),
        trusted_known_hosts(&server, &profile.endpoint),
    );
    let error = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .err()
        .expect("publickey-only server rejects no-auth");
    assert_eq!(error.public_code(), PublicErrorCode::AuthenticationFailed);
    let detail = error
        .authentication_failure_detail()
        .expect("server methods remain in safe diagnostic");
    assert_eq!(detail.reason, AuthenticationFailureReason::NoAuthRejected);
    assert_eq!(detail.remaining_methods, vec!["publickey".to_owned()]);
    assert_eq!(server.auth_none_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(server.empty_password_attempts.load(Ordering::Relaxed), 0);
    server.shutdown().await;
}

#[tokio::test]
async fn auth_none_partial_success_stops_without_fallback() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_none: false,
        none_partial_success: true,
        none_rejection_methods: Some(vec![russh::MethodKind::Password]),
        accept_empty_password: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("partial-success fixture starts");
    let profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
    let host_id = profile.host_id.clone();
    let service = connection_service(
        profile.clone(),
        Arc::new(TestCredentialResolver::default()),
        trusted_known_hosts(&server, &profile.endpoint),
    );
    let error = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .err()
        .expect("partial_success must fail closed");
    let detail = error
        .authentication_failure_detail()
        .expect("partial_success detail is retained");
    assert_eq!(
        detail.reason,
        AuthenticationFailureReason::AdditionalAuthenticationRequired
    );
    assert_eq!(detail.remaining_methods, vec!["password".to_owned()]);
    assert_eq!(server.auth_none_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(server.empty_password_attempts.load(Ordering::Relaxed), 0);
    server.shutdown().await;
}

#[tokio::test]
async fn auth_none_cancelled_password_offer_does_not_send_empty_password() {
    let cancel = CancellationToken::new();
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_none: false,
        none_rejection_methods: Some(vec![russh::MethodKind::Password]),
        accept_empty_password: true,
        cancel_after_none_password_offer: Some(cancel.clone()),
        ..SshServerOptions::default()
    })
    .await
    .expect("cancelled password-offer fixture starts");
    let profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
    let host_id = profile.host_id.clone();
    let service = connection_service(
        profile.clone(),
        Arc::new(TestCredentialResolver::default()),
        trusted_known_hosts(&server, &profile.endpoint),
    );
    let error = service
        .connect(host_id, ConnectionIntent::Exec, cancel)
        .await
        .err()
        .expect("cancelled password offer must fail closed");
    assert_eq!(error.public_code(), PublicErrorCode::Cancelled);
    assert_eq!(server.auth_none_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(server.empty_password_attempts.load(Ordering::Relaxed), 0);
    server.shutdown().await;
}

#[tokio::test]
async fn auth_none_empty_password_fallback_shares_absolute_deadline() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_none: false,
        none_rejection_methods: Some(vec![russh::MethodKind::Password]),
        accept_empty_password: true,
        auth_delay: std::time::Duration::from_millis(350),
        ..SshServerOptions::default()
    })
    .await
    .expect("shared-deadline fixture starts");
    let mut profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
    profile.connect_timeout_ms = 550;
    let host_id = profile.host_id.clone();
    let service = connection_service(
        profile.clone(),
        Arc::new(TestCredentialResolver::default()),
        trusted_known_hosts(&server, &profile.endpoint),
    );
    let started = tokio::time::Instant::now();
    let error = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .err()
        .expect("empty-password fallback must time out on the shared deadline");
    assert_eq!(error.public_code(), PublicErrorCode::Timeout);
    assert_eq!(server.auth_none_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(server.empty_password_attempts.load(Ordering::Relaxed), 1);
    assert!(
        started.elapsed() < std::time::Duration::from_millis(1_200),
        "fallback must not receive a fresh timeout budget"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn auth_none_empty_password_partial_success_does_not_retry() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_none: false,
        none_rejection_methods: Some(vec![russh::MethodKind::Password]),
        empty_password_partial_success: true,
        ..SshServerOptions::default()
    })
    .await
    .expect("empty-password partial-success fixture starts");
    let profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
    let host_id = profile.host_id.clone();
    let service = connection_service(
        profile.clone(),
        Arc::new(TestCredentialResolver::default()),
        trusted_known_hosts(&server, &profile.endpoint),
    );
    let error = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .err()
        .expect("empty-password partial_success must fail closed");
    let detail = error
        .authentication_failure_detail()
        .expect("empty-password partial_success detail is retained");
    assert_eq!(
        detail.reason,
        AuthenticationFailureReason::AdditionalAuthenticationRequired
    );
    assert_eq!(detail.remaining_methods, vec!["password".to_owned()]);
    assert_eq!(server.auth_none_attempts.load(Ordering::Relaxed), 1);
    assert_eq!(server.empty_password_attempts.load(Ordering::Relaxed), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn channel_lock_wait_is_cancellable_while_peer_busy() {
    let server = SshServerFixture::spawn(SshServerOptions {
        accept_remote_forward: true,
        remote_forward_first_request_delay: std::time::Duration::from_millis(1_000),
        ..SshServerOptions::default()
    })
    .await
    .expect("busy-peer fixture starts");
    let (mut profile, credentials) = password_setup(&server);
    profile.connect_timeout_ms = 5_000;
    let host_id = profile.host_id.clone();
    let known_hosts = trusted_known_hosts(&server, &profile.endpoint);
    let service = connection_service(profile, credentials, known_hosts);
    let lease = service
        .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
        .await
        .expect("busy-peer lease connects");
    let request_lease = lease.clone();
    let forward_task = tokio::spawn(async move {
        request_lease
            .request_remote_forward(
                RemoteForwardRequest {
                    bind_host: "127.0.0.1".to_owned(),
                    bind_port: 30_481,
                },
                CancellationToken::new(),
            )
            .await
    });
    wait_for_counter(&server.remote_forward_request_count, 1).await;

    let cancel = CancellationToken::new();
    let exec_cancel = cancel.clone();
    let exec_lease = lease.clone();
    let exec_task =
        tokio::spawn(async move { exec_lease.exec_stream(exec_request(), exec_cancel).await });
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    let started = tokio::time::Instant::now();
    cancel.cancel();
    let result = tokio::time::timeout(std::time::Duration::from_millis(300), exec_task)
        .await
        .expect("cancelled channel lock wait returns promptly")
        .expect("channel task does not panic");
    let error = result.err().expect("cancelled channel lock wait must fail");
    assert_eq!(error.public_code(), PublicErrorCode::Cancelled);
    assert!(started.elapsed() < std::time::Duration::from_millis(250));

    forward_task.abort();
    let _ = forward_task.await;
    lease
        .close_until(
            tokio::time::Instant::now() + std::time::Duration::from_secs(2),
            "channel lock cancellation test complete",
        )
        .await
        .expect("busy lease closes after cancellation");
    server
        .hard_disconnect_accepted_connections()
        .await
        .expect("busy server connection cleans up");
    server.shutdown().await;
}

#[tokio::test]
async fn missing_or_incomplete_authentication_is_rejected_before_network() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    for authentication in [
        None,
        Some(SshAuthentication::PrivateKey {
            path: None,
            secret: None,
            passphrase: None,
        }),
    ] {
        let mut profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
        profile.authentication = authentication;
        let host_id = profile.host_id.clone();
        let service = connection_service(
            profile,
            Arc::new(TestCredentialResolver::default()),
            Arc::new(TestKnownHostsRepository::default()),
        );
        let error = service
            .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
            .await
            .err()
            .expect("incomplete authentication must fail");
        assert_eq!(error.public_code(), PublicErrorCode::Invalid);
    }
    assert_eq!(server.accepted_connections.load(Ordering::Relaxed), 0);
    server.shutdown().await;
}

#[tokio::test]
async fn invalid_private_key_path_is_rejected_before_network() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("loopback server starts");
    for path in ["   ", "/tmp/id_\nkey", "/tmp/id_\u{0007}key"] {
        let mut profile = profile_for(&server, RemoteProtocol::Ssh, SshAuthentication::NoAuth);
        profile.authentication = Some(SshAuthentication::PrivateKey {
            path: Some(PathBuf::from(path)),
            secret: None,
            passphrase: None,
        });
        let host_id = profile.host_id.clone();
        let service = connection_service(
            profile,
            Arc::new(TestCredentialResolver::default()),
            Arc::new(TestKnownHostsRepository::default()),
        );
        let error = service
            .connect(host_id, ConnectionIntent::Exec, CancellationToken::new())
            .await
            .err()
            .expect("invalid private key path must fail");
        assert_eq!(
            error.public_code(),
            PublicErrorCode::Invalid,
            "private key path {path:?}"
        );
    }
    assert_eq!(server.accepted_connections.load(Ordering::Relaxed), 0);
    server.shutdown().await;
}

#[tokio::test]
async fn auth_none_timeout_and_cancel_are_bounded() {
    let timeout_server = SshServerFixture::spawn(SshServerOptions {
        accept_none: false,
        none_rejection_methods: Some(vec![russh::MethodKind::Password]),
        auth_delay: std::time::Duration::from_millis(400),
        ..SshServerOptions::default()
    })
    .await
    .expect("timeout fixture starts");
    let mut timeout_profile = profile_for(
        &timeout_server,
        RemoteProtocol::Ssh,
        SshAuthentication::NoAuth,
    );
    timeout_profile.connect_timeout_ms = 120;
    let timeout_host_id = timeout_profile.host_id.clone();
    let timeout_service = connection_service(
        timeout_profile.clone(),
        Arc::new(TestCredentialResolver::default()),
        trusted_known_hosts(&timeout_server, &timeout_profile.endpoint),
    );
    let error = timeout_service
        .connect(
            timeout_host_id,
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("delayed auth must hit the absolute deadline");
    assert_eq!(error.public_code(), PublicErrorCode::Timeout);
    timeout_server.shutdown().await;

    let cancel_server = SshServerFixture::spawn(SshServerOptions {
        accept_none: false,
        none_rejection_methods: Some(vec![russh::MethodKind::Password]),
        auth_delay: std::time::Duration::from_millis(500),
        ..SshServerOptions::default()
    })
    .await
    .expect("cancel fixture starts");
    let mut cancel_profile = profile_for(
        &cancel_server,
        RemoteProtocol::Ssh,
        SshAuthentication::NoAuth,
    );
    cancel_profile.connect_timeout_ms = 5_000;
    let cancel_host_id = cancel_profile.host_id.clone();
    let cancel_service = connection_service(
        cancel_profile.clone(),
        Arc::new(TestCredentialResolver::default()),
        trusted_known_hosts(&cancel_server, &cancel_profile.endpoint),
    );
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let task = tokio::spawn(async move {
        cancel_service
            .connect(cancel_host_id, ConnectionIntent::Exec, task_cancel)
            .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while cancel_server.auth_none_attempts.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("server receives auth_none before cancellation");
    cancel.cancel();
    let result = tokio::time::timeout(std::time::Duration::from_secs(3), task)
        .await
        .expect("cancelled auth returns promptly")
        .expect("connect task does not panic");
    let error = result.err().expect("cancelled auth must fail");
    assert_eq!(error.public_code(), PublicErrorCode::Cancelled);
    cancel_server.shutdown().await;
}

struct RetryableOpenFailureConnections {
    handle: Arc<RetryableOpenFailureHandle>,
}

struct RetryableOpenFailureHandle {
    host_id: HostId,
    close_attempts: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl RemoteConnectionService for RetryableOpenFailureConnections {
    async fn connect(
        &self,
        host_id: HostId,
        _intent: ConnectionIntent,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        if host_id != self.handle.host_id {
            return Err(AppError::not_found("test host not found"));
        }
        let inner: Arc<dyn RemoteConnectionHandle> = self.handle.clone();
        Ok(RemoteConnectionLease::new(inner))
    }
}

#[async_trait::async_trait]
impl RemoteConnectionHandle for RetryableOpenFailureHandle {
    fn host_id(&self) -> &HostId {
        &self.host_id
    }

    fn capabilities(&self) -> ConnectionCapabilities {
        ConnectionCapabilities {
            terminal: true,
            exec: false,
            sftp: false,
            tunnel: false,
        }
    }

    fn shell_dialect(&self) -> RemoteShellDialect {
        RemoteShellDialect::Unknown
    }

    async fn open_terminal(
        &self,
        _request: TerminalOpenRequest,
        _cancel: CancellationToken,
    ) -> AppResult<SessionTransport> {
        Err(AppError::unsupported("injected PTY setup rejection"))
    }

    async fn exec_stream(
        &self,
        _request: ExecRequest,
        _cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        Err(AppError::unsupported("test exec stream is unused"))
    }

    async fn exec_shell(
        &self,
        _request: ShellScriptRequest,
        _cancel: CancellationToken,
    ) -> AppResult<CommandStreamHandle> {
        Err(AppError::unsupported("test shell command is unused"))
    }

    async fn open_sftp(
        &self,
        _request: OpenSftpRequest,
        _cancel: CancellationToken,
    ) -> AppResult<SftpChannelHandle> {
        Err(AppError::unsupported("test SFTP channel is unused"))
    }

    async fn open_tunnel(
        &self,
        _request: TunnelRequest,
        _cancel: CancellationToken,
    ) -> AppResult<TunnelChannelHandle> {
        Err(AppError::unsupported("test tunnel channel is unused"))
    }

    async fn request_remote_forward(
        &self,
        _request: RemoteForwardRequest,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteForwardHandle> {
        Err(AppError::unsupported("test remote forward is unused"))
    }

    async fn close_until(&self, _deadline: tokio::time::Instant, _reason: &str) -> AppResult<()> {
        if self.close_attempts.fetch_add(1, Ordering::Relaxed) == 0 {
            Err(AppError::timeout("injected first lease cleanup timeout"))
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn failed_ordinary_ssh_open_returns_retryable_lease_owner() {
    let host_id = HostId::new();
    let close_attempts = Arc::new(AtomicUsize::new(0));
    let handle = Arc::new(RetryableOpenFailureHandle {
        host_id: host_id.clone(),
        close_attempts: Arc::clone(&close_attempts),
    });
    let service: Arc<dyn RemoteConnectionService> =
        Arc::new(RetryableOpenFailureConnections { handle });
    let factory = SshSessionTransportFactory::new(service);
    let target = ssh_session_target(host_id);

    let error = factory
        .open(&target, TerminalSize::default(), CancellationToken::new())
        .await
        .err()
        .expect("injected PTY setup failure must not publish a transport");
    let (primary_error, cleanup_owner) = error.into_parts();
    assert_eq!(
        primary_error.public_code(),
        dustterm_application::PublicErrorCode::Unsupported
    );
    let cleanup_owner = cleanup_owner.expect("failed rollback retains its lease owner");
    assert_eq!(close_attempts.load(Ordering::Relaxed), 1);

    cleanup_owner
        .close_until(tokio::time::Instant::now() + std::time::Duration::from_secs(1))
        .await
        .expect("the manager-held owner can retry lease close");
    assert_eq!(close_attempts.load(Ordering::Relaxed), 2);
}
