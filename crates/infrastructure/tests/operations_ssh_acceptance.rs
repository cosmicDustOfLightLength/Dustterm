
mod support;

use std::{
    error::Error,
    fmt::Write as _,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use dustterm_application::{
    connections::{CredentialResolver, RemoteConnectionService},
    operations::{
        CommandExecutionLimits, CommandExecutionResult, CommandExecutionTarget, CommandInvocation,
        ContainerStageCleanupCapability, ContainerStageCleanupRequest, OperationsCommandExecutor,
        OperationsCommandStream, OperationsService, ServerInfoQuery, ServerInfoTier,
        TmuxCreateRequest,
    },
    preferences::ProfileRepository,
    sessions::{SessionService, SessionTransportFactory},
};
use dustterm_domain::{
    connections::{
        CredentialRef, HostConnectionProfile, HostEndpoint, RemoteProtocol, RemoteShellDialect,
        SshAuthentication,
    },
    identity::HostId,
    operations::{
        ForwardEndpoint, ForwardKind, ForwardState, PortForwardConfig, ProxyApplyScope,
        ProxyProtocol, RemoteAccessScope, ServerInfoTarget, TmuxTarget,
    },
    sessions::{SessionOwner, TerminalSize},
};
use dustterm_infrastructure::{
    configuration::ConfigurationStore,
    connections::KnownHostsStore,
    local_pty::LocalPtySessionTransportFactory,
    operations::{
        SshPortForwardRuntime, StructuredOperationsCommandExecutor, SystemServerInfoCollector,
    },
    sessions::{SessionManager, SessionRuntimeConfig},
    storage::StorageCoordinator,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    runtime::Handle,
    time::{Instant, sleep},
};
use tokio_socks::tcp::socks5::Socks5Stream;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use support::ssh_harness::{TestCredentialResolver, connection_service};

const SSH_FIXTURE_TARGET: &str = "127.0.0.1:22661";
const SSH_FIXTURE_KEY_REFERENCE: &str = "acceptance:operations-ssh-key";
const MAX_REMOTE_OUTPUT_BYTES: usize = 16 * 1024;
const OPERATIONS_COMMAND_TIMEOUT: Duration = Duration::from_secs(12);

struct OpenSshFixtureConfig {
    target: SocketAddr,
    username: String,
    private_key_file: PathBuf,
    known_hosts_file: PathBuf,
}

impl OpenSshFixtureConfig {
    fn from_environment() -> Result<Self, Box<dyn Error>> {
        let target: SocketAddr = std::env::var("DUSTTERM_ACCEPT_SSH_TARGET")?.parse()?;
        let username = std::env::var("DUSTTERM_ACCEPT_SSH_USERNAME")?;
        let private_key_file = required_path("DUSTTERM_ACCEPT_SSH_PRIVATE_KEY_FILE")?;
        let known_hosts_file = required_path("DUSTTERM_ACCEPT_SSH_KNOWN_HOSTS_FILE")?;
        let expected: SocketAddr = SSH_FIXTURE_TARGET.parse()?;
        if target != expected || !target.ip().is_loopback() {
            return Err(io_error(
                "operations acceptance requires the task-private loopback SSH fixture",
            )
            .into());
        }
        if username.trim().is_empty() {
            return Err(io_error("the isolated SSH fixture username is empty").into());
        }
        Ok(Self {
            target,
            username,
            private_key_file,
            known_hosts_file,
        })
    }

    fn endpoint(&self) -> HostEndpoint {
        HostEndpoint {
            host: self.target.ip().to_string(),
            port: self.target.port(),
            username: self.username.clone(),
        }
    }
}

fn required_path(name: &str) -> Result<PathBuf, Box<dyn Error>> {
    std::env::var_os(name).map(PathBuf::from).ok_or_else(|| {
        io_error(&format!(
            "required isolated SSH fixture path {name} is missing"
        ))
        .into()
    })
}

fn io_error(message: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, message.to_owned())
}

struct OperationsFixture {
    operations: OperationsService,
    commands: Arc<StructuredOperationsCommandExecutor>,
    tmux_observer: Arc<TmuxCommandObserver>,
    sessions: Arc<SessionManager>,
    host_id: HostId,
    _known_hosts_root: tempfile::TempDir,
    _configuration_root: tempfile::TempDir,
}

impl OperationsFixture {
    fn new(config: &OpenSshFixtureConfig) -> Result<Self, Box<dyn Error>> {
        let private_key = Zeroizing::new(std::fs::read(&config.private_key_file)?);
        if private_key.is_empty() {
            return Err(io_error("the isolated SSH fixture private key is empty").into());
        }
        let resolver = Arc::new(TestCredentialResolver::default());
        resolver.insert_private_key(SSH_FIXTURE_KEY_REFERENCE, &private_key);
        let credentials: Arc<dyn CredentialResolver> = resolver;

        let known_hosts_root = tempfile::tempdir()?;
        std::fs::copy(
            &config.known_hosts_file,
            known_hosts_root.path().join("known_hosts"),
        )?;
        let known_hosts = Arc::new(KnownHostsStore::new(
            StorageCoordinator::new(known_hosts_root.path()),
            false,
        ));

        let reference = CredentialRef::new(SSH_FIXTURE_KEY_REFERENCE)?;
        let authentication = SshAuthentication::PrivateKey {
            path: None,
            secret: Some(reference),
            passphrase: None,
        };
        let profile = HostConnectionProfile {
            host_id: HostId::new(),
            protocol: RemoteProtocol::Ssh,
            endpoint: config.endpoint(),
            authentication: Some(authentication),
            shell_dialect: RemoteShellDialect::Posix,
            connect_timeout_ms: 20_000,
            keepalive_interval_ms: None,
            forward_agent: false,
            host_key_policy: Default::default(),
        };
        let host_id = profile.host_id.clone();
        let remote = connection_service(profile, credentials, known_hosts);
        let remote: Arc<dyn RemoteConnectionService> = remote;

        let commands = Arc::new(StructuredOperationsCommandExecutor::new(Arc::clone(
            &remote,
        )));
        let tmux_observer = Arc::new(TmuxCommandObserver::new(host_id.clone()));
        let command_port: Arc<dyn OperationsCommandExecutor> = Arc::new(TmuxObservingExecutor {
            inner: commands.clone(),
            observer: tmux_observer.clone(),
        });
        let local_transport: Arc<dyn SessionTransportFactory> =
            Arc::new(LocalPtySessionTransportFactory::new());
        let sessions = Arc::new(SessionManager::new(
            local_transport,
            Handle::current(),
            SessionRuntimeConfig::default(),
        ));
        let session_port: Arc<dyn SessionService> = sessions.clone();
        let configuration_root = tempfile::tempdir()?;
        let configuration = ConfigurationStore::initialize(configuration_root.path())?;
        let profiles: Arc<dyn ProfileRepository> = Arc::new(configuration);
        let collector = Arc::new(SystemServerInfoCollector::new(
            command_port.clone(),
            Arc::clone(&remote),
        ));
        let runtime = Arc::new(SshPortForwardRuntime::new(remote.clone()));
        let operations = OperationsService::new(
            command_port,
            session_port,
            remote,
            profiles,
            collector,
            runtime,
        );

        Ok(Self {
            operations,
            commands,
            tmux_observer,
            sessions,
            host_id,
            _known_hosts_root: known_hosts_root,
            _configuration_root: configuration_root,
        })
    }
}

