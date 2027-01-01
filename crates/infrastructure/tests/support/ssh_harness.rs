
use std::{
    borrow::Cow,
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{
        CredentialResolver, HostConnectionRepository, HostKeyIdentity, HostKeyStatus,
        KnownHostsRepository, RemoteShellKind, ResolvedCredential,
    },
};
use dustterm_domain::{
    connections::{HostConnectionProfile, HostEndpoint},
    identity::HostId,
};
use russh::server::{self, Auth, Server as _};
use tokio::{net::TcpListener, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

const TEST_SERVER_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAaAAAABNlY2RzYS
1zaGEyLW5pc3RwMjU2AAAACG5pc3RwMjU2AAAAQQQ/i+HCsmZZPy0JhtT64vW7EmeA1DeA
M/VnPq3vAhu+xooJ7IMMK3lUHlBDosyvA2enNbCWyvNQc25dVt4oh9RhAAAAqHG7WMFxu1
jBAAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBD+L4cKyZlk/LQmG
1Pri9bsSZ4DUN4Az9Wc+re8CG77GignsgwwreVQeUEOizK8DZ6c1sJbK81Bzbl1W3iiH1G
EAAAAgLAmXR6IlN0SdiD6o8qr+vUr0mXLbajs/m0UlegElOmoAAAANcm9iZXJ0QGJic2Rl
dgECAw==
-----END OPENSSH PRIVATE KEY-----";

#[derive(Clone)]
pub struct SshServerOptions {
    pub accept_password: bool,
    pub accept_none: bool,
    pub accept_empty_password: bool,
    pub empty_password_partial_success: bool,
    pub none_rejection_methods: Option<Vec<russh::MethodKind>>,
    pub none_partial_success: bool,
    pub cancel_after_none_password_offer: Option<CancellationToken>,
    pub auth_delay: Duration,
    pub accept_public_key: bool,
    pub allow_direct_tcpip: bool,
    pub accept_remote_forward: bool,
    pub remote_forward_assigned_port: u32,
    pub remote_forward_first_request_delay: Duration,
    pub reject_pty: bool,
    pub reject_shell: bool,
    pub reject_exec: bool,
    pub accept_sftp_subsystem: bool,
    pub sftp_setup_stdout: Vec<u8>,
    pub sftp_setup_stderr: Vec<u8>,
    pub exec_burst_chunks: usize,
    pub pty_request_delay: Duration,
    pub close_shell_without_exit_status: bool,
    pub send_shell_exit_signal: bool,
    pub shell_probe_kind: RemoteShellKind,
    pub shell_probe_delay: Duration,
    pub shell_probe_stdout_prefix: Vec<u8>,
    pub shell_probe_stderr_prefix: Vec<u8>,
    pub shell_probe_omit_close: bool,
    pub preferred_key_algorithms: Option<Vec<russh::keys::Algorithm>>,
}

impl Default for SshServerOptions {
    fn default() -> Self {
        Self {
            accept_password: true,
            accept_none: false,
            accept_empty_password: false,
            empty_password_partial_success: false,
            none_rejection_methods: None,
            none_partial_success: false,
            cancel_after_none_password_offer: None,
            auth_delay: Duration::ZERO,
            accept_public_key: true,
            allow_direct_tcpip: false,
            accept_remote_forward: false,
            remote_forward_assigned_port: 41_321,
            remote_forward_first_request_delay: Duration::ZERO,
            reject_pty: false,
            reject_shell: false,
            reject_exec: false,
            accept_sftp_subsystem: true,
            sftp_setup_stdout: Vec::new(),
            sftp_setup_stderr: Vec::new(),
            exec_burst_chunks: 0,
            pty_request_delay: Duration::ZERO,
            close_shell_without_exit_status: false,
            send_shell_exit_signal: false,
            shell_probe_kind: RemoteShellKind::Unknown,
            shell_probe_delay: Duration::ZERO,
            shell_probe_stdout_prefix: Vec::new(),
            shell_probe_stderr_prefix: Vec::new(),
            shell_probe_omit_close: false,
            preferred_key_algorithms: None,
        }
    }
}

pub struct SshServerFixture {
    pub address: SocketAddr,
    pub fingerprint_sha256: String,
    pub exec_commands: Arc<StdMutex<Vec<Vec<u8>>>>,
    pub terminal_input: Arc<StdMutex<Vec<Vec<u8>>>>,
    pub accepted_connections: Arc<AtomicUsize>,
    pub closed_connections: Arc<AtomicUsize>,
    pub pty_requests: Arc<AtomicUsize>,
    pub remote_forward_cancellations: Arc<StdMutex<Vec<(String, u32)>>>,
    pub remote_forward_request_count: Arc<AtomicUsize>,
    pub auth_none_attempts: Arc<AtomicUsize>,
    pub empty_password_attempts: Arc<AtomicUsize>,
    connection_abort_handles: Arc<StdMutex<Vec<tokio::task::AbortHandle>>>,
    shutdown: CancellationToken,
    accept_task: Option<JoinHandle<()>>,
}

impl SshServerFixture {
    pub async fn spawn(options: SshServerOptions) -> AppResult<Self> {
        let private_key =
            russh::keys::decode_secret_key(TEST_SERVER_KEY, None).map_err(|error| {
                AppError::infrastructure_with_source("Test SSH key", error)
            })?;
        let fingerprint_sha256 = private_key
            .public_key()
            .fingerprint(russh::keys::HashAlg::Sha256)
            .to_string();
        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|error| {
            AppError::infrastructure_with_source("Test SSH listener", error)
        })?;
        let address = listener.local_addr().map_err(|error| {
            AppError::infrastructure_with_source("Test SSH", error)
        })?;
        let mut config = server::Config::default();
        config.keys.push(private_key);
        config.inactivity_timeout = None;
        config.auth_rejection_time = Duration::ZERO;
        config.auth_rejection_time_initial = Some(Duration::ZERO);
        if let Some(algorithms) = options.preferred_key_algorithms.clone() {
            config.preferred.key = Cow::Owned(algorithms);
        }
        let config = Arc::new(config);
        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let exec_commands = Arc::new(StdMutex::new(Vec::new()));
        let terminal_input = Arc::new(StdMutex::new(Vec::new()));
        let accepted_connections = Arc::new(AtomicUsize::new(0));
        let closed_connections = Arc::new(AtomicUsize::new(0));
        let pty_requests = Arc::new(AtomicUsize::new(0));
        let remote_forward_cancellations = Arc::new(StdMutex::new(Vec::new()));
        let remote_forward_request_count = Arc::new(AtomicUsize::new(0));
        let auth_none_attempts = Arc::new(AtomicUsize::new(0));
        let empty_password_attempts = Arc::new(AtomicUsize::new(0));
        let connection_abort_handles = Arc::new(StdMutex::new(Vec::new()));
        let server = FixtureServer {
            options: Arc::new(options),
            exec_commands: Arc::clone(&exec_commands),
            terminal_input: Arc::clone(&terminal_input),
            pty_requests: Arc::clone(&pty_requests),
            remote_forward_cancellations: Arc::clone(&remote_forward_cancellations),
            remote_forward_request_count: Arc::clone(&remote_forward_request_count),
            auth_none_attempts: Arc::clone(&auth_none_attempts),
            empty_password_attempts: Arc::clone(&empty_password_attempts),
        };
        let task_accepted_connections = Arc::clone(&accepted_connections);
        let task_closed_connections = Arc::clone(&closed_connections);
        let task_connection_abort_handles = Arc::clone(&connection_abort_handles);
        let accept_task = tokio::spawn(async move {
            let mut server = server;
            loop {
                tokio::select! {
                    _ = task_shutdown.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok((mut stream, _)) => {
                            task_accepted_connections.fetch_add(1, Ordering::Relaxed);
                            let config = Arc::clone(&config);
                            let handler = server.new_client(None);
                            let closed_connections = Arc::clone(&task_closed_connections);
                            let connection_task = tokio::spawn(async move {
                                let _closed = FixtureConnectionClosed(closed_connections);
                                let (server_stream, mut relay) = tokio::io::duplex(64 * 1024);
                                let server = async {
                                    if let Ok(session) = server::run_stream(config, server_stream, handler).await {
                                        let _ = session.await;
                                    }
                                };
                                let _ = tokio::join!(server, tokio::io::copy_bidirectional(&mut stream, &mut relay));
                            });
                            task_connection_abort_handles
                                .lock()
                                .unwrap_or_else(|poison| poison.into_inner())
                                .push(connection_task.abort_handle());
                        }
                        Err(_) => break,
                    }
                }
            }
        });
        Ok(Self {
            address,
            fingerprint_sha256,
            exec_commands,
            terminal_input,
            accepted_connections,
            closed_connections,
            pty_requests,
            remote_forward_cancellations,
            remote_forward_request_count,
            auth_none_attempts,
            empty_password_attempts,
            connection_abort_handles,
            shutdown,
            accept_task: Some(accept_task),
        })
    }

    pub async fn hard_disconnect_accepted_connections(&self) -> AppResult<()> {
        let accepted = self.accepted_connections.load(Ordering::Relaxed);
        if accepted == 0 {
            return Err(AppError::conflict(
                "SSH TCP",
            ));
        }
        let handles = self
            .connection_abort_handles
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        for handle in handles {
            handle.abort();
        }
        tokio::time::timeout(Duration::from_secs(2), async {
            while self.closed_connections.load(Ordering::Relaxed) < accepted {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .map_err(|_| AppError::timeout("Test SSH TCP"))?;
        Ok(())
    }

    pub async fn shutdown(mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.accept_task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(2), task).await;
        }
    }
}

