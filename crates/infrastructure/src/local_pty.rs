//! Local terminal processes through portable-pty.

use std::io::{self, Read, Write};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::thread::{self, JoinHandle as NativeJoinHandle};

use async_trait::async_trait;
use dustterm_application::sessions::{
    SessionOpenCleanupOwner, SessionTransport, SessionTransportControl, SessionTransportFactory,
    SessionTransportOpenError, TerminalResizeCapability,
};
use dustterm_domain::connections::RemoteShellDialect;
use dustterm_domain::sessions::{
    LocalSessionTarget, SessionExitStatus, SessionTarget, TerminalSize,
};
use portable_pty::{Child, ChildKiller, MasterPty, PtySize, native_pty_system};
use tokio::io::duplex;
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::io::SyncIoBridge;
use tokio_util::sync::CancellationToken;

use crate::platform::appimage as appimage_env;
mod reader;
use reader::{PtyReaderStats, output_reader_channel, spawn_pty_reader};

#[cfg(windows)]
mod windows_launcher;

#[cfg(windows)]
use super::process_tree::PreparedWindowsJob;
use super::process_tree::ProcessTreeGuard;
use dustterm_application::{AppError, AppResult};

const PIPE_BUFFER_BYTES: usize = 64 * 1024;
const RESIZE_DIAGNOSTICS_ENV: &str = "DUSTTERM_TERMINAL_RESIZE_DIAGNOSTICS";
static RESIZE_DIAGNOSTICS_ENABLED: OnceLock<bool> = OnceLock::new();
const PTY_SPAWN_PROBE_ENV: &str = "DUSTTERM_ACCEPTANCE_PTY_PROBE";
static PTY_SPAWN_PROBE_ENABLED: OnceLock<bool> = OnceLock::new();

pub(crate) fn resize_diagnostics_enabled() -> bool {
    *RESIZE_DIAGNOSTICS_ENABLED
        .get_or_init(|| std::env::var_os(RESIZE_DIAGNOSTICS_ENV).is_some_and(|value| value == "1"))
}

fn log_native_resize_diagnostic(
    process_id: u32,
    call_sequence: u64,
    size: TerminalSize,
    phase: u64,
    elapsed_ms: u64,
) {
    tracing::info!(
        event = "TERMINAL_RESIZE_DIAGNOSTIC",
        phase,
        native_process_id = process_id,
        native_resize_call_sequence = call_sequence,
        new_columns = u64::from(size.columns()),
        new_rows = u64::from(size.rows()),
        new_pixel_width = u64::from(size.pixel_width()),
        new_pixel_height = u64::from(size.pixel_height()),
        elapsed_ms,
    );
}

#[derive(Clone, Copy, Debug, Default)]
pub struct LocalPtySessionTransportFactory;

impl LocalPtySessionTransportFactory {
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait]
impl SessionTransportFactory for LocalPtySessionTransportFactory {
    async fn open(
        &self,
        target: &SessionTarget,
        size: TerminalSize,
        cancel: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        let SessionTarget::Local(target) = target else {
            return Err(AppError::unsupported("The local PTY provider does not support this session target").into());
        };
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Creating the local terminal was cancelled").into());
        }

        let (
            master,
            child,
            killer,
            process_tree,
            pty_reader,
            pty_writer,
            shell_dialect,
            process_id,
            shell_integration_enabled,
            shell_editing_nonce,
        ) = spawn_local_process(target.clone(), size, cancel.clone()).await?;
        let (exit_sender, exit_receiver) = watch::channel(None);
        let closing = Arc::new(AtomicBool::new(false));
        let child_exited = Arc::new(AtomicBool::new(false));

        let monitor = spawn_child_monitor(child, exit_sender, Arc::clone(&child_exited));
        let (reader_stream, reader_sender) = output_reader_channel();
        let reader = spawn_pty_reader(
            pty_reader,
            reader_sender,
            Arc::clone(&closing),
            Arc::clone(&child_exited),
        );
        let (writer_bridge, writer_stream) = duplex(PIPE_BUFFER_BYTES);
        let writer = spawn_pty_writer(
            writer_stream,
            pty_writer,
            Arc::clone(&closing),
            Arc::clone(&child_exited),
        );

        let control = LocalPtyControl {
            master: Arc::new(Mutex::new(Some(master))),
            process_id,
            resize_call_sequence: AtomicU64::new(0),
            killer,
            process_tree,
            exit_receiver,
            close_worker: AsyncMutex::new(None),
            release_worker: AsyncMutex::new(None),
            release_worker_lost: AtomicBool::new(false),
            release_completed: AtomicBool::new(false),
            release_unsupported: AtomicBool::new(false),
            natural_exit_deadline: Mutex::new(None),
            drain_worker: AsyncMutex::new(None),
            drain_worker_lost: AtomicBool::new(false),
            workers: AsyncMutex::new(PtyWorkers {
                monitor: Some(monitor),
                reader: Some(reader),
                writer: Some(writer),
            }),
            closing,
        };
        let transport = SessionTransport::new(reader_stream, writer_bridge, control)
            .with_shell_dialect(shell_dialect)
            .with_process_id(process_id)
            .with_shell_integration_enabled(shell_integration_enabled)
            .with_shell_editing_nonce(shell_editing_nonce);
        if cancel.is_cancelled() {
            return Err(SessionTransportOpenError::with_cleanup(
                AppError::cancelled("Creating the local terminal was cancelled"),
                Arc::new(TransportOpenCleanupOwner {
                    control: Arc::clone(&transport.control),
                }),
            ));
        }
        Ok(transport)
    }
}

