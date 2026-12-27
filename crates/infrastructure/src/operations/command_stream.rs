//! Input and output of those commands, with limits.

use std::{
    io,
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};

use crate::process_tree::{
    ProcessTreeGuard,
    spawn::{ManagedTokioChild, ProcessSpawnOptions},
};
use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    connections::{CommandEvent, ConnectionIntent, ExecRequest, RemoteConnectionService},
    operations::{
        CommandExecutionLimits, CommandExecutionTarget, CommandInvocation, CommandStreamCompletion,
        CommandStreamEvent, CommandStreamExit, CommandStreamInputMessage, CommandStreamState,
    },
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{ChildStdin, Command},
    sync::{mpsc, watch},
    time::{Instant, sleep_until, timeout_at},
};
use tokio_util::sync::CancellationToken;

const OUTPUT_CHUNK_BYTES: usize = 32 * 1024;
const STDERR_CAPTURE_MAX_BYTES: usize = 64 * 1024;
const CLEANUP_FALLBACK: Duration = Duration::from_secs(5);

struct StreamWorkerChannels {
    input: mpsc::Receiver<CommandStreamInputMessage>,
    output: mpsc::Sender<CommandStreamEvent>,
    cancellation: CancellationToken,
    cleanup_deadline: watch::Receiver<Option<Instant>>,
    completion_state: watch::Sender<CommandStreamState>,
}

pub(super) struct StreamWorkerRequest {
    pub(super) remote_connections: Arc<dyn RemoteConnectionService>,
    pub(super) target: CommandExecutionTarget,
    pub(super) invocation: CommandInvocation,
    pub(super) limits: CommandExecutionLimits,
    pub(super) input: mpsc::Receiver<CommandStreamInputMessage>,
    pub(super) output: mpsc::Sender<CommandStreamEvent>,
    pub(super) cancellation: CancellationToken,
    pub(super) cleanup_deadline: watch::Receiver<Option<Instant>>,
    pub(super) completion_state: watch::Sender<CommandStreamState>,
}

pub(super) async fn run_stream_worker(request: StreamWorkerRequest) -> CommandStreamCompletion {
    let StreamWorkerRequest {
        remote_connections,
        target,
        invocation,
        limits,
        input,
        output,
        cancellation,
        cleanup_deadline,
        completion_state,
    } = request;
    match target {
        CommandExecutionTarget::Local => {
            run_local(
                invocation,
                limits,
                input,
                output,
                cancellation,
                cleanup_deadline,
                completion_state,
            )
            .await
        }
        CommandExecutionTarget::Host(host_id) => {
            run_remote(
                remote_connections,
                host_id,
                invocation,
                limits,
                StreamWorkerChannels {
                    input,
                    output,
                    cancellation,
                    cleanup_deadline,
                    completion_state,
                },
            )
            .await
        }
    }
}

