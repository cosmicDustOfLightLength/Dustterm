
use std::{
    borrow::Cow,
    net::SocketAddr,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::{
    AppResult, AuthenticationFailureReason, PublicErrorCode,
    connections::{HostKeyIdentity, HostKeyStatus, KnownHostsRepository},
};
use dustterm_domain::connections::HostEndpoint;
use russh::{
    client,
    keys::{
        Algorithm, EcdsaCurve, HashAlg, PrivateKey, agent::client::AgentClient,
        signature::Signer as _, ssh_key::private::KeypairData,
    },
    server,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use super::{
    ForwardRouter, RusshHandler, RusshPeerSession, acquire_auth_handle,
    authenticate_agent_identities_until, connect_timeout, make_peer_session, ssh_test_keys,
};

const AGENT_REQUEST_IDENTITIES: u8 = 11;
const AGENT_IDENTITIES_ANSWER: u8 = 12;
const AGENT_SIGN_REQUEST: u8 = 13;
const AGENT_SIGN_RESPONSE: u8 = 14;
const TEST_TIMEOUT_MS: u64 = 5_000;
const TEST_BOUND: Duration = Duration::from_secs(2);

#[tokio::test]
async fn agent_rsa_identity_uses_sha512_when_server_advertises_it() {
    let (result, flags) = run_agent_authentication(None).await;
    result.expect("RSA agent authentication completes");
    assert_eq!(
        flags,
        vec![4],
        "agent must be asked for an rsa-sha2-512 signature"
    );
}

#[tokio::test]
async fn agent_rsa_identity_uses_sha256_when_only_sha256_is_advertised() {
    let (result, flags) = run_agent_authentication(Some(vec![
        Algorithm::Ecdsa {
            curve: EcdsaCurve::NistP256,
        },
        Algorithm::Rsa {
            hash: Some(HashAlg::Sha256),
        },
    ]))
    .await;
    result.expect("RSA agent authentication completes with SHA-256");
    assert_eq!(
        flags,
        vec![2],
        "agent must be asked for an rsa-sha2-256 signature"
    );
}

#[tokio::test]
async fn agent_rsa_identity_never_uses_a_sha1_signature() {
    let (result, flags) = run_agent_authentication(Some(vec![
        Algorithm::Ecdsa {
            curve: EcdsaCurve::NistP256,
        },
        Algorithm::Rsa { hash: None },
    ]))
    .await;
    let _ = result;
    assert_eq!(flags, vec![4], "a server without SHA-2 still gets SHA-512");
}

#[test]
fn weak_ssh_methods_are_never_offered() {
    let offered = super::ssh_algorithms();
    let names = |list: Vec<&str>| list.join(",");
    let all = [
        names(offered.kex.iter().map(AsRef::as_ref).collect()),
        names(offered.cipher.iter().map(AsRef::as_ref).collect()),
        names(offered.mac.iter().map(AsRef::as_ref).collect()),
    ]
    .join(",");
    for weak in ["sha1", "cbc", "3des", "md5", "none", "arcfour"] {
        assert!(!all.contains(weak), "{weak} is offered: {all}");
    }
    assert!(!offered.key.contains(&Algorithm::Rsa { hash: None }));
    assert!(!offered.key.contains(&Algorithm::Dsa));
    for slow in ["group15-sha512", "group16-sha512", "group17-sha512", "group18-sha512"] {
        assert!(all.contains(slow), "{slow} is missing");
    }
}

#[derive(Clone, Copy)]
enum PublicKeyDecision {
    Accept,
    PartialSuccess,
    RejectWithoutPublicKey,
}

async fn run_agent_authentication(
    preferred_key_algorithms: Option<Vec<Algorithm>>,
) -> (AppResult<()>, Vec<u32>) {
    run_agent_authentication_with(preferred_key_algorithms, PublicKeyDecision::Accept, 1).await
}

async fn run_agent_authentication_with(
    preferred_key_algorithms: Option<Vec<Algorithm>>,
    decision: PublicKeyDecision,
    identity_count: usize,
) -> (AppResult<()>, Vec<u32>) {
    let server = LoopbackServer::spawn_with_decision(preferred_key_algorithms, decision).await;
    let session = connect_test_peer(&server).await;

    let recorded = Arc::new(StdMutex::new(Vec::new()));
    let (client_stream, agent_stream) = tokio::io::duplex(64 * 1024);
    let mut agent_task = tokio::spawn(serve_fake_agent(
        agent_stream,
        decode_test_rsa_key(),
        identity_count,
        Arc::clone(&recorded),
    ));
    let mut agent = AgentClient::connect(client_stream);

    let deadline = tokio::time::Instant::now() + connect_timeout(TEST_TIMEOUT_MS);
    let result = authenticate_agent_identities_until(
        &session,
        &mut agent,
        &CancellationToken::new(),
        deadline,
    )
    .await;
    let flags = recorded
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone();
    drop(agent);

    let agent_finished = match timeout(TEST_BOUND, &mut agent_task).await {
        Ok(joined) => {
            joined.expect("fake agent task does not panic");
            true
        }
        Err(_) => {
            agent_task.abort();
            let _ = agent_task.await;
            false
        }
    };
    drop(session);
    server.shutdown().await;
    assert!(
        agent_finished,
        "fake agent must finish within the bounded test wait"
    );
    (result, flags)
}

#[tokio::test]
async fn agent_partial_success_stops_polling_after_first_identity() {
    let (result, flags) =
        run_agent_authentication_with(None, PublicKeyDecision::PartialSuccess, 2).await;
    let error = result.expect_err("partial_success must fail closed");
    let detail = error
        .authentication_failure_detail()
        .expect("partial_success detail is retained");
    assert_eq!(
        detail.reason,
        AuthenticationFailureReason::AdditionalAuthenticationRequired
    );
    assert_eq!(
        flags.len(),
        1,
        "agent must not be asked to sign for another identity after partial_success"
    );
}

#[tokio::test]
async fn agent_rejection_without_publickey_stops_polling_after_first_identity() {
    let (result, flags) =
        run_agent_authentication_with(None, PublicKeyDecision::RejectWithoutPublicKey, 2).await;
    let error = result.expect_err("publickey removal must fail closed");
    let detail = error
        .authentication_failure_detail()
        .expect("remaining methods detail is retained");
    assert_eq!(detail.reason, AuthenticationFailureReason::Rejected);
    assert_eq!(detail.remaining_methods, vec!["password".to_owned()]);
    assert_eq!(
        flags.len(),
        1,
        "agent must not be asked to sign after publickey is no longer offered"
    );
}

#[tokio::test]
async fn auth_handle_lock_wait_respects_deadline_and_cancellation() {
    let server = LoopbackServer::spawn(None).await;
    let session = connect_test_peer(&server).await;
    let guard = session.handle.lock().await;
    let started = tokio::time::Instant::now();
    let deadline = started + Duration::from_millis(80);
    let error = acquire_auth_handle(&session, &CancellationToken::new(), deadline)
        .await
        .err()
        .expect("contended auth handle lock must hit the deadline");
    assert_eq!(error.public_code(), PublicErrorCode::Timeout);
    assert!(started.elapsed() < Duration::from_millis(400));
    drop(guard);

    let guard = session.handle.lock().await;
    let cancel = CancellationToken::new();
    let task_cancel = cancel.clone();
    let task_session = Arc::clone(&session);
    let task = tokio::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        acquire_auth_handle(&task_session, &task_cancel, deadline)
            .await
            .map(|_| ())
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    let started = tokio::time::Instant::now();
    cancel.cancel();
    let result = timeout(TEST_BOUND, task)
        .await
        .expect("cancelled auth handle lock returns promptly")
        .expect("lock wait task does not panic");
    let error = result.expect_err("cancelled auth handle lock must fail");
    assert_eq!(error.public_code(), PublicErrorCode::Cancelled);
    assert!(started.elapsed() < Duration::from_millis(300));
    drop(guard);
    drop(session);
    server.shutdown().await;
}

async fn connect_test_peer(server: &LoopbackServer) -> Arc<RusshPeerSession> {
    let endpoint = HostEndpoint {
        host: "127.0.0.1".to_owned(),
        port: server.address.port(),
        username: "dustterm".to_owned(),
    };
    let stream = TcpStream::connect(server.address)
        .await
        .expect("loopback SSH socket connects");
    let handler = RusshHandler {
        endpoint: endpoint.clone(),
        known_hosts: Arc::new(TrustAllKnownHosts),
        decision_error: Arc::new(StdMutex::new(None)),
        forward_router: Arc::new(ForwardRouter::default()),
    };
    let mut config = client::Config::default();
    config.nodelay = true;
    let handle = client::connect_stream(Arc::new(config), stream, handler)
        .await
        .expect("loopback SSH handshake completes");
    make_peer_session(handle, &endpoint, CancellationToken::new())
}

struct LoopbackServer {
    address: SocketAddr,
    shutdown: CancellationToken,
    task: JoinHandle<()>,
}

impl LoopbackServer {
    async fn spawn(preferred_key_algorithms: Option<Vec<Algorithm>>) -> Self {
        Self::spawn_with_decision(preferred_key_algorithms, PublicKeyDecision::Accept).await
    }

    async fn spawn_with_decision(
        preferred_key_algorithms: Option<Vec<Algorithm>>,
        decision: PublicKeyDecision,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback SSH listener");
        let address = listener
            .local_addr()
            .expect("read loopback SSH listener address");
        let mut config = server::Config::default();
        config.keys.push(decode_test_rsa_key());
        config.inactivity_timeout = None;
        config.auth_rejection_time = Duration::ZERO;
        config.auth_rejection_time_initial = Some(Duration::ZERO);
        if let Some(algorithms) = preferred_key_algorithms {
            config.preferred.key = Cow::Owned(algorithms);
        }
        let config = Arc::new(config);
        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            tokio::select! {
                _ = task_shutdown.cancelled() => {}
                accepted = listener.accept() => {
                    if let Ok((stream, _)) = accepted {
                        let _ =
                            server::run_stream(config, stream, AcceptAnyPublicKey { decision }).await;
                    }
                }
            }
        });
        Self {
            address,
            shutdown,
            task,
        }
    }

    async fn shutdown(mut self) {
        self.shutdown.cancel();
        if timeout(TEST_BOUND, &mut self.task).await.is_err() {
            self.task.abort();
            let _ = self.task.await;
        }
    }
}

