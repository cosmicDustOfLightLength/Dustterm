
use std::collections::BTreeMap;
#[cfg(windows)]
use std::ffi::OsStr;
use std::ffi::OsString;
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, ensure};
use dustterm_application::sessions::{SessionTransportControl, SessionTransportFactory};
use dustterm_domain::identity::SessionId;
use dustterm_domain::sessions::{
    LocalSessionTarget, SessionExitStatus, SessionTarget, TerminalSize,
};
use dustterm_infrastructure::local_pty::LocalPtySessionTransportFactory;
use dustterm_terminal::{TerminalEngine, TerminalLimits};
use tempfile::TempDir;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::task::JoinSet;
use tokio::time::{Instant, sleep, timeout_at};
use tokio_util::sync::CancellationToken;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, GetLastError, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

const TEST_DEADLINE: Duration = Duration::from_secs(300);
const CLOSE_DEADLINE: Duration = Duration::from_secs(12);
const ACTIVE_OUTPUT_THRESHOLD: u64 = 64 * 1024;
const OUTPUT_SAMPLE_LIMIT: usize = 16 * 1024;
const TERMINAL_COLUMNS: u16 = 100;
const TERMINAL_ROWS: u16 = 30;
const TERMINAL_READY_MARKER: &str = "DUSTTERM_TERMINAL_READY";
const STDOUT_LOAD_MARKER: &str = "DUSTTERM_STDOUT_LOAD";
const STDERR_LOAD_MARKER: &str = "DUSTTERM_STDERR_LOAD";
const OBSERVED_WINDOWS_DSR_QUERY: &[u8] = b"\x1b[6n";
const PARSER_REPLY_DEADLINE: Duration = Duration::from_secs(2);
const BACKPRESSURE_STABILITY_WINDOW: Duration = Duration::from_millis(100);
const CONCURRENT_CLOSE_COUNT: usize = 8;
const CREATE_CLOSE_CYCLE_COUNT: usize = 100;

static TEST_STARTED_AT: OnceLock<Instant> = OnceLock::new();

fn stage_diagnostic(
    stage: &str,
    event: &str,
    process_id: Option<u32>,
    details: impl std::fmt::Display,
) {
    let elapsed_ms = TEST_STARTED_AT
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis();
    eprintln!(
        "[local-pty-acceptance] elapsed_ms={elapsed_ms} stage={stage} event={event} pid={process_id:?} details={details}"
    );
}

struct IsolatedConfigRoot {
    _directory: TempDir,
    config_root: PathBuf,
}

impl IsolatedConfigRoot {
    fn create() -> Result<Self> {
        let directory = tempfile::Builder::new()
            .prefix("dustterm-local-pty-close-")
            .tempdir()
            .context("create PTY")?;
        let config_root = directory.path().join("config");
        std::fs::create_dir_all(&config_root).context("create PTY 2")?;
        Ok(Self {
            _directory: directory,
            config_root,
        })
    }

    fn path(&self) -> &std::path::Path {
        &self.config_root
    }
}

fn isolated_child_environment(config_root: &Path) -> BTreeMap<OsString, OsString> {
    BTreeMap::from([(
        OsString::from("DUSTTERM_CONFIG_ROOT"),
        config_root.as_os_str().to_owned(),
    )])
}

struct ProcessExitProbe {
    process_id: u32,
    #[cfg(windows)]
    handle: Option<OwnedHandle>,
}

impl ProcessExitProbe {
    fn capture(process_id: u32) -> Result<Self> {
        ensure!(process_id != 0, "PTY factory PID 0");

        #[cfg(windows)]
        {
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, process_id) };
            if handle.is_null() {
                let error = unsafe { GetLastError() };
                if error == ERROR_INVALID_PARAMETER {
                    return Ok(Self {
                        process_id,
                        handle: None,
                    });
                }
                return Err(anyhow!(
                    "PTY, pid={process_id}, win32_error={error}"
                ));
            }
            // SAFETY: OpenProcess returns a new HANDLE; OwnedHandle takes it and closes it once.
            let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
            Ok(Self {
                process_id,
                handle: Some(handle),
            })
        }

        #[cfg(unix)]
        Ok(Self { process_id })
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn is_running(&self) -> Result<bool> {
        #[cfg(windows)]
        {
            let Some(handle) = self.handle.as_ref() else {
                return Ok(false);
            };
            let result = unsafe { WaitForSingleObject(handle.as_raw_handle(), 0) };
            match result {
                WAIT_OBJECT_0 => Ok(false),
                WAIT_TIMEOUT => Ok(true),
                WAIT_FAILED => {
                    let error = unsafe { GetLastError() };
                    Err(anyhow!(
                        "PTY, pid={}, win32_error={error}",
                        self.process_id
                    ))
                }
                other => Err(anyhow!(
                    "Test PTY wait, pid={}, status={other}",
                    self.process_id
                )),
            }
        }

        #[cfg(unix)]
        process_is_running(self.process_id)
    }
}

struct OwnedPty {
    label: &'static str,
    process_id: u32,
    process_probe: Option<ProcessExitProbe>,
    control: Arc<dyn SessionTransportControl>,
    reader: Option<Pin<Box<dyn AsyncRead + Send + 'static>>>,
    writer: Option<Pin<Box<dyn AsyncWrite + Send + 'static>>>,
    close_started: Arc<AtomicBool>,
    closed: bool,
}

impl OwnedPty {
    fn process_probe(&self) -> Result<&ProcessExitProbe> {
        self.process_probe.as_ref().ok_or_else(|| {
            anyhow!(
                "{}, pid={}",
                self.label,
                self.process_id
            )
        })
    }

    fn take_process_probe(&mut self) -> Result<ProcessExitProbe> {
        self.process_probe.take().ok_or_else(|| {
            anyhow!(
                "{}, pid={}",
                self.label,
                self.process_id
            )
        })
    }

    fn take_reader(&mut self) -> Result<Pin<Box<dyn AsyncRead + Send + 'static>>> {
        self.reader.take().ok_or_else(|| {
            anyhow!(
                "{} of PTY reader, pid={}",
                self.label,
                self.process_id
            )
        })
    }

    async fn close_until(&mut self, deadline: Instant) -> Result<SessionExitStatus> {
        self.close_started.store(true, Ordering::Release);
        stage_diagnostic(self.label, "close.begin", Some(self.process_id), "request");
        let close_result = match timeout_at(deadline, self.control.close_until(deadline)).await {
            Ok(result) => result.map_err(|error| anyhow!("{error}")),
            Err(_) => Err(anyhow!(
                "{} close timed out,pid={}",
                self.label,
                self.process_id
            )),
        };
        stage_diagnostic(
            self.label,
            "close.end",
            Some(self.process_id),
            if close_result.is_ok() { "ok" } else { "error" },
        );

        drop(self.reader.take());
        drop(self.writer.take());

        stage_diagnostic(
            self.label,
            "wait_exit.begin",
            Some(self.process_id),
            "request",
        );
        let exit_result = match timeout_at(deadline, self.control.wait_exit()).await {
            Ok(Ok(status)) => Ok(status),
            Ok(Err(error)) => Err(anyhow!("{error}")),
            Err(_) => Err(anyhow!(
                "{} wait_exit timed out,pid={}",
                self.label,
                self.process_id
            )),
        };
        stage_diagnostic(
            self.label,
            "wait_exit.end",
            Some(self.process_id),
            if exit_result.is_ok() { "ok" } else { "error" },
        );

        match (close_result, exit_result) {
            (Ok(()), Ok(status)) => {
                self.closed = true;
                Ok(status)
            }
            (Err(close_error), Ok(_)) => Err(close_error.context(format!(
                "{}, pid={} 2",
                self.label, self.process_id
            ))),
            (Ok(()), Err(exit_error)) => Err(exit_error.context(format!(
                "{} worker, pid={}",
                self.label, self.process_id
            ))),
            (Err(close_error), Err(exit_error)) => Err(anyhow!(
                "{} close and wait_exit both failed,pid={};close={close_error:#};wait_exit={exit_error:#}",
                self.label,
                self.process_id
            )),
        }
    }
}

impl Drop for OwnedPty {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        eprintln!(
            "local PTY cleanup was not confirmed before owner drop: label={}, pid={}",
            self.label, self.process_id
        );
    }
}

async fn return_after_owned_cleanup<T>(probe: &mut OwnedPty, error: anyhow::Error) -> Result<T> {
    if probe.closed {
        return Err(error);
    }
    stage_diagnostic(
        probe.label,
        "failure_cleanup.begin",
        Some(probe.process_id),
        "bounded retry",
    );
    match probe.close_until(Instant::now() + CLOSE_DEADLINE).await {
        Ok(_) => {
            stage_diagnostic(
                probe.label,
                "failure_cleanup.end",
                Some(probe.process_id),
                "closed",
            );
            Err(error.context("PTY"))
        }
        Err(cleanup_error) => {
            stage_diagnostic(
                probe.label,
                "failure_cleanup.end",
                Some(probe.process_id),
                "unconfirmed",
            );
            Err(error.context(format!(
                "PTY: {cleanup_error:#}"
            )))
        }
    }
}

async fn close_all_owned(probes: &mut [OwnedPty]) -> Vec<String> {
    let mut failures = Vec::new();
    for probe in probes {
        if let Err(first_error) = probe.close_until(Instant::now() + CLOSE_DEADLINE).await
            && let Err(recovery_error) = probe.close_until(Instant::now() + CLOSE_DEADLINE).await
        {
            failures.push(format!(
                "pid={}: first={first_error:#}; recovery={recovery_error:#}",
                probe.process_id
            ));
        }
    }
    failures
}

fn stage_deadline(total_deadline: Instant, maximum: Duration) -> Instant {
    (Instant::now() + maximum).min(total_deadline)
}