struct TransportOpenCleanupOwner {
    control: Arc<dyn SessionTransportControl>,
}

#[async_trait]
impl SessionOpenCleanupOwner for TransportOpenCleanupOwner {
    async fn close_until(&self, deadline: Instant) -> AppResult<()> {
        self.control.close_until(deadline).await?;
        tokio::time::timeout_at(deadline, self.control.wait_exit())
            .await
            .map_err(|_| AppError::timeout("Wait for the cancelled local PTY to exit"))?
            .map(|_| ())
    }
}

async fn spawn_local_process(
    target: LocalSessionTarget,
    size: TerminalSize,
    cancellation: CancellationToken,
) -> Result<
    (
        Box<dyn MasterPty + Send>,
        Box<dyn Child + Send + Sync>,
        Arc<Mutex<Box<dyn ChildKiller + Send + Sync>>>,
        Arc<ProcessTreeGuard>,
        Box<dyn Read + Send>,
        Box<dyn Write + Send>,
        RemoteShellDialect,
        Option<u32>,
        bool,
        Option<String>,
    ),
    SessionTransportOpenError,
> {
    tokio::task::spawn_blocking(move || {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Creating the local terminal was cancelled").into());
        }
        let startup = super::shell_integration::prepare_local_shell(&target)?;
        let shell_integration_enabled = startup.bootstrap_status
            == super::shell_integration::ShellIntegrationBootstrapStatus::Prepared;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Creating the local terminal was cancelled").into());
        }
        let pair = native_pty_system()
            .openpty(pty_size(size))
            .map_err(|error| pty_error("Creating the local PTY failed", error))?;
        #[cfg(windows)]
        let (child, process_tree) = {
            let prepared_job = PreparedWindowsJob::new().map_err(|error| {
                AppError::infrastructure_with_source("Preparing the job for the local PTY process tree failed", error)
            })?;
            let command = command_builder(&target, &startup.args, &startup.env, startup.dialect);
            let child = match prepared_job.spawn_command(pair.slave.as_ref(), command) {
                Ok(child) => child,
                Err(error) => {
                    probe_local_pty_spawn_failure(&error);
                    return Err(pty_error("Starting the local terminal process failed", error).into());
                }
            };
            let process_tree = Arc::new(prepared_job.into_guard(startup.lifetime_guard));
            (child, process_tree)
        };
        #[cfg(not(windows))]
        let (child, process_tree) = {
            let child = match pair.slave.spawn_command(command_builder(
                &target,
                &startup.args,
                &startup.env,
                startup.dialect,
            )) {
                Ok(child) => child,
                Err(error) => {
                    probe_local_pty_spawn_failure(&error);
                    return Err(pty_error("Starting the local terminal process failed", error).into());
                }
            };
            let process_tree = match ProcessTreeGuard::from_pty(
                pair.master.as_ref(),
                child.as_ref(),
                startup.lifetime_guard,
            ) {
                Ok(process_tree) => Arc::new(process_tree),
                Err((error, lifetime_guard)) => {
                    let primary =
                        AppError::infrastructure_with_source("Creating the cleanup handle for the local process tree failed", error);
                    return Err(cleanup_after_spawn_failure(
                        primary,
                        None,
                        lifetime_guard,
                        pair.master,
                        child,
                    ));
                }
            };
            (child, process_tree)
        };
        let process_id = child.process_id();
        drop(pair.slave);
        if cancellation.is_cancelled() {
            return Err(cleanup_after_spawn_failure(
                AppError::cancelled("Creating the local terminal was cancelled"),
                Some(Arc::clone(&process_tree)),
                None,
                pair.master,
                child,
            ));
        }

        let reader = match pair.master.try_clone_reader() {
            Ok(reader) => reader,
            Err(error) => {
                return Err(cleanup_after_spawn_failure(
                    pty_error("Opening the local PTY output failed", error),
                    Some(Arc::clone(&process_tree)),
                    None,
                    pair.master,
                    child,
                ));
            }
        };
        if cancellation.is_cancelled() {
            return Err(cleanup_after_spawn_failure(
                AppError::cancelled("Creating the local terminal was cancelled"),
                Some(Arc::clone(&process_tree)),
                None,
                pair.master,
                child,
            ));
        }
        let writer = match pair.master.take_writer() {
            Ok(writer) => writer,
            Err(error) => {
                return Err(cleanup_after_spawn_failure(
                    pty_error("Opening the local PTY input failed", error),
                    Some(Arc::clone(&process_tree)),
                    None,
                    pair.master,
                    child,
                ));
            }
        };
        if cancellation.is_cancelled() {
            return Err(cleanup_after_spawn_failure(
                AppError::cancelled("Creating the local terminal was cancelled"),
                Some(Arc::clone(&process_tree)),
                None,
                pair.master,
                child,
            ));
        }
        let killer = Arc::new(Mutex::new(child.clone_killer()));
        Ok((
            pair.master,
            child,
            killer,
            process_tree,
            reader,
            writer,
            startup.dialect,
            process_id,
            shell_integration_enabled,
            startup.editing_nonce,
        ))
    })
    .await
    .map_err(|error| AppError::infrastructure_with_source("The local PTY worker failed", error))?
}