async fn run_local(
    invocation: CommandInvocation,
    limits: CommandExecutionLimits,
    mut input: mpsc::Receiver<CommandStreamInputMessage>,
    output: mpsc::Sender<CommandStreamEvent>,
    cancellation: CancellationToken,
    mut cleanup_deadline: watch::Receiver<Option<Instant>>,
    completion_state: watch::Sender<CommandStreamState>,
) -> CommandStreamCompletion {
    let mut command = Command::new(&invocation.program);
    command
        .args(&invocation.arguments)
        .envs(&invocation.environment)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let has_working_directory = invocation.working_directory.is_some();
    if let Some(directory) = invocation.working_directory {
        command.current_dir(directory);
    }
    let mut child = match ProcessTreeGuard::spawn_tokio(
        command,
        ProcessSpawnOptions {
            kill_on_drop: true,
            windows_creation_flags: if cfg!(windows) { 0x0800_0000 } else { 0 },
        },
    ) {
        Ok(child) => child,
        Err(source) => {
            return completion(
                Err(local_spawn_failure(
                    &invocation.program,
                    has_working_directory,
                    source,
                )),
                Ok(()),
            );
        }
    };
    let Some(mut stdin) = child.stdin().take() else {
        drop(output);
        let cleanup =
            retry_child_cleanup(&mut child, &mut cleanup_deadline, &completion_state).await;
        return completion(
            Err(AppError::infrastructure("The local command's standard input pipe is unavailable")),
            cleanup,
        );
    };
    let Some(mut stdout) = child.stdout().take() else {
        drop(output);
        let cleanup =
            retry_child_cleanup(&mut child, &mut cleanup_deadline, &completion_state).await;
        return completion(
            Err(AppError::infrastructure("The local command's standard output pipe is unavailable")),
            cleanup,
        );
    };
    let Some(mut stderr) = child.stderr().take() else {
        drop(output);
        let cleanup =
            retry_child_cleanup(&mut child, &mut cleanup_deadline, &completion_state).await;
        return completion(
            Err(AppError::infrastructure("The local command's error output pipe is unavailable")),
            cleanup,
        );
    };

    let writer_task_cancel = cancellation.clone();
    let mut writer = Some(tokio::spawn(async move {
        pump_local_input(&mut stdin, &mut input, writer_task_cancel).await
    }));
    let command_deadline = Instant::now() + limits.timeout;
    let capture_limit = limits.max_output_bytes.clamp(1, STDERR_CAPTURE_MAX_BYTES);
    let mut captured_stderr = Vec::new();
    let mut stderr_truncated = false;
    let mut stdout_done = false;
    let mut stderr_done = false;
    let mut status = None;
    let mut tree_terminated_after_parent_exit = false;
    let mut execution_error = None;
    let mut stdout_buffer = [0; OUTPUT_CHUNK_BYTES];
    let mut stderr_buffer = [0; OUTPUT_CHUNK_BYTES];

    while !(stdout_done && stderr_done && status.is_some()) {
        if status.is_some() && (!stdout_done || !stderr_done) && !tree_terminated_after_parent_exit
        {
            tree_terminated_after_parent_exit = true;
            if let Err(source) = child.terminate_tree_until(command_deadline).await {
                execution_error = Some(AppError::infrastructure_with_source(
                    "Reaping the descendants failed after the local command's parent process exited",
                    source,
                ));
                break;
            }
        }

        tokio::select! {
            _ = cancellation.cancelled() => {
                execution_error = Some(AppError::cancelled("The local operations command was cancelled"));
                break;
            }
            _ = sleep_until(command_deadline) => {
                cancellation.cancel();
                execution_error = Some(AppError::timeout("Local operations command stream"));
                break;
            }
            read = stdout.read(&mut stdout_buffer), if !stdout_done => match read {
                Ok(0) => stdout_done = true,
                Ok(count) => {
                    let event = CommandStreamEvent::Stdout(stdout_buffer[..count].to_vec());
                    if let Err(error) = send_output(&output, event, &cancellation, command_deadline).await {
                        execution_error = Some(error);
                        break;
                    }
                }
                Err(source) => {
                    execution_error = Some(AppError::infrastructure_with_source("Reading the local command's stdout failed", source));
                    break;
                }
            },
            read = stderr.read(&mut stderr_buffer), if !stderr_done => match read {
                Ok(0) => stderr_done = true,
                Ok(count) => {
                    append_stderr_tail(&mut captured_stderr, &stderr_buffer[..count], capture_limit, &mut stderr_truncated);
                    let event = CommandStreamEvent::Stderr(stderr_buffer[..count].to_vec());
                    if let Err(error) = send_output(&output, event, &cancellation, command_deadline).await {
                        execution_error = Some(error);
                        break;
                    }
                }
                Err(source) => {
                    execution_error = Some(AppError::infrastructure_with_source("Reading the local command's stderr failed", source));
                    break;
                }
            },
            result = child.wait(), if status.is_none() => match result {
                Ok(exit_status) => status = Some(exit_status),
                Err(source) => {
                    execution_error = Some(AppError::infrastructure_with_source("Waiting for the local operations command failed", source));
                    break;
                }
            },
        }
    }

    if execution_error.is_some() {
        cancellation.cancel();
    }
    cancellation.cancel();
    drop(output);
    let terminate_tree =
        execution_error.is_some() || status.is_none() || !stdout_done || !stderr_done;
    let mut cleanup_attempt = 0_u64;
    loop {
        let deadline = resolve_cleanup_deadline(&mut cleanup_deadline);
        let cleanup_result = {
            let mut resources = LocalCleanupResources {
                child: &mut child,
                stdout: &mut stdout,
                stderr: &mut stderr,
                stdout_done: &mut stdout_done,
                stderr_done: &mut stderr_done,
                status: &mut status,
                writer: &mut writer,
            };
            cleanup_local_resources(&mut resources, terminate_tree, deadline).await
        };
        match cleanup_result {
            Ok(diagnostics) => {
                for error in diagnostics {
                    tracing::warn!(
                        error_code = error.public_code().as_str(),
                        "A recoverable diagnostic appeared while cleaning up the local operations command"
                    );
                }
                break;
            }
            Err(error) => {
                publish_cleanup_pending(&completion_state, &mut cleanup_attempt, error);
                wait_for_cleanup_retry(&mut cleanup_deadline).await;
            }
        }
    }
    let execution = if let Some(error) = execution_error {
        Err(error)
    } else {
        status
            .as_ref()
            .map(|status| CommandStreamExit {
                exit_code: status.code(),
                stderr: captured_stderr,
                stderr_truncated,
                input_complete: true,
            })
            .ok_or_else(|| AppError::infrastructure("The local command has no exit status"))
    };
    completion(execution, Ok(()))
}