async fn join_output_consumer(
    consumer: &mut tokio::task::JoinHandle<Result<OutputStats>>,
    deadline: Instant,
    label: &str,
    process_id: u32,
) -> Result<OutputStats> {
    stage_diagnostic(label, "consumer_join.begin", Some(process_id), "normal");
    match timeout_at(deadline, &mut *consumer).await {
        Ok(joined) => {
            stage_diagnostic(label, "consumer_join.end", Some(process_id), "completed");
            joined
                .context("consumer task")?
                .context("PTY 2")
        }
        Err(_) => {
            stage_diagnostic(
                label,
                "consumer_abort.begin",
                Some(process_id),
                "deadline elapsed",
            );
            consumer.abort();
            let join_deadline = Instant::now() + Duration::from_secs(2);
            let abort_join = timeout_at(join_deadline, &mut *consumer).await;
            stage_diagnostic(
                label,
                "consumer_abort.end",
                Some(process_id),
                if abort_join.is_ok() {
                    "joined within 2s"
                } else {
                    "join still pending after 2s"
                },
            );
            Err(anyhow!(
                "consumer task deadline; abort_join={}",
                if abort_join.is_ok() {
                    "completed"
                } else {
                    "pending"
                }
            ))
        }
    }
}

#[derive(Debug)]
struct OutputStats {
    bytes: u64,
    sample: Vec<u8>,
    parser_replies: usize,
}

#[derive(Debug)]
struct HandshakeStats {
    bytes: u64,
    sample: Vec<u8>,
    parser_replies: usize,
}

#[derive(Default)]
struct PtyOutputMarkerTracker {
    carry: Vec<u8>,
    terminal_ready_seen: bool,
    stdout_seen: bool,
    stderr_seen: bool,
    current_o_run: usize,
    current_e_run: usize,
    longest_o_run: usize,
    longest_e_run: usize,
}

impl PtyOutputMarkerTracker {
    fn observe(&mut self, chunk: &[u8]) {
        for byte in chunk {
            match byte {
                b'O' => {
                    self.current_o_run = self.current_o_run.saturating_add(1);
                    self.current_e_run = 0;
                    self.longest_o_run = self.longest_o_run.max(self.current_o_run);
                }
                b'E' => {
                    self.current_e_run = self.current_e_run.saturating_add(1);
                    self.current_o_run = 0;
                    self.longest_e_run = self.longest_e_run.max(self.current_e_run);
                }
                _ => {
                    self.current_o_run = 0;
                    self.current_e_run = 0;
                }
            }
        }
        if self.all_seen() {
            return;
        }
        let mut candidate = Vec::with_capacity(self.carry.len().saturating_add(chunk.len()));
        candidate.extend_from_slice(&self.carry);
        candidate.extend_from_slice(chunk);

        self.terminal_ready_seen |=
            contains_literal_bytes(&candidate, TERMINAL_READY_MARKER.as_bytes());
        self.stdout_seen |= contains_literal_bytes(&candidate, STDOUT_LOAD_MARKER.as_bytes());
        self.stderr_seen |= contains_literal_bytes(&candidate, STDERR_LOAD_MARKER.as_bytes());

        let carry_limit = TERMINAL_READY_MARKER
            .len()
            .max(STDOUT_LOAD_MARKER.len())
            .max(STDERR_LOAD_MARKER.len())
            .saturating_sub(1);
        let carry_length = candidate.len().min(carry_limit);
        self.carry.clear();
        self.carry
            .extend_from_slice(&candidate[candidate.len() - carry_length..]);
    }

    fn all_seen(&self) -> bool {
        self.terminal_ready_seen && self.stdout_seen && self.stderr_seen
    }
}

fn contains_literal_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

struct BackpressureTarget {
    target: LocalSessionTarget,
    progress_path: PathBuf,
    start_path: PathBuf,
}

fn create_terminal_engine() -> Result<TerminalEngine> {
    let size = terminal_size()?;
    TerminalEngine::new(SessionId::new(), size, TerminalLimits::default())
        .context("create PTY 3")
}

fn terminal_size() -> Result<TerminalSize> {
    TerminalSize::new(TERMINAL_COLUMNS, TERMINAL_ROWS, 0, 0).context("Test text")
}

fn flood_target(config_root: &Path) -> LocalSessionTarget {
    #[cfg(windows)]
    let (program, args) = (
        "powershell.exe",
        vec![
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::Out.WriteLine('DUSTTERM_TERMINAL_READY'); while ($true) { [Console]::Out.WriteLine('DUSTTERM_STDOUT_LOAD'); [Console]::Error.WriteLine('DUSTTERM_STDERR_LOAD') }",
        ],
    );
    #[cfg(unix)]
    let (program, args) = (
        "/bin/sh",
        vec![
            "-c",
            "printf 'DUSTTERM_TERMINAL_READY\\n'; while :; do printf 'DUSTTERM_STDOUT_LOAD\\n'; printf 'DUSTTERM_STDERR_LOAD\\n' >&2; done",
        ],
    );

    LocalSessionTarget {
        program: OsString::from(program),
        args: args.into_iter().map(OsString::from).collect(),
        working_directory: None,
        environment: isolated_child_environment(config_root),
    }
}

fn backpressure_target(config_root: &Path) -> Result<BackpressureTarget> {
    let progress_path = config_root.join("pty-backpressure-progress.txt");
    let start_path = config_root.join("pty-backpressure-start.signal");

    #[cfg(windows)]
    let target = {
        let command = r#"
$progressPath = $env:DUSTTERM_TEST_PROGRESS_PATH
$startPath = $env:DUSTTERM_TEST_START_PATH
[System.IO.File]::WriteAllText($progressPath, '0')
[Console]::Out.WriteLine('DUSTTERM_TERMINAL_READY')
[Console]::Out.WriteLine('DUSTTERM_STDOUT_LOAD')
[Console]::Out.Flush()
[Console]::Error.WriteLine('DUSTTERM_STDERR_LOAD')
[Console]::Error.Flush()
while (-not [System.IO.File]::Exists($startPath)) { Start-Sleep -Milliseconds 5 }
$payloadOut = ('O' * 4096) -join ''
$payloadErr = ('E' * 4096) -join ''
$count = 0
while ($true) {
    [Console]::Out.Write($payloadOut)
    [Console]::Out.WriteLine()
    [Console]::Out.Flush()
    $count += 4096
    [System.IO.File]::WriteAllText($progressPath, [string]$count)
    [Console]::Error.Write($payloadErr)
    [Console]::Error.WriteLine()
    [Console]::Error.Flush()
    $count += 4096
    [System.IO.File]::WriteAllText($progressPath, [string]$count)
}
"#;
        let program = backpressure_test_shell_program()?;
        let mut environment = isolated_child_environment(config_root);
        environment.insert(
            OsString::from("DUSTTERM_TEST_PROGRESS_PATH"),
            progress_path.as_os_str().to_owned(),
        );
        environment.insert(
            OsString::from("DUSTTERM_TEST_START_PATH"),
            start_path.as_os_str().to_owned(),
        );
        LocalSessionTarget {
            program,
            args: [
                OsString::from("-NoLogo"),
                OsString::from("-NoProfile"),
                OsString::from("-NonInteractive"),
                OsString::from("-Command"),
                OsString::from(command),
            ]
            .into_iter()
            .collect(),
            working_directory: None,
            environment,
        }
    };
    #[cfg(unix)]
    let target = LocalSessionTarget {
        program: OsString::from("/bin/sh"),
        args: [
            OsString::from("-c"),
            OsString::from(
                "progress_path=$1; start_path=$2; printf '0' > \"$progress_path\"; printf 'DUSTTERM_TERMINAL_READY\\n'; printf 'DUSTTERM_STDOUT_LOAD\\n'; printf 'DUSTTERM_STDERR_LOAD\\n' >&2; while [ ! -e \"$start_path\" ]; do sleep 0.01; done; count=0; payload_out=$(printf '%4096s' '' | tr ' ' O); payload_err=$(printf '%4096s' '' | tr ' ' E); while :; do printf '%s\\n' \"$payload_out\"; count=$((count + 4096)); printf '%s' \"$count\" > \"$progress_path\"; printf '%s\\n' \"$payload_err\" >&2; count=$((count + 4096)); printf '%s' \"$count\" > \"$progress_path\"; done",
            ),
            OsString::from("dustterm-pty-backpressure"),
            progress_path.as_os_str().to_owned(),
            start_path.as_os_str().to_owned(),
        ]
        .into_iter()
        .collect(),
        working_directory: None,
        environment: isolated_child_environment(config_root),
    };

    Ok(BackpressureTarget {
        target,
        progress_path,
        start_path,
    })
}

#[cfg(windows)]
fn backpressure_test_shell_program() -> Result<OsString> {
    let Some(selection) = std::env::var_os("DUSTTERM_PTY_TEST_SHELL") else {
        return Ok(OsString::from("powershell.exe"));
    };

    if selection.as_os_str() == OsStr::new("powershell")
        || selection.as_os_str() == OsStr::new("powershell.exe")
    {
        return Ok(OsString::from("powershell.exe"));
    }
    if selection.as_os_str() == OsStr::new("pwsh")
        || selection.as_os_str() == OsStr::new("pwsh.exe")
    {
        return Err(anyhow!(
            "DUSTTERM_PTY_TEST_SHELL of pwsh pwsh.exe"
        ));
    }

    let executable = PathBuf::from(selection);
    ensure!(
        executable.is_absolute(),
        "DUSTTERM_PTY_TEST_SHELL powershell.exe() powershell.exe/pwsh.exe"
    );
    ensure!(
        executable.is_file(),
        "DUSTTERM_PTY_TEST_SHELL 2"
    );
    let file_name = executable
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| anyhow!("DUSTTERM_PTY_TEST_SHELL 3"))?;
    ensure!(
        file_name.eq_ignore_ascii_case("powershell.exe")
            || file_name.eq_ignore_ascii_case("pwsh.exe"),
        "DUSTTERM_PTY_TEST_SHELL powershell.exe pwsh.exe"
    );
    Ok(executable.into_os_string())
}