struct TmuxCommandObserver {
    host_id: HostId,
    socket_name: Mutex<Option<String>>,
    format_argument: Mutex<Option<String>>,
}

impl TmuxCommandObserver {
    fn new(host_id: HostId) -> Self {
        Self {
            host_id,
            socket_name: Mutex::new(None),
            format_argument: Mutex::new(None),
        }
    }

    fn bind_socket(&self, target: &TmuxTarget) -> Result<(), Box<dyn Error>> {
        if target.host_id.as_ref() != Some(&self.host_id) {
            return Err(
                io_error("tmux observer target does not match the isolated SSH host").into(),
            );
        }
        let socket = target
            .socket_name
            .as_ref()
            .ok_or_else(|| io_error("tmux observer requires the isolated -L socket"))?;
        let mut current = self
            .socket_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.is_some() {
            return Err(io_error("tmux observer socket was already bound").into());
        }
        *current = Some(socket.clone());
        Ok(())
    }

    fn matches(&self, target: &CommandExecutionTarget, invocation: &CommandInvocation) -> bool {
        let CommandExecutionTarget::Host(host_id) = target else {
            return false;
        };
        if host_id != &self.host_id || invocation.program != "tmux" {
            return false;
        }
        let socket = self
            .socket_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(socket) = socket.as_ref() else {
            return false;
        };
        invocation
            .arguments
            .windows(2)
            .any(|arguments| arguments[0] == "-L" && arguments[1] == *socket)
    }

    fn capture_format_argument(&self, invocation: &CommandInvocation) -> Option<String> {
        let format = invocation
            .arguments
            .windows(2)
            .find(|arguments| arguments[0] == "-F")
            .map(|arguments| arguments[1].clone());
        if let Some(format) = &format {
            *self
                .format_argument
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(format.clone());
            eprintln!(
                "OPERATIONS_TMUX_FORMAT_ARGV bytes={} unit_separators={} hex={}",
                format.len(),
                format.bytes().filter(|byte| *byte == 0x1f).count(),
                bytes_hex(format.as_bytes()),
            );
        }
        format
    }

    fn captured_format_argument(&self) -> Option<String> {
        self.format_argument
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn authorizes_cleanup_target(&self, target: &TmuxTarget) -> bool {
        if target.host_id.as_ref() != Some(&self.host_id)
            || target.socket_path.is_some()
            || target.profile_id.is_some()
            || target.tmux_path.as_deref() != Some("tmux")
        {
            return false;
        }
        let socket = self
            .socket_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        socket.as_ref() == target.socket_name.as_ref()
    }

    fn record(&self, result: &dustterm_application::AppResult<CommandExecutionResult>) {
        const HEX_PREFIX_BYTES: usize = 96;
        match result {
            Ok(result) => {
                let field_counts = result
                    .stdout
                    .split(|byte| *byte == b'\n')
                    .filter(|line| !line.is_empty())
                    .map(|line| 1 + line.iter().filter(|byte| **byte == 0x1f).count())
                    .collect::<Vec<_>>();
                let mut hex = String::new();
                for byte in result.stdout.iter().take(HEX_PREFIX_BYTES) {
                    let _ = write!(&mut hex, "{byte:02x}");
                }
                let clipped = result.stdout.len() > HEX_PREFIX_BYTES;
                eprintln!(
                    "OPERATIONS_TMUX_BYTES status=exit:{:?} truncated={} stdout_len={} unit_separators={} line_feeds={} fields_per_line={field_counts:?} hex_prefix={hex} hex_clipped={clipped}",
                    result.exit_code,
                    result.truncated,
                    result.stdout.len(),
                    result.stdout.iter().filter(|byte| **byte == 0x1f).count(),
                    result.stdout.iter().filter(|byte| **byte == b'\n').count(),
                );
            }
            Err(_) => eprintln!(
                "OPERATIONS_TMUX_BYTES status=execution_error stdout_len=0 unit_separators=0 line_feeds=0 fields_per_line=[] hex_prefix= hex_clipped=false"
            ),
        }
    }
}

struct TmuxObservingExecutor {
    inner: Arc<StructuredOperationsCommandExecutor>,
    observer: Arc<TmuxCommandObserver>,
}

#[async_trait::async_trait]
impl OperationsCommandExecutor for TmuxObservingExecutor {
    async fn execute(
        &self,
        target: CommandExecutionTarget,
        invocation: CommandInvocation,
        limits: CommandExecutionLimits,
        cancel: CancellationToken,
    ) -> dustterm_application::AppResult<CommandExecutionResult> {
        let observe = self.observer.matches(&target, &invocation);
        if observe {
            self.observer.capture_format_argument(&invocation);
        }
        let result = self.inner.execute(target, invocation, limits, cancel).await;
        if observe {
            self.observer.record(&result);
        }
        result
    }

    async fn execute_with_input(
        &self,
        target: CommandExecutionTarget,
        invocation: CommandInvocation,
        input: Vec<u8>,
        limits: CommandExecutionLimits,
        cancel: CancellationToken,
    ) -> dustterm_application::AppResult<CommandExecutionResult> {
        let observe = self.observer.matches(&target, &invocation);
        let result = self
            .inner
            .execute_with_input(target, invocation, input, limits, cancel)
            .await;
        if observe {
            self.observer.record(&result);
        }
        result
    }

    async fn execute_stream(
        &self,
        target: CommandExecutionTarget,
        invocation: CommandInvocation,
        limits: CommandExecutionLimits,
        cancel: CancellationToken,
    ) -> dustterm_application::AppResult<OperationsCommandStream> {
        self.inner
            .execute_stream(target, invocation, limits, cancel)
            .await
    }

    fn reserve_container_stage_cleanup(
        &self,
        request: ContainerStageCleanupRequest,
    ) -> dustterm_application::AppResult<Arc<dyn ContainerStageCleanupCapability>> {
        self.inner.reserve_container_stage_cleanup(request)
    }

    fn begin_shutdown(&self, deadline: Instant) {
        self.inner.begin_shutdown(deadline);
    }