struct FixtureConnectionClosed(Arc<AtomicUsize>);

impl Drop for FixtureConnectionClosed {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

impl Drop for SshServerFixture {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

struct FixtureServer {
    options: Arc<SshServerOptions>,
    exec_commands: Arc<StdMutex<Vec<Vec<u8>>>>,
    terminal_input: Arc<StdMutex<Vec<Vec<u8>>>>,
    pty_requests: Arc<AtomicUsize>,
    remote_forward_cancellations: Arc<StdMutex<Vec<(String, u32)>>>,
    remote_forward_request_count: Arc<AtomicUsize>,
    auth_none_attempts: Arc<AtomicUsize>,
    empty_password_attempts: Arc<AtomicUsize>,
}

impl server::Server for FixtureServer {
    type Handler = FixtureHandler;

    fn new_client(&mut self, _peer_addr: Option<SocketAddr>) -> Self::Handler {
        FixtureHandler {
            options: Arc::clone(&self.options),
            exec_commands: Arc::clone(&self.exec_commands),
            terminal_input: Arc::clone(&self.terminal_input),
            pty_requests: Arc::clone(&self.pty_requests),

            remote_forward_cancellations: Arc::clone(&self.remote_forward_cancellations),
            remote_forward_request_count: Arc::clone(&self.remote_forward_request_count),
            auth_none_attempts: Arc::clone(&self.auth_none_attempts),
            empty_password_attempts: Arc::clone(&self.empty_password_attempts),
        }
    }
}

struct FixtureHandler {
    options: Arc<SshServerOptions>,
    exec_commands: Arc<StdMutex<Vec<Vec<u8>>>>,
    terminal_input: Arc<StdMutex<Vec<Vec<u8>>>>,
    pty_requests: Arc<AtomicUsize>,
    remote_forward_cancellations: Arc<StdMutex<Vec<(String, u32)>>>,
    remote_forward_request_count: Arc<AtomicUsize>,
    auth_none_attempts: Arc<AtomicUsize>,
    empty_password_attempts: Arc<AtomicUsize>,
}

impl server::Handler for FixtureHandler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if password.is_empty() {
            self.empty_password_attempts.fetch_add(1, Ordering::Relaxed);
        }
        if !self.options.auth_delay.is_zero() {
            tokio::time::sleep(self.options.auth_delay).await;
        }
        if password.is_empty() && self.options.empty_password_partial_success {
            return Ok(Auth::Reject {
                proceed_with_methods: Some(russh::MethodSet::from(
                    &[russh::MethodKind::Password][..],
                )),
                partial_success: true,
            });
        }
        let accepts_test = self.options.accept_password && password == "test-password";
        let accepts_empty = self.options.accept_empty_password && password.is_empty();
        Ok(if user == "dustterm" && (accepts_test || accepts_empty) {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_none(&mut self, user: &str) -> Result<Auth, Self::Error> {
        self.auth_none_attempts.fetch_add(1, Ordering::Relaxed);
        if !self.options.auth_delay.is_zero() {
            tokio::time::sleep(self.options.auth_delay).await;
        }
        if user != "dustterm" {
            return Ok(Auth::reject());
        }
        if self.options.accept_none {
            return Ok(Auth::Accept);
        }
        let proceed_with_methods = self
            .options
            .none_rejection_methods
            .as_ref()
            .map(|methods| russh::MethodSet::from(methods.as_slice()));
        if self.options.none_partial_success {
            return Ok(Auth::Reject {
                proceed_with_methods,
                partial_success: true,
            });
        }
        if proceed_with_methods
            .as_ref()
            .is_some_and(|methods| methods.contains(&russh::MethodKind::Password))
            && let Some(cancel) = self.options.cancel_after_none_password_offer.as_ref()
        {
            cancel.cancel();
        }
        Ok(match proceed_with_methods {
            Some(methods) => Auth::Reject {
                proceed_with_methods: Some(methods),
                partial_success: false,
            },
            None => Auth::reject(),
        })
    }

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _public_key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        if !self.options.auth_delay.is_zero() {
            tokio::time::sleep(self.options.auth_delay).await;
        }
        Ok(if self.options.accept_public_key {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn tcpip_forward(
        &mut self,
        _address: &str,
        port: &mut u32,
        _session: &mut server::Session,
    ) -> Result<bool, Self::Error> {
        let request_number = self
            .remote_forward_request_count
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        if request_number == 1 && !self.options.remote_forward_first_request_delay.is_zero() {
            tokio::time::sleep(self.options.remote_forward_first_request_delay).await;
        }
        if !self.options.accept_remote_forward {
            return Ok(false);
        }
        if *port == 0 {
            *port = self
                .options
                .remote_forward_assigned_port
                .saturating_add(u32::try_from(request_number.saturating_sub(1)).unwrap_or(0));
        }
        Ok(true)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        address: &str,
        port: u32,
        _session: &mut server::Session,
    ) -> Result<bool, Self::Error> {
        self.remote_forward_cancellations
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push((address.to_owned(), port));
        Ok(true)
    }

    async fn channel_open_session(
        &mut self,
        _channel: russh::Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        channel: russh::Channel<server::Msg>,
        host_to_connect: &str,
        port_to_connect: u32,
        _originator_address: &str,
        _originator_port: u32,
        reply: server::ChannelOpenHandle,
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if !self.options.allow_direct_tcpip
            || !matches!(host_to_connect, "127.0.0.1" | "localhost" | "::1")
        {
            drop(reply);
            return Ok(());
        }
        let Ok(port) = u16::try_from(port_to_connect) else {
            drop(reply);
            return Ok(());
        };
        let Ok(mut target) = tokio::net::TcpStream::connect((host_to_connect, port)).await else {
            drop(reply);
            return Ok(());
        };
        reply.accept().await;
        tokio::spawn(async move {
            let mut channel = channel.into_stream();
            let _ = tokio::io::copy_bidirectional(&mut channel, &mut target).await;
        });
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: russh::ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.pty_requests.fetch_add(1, Ordering::Relaxed);
        if !self.options.pty_request_delay.is_zero() {
            tokio::time::sleep(self.options.pty_request_delay).await;
        }
        if self.options.reject_pty {
            session.channel_failure(channel)?;
        } else {
            session.channel_success(channel)?;
        }
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: russh::ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if self.options.reject_shell {
            session.channel_failure(channel)?;
        } else {
            session.channel_success(channel)?;
            if self.options.close_shell_without_exit_status {
                session.close(channel)?;
            } else if self.options.send_shell_exit_signal {
                session.exit_signal_request(channel, russh::Sig::TERM, false, "", "")?;
                session.eof(channel)?;
                session.close(channel)?;
            }
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: russh::ChannelId,
        command: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.exec_commands
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(command.to_vec());
        if self.options.reject_exec {
            session.channel_failure(channel)?;
            return Ok(());
        }
        session.channel_success(channel)?;
        if is_interactive_shell_startup(command) {
            return Ok(());
        }
        if let Some(marker) = shell_probe_marker(command, self.options.shell_probe_kind) {
            if !self.options.shell_probe_delay.is_zero() {
                tokio::time::sleep(self.options.shell_probe_delay).await;
            }
            if !self.options.shell_probe_stderr_prefix.is_empty() {
                session.extended_data(
                    channel,
                    1,
                    self.options.shell_probe_stderr_prefix.clone(),
                )?;
            }
            let mut response = self.options.shell_probe_stdout_prefix.clone();
            response.extend_from_slice(&marker);
            response.push(b'\n');
            session.data(channel, response)?;
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            if !self.options.shell_probe_omit_close {
                session.close(channel)?;
            }
            return Ok(());
        }
        if self.options.exec_burst_chunks == 0 {
            session.data(channel, b"fixture-stdout".to_vec())?;
        } else {
            for _ in 0..self.options.exec_burst_chunks {
                session.data(channel, b"x".to_vec())?;
            }
        }
        session.extended_data(channel, 1, b"fixture-stderr".to_vec())?;
        session.exit_status_request(channel, 7)?;
        session.eof(channel)?;
        session.close(channel)?;
        Ok(())
    }

    async fn data(
        &mut self,
        _channel: russh::ChannelId,
        data: &[u8],
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        self.terminal_input
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(data.to_vec());
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: russh::ChannelId,
        name: &str,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp" && self.options.accept_sftp_subsystem {
            if !self.options.sftp_setup_stderr.is_empty() {
                session.extended_data(channel, 1, self.options.sftp_setup_stderr.clone())?;
            }
            if !self.options.sftp_setup_stdout.is_empty() {
                session.data(channel, self.options.sftp_setup_stdout.clone())?;
            }
            session.channel_success(channel)?;
        } else {
            session.channel_failure(channel)?;
        }
        Ok(())
    }
}

fn is_interactive_shell_startup(command: &[u8]) -> bool {
    let signatures: [&[u8]; 4] = [
        b"bash --posix --login -i",
        b"zsh -l -i",
        b"fish --login --interactive --init-command",
        b"$__dustterm_args = @('-NoLogo', '-NoExit', '-Command', $__dustterm_child_command)",
    ];
    signatures.iter().any(|signature| {
        command
            .windows(signature.len())
            .any(|window| window == *signature)
    })
}

fn shell_probe_marker(command: &[u8], kind: RemoteShellKind) -> Option<Vec<u8>> {
    let prefix: &[u8] = match kind {
        RemoteShellKind::Bash => b"DUSTTERM_BASH_",
        RemoteShellKind::Zsh => b"DUSTTERM_ZSH_",
        RemoteShellKind::Fish => b"DUSTTERM_FISH_",
        RemoteShellKind::PowerShell => b"DUSTTERM_POWERSHELL_",
        RemoteShellKind::Other => b"DUSTTERM_POSIX_",
        RemoteShellKind::Unknown => return None,
    };
    let start = command
        .windows(prefix.len())
        .position(|window| window == prefix)?;
    let suffix = &command[start..];
    let length = suffix
        .iter()
        .take_while(|byte| byte.is_ascii_alphanumeric() || **byte == b'_')
        .count();
    Some(suffix[..length].to_vec())
}

pub struct StaticHostRepository {
    profile: HostConnectionProfile,
}

impl StaticHostRepository {
    pub fn new(profile: HostConnectionProfile) -> Self {
        Self { profile }
    }
}

#[async_trait]
impl HostConnectionRepository for StaticHostRepository {
    async fn load(&self, host_id: &HostId) -> AppResult<HostConnectionProfile> {
        if &self.profile.host_id == host_id {
            Ok(self.profile.clone())
        } else {
            Err(AppError::not_found("Test text"))
        }
    }
}

enum TestSecret {
    Password(String),
    PrivateKey(Vec<u8>),
}

#[derive(Default)]
pub struct TestCredentialResolver {
    secrets: StdMutex<HashMap<String, TestSecret>>,
    pub resolve_count: AtomicUsize,
}

impl TestCredentialResolver {
    pub fn insert_password(&self, reference: &str, password: &str) {
        self.secrets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(
                reference.to_owned(),
                TestSecret::Password(password.to_owned()),
            );
    }

    pub fn insert_private_key(&self, reference: &str, key: &[u8]) {
        self.secrets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(reference.to_owned(), TestSecret::PrivateKey(key.to_vec()));
    }
}

#[async_trait]
impl CredentialResolver for TestCredentialResolver {
    async fn resolve(
        &self,
        reference: &dustterm_domain::connections::CredentialRef,
        cancel: &CancellationToken,
    ) -> AppResult<ResolvedCredential> {
        self.resolve_count.fetch_add(1, Ordering::Relaxed);
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Test text 2"));
        }
        let secrets = self
            .secrets
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match secrets.get(reference.as_str()) {
            Some(TestSecret::Password(value)) => {
                Ok(ResolvedCredential::Password(Zeroizing::new(value.clone())))
            }
            Some(TestSecret::PrivateKey(value)) => Ok(ResolvedCredential::PrivateKey(
                Zeroizing::new(value.clone()),
            )),
            None => Err(AppError::not_found("Test text 3")),
        }
    }
}

#[derive(Default)]
pub struct TestKnownHostsRepository {
    entries: StdMutex<HashMap<String, (String, String)>>,
}

impl TestKnownHostsRepository {
    pub fn trust_fingerprint(&self, endpoint: &HostEndpoint, algorithm: &str, fingerprint: &str) {
        self.entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(
                endpoint_key(endpoint),
                (algorithm.to_owned(), fingerprint.to_owned()),
            );
    }
}

#[async_trait]
impl KnownHostsRepository for TestKnownHostsRepository {
    async fn inspect(
        &self,
        endpoint: &HostEndpoint,
        identity: &HostKeyIdentity,
    ) -> AppResult<HostKeyStatus> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Ok(match entries.get(&endpoint_key(endpoint)) {
            Some((_, current)) if current == &identity.fingerprint_sha256 => HostKeyStatus::Known,
            Some((_, previous)) => HostKeyStatus::Changed {
                previous_fingerprint_sha256: previous.clone(),
            },
            None => HostKeyStatus::Unknown,
        })
    }

    async fn record(&self, endpoint: &HostEndpoint, identity: &HostKeyIdentity) -> AppResult<()> {
        self.trust_fingerprint(endpoint, &identity.algorithm, &identity.fingerprint_sha256);
        Ok(())
    }

    /// First contact stores the key; the store itself refuses to replace another one.
    async fn record_unknown(
        &self,
        endpoint: &HostEndpoint,
        identity: &HostKeyIdentity,
    ) -> AppResult<()> {
        match self.inspect(endpoint, identity).await? {
            HostKeyStatus::Changed { .. } => Err(AppError::conflict("test key differs")),
            _ => self.record(endpoint, identity).await,
        }
    }
}

pub fn connection_service(
    profile: HostConnectionProfile,
    credentials: Arc<dyn CredentialResolver>,
    known_hosts: Arc<dyn KnownHostsRepository>,
) -> Arc<dustterm_infrastructure::connections::RusshRemoteConnectionService> {
    Arc::new(
        dustterm_infrastructure::connections::RusshRemoteConnectionService::new(
            dustterm_infrastructure::connections::RusshRemoteConnectionDependencies {
                hosts: Arc::new(StaticHostRepository::new(profile)),
                credentials,
                known_hosts,
            },
        ),
    )
}

pub fn test_client_private_key() -> Vec<u8> {
    TEST_SERVER_KEY.as_bytes().to_vec()
}

fn endpoint_key(endpoint: &HostEndpoint) -> String {
    format!("{}:{}:{}", endpoint.host, endpoint.port, endpoint.username)
}