fn idle_target(config_root: &Path) -> LocalSessionTarget {
    #[cfg(windows)]
    let (program, args) = (
        "powershell.exe",
        vec![
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "Start-Sleep -Seconds 120",
        ],
    );
    #[cfg(unix)]
    let (program, args) = ("/bin/sh", vec!["-c", "exec sleep 120"]);

    LocalSessionTarget {
        program: OsString::from(program),
        args: args.into_iter().map(OsString::from).collect(),
        working_directory: None,
        environment: isolated_child_environment(config_root),
    }
}

async fn open_owned_pty(
    factory: &LocalPtySessionTransportFactory,
    label: &'static str,
    target: LocalSessionTarget,
) -> Result<OwnedPty> {
    let size = terminal_size()?;
    stage_diagnostic(label, "open.begin", None, "factory.open");
    let transport = match factory
        .open(
            &SessionTarget::Local(target),
            size,
            CancellationToken::new(),
        )
        .await
    {
        Ok(transport) => {
            stage_diagnostic(label, "open.end", transport.process_id, "ok");
            transport
        }
        Err(error) => {
            stage_diagnostic(label, "open.end", None, "error");
            let (primary, cleanup) = error.into_parts();
            let mut cleanup_failure = None;
            if let Some(cleanup) = cleanup {
                let deadline = Instant::now() + CLOSE_DEADLINE;
                let first = timeout_at(deadline, cleanup.close_until(deadline)).await;
                if !matches!(&first, Ok(Ok(()))) {
                    let recovery_deadline = Instant::now() + CLOSE_DEADLINE;
                    let recovery =
                        timeout_at(recovery_deadline, cleanup.close_until(recovery_deadline)).await;
                    if !matches!(&recovery, Ok(Ok(()))) {
                        cleanup_failure = Some(format!(
                            "{label} open cleanup not cleaned up: first={first:?}; recovery={recovery:?}"
                        ));
                    }
                }
            }
            let primary: anyhow::Error = primary.into();
            let primary = primary.context(format!("open {label} PTY"));
            return Err(match cleanup_failure {
                Some(cleanup_error) => primary.context(cleanup_error),
                None => primary,
            });
        }
    };
    let Some(process_id) = transport.process_id else {
        let (reader, writer, control) = (transport.reader, transport.writer, transport.control);
        let deadline = Instant::now() + CLOSE_DEADLINE;
        let first_close = timeout_at(deadline, control.close_until(deadline)).await;
        drop(reader);
        drop(writer);
        let first_exit = timeout_at(deadline, control.wait_exit()).await;
        let (recovery_close, recovery_exit) = if matches!(&first_close, Ok(Ok(())))
            && matches!(&first_exit, Ok(Ok(_)))
        {
            (None, None)
        } else {
            let recovery_deadline = Instant::now() + CLOSE_DEADLINE;
            let close = timeout_at(recovery_deadline, control.close_until(recovery_deadline)).await;
            let exit = timeout_at(recovery_deadline, control.wait_exit()).await;
            (Some(close), Some(exit))
        };
        let recovered = recovery_close
            .as_ref()
            .is_some_and(|result| matches!(result, Ok(Ok(()))))
            && recovery_exit
                .as_ref()
                .is_some_and(|result| matches!(result, Ok(Ok(_))));
        ensure!(
            (matches!(&first_close, Ok(Ok(()))) && matches!(&first_exit, Ok(Ok(_)))) || recovered,
            "{label} PTY pid: close={first_close:?}, wait_exit={first_exit:?}, recovery_close={recovery_close:?}, recovery_exit={recovery_exit:?}"
        );
        return Err(anyhow!("{label} PTY child pid"));
    };
    let mut probe = OwnedPty {
        label,
        process_id,
        process_probe: None,
        control: Arc::clone(&transport.control),
        reader: Some(transport.reader),
        writer: Some(transport.writer),
        close_started: Arc::new(AtomicBool::new(false)),
        closed: false,
    };
    match ProcessExitProbe::capture(process_id) {
        Ok(process_probe) => {
            probe.process_probe = Some(process_probe);
            Ok(probe)
        }
        Err(error) => {
            return_after_owned_cleanup(&mut probe, error.context("PTY 3"))
                .await
        }
    }
}

async fn consume_terminal_output(
    mut reader: Pin<Box<dyn AsyncRead + Send + 'static>>,
    mut writer: Pin<Box<dyn AsyncWrite + Send + 'static>>,
    byte_count: Arc<AtomicU64>,
    close_started: Arc<AtomicBool>,
    mut engine: TerminalEngine,
    label: &'static str,
    process_id: u32,
) -> Result<OutputStats> {
    stage_diagnostic(
        label,
        "reader.begin",
        Some(process_id),
        "consume PTY output",
    );
    let mut buffer = [0_u8; 16 * 1024];
    let mut bytes = 0_u64;
    let mut sample = Vec::with_capacity(OUTPUT_SAMPLE_LIMIT);
    let mut parser_replies = 0_usize;
    let mut first_read = true;
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(read) => read,
            Err(error) => {
                stage_diagnostic(
                    label,
                    "reader.error",
                    Some(process_id),
                    format!("bytes={bytes}"),
                );
                return Err(error).context("PTY 4");
            }
        };
        if first_read {
            first_read = false;
            stage_diagnostic(
                label,
                "reader.first_read.end",
                Some(process_id),
                format!("bytes={read}"),
            );
        }
        if read == 0 {
            break;
        }

        let output = engine.process_output(&buffer[..read]);
        for response in output.pty_writes {
            let write_result = match timeout_at(
                Instant::now() + PARSER_REPLY_DEADLINE,
                writer.as_mut().write_all(&response),
            )
            .await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(anyhow!(error).context("parser")),
                Err(_) => Err(anyhow!("parser 2")),
            };
            if let Err(error) = write_result {
                if close_started.load(Ordering::Acquire) {
                    break;
                }
                return Err(error);
            }
            parser_replies = parser_replies.saturating_add(1);
        }

        bytes = bytes.saturating_add(read as u64);
        byte_count.fetch_add(read as u64, Ordering::Release);
        let remaining = OUTPUT_SAMPLE_LIMIT.saturating_sub(sample.len());
        sample.extend_from_slice(&buffer[..read.min(remaining)]);
    }
    stage_diagnostic(
        label,
        "reader.end",
        Some(process_id),
        format!("bytes={bytes} parser_replies={parser_replies}"),
    );
    Ok(OutputStats {
        bytes,
        sample,
        parser_replies,
    })
}