    async fn shutdown_until(&self, deadline: Instant) -> dustterm_application::AppResult<()> {
        self.inner.shutdown_until(deadline).await
    }
}

struct TmuxCleanupTarget {
    target: TmuxTarget,
    expected_names: Vec<String>,
    session_id: Option<String>,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the task-private OpenSSH fixture; see this file's environment contract"]
async fn operations_server_info_forwarding_and_tmux_lifecycle() -> Result<(), Box<dyn Error>> {
    let config = OpenSshFixtureConfig::from_environment()?;
    let fixture = OperationsFixture::new(&config)?;
    let mut tmux_cleanup_target: Option<TmuxCleanupTarget> = None;
    let exercise = exercise_operations(&fixture, &config, &mut tmux_cleanup_target).await;

    let deadline = Instant::now() + Duration::from_secs(30);
    let session_cleanup = fixture.sessions.close_all_until(deadline).await;
    let tmux_cleanup = cleanup_tmux(&fixture, tmux_cleanup_target).await;
    let operations_cleanup = fixture.operations.shutdown_until(deadline).await;

    finish_acceptance(
        exercise,
        vec![
            ("sessions", session_cleanup.map_err(box_error)),
            ("tmux", tmux_cleanup),
            ("operations", operations_cleanup.map_err(box_error)),
        ],
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the task-private OpenSSH fixture and an external stop/signal step"]
async fn operations_forwarding_reports_fixture_disconnect_and_releases_listener()
-> Result<(), Box<dyn Error>> {
    let config = OpenSshFixtureConfig::from_environment()?;
    let fixture = OperationsFixture::new(&config)?;
    let marker_directory = tempfile::tempdir()?;
    let mut forward_id = None;
    let exercise = verify_external_ssh_disconnect(
        &fixture,
        &config.target,
        marker_directory.path(),
        &mut forward_id,
    )
    .await;

    let deadline = Instant::now() + Duration::from_secs(30);
    let session_cleanup = fixture.sessions.close_all_until(deadline).await;
    let forward_cleanup = match forward_id.as_deref() {
        Some(id) if fixture.operations.port_forwards.get(id).await.is_some() => fixture
            .operations
            .port_forwards
            .stop(id)
            .await
            .map_err(box_error),
        _ => {
            eprintln!("OPERATIONS_ACCEPTANCE_CLEANUP_END=forward outcome=skipped");
            Ok(())
        }
    };
    let operations_cleanup = fixture.operations.shutdown_until(deadline).await;

    finish_acceptance(
        exercise,
        vec![
            ("sessions", session_cleanup.map_err(box_error)),
            ("forward", forward_cleanup),
            ("operations", operations_cleanup.map_err(box_error)),
        ],
    )
}

async fn verify_external_ssh_disconnect(
    fixture: &OperationsFixture,
    target: &SocketAddr,
    marker_directory: &std::path::Path,
    forward_id: &mut Option<String>,
) -> Result<(), Box<dyn Error>> {
    let bind = available_local_endpoint().await?;
    let snapshot = fixture
        .operations
        .port_forwards
        .start(
            forward_config(
                &fixture.host_id,
                &unique_name("fault-forward"),
                ForwardKind::Local,
                bind,
                Some(loopback_target(target.port())),
                None,
            ),
            CancellationToken::new(),
        )
        .await?;
    *forward_id = Some(snapshot.forward.id.clone());
    let address = socket_address(&snapshot.actual_bind)?;
    let mut client = TcpStream::connect(address).await?;
    verify_ssh_banner(&mut client).await?;

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    tokio::fs::write(marker_directory.join("ready.txt"), &run_id).await?;
    println!(
        "OPERATIONS_SSH_FAULT_READY={} RUN_ID={run_id} FORWARD_ID={}",
        marker_directory.display(),
        snapshot.forward.id
    );
    wait_for_external_fault_signal(marker_directory, &run_id).await?;

    let failed_before = Instant::now() + Duration::from_secs(25);
    loop {
        let current = fixture
            .operations
            .port_forwards
            .get(&snapshot.forward.id)
            .await
            .ok_or_else(|| io_error("forward disappeared before failure could be observed"))?;
        if current.forward.state == ForwardState::Failed {
            if current.failure_code.is_none() {
                return Err(io_error("failed forward did not preserve an error code").into());
            }
            break;
        }
        if Instant::now() >= failed_before {
            return Err(
                io_error("SSH disconnect did not transition active forward to Failed").into(),
            );
        }
        sleep(Duration::from_millis(100)).await;
    }

    verify_stream_closed(&mut client).await?;
    wait_local_port_released(address, Instant::now() + Duration::from_secs(8)).await?;
    Ok(())
}

async fn wait_for_external_fault_signal(
    directory: &std::path::Path,
    run_id: &str,
) -> Result<(), Box<dyn Error>> {
    let signal_path = directory.join("signal.txt");
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        match tokio::fs::read_to_string(&signal_path).await {
            Ok(signal) if signal.trim() == format!("stopped:{run_id}") => return Ok(()),
            Ok(_) => {
                return Err(io_error("external SSH fault signal did not match this run").into());
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if Instant::now() >= deadline {
            return Err(
                io_error("timed out waiting for the external SSH fixture stop signal").into(),
            );
        }
        sleep(Duration::from_millis(100)).await;
    }
}

async fn exercise_operations(
    fixture: &OperationsFixture,
    config: &OpenSshFixtureConfig,
    tmux_cleanup_target: &mut Option<TmuxCleanupTarget>,
) -> Result<(), Box<dyn Error>> {
    run_acceptance_stage(
        "python_preflight",
        ensure_remote_python(&fixture.commands, &fixture.host_id),
    )
    .await?;
    let tmux_target = tmux_target(&fixture.host_id, &unique_name("socket"));
    fixture.tmux_observer.bind_socket(&tmux_target)?;
    run_acceptance_stage("tmux_probe", async {
        let capability = fixture
            .operations
            .tmux
            .probe(tmux_target.clone(), CancellationToken::new())
            .await?;
        if !capability.available {
            return Err(io_error(
                "the isolated SSH fixture requires tmux; probe reported unavailable",
            )
            .into());
        }
        Ok(capability)
    })
    .await?;

    run_acceptance_stage(
        "server_info_snapshot",
        verify_server_info(&fixture.operations, &fixture.commands, &fixture.host_id),
    )
    .await?;
    run_acceptance_stage(
        "forward_local",
        verify_local_forward(fixture, &config.target),
    )
    .await?;
    run_acceptance_stage(
        "forward_dynamic",
        verify_local_dynamic_forward(fixture, &config.target),
    )
    .await?;
    run_acceptance_stage(
        "forward_remote",
        verify_remote_forward(fixture, &config.target),
    )
    .await?;
    run_acceptance_stage(
        "forward_remote_dynamic",
        verify_remote_dynamic_forward(fixture),
    )
    .await?;
    run_acceptance_stage(
        "tmux_lifecycle",
        verify_tmux_lifecycle(fixture, tmux_target, tmux_cleanup_target),
    )
    .await?;
    Ok(())
}

async fn run_acceptance_stage<T, StageFuture>(
    name: &'static str,
    stage: StageFuture,
) -> Result<T, Box<dyn Error>>
where
    StageFuture: std::future::Future<Output = Result<T, Box<dyn Error>>>,
{
    eprintln!("OPERATIONS_ACCEPTANCE_STAGE_BEGIN={name}");
    match stage.await {
        Ok(value) => {
            eprintln!("OPERATIONS_ACCEPTANCE_STAGE_END={name} outcome=ok");
            Ok(value)
        }
        Err(error) => {
            eprintln!("OPERATIONS_ACCEPTANCE_STAGE_END={name} outcome=error");
            Err(error)
        }
    }
}

type AcceptanceCleanup = (&'static str, Result<(), Box<dyn Error>>);

fn finish_acceptance(
    exercise: Result<(), Box<dyn Error>>,
    cleanups: Vec<AcceptanceCleanup>,
) -> Result<(), Box<dyn Error>> {
    let primary = exercise.err();
    eprintln!(
        "OPERATIONS_ACCEPTANCE_EXERCISE_END=outcome={}",
        if primary.is_some() { "error" } else { "ok" }
    );
    let mut cleanup_errors = Vec::new();
    for (name, result) in cleanups {
        match result {
            Ok(()) => eprintln!("OPERATIONS_ACCEPTANCE_CLEANUP_END={name} outcome=ok"),
            Err(error) => {
                eprintln!("OPERATIONS_ACCEPTANCE_CLEANUP_END={name} outcome=error");
                cleanup_errors.push((name, error.to_string()));
            }
        }
    }
    if primary.is_none() && cleanup_errors.is_empty() {
        return Ok(());
    }
    Err(Box::new(AcceptanceFailure {
        primary,
        cleanup_errors,
    }))
}

fn box_error(error: impl Error + 'static) -> Box<dyn Error> {
    Box::new(error)
}

#[derive(Debug)]
struct AcceptanceFailure {
    primary: Option<Box<dyn Error>>,
    cleanup_errors: Vec<(&'static str, String)>,
}

impl std::fmt::Display for AcceptanceFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(primary) = &self.primary {
            write!(formatter, "exercise failed: {primary}")?;
        }
        for (name, error) in &self.cleanup_errors {
            if self.primary.is_some()
                || *name != self.cleanup_errors.first().map_or("", |item| item.0)
            {
                write!(formatter, "; ")?;
            }
            write!(formatter, "cleanup {name} failed: {error}")?;
        }
        Ok(())
    }
}

impl Error for AcceptanceFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.primary.as_deref()
    }
}

async fn verify_server_info(
    operations: &OperationsService,
    commands: &StructuredOperationsCommandExecutor,
    host_id: &HostId,
) -> Result<(), Box<dyn Error>> {
    let snapshot = operations
        .server_info
        .snapshot(
            ServerInfoQuery {
                target: ServerInfoTarget::Ssh {
                    host_id: host_id.clone(),
                },
                tier: ServerInfoTier::Full,
            },
            CancellationToken::new(),
        )
        .await?;
    if snapshot.hostname.as_deref().is_none_or(str::is_empty)
        || snapshot
            .operating_system
            .as_deref()
            .is_none_or(str::is_empty)
        || snapshot.memory.total_bytes.is_none_or(|total| total == 0)
    {
        return Err(
            io_error("read-only server-info snapshot omitted Linux identity or memory").into(),
        );
    }

    let architecture = run_remote(commands, host_id, "uname", vec!["-m".to_owned()]).await?;
    ensure_remote_success(&architecture, "Linux architecture")?;
    let architecture = std::str::from_utf8(&architecture.stdout)?.trim();
    let kernel = run_remote(commands, host_id, "uname", vec!["-r".to_owned()]).await?;
    ensure_remote_success(&kernel, "Linux kernel release")?;
    let kernel = std::str::from_utf8(&kernel.stdout)?.trim();
    if snapshot.architecture.as_deref() != Some(architecture)
        || snapshot.kernel.as_deref() != Some(kernel)
    {
        return Err(io_error("server-info architecture/kernel fields differed from uname").into());
    }
    Ok(())
}

async fn ensure_remote_python(
    commands: &StructuredOperationsCommandExecutor,
    host_id: &HostId,
) -> Result<(), Box<dyn Error>> {
    let result = run_remote(
        commands,
        host_id,
        "python3",
        vec![
            "-c".to_owned(),
            "import sys; print(sys.version_info[0])".to_owned(),
        ],
    )
    .await?;
    if result.exit_code != Some(0) {
        return Err(io_error("the isolated Linux SSH fixture requires python3").into());
    }
    Ok(())
}

async fn verify_local_forward(
    fixture: &OperationsFixture,
    target: &SocketAddr,
) -> Result<(), Box<dyn Error>> {
    let bind = available_local_endpoint().await?;
    let snapshot = fixture
        .operations
        .port_forwards
        .start(
            forward_config(
                &fixture.host_id,
                &unique_name("local-forward"),
                ForwardKind::Local,
                bind,
                Some(loopback_target(target.port())),
                None,
            ),
            CancellationToken::new(),
        )
        .await?;
    let address = socket_address(&snapshot.actual_bind)?;
    let mut client = TcpStream::connect(address).await?;
    verify_ssh_banner(&mut client).await?;
    fixture
        .operations
        .port_forwards
        .stop(&snapshot.forward.id)
        .await?;
    verify_stream_closed(&mut client).await?;
    verify_local_port_released(address).await?;
    Ok(())
}

async fn verify_local_dynamic_forward(
    fixture: &OperationsFixture,
    target: &SocketAddr,
) -> Result<(), Box<dyn Error>> {
    let bind = available_local_endpoint().await?;
    let snapshot = fixture
        .operations
        .port_forwards
        .start(
            forward_config(
                &fixture.host_id,
                &unique_name("dynamic-forward"),
                ForwardKind::Dynamic,
                bind,
                None,
                Some(ProxyProtocol::Socks5),
            ),
            CancellationToken::new(),
        )
        .await?;
    let proxy_address = socket_address(&snapshot.actual_bind)?;
    if snapshot.proxy_url.is_none() {
        return Err(io_error("dynamic forward did not expose its actual proxy URL").into());
    }
    let stream = TcpStream::connect(proxy_address).await?;
    let destination_host = Ipv4Addr::LOCALHOST.to_string();
    let mut socks =
        Socks5Stream::connect_with_socket(stream, (destination_host.as_str(), target.port()))
            .await?;
    verify_ssh_banner(&mut socks).await?;
    fixture
        .operations
        .port_forwards
        .stop(&snapshot.forward.id)
        .await?;
    verify_stream_closed(&mut socks).await?;
    verify_local_port_released(proxy_address).await?;
    Ok(())
}

async fn verify_remote_forward(
    fixture: &OperationsFixture,
    target: &SocketAddr,
) -> Result<(), Box<dyn Error>> {
    let remote_port = remote_ephemeral_port(&fixture.commands, &fixture.host_id).await?;
    let bind = ForwardEndpoint::new("127.0.0.1", remote_port)
        .map_err(|_| io_error("SSH fixture returned an invalid remote-forward port"))?;
    let snapshot = fixture
        .operations
        .port_forwards
        .start(
            forward_config(
                &fixture.host_id,
                &unique_name("remote-forward"),
                ForwardKind::Remote,
                bind,
                Some(loopback_target(target.port())),
                None,
            ),
            CancellationToken::new(),
        )
        .await?;
    let actual = snapshot.actual_bind.clone();
    let result = run_remote(
        &fixture.commands,
        &fixture.host_id,
        "python3",
        vec![
            "-c".to_owned(),
            REMOTE_READ_BANNER.to_owned(),
            actual.host.clone(),
            actual.port.get().to_string(),
        ],
    )
    .await?;
    ensure_ssh_banner(&result.stdout)?;
    fixture
        .operations
        .port_forwards
        .stop(&snapshot.forward.id)
        .await?;
    verify_remote_port_released(&fixture.commands, &fixture.host_id, &actual).await?;
    Ok(())
}

async fn verify_remote_dynamic_forward(fixture: &OperationsFixture) -> Result<(), Box<dyn Error>> {
    let local_listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let local_port = local_listener.local_addr()?.port();
    let isolation = run_remote(
        &fixture.commands,
        &fixture.host_id,
        "python3",
        vec![
            "-c".to_owned(),
            REMOTE_ASSERT_CLIENT_FIXTURE_UNREACHABLE.to_owned(),
            local_port.to_string(),
        ],
    )
    .await?;
    ensure_remote_success(&isolation, "client fixture isolation")?;
    let snapshot = run_acceptance_stage("forward_remote_dynamic_start", async {
        let remote_port = remote_ephemeral_port(&fixture.commands, &fixture.host_id).await?;
        let bind = ForwardEndpoint::new("127.0.0.1", remote_port)
            .map_err(|_| io_error("SSH fixture returned an invalid remote-dynamic port"))?;
        fixture
            .operations
            .port_forwards
            .start(
                forward_config(
                    &fixture.host_id,
                    &unique_name("remote-dynamic"),
                    ForwardKind::RemoteDynamic,
                    bind,
                    None,
                    Some(ProxyProtocol::Socks5),
                ),
                CancellationToken::new(),
            )
            .await
            .map_err(box_error)
    })
    .await?;
    let actual = snapshot.actual_bind.clone();
    let probe_result: Result<(), Box<dyn Error>> = async {
        let result = run_acceptance_stage("forward_remote_dynamic_data", async {
            let (result, served) = tokio::join!(
                run_remote(
                    &fixture.commands,
                    &fixture.host_id,
                    "python3",
                    vec![
                        "-c".to_owned(),
                        REMOTE_SOCKS_READ_LINE.to_owned(),
                        actual.host.clone(),
                        actual.port.get().to_string(),
                        local_port.to_string(),
                    ],
                ),
                async {
                    let (mut stream, _) =
                        tokio::time::timeout(Duration::from_secs(6), local_listener.accept())
                            .await
                            .map_err(|_| io_error("client SOCKS fixture was not reached"))??;
                    stream.write_all(b"DUSTTERM_CLIENT_SOCKS_EGRESS\n").await?;
                    Ok::<(), std::io::Error>(())
                },
            );
            served?;
            let result = result?;
            ensure_remote_success(&result, "remote dynamic SOCKS data")?;
            Ok(result)
        })
        .await?;
        run_acceptance_stage("forward_remote_dynamic_client_egress", async {
            if result.stdout != b"DUSTTERM_CLIENT_SOCKS_EGRESS\n" {
                return Err(
                    io_error("remote SOCKS did not return the client fixture response").into(),
                );
            }
            Ok(())
        })
        .await
    }
    .await;
    let stopped = run_acceptance_stage("forward_remote_dynamic_stop", async {
        fixture
            .operations
            .port_forwards
            .stop(&snapshot.forward.id)
            .await
            .map_err(box_error)
    })
    .await;
    let released = run_acceptance_stage("forward_remote_dynamic_release", async {
        verify_remote_port_released(&fixture.commands, &fixture.host_id, &actual).await
    })
    .await;
    let primary = probe_result.err();
    let mut cleanup_errors = Vec::new();
    if let Err(error) = stopped {
        cleanup_errors.push(("remote_dynamic_stop", error.to_string()));
    }
    if let Err(error) = released {
        cleanup_errors.push(("remote_dynamic_release", error.to_string()));
    }
    if primary.is_none() && cleanup_errors.is_empty() {
        Ok(())
    } else {
        Err(Box::new(AcceptanceFailure {
            primary,
            cleanup_errors,
        }))
    }
}

async fn verify_tmux_lifecycle(
    fixture: &OperationsFixture,
    target: TmuxTarget,
    tmux_cleanup_target: &mut Option<TmuxCleanupTarget>,
) -> Result<(), Box<dyn Error>> {
    let session_name = unique_name("session");
    let renamed_name = unique_name("session-renamed");
    *tmux_cleanup_target = Some(TmuxCleanupTarget {
        target: target.clone(),
        expected_names: vec![session_name.clone(), renamed_name.clone()],
        session_id: None,
    });
    let create_result = run_acceptance_stage("tmux_create", async {
        fixture
            .operations
            .tmux
            .create_session(
                TmuxCreateRequest {
                    target: target.clone(),
                    name: session_name.clone(),
                    working_directory: Some("/tmp".to_owned()),
                },
                CancellationToken::new(),
            )
            .await
            .map_err(box_error)
    })
    .await;
    if let Err(primary) = create_result {
        if let Some(format) = fixture.tmux_observer.captured_format_argument()
            && run_acceptance_stage(
                "tmux_format_transport_diagnostic",
                verify_tmux_format_transport(fixture, &target, &format),
            )
            .await
            .is_err()
        {
            eprintln!("OPERATIONS_TMUX_FORMAT_DIAGNOSTIC_END=error");
        }
        return Err(primary);
    }
    let created = create_result.expect("create result was checked above");

    let format = fixture
        .tmux_observer
        .captured_format_argument()
        .ok_or_else(|| io_error("tmux create did not expose its fixed -F format"))?;
    run_acceptance_stage(
        "tmux_format_transport",
        verify_tmux_format_transport(fixture, &target, &format),
    )
    .await?;
    if let Some(cleanup) = tmux_cleanup_target.as_mut() {
        cleanup.session_id = Some(created.session.id.clone());
    }

    run_acceptance_stage("tmux_list_after_create", async {
        let sessions = fixture
            .operations
            .tmux
            .list_sessions(target.clone(), CancellationToken::new())
            .await
            .map_err(box_error)?;
        if !sessions
            .iter()
            .any(|session| session.id == created.session.id && session.name == session_name)
        {
            return Err(io_error("new tmux session was absent from its isolated socket").into());
        }
        Ok(())
    })
    .await?;

    let rename_receipt = run_acceptance_stage("tmux_rename", async {
        fixture
            .operations
            .tmux
            .rename_session(
                target.clone(),
                created.session.id.clone(),
                renamed_name.clone(),
                CancellationToken::new(),
            )
            .await
            .map_err(box_error)
    })
    .await?;
    if rename_receipt.session.name != renamed_name {
        return Err(io_error("tmux rename receipt did not return the new session name").into());
    }
    run_acceptance_stage("tmux_list_after_rename", async {
        let sessions = fixture
            .operations
            .tmux
            .list_sessions(target.clone(), CancellationToken::new())
            .await
            .map_err(box_error)?;
        if !sessions
            .iter()
            .any(|session| session.id == created.session.id && session.name == renamed_name)
        {
            return Err(
                io_error("tmux rename was not visible in the refreshed session list").into(),
            );
        }
        Ok(())
    })
    .await?;

    run_acceptance_stage(
        "tmux_attach_cancel",
        verify_cancelled_tmux_attach(fixture, &target, &created.session.id),
    )
    .await?;

    let attached = run_acceptance_stage("tmux_attach", async {
        fixture
            .operations
            .tmux
            .attach_session(
                target.clone(),
                created.session.id.clone(),
                SessionOwner::Service {
                    name: "operations-ssh-acceptance".to_owned(),
                },
                TerminalSize::default(),
                CancellationToken::new(),
            )
            .await
            .map_err(box_error)
    })
    .await?;

    run_acceptance_stage("tmux_list_after_attach", async {
        let attach_deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let sessions = fixture
                .operations
                .tmux
                .list_sessions(target.clone(), CancellationToken::new())
                .await
                .map_err(box_error)?;
            if sessions
                .iter()
                .any(|session| session.id == created.session.id && session.attached)
            {
                return Ok(());
            }
            if Instant::now() >= attach_deadline {
                return Err(io_error("tmux did not report the Dustterm attach client").into());
            }
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await?;

    run_acceptance_stage("tmux_detach", async {
        fixture
            .sessions
            .close_until(
                attached.session_id,
                Instant::now() + Duration::from_secs(12),
            )
            .await
            .map_err(box_error)
    })
    .await?;

    run_acceptance_stage("tmux_list_after_detach", async {
        let detach_deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let remaining = fixture
                .operations
                .tmux
                .list_sessions(target.clone(), CancellationToken::new())
                .await
                .map_err(box_error)?;
            match remaining
                .iter()
                .find(|session| session.id == created.session.id)
            {
                Some(session) if !session.attached => return Ok(()),
                None => {
                    return Err(io_error(
                        "tmux session disappeared when its Dustterm attach closed",
                    )
                    .into());
                }
                _ if Instant::now() < detach_deadline => sleep(Duration::from_millis(100)).await,
                _ => {
                    return Err(
                        io_error("closing the Dustterm attach did not detach tmux client").into(),
                    );
                }
            }
        }
    })
    .await?;

    run_acceptance_stage("tmux_kill", async {
        let killed = fixture
            .operations
            .tmux
            .kill_session(
                target.clone(),
                created.session.id.clone(),
                CancellationToken::new(),
            )
            .await
            .map_err(box_error)?;
        if !killed {
            return Err(io_error("tmux kill did not return a successful deletion receipt").into());
        }
        Ok(())
    })
    .await?;
    run_acceptance_stage("tmux_list_after_kill", async {
        let remaining = fixture
            .operations
            .tmux
            .list_sessions(target, CancellationToken::new())
            .await
            .map_err(box_error)?;
        if remaining
            .iter()
            .any(|session| session.id == created.session.id)
        {
            return Err(io_error(
                "tmux kill-session returned before the target session disappeared",
            )
            .into());
        }
        Ok(())
    })
    .await?;
    *tmux_cleanup_target = None;
    Ok(())
}

async fn verify_tmux_format_transport(
    fixture: &OperationsFixture,
    target: &TmuxTarget,
    format: &str,
) -> Result<(), Box<dyn Error>> {
    let host_id = target
        .host_id
        .clone()
        .ok_or_else(|| io_error("tmux format probe requires the isolated SSH host"))?;
    let expected_hex = bytes_hex(format.as_bytes());
    let mut python = CommandInvocation::new(
        "python3",
        vec![
            "-c".to_owned(),
            "import sys;sys.stdout.write(sys.argv[1].encode().hex())".to_owned(),
            format.to_owned(),
        ],
    );
    python
        .environment
        .insert("LC_ALL".to_owned(), "C".to_owned());
    let probe = fixture
        .commands
        .execute(
            CommandExecutionTarget::Host(host_id),
            python,
            CommandExecutionLimits {
                timeout: OPERATIONS_COMMAND_TIMEOUT,
                max_output_bytes: MAX_REMOTE_OUTPUT_BYTES,
            },
            CancellationToken::new(),
        )
        .await
        .map_err(box_error)?;
    if probe.exit_code != Some(0) || probe.truncated || probe.stdout != expected_hex.as_bytes() {
        return Err(
            io_error("remote shell did not preserve the synthetic tmux format argv").into(),
        );
    }

    let plain = run_tmux_format_list(fixture, target, format, false).await?;
    let utf8 = run_tmux_format_list(fixture, target, format, true).await?;
    if plain.exit_code != Some(0) || utf8.exit_code != Some(0) || plain.truncated || utf8.truncated
    {
        return Err(io_error("tmux format output mode probe did not complete").into());
    }
    let expected_separators = format.bytes().filter(|byte| *byte == 0x1f).count();
    let plain_separators = plain.stdout.iter().filter(|byte| **byte == 0x1f).count();
    let utf8_separators = utf8.stdout.iter().filter(|byte| **byte == 0x1f).count();
    eprintln!(
        "OPERATIONS_TMUX_FORMAT_MODES plain_len={} plain_us={} plain_underscores={} plain_hex_prefix={} utf8_len={} utf8_us={} utf8_hex_prefix={}",
        plain.stdout.len(),
        plain_separators,
        plain.stdout.iter().filter(|byte| **byte == b'_').count(),
        bytes_hex(&plain.stdout[..plain.stdout.len().min(96)]),
        utf8.stdout.len(),
        utf8_separators,
        bytes_hex(&utf8.stdout[..utf8.stdout.len().min(96)]),
    );
    if plain_separators != 0 || utf8_separators != expected_separators {
        return Err(io_error("tmux UTF-8 output flag did not preserve format separators").into());
    }
    Ok(())
}

async fn run_tmux_format_list(
    fixture: &OperationsFixture,
    target: &TmuxTarget,
    format: &str,
    force_utf8: bool,
) -> Result<CommandExecutionResult, Box<dyn Error>> {
    let host_id = target
        .host_id
        .clone()
        .ok_or_else(|| io_error("tmux format probe requires the isolated SSH host"))?;
    let socket = target
        .socket_name
        .as_ref()
        .ok_or_else(|| io_error("tmux format probe requires the isolated -L socket"))?;
    let mut arguments = Vec::new();
    if force_utf8 {
        arguments.push("-u".to_owned());
    }
    arguments.extend([
        "-L".to_owned(),
        socket.clone(),
        "list-sessions".to_owned(),
        "-F".to_owned(),
        format.to_owned(),
    ]);
    let mut invocation = CommandInvocation::new(
        target
            .tmux_path
            .clone()
            .unwrap_or_else(|| "tmux".to_owned()),
        arguments,
    );
    invocation
        .environment
        .insert("LC_ALL".to_owned(), "C".to_owned());
    fixture
        .commands
        .execute(
            CommandExecutionTarget::Host(host_id),
            invocation,
            CommandExecutionLimits {
                timeout: OPERATIONS_COMMAND_TIMEOUT,
                max_output_bytes: MAX_REMOTE_OUTPUT_BYTES,
            },
            CancellationToken::new(),
        )
        .await
        .map_err(box_error)
}

fn bytes_hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

async fn verify_cancelled_tmux_attach(
    fixture: &OperationsFixture,
    target: &TmuxTarget,
    session_id: &str,
) -> Result<(), Box<dyn Error>> {
    let cancellation = CancellationToken::new();
    let cancel_after = cancellation.clone();
    let tmux = fixture.operations.tmux.clone();
    let target_for_attach = target.clone();
    let session_id_for_attach = session_id.to_owned();
    let attach = tokio::spawn(async move {
        tmux.attach_session(
            target_for_attach,
            session_id_for_attach,
            SessionOwner::Service {
                name: "operations-ssh-cancel-acceptance".to_owned(),
            },
            TerminalSize::default(),
            cancellation,
        )
        .await
    });
    sleep(Duration::from_millis(30)).await;
    cancel_after.cancel();
    let result = tokio::time::timeout(Duration::from_secs(12), attach)
        .await
        .map_err(|_| io_error("cancelled tmux attach did not return before the deadline"))??;
    match result {
        Ok(session) => {
            fixture
                .sessions
                .close_until(session.session_id, Instant::now() + Duration::from_secs(12))
                .await?;
        }
        Err(error) if error.public_code() == dustterm_application::PublicErrorCode::Cancelled => {}
        Err(error) => return Err(error.into()),
    }

    let detached_by = Instant::now() + Duration::from_secs(8);
    loop {
        let sessions = fixture
            .operations
            .tmux
            .list_sessions(target.clone(), CancellationToken::new())
            .await?;
        match sessions.iter().find(|session| session.id == session_id) {
            Some(session) if !session.attached => return Ok(()),
            None => {
                return Err(io_error("tmux session disappeared during attach cancellation").into());
            }
            _ if Instant::now() < detached_by => sleep(Duration::from_millis(100)).await,
            _ => return Err(io_error("cancelled tmux attach left a persistent client").into()),
        }
    }
}

async fn cleanup_tmux(
    fixture: &OperationsFixture,
    cleanup_target: Option<TmuxCleanupTarget>,
) -> Result<(), Box<dyn Error>> {
    let Some(cleanup_target) = cleanup_target else {
        return Ok(());
    };
    let mut identities = Vec::new();
    if let Some(session_id) = cleanup_target.session_id {
        identities.push(session_id);
    }
    for name in cleanup_target.expected_names {
        if !identities.contains(&name) {
            identities.push(name);
        }
    }

    let mut failures = Vec::new();
    for (index, identity) in identities.iter().enumerate() {
        let exists = match tmux_session_exists(fixture, &cleanup_target.target, identity).await {
            Ok(exists) => exists,
            Err(error) => {
                failures.push(format!("identity_check[{index}]: {error}"));
                continue;
            }
        };
        if !exists {
            continue;
        }

        let kill_result = tmux_cli(
            fixture,
            &cleanup_target.target,
            vec!["kill-session".to_owned(), "-t".to_owned(), identity.clone()],
        )
        .await;
        let still_exists = tmux_session_exists(fixture, &cleanup_target.target, identity).await;
        match still_exists {
            Ok(false) => {
                if let Err(error) = kill_result {
                    eprintln!(
                        "OPERATIONS_ACCEPTANCE_CLEANUP_END=tmux_identity[{index}] outcome=removed_after_error public_code={:?}",
                        error.public_code()
                    );
                }
            }
            Ok(true) => {
                let detail = match kill_result {
                    Ok(result) => format!("kill_exit={:?}", result.exit_code),
                    Err(error) => format!("kill_error={}", error),
                };
                failures.push(format!(
                    "identity_check[{index}]: identity remains ({detail})"
                ));
            }
            Err(error) => failures.push(format!("readback[{index}]: {error}")),
        }
    }
    if !failures.is_empty() {
        return Err(io_error(&format!(
            "tmux isolated-socket cleanup left {} unresolved action(s): {}",
            failures.len(),
            failures.join("; ")
        ))
        .into());
    }
    Ok(())
}

async fn tmux_cli(
    fixture: &OperationsFixture,
    target: &TmuxTarget,
    arguments: Vec<String>,
) -> Result<CommandExecutionResult, dustterm_application::AppError> {
    let socket = target.socket_name.as_ref().ok_or_else(|| {
        dustterm_application::AppError::invalid("tmux cleanup requires -L socket")
    })?;
    let host_id = target.host_id.clone().ok_or_else(|| {
        dustterm_application::AppError::invalid("tmux cleanup requires SSH target")
    })?;
    if !fixture.tmux_observer.authorizes_cleanup_target(target) {
        return Err(dustterm_application::AppError::invalid(
            "tmux cleanup target does not match the captured fixture socket",
        ));
    }
    let mut scoped_arguments = vec!["-L".to_owned(), socket.clone()];
    scoped_arguments.extend(arguments);
    let mut invocation = CommandInvocation::new(
        target
            .tmux_path
            .clone()
            .unwrap_or_else(|| "tmux".to_owned()),
        scoped_arguments,
    );
    invocation
        .environment
        .insert("LC_ALL".to_owned(), "C".to_owned());
    fixture
        .commands
        .execute(
            CommandExecutionTarget::Host(host_id),
            invocation,
            CommandExecutionLimits {
                timeout: OPERATIONS_COMMAND_TIMEOUT,
                max_output_bytes: MAX_REMOTE_OUTPUT_BYTES,
            },
            CancellationToken::new(),
        )
        .await
}

async fn tmux_session_exists(
    fixture: &OperationsFixture,
    target: &TmuxTarget,
    identity: &str,
) -> Result<bool, Box<dyn Error>> {
    let result = tmux_cli(
        fixture,
        target,
        vec![
            "has-session".to_owned(),
            "-t".to_owned(),
            identity.to_owned(),
        ],
    )
    .await
    .map_err(box_error)?;
    if result.truncated || !result.stdout.is_empty() {
        return Err(io_error("tmux has-session returned unexpected output").into());
    }
    match result.exit_code {
        Some(0) if result.stderr.is_empty() => Ok(true),
        Some(1)
            if is_known_missing_tmux_session(&result.stderr, identity)
                || target
                    .socket_name
                    .as_deref()
                    .is_some_and(|socket| is_known_no_tmux_server(&result.stderr, socket)) =>
        {
            Ok(false)
        }
        Some(0 | 1) => Err(io_error("tmux has-session returned an unrecognized diagnostic").into()),
        Some(code) => Err(io_error(&format!(
            "tmux has-session returned unexpected exit status {code}"
        ))
        .into()),
        None => Err(io_error("tmux has-session did not return an exit status").into()),
    }
}

fn is_known_no_tmux_server(stderr: &[u8], socket_name: &str) -> bool {
    let line = stderr.strip_suffix(b"\n").unwrap_or(stderr);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let Some(socket_path) = line.strip_prefix(b"no server running on ") else {
        return false;
    };
    let socket_bytes = socket_name.as_bytes();
    socket_path.starts_with(b"/")
        && socket_path.ends_with(socket_bytes)
        && socket_path.get(socket_path.len().saturating_sub(socket_bytes.len() + 1)) == Some(&b'/')
        && !socket_path.contains(&b'\n')
        && !socket_path.contains(&b'\r')
}

fn is_known_missing_tmux_session(stderr: &[u8], identity: &str) -> bool {
    let line = stderr.strip_suffix(b"\n").unwrap_or(stderr);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let mut expected = b"can't find session: ".to_vec();
    expected.extend_from_slice(identity.as_bytes());
    line == expected.as_slice()
}

async fn remote_ephemeral_port(
    commands: &StructuredOperationsCommandExecutor,
    host_id: &HostId,
) -> Result<u16, Box<dyn Error>> {
    let result = run_remote(
        commands,
        host_id,
        "python3",
        vec![
            "-c".to_owned(),
            "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()".to_owned(),
        ],
    )
    .await?;
    ensure_remote_success(&result, "remote ephemeral port allocation")?;
    Ok(String::from_utf8(result.stdout)?.trim().parse()?)
}

async fn verify_remote_port_released(
    commands: &StructuredOperationsCommandExecutor,
    host_id: &HostId,
    endpoint: &ForwardEndpoint,
) -> Result<(), Box<dyn Error>> {
    let result = run_remote(
        commands,
        host_id,
        "python3",
        vec![
            "-c".to_owned(),
            REMOTE_ASSERT_CLOSED.to_owned(),
            endpoint.host.clone(),
            endpoint.port.get().to_string(),
        ],
    )
    .await?;
    ensure_remote_success(&result, "remote listener release")
}

async fn verify_ssh_banner<R>(reader: &mut R) -> Result<(), Box<dyn Error>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let banner = tokio::time::timeout(Duration::from_secs(6), read_ssh_banner(reader)).await??;
    ensure_ssh_banner(&banner)
}

async fn verify_stream_closed<R>(reader: &mut R) -> Result<(), Box<dyn Error>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut byte = [0_u8; 1];
    match tokio::time::timeout(Duration::from_secs(6), reader.read(&mut byte)).await {
        Ok(Ok(0)) => Ok(()),
        Ok(Err(error))
            if matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
            ) =>
        {
            Ok(())
        }
        Ok(Ok(_)) => Err(io_error("stopped tunnel delivered unexpected post-stop payload").into()),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => Err(io_error("accepted tunnel stream stayed open after stop").into()),
    }
}

async fn read_ssh_banner<R>(reader: &mut R) -> Result<Vec<u8>, Box<dyn Error>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut output = Vec::new();
    let mut byte = [0_u8; 1];
    for _ in 0..1024 {
        let count = reader.read(&mut byte).await?;
        if count == 0 {
            return Err(io_error("SSH tunnel closed before identification was received").into());
        }
        output.push(byte[0]);
        if byte[0] == b'\n' && output.windows(7).any(|window| window == b"SSH-2.0") {
            return Ok(output);
        }
    }
    Err(io_error("SSH identification exceeded the acceptance bound").into())
}

