
mod support;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex as StdMutex, atomic::Ordering},
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    connections::{
        ChannelLane, CommandEvent, ConnectionIntent, ExecRequest, HostConnectionRepository,
        OpenSftpRequest, RemoteConnectionService, RemoteShellKind, TerminalOpenRequest,
    },
};
use dustterm_domain::{
    connections::{
        CredentialRef, HostConnectionProfile, HostEndpoint, RemoteProtocol, RemoteShellDialect,
        SshAuthentication, 
    },
    identity::HostId,
    sessions::TerminalSize,
};
use dustterm_infrastructure::connections::{
    PooledRemoteConnectionConfig, PooledRemoteConnectionService, RusshRemoteConnectionDependencies,
    RusshRemoteConnectionService,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use support::ssh_harness::{
    SshServerFixture, SshServerOptions, TestCredentialResolver, TestKnownHostsRepository,
};

#[derive(Default)]
struct MutableHostRepository {
    profiles: StdMutex<HashMap<HostId, HostConnectionProfile>>,
}

impl MutableHostRepository {
    fn upsert(&self, profile: HostConnectionProfile) {
        self.profiles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(profile.host_id.clone(), profile);
    }
}

#[async_trait]
impl HostConnectionRepository for MutableHostRepository {
    async fn load(&self, host_id: &HostId) -> AppResult<HostConnectionProfile> {
        self.profiles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(host_id)
            .cloned()
            .ok_or_else(|| AppError::not_found("test host profile"))
    }
}

fn build_pooled_harness(
    server: &SshServerFixture,
    config: PooledRemoteConnectionConfig,
) -> (
    Arc<RusshRemoteConnectionService>,
    Arc<PooledRemoteConnectionService>,
    Arc<MutableHostRepository>,
    HostConnectionProfile,
) {
    let host_id = HostId::new();
    let endpoint = HostEndpoint {
        host: server.address.ip().to_string(),
        port: server.address.port(),
        username: "dustterm".to_owned(),
    };
    let profile = HostConnectionProfile {
        host_id: host_id.clone(),
        protocol: RemoteProtocol::Ssh,
        endpoint: endpoint.clone(),
        authentication: Some(SshAuthentication::Password {
            secret: CredentialRef::new("pool-test:password").expect("fixed ref is valid"),
        }),
        shell_dialect: RemoteShellDialect::Posix,
        connect_timeout_ms: 4_000,
        keepalive_interval_ms: None,
        forward_agent: false,
        host_key_policy: Default::default(),
    };
    let hosts = Arc::new(MutableHostRepository::default());
    hosts.upsert(profile.clone());
    let credentials = Arc::new(TestCredentialResolver::default());
    credentials.insert_password("pool-test:password", "test-password");
    let known_hosts = Arc::new(TestKnownHostsRepository::default());
    known_hosts.trust_fingerprint(&endpoint, "ecdsa-sha2-nistp256", &server.fingerprint_sha256);
    let backend = Arc::new(RusshRemoteConnectionService::new(
        RusshRemoteConnectionDependencies {
            hosts: hosts.clone(),
            credentials,
            known_hosts,
        },
    ));
    let pool = Arc::new(PooledRemoteConnectionService::with_config(
        backend.clone(),
        hosts.clone(),
        config,
    ));
    (backend, pool, hosts, profile)
}

#[tokio::test]
async fn exec_and_sftp_requests_reuse_single_ssh_connection() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback SSH fixture starts");
    let (backend, pool, _hosts, profile) =
        build_pooled_harness(&server, PooledRemoteConnectionConfig::default());

    for index in 0..6 {
        let intent = if index % 2 == 0 {
            ConnectionIntent::Exec
        } else {
            ConnectionIntent::Sftp
        };
        let lease = pool
            .connect(profile.host_id.clone(), intent, CancellationToken::new())
            .await
            .expect("pooled lease acquires");
        if intent == ConnectionIntent::Exec {
            let mut stream = lease
                .exec_stream(
                    ExecRequest {
                        program: "echo".to_owned(),
                        args: vec![format!("ok-{index}")],
                        environment: Default::default(),
                        working_directory: None,
                    },
                    CancellationToken::new(),
                )
                .await
                .expect("pooled exec channel opens");
            assert_eq!(pool.activity().expect("activity").routes, 1);
            while let Some(event) = stream.next_event().await.expect("event") {
                if matches!(event, CommandEvent::Exited { .. }) {
                    break;
                }
            }
            stream.close().await.expect("exec stream closes");
        } else {
            let channel = lease
                .open_sftp(
                    OpenSftpRequest {
                        lane: ChannelLane::Interactive,
                    },
                    CancellationToken::new(),
                )
                .await
                .expect("pooled sftp channel opens");
            assert_eq!(pool.activity().expect("activity").routes, 1);
            drop(channel);
        }
        lease
            .close("caller done")
            .await
            .expect("pooled lease releases");
    }

    assert_eq!(
        server.accepted_connections.load(Ordering::Relaxed),
        1,
    );
    assert_eq!(pool.pooled_host_count(), 1);
    assert_eq!(
        pool.activity().expect("idle activity").routes,
        0,
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    let (pool_res, backend_res) = tokio::join!(
        pool.shutdown_until(deadline),
        backend.shutdown_until(deadline)
    );
    pool_res.expect("pool shuts down cleanly");
    backend_res.expect("backend shuts down cleanly");
    assert_eq!(backend.cleanup_status().reserved_route_owners, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn concurrent_and_cancelled_callers_coalesce_onto_single_flight_dial() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Zsh,
        shell_probe_delay: Duration::from_millis(250),
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback SSH fixture starts");
    let (backend, pool, hosts, mut profile) =
        build_pooled_harness(&server, PooledRemoteConnectionConfig::default());
    profile.shell_dialect = RemoteShellDialect::Unknown;
    hosts.upsert(profile.clone());

    let mut cancelled_tasks = Vec::new();
    for _ in 0..4 {
        let pool = pool.clone();
        let host_id = profile.host_id.clone();
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let handle = tokio::spawn(async move {
            pool.connect(host_id, ConnectionIntent::Sftp, task_cancel)
                .await
        });
        cancelled_tasks.push((cancel, handle));
    }

    let survivor_pool = pool.clone();
    let survivor_host = profile.host_id.clone();
    let survivor = tokio::spawn(async move {
        survivor_pool
            .connect(
                survivor_host,
                ConnectionIntent::Exec,
                CancellationToken::new(),
            )
            .await
    });

    tokio::time::sleep(Duration::from_millis(40)).await;
    for (cancel, handle) in cancelled_tasks {
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("cancelled caller returns immediately")
            .expect("task joins");
        assert_eq!(
            result.err().expect("cancelled").public_code(),
            PublicErrorCode::Cancelled
        );
    }

    let lease = survivor
        .await
        .expect("survivor joins")
        .expect("shared single-flight dial completes cleanly");
    lease.close("done").await.expect("release");

    let warm_lease = pool
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Sftp,
            CancellationToken::new(),
        )
        .await
        .expect("warm pool hit");
    warm_lease.close("done").await.expect("release");

    assert_eq!(
        server.accepted_connections.load(Ordering::Relaxed),
        1,
    );
    assert_eq!(backend.cleanup_status().pending_handshakes, 0);

    let deadline = Instant::now() + Duration::from_secs(3);
    let (pool_res, backend_res) = tokio::join!(
        pool.shutdown_until(deadline),
        backend.shutdown_until(deadline)
    );
    pool_res.expect("pool shuts down");
    backend_res.expect("backend shuts down");
    assert_eq!(backend.cleanup_status().reserved_route_owners, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn terminal_intent_bypasses_pool_with_dedicated_connection() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback SSH fixture starts");
    let (backend, pool, _hosts, profile) =
        build_pooled_harness(&server, PooledRemoteConnectionConfig::default());

    let aux_lease = pool
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("aux pooled connect");
    aux_lease.close("aux done").await.expect("release");
    assert_eq!(pool.activity().expect("idle").routes, 0);

    let term_lease = pool
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Terminal,
            CancellationToken::new(),
        )
        .await
        .expect("dedicated terminal connect");
    let transport = term_lease
        .open_terminal(
            TerminalOpenRequest {
                plain_shell: false,
                term: "xterm-256color".to_owned(),
                size: TerminalSize::default(),
                environment: Default::default(),
                command: None,
                program: None,
                args: Vec::new(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("dedicated terminal opens");

    assert_eq!(server.accepted_connections.load(Ordering::Relaxed), 2);
    assert_eq!(
        pool.activity().expect("active terminal").routes,
        1,
    );

    drop(transport);
    term_lease.close("terminal closed").await.expect("close");

    let deadline = Instant::now() + Duration::from_secs(3);
    let (pool_res, backend_res) = tokio::join!(
        pool.shutdown_until(deadline),
        backend.shutdown_until(deadline)
    );
    pool_res.expect("pool shuts down");
    backend_res.expect("backend shuts down");
    server.shutdown().await;
}

#[tokio::test]
async fn profile_change_evicts_stale_pooled_connection() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback SSH fixture starts");
    let (backend, pool, hosts, mut profile) =
        build_pooled_harness(&server, PooledRemoteConnectionConfig::default());

    let lease1 = pool
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("first connect");
    lease1.close("done").await.expect("release");
    assert_eq!(server.accepted_connections.load(Ordering::Relaxed), 1);

    profile.connect_timeout_ms = 5_500;
    hosts.upsert(profile.clone());

    let lease2 = pool
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("reconnect with updated profile");
    lease2.close("done").await.expect("release");

    assert_eq!(
        server.accepted_connections.load(Ordering::Relaxed),
        2,
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    let (pool_res, backend_res) = tokio::join!(
        pool.shutdown_until(deadline),
        backend.shutdown_until(deadline)
    );
    pool_res.expect("pool shuts down");
    backend_res.expect("backend shuts down");
    server.shutdown().await;
}

#[tokio::test]
async fn server_hard_disconnect_is_evicted_and_open_sftp_transparently_recovers() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback SSH fixture starts");
    let (backend, pool, _hosts, profile) =
        build_pooled_harness(&server, PooledRemoteConnectionConfig::default());

    let initial_lease = pool
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Sftp,
            CancellationToken::new(),
        )
        .await
        .expect("initial connect");
    initial_lease.close("initial done").await.expect("release");
    let stale_reused_lease = pool
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Sftp,
            CancellationToken::new(),
        )
        .await
        .expect("reused connect");
    assert_eq!(server.accepted_connections.load(Ordering::Relaxed), 1);

    server
        .hard_disconnect_accepted_connections()
        .await
        .expect("server disconnects client");
    tokio::time::sleep(Duration::from_millis(40)).await;

    let channel = stale_reused_lease
        .open_sftp(
            OpenSftpRequest {
                lane: ChannelLane::Interactive,
            },
            CancellationToken::new(),
        )
        .await
        .expect("SFTP channel recovers transparently on fresh connection");
    drop(channel);
    stale_reused_lease.close("done").await.expect("release");

    assert_eq!(
        server.accepted_connections.load(Ordering::Relaxed),
        2,
    );

    let deadline = Instant::now() + Duration::from_secs(3);
    let (pool_res, backend_res) = tokio::join!(
        pool.shutdown_until(deadline),
        backend.shutdown_until(deadline)
    );
    pool_res.expect("pool shuts down");
    backend_res.expect("backend shuts down");
    assert_eq!(backend.cleanup_status().reserved_route_owners, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn dropped_channel_open_future_does_not_leak_active_channels() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback SSH fixture starts");
    let (backend, pool, _hosts, profile) = build_pooled_harness(
        &server,
        PooledRemoteConnectionConfig {
            idle_ttl: Duration::from_millis(80),
            max_hosts: 4,
            max_channels_per_host: 2,
        },
    );

    let lease = pool
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("connect");

    let _ = tokio::time::timeout(
        Duration::ZERO,
        lease.exec_stream(
            ExecRequest {
                program: "echo".to_owned(),
                args: vec!["hi".to_owned()],
                environment: Default::default(),
                working_directory: None,
            },
            CancellationToken::new(),
        ),
    )
    .await;
    lease.close("done").await.expect("release");

    assert_eq!(
        pool.activity()
            .expect("activity after dropped future")
            .routes,
        0,
    );

    tokio::time::timeout(Duration::from_secs(2), async {
        while pool.pooled_host_count() > 0 || server.closed_connections.load(Ordering::Relaxed) < 1
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("idle reaper still closes connection without leaked active_channels");

    let deadline = Instant::now() + Duration::from_secs(3);
    let (pool_res, backend_res) = tokio::join!(
        pool.shutdown_until(deadline),
        backend.shutdown_until(deadline)
    );
    pool_res.expect("pool shuts down");
    backend_res.expect("backend shuts down");
    assert_eq!(backend.cleanup_status().reserved_route_owners, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn idle_reaper_closes_expired_pooled_connection_without_new_requests() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback SSH fixture starts");
    let (backend, pool, _hosts, profile) = build_pooled_harness(
        &server,
        PooledRemoteConnectionConfig {
            idle_ttl: Duration::from_millis(80),
            max_hosts: 4,
            max_channels_per_host: 4,
        },
    );

    let lease = pool
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("connect");
    lease.close("done").await.expect("release");
    assert_eq!(pool.pooled_host_count(), 1);

    tokio::time::timeout(Duration::from_secs(2), async {
        while pool.pooled_host_count() > 0 || server.closed_connections.load(Ordering::Relaxed) < 1
        {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("idle reaper closes expired pooled connection automatically");

    let deadline = Instant::now() + Duration::from_secs(3);
    let (pool_res, backend_res) = tokio::join!(
        pool.shutdown_until(deadline),
        backend.shutdown_until(deadline)
    );
    pool_res.expect("pool shuts down");
    backend_res.expect("backend shuts down");
    assert_eq!(backend.cleanup_status().reserved_route_owners, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn active_borrowed_lease_is_protected_from_lru_and_idle_eviction() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback SSH fixture starts");
    let (backend, pool, hosts, profile_a) = build_pooled_harness(
        &server,
        PooledRemoteConnectionConfig {
            idle_ttl: Duration::from_millis(60),
            max_hosts: 1,
            max_channels_per_host: 4,
        },
    );
    let mut profile_b = profile_a.clone();
    profile_b.host_id = HostId::new();
    hosts.upsert(profile_b.clone());

    let lease_a = pool
        .connect(
            profile_a.host_id.clone(),
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("host A connects");
    tokio::time::sleep(Duration::from_millis(90)).await;

    let lease_b = pool
        .connect(
            profile_b.host_id.clone(),
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .expect("host B falls back to unpooled while host A lease is active");

    let mut stream_a = lease_a
        .exec_stream(
            ExecRequest {
                program: "echo".to_owned(),
                args: vec!["still-alive".to_owned()],
                environment: Default::default(),
                working_directory: None,
            },
            CancellationToken::new(),
        )
        .await
        .expect("host A lease remains open and usable");
    while let Some(event) = stream_a.next_event().await.expect("event") {
        if matches!(event, CommandEvent::Exited { .. }) {
            break;
        }
    }
    stream_a.close().await.expect("stream A closes");
    lease_b.close("host B done").await.expect("lease B closes");
    lease_a.close("host A done").await.expect("lease A closes");

    tokio::time::timeout(Duration::from_secs(2), async {
        while pool.pooled_host_count() > 0 {
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .expect("host A entry reaps after lease is returned");

    let deadline = Instant::now() + Duration::from_secs(3);
    pool.shutdown_until(deadline)
        .await
        .expect("pool shuts down");
    backend
        .shutdown_until(deadline)
        .await
        .expect("backend shuts down");
    assert_eq!(backend.cleanup_status().reserved_route_owners, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn sftp_only_host_pools_sftp_and_rejects_exec_before_dial() {
    let server = SshServerFixture::spawn(SshServerOptions {
        shell_probe_kind: RemoteShellKind::Bash,
        ..SshServerOptions::default()
    })
    .await
    .expect("loopback SSH fixture starts");
    let (backend, pool, hosts, mut profile) =
        build_pooled_harness(&server, PooledRemoteConnectionConfig::default());
    profile.protocol = RemoteProtocol::Sftp;
    hosts.upsert(profile.clone());

    let exec_err = pool
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Exec,
            CancellationToken::new(),
        )
        .await
        .err()
        .expect("SFTP-only host must reject Exec");
    assert_eq!(
        exec_err.public_code(),
        PublicErrorCode::CapabilityNotSupported
    );
    assert_eq!(
        server.accepted_connections.load(Ordering::Relaxed),
        0,
    );

    for _ in 0..3 {
        let lease = pool
            .connect(
                profile.host_id.clone(),
                ConnectionIntent::Sftp,
                CancellationToken::new(),
            )
            .await
            .expect("SFTP-only host connects");
        let channel = lease
            .open_sftp(
                OpenSftpRequest {
                    lane: ChannelLane::Interactive,
                },
                CancellationToken::new(),
            )
            .await
            .expect("SFTP channel opens");
        drop(channel);
        lease.close("done").await.expect("release");
    }
    assert_eq!(server.accepted_connections.load(Ordering::Relaxed), 1);

    let deadline = Instant::now() + Duration::from_secs(3);
    pool.shutdown_until(deadline)
        .await
        .expect("pool shuts down");
    backend
        .shutdown_until(deadline)
        .await
        .expect("backend shuts down");
    assert_eq!(backend.cleanup_status().reserved_route_owners, 0);
    server.shutdown().await;
}