fn cleanup_after_spawn_failure(
    primary: AppError,
    process_tree: Option<Arc<ProcessTreeGuard>>,
    lifetime_guard: Option<Box<dyn Send + Sync + 'static>>,
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
) -> SessionTransportOpenError {
    let cleanup_owner = Arc::new(LocalSpawnCleanupOwner {
        state: AsyncMutex::new(Some(LocalSpawnCleanupState {
            process_tree,
            lifetime_guard,
            master: Some(master),
            child: Some(child),
        })),
        worker: AsyncMutex::new(None),
        cleanup_owner_lost: AtomicBool::new(false),
    });
    tracing::error!(
        operation = primary.public_code().as_str(),
        "local PTY setup failed; cleanup is transferred to SessionManager"
    );
    SessionTransportOpenError::with_cleanup(primary, cleanup_owner)
}

async fn join_native_worker_until<T>(
    worker: &mut Option<NativeJoinHandle<T>>,
    deadline: Instant,
    timeout_context: &'static str,
    panic_context: &'static str,
) -> AppResult<T> {
    loop {
        let Some(handle) = worker.as_ref() else {
            return Err(AppError::conflict("The native local PTY worker was already taken"));
        };
        if handle.is_finished() {
            let Some(handle) = worker.take() else {
                return Err(AppError::conflict("The native local PTY worker was already taken"));
            };
            return handle.join().map_err(|_| {
                AppError::infrastructure_with_source(
                    panic_context,
                    io::Error::other("The native local PTY worker panicked"),
                )
            });
        }

        tokio::time::timeout_at(
            deadline,
            tokio::time::sleep(std::time::Duration::from_millis(4)),
        )
        .await
        .map_err(|_| AppError::timeout(timeout_context))?;
    }
}

struct LocalSpawnCleanupOwner {
    state: AsyncMutex<Option<LocalSpawnCleanupState>>,
    worker: AsyncMutex<Option<NativeJoinHandle<io::Result<LocalSpawnCleanupResult>>>>,
    cleanup_owner_lost: AtomicBool,
}

struct LocalSpawnCleanupState {
    process_tree: Option<Arc<ProcessTreeGuard>>,
    lifetime_guard: Option<Box<dyn Send + Sync + 'static>>,
    master: Option<Box<dyn MasterPty + Send>>,
    child: Option<Box<dyn Child + Send + Sync>>,
}

struct LocalSpawnCleanupResult {
    state: LocalSpawnCleanupState,
    failure: Option<SpawnCleanupFailure>,
}

impl LocalSpawnCleanupState {
    fn is_empty(&self) -> bool {
        self.process_tree.is_none()
            && self.lifetime_guard.is_none()
            && self.master.is_none()
            && self.child.is_none()
    }

    fn cleanup_once(mut self) -> LocalSpawnCleanupResult {
        let process_tree_error = self
            .process_tree
            .as_ref()
            .and_then(|tree| tree.terminate().err());
        if process_tree_error.is_none() {
            self.process_tree.take();
        }
        let child_kill_error = self.child.as_mut().and_then(|child| child.kill().err());
        let child_wait_error = self.child.as_mut().and_then(|child| child.wait().err());
        if child_wait_error.is_none() {
            self.child.take();
        }
        self.master.take();
        if self.process_tree.is_none() && self.child.is_none() {
            self.lifetime_guard.take();
        }

        let child_kill_error = child_wait_error.as_ref().and(child_kill_error);
        let failure = if process_tree_error.is_none()
            && child_kill_error.is_none()
            && child_wait_error.is_none()
        {
            None
        } else {
            Some(SpawnCleanupFailure {
                process_tree: process_tree_error,
                child_kill: child_kill_error,
                child_wait: child_wait_error,
            })
        };
        LocalSpawnCleanupResult {
            state: self,
            failure,
        }
    }
}