async fn wait_for_output_bytes(counter: &AtomicU64, minimum: u64, deadline: Instant) -> Result<()> {
    match timeout_at(deadline, async {
        while counter.load(Ordering::Acquire) < minimum {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    {
        Ok(()) => Ok(()),
        Err(_) => Err(anyhow!(
            "PTY deadline {minimum}; consumer_actual_bytes={}",
            counter.load(Ordering::Acquire)
        )),
    }
}

fn format_output_prefix(sample: &[u8]) -> (String, String) {
    let prefix = &sample[..sample.len().min(128)];
    let escaped = String::from_utf8_lossy(prefix).escape_debug().to_string();
    let hexadecimal = prefix
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<_>>()
        .join(" ");
    (escaped, hexadecimal)
}

fn observed_device_status_query(sample: &[u8]) -> bool {
    sample
        .windows(OBSERVED_WINDOWS_DSR_QUERY.len())
        .any(|window| window == OBSERVED_WINDOWS_DSR_QUERY)
}

async fn answer_terminal_queries_until_ready(
    reader: &mut Pin<Box<dyn AsyncRead + Send + 'static>>,
    writer: &mut Pin<Box<dyn AsyncWrite + Send + 'static>>,
    engine: &mut TerminalEngine,
    deadline: Instant,
) -> Result<HandshakeStats> {
    let mut buffer = [0_u8; 16 * 1024];
    let mut bytes = 0_u64;
    let mut sample = Vec::with_capacity(OUTPUT_SAMPLE_LIMIT);
    let mut parser_replies = 0_usize;
    let mut markers = PtyOutputMarkerTracker::default();
    let mut iteration = 0_usize;

    loop {
        if Instant::now() >= deadline {
            stage_diagnostic(
                "backpressure-handshake",
                "deadline.expired",
                None,
                format!("point=before-read iteration={iteration} bytes={bytes}"),
            );
            return Err(handshake_deadline_error(
                "before-read",
                iteration,
                bytes,
                parser_replies,
                &markers,
                &sample,
            ));
        }

        let trace_iteration = iteration < 8 || iteration.is_power_of_two();
        if trace_iteration {
            stage_diagnostic(
                "backpressure-handshake",
                "read.begin",
                None,
                format!("iteration={iteration} bytes={bytes}"),
            );
        }
        let read_result = timeout_at(deadline, reader.as_mut().read(&mut buffer)).await;
        let read = match read_result {
            Ok(Ok(read)) => {
                if trace_iteration {
                    stage_diagnostic(
                        "backpressure-handshake",
                        "read.end",
                        None,
                        format!("iteration={iteration} bytes={read}"),
                    );
                }
                read
            }
            Ok(Err(error)) => {
                if trace_iteration {
                    stage_diagnostic(
                        "backpressure-handshake",
                        "read.end",
                        None,
                        format!("iteration={iteration} result=error kind={:?}", error.kind()),
                    );
                }
                return Err(error).context("PTY 5");
            }
            Err(_) => {
                stage_diagnostic(
                    "backpressure-handshake",
                    "read.end",
                    None,
                    format!("iteration={iteration} result=timeout"),
                );
                return Err(handshake_deadline_error(
                    "reader-read-pending",
                    iteration,
                    bytes,
                    parser_replies,
                    &markers,
                    &sample,
                ));
            }
        };
        ensure!(
            read > 0,
            "PTY; bytes={bytes}, parser_replies={parser_replies}"
        );
        markers.observe(&buffer[..read]);

        if trace_iteration {
            stage_diagnostic(
                "backpressure-handshake",
                "process_output.begin",
                None,
                format!("iteration={iteration} bytes={read}"),
            );
        }
        let output = engine.process_output(&buffer[..read]);
        if trace_iteration {
            stage_diagnostic(
                "backpressure-handshake",
                "process_output.end",
                None,
                format!(
                    "iteration={iteration} parser_replies={}",
                    output.pty_writes.len()
                ),
            );
        }
        parser_replies = parser_replies.saturating_add(output.pty_writes.len());

        for (reply_index, response) in output.pty_writes.into_iter().enumerate() {
            if Instant::now() >= deadline {
                stage_diagnostic(
                    "backpressure-handshake",
                    "deadline.expired",
                    None,
                    format!("point=before-reply iteration={iteration} reply={reply_index}"),
                );
                return Err(handshake_deadline_error(
                    "before-parser-reply",
                    iteration,
                    bytes,
                    parser_replies,
                    &markers,
                    &sample,
                ));
            }
            let trace_reply = trace_iteration && reply_index == 0;
            if trace_reply {
                stage_diagnostic(
                    "backpressure-handshake",
                    "reply.begin",
                    None,
                    format!(
                        "iteration={iteration} reply={reply_index} bytes={}",
                        response.len()
                    ),
                );
            }
            let write_result = timeout_at(deadline, writer.as_mut().write_all(&response)).await;
            match write_result {
                Ok(Ok(())) => {
                    if trace_reply {
                        stage_diagnostic(
                            "backpressure-handshake",
                            "reply.end",
                            None,
                            format!("iteration={iteration} reply={reply_index} result=ok"),
                        );
                    }
                }
                Ok(Err(error)) => {
                    if trace_reply {
                        stage_diagnostic(
                            "backpressure-handshake",
                            "reply.end",
                            None,
                            format!(
                                "iteration={iteration} reply={reply_index} result=error kind={:?}",
                                error.kind()
                            ),
                        );
                    }
                    return Err(error).context("PTY 6");
                }
                Err(_) => {
                    stage_diagnostic(
                        "backpressure-handshake",
                        "reply.end",
                        None,
                        format!("iteration={iteration} reply={reply_index} result=timeout"),
                    );
                    return Err(handshake_deadline_error(
                        "parser-reply-pending",
                        iteration,
                        bytes,
                        parser_replies,
                        &markers,
                        &sample,
                    ));
                }
            }
        }

        bytes = bytes.saturating_add(read as u64);
        let remaining = OUTPUT_SAMPLE_LIMIT.saturating_sub(sample.len());
        sample.extend_from_slice(&buffer[..read.min(remaining)]);
        if trace_iteration {
            stage_diagnostic(
                "backpressure-handshake",
                "markers.observed",
                None,
                format!(
                    "iteration={iteration} ready={} stdout={} stderr={}",
                    markers.terminal_ready_seen, markers.stdout_seen, markers.stderr_seen
                ),
            );
        }
        if markers.all_seen() {
            if Instant::now() >= deadline {
                stage_diagnostic(
                    "backpressure-handshake",
                    "deadline.expired",
                    None,
                    format!("point=before-ready iteration={iteration} bytes={bytes}"),
                );
                return Err(handshake_deadline_error(
                    "before-ready-return",
                    iteration,
                    bytes,
                    parser_replies,
                    &markers,
                    &sample,
                ));
            }
            if observed_device_status_query(&sample) {
                ensure!(
                    parser_replies > 0,
                    "DSR, parser PTY; bytes={bytes}"
                );
            }
            return Ok(HandshakeStats {
                bytes,
                sample,
                parser_replies,
            });
        }
        iteration = iteration.saturating_add(1);
    }
}

fn handshake_deadline_error(
    stage: &str,
    iteration: usize,
    bytes: u64,
    parser_replies: usize,
    markers: &PtyOutputMarkerTracker,
    sample: &[u8],
) -> anyhow::Error {
    let (escaped, hexadecimal) = format_output_prefix(sample);
    anyhow!(
        "PTY 15s deadline; stage={stage}, iterations={iteration}, bytes={bytes}, parser_replies={parser_replies}, markers=ready:{}, stdout:{}, stderr:{}, longest_payload_runs=O:{}, E:{}, prefix_escaped={escaped:?}, prefix_hex={hexadecimal}",
        markers.terminal_ready_seen,
        markers.stdout_seen,
        markers.stderr_seen,
        markers.longest_o_run,
        markers.longest_e_run
    )
}

fn read_backpressure_progress(path: &Path) -> Result<Option<u64>> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::PermissionDenied
                    | std::io::ErrorKind::WouldBlock
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error).context("child"),
    };
    Ok(content.trim().parse().ok())
}

async fn sample_backpressure_progress(path: &Path, deadline: Instant) -> Result<Option<u64>> {
    loop {
        if let Some(progress) = read_backpressure_progress(path)? {
            return Ok(Some(progress));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        sleep(Duration::from_millis(10)).await;
    }
}

async fn consume_until_backpressure_releases(
    reader: &mut Pin<Box<dyn AsyncRead + Send + 'static>>,
    writer: &mut Pin<Box<dyn AsyncWrite + Send + 'static>>,
    engine: &mut TerminalEngine,
    progress_path: &Path,
    stalled_progress: u64,
    deadline: Instant,
) -> Result<(OutputStats, u64)> {
    let progress_before_read = read_backpressure_progress(progress_path)?
        .ok_or_else(|| anyhow!("producer"))?;
    ensure!(
        progress_before_read == stalled_progress,
        "producer; expected={stalled_progress}, actual={progress_before_read}"
    );
    let mut buffer = [0_u8; 16 * 1024];
    let mut bytes = 0_u64;
    let mut sample = Vec::with_capacity(OUTPUT_SAMPLE_LIMIT);
    let mut parser_replies = 0_usize;
    let mut progress_advanced_after_read = false;

    loop {
        ensure!(
            Instant::now() < deadline,
            "PTY producer"
        );
        let read = timeout_at(deadline, reader.as_mut().read(&mut buffer))
            .await
            .map_err(|_| anyhow!("PTY consumer deadline"))?
            .context("PTY 7")?;
        ensure!(read > 0, "PTY 8");

        let output = engine.process_output(&buffer[..read]);
        parser_replies = parser_replies.saturating_add(output.pty_writes.len());
        for response in output.pty_writes {
            timeout_at(deadline, writer.as_mut().write_all(&response))
                .await
                .map_err(|_| anyhow!("deadline 2"))?
                .context("Test text 2")?;
        }

        bytes = bytes.saturating_add(read as u64);
        let remaining = OUTPUT_SAMPLE_LIMIT.saturating_sub(sample.len());
        sample.extend_from_slice(&buffer[..read.min(remaining)]);
        let Some(progress) = read_backpressure_progress(progress_path)? else {
            continue;
        };
        progress_advanced_after_read |= progress > stalled_progress;
        if progress_advanced_after_read
            && progress >= ACTIVE_OUTPUT_THRESHOLD
            && bytes >= ACTIVE_OUTPUT_THRESHOLD
        {
            if observed_device_status_query(&sample) {
                ensure!(
                    parser_replies > 0,
                    "DSR, parser PTY"
                );
            }
            return Ok((
                OutputStats {
                    bytes,
                    sample,
                    parser_replies,
                },
                progress,
            ));
        }
    }
}

#[cfg(unix)]
fn process_is_running(process_id: u32) -> Result<bool> {
    let pid = process_id.to_string();
    let output = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid])
        .output()
        .context("ps 2")?;
    ensure!(
        output.status.success() || output.status.code() == Some(1),
        "ps query failed: {process_id}"
    );
    let state = String::from_utf8_lossy(&output.stdout);
    Ok(!state.trim().is_empty() && !state.trim_start().starts_with('Z'))
}