async fn pump_local_input(
    stdin: &mut ChildStdin,
    input: &mut mpsc::Receiver<CommandStreamInputMessage>,
    cancellation: CancellationToken,
) -> AppResult<()> {
    loop {
        let message = tokio::select! {
            _ = cancellation.cancelled() => return Err(AppError::cancelled("The local command's stdin was cancelled")),
            message = input.recv() => message,
        };
        match message {
            Some(CommandStreamInputMessage::Data {
                bytes,
                acknowledgement,
            }) => {
                let result = tokio::select! {
                    _ = cancellation.cancelled() => return Err(AppError::cancelled("The local command's stdin was cancelled")),
                    result = stdin.write_all(&bytes) => {
                        result.map_err(|source| AppError::infrastructure_with_source("Writing the local command's stdin failed", source))
                    },
                };
                let _ = acknowledgement.send(result.clone());
                result?;
            }
            Some(CommandStreamInputMessage::Close { acknowledgement }) => {
                let result = tokio::select! {
                    _ = cancellation.cancelled() => Err(AppError::cancelled("Closing the local command's stdin was cancelled")),
                    result = stdin.shutdown() => result.map_err(|source| {
                        AppError::infrastructure_with_source("Closing the local command's stdin failed", source)
                    }),
                };
                let _ = acknowledgement.send(result.clone());
                return result;
            }
            None => {
                return tokio::select! {
                    _ = cancellation.cancelled() => Err(AppError::cancelled("Closing the local command's stdin was cancelled")),
                    result = stdin.shutdown() => result.map_err(|source| {
                        AppError::infrastructure_with_source("Closing the local command's stdin failed", source)
                    }),
                };
            }
        }
    }
}