#[async_trait]
impl SessionOpenCleanupOwner for LocalSpawnCleanupOwner {
    async fn close_until(&self, deadline: Instant) -> AppResult<()> {
        if self.cleanup_owner_lost.load(Ordering::Acquire) {
            return Err(AppError::infrastructure(
                "The local PTY spawn cleanup worker ended unexpectedly; the cleanup state is unknown",
            ));
        }
        let mut worker = tokio::time::timeout_at(deadline, self.worker.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the local PTY spawn cleanup worker lock"))?;
        if worker.is_none() {
            let mut state_guard = tokio::time::timeout_at(deadline, self.state.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the local PTY spawn cleanup state lock"))?;
            if state_guard
                .as_ref()
                .is_some_and(LocalSpawnCleanupState::is_empty)
            {
                return Ok(());
            }
            let Some(state) = state_guard.take() else {
                return Err(AppError::infrastructure(
                    "The local PTY spawn cleanup has no resource owner; the cleanup state is unknown",
                ));
            };
            let (sender, receiver) = std::sync::mpsc::sync_channel(1);
            let native_worker = match thread::Builder::new()
                .name("dustterm-pty-open-cleanup".to_owned())
                .spawn(move || {
                    let state: LocalSpawnCleanupState = receiver.recv().map_err(|_| {
                        io::Error::other("The local PTY cleanup worker did not receive the resource owner")
                    })?;
                    Ok(state.cleanup_once())
                }) {
                Ok(worker) => worker,
                Err(error) => {
                    *state_guard = Some(state);
                    return Err(AppError::infrastructure_with_source(
                        "Starting the local PTY spawn cleanup worker failed",
                        error,
                    ));
                }
            };
            if let Err(send_error) = sender.send(state) {
                *state_guard = Some(send_error.0);
                *worker = Some(native_worker);
                return Err(AppError::infrastructure(
                    "The local PTY cleanup worker received no resource owner",
                ));
            }
            *worker = Some(native_worker);
        }

        let joined = match join_native_worker_until(
            &mut worker,
            deadline,
            "Reap the local PTY spawn process tree",
            "The local PTY spawn cleanup worker panicked",
        )
        .await
        {
            Ok(joined) => joined,
            Err(error) => {
                if worker.is_none() {
                    self.cleanup_owner_lost.store(true, Ordering::Release);
                }
                return Err(error);
            }
        };
        let result = joined.map_err(|error| {
            AppError::infrastructure_with_source("The local PTY spawn cleanup worker failed", error)
        })?;
        let cleanup_error = result.failure.map(|failure| {
            AppError::infrastructure_with_source("The local PTY spawn resources are not fully cleaned up yet", failure)
        });
        *self.state.lock().await = Some(result.state);
        drop(worker);
        cleanup_error.map_or(Ok(()), Err)
    }
}

#[derive(Debug)]
struct SpawnCleanupFailure {
    process_tree: Option<io::Error>,
    child_kill: Option<io::Error>,
    child_wait: Option<io::Error>,
}

impl std::fmt::Display for SpawnCleanupFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "tree={:?}, kill={:?}, wait={:?}",
            self.process_tree.as_ref().map(io::Error::kind),
            self.child_kill.as_ref().map(io::Error::kind),
            self.child_wait.as_ref().map(io::Error::kind),
        )
    }
}

impl std::error::Error for SpawnCleanupFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.process_tree
            .as_ref()
            .or(self.child_kill.as_ref())
            .or(self.child_wait.as_ref())
            .map(|error| error as &(dyn std::error::Error + 'static))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SpawnProbeStage {
    Attribute,
    Job,
    CreateProcess,
    Unknown,
}

impl SpawnProbeStage {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Attribute => "attribute",
            Self::Job => "job",
            Self::CreateProcess => "create_process",
            Self::Unknown => "unknown",
        }
    }
}

const ATTRIBUTE_CONTEXT: &str = "UpdateProcThreadAttribute for Job List failed";
const JOB_CONTEXT: &str = "AssignProcessToJobObject failed";
const CREATE_PROCESS_CONTEXT: &str = "CreateProcessW failed";

fn pty_spawn_probe_enabled() -> bool {
    *PTY_SPAWN_PROBE_ENABLED
        .get_or_init(|| std::env::var_os(PTY_SPAWN_PROBE_ENV).is_some_and(|value| value == "1"))
}

fn classify_spawn_error(error: &anyhow::Error) -> (SpawnProbeStage, Option<i32>) {
    let raw_os_error = error.chain().find_map(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .and_then(io::Error::raw_os_error)
    });
    let stage = error
        .chain()
        .find_map(|cause| {
            let text = cause.to_string();
            if text.starts_with(ATTRIBUTE_CONTEXT) {
                Some(SpawnProbeStage::Attribute)
            } else if text.starts_with(JOB_CONTEXT) {
                Some(SpawnProbeStage::Job)
            } else if text.starts_with(CREATE_PROCESS_CONTEXT) {
                Some(SpawnProbeStage::CreateProcess)
            } else {
                None
            }
        })
        .unwrap_or(SpawnProbeStage::Unknown);
    (stage, raw_os_error)
}

fn format_spawn_probe_line(stage: SpawnProbeStage, raw_os_error: Option<i32>) -> String {
    format!(
        "DUSTTERM_ACCEPTANCE_PTY_PROBE stage={} raw_os_error={}",
        stage.as_str(),
        raw_os_error.map_or_else(|| "unknown".to_owned(), |value| value.to_string())
    )
}

fn probe_local_pty_spawn_failure(error: &anyhow::Error) {
    if !pty_spawn_probe_enabled() {
        return;
    }
    let (stage, raw_os_error) = classify_spawn_error(error);
    eprintln!("{}", format_spawn_probe_line(stage, raw_os_error));
}

fn pty_error(context: &'static str, error: anyhow::Error) -> AppError {
    AppError::infrastructure_with_source(context, PtyErrorSource(error))
}

struct PtyErrorSource(anyhow::Error);

impl std::fmt::Display for PtyErrorSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("portable-pty operation failed")
    }
}

impl std::fmt::Debug for PtyErrorSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PtyErrorSource")
    }
}

impl std::error::Error for PtyErrorSource {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}