struct AcceptAnyPublicKey {
    decision: PublicKeyDecision,
}

impl server::Handler for AcceptAnyPublicKey {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _public_key: server::VerifiedPublicKey<'_>,
    ) -> Result<server::Auth, Self::Error> {
        Ok(match self.decision {
            PublicKeyDecision::Accept => server::Auth::Accept,
            PublicKeyDecision::PartialSuccess => server::Auth::Reject {
                proceed_with_methods: Some(russh::MethodSet::from(
                    &[russh::MethodKind::PublicKey][..],
                )),
                partial_success: true,
            },
            PublicKeyDecision::RejectWithoutPublicKey => server::Auth::Reject {
                proceed_with_methods: Some(russh::MethodSet::from(
                    &[russh::MethodKind::Password][..],
                )),
                partial_success: false,
            },
        })
    }
}

struct TrustAllKnownHosts;

#[async_trait]
impl KnownHostsRepository for TrustAllKnownHosts {
    async fn inspect(
        &self,
        _endpoint: &HostEndpoint,
        _identity: &HostKeyIdentity,
    ) -> AppResult<HostKeyStatus> {
        Ok(HostKeyStatus::Known)
    }

    async fn record(&self, _endpoint: &HostEndpoint, _identity: &HostKeyIdentity) -> AppResult<()> {
        Ok(())
    }
}