async fn wait_for_process_exit(
    label: &'static str,
    process_probe: &ProcessExitProbe,
    deadline: Instant,
) -> Result<()> {
    let process_id = process_probe.process_id;
    stage_diagnostic(
        label,
        "process_exit.begin",
        Some(process_id),
        "poll child state",
    );
    let result = timeout_at(deadline, async {
        loop {
            if !process_is_running_until(process_probe, deadline).await? {
                return Ok::<(), anyhow::Error>(());
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .with_context(|| format!("{label}, pid={process_id}"))
    .and_then(|result| result);
    stage_diagnostic(
        label,
        "process_exit.end",
        Some(process_id),
        if result.is_ok() {
            "exited"
        } else {
            "pending or error"
        },
    );
    result
}

#[cfg(windows)]
async fn process_is_running_until(
    process_probe: &ProcessExitProbe,
    deadline: Instant,
) -> Result<bool> {
    ensure!(
        Instant::now() < deadline,
        "PID deadline"
    );
    process_probe.is_running()
}

#[cfg(unix)]
async fn process_is_running_until(
    process_probe: &ProcessExitProbe,
    deadline: Instant,
) -> Result<bool> {
    let process_id = process_probe.process_id;
    timeout_at(
        deadline,
        tokio::task::spawn_blocking(move || process_is_running(process_id)),
    )
    .await
    .context("PID")?
    .context("Test PID")?
}

async fn close_during_consumed_output(
    factory: &LocalPtySessionTransportFactory,
    config_root: &Path,
    total_deadline: Instant,
) -> Result<()> {
    stage_diagnostic(
        "continuous-output",
        "scenario.begin",
        None,
        format!("minimum_bytes={ACTIVE_OUTPUT_THRESHOLD}"),
    );
    ensure!(
        Instant::now() < total_deadline,
        "deadline 3"
    );
    let mut probe = open_owned_pty(factory, "continuous-output", flood_target(config_root)).await?;
    let process_id = probe.process_id;
    let engine = match create_terminal_engine() {
        Ok(engine) => engine,
        Err(error) => return return_after_owned_cleanup(&mut probe, error).await,
    };
    let counter = Arc::new(AtomicU64::new(0));
    let reader = match probe.take_reader() {
        Ok(reader) => reader,
        Err(error) => return return_after_owned_cleanup(&mut probe, error).await,
    };
    let writer = match probe.writer.take() {
        Some(writer) => writer,
        None => {
            return return_after_owned_cleanup(
                &mut probe,
                anyhow!("PTY writer, pid={process_id}"),
            )
            .await;
        }
    };
    let mut consumer = tokio::spawn(consume_terminal_output(
        reader,
        writer,
        Arc::clone(&counter),
        Arc::clone(&probe.close_started),
        engine,
        "continuous-output",
        process_id,
    ));
    stage_diagnostic(
        "continuous-output",
        "output_threshold.begin",
        Some(process_id),
        format!("minimum_bytes={ACTIVE_OUTPUT_THRESHOLD}"),
    );
    let output_deadline = stage_deadline(total_deadline, Duration::from_secs(15));
    let output_result =
        wait_for_output_bytes(&counter, ACTIVE_OUTPUT_THRESHOLD, output_deadline).await;
    stage_diagnostic(
        "continuous-output",
        "output_threshold.end",
        Some(process_id),
        format!(
            "bytes={} result={}",
            counter.load(Ordering::Acquire),
            if output_result.is_ok() { "ok" } else { "error" }
        ),
    );
    let child_alive_before_close = if output_result.is_err() {
        Some(match probe.process_probe() {
            Ok(process_probe) => {
                process_is_running_until(
                    process_probe,
                    stage_deadline(total_deadline, Duration::from_secs(3)),
                )
                .await
            }
            Err(error) => Err(error),
        })
    } else {
        None
    };

    let close_deadline = stage_deadline(total_deadline, CLOSE_DEADLINE);
    stage_diagnostic(
        "continuous-output",
        "close_sequence.begin",
        Some(process_id),
        "first close",
    );
    let first_close = probe.close_until(close_deadline).await;
    let close_and_wait_result = match first_close {
        Ok(status) => Ok(status),
        Err(error) => match probe.close_until(Instant::now() + CLOSE_DEADLINE).await {
            Ok(_) => Err(error.context("Test text 3")),
            Err(cleanup_error) => {
                Err(error.context(format!("Test text {cleanup_error:#}")))
            }
        },
    };
    let child_alive_after_close = if output_result.is_err() {
        Some(match probe.process_probe() {
            Ok(process_probe) => {
                process_is_running_until(
                    process_probe,
                    stage_deadline(total_deadline, Duration::from_secs(3)),
                )
                .await
            }
            Err(error) => Err(error),
        })
    } else {
        None
    };
    let consumer_result = join_output_consumer(
        &mut consumer,
        Instant::now() + CLOSE_DEADLINE,
        "continuous-output",
        process_id,
    )
    .await;
    stage_diagnostic(
        "continuous-output",
        "close_sequence.end",
        Some(process_id),
        format!(
            "close={} consumer={}",
            if close_and_wait_result.is_ok() {
                "ok"
            } else {
                "error"
            },
            if consumer_result.is_ok() {
                "joined"
            } else {
                "error"
            }
        ),
    );

    let result = async {
        if let Err(output_error) = output_result {
            let (prefix_escaped, prefix_hex) = match consumer_result.as_ref() {
                Ok(stats) => format_output_prefix(&stats.sample),
                Err(_) => ("<consumer-unavailable>".to_owned(), "<consumer-unavailable>".to_owned()),
            };
            let output_bytes = consumer_result
                .as_ref()
                .map(|stats| stats.bytes)
                .unwrap_or_else(|_| counter.load(Ordering::Acquire));
            let parser_replies = consumer_result
                .as_ref()
                .map(|stats| stats.parser_replies)
                .unwrap_or_default();
            let child_state = match child_alive_before_close.as_ref() {
                Some(Ok(alive)) => format!("alive={alive}"),
                Some(Err(error)) => format!("unavailable={error:#}"),
                None => "not-queried".to_owned(),
            };
            let child_after_close_state = match child_alive_after_close.as_ref() {
                Some(Ok(alive)) => format!("alive={alive}"),
                Some(Err(error)) => format!("unavailable={error:#}"),
                None => "not-queried".to_owned(),
            };
            let consumer_state = match consumer_result.as_ref() {
                Ok(_) => "joined".to_owned(),
                Err(error) => format!("failed={error:#}"),
            };
            return Err(output_error.context(format!(
                "PTY: consumer_bytes_after_close={output_bytes}, parser_replies={parser_replies}, child_before_close={child_state}, child_after_close={child_after_close_state}, prefix_escaped={prefix_escaped:?}, prefix_hex={prefix_hex}, close_and_wait={close_and_wait_result:?}, consumer={consumer_state}"
            )));
        }
        let stats = consumer_result?;
        let sample = String::from_utf8_lossy(&stats.sample);
        ensure!(
            stats.bytes >= ACTIVE_OUTPUT_THRESHOLD,
            "continuous output too few samples: label={}, pid={}, bytes={}",
            probe.label,
            process_id,
            stats.bytes
        );
        if observed_device_status_query(&stats.sample) {
            ensure!(
                stats.parser_replies > 0,
                "PTY DSR, parser: label={}, pid={}, bytes={}",
                probe.label,
                process_id,
                stats.bytes
            );
        }
        ensure!(
            sample.contains(TERMINAL_READY_MARKER)
                && sample.contains("DUSTTERM_STDOUT_LOAD")
                && sample.contains("DUSTTERM_STDERR_LOAD"),
            "PTY stdout/stderr: label={}, pid={}, bytes={}",
            probe.label,
            process_id,
            stats.bytes
        );
        close_and_wait_result.with_context(|| format!("PTY, pid={process_id}"))?;
        wait_for_process_exit(
            "continuous-output",
            probe.process_probe()?,
            stage_deadline(total_deadline, Duration::from_secs(5)),
        )
        .await
    }
    .await;
    stage_diagnostic(
        "continuous-output",
        "scenario.end",
        Some(process_id),
        if result.is_ok() { "ok" } else { "error" },
    );
    match result {
        Ok(()) => Ok(()),
        Err(error) => return_after_owned_cleanup(&mut probe, error).await,
    }
}

async fn close_with_output_consumer_backpressure(
    factory: &LocalPtySessionTransportFactory,
    config_root: &Path,
    total_deadline: Instant,
) -> Result<()> {
    stage_diagnostic(
        "backpressure",
        "scenario.begin",
        None,
        "hold reader then close",
    );
    ensure!(
        Instant::now() < total_deadline,
        "deadline 4"
    );
    let target = backpressure_target(config_root)?;
    let progress_path = target.progress_path.clone();
    let start_path = target.start_path.clone();
    let mut probe = open_owned_pty(factory, "backpressured-output", target.target).await?;
    let process_id = probe.process_id;
    stage_diagnostic(
        "backpressure",
        "handshake.begin",
        Some(process_id),
        "answer terminal queries",
    );
    stage_diagnostic(
        "backpressure",
        "engine_create.begin",
        Some(process_id),
        "create terminal parser before consuming output",
    );
    let engine_result = create_terminal_engine();
    stage_diagnostic(
        "backpressure",
        "engine_create.end",
        Some(process_id),
        if engine_result.is_ok() { "ok" } else { "error" },
    );
    let mut engine = match engine_result {
        Ok(engine) => engine,
        Err(error) => {
            stage_diagnostic(
                "backpressure",
                "handshake.end",
                Some(process_id),
                "terminal engine creation error",
            );
            return return_after_owned_cleanup(&mut probe, error).await;
        }
    };
    let handshake_result = match (probe.reader.as_mut(), probe.writer.as_mut()) {
        (Some(reader), Some(writer)) => {
            answer_terminal_queries_until_ready(
                reader,
                writer,
                &mut engine,
                stage_deadline(total_deadline, Duration::from_secs(15)),
            )
            .await
        }
        _ => Err(anyhow!("PTY, pid={process_id} 2")),
    };
    let handshake = match handshake_result {
        Ok(handshake) => {
            stage_diagnostic(
                "backpressure",
                "handshake.end",
                Some(process_id),
                format!(
                    "bytes={} parser_replies={}",
                    handshake.bytes, handshake.parser_replies
                ),
            );
            handshake
        }
        Err(error) => {
            stage_diagnostic(
                "backpressure",
                "handshake.end",
                Some(process_id),
                "result=error",
            );
            let progress_at_failure = read_backpressure_progress(&progress_path).ok().flatten();
            let error = error.context(format!(
                "child payload ={progress_at_failure:?}"
            ));
            return return_after_owned_cleanup(&mut probe, error).await;
        }
    };
    stage_diagnostic(
        "backpressure",
        "progress_before_start.begin",
        Some(process_id),
        "verify producer is still gated",
    );
    let progress_before_start = sample_backpressure_progress(
        &progress_path,
        stage_deadline(total_deadline, Duration::from_millis(250)),
    )
    .await;
    stage_diagnostic(
        "backpressure",
        "progress_before_start.end",
        Some(process_id),
        format!(
            "value={:?}",
            progress_before_start.as_ref().ok().and_then(|value| *value)
        ),
    );
    let progress_before_start = match progress_before_start {
        Ok(Some(progress)) if progress == 0 => progress,
        Ok(Some(progress)) => {
            return return_after_owned_cleanup(
                &mut probe,
                anyhow!("producer start gate; progress={progress}"),
            )
            .await;
        }
        Ok(None) => {
            return return_after_owned_cleanup(
                &mut probe,
                anyhow!("producer, start gate"),
            )
            .await;
        }
        Err(error) => return return_after_owned_cleanup(&mut probe, error).await,
    };

    stage_diagnostic(
        "backpressure",
        "start_gate.release.begin",
        Some(process_id),
        "allow the two-stream producer to start",
    );
    if let Err(error) = std::fs::write(&start_path, b"start") {
        return return_after_owned_cleanup(
            &mut probe,
            anyhow!(error).context("producer gate"),
        )
        .await;
    }
    stage_diagnostic(
        "backpressure",
        "start_gate.release.end",
        Some(process_id),
        "released",
    );

    let pause_deadline = stage_deadline(total_deadline, Duration::from_millis(1_500));
    stage_diagnostic(
        "backpressure",
        "consumer_pause_1.begin",
        Some(process_id),
        "1.5s no reader after producer gate",
    );
    let pause_result = if Instant::now() < total_deadline {
        timeout_at(pause_deadline, sleep(Duration::from_millis(1_500)))
            .await
            .map_err(|_| anyhow!("deadline 5"))
    } else {
        Err(anyhow!("deadline 6"))
    };
    stage_diagnostic(
        "backpressure",
        "consumer_pause_1.end",
        Some(process_id),
        if pause_result.is_ok() {
            "completed"
        } else {
            "deadline"
        },
    );
    let progress_after_pause_1 = sample_backpressure_progress(
        &progress_path,
        stage_deadline(total_deadline, Duration::from_millis(250)),
    )
    .await;
    stage_diagnostic(
        "backpressure",
        "progress_after_pause_1.end",
        Some(process_id),
        format!(
            "value={:?}",
            progress_after_pause_1
                .as_ref()
                .ok()
                .and_then(|value| *value)
        ),
    );
    let first_stability_result = if pause_result.is_ok() && Instant::now() < total_deadline {
        match timeout_at(
            stage_deadline(total_deadline, BACKPRESSURE_STABILITY_WINDOW * 2),
            sleep(BACKPRESSURE_STABILITY_WINDOW),
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(_) => Err(anyhow!("producer deadline")),
        }
    } else {
        Err(anyhow!("producer 2"))
    };
    let progress_after_pause_1_stability = sample_backpressure_progress(
        &progress_path,
        stage_deadline(total_deadline, Duration::from_millis(250)),
    )
    .await;
    stage_diagnostic(
        "backpressure",
        "progress_after_pause_1_stability.end",
        Some(process_id),
        format!(
            "value={:?}",
            progress_after_pause_1_stability
                .as_ref()
                .ok()
                .and_then(|value| *value)
        ),
    );

    let initial_pause_values = match (progress_after_pause_1, progress_after_pause_1_stability) {
        (Ok(Some(after_pause)), Ok(Some(after_stability))) => Ok((after_pause, after_stability)),
        (Err(error), _) | (_, Err(error)) => Err(error),
        _ => Err(anyhow!("producer 3")),
    };
    let (progress_after_pause_1, progress_after_pause_1_stability) = match initial_pause_values {
        Ok(values) => values,
        Err(error) => return return_after_owned_cleanup(&mut probe, error).await,
    };
    if let Err(error) = pause_result.as_ref() {
        return return_after_owned_cleanup(&mut probe, anyhow!("Test text {error:#}"))
            .await;
    }
    if let Err(error) = first_stability_result.as_ref() {
        return return_after_owned_cleanup(&mut probe, anyhow!("Test text {error:#} 2"))
            .await;
    }
    if progress_after_pause_1 <= progress_before_start {
        return return_after_owned_cleanup(
            &mut probe,
            anyhow!(
                "gate producer; before={progress_before_start}, after={progress_after_pause_1}"
            ),
        )
        .await;
    }
    if progress_after_pause_1 != progress_after_pause_1_stability {
        return return_after_owned_cleanup(
            &mut probe,
            anyhow!(
                "producer,; pause={progress_after_pause_1}, stable={progress_after_pause_1_stability}"
            ),
        )
        .await;
    }

    let (reader, writer) = match (probe.reader.as_mut(), probe.writer.as_mut()) {
        (Some(reader), Some(writer)) => (reader, writer),
        _ => {
            return return_after_owned_cleanup(
                &mut probe,
                anyhow!("PTY, pid={process_id} 3"),
            )
            .await;
        }
    };
    stage_diagnostic(
        "backpressure",
        "consumer_resume.begin",
        Some(process_id),
        format!("resume reading after producer stalled at {progress_after_pause_1_stability}"),
    );
    let resumed = consume_until_backpressure_releases(
        reader,
        writer,
        &mut engine,
        &progress_path,
        progress_after_pause_1_stability,
        stage_deadline(total_deadline, Duration::from_secs(15)),
    )
    .await;
    let (resume_stats, progress_after_resume) = match resumed {
        Ok(result) => result,
        Err(error) => return return_after_owned_cleanup(&mut probe, error).await,
    };
    stage_diagnostic(
        "backpressure",
        "consumer_resume.end",
        Some(process_id),
        format!(
            "read_bytes={} parser_replies={} producer_progress={progress_after_resume}",
            resume_stats.bytes, resume_stats.parser_replies
        ),
    );

    let second_pause_deadline = stage_deadline(total_deadline, Duration::from_millis(1_500));
    stage_diagnostic(
        "backpressure",
        "consumer_pause_2.begin",
        Some(process_id),
        "1.5s no reader after producer resumed",
    );
    let second_pause_result =
        timeout_at(second_pause_deadline, sleep(Duration::from_millis(1_500)))
            .await
            .map_err(|_| anyhow!("deadline 7"));
    stage_diagnostic(
        "backpressure",
        "consumer_pause_2.end",
        Some(process_id),
        if second_pause_result.is_ok() {
            "completed"
        } else {
            "deadline"
        },
    );
    let progress_after_pause_2 = sample_backpressure_progress(
        &progress_path,
        stage_deadline(total_deadline, Duration::from_millis(250)),
    )
    .await;
    let second_stability_result = if second_pause_result.is_ok() && Instant::now() < total_deadline
    {
        match timeout_at(
            stage_deadline(total_deadline, BACKPRESSURE_STABILITY_WINDOW * 2),
            sleep(BACKPRESSURE_STABILITY_WINDOW),
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(_) => Err(anyhow!("producer deadline 2")),
        }
    } else {
        Err(anyhow!("producer 4"))
    };
    let progress_after_pause_2_stability = sample_backpressure_progress(
        &progress_path,
        stage_deadline(total_deadline, Duration::from_millis(250)),
    )
    .await;
    stage_diagnostic(
        "backpressure",
        "progress_after_pause_2.end",
        Some(process_id),
        format!(
            "pause={:?} stable={:?}",
            progress_after_pause_2
                .as_ref()
                .ok()
                .and_then(|value| *value),
            progress_after_pause_2_stability
                .as_ref()
                .ok()
                .and_then(|value| *value)
        ),
    );
    let (progress_after_pause_2, progress_after_pause_2_stability) =
        match (progress_after_pause_2, progress_after_pause_2_stability) {
            (Ok(Some(paused)), Ok(Some(stable))) => (paused, stable),
            (Err(error), _) | (_, Err(error)) => {
                return return_after_owned_cleanup(&mut probe, error).await;
            }
            _ => {
                return return_after_owned_cleanup(
                    &mut probe,
                    anyhow!("producer 5"),
                )
                .await;
            }
        };
    if let Err(error) = second_pause_result.as_ref() {
        return return_after_owned_cleanup(&mut probe, anyhow!("Test text {error:#} 3"))
            .await;
    }
    if let Err(error) = second_stability_result.as_ref() {
        return return_after_owned_cleanup(
            &mut probe,
            anyhow!("Test text {error:#} 4"),
        )
        .await;
    }
    let progress_stable = progress_after_pause_2 == progress_after_pause_2_stability;

    let alive_before_close = match probe.process_probe() {
        Ok(process_probe) => {
            process_is_running_until(
                process_probe,
                stage_deadline(total_deadline, Duration::from_secs(3)),
            )
            .await
        }
        Err(error) => Err(error),
    };
    stage_diagnostic(
        "backpressure",
        "child_state.end",
        Some(process_id),
        format!("alive={alive_before_close:?}, producer_stable={progress_stable}"),
    );

    stage_diagnostic(
        "backpressure",
        "writer_shutdown.begin",
        Some(process_id),
        "shutdown PTY input while output reader is paused",
    );
    let writer_shutdown = match probe.writer.as_mut() {
        Some(writer) => match timeout_at(
            stage_deadline(total_deadline, Duration::from_secs(3)),
            writer.as_mut().shutdown(),
        )
        .await
        {
            Ok(result) => result.context("PTY 9"),
            Err(_) => Err(anyhow!(
                "PTY writer shutdown timed out, pid={process_id}"
            )),
        },
        None => Err(anyhow!("PTY writer, pid={process_id} 2")),
    };
    stage_diagnostic(
        "backpressure",
        "writer_shutdown.end",
        Some(process_id),
        if writer_shutdown.is_ok() {
            "ok"
        } else {
            "error"
        },
    );
    let first_deadline = stage_deadline(total_deadline, Duration::from_secs(3));
    probe.close_started.store(true, Ordering::Release);
    stage_diagnostic(
        "backpressure",
        "first_close.begin",
        Some(process_id),
        "reader remains paused",
    );
    let first_close = timeout_at(first_deadline, probe.control.close_until(first_deadline)).await;
    stage_diagnostic(
        "backpressure",
        "first_close.end",
        Some(process_id),
        if matches!(&first_close, Ok(Ok(()))) {
            "ok"
        } else {
            "error or timeout"
        },
    );
    stage_diagnostic(
        "backpressure",
        "first_wait_exit.begin",
        Some(process_id),
        "shared deadline",
    );
    let first_exit = timeout_at(first_deadline, probe.control.wait_exit()).await;
    stage_diagnostic(
        "backpressure",
        "first_wait_exit.end",
        Some(process_id),
        if matches!(&first_exit, Ok(Ok(_))) {
            "ok"
        } else {
            "error or timeout"
        },
    );

    let reader = match probe.take_reader() {
        Ok(reader) => reader,
        Err(error) => return return_after_owned_cleanup(&mut probe, error).await,
    };
    let writer = match probe.writer.take() {
        Some(writer) => writer,
        None => {
            return return_after_owned_cleanup(
                &mut probe,
                anyhow!("drain PTY writer, pid={process_id}"),
            )
            .await;
        }
    };
    let drain_counter = Arc::new(AtomicU64::new(0));
    stage_diagnostic(
        "backpressure",
        "drain.begin",
        Some(process_id),
        "resume reader after first close",
    );
    let mut drain = tokio::spawn(consume_terminal_output(
        reader,
        writer,
        Arc::clone(&drain_counter),
        Arc::clone(&probe.close_started),
        engine,
        "backpressure-drain",
        process_id,
    ));
    let (recovered_close, recovered_exit) =
        if matches!(&first_close, Ok(Ok(()))) && matches!(&first_exit, Ok(Ok(_))) {
            probe.closed = true;
            (None, None)
        } else {
            let recovery_deadline = Instant::now() + CLOSE_DEADLINE;
            stage_diagnostic(
                "backpressure",
                "recovery_close.begin",
                Some(process_id),
                "after drain start",
            );
            let close = timeout_at(
                recovery_deadline,
                probe.control.close_until(recovery_deadline),
            )
            .await;
            stage_diagnostic(
                "backpressure",
                "recovery_close.end",
                Some(process_id),
                if matches!(&close, Ok(Ok(()))) {
                    "ok"
                } else {
                    "error or timeout"
                },
            );
            stage_diagnostic(
                "backpressure",
                "recovery_wait_exit.begin",
                Some(process_id),
                "shared recovery deadline",
            );
            let exit = timeout_at(recovery_deadline, probe.control.wait_exit()).await;
            stage_diagnostic(
                "backpressure",
                "recovery_wait_exit.end",
                Some(process_id),
                if matches!(&exit, Ok(Ok(_))) {
                    "ok"
                } else {
                    "error or timeout"
                },
            );
            if matches!(&close, Ok(Ok(()))) && matches!(&exit, Ok(Ok(_))) {
                probe.closed = true;
            }
            (Some(close), Some(exit))
        };
    let drain_deadline = Instant::now() + CLOSE_DEADLINE;
    stage_diagnostic(
        "backpressure",
        "drain_join.begin",
        Some(process_id),
        "bounded close drain",
    );
    let drain_result = match timeout_at(drain_deadline, &mut drain).await {
        Ok(joined) => joined
            .context("drain task")
            .and_then(|result| result.context("drain PTY")),
        Err(_) => {
            stage_diagnostic(
                "backpressure",
                "drain_abort.begin",
                Some(process_id),
                "12s deadline elapsed",
            );
            drain.abort();
            let abort_join = timeout_at(Instant::now() + Duration::from_secs(2), &mut drain).await;
            stage_diagnostic(
                "backpressure",
                "drain_abort.end",
                Some(process_id),
                if abort_join.is_ok() {
                    "joined within 2s"
                } else {
                    "join still pending after 2s"
                },
            );
            Err(anyhow!(
                "drain PTY; abort_join={}",
                if abort_join.is_ok() {
                    "completed"
                } else {
                    "pending"
                }
            ))
        }
    };
    let drain_bytes = drain_result.as_ref().ok().map(|stats| stats.bytes);
    stage_diagnostic(
        "backpressure",
        "drain_join.end",
        Some(process_id),
        format!(
            "result={} bytes={:?}",
            if drain_result.is_ok() { "ok" } else { "error" },
            drain_bytes
        ),
    );

    let (handshake_prefix_escaped, handshake_prefix_hex) = format_output_prefix(&handshake.sample);
    let (resume_prefix_escaped, resume_prefix_hex) = format_output_prefix(&resume_stats.sample);
    let (drain_prefix_escaped, drain_prefix_hex) = match drain_result.as_ref() {
        Ok(stats) => format_output_prefix(&stats.sample),
        Err(_) => (
            "<drain-unavailable>".to_owned(),
            "<drain-unavailable>".to_owned(),
        ),
    };
    let drained_bytes = drain_bytes;
    let diagnostic = format!(
        "pid={process_id}, handshake_bytes={}, handshake_parser_replies={}, handshake_prefix_escaped={handshake_prefix_escaped:?}, handshake_prefix_hex={handshake_prefix_hex}, progress_before_start={progress_before_start}, progress_after_pause_1={progress_after_pause_1}, progress_after_pause_1_stability={progress_after_pause_1_stability}, progress_after_resume={progress_after_resume}, resume_bytes={}, resume_parser_replies={}, resume_prefix_escaped={resume_prefix_escaped:?}, resume_prefix_hex={resume_prefix_hex}, progress_after_pause_2={progress_after_pause_2}, progress_after_pause_2_stability={progress_after_pause_2_stability}, progress_stable={progress_stable}, alive_before_close={alive_before_close:?}, writer_shutdown={writer_shutdown:?}, first_close={first_close:?}, first_exit={first_exit:?}, recovery_close={recovered_close:?}, recovery_exit={recovered_exit:?}, drained_bytes={drained_bytes:?}, drain_prefix_escaped={drain_prefix_escaped:?}, drain_prefix_hex={drain_prefix_hex}",
        handshake.bytes, handshake.parser_replies, resume_stats.bytes, resume_stats.parser_replies,
    );

    let result = async {
        let alive_before_close = alive_before_close
            .as_ref()
            .map_err(|error| anyhow!("child: {error:#}; {diagnostic}"))?;
        ensure!(
            *alive_before_close,
            "PTY child; {diagnostic}"
        );
        ensure!(
            writer_shutdown.is_ok(),
            "writer shutdown failure; {diagnostic}"
        );
        ensure!(
            progress_after_pause_1 > progress_before_start,
            "producer; {diagnostic}"
        );
        ensure!(
            progress_after_pause_1 == progress_after_pause_1_stability,
            "producer,; {diagnostic}"
        );
        let drained = drain_result
            .as_ref()
            .map_err(|error| anyhow!("drain PTY: {error:#}; {diagnostic}"))?;
        let consumed_output_bytes = handshake
            .bytes
            .saturating_add(resume_stats.bytes)
            .saturating_add(drained.bytes);
        ensure!(
            progress_after_resume > progress_after_pause_1_stability,
            "PTY producer; {diagnostic}"
        );
        ensure!(
            progress_after_resume >= ACTIVE_OUTPUT_THRESHOLD,
            "producer total payload flush 64 KiB; {diagnostic}"
        );
        ensure!(
            resume_stats.bytes >= ACTIVE_OUTPUT_THRESHOLD,
            "PTY 64 KiB; {diagnostic}"
        );
        ensure!(
            progress_stable,
            "producer,; {diagnostic} 2"
        );
        ensure!(
            drained.bytes > 0,
            "Test text {diagnostic}"
        );
        ensure!(
            consumed_output_bytes >= ACTIVE_OUTPUT_THRESHOLD,
            "64 KiB; consumed={consumed_output_bytes}; {diagnostic}"
        );
        let recovered = recovered_close
            .as_ref()
            .is_some_and(|close| matches!(close, Ok(Ok(()))))
            && recovered_exit
                .as_ref()
                .is_some_and(|exit| matches!(exit, Ok(Ok(_))));
        ensure!(
            matches!(&first_close, Ok(Ok(()))) && matches!(&first_exit, Ok(Ok(_))),
            "PTY close/wait_exit reader deadline; owner recovery={recovered}; {diagnostic}"
        );
        wait_for_process_exit(
            "backpressured-output",
            probe.process_probe()?,
            stage_deadline(total_deadline, Duration::from_secs(5)),
        )
        .await
        .with_context(|| format!("child; {diagnostic}"))
    }
    .await;
    stage_diagnostic(
        "backpressure",
        "scenario.end",
        Some(process_id),
        if result.is_ok() { "ok" } else { "error" },
    );
    match result {
        Ok(()) => Ok(()),
        Err(error) => return_after_owned_cleanup(&mut probe, error).await,
    }
}

async fn close_repeatedly(
    factory: &LocalPtySessionTransportFactory,
    config_root: &Path,
    total_deadline: Instant,
) -> Result<()> {
    stage_diagnostic(
        "repeat-close",
        "scenario.begin",
        None,
        "close same owner twice",
    );
    ensure!(
        Instant::now() < total_deadline,
        "deadline 8"
    );
    let mut probe = open_owned_pty(factory, "repeat-close", idle_target(config_root)).await?;
    let process_id = probe.process_id;
    let result = async {
        stage_diagnostic(
            "repeat-close",
            "first_close.begin",
            Some(process_id),
            "close owner",
        );
        let first = probe
            .close_until(stage_deadline(total_deadline, CLOSE_DEADLINE))
            .await
            .context("PTY 10")?;
        stage_diagnostic("repeat-close", "first_close.end", Some(process_id), "ok");
        stage_diagnostic(
            "repeat-close",
            "second_close.begin",
            Some(process_id),
            "same owner",
        );
        let second = probe
            .close_until(Instant::now() + CLOSE_DEADLINE)
            .await
            .context("PTY 11")?;
        stage_diagnostic("repeat-close", "second_close.end", Some(process_id), "ok");
        ensure!(
            first == second,
            "wait_exit: pid={process_id}, first={first:?}, second={second:?}"
        );
        wait_for_process_exit(
            "repeat-close",
            probe.process_probe()?,
            stage_deadline(total_deadline, Duration::from_secs(5)),
        )
        .await
    }
    .await;
    stage_diagnostic(
        "repeat-close",
        "scenario.end",
        Some(process_id),
        if result.is_ok() { "ok" } else { "error" },
    );
    match result {
        Ok(()) => Ok(()),
        Err(error) => return_after_owned_cleanup(&mut probe, error).await,
    }
}

async fn close_concurrently(
    factory: &LocalPtySessionTransportFactory,
    config_root: &Path,
    total_deadline: Instant,
) -> Result<()> {
    stage_diagnostic(
        "concurrent-close",
        "scenario.begin",
        None,
        format!("session_count={CONCURRENT_CLOSE_COUNT}"),
    );
    let mut probes = Vec::with_capacity(CONCURRENT_CLOSE_COUNT);
    for _ in 0..CONCURRENT_CLOSE_COUNT {
        if Instant::now() >= total_deadline {
            let cleanup_failures = close_all_owned(&mut probes).await;
            return Err(anyhow!(
                "PTY deadline; cleanup_failures={cleanup_failures:?}"
            ));
        }
        match open_owned_pty(factory, "concurrent-close", idle_target(config_root)).await {
            Ok(probe) => probes.push(probe),
            Err(error) => {
                let cleanup_failures = close_all_owned(&mut probes).await;
                return Err(error.context(if cleanup_failures.is_empty() {
                    "PTY 12".to_owned()
                } else {
                    format!(
                        "PTY: {}",
                        cleanup_failures.join("; ")
                    )
                }));
            }
        }
    }
    let deadline = stage_deadline(total_deadline, CLOSE_DEADLINE);
    let mut tasks = JoinSet::new();
    for (index, mut probe) in probes.into_iter().enumerate() {
        tasks.spawn(async move {
            let process_id = probe.process_id;
            let first = probe.close_until(deadline).await;
            let result = match first {
                Ok(status) => Ok(status),
                Err(error) => match probe.close_until(Instant::now() + CLOSE_DEADLINE).await {
                    Ok(_) => Err(error.context("Test text 4")),
                    Err(cleanup) => {
                        Err(error.context(format!("Test text {cleanup:#}")))
                    }
                },
            }
            .with_context(|| format!("{index} PTY, pid={process_id}"));
            let process_probe = probe.take_process_probe();
            (index, process_id, result, process_probe)
        });
    }

    let mut failures = Vec::new();
    let mut process_probes = Vec::with_capacity(CONCURRENT_CLOSE_COUNT);
    loop {
        stage_diagnostic(
            "concurrent-close",
            "join_next.begin",
            None,
            format!("remaining={}", tasks.len()),
        );
        let joined = match timeout_at(deadline, tasks.join_next()).await {
            Ok(joined) => joined,
            Err(_) => {
                stage_diagnostic(
                    "concurrent-close",
                    "join_next.timeout",
                    None,
                    format!("remaining={}", tasks.len()),
                );
                tasks.abort_all();
                let abort_deadline = Instant::now() + Duration::from_secs(2);
                let mut joined_after_abort = true;
                while !tasks.is_empty() {
                    match timeout_at(abort_deadline, tasks.join_next()).await {
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(_) => {
                            joined_after_abort = false;
                            break;
                        }
                    }
                }
                stage_diagnostic(
                    "concurrent-close",
                    "abort_join.end",
                    None,
                    if joined_after_abort {
                        "joined within 2s"
                    } else {
                        "join still pending after 2s"
                    },
                );
                failures.push(format!(
                    "JoinSet deadline; abort_join={}",
                    if joined_after_abort {
                        "completed"
                    } else {
                        "pending"
                    }
                ));
                break;
            }
        };
        stage_diagnostic(
            "concurrent-close",
            "join_next.end",
            None,
            format!("remaining={}", tasks.len()),
        );
        let Some(joined) = joined else { break };
        match joined {
            Ok((index, process_id, result, process_probe)) => {
                match process_probe {
                    Ok(process_probe) => process_probes.push(process_probe),
                    Err(error) => failures.push(format!(
                        "index={index}, pid={process_id}:: {error:#}"
                    )),
                }
                if let Err(error) = result {
                    failures.push(format!("index={index}, pid={process_id}: {error:#}"));
                }
            }
            Err(error) => failures.push(format!("close task join failed: {error}")),
        }
    }

    let exit_deadline = stage_deadline(total_deadline, Duration::from_secs(8));
    for process_probe in process_probes {
        let process_id = process_probe.process_id;
        stage_diagnostic(
            "concurrent-close",
            "wait_process_exit.begin",
            Some(process_id),
            "poll child",
        );
        match wait_for_process_exit("concurrent-close", &process_probe, exit_deadline).await {
            Ok(()) => stage_diagnostic(
                "concurrent-close",
                "wait_process_exit.end",
                Some(process_id),
                "exited",
            ),
            Err(error) => failures.push(format!("pid={process_id}: {error:#}")),
        }
    }
    ensure!(
        failures.is_empty(),
        "PTY child: {}",
        failures.join("; ")
    );
    stage_diagnostic("concurrent-close", "scenario.end", None, "ok");
    Ok(())
}

async fn create_close_cycles(
    factory: &LocalPtySessionTransportFactory,
    config_root: &Path,
    total_deadline: Instant,
) -> Result<()> {
    stage_diagnostic(
        "create-close-cycle",
        "scenario.begin",
        None,
        format!("cycles={CREATE_CLOSE_CYCLE_COUNT}"),
    );
    let mut process_probes = Vec::with_capacity(CREATE_CLOSE_CYCLE_COUNT);
    for index in 0..CREATE_CLOSE_CYCLE_COUNT {
        ensure!(
            Instant::now() < total_deadline,
            "100 round PTY {index} deadline"
        );
        let mut probe = open_owned_pty(factory, "create-close-cycle", idle_target(config_root))
            .await
            .with_context(|| format!("create PTY {index}"))?;
        let process_id = probe.process_id;
        if index == 0 || (index + 1) % 10 == 0 || index + 1 == CREATE_CLOSE_CYCLE_COUNT {
            stage_diagnostic(
                "create-close-cycle",
                "cycle.open.end",
                Some(process_id),
                format!("cycle={}/{}", index + 1, CREATE_CLOSE_CYCLE_COUNT),
            );
        }
        if Instant::now() >= total_deadline {
            return return_after_owned_cleanup(
                &mut probe,
                anyhow!("100 round PTY deadline, no. {index} round pid={process_id}"),
            )
            .await;
        }
        if let Err(error) = probe
            .close_until(stage_deadline(total_deadline, CLOSE_DEADLINE))
            .await
            .with_context(|| format!("close PTY {index}, pid={process_id}"))
        {
            return return_after_owned_cleanup(&mut probe, error).await;
        }
        if index == 0 || (index + 1) % 10 == 0 || index + 1 == CREATE_CLOSE_CYCLE_COUNT {
            stage_diagnostic(
                "create-close-cycle",
                "cycle.close.end",
                Some(process_id),
                format!("cycle={}/{}", index + 1, CREATE_CLOSE_CYCLE_COUNT),
            );
        }
        process_probes.push(probe.take_process_probe()?);
    }

    let exit_deadline = stage_deadline(total_deadline, Duration::from_secs(15));
    for (index, process_probe) in process_probes.iter().enumerate() {
        let process_id = process_probe.process_id;
        if index == 0 || (index + 1) % 10 == 0 || index + 1 == CREATE_CLOSE_CYCLE_COUNT {
            stage_diagnostic(
                "create-close-cycle",
                "wait_process_exit.begin",
                Some(process_id),
                format!("cycle={}/{}", index + 1, CREATE_CLOSE_CYCLE_COUNT),
            );
        }
        wait_for_process_exit("create-close-cycle", process_probe, exit_deadline)
            .await
            .with_context(|| format!("no. {index} round child not cleaned up, pid={process_id}"))?;
    }
    stage_diagnostic("create-close-cycle", "scenario.end", None, "ok");
    Ok(())
}

async fn run_close_stress(
    factory: &LocalPtySessionTransportFactory,
    config_root: &Path,
    total_deadline: Instant,
) -> Result<()> {
    stage_diagnostic("test", "scenario.begin", None, "continuous-output");
    ensure!(
        Instant::now() < total_deadline,
        "PTY close stress total deadline has passed"
    );
    stage_diagnostic(
        "test",
        "continuous_output.begin",
        None,
        "close while consuming",
    );
    close_during_consumed_output(factory, config_root, total_deadline).await?;
    stage_diagnostic("test", "continuous_output.end", None, "ok");
    stage_diagnostic("test", "backpressure.begin", None, "hold reader then close");
    close_with_output_consumer_backpressure(factory, config_root, total_deadline).await?;
    stage_diagnostic("test", "backpressure.end", None, "ok");
    stage_diagnostic("test", "repeat_close.begin", None, "idempotent close");
    close_repeatedly(factory, config_root, total_deadline).await?;
    stage_diagnostic("test", "repeat_close.end", None, "ok");
    stage_diagnostic("test", "concurrent_close.begin", None, "parallel owners");
    close_concurrently(factory, config_root, total_deadline).await?;
    stage_diagnostic("test", "concurrent_close.end", None, "ok");
    stage_diagnostic("test", "create_close_cycles.begin", None, "100 cycles");
    create_close_cycles(factory, config_root, total_deadline).await?;
    stage_diagnostic("test", "create_close_cycles.end", None, "ok");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_pty_close_is_bounded_under_output_backpressure_and_repetition() {
    stage_diagnostic(
        "test",
        "begin",
        None,
        "external process watchdog required; limit=180s",
    );
    let config_root = IsolatedConfigRoot::create().expect("isolated config root");
    stage_diagnostic(
        "test",
        "private_root.created",
        None,
        format!("path={:?}", config_root.path()),
    );
    let factory = LocalPtySessionTransportFactory::new();
    let deadline = Instant::now() + TEST_DEADLINE;
    let result = run_close_stress(&factory, config_root.path(), deadline).await;
    stage_diagnostic(
        "test",
        "end",
        None,
        if result.is_ok() { "ok" } else { "error" },
    );
    match result {
        Ok(()) => {}
        Err(error) => panic!(
            "local PTY close stress failed; private_root={:?}: {error:#}",
            config_root.path()
        ),
    }
}
