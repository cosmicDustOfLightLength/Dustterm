
mod support;

use dustterm_application::{
    AppError, AppResult,
    connections::{
        ChangedHostKey, ConnectionIntent, HostKeyIdentity, HostKeyStatus, KnownHostsRepository,
        RemoteConnectionService, UnknownHostKey,
    },
};
use dustterm_domain::{
    connections::{
        CredentialRef, HostConnectionProfile, HostEndpoint, RemoteProtocol, RemoteShellDialect,
        SshAuthentication, SshHostKeyPolicy, 
    },
    identity::HostId,
};
use dustterm_infrastructure::{connections::KnownHostsStore, storage::StorageCoordinator};
use russh::keys::{HashAlg, ssh_key::PublicKey};
use std::{
    error::Error,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use support::ssh_harness::{
    SshServerFixture, SshServerOptions, TestCredentialResolver, TestKnownHostsRepository,
    connection_service,
};
use tempfile::tempdir;
use tokio_util::sync::CancellationToken;

fn setup(server: &SshServerFixture) -> (HostConnectionProfile, Arc<TestCredentialResolver>) {
    let credentials = Arc::new(TestCredentialResolver::default());
    credentials.insert_password("test:password", "test-password");
    (
        HostConnectionProfile {
            host_id: HostId::new(),
            protocol: RemoteProtocol::Ssh,
            endpoint: HostEndpoint {
                host: server.address.ip().to_string(),
                port: server.address.port(),
                username: "dustterm".into(),
            },
            authentication: Some(SshAuthentication::Password {
                secret: CredentialRef::new("test:password").expect("reference"),
            }),
            shell_dialect: RemoteShellDialect::Posix,
            connect_timeout_ms: 2_000,
            keepalive_interval_ms: None,
            forward_agent: false,
            host_key_policy: SshHostKeyPolicy::Strict,
        },
        credentials,
    )
}

#[tokio::test]
async fn unknown_key_is_typed_then_explicitly_trusted_and_retried() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("server");
    let root = tempdir().expect("root");
    let known = Arc::new(KnownHostsStore::new(
        StorageCoordinator::new(root.path()),
        true,
    ));
    let (profile, credentials) = setup(&server);
    let service = connection_service(profile.clone(), credentials.clone(), known.clone());
    let error = match service
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Tunnel,
            CancellationToken::new(),
        )
        .await
    {
        Ok(_) => panic!("unknown key must be rejected"),
        Err(error) => error,
    };
    let unknown = error
        .source()
        .and_then(|source| source.downcast_ref::<UnknownHostKey>())
        .expect("typed unknown key");
    assert_eq!(unknown.endpoint, profile.endpoint);
    assert_eq!(
        unknown.identity.fingerprint_sha256,
        server.fingerprint_sha256
    );
    assert!(!format!("{error:?}").contains(&unknown.identity.public_key_openssh));
    assert_eq!(credentials.resolve_count.load(Ordering::Relaxed), 0);
    assert!(!root.path().join("known_hosts").exists());
    known
        .record_unknown(&unknown.endpoint, &unknown.identity)
        .await
        .expect("explicit trust");
    let lease = service
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Tunnel,
            CancellationToken::new(),
        )
        .await
        .expect("known key connects");
    lease
        .close_until(
            tokio::time::Instant::now() + Duration::from_secs(3),
            "test complete",
        )
        .await
        .expect("close");
    service
        .shutdown_until(tokio::time::Instant::now() + Duration::from_secs(3))
        .await
        .expect("drain");
    server.shutdown().await;
}

#[tokio::test]
async fn changed_key_is_rejected_and_preserves_previous() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("server");
    let (profile, credentials) = setup(&server);
    let known = Arc::new(TestKnownHostsRepository::default());
    known.trust_fingerprint(&profile.endpoint, "ecdsa-sha2-nistp256", "SHA256:old");
    let service = connection_service(profile.clone(), credentials.clone(), known.clone());
    let error = match service
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Tunnel,
            CancellationToken::new(),
        )
        .await
    {
        Ok(_) => panic!("changed key must be rejected"),
        Err(error) => error,
    };
    let changed = error
        .source()
        .and_then(|source| source.downcast_ref::<ChangedHostKey>())
        .expect("typed changed key");
    assert_eq!(changed.previous_fingerprint_sha256, "SHA256:old");
    assert_eq!(
        changed.identity.fingerprint_sha256,
        server.fingerprint_sha256
    );
    assert!(changed.to_string().contains("connection was refused"));
    assert!(matches!(
        known
            .inspect(&profile.endpoint, &changed.identity)
            .await
            .expect("inspect"),
        HostKeyStatus::Changed { .. }
    ));
    assert_eq!(credentials.resolve_count.load(Ordering::Relaxed), 0);
    service
        .shutdown_until(tokio::time::Instant::now() + Duration::from_secs(3))
        .await
        .expect("drain");
    server.shutdown().await;
}

struct BrokenKnownHosts;
#[async_trait::async_trait]
impl KnownHostsRepository for BrokenKnownHosts {
    async fn inspect(&self, _: &HostEndpoint, _: &HostKeyIdentity) -> AppResult<HostKeyStatus> {
        Err(AppError::infrastructure("fixture read failed"))
    }
    async fn record(&self, _: &HostEndpoint, _: &HostKeyIdentity) -> AppResult<()> {
        panic!("strict failure must not write")
    }
}