async fn run_remote(
    remote_connections: Arc<dyn RemoteConnectionService>,
    host_id: dustterm_domain::identity::HostId,
    invocation: CommandInvocation,
    limits: CommandExecutionLimits,
    channels: StreamWorkerChannels,
) -> CommandStreamCompletion {
    let StreamWorkerChannels {
        mut input,
        output,
        cancellation,
        mut cleanup_deadline,
        completion_state,
    } = channels;
    let lease = match remote_connections
        .connect(host_id, ConnectionIntent::Exec, cancellation.clone())
        .await
    {
        Ok(lease) => lease,
        Err(error) => return completion(Err(error), Ok(())),
    };
    let request = ExecRequest {
        program: invocation.program,
        args: invocation.arguments,
        environment: invocation.environment,
        working_directory: invocation.working_directory,
    };
    let mut stream = match lease.exec_stream(request, cancellation.clone()).await {
        Ok(stream) => stream,
        Err(error) => {
            drop(output);
            let mut attempt = 0_u64;
            loop {
                let deadline = resolve_cleanup_deadline(&mut cleanup_deadline);
                match lease
                    .close_until(deadline, "stream command start failed")
                    .await
                {
                    Ok(()) => return completion(Err(error), Ok(())),
                    Err(cleanup_error) => {
                        publish_cleanup_pending(&completion_state, &mut attempt, cleanup_error);
                        wait_for_cleanup_retry(&mut cleanup_deadline).await;
                    }
                }
            }
        }
    };
    let remote_input = stream.input_handle();
    let writer_task_cancel = cancellation.clone();
    let mut writer = Some(tokio::spawn(async move {
        pump_remote_input(remote_input, &mut input, writer_task_cancel).await
    }));
    let command_deadline = Instant::now() + limits.timeout;
    let capture_limit = limits.max_output_bytes.clamp(1, STDERR_CAPTURE_MAX_BYTES);
    let mut captured_stderr = Vec::new();
    let mut stderr_truncated = false;
    let mut exit_code = None;
    let mut received_exit = false;
    let mut execution_error = None;
    loop {
        let event = tokio::select! {
            _ = cancellation.cancelled() => {
                execution_error = Some(AppError::cancelled("The SSH operations command was cancelled"));
                break;
            }
            _ = sleep_until(command_deadline) => {
                cancellation.cancel();
                execution_error = Some(AppError::timeout("SSH operations command stream"));
                break;
            }
            event = stream.next_event() => match event {
                Ok(event) => event,
                Err(error) => {
                    execution_error = Some(error);
                    break;
                }
            }
        };
        let Some(event) = event else {
            if !received_exit {
                execution_error = Some(AppError::infrastructure("The SSH command stream ended before the exit event"));
            }
            break;
        };
        let stream_event = match event {
            CommandEvent::Stdout(bytes) => Some(CommandStreamEvent::Stdout(bytes)),
            CommandEvent::Stderr(bytes) => {
                append_stderr_tail(
                    &mut captured_stderr,
                    &bytes,
                    capture_limit,
                    &mut stderr_truncated,
                );
                Some(CommandStreamEvent::Stderr(bytes))
            }
            CommandEvent::Exited { code, .. } => {
                if received_exit {
                    execution_error = Some(AppError::infrastructure("The SSH command stream sent the exit status twice"));
                    break;
                }
                received_exit = true;
                exit_code = code.and_then(|value| i32::try_from(value).ok());
                None
            }
        };
        if let Some(event) = stream_event
            && let Err(error) = send_output(&output, event, &cancellation, command_deadline).await
        {
            execution_error = Some(error);
            break;
        }
    }

    if execution_error.is_some() {
        cancellation.cancel();
    }
    cancellation.cancel();
    drop(output);
    let mut cleanup_attempt = 0_u64;
    loop {
        let deadline = resolve_cleanup_deadline(&mut cleanup_deadline);
        let (stream_close, lease_close) = tokio::join!(
            stream.close_until(deadline),
            lease.close_until(deadline, "stream command complete"),
        );
        match combine_cleanup(stream_close, lease_close) {
            Ok(()) => {
                if let Some(writer_handle) = writer.as_mut() {
                    match timeout_at(deadline, join_remote_writer(writer_handle)).await {
                        Ok(()) => {
                            writer.take();
                            break;
                        }
                        Err(_) => {
                            publish_cleanup_pending(
                                &completion_state,
                                &mut cleanup_attempt,
                                AppError::timeout("SSH operations command stdin worker cleanup"),
                            );
                            wait_for_cleanup_retry(&mut cleanup_deadline).await;
                        }
                    }
                } else {
                    break;
                }
            }
            Err(error) => {
                publish_cleanup_pending(&completion_state, &mut cleanup_attempt, error);
                wait_for_cleanup_retry(&mut cleanup_deadline).await;
            }
        }
    }
    let execution = if let Some(error) = execution_error {
        Err(error)
    } else if received_exit {
        Ok(CommandStreamExit {
            exit_code,
            stderr: captured_stderr,
            stderr_truncated,
            input_complete: true,
        })
    } else {
        Err(AppError::infrastructure("The SSH command stream has no exit status"))
    };
    completion(execution, Ok(()))
}