fn ensure_ssh_banner(bytes: &[u8]) -> Result<(), Box<dyn Error>> {
    if bytes.windows(7).any(|window| window == b"SSH-2.0") {
        Ok(())
    } else {
        Err(io_error("forwarded payload did not contain an SSH-2.0 identification").into())
    }
}

async fn run_remote(
    commands: &StructuredOperationsCommandExecutor,
    host_id: &HostId,
    program: &str,
    arguments: Vec<String>,
) -> Result<dustterm_application::operations::CommandExecutionResult, Box<dyn Error>> {
    Ok(commands
        .execute(
            CommandExecutionTarget::Host(host_id.clone()),
            CommandInvocation::new(program, arguments),
            CommandExecutionLimits {
                timeout: OPERATIONS_COMMAND_TIMEOUT,
                max_output_bytes: MAX_REMOTE_OUTPUT_BYTES,
            },
            CancellationToken::new(),
        )
        .await?)
}

fn ensure_remote_success(
    result: &dustterm_application::operations::CommandExecutionResult,
    purpose: &str,
) -> Result<(), Box<dyn Error>> {
    if result.exit_code == Some(0) && !result.truncated {
        Ok(())
    } else {
        Err(io_error(&format!("remote acceptance probe failed: {purpose}")).into())
    }
}