#[tokio::test]
async fn strict_read_failure_fails_closed() {
    let server = SshServerFixture::spawn(SshServerOptions::default())
        .await
        .expect("server");
    let (profile, credentials) = setup(&server);
    let service = connection_service(
        profile.clone(),
        credentials.clone(),
        Arc::new(BrokenKnownHosts),
    );
    let error = match service
        .connect(
            profile.host_id.clone(),
            ConnectionIntent::Tunnel,
            CancellationToken::new(),
        )
        .await
    {
        Ok(_) => panic!("read failure must be rejected"),
        Err(error) => error,
    };
    assert!(error.public_message().contains("strict check"));
    assert_eq!(credentials.resolve_count.load(Ordering::Relaxed), 0);
    service
        .shutdown_until(tokio::time::Instant::now() + Duration::from_secs(3))
        .await
        .expect("drain");
    server.shutdown().await;
}

fn identity(text: &str) -> HostKeyIdentity {
    let key = PublicKey::from_openssh(text).expect("fixture public key");
    HostKeyIdentity {
        algorithm: key.algorithm().to_string(),
        fingerprint_sha256: key.fingerprint(HashAlg::Sha256).to_string(),
        public_key_openssh: text.into(),
    }
}

#[tokio::test]
async fn revoked_key_is_rejected_only_by_strict_policy() {
    let root = tempdir().expect("root");
    let store = KnownHostsStore::new(StorageCoordinator::new(root.path()), true);
    let endpoint = HostEndpoint {
        host: "example.test".into(),
        port: 22,
        username: "test".into(),
    };
    let key = identity(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ",
    );
    std::fs::write(
        root.path().join("known_hosts"),
        format!(
            "@revoked example.test {}\nexample.test {}\n",
            key.public_key_openssh, key.public_key_openssh
        ),
    )
    .expect("fixture");
    assert_eq!(
        store
            .inspect(&endpoint, &key)
            .await
            .expect("ordinary classification"),
        HostKeyStatus::Known
    );
    assert!(store.inspect_strict(&endpoint, &key).await.is_err());
    assert!(store.record_unknown(&endpoint, &key).await.is_err());
    let commented = identity(&format!("{} fixture-comment", key.public_key_openssh));
    assert!(store.record_unknown(&endpoint, &commented).await.is_err());
}

#[tokio::test]
async fn concurrent_first_trust_cannot_replace_a_different_key() {
    let root = tempdir().expect("root");
    let store = KnownHostsStore::new(StorageCoordinator::new(root.path()), true);
    let independent_store = KnownHostsStore::new(StorageCoordinator::new(root.path()), true);
    let endpoint = HostEndpoint {
        host: "example.test".into(),
        port: 22,
        username: "test".into(),
    };
    let first = identity(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ",
    );
    let second = identity(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIA6rWI3G1sz07DnfFlrouTcysQlj2P+jpNSOEWD9OJ3X",
    );
    let (one, two) = tokio::join!(
        store.record_unknown(&endpoint, &first),
        independent_store.record_unknown(&endpoint, &second)
    );
    assert_ne!(one.is_ok(), two.is_ok());
    let (known, changed) = if one.is_ok() {
        (&first, &second)
    } else {
        (&second, &first)
    };
    assert_eq!(
        store.inspect(&endpoint, known).await.expect("known"),
        HostKeyStatus::Known
    );
    assert!(matches!(
        store.inspect(&endpoint, changed).await.expect("changed"),
        HostKeyStatus::Changed { .. }
    ));
    assert!(store.record_unknown(&endpoint, changed).await.is_err());
}

#[tokio::test]
async fn first_trust_waits_for_shared_storage_file_lock() {
    let root = tempdir().expect("root");
    let coordinator = StorageCoordinator::new(root.path());
    let (locked_tx, locked_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, release_rx) = std::sync::mpsc::sync_channel(1);
    let holder = std::thread::spawn(move || {
        let guard = coordinator.lock().expect("shared storage lock");
        locked_tx.send(()).expect("notify lock held");
        release_rx.recv().expect("release signal");
        drop(guard);
    });
    locked_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("lock acquired");
    assert!(root.path().join(".storage.lock").exists());
    let store = Arc::new(KnownHostsStore::new(
        StorageCoordinator::new(root.path()),
        true,
    ));
    let endpoint = HostEndpoint {
        host: "lock.test".into(),
        port: 22,
        username: "test".into(),
    };
    let key = identity(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ",
    );
    let writer_store = store.clone();
    let writer_endpoint = endpoint.clone();
    let writer_key = key.clone();
    let mut writer = tokio::spawn(async move {
        writer_store
            .record_unknown(&writer_endpoint, &writer_key)
            .await
    });
    let blocked = tokio::time::timeout(Duration::from_millis(100), &mut writer)
        .await
        .is_err();
    let unchanged_while_locked = !root.path().join("known_hosts").exists();
    release_tx.send(()).expect("release lock");
    holder.join().expect("holder joined");
    writer
        .await
        .expect("writer joined")
        .expect("trust committed");
    assert!(blocked, "write must wait for an independent coordinator");
    assert!(
        unchanged_while_locked,
        "known_hosts cannot change before lock release"
    );
    assert_eq!(
        store.inspect(&endpoint, &key).await.expect("read back"),
        HostKeyStatus::Known
    );
}