async fn pump_remote_input(
    remote_input: dustterm_application::connections::CommandInputHandle,
    input: &mut mpsc::Receiver<CommandStreamInputMessage>,
    cancellation: CancellationToken,
) -> AppResult<()> {
    loop {
        let message = tokio::select! {
            _ = cancellation.cancelled() => return Err(AppError::cancelled("The SSH command stdin was cancelled")),
            message = input.recv() => message,
        };
        match message {
            Some(CommandStreamInputMessage::Data {
                bytes,
                acknowledgement,
            }) => {
                let result = tokio::select! {
                    _ = cancellation.cancelled() => return Err(AppError::cancelled("The SSH command stdin was cancelled")),
                    result = remote_input.write_stdin(bytes) => result,
                };
                let _ = acknowledgement.send(result.clone());
                result?;
            }
            Some(CommandStreamInputMessage::Close { acknowledgement }) => {
                let result = tokio::select! {
                    _ = cancellation.cancelled() => Err(AppError::cancelled("Closing the SSH command stdin was cancelled")),
                    result = remote_input.close_stdin() => result,
                };
                let _ = acknowledgement.send(result.clone());
                return result;
            }
            None => {
                return tokio::select! {
                    _ = cancellation.cancelled() => Err(AppError::cancelled("Closing the SSH command stdin was cancelled")),
                    result = remote_input.close_stdin() => result,
                };
            }
        }
    }
}

fn append_stderr_tail(captured: &mut Vec<u8>, bytes: &[u8], limit: usize, truncated: &mut bool) {
    if bytes.len() >= limit {
        captured.clear();
        captured.extend_from_slice(&bytes[bytes.len() - limit..]);
        *truncated = true;
        return;
    }
    let excess = captured
        .len()
        .saturating_add(bytes.len())
        .saturating_sub(limit);
    if excess > 0 {
        captured.drain(..excess);
        *truncated = true;
    }
    captured.extend_from_slice(bytes);
}

async fn send_output(
    sender: &mpsc::Sender<CommandStreamEvent>,
    event: CommandStreamEvent,
    cancellation: &CancellationToken,
    command_deadline: Instant,
) -> AppResult<()> {
    tokio::select! {
        _ = cancellation.cancelled() => Err(AppError::cancelled("Reading the operations command output was cancelled")),
        _ = sleep_until(command_deadline) => Err(AppError::timeout("Operations command output queue")),
        result = sender.send(event) => result.map_err(|_| AppError::cancelled("The operations command output is closed")),
    }
}