async fn serve_fake_agent(
    mut stream: DuplexStream,
    key: PrivateKey,
    identity_count: usize,
    recorded: Arc<StdMutex<Vec<u32>>>,
) {
    let frame = read_frame(&mut stream).await;
    assert_eq!(
        frame.first(),
        Some(&AGENT_REQUEST_IDENTITIES),
        "agent must receive an identity request first"
    );
    let public_key = key
        .public_key()
        .to_bytes()
        .expect("RSA fixture public key encodes");
    let mut response = vec![AGENT_IDENTITIES_ANSWER];
    response.extend_from_slice(&(identity_count as u32).to_be_bytes());
    for index in 0..identity_count {
        push_string(&mut response, &public_key);
        push_string(
            &mut response,
            format!("dustterm-test-rsa-{index}").as_bytes(),
        );
    }
    write_frame(&mut stream, &response).await;

    while let Some(frame) = try_read_frame(&mut stream).await {
        assert_eq!(
            frame.first(),
            Some(&AGENT_SIGN_REQUEST),
            "agent must only receive sign requests after identity enumeration"
        );
        let mut reader = &frame[1..];
        let requested_key = take_string(&mut reader);
        assert_eq!(
            requested_key,
            public_key.as_slice(),
            "client must ask the agent to sign with the advertised identity"
        );
        let data = take_string(&mut reader).to_vec();
        let flags = u32::from_be_bytes(
            reader
                .get(..4)
                .and_then(|bytes| bytes.try_into().ok())
                .expect("agent sign request carries the hash flag"),
        );
        recorded
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(flags);

        let (algorithm, signature) = sign_with_flags(&key, flags, &data);
        let mut signature_blob = Vec::new();
        push_string(&mut signature_blob, algorithm.as_bytes());
        push_string(&mut signature_blob, &signature);
        let mut response = vec![AGENT_SIGN_RESPONSE];
        push_string(&mut response, &signature_blob);
        write_frame(&mut stream, &response).await;
    }
}