async fn available_local_endpoint() -> Result<ForwardEndpoint, Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let port = listener.local_addr()?.port();
    drop(listener);
    let endpoint = ForwardEndpoint::new(Ipv4Addr::LOCALHOST.to_string(), port)
        .map_err(|_| io_error("the allocated local test port is invalid"))?;
    Ok(endpoint)
}

fn socket_address(endpoint: &ForwardEndpoint) -> Result<SocketAddr, Box<dyn Error>> {
    Ok(SocketAddr::new(
        endpoint.host.parse::<IpAddr>()?,
        endpoint.port.get(),
    ))
}

async fn verify_local_port_released(address: SocketAddr) -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind(address).await?;
    drop(listener);
    Ok(())
}

async fn wait_local_port_released(
    address: SocketAddr,
    deadline: Instant,
) -> Result<(), Box<dyn Error>> {
    loop {
        match TcpListener::bind(address).await {
            Ok(listener) => {
                drop(listener);
                return Ok(());
            }
            Err(error)
                if error.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline =>
            {
                sleep(Duration::from_millis(100)).await;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn loopback_target(port: u16) -> ForwardEndpoint {
    ForwardEndpoint::new(Ipv4Addr::LOCALHOST.to_string(), port)
        .expect("the configured SSH fixture has a nonzero port")
}

fn forward_config(
    host_id: &HostId,
    name: &str,
    kind: ForwardKind,
    bind: ForwardEndpoint,
    destination: Option<ForwardEndpoint>,
    proxy_protocol: Option<ProxyProtocol>,
) -> PortForwardConfig {
    let remote = matches!(kind, ForwardKind::Remote | ForwardKind::RemoteDynamic);
    PortForwardConfig {
        host_id: host_id.clone(),
        name: name.to_owned(),
        kind,
        bind,
        destination,
        proxy_protocol,
        remote_access_scope: remote.then_some(RemoteAccessScope::Loopback),
        proxy_apply_scope: ProxyApplyScope::None,
    }
}

fn unique_name(prefix: &str) -> String {
    format!("dustterm-gpui-{prefix}-{}", uuid::Uuid::new_v4().simple())
}

fn tmux_target(host_id: &HostId, socket_name: &str) -> TmuxTarget {
    TmuxTarget {
        host_id: Some(host_id.clone()),
        profile_id: None,
        socket_name: Some(socket_name.to_owned()),
        socket_path: None,
        tmux_path: Some("tmux".to_owned()),
    }
}

const REMOTE_READ_BANNER: &str = r#"import socket,sys
s=socket.create_connection((sys.argv[1],int(sys.argv[2])),timeout=6)
s.settimeout(6)
data=b''
while b'\n' not in data and len(data)<1024:
 part=s.recv(1)
 if not part: raise RuntimeError('SSH banner stream closed')
 data+=part
sys.stdout.buffer.write(data)
s.close()
"#;

const REMOTE_ASSERT_CLIENT_FIXTURE_UNREACHABLE: &str = r#"import socket,sys
s=socket.socket()
s.settimeout(3)
try:
 s.connect(('127.0.0.1',int(sys.argv[1])))
except ConnectionRefusedError:
 pass
else:
 raise RuntimeError('client fixture is directly reachable from SSH host')
finally:
 s.close()
"#;

const REMOTE_SOCKS_READ_LINE: &str = r#"import socket,struct,sys
def exact(s,n):
 data=b''
 while len(data)<n:
  part=s.recv(n-len(data))
  if not part: raise RuntimeError('SOCKS stream closed')
  data+=part
 return data
s=socket.create_connection((sys.argv[1],int(sys.argv[2])),timeout=6)
s.settimeout(6)
s.sendall(b'\x05\x01\x00')
if exact(s,2)!=b'\x05\x00': raise RuntimeError('SOCKS5 no-auth rejected')
s.sendall(b'\x05\x01\x00\x01'+socket.inet_aton('127.0.0.1')+struct.pack('!H',int(sys.argv[3])))
head=exact(s,4)
if head[1]!=0: raise RuntimeError('SOCKS5 CONNECT failed')
if head[3]==1: exact(s,6)
elif head[3]==4: exact(s,18)
elif head[3]==3: exact(s,exact(s,1)[0]+2)
else: raise RuntimeError('SOCKS5 address type invalid')
data=b''
while b'\n' not in data and len(data)<1024:
 part=s.recv(1)
  if not part: raise RuntimeError('fixture stream closed')
 data+=part
sys.stdout.buffer.write(data)
s.close()
"#;

const REMOTE_ASSERT_CLOSED: &str = r#"import socket,sys,time
for _ in range(30):
 s=socket.socket(); s.settimeout(.2); code=s.connect_ex((sys.argv[1],int(sys.argv[2]))); s.close()
 if code!=0: sys.exit(0)
 time.sleep(.1)
sys.exit(2)
"#;