async fn wait_child_until(
    child: &mut ManagedTokioChild,
    deadline: Instant,
) -> AppResult<ExitStatus> {
    const REAP_POLL_INTERVAL: Duration = Duration::from_millis(10);
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(AppError::timeout("Local command process cleanup"));
        }
        let poll_deadline = (now + REAP_POLL_INTERVAL).min(deadline);
        tokio::select! {
            result = child.wait() => {
                return result.map_err(|source| {
                    AppError::infrastructure_with_source("Reaping the local operations command failed", source)
                });
            }
            _ = sleep_until(poll_deadline) => {
                if Instant::now() >= deadline {
                    return Err(AppError::timeout("Local command process cleanup"));
                }
            }
        }
    }
}

fn process_tree_termination_error(source: io::Error) -> AppError {
    let os = source
        .raw_os_error()
        .map_or_else(|| "none".to_owned(), |code| code.to_string());
    let detail = format!("kind={:?}, os={os}", source.kind());
    AppError::infrastructure_with_detail("Terminating the local command's process tree failed", detail, source)
}

async fn retry_child_cleanup(
    child: &mut ManagedTokioChild,
    cleanup_deadline: &mut watch::Receiver<Option<Instant>>,
    completion_state: &watch::Sender<CommandStreamState>,
) -> AppResult<()> {
    let mut attempt = 0_u64;
    loop {
        let deadline = resolve_cleanup_deadline(cleanup_deadline);
        let cleanup = async {
            child
                .terminate_tree_until(deadline)
                .await
                .map_err(process_tree_termination_error)?;
            wait_child_until(child, deadline).await?;
            Ok::<(), AppError>(())
        };
        match cleanup.await {
            Ok(()) => return Ok(()),
            Err(error) => {
                publish_cleanup_pending(completion_state, &mut attempt, error);
                wait_for_cleanup_retry(cleanup_deadline).await;
            }
        }
    }
}

struct LocalCleanupResources<'a, Stdout, Stderr> {
    child: &'a mut ManagedTokioChild,
    stdout: &'a mut Stdout,
    stderr: &'a mut Stderr,
    stdout_done: &'a mut bool,
    stderr_done: &'a mut bool,
    status: &'a mut Option<std::process::ExitStatus>,
    writer: &'a mut Option<tokio::task::JoinHandle<AppResult<()>>>,
}

async fn cleanup_local_resources<Stdout, Stderr>(
    resources: &mut LocalCleanupResources<'_, Stdout, Stderr>,
    terminate_tree: bool,
    deadline: Instant,
) -> AppResult<Vec<AppError>>
where
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
{
    let child = &mut *resources.child;
    let stdout = &mut *resources.stdout;
    let stderr = &mut *resources.stderr;
    let stdout_done = &mut *resources.stdout_done;
    let stderr_done = &mut *resources.stderr_done;
    let status = &mut *resources.status;
    let writer = &mut *resources.writer;
    let mut diagnostics = Vec::new();
    if terminate_tree {
        child
            .terminate_tree_until(deadline)
            .await
            .map_err(process_tree_termination_error)?;
    }
    if status.is_none() {
        *status = Some(wait_child_until(child, deadline).await?);
    }
    if !*stdout_done {
        match timeout_at(deadline, drain_pipe(stdout)).await {
            Err(_) => return Err(AppError::timeout("Local stdout pipe cleanup")),
            Ok(Ok(())) => *stdout_done = true,
            Ok(Err(error)) => {
                diagnostics.push(error);
                *stdout_done = true;
            }
        }
    }
    if !*stderr_done {
        match timeout_at(deadline, drain_pipe(stderr)).await {
            Err(_) => return Err(AppError::timeout("Local stderr pipe cleanup")),
            Ok(Ok(())) => *stderr_done = true,
            Ok(Err(error)) => {
                diagnostics.push(error);
                *stderr_done = true;
            }
        }
    }
    if let Some(handle) = writer.as_mut() {
        let result = timeout_at(deadline, join_local_writer(handle))
            .await
            .map_err(|_| AppError::timeout("Local command stdin worker cleanup"))?;
        writer.take();
        if let Err(error) = result {
            diagnostics.push(error);
        }
    }
    Ok(diagnostics)
}