fn pty_size(size: TerminalSize) -> PtySize {
    PtySize {
        rows: size.rows(),
        cols: size.columns(),
        pixel_width: size.pixel_width(),
        pixel_height: size.pixel_height(),
    }
}

fn command_builder(
    target: &LocalSessionTarget,
    startup_args: &[std::ffi::OsString],
    startup_env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    shell_dialect: RemoteShellDialect,
) -> portable_pty::CommandBuilder {
    command_builder_with_appdir(
        target,
        startup_args,
        startup_env,
        shell_dialect,
        detected_appimage_appdir().as_deref(),
    )
}

#[cfg(target_os = "linux")]
fn detected_appimage_appdir() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|executable| appimage_env::appdir_from_executable(&executable))
}

#[cfg(not(target_os = "linux"))]
fn detected_appimage_appdir() -> Option<std::path::PathBuf> {
    None
}

fn command_builder_with_appdir(
    target: &LocalSessionTarget,
    startup_args: &[std::ffi::OsString],
    startup_env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    shell_dialect: RemoteShellDialect,
    appimage_appdir: Option<&std::path::Path>,
) -> portable_pty::CommandBuilder {
    let mut command = portable_pty::CommandBuilder::new(&target.program);
    command.args(startup_args);
    if let Some(directory) = &target.working_directory {
        command.cwd(directory);
    }
    #[cfg(windows)]
    windows_launcher::set_command_search_environment(
        &mut command,
        std::env::var_os("PATH"),
        std::env::var_os("PATHEXT"),
    );
    #[cfg(not(windows))]
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    apply_environment(&mut command, target, startup_env, appimage_appdir);
    if !has_explicit_environment_override(target, startup_env, "TERM") {
        command.env("TERM", "xterm-256color");
    }
    #[cfg(unix)]
    if shell_dialect != RemoteShellDialect::Unknown
        && !has_explicit_environment_override(target, startup_env, "SHELL")
    {
        command.env("SHELL", &target.program);
    }
    #[cfg(windows)]
    let _ = shell_dialect;
    command
}

fn apply_environment(
    command: &mut portable_pty::CommandBuilder,
    target: &LocalSessionTarget,
    startup_env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    appimage_appdir: Option<&std::path::Path>,
) {
    if let Some(appdir) = appimage_appdir {
        appimage_env::restore_host_environment(command, appdir);
    }
    for (name, value) in &target.environment {
        command.env(name, value);
    }
    for (name, value) in startup_env {
        command.env(name, value);
    }
}

fn has_explicit_environment_override(
    target: &LocalSessionTarget,
    startup_env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    expected: &str,
) -> bool {
    target
        .environment
        .keys()
        .chain(startup_env.keys())
        .any(|key| environment_key_matches(key, expected))
}

fn environment_key_matches(key: &std::ffi::OsStr, expected: &str) -> bool {
    #[cfg(windows)]
    {
        key.to_str()
            .is_some_and(|key| key.eq_ignore_ascii_case(expected))
    }
    #[cfg(not(windows))]
    {
        key == std::ffi::OsStr::new(expected)
    }
}

fn spawn_child_monitor(
    mut child: Box<dyn Child + Send + Sync>,
    exit_sender: watch::Sender<Option<SessionExitStatus>>,
    child_exited: Arc<AtomicBool>,
) -> JoinHandle<io::Result<SessionExitStatus>> {
    tokio::task::spawn_blocking(move || match child.wait() {
        Ok(status) => {
            child_exited.store(true, Ordering::Release);
            let result = SessionExitStatus {
                code: i32::try_from(status.exit_code()).ok(),
                signal: status.signal().map(str::to_owned),
                success: status.success(),
            };
            let _ = exit_sender.send(Some(result.clone()));
            Ok(result)
        }
        Err(error) => Err(error),
    })
}

fn expected_pty_end(error: &io::Error, closing: &AtomicBool, child_exited: &AtomicBool) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::EIO) {
        return true;
    }
    if !(closing.load(Ordering::Acquire) || child_exited.load(Ordering::Acquire)) {
        return false;
    }
    if matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
    ) {
        return true;
    }
    false
}

fn spawn_pty_writer(
    bridge: tokio::io::DuplexStream,
    pty_writer: Box<dyn Write + Send>,
    closing: Arc<AtomicBool>,
    child_exited: Arc<AtomicBool>,
) -> JoinHandle<io::Result<u64>> {
    tokio::task::spawn_blocking(move || {
        let mut bridge = SyncIoBridge::new(bridge);
        let mut writer = pty_writer;
        let copied = match io::copy(&mut bridge, &mut writer) {
            Ok(bytes) => bytes,
            Err(error) if expected_pty_end(&error, &closing, &child_exited) => 0,
            Err(error) => return Err(error),
        };
        match writer.flush() {
            Ok(()) => Ok(copied),
            Err(error) if expected_pty_end(&error, &closing, &child_exited) => Ok(copied),
            Err(error) => Err(error),
        }
    })
}

struct PtyWorkers {
    monitor: Option<JoinHandle<io::Result<SessionExitStatus>>>,
    reader: Option<JoinHandle<io::Result<PtyReaderStats>>>,
    writer: Option<JoinHandle<io::Result<u64>>>,
}