fn sign_with_flags(key: &PrivateKey, flags: u32, data: &[u8]) -> (String, Vec<u8>) {
    let hash = match flags {
        4 => Some(HashAlg::Sha512),
        2 => Some(HashAlg::Sha256),
        _ => None,
    };
    let KeypairData::Rsa(keypair) = key.key_data() else {
        panic!("RSA negotiation fixture must contain an RSA private key");
    };
    let signature = (keypair, hash)
        .try_sign(data)
        .expect("test RSA key signs the agent payload");
    (
        signature.algorithm().as_str().to_owned(),
        signature.as_ref().to_vec(),
    )
}

fn decode_test_rsa_key() -> PrivateKey {
    russh::keys::decode_secret_key(
        std::str::from_utf8(&ssh_test_keys::test_rsa_private_key()).expect("RSA fixture is UTF-8"),
        None,
    )
    .expect("RSA fixture decodes")
}

async fn read_frame(stream: &mut DuplexStream) -> Vec<u8> {
    try_read_frame(stream)
        .await
        .expect("agent frame length and body are readable")
}

async fn try_read_frame(stream: &mut DuplexStream) -> Option<Vec<u8>> {
    let mut length = [0u8; 4];
    if stream.read_exact(&mut length).await.is_err() {
        return None;
    }
    let mut payload = vec![0u8; u32::from_be_bytes(length) as usize];
    if stream.read_exact(&mut payload).await.is_err() {
        return None;
    }
    Some(payload)
}

async fn write_frame(stream: &mut DuplexStream, payload: &[u8]) {
    stream
        .write_all(&(payload.len() as u32).to_be_bytes())
        .await
        .expect("agent frame length is writable");
    stream
        .write_all(payload)
        .await
        .expect("agent frame body is writable");
    stream.flush().await.expect("agent frame flushes");
}

fn push_string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn take_string<'a>(reader: &mut &'a [u8]) -> &'a [u8] {
    let input = *reader;
    let length = input
        .get(..4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_be_bytes)
        .expect("agent frame contains a string length") as usize;
    let body = input
        .get(4..4 + length)
        .expect("agent frame contains the declared string body");
    *reader = &input[4 + length..];
    body
}