fn publish_cleanup_pending(
    sender: &watch::Sender<CommandStreamState>,
    attempt: &mut u64,
    error: AppError,
) {
    *attempt = attempt.saturating_add(1);
    sender.send_replace(CommandStreamState::CleanupPending {
        attempt: *attempt,
        error,
    });
}

async fn wait_for_cleanup_retry(deadline: &mut watch::Receiver<Option<Instant>>) {
    if deadline.changed().await.is_err() {
        tokio::time::sleep(CLEANUP_FALLBACK).await;
    }
}

async fn drain_pipe<R>(reader: &mut R) -> AppResult<()>
where
    R: AsyncRead + Unpin,
{
    let mut buffer = [0; OUTPUT_CHUNK_BYTES];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Cleaning up the operations command output pipe failed",
                    source,
                ));
            }
        }
    }
}

async fn join_local_writer(writer: &mut tokio::task::JoinHandle<AppResult<()>>) -> AppResult<()> {
    match writer.await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) if error.public_code() == PublicErrorCode::Cancelled => Ok(()),
        Ok(Err(error)) => Err(error),
        Err(source) => Err(AppError::infrastructure_with_source(
            "The local operations command stdin worker did not end normally",
            source,
        )),
    }
}

async fn join_remote_writer(writer: &mut tokio::task::JoinHandle<AppResult<()>>) {
    match writer.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) if error.public_code() == PublicErrorCode::Cancelled => {}
        Ok(Err(error)) => {
            tracing::warn!(
                error_code = error.public_code().as_str(),
                "The SSH stdin pump ended with a write error"
            );
        }
        Err(source) => {
            let failure_kind = if source.is_cancelled() {
                "cancelled"
            } else if source.is_panic() {
                "panic"
            } else {
                "other"
            };
            tracing::warn!(failure_kind, "The SSH stdin pump ended, but its join returned an error");
        }
    }
}

fn resolve_cleanup_deadline(deadline: &mut watch::Receiver<Option<Instant>>) -> Instant {
    deadline
        .borrow_and_update()
        .unwrap_or_else(|| Instant::now() + CLEANUP_FALLBACK)
}

fn completion(
    execution: AppResult<CommandStreamExit>,
    cleanup: AppResult<()>,
) -> CommandStreamCompletion {
    CommandStreamCompletion { execution, cleanup }
}

fn combine_cleanup<T>(result: AppResult<T>, cleanup: AppResult<()>) -> AppResult<T> {
    match (result, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
        (Err(operation), Err(cleanup)) => Err(operation.with_source(cleanup)),
    }
}

fn local_spawn_failure(program: &str, has_working_directory: bool, source: io::Error) -> AppError {
    let context = local_spawn_failure_context(program, has_working_directory, source.kind());
    AppError::infrastructure_with_source(context, source)
}

fn local_spawn_failure_context(
    program: &str,
    has_working_directory: bool,
    error_kind: io::ErrorKind,
) -> &'static str {
    if has_working_directory {
        return "Starting the local operations command failed";
    }

    let (missing, denied) = match program {
        "docker" => (
            "Could not find or start the local Docker CLI (docker); make sure it is installed and in PATH",
            "Starting the local Docker CLI (docker) was denied; check its execute permission or the system security policy",
        ),
        "podman" => (
            "Could not find or start the local Podman CLI (podman); make sure it is installed and in PATH",
            "Starting the local Podman CLI (podman) was denied; check its execute permission or the system security policy",
        ),
        _ => return "Starting the local operations command failed",
    };

    match error_kind {
        io::ErrorKind::NotFound => missing,
        io::ErrorKind::PermissionDenied => denied,
        _ => "Starting the local operations command failed",
    }
}

#[cfg(test)]
#[path = "../../tests/support/command_spawn_error_context.rs"]
mod command_spawn_error_context_tests;