#[derive(Debug)]
struct ProcessTreeTerminationFailure {
    process_tree: io::Error,
    fallback: Option<io::Error>,
}

impl std::fmt::Display for ProcessTreeTerminationFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Terminating the process tree failed: {}", self.process_tree)?;
        if let Some(fallback) = &self.fallback {
            write!(formatter, "; terminating the direct child process as a fallback also failed: {fallback}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ProcessTreeTerminationFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.process_tree)
    }
}

struct LocalPtyControl {
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    process_id: Option<u32>,
    resize_call_sequence: AtomicU64,
    killer: Arc<Mutex<Box<dyn ChildKiller + Send + Sync>>>,
    process_tree: Arc<ProcessTreeGuard>,
    exit_receiver: watch::Receiver<Option<SessionExitStatus>>,
    close_worker: AsyncMutex<Option<NativeJoinHandle<io::Result<()>>>>,
    release_worker: AsyncMutex<Option<NativeJoinHandle<io::Result<bool>>>>,
    release_worker_lost: AtomicBool,
    release_completed: AtomicBool,
    release_unsupported: AtomicBool,
    natural_exit_deadline: Mutex<Option<Instant>>,
    drain_worker: AsyncMutex<Option<NativeJoinHandle<io::Result<()>>>>,
    drain_worker_lost: AtomicBool,
    workers: AsyncMutex<PtyWorkers>,
    closing: Arc<AtomicBool>,
}

#[async_trait]
impl SessionTransportControl for LocalPtyControl {
    fn terminal_resize_capability(&self) -> TerminalResizeCapability {
        if cfg!(windows) {
            TerminalResizeCapability::WindowsConPty
        } else {
            TerminalResizeCapability::Generic
        }
    }

    async fn resize(&self, size: TerminalSize) -> AppResult<()> {
        if self.closing.load(Ordering::Acquire) {
            return Err(AppError::conflict("The local PTY is closing and cannot be resized"));
        }
        let diagnostics_enabled = resize_diagnostics_enabled();
        let process_id = self.process_id.unwrap_or_default();
        let call_sequence = diagnostics_enabled.then(|| {
            self.resize_call_sequence
                .fetch_add(1, Ordering::Relaxed)
                .saturating_add(1)
        });
        let master = Arc::clone(&self.master);
        let closing = Arc::clone(&self.closing);
        tokio::task::spawn_blocking(move || {
            let mut master = master
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if closing.load(Ordering::Acquire) {
                return Err(anyhow::anyhow!("PTY is closing"));
            }
            let master = master
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("PTY master is already closed"))?;
            if let Some(call_sequence) = call_sequence {
                log_native_resize_diagnostic(process_id, call_sequence, size, 8, 0);
            }
            let started = std::time::Instant::now();
            let result = master.resize(pty_size(size));
            if let Some(call_sequence) = call_sequence {
                let elapsed_ms = started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
                log_native_resize_diagnostic(
                    process_id,
                    call_sequence,
                    size,
                    if result.is_ok() { 9 } else { 10 },
                    elapsed_ms,
                );
            }
            result
        })
        .await
        .map_err(|error| {
            AppError::infrastructure_with_source("The local PTY resize worker failed", error)
        })?
        .map_err(|error| pty_error("Resizing the local PTY failed", error))
    }

    async fn observe_child_exit(&self) -> AppResult<Option<SessionExitStatus>> {
        let mut receiver = self.exit_receiver.clone();
        loop {
            if let Some(status) = receiver.borrow().clone() {
                return Ok(Some(status));
            }
            receiver.changed().await.map_err(|_| {
                AppError::infrastructure("The local child exit watcher could not publish the real state")
            })?;
        }
    }

    async fn release_after_child_exit_until(&self, deadline: Instant) -> AppResult<()> {
        if self.exit_receiver.borrow().is_none() {
            return Err(AppError::conflict(
                "The local child process exit is not confirmed; the PTY client reference cannot be released",
            ));
        }
        if self.release_completed.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.release_unsupported.load(Ordering::Acquire) {
            return Err(AppError::unsupported(
                "The current ConPTY backend does not support a non-destructive release after a natural exit",
            ));
        }
        if self.closing.load(Ordering::Acquire) {
            return Err(AppError::conflict("The local PTY is already being closed explicitly"));
        }
        if self.release_worker_lost.load(Ordering::Acquire) {
            return Err(AppError::infrastructure(
                "The local PTY release worker had ended unexpectedly; the resource state is unknown",
            ));
        }
        {
            let mut natural_deadline = self
                .natural_exit_deadline
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            natural_deadline.get_or_insert(deadline);
        }

        let mut worker = tokio::time::timeout_at(deadline, self.release_worker.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the local PTY release owner lock"))?;
        if worker.is_none() {
            let master = Arc::clone(&self.master);
            let closing = Arc::clone(&self.closing);
            let native_worker = thread::Builder::new()
                .name("dustterm-pty-natural-release".to_owned())
                .spawn(move || {
                    if closing.load(Ordering::Acquire) {
                        return Ok(false);
                    }
                    let mut master = master
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if closing.load(Ordering::Acquire) {
                        return Ok(false);
                    }
                    master
                        .as_mut()
                        .ok_or_else(|| io::Error::other("PTY master is no longer owned"))?
                        .release_after_child_exit()
                        .map_err(io::Error::other)
                })
                .map_err(|error| {
                    AppError::infrastructure_with_source(
                        "Starting the local PTY natural release worker failed",
                        error,
                    )
                })?;
            *worker = Some(native_worker);
        }

        match join_native_worker_until(
            &mut worker,
            deadline,
            "Wait for the natural local PTY release",
            "The natural local PTY release worker panicked",
        )
        .await
        {
            Ok(Ok(true)) => {
                self.release_completed.store(true, Ordering::Release);
                Ok(())
            }
            Ok(Ok(false)) if self.closing.load(Ordering::Acquire) => {
                Err(AppError::conflict("The local PTY is already being closed explicitly"))
            }
            Ok(Ok(false)) => {
                self.release_unsupported.store(true, Ordering::Release);
                Err(AppError::unsupported(
                    "The current ConPTY backend does not support a non-destructive release after a natural exit",
                ))
            }
            Ok(Err(error)) => Err(AppError::infrastructure_with_source(
                "The natural local PTY release failed",
                error,
            )),
            Err(error) => {
                if worker.is_none() {
                    self.release_worker_lost.store(true, Ordering::Release);
                }
                Err(error)
            }
        }
    }

    async fn close_until(&self, deadline: Instant) -> AppResult<()> {
        self.closing.store(true, Ordering::Release);
        let mut drain_worker = tokio::time::timeout_at(deadline, self.drain_worker.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the local PTY drain owner lock"))?;
        if drain_worker.is_some() {
            match join_native_worker_until(
                &mut drain_worker,
                deadline,
                "Wait for the natural drain owner, then start the explicit close",
                "The natural local PTY drain worker panicked",
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    return Err(AppError::infrastructure_with_source(
                        "The natural local PTY drain worker failed",
                        error,
                    ));
                }
                Err(error) if drain_worker.is_some() => return Err(error),
                Err(_) => self.drain_worker_lost.store(true, Ordering::Release),
            }
        }
        drop(drain_worker);
        let mut close_worker = tokio::time::timeout_at(deadline, self.close_worker.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the local PTY close task lock"))?;
        if close_worker.is_none() {
            let tree = Arc::clone(&self.process_tree);
            let fallback = Arc::clone(&self.killer);
            let native_worker = thread::Builder::new()
                .name("dustterm-pty-close-tree".to_owned())
                .spawn(move || match tree.terminate() {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        let mut killer = fallback
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        let fallback_error = killer.kill().err();
                        Err(io::Error::other(ProcessTreeTerminationFailure {
                            process_tree: error,
                            fallback: fallback_error,
                        }))
                    }
                })
                .map_err(|error| {
                    AppError::infrastructure_with_source(
                        "Starting the local PTY process tree termination worker failed",
                        error,
                    )
                })?;
            *close_worker = Some(native_worker);
        }
        let result = match join_native_worker_until(
            &mut close_worker,
            deadline,
            "Terminate the local terminal process tree",
            "The local process tree shutdown worker panicked",
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return Err(error),
        };
        result.map_err(|error| {
            AppError::infrastructure_with_source("Terminating the local terminal process tree failed", error)
        })?;
        drop(close_worker);

        let mut release_worker = tokio::time::timeout_at(deadline, self.release_worker.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the local PTY release owner lock"))?;
        if release_worker.is_some() {
            match join_native_worker_until(
                &mut release_worker,
                deadline,
                "Wait for the natural release owner of the ended client",
                "The natural local PTY release worker panicked",
            )
            .await
            {
                Ok(Ok(true)) => self.release_completed.store(true, Ordering::Release),
                Ok(Ok(false)) => self.release_unsupported.store(true, Ordering::Release),
                Ok(Err(error)) => {
                    return Err(AppError::infrastructure_with_source(
                        "The natural local PTY release owner failed",
                        error,
                    ));
                }
                Err(error) => return Err(error),
            }
        }
        drop(release_worker);

        let mut drain_worker = tokio::time::timeout_at(deadline, self.drain_worker.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the local PTY master drop owner lock"))?;
        if drain_worker.is_none() {
            let master = Arc::clone(&self.master);
            let native_worker = thread::Builder::new()
                .name("dustterm-pty-master-drop".to_owned())
                .spawn(move || {
                    let master = master
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .take();
                    drop(master);
                    Ok(())
                })
                .map_err(|error| {
                    AppError::infrastructure_with_source(
                        "Starting the local PTY master drop worker failed",
                        error,
                    )
                })?;
            *drain_worker = Some(native_worker);
        }
        match join_native_worker_until(
            &mut drain_worker,
            deadline,
            "Release the local PTY master",
            "The local PTY master drop worker panicked",
        )
        .await
        {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(AppError::infrastructure_with_source(
                "Releasing the local PTY master failed",
                error,
            )),
            Err(error) => Err(error),
        }
    }

    async fn wait_exit(&self) -> AppResult<SessionExitStatus> {
        let mut receiver = self.exit_receiver.clone();
        tracing::trace!(
            stage = "child_status",
            "waiting for local PTY child exit notification"
        );
        let status = loop {
            if let Some(status) = receiver.borrow().clone() {
                break status;
            }
            if receiver.changed().await.is_err() {
                break SessionExitStatus {
                    code: None,
                    signal: None,
                    success: false,
                };
            }
        };

        tracing::trace!(
            stage = "monitor_join",
            "local PTY child status arrived; joining workers"
        );
        let mut workers = self.workers.lock().await;
        let mut first_error = None;
        tracing::trace!(worker = "monitor", "joining local PTY blocking worker");
        let monitor_result = match workers.monitor.as_mut() {
            Some(monitor) => Some(monitor.await),
            None => None,
        };
        if let Some(result) = monitor_result {
            workers.monitor.take();
            match result {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    first_error.get_or_insert(error);
                }
                Err(error) => {
                    first_error.get_or_insert_with(|| io::Error::other(error.to_string()));
                }
            }
        }
        tracing::trace!(worker = "reader", "joining local PTY blocking worker");
        let reader_result = match workers.reader.as_mut() {
            Some(reader) => Some(reader.await),
            None => None,
        };
        if let Some(result) = reader_result {
            workers.reader.take();
            match result {
                Ok(Ok(stats)) => {
                    if stats.end_tail_discarded_bytes > 0 {
                        tracing::warn!(
                            bytes_read = stats.bytes_read,
                            bytes_queued = stats.bytes_queued,
                            end_tail_discarded_bytes = stats.end_tail_discarded_bytes,
                            "The end of the queue was dropped to finish draining the native output when the local PTY session ended"
                        );
                    }
                }
                Ok(Err(error)) => {
                    first_error.get_or_insert(error);
                }
                Err(error) => {
                    first_error.get_or_insert_with(|| io::Error::other(error.to_string()));
                }
            }
        }
        tracing::trace!(worker = "writer", "joining local PTY blocking worker");
        let writer_result = match workers.writer.as_mut() {
            Some(writer) => Some(writer.await),
            None => None,
        };
        if let Some(result) = writer_result {
            workers.writer.take();
            match result {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    first_error.get_or_insert(error);
                }
                Err(error) => {
                    first_error.get_or_insert_with(|| io::Error::other(error.to_string()));
                }
            }
        }
        if let Some(error) = first_error {
            return Err(AppError::infrastructure_with_source(
                "The blocking local PTY I/O worker failed",
                error,
            ));
        }
        let natural_deadline = *self
            .natural_exit_deadline
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !self.closing.load(Ordering::Acquire) {
            let deadline = natural_deadline
                .ok_or_else(|| AppError::conflict("The natural exit drain has no absolute deadline for the native exit"))?;
            if self.release_worker_lost.load(Ordering::Acquire) {
                return Err(AppError::infrastructure(
                    "The local PTY release worker ended unexpectedly; the resource state is unknown",
                ));
            }
            let mut release_worker = tokio::time::timeout_at(deadline, self.release_worker.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the local PTY release owner lock"))?;
            if release_worker.is_some() {
                match join_native_worker_until(
                    &mut release_worker,
                    deadline,
                    "Wait for the natural PTY release owner",
                    "The local PTY release worker panicked",
                )
                .await
                {
                    Ok(Ok(true)) => self.release_completed.store(true, Ordering::Release),
                    Ok(Ok(false)) => self.release_unsupported.store(true, Ordering::Release),
                    Ok(Err(error)) => {
                        return Err(AppError::infrastructure_with_source(
                            "The local PTY release worker failed",
                            error,
                        ));
                    }
                    Err(error) => {
                        if release_worker.is_none() {
                            self.release_worker_lost.store(true, Ordering::Release);
                        }
                        return Err(error);
                    }
                }
            }
            drop(release_worker);

            if self.drain_worker_lost.load(Ordering::Acquire) {
                return Err(AppError::infrastructure(
                    "The local PTY drain worker ended unexpectedly; the master cleanup state is unknown",
                ));
            }
            let mut drain_worker = tokio::time::timeout_at(deadline, self.drain_worker.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the local PTY drain owner lock"))?;
            let master_still_owned = self
                .master
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .is_some();
            if drain_worker.is_none() && master_still_owned {
                let master = Arc::clone(&self.master);
                let native_worker = thread::Builder::new()
                    .name("dustterm-pty-natural-drain".to_owned())
                    .spawn(move || {
                        let master = master
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .take();
                        drop(master);
                        Ok(())
                    })
                    .map_err(|error| {
                        AppError::infrastructure_with_source("Starting the local PTY drain owner failed", error)
                    })?;
                *drain_worker = Some(native_worker);
            }
            if drain_worker.is_some() {
                match join_native_worker_until(
                    &mut drain_worker,
                    deadline,
                    "Close the master after the local PTY reader drained",
                    "The local PTY drain worker panicked",
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Err(error) => {
                        if drain_worker.is_none() {
                            self.drain_worker_lost.store(true, Ordering::Release);
                        }
                        return Err(error);
                    }
                    Ok(Err(error)) => {
                        return Err(AppError::infrastructure_with_source(
                            "The local PTY drain worker failed",
                            error,
                        ));
                    }
                }
            }
        }
        Ok(status)
    }
}

#[cfg(test)]
#[path = "../tests/unit/local_pty_environment.rs"]
mod environment_tests;
