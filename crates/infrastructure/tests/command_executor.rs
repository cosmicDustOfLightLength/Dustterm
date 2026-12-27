
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions, TryLockError},
    future::pending,
    io::{self, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{
        CommandEvent, CommandInputHandle, CommandStreamHandle, ConnectionIntent, ExecRequest,
        OpenSftpRequest, RemoteCommandInput, RemoteCommandStream, RemoteConnectionHandle,
        RemoteConnectionLease, RemoteConnectionService, RemoteForwardHandle, RemoteForwardRequest,
        RemoteShellDialect, SftpChannelHandle, ShellScriptRequest, TerminalOpenRequest,
        TunnelChannelHandle, TunnelRequest,
    },
    operations::{
        CommandExecutionLimits, CommandExecutionTarget, CommandInvocation, CommandStreamEvent,
        ContainerStageCleanupRequest, OperationsCommandExecutor,
    },
    sessions::SessionTransport,
};
use dustterm_domain::{
    connections::{ConnectionCapabilities, RemoteProtocol},
    identity::{HostId, TransferId},
};
use dustterm_infrastructure::operations::StructuredOperationsCommandExecutor;
use tokio_util::sync::CancellationToken;

const ECHO_CHILD_ENV: &str = "DUSTTERM_TEST_COMMAND_EXECUTOR_ECHO_CHILD";
const HOLD_CHILD_ENV: &str = "DUSTTERM_TEST_COMMAND_EXECUTOR_HOLD_CHILD";
const EMIT_CHILD_ENV: &str = "DUSTTERM_TEST_COMMAND_EXECUTOR_EMIT_CHILD";
const EMIT_READY_ENV: &str = "DUSTTERM_TEST_COMMAND_EXECUTOR_EMIT_READY";
const EMIT_LOCK_ENV: &str = "DUSTTERM_TEST_COMMAND_EXECUTOR_EMIT_LOCK";

struct UnusedRemoteConnections;

#[test]
fn stage_creation_releases_phase_lock_before_connecting() {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("create isolated runtime");
        let code = runtime.block_on(async {
            let executor =
                StructuredOperationsCommandExecutor::new(Arc::new(UnusedRemoteConnections));
            let capability = executor
                .reserve_container_stage_cleanup(ContainerStageCleanupRequest {
                    transfer_id: TransferId::new(),
                    staging_endpoint: dustterm_domain::files::FileEndpoint::Container {
                        host_id: Some(HostId::new()),
                        runtime: dustterm_domain::files::ContainerRuntime::Docker,
                        container_id: "isolated-fixture".to_owned(),
                        path: dustterm_domain::files::RemotePath::parse_container(
                            "/tmp/.kerminal-stage",
                        )
                        .expect("valid stage path"),
                    },
                })
                .expect("reserve isolated staging capability");
            capability
                .create_stage_until(tokio::time::Instant::now() + Duration::from_secs(3))
                .await
                .expect_err("the unused connector must reject after the phase transition")
                .public_code()
        });
        sender.send(code).expect("deliver executor result");
    });
    let code = receiver
        .recv_timeout(Duration::from_secs(8))
        .expect("stage creation must not block on its own phase lock");
    thread.join().expect("isolated runtime exits");
    assert_eq!(code, dustterm_application::PublicErrorCode::Unsupported);
}

#[async_trait]
impl RemoteConnectionService for UnusedRemoteConnections {
    async fn connect(
        &self,
        _host_id: HostId,
        _intent: ConnectionIntent,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        Err(AppError::unsupported("Test text"))
    }
}

#[test]
fn helper_echo_child() {
    if std::env::var_os(ECHO_CHILD_ENV).is_none() {
        return;
    }
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    io::copy(&mut input, &mut output).unwrap();
    output.flush().unwrap();
}

#[tokio::test]
async fn python_acceptance_probe_passes_invocation_validation() {
    let executor = StructuredOperationsCommandExecutor::new(Arc::new(UnusedRemoteConnections));
    let error = executor
        .execute(
            CommandExecutionTarget::Host(HostId::new()),
            CommandInvocation::new(
                "python3",
                vec![
                    "-c".to_owned(),
                    "import sys; print(sys.version_info[0])".to_owned(),
                ],
            ),
            CommandExecutionLimits {
                timeout: Duration::from_secs(12),
                max_output_bytes: 16 * 1024,
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("fake connector must reject only after invocation validation");

    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Unsupported,
        "request should reach the fake SSH connection boundary: {error:?}"
    );
}

#[tokio::test]
async fn structured_argv_multiline_argument_reaches_remote_connection() {
    let executor = StructuredOperationsCommandExecutor::new(Arc::new(UnusedRemoteConnections));
    let error = executor
        .execute(
            CommandExecutionTarget::Host(HostId::new()),
            CommandInvocation::new(
                "python3",
                vec![
                    "-c".to_owned(),
                    "import sys\nprint(sys.version_info[0])".to_owned(),
                ],
            ),
            CommandExecutionLimits {
                timeout: Duration::from_secs(12),
                max_output_bytes: 16 * 1024,
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("fake connector must reject after validating the multiline argv");

    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Unsupported,
        "multiline argv should reach the fake SSH connection boundary"
    );
}

#[tokio::test]
async fn structured_argv_rejects_nul_before_remote_connection() {
    let executor = StructuredOperationsCommandExecutor::new(Arc::new(UnusedRemoteConnections));
    let error = executor
        .execute(
            CommandExecutionTarget::Host(HostId::new()),
            CommandInvocation::new("python3", vec!["-c".to_owned(), "print('a\0b')".to_owned()]),
            CommandExecutionLimits {
                timeout: Duration::from_secs(12),
                max_output_bytes: 16 * 1024,
            },
            CancellationToken::new(),
        )
        .await
        .expect_err("NUL must be rejected before the fake connector can accept the request");

    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Invalid
    );
    assert_eq!(
        error.public_message(),
        "The operations command arguments or read budget are invalid [argument_nul_byte]"
    );
}

#[test]
fn helper_emit_child() {
    if std::env::var_os(EMIT_CHILD_ENV).is_none() {
        return;
    }
    let child_lock = std::env::var_os(EMIT_LOCK_ENV).map(|path| {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        file.lock().unwrap();
        file
    });
    if let Some(marker) = std::env::var_os(EMIT_READY_ENV) {
        fs::write(marker, b"ready").unwrap();
    }
    let mut output = io::stdout().lock();
    let block = vec![b'Z'; 256 * 1024];
    for _ in 0..32 {
        output.write_all(&block).unwrap();
    }
    output.flush().unwrap();
    drop(child_lock);
}

#[test]
fn helper_hold_child() {
    let Some(marker) = std::env::var_os(HOLD_CHILD_ENV) else {
        return;
    };
    fs::write(marker, std::process::id().to_string()).unwrap();
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

#[tokio::test]
async fn local_input_and_output_make_progress_together() {
    let executor = StructuredOperationsCommandExecutor::new(Arc::new(UnusedRemoteConnections));
    let input = large_binary_payload(8 * 1024 * 1024);
    let mut invocation = helper_invocation("helper_echo_child");
    invocation
        .environment
        .insert(ECHO_CHILD_ENV.to_owned(), "1".to_owned());

    let result = executor
        .execute_with_input(
            CommandExecutionTarget::Local,
            invocation,
            input.clone(),
            limits(input.len() + 128 * 1024),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(result.exit_code, Some(0));
    assert!(!result.truncated);
    assert!(result.input_complete);
    let start = result
        .stdout
        .windows(b"KERM-INPUT-BEGIN".len())
        .position(|window| window == b"KERM-INPUT-BEGIN")
        .unwrap();
    let end = result
        .stdout
        .windows(b"KERM-INPUT-END".len())
        .position(|window| window == b"KERM-INPUT-END")
        .unwrap();
    assert_payload_matches(&result.stdout[start..end + b"KERM-INPUT-END".len()], &input);
}

#[tokio::test]
async fn local_stream_round_trips_large_binary_payload() {
    let executor = StructuredOperationsCommandExecutor::new(Arc::new(UnusedRemoteConnections));
    let input = large_binary_payload(2 * 1024 * 1024);
    let mut invocation = helper_invocation("helper_echo_child");
    invocation
        .environment
        .insert(ECHO_CHILD_ENV.to_owned(), "1".to_owned());
    let mut stream = executor
        .execute_stream(
            CommandExecutionTarget::Local,
            invocation,
            limits(64 * 1024),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let writer = stream.input();
    let payload = input.clone();
    let producer = tokio::spawn(async move {
        for chunk in payload.chunks(64 * 1024) {
            writer
                .write(chunk.to_vec())
                .await
                .unwrap();
        }
        writer.close().await.unwrap();
    });
    let mut output = Vec::new();
    while let Some(event) = stream.next_event().await.unwrap() {
        if let CommandStreamEvent::Stdout(bytes) = event {
            output.extend_from_slice(&bytes);
        }
    }
    producer.await.unwrap();
    let exit = stream.finish().await.unwrap();

    assert_eq!(exit.exit_code, Some(0));
    let start = output
        .windows(b"KERM-INPUT-BEGIN".len())
        .position(|window| window == b"KERM-INPUT-BEGIN")
        .unwrap();
    let end = output
        .windows(b"KERM-INPUT-END".len())
        .position(|window| window == b"KERM-INPUT-END")
        .unwrap();
    assert_payload_matches(&output[start..end + b"KERM-INPUT-END".len()], &input);
}

#[tokio::test]
async fn stream_finish_drains_unread_output() {
    let executor = StructuredOperationsCommandExecutor::new(Arc::new(UnusedRemoteConnections));
    let mut invocation = helper_invocation("helper_emit_child");
    invocation
        .environment
        .insert(EMIT_CHILD_ENV.to_owned(), "1".to_owned());
    let mut stream = executor
        .execute_stream(
            CommandExecutionTarget::Local,
            invocation,
            limits(64 * 1024),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let exit = tokio::time::timeout(Duration::from_secs(5), stream.finish())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(exit.exit_code, Some(0));
    assert!(exit.input_complete);
}

#[tokio::test]
async fn stream_output_backpressure_obeys_command_deadline() {
    let executor = StructuredOperationsCommandExecutor::new(Arc::new(UnusedRemoteConnections));
    let marker_suffix = HostId::new();
    let marker = std::env::temp_dir().join(format!(
        "dustterm-gpui-command-backpressure-{}.marker",
        marker_suffix
    ));
    let lock_path = std::env::temp_dir().join(format!(
        "dustterm-gpui-command-backpressure-{}.lock",
        marker_suffix
    ));
    let _ = fs::remove_file(&marker);
    let _ = fs::remove_file(&lock_path);
    drop(
        OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap(),
    );
    let mut invocation = helper_invocation("helper_emit_child");
    invocation
        .environment
        .insert(EMIT_CHILD_ENV.to_owned(), "1".to_owned());
    invocation.environment.insert(
        EMIT_READY_ENV.to_owned(),
        marker.to_string_lossy().into_owned(),
    );
    invocation.environment.insert(
        EMIT_LOCK_ENV.to_owned(),
        lock_path.to_string_lossy().into_owned(),
    );
    let mut stream = executor
        .execute_stream(
            CommandExecutionTarget::Local,
            invocation,
            CommandExecutionLimits {
                timeout: Duration::from_secs(2),
                max_output_bytes: 64 * 1024,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let started = tokio::time::timeout(Duration::from_secs(3), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if started.is_err() {
        let _ = stream
            .close_until(tokio::time::Instant::now() + Duration::from_secs(3))
            .await;
        let _ = fs::remove_file(&marker);
        let _ = fs::remove_file(&lock_path);
        panic!("Test text 2");
    }

    let lock_probe = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    tokio::time::sleep(Duration::from_millis(2200)).await;
    let lock_released = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            match lock_probe.try_lock() {
                Ok(()) => {
                    lock_probe.unlock().unwrap();
                    return;
                }
                Err(TryLockError::WouldBlock) => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                Err(TryLockError::Error(_)) => panic!("Test text 3"),
            }
        }
    })
    .await;
    if lock_released.is_err() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
        let _ = stream.close_until(deadline).await;
        let _ = executor.shutdown_until(deadline).await;
        let _ = fs::remove_file(&marker);
        let _ = fs::remove_file(&lock_path);
        panic!("receiver command deadline");
    }
    let finish_result = tokio::time::timeout(Duration::from_secs(8), stream.finish()).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8);
    let cleanup_result = stream.close_until(deadline).await;
    let shutdown_result = executor.shutdown_until(deadline).await;
    let _ = fs::remove_file(&marker);
    let _ = fs::remove_file(&lock_path);
    let timeout_error = match finish_result {
        Ok(Err(error)) => error,
        Ok(Ok(_)) => panic!("deadline"),
        Err(_) => panic!("deadline worker"),
    };
    assert_eq!(
        timeout_error.public_code(),
        dustterm_application::PublicErrorCode::Timeout
    );
    cleanup_result.unwrap();
    shutdown_result.unwrap();
}

#[tokio::test]
async fn stream_close_waits_for_child_reaping() {
    let executor = Arc::new(StructuredOperationsCommandExecutor::new(Arc::new(
        UnusedRemoteConnections,
    )));
    let marker = std::env::temp_dir().join(format!(
        "dustterm-gpui-command-stream-child-{}.marker",
        std::process::id()
    ));
    let _ = fs::remove_file(&marker);
    let mut invocation = helper_invocation("helper_hold_child");
    invocation.environment.insert(
        HOLD_CHILD_ENV.to_owned(),
        marker.to_string_lossy().into_owned(),
    );
    let mut stream = executor
        .execute_stream(
            CommandExecutionTarget::Local,
            invocation,
            limits(16 * 1024),
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let started = tokio::time::timeout(Duration::from_secs(3), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if started.is_err() {
        let _ = stream
            .close_until(tokio::time::Instant::now() + Duration::from_secs(3))
            .await;
        let _ = fs::remove_file(&marker);
        panic!("Test text 4");
    }

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    stream
        .close_until(deadline)
        .await
        .unwrap();
    executor
        .shutdown_until(deadline)
        .await
        .unwrap();
    let _ = fs::remove_file(&marker);
}

#[tokio::test]
async fn local_cancellation_waits_for_child_reaping() {
    let executor = Arc::new(StructuredOperationsCommandExecutor::new(Arc::new(
        UnusedRemoteConnections,
    )));
    let marker = std::env::temp_dir().join(format!(
        "dustterm-gpui-command-child-{}.marker",
        std::process::id()
    ));
    let _ = fs::remove_file(&marker);
    let mut invocation = helper_invocation("helper_hold_child");
    invocation.environment.insert(
        HOLD_CHILD_ENV.to_owned(),
        marker.to_string_lossy().into_owned(),
    );
    let cancel = CancellationToken::new();
    let operation = {
        let executor = executor.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            executor
                .execute(
                    CommandExecutionTarget::Local,
                    invocation,
                    limits(16 * 1024),
                    cancel,
                )
                .await
        })
    };

    let started = tokio::time::timeout(Duration::from_secs(3), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if started.is_err() {
        cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(3), operation).await;
        let _ = fs::remove_file(&marker);
        panic!("Test text 5");
    }

    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(3), operation)
        .await
        .unwrap()
        .unwrap();
    let _ = fs::remove_file(&marker);
    assert_eq!(
        result.unwrap_err().public_code(),
        dustterm_application::PublicErrorCode::Cancelled
    );
}

#[tokio::test]
async fn shutdown_cancels_in_flight_command_and_stops_intake() {
    let executor = Arc::new(StructuredOperationsCommandExecutor::new(Arc::new(
        UnusedRemoteConnections,
    )));
    let marker = std::env::temp_dir().join(format!(
        "dustterm-gpui-command-shutdown-{}.marker",
        std::process::id()
    ));
    let _ = fs::remove_file(&marker);
    let mut invocation = helper_invocation("helper_hold_child");
    invocation.environment.insert(
        HOLD_CHILD_ENV.to_owned(),
        marker.to_string_lossy().into_owned(),
    );
    let command = {
        let executor = executor.clone();
        tokio::spawn(async move {
            executor
                .execute(
                    CommandExecutionTarget::Local,
                    invocation,
                    limits(16 * 1024),
                    CancellationToken::new(),
                )
                .await
        })
    };
    let started = tokio::time::timeout(Duration::from_secs(3), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if started.is_err() {
        let _ = tokio::time::timeout(Duration::from_secs(3), command).await;
        let _ = fs::remove_file(&marker);
        panic!("Test text 6");
    }

    executor
        .shutdown_until(tokio::time::Instant::now() + Duration::from_secs(3))
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(1), command)
        .await
        .unwrap()
        .unwrap();
    let _ = fs::remove_file(&marker);
    assert_eq!(
        result.unwrap_err().public_code(),
        dustterm_application::PublicErrorCode::Cancelled
    );

    let rejected = executor
        .execute(
            CommandExecutionTarget::Local,
            helper_invocation("helper_echo_child"),
            limits(1024),
            CancellationToken::new(),
        )
        .await;
    assert_eq!(
        rejected
            .unwrap_err()
            .public_code(),
        dustterm_application::PublicErrorCode::Cancelled
    );
}

#[tokio::test]
async fn remote_exit_status_is_drained_before_eof() {
    let input_bytes = large_binary_payload(2 * 1024 * 1024);
    let input_state = Arc::new(GatedInput::new());
    let scripted = ScriptedCommandStream::new(
        vec![
            Some(CommandEvent::Exited {
                code: Some(7),
                signal: None,
            }),
            Some(CommandEvent::Stdout(b"stdout-tail".to_vec())),
            Some(CommandEvent::Stderr(b"stderr-tail".to_vec())),
            None,
        ],
        input_state.clone(),
    )
    .gate_events_until_input_complete(input_bytes.len());
    let stream = CommandStreamHandle::new(Box::new(scripted));
    let host_id = HostId::new();
    let handle = Arc::new(FakeRemoteHandle::new(host_id.clone(), stream));
    let connections = Arc::new(FakeRemoteConnections { handle });
    let executor = StructuredOperationsCommandExecutor::new(connections);

    let result = executor
        .execute_with_input(
            CommandExecutionTarget::Host(host_id),
            CommandInvocation::new("cat", Vec::new()),
            input_bytes.clone(),
            limits(1024),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    assert_eq!(result.exit_code, Some(7));
    assert_eq!(result.stdout, b"stdout-tail");
    assert_eq!(result.stderr, b"stderr-tail");
    assert!(result.input_complete);
    assert_eq!(input_state.bytes(), input_bytes);
    assert!(input_state.is_closed());
}

#[tokio::test]
async fn remote_early_exit_preserves_output_and_marks_input_unconfirmed() {
    let input_state = Arc::new(EarlyExitInput::new());
    let scripted = EarlyExitCommandStream::new(
        input_state.clone(),
        vec![
            CommandEvent::Exited {
                code: Some(23),
                signal: None,
            },
            CommandEvent::Stdout(b"stdout-tail".to_vec()),
            CommandEvent::Stderr(b"stderr-tail".to_vec()),
        ],
    );
    let stream = CommandStreamHandle::new(Box::new(scripted));
    let host_id = HostId::new();
    let handle = Arc::new(FakeRemoteHandle::new(host_id.clone(), stream));
    let executor =
        StructuredOperationsCommandExecutor::new(Arc::new(FakeRemoteConnections { handle }));
    let cancellation = CancellationToken::new();

    let result = tokio::time::timeout(
        Duration::from_secs(3),
        executor.execute_with_input(
            CommandExecutionTarget::Host(host_id),
            CommandInvocation::new("consume-then-exit", Vec::new()),
            large_binary_payload(64 * 1024),
            limits(1024),
            cancellation.clone(),
        ),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(
        input_state.attempted_bytes.load(Ordering::Acquire),
        32 * 1024
    );
    assert_eq!(input_state.accepted_bytes.load(Ordering::Acquire), 0);
    assert_eq!(result.exit_code, Some(23));
    assert_eq!(result.stdout, b"stdout-tail");
    assert_eq!(result.stderr, b"stderr-tail");
    assert!(!result.input_complete);
    assert!(!cancellation.is_cancelled());
}

#[tokio::test]
async fn long_running_remote_command_gets_fresh_cleanup_deadline() {
    let input_state = Arc::new(GatedInput::new());
    let close_attempts = Arc::new(AtomicUsize::new(0));
    let retry_deadline_was_future = Arc::new(AtomicBool::new(false));
    let stream = CommandStreamHandle::new(Box::new(PendingCleanupCommandStream {
        input: input_state,
        close_attempts: close_attempts.clone(),
        retry_deadline_was_future: retry_deadline_was_future.clone(),
    }));
    let host_id = HostId::new();
    let handle = Arc::new(FakeRemoteHandle::new(host_id.clone(), stream));
    let executor = Arc::new(StructuredOperationsCommandExecutor::new(Arc::new(
        FakeRemoteConnections { handle },
    )));
    let cancellation = CancellationToken::new();
    let command_executor = executor.clone();
    let command_cancel = cancellation.clone();
    let command = tokio::spawn(async move {
        command_executor
            .execute(
                CommandExecutionTarget::Host(host_id),
                CommandInvocation::new("wait-for-cancel", Vec::new()),
                limits(1024),
                command_cancel,
            )
            .await
    });

    tokio::time::sleep(Duration::from_millis(5_100)).await;
    cancellation.cancel();
    let command_result = tokio::time::timeout(Duration::from_secs(3), command)
        .await
        .unwrap()
        .unwrap();
    let attempts_before_shutdown = close_attempts.load(Ordering::Acquire);
    let retry_deadline_valid = retry_deadline_was_future.load(Ordering::Acquire);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let shutdown = executor.shutdown_until(deadline).await;
    assert!(
        command_result.is_err(),
    );
    assert_eq!(
        attempts_before_shutdown, 2,
    );
    assert!(
        retry_deadline_valid,
    );
    shutdown.unwrap();
}

#[tokio::test]
async fn stream_finish_reports_cleanup_failure_and_close_retries_same_worker() {
    let input_state = Arc::new(GatedInput::new());
    let (scripted, close_attempts) = ScriptedCommandStream::with_close_failures(
        vec![
            Some(CommandEvent::Exited {
                code: Some(0),
                signal: None,
            }),
            None,
        ],
        input_state,
        1,
    );
    let stream = CommandStreamHandle::new(Box::new(scripted));
    let host_id = HostId::new();
    let handle = Arc::new(FakeRemoteHandle::new(host_id.clone(), stream));
    let executor =
        StructuredOperationsCommandExecutor::new(Arc::new(FakeRemoteConnections { handle }));
    let mut command = executor
        .execute_stream(
            CommandExecutionTarget::Host(host_id),
            CommandInvocation::new("true", Vec::new()),
            limits(1024),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    let first_finish = tokio::time::timeout(Duration::from_secs(3), command.finish())
        .await
        .unwrap()
        .unwrap_err()
        .public_code();
    assert_eq!(
        first_finish,
        dustterm_application::PublicErrorCode::Infrastructure
    );
    assert_eq!(close_attempts.load(Ordering::Acquire), 1);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    command
        .close_until(deadline)
        .await
        .unwrap();
    assert_eq!(close_attempts.load(Ordering::Acquire), 2);
    executor
        .shutdown_until(deadline)
        .await
        .unwrap();
}

#[tokio::test]
async fn stream_finish_drains_queued_output_after_completion_sender_drop() {
    let input_state = Arc::new(GatedInput::new());
    let (scripted, close_attempts) = ScriptedCommandStream::with_close_failures(
        vec![
            Some(CommandEvent::Stdout(b"queued-first".to_vec())),
            Some(CommandEvent::Stdout(b"queued-second".to_vec())),
            Some(CommandEvent::Exited {
                code: Some(0),
                signal: None,
            }),
            None,
        ],
        input_state,
        0,
    );
    let stream = CommandStreamHandle::new(Box::new(scripted));
    let host_id = HostId::new();
    let handle = Arc::new(FakeRemoteHandle::new(host_id.clone(), stream));
    let executor =
        StructuredOperationsCommandExecutor::new(Arc::new(FakeRemoteConnections { handle }));
    let mut command = executor
        .execute_stream(
            CommandExecutionTarget::Host(host_id),
            CommandInvocation::new("true", Vec::new()),
            limits(1024),
            CancellationToken::new(),
        )
        .await
        .unwrap();

    tokio::time::timeout(Duration::from_secs(3), async {
        while close_attempts.load(Ordering::Acquire) == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    executor
        .shutdown_until(deadline)
        .await
        .unwrap();

    let exit = command
        .finish()
        .await
        .unwrap();
    assert_eq!(exit.exit_code, Some(0));
    assert_eq!(close_attempts.load(Ordering::Acquire), 1);
}

struct GatedInput {
    reader_started: tokio::sync::Notify,
    first_write: AtomicBool,
    written: Mutex<Vec<u8>>,
    stdin_closed: AtomicBool,
    progress: tokio::sync::watch::Sender<(usize, bool)>,
}

struct EarlyExitInput {
    write_attempted: tokio::sync::Notify,
    accept_write: tokio::sync::Notify,
    attempted_bytes: AtomicUsize,
    accepted_bytes: AtomicUsize,
}

impl EarlyExitInput {
    fn new() -> Self {
        Self {
            write_attempted: tokio::sync::Notify::new(),
            accept_write: tokio::sync::Notify::new(),
            attempted_bytes: AtomicUsize::new(0),
            accepted_bytes: AtomicUsize::new(0),
        }
    }

    async fn wait_for_write_attempt(&self) {
        self.write_attempted.notified().await;
    }
}

#[async_trait]
impl RemoteCommandInput for EarlyExitInput {
    async fn write_stdin(&self, bytes: Vec<u8>) -> AppResult<()> {
        self.attempted_bytes
            .fetch_add(bytes.len(), Ordering::AcqRel);
        self.write_attempted.notify_one();
        self.accept_write.notified().await;
        self.accepted_bytes.fetch_add(bytes.len(), Ordering::AcqRel);
        Ok(())
    }

    async fn close_stdin(&self) -> AppResult<()> {
        Ok(())
    }
}

struct EarlyExitCommandStream {
    input: Arc<EarlyExitInput>,
    events: std::collections::VecDeque<CommandEvent>,
    waited_for_input: bool,
}

impl EarlyExitCommandStream {
    fn new(input: Arc<EarlyExitInput>, events: Vec<CommandEvent>) -> Self {
        Self {
            input,
            events: events.into(),
            waited_for_input: false,
        }
    }
}

#[async_trait]
impl RemoteCommandStream for EarlyExitCommandStream {
    async fn next_event(&mut self) -> AppResult<Option<CommandEvent>> {
        if !self.waited_for_input {
            self.input.wait_for_write_attempt().await;
            self.waited_for_input = true;
        }
        Ok(self.events.pop_front())
    }

    fn input_handle(&self) -> CommandInputHandle {
        let input: Arc<dyn RemoteCommandInput> = self.input.clone();
        CommandInputHandle::new(input)
    }

    async fn close_until(&mut self, _deadline: tokio::time::Instant) -> AppResult<()> {
        Ok(())
    }
}

impl GatedInput {
    fn new() -> Self {
        let (progress, _) = tokio::sync::watch::channel((0, false));
        Self {
            reader_started: tokio::sync::Notify::new(),
            first_write: AtomicBool::new(false),
            written: Mutex::new(Vec::new()),
            stdin_closed: AtomicBool::new(false),
            progress,
        }
    }

    fn bytes(&self) -> Vec<u8> {
        self.written.lock().unwrap().clone()
    }

    fn is_closed(&self) -> bool {
        self.stdin_closed.load(Ordering::Acquire)
    }

    async fn wait_for_input_completion(&self, expected_bytes: usize) {
        let mut progress = self.progress.subscribe();
        loop {
            let (written_bytes, closed) = *progress.borrow_and_update();
            if written_bytes >= expected_bytes && closed {
                return;
            }
            progress.changed().await.unwrap();
        }
    }
}

#[async_trait]
impl RemoteCommandInput for GatedInput {
    async fn write_stdin(&self, bytes: Vec<u8>) -> AppResult<()> {
        if !self.first_write.swap(true, Ordering::AcqRel) {
            tokio::time::timeout(Duration::from_millis(250), self.reader_started.notified())
                .await
                .map_err(|_| AppError::timeout("Test writer waits for reader"))?;
        }
        let written_bytes = {
            let mut written = self
                .written
                .lock()
                .map_err(|_| AppError::infrastructure("Test text 7"))?;
            written.extend_from_slice(&bytes);
            written.len()
        };
        self.progress
            .send_replace((written_bytes, self.is_closed()));
        Ok(())
    }

    async fn close_stdin(&self) -> AppResult<()> {
        self.stdin_closed.store(true, Ordering::Release);
        let written_bytes = self
            .written
            .lock()
            .map_err(|_| AppError::infrastructure("Test text 7"))?
            .len();
        self.progress.send_replace((written_bytes, true));
        Ok(())
    }
}

struct ScriptedCommandStream {
    events: Mutex<std::collections::VecDeque<Option<CommandEvent>>>,
    input: Arc<GatedInput>,
    close_failures_remaining: usize,
    close_attempts: Arc<AtomicUsize>,
    input_completion_gate: Option<usize>,
}

struct PendingCleanupCommandStream {
    input: Arc<GatedInput>,
    close_attempts: Arc<AtomicUsize>,
    retry_deadline_was_future: Arc<AtomicBool>,
}

#[async_trait]
impl RemoteCommandStream for PendingCleanupCommandStream {
    async fn next_event(&mut self) -> AppResult<Option<CommandEvent>> {
        self.input.reader_started.notify_one();
        pending().await
    }

    fn input_handle(&self) -> CommandInputHandle {
        let input: Arc<dyn RemoteCommandInput> = self.input.clone();
        CommandInputHandle::new(input)
    }

    async fn close_until(&mut self, deadline: tokio::time::Instant) -> AppResult<()> {
        let attempt = self.close_attempts.fetch_add(1, Ordering::AcqRel);
        if attempt == 0 {
            return Err(AppError::infrastructure("channel"));
        }
        if attempt == 1 {
            let is_future = deadline > tokio::time::Instant::now();
            self.retry_deadline_was_future
                .store(is_future, Ordering::Release);
            if !is_future {
                return Err(AppError::timeout("deadline has passed"));
            }
        }
        Ok(())
    }
}

impl ScriptedCommandStream {
    fn new(events: Vec<Option<CommandEvent>>, input: Arc<GatedInput>) -> Self {
        Self {
            events: Mutex::new(events.into()),
            input,
            close_failures_remaining: 0,
            close_attempts: Arc::new(AtomicUsize::new(0)),
            input_completion_gate: None,
        }
    }

    fn gate_events_until_input_complete(mut self, expected_bytes: usize) -> Self {
        self.input_completion_gate = Some(expected_bytes);
        self
    }

    fn with_close_failures(
        events: Vec<Option<CommandEvent>>,
        input: Arc<GatedInput>,
        failures: usize,
    ) -> (Self, Arc<AtomicUsize>) {
        let close_attempts = Arc::new(AtomicUsize::new(0));
        (
            Self {
                events: Mutex::new(events.into()),
                input,
                close_failures_remaining: failures,
                close_attempts: close_attempts.clone(),
                input_completion_gate: None,
            },
            close_attempts,
        )
    }
}

#[async_trait]
impl RemoteCommandStream for ScriptedCommandStream {
    async fn next_event(&mut self) -> AppResult<Option<CommandEvent>> {
        self.input.reader_started.notify_one();
        if let Some(expected_bytes) = self.input_completion_gate.take() {
            self.input.wait_for_input_completion(expected_bytes).await;
        }
        self.events
            .lock()
            .map_err(|_| AppError::infrastructure("Test text 8"))?
            .pop_front()
            .ok_or_else(|| AppError::infrastructure("EOF"))
    }

    fn input_handle(&self) -> CommandInputHandle {
        let input: Arc<dyn RemoteCommandInput> = self.input.clone();
        CommandInputHandle::new(input)
    }

    async fn close_until(&mut self, _deadline: tokio::time::Instant) -> AppResult<()> {
        let attempt = self.close_attempts.fetch_add(1, Ordering::AcqRel);
        if attempt < self.close_failures_remaining {
            Err(AppError::infrastructure(
                "channel close",
            ))
        } else {
            Ok(())
        }
    }
}

struct FakeRemoteHandle {
    host_id: HostId,
    stream: Mutex<Option<dustterm_application::connections::CommandStreamHandle>>,
}

impl FakeRemoteHandle {
    fn new(
        host_id: HostId,
        stream: dustterm_application::connections::CommandStreamHandle,
    ) -> Self {
        Self {
            host_id,
            stream: Mutex::new(Some(stream)),
        }
    }
}

#[async_trait]
impl RemoteConnectionHandle for FakeRemoteHandle {
    fn host_id(&self) -> &HostId {
        &self.host_id
    }

    fn capabilities(&self) -> ConnectionCapabilities {
        ConnectionCapabilities::for_protocol(RemoteProtocol::Ssh)
    }

    fn shell_dialect(&self) -> RemoteShellDialect {
        RemoteShellDialect::Posix
    }

    async fn open_terminal(
        &self,
        _request: TerminalOpenRequest,
        _cancel: CancellationToken,
    ) -> AppResult<SessionTransport> {
        Err(AppError::unsupported("terminal"))
    }

    async fn exec_stream(
        &self,
        _request: ExecRequest,
        _cancel: CancellationToken,
    ) -> AppResult<dustterm_application::connections::CommandStreamHandle> {
        self.stream
            .lock()
            .map_err(|_| AppError::infrastructure("Test exec"))?
            .take()
            .ok_or_else(|| AppError::conflict("Test exec stream"))
    }

    async fn exec_shell(
        &self,
        _request: ShellScriptRequest,
        _cancel: CancellationToken,
    ) -> AppResult<dustterm_application::connections::CommandStreamHandle> {
        Err(AppError::unsupported("shell"))
    }

    async fn open_sftp(
        &self,
        _request: OpenSftpRequest,
        _cancel: CancellationToken,
    ) -> AppResult<SftpChannelHandle> {
        Err(AppError::unsupported("SFTP"))
    }

    async fn open_tunnel(
        &self,
        _request: TunnelRequest,
        _cancel: CancellationToken,
    ) -> AppResult<TunnelChannelHandle> {
        Err(AppError::unsupported("tunnel"))
    }

    async fn request_remote_forward(
        &self,
        _request: RemoteForwardRequest,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteForwardHandle> {
        Err(AppError::unsupported("remote forward"))
    }

    async fn close_until(&self, _deadline: tokio::time::Instant, _reason: &str) -> AppResult<()> {
        Ok(())
    }
}

struct FakeRemoteConnections {
    handle: Arc<FakeRemoteHandle>,
}

#[async_trait]
impl RemoteConnectionService for FakeRemoteConnections {
    async fn connect(
        &self,
        host_id: HostId,
        intent: ConnectionIntent,
        _cancel: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        if host_id != self.handle.host_id || intent != ConnectionIntent::Exec {
            return Err(AppError::invalid("Test text 9"));
        }
        Ok(RemoteConnectionLease::new(self.handle.clone()))
    }
}

fn helper_invocation(test_name: &str) -> CommandInvocation {
    let executable = std::env::current_exe().unwrap();
    CommandInvocation {
        program: executable.to_string_lossy().into_owned(),
        arguments: vec![
            "--exact".to_owned(),
            test_name.to_owned(),
            "--nocapture".to_owned(),
        ],
        environment: BTreeMap::new(),
        working_directory: None,
    }
}

fn large_binary_payload(body_bytes: usize) -> Vec<u8> {
    let mut payload = b"KERM-INPUT-BEGIN".to_vec();
    payload.extend((0..body_bytes).map(|index| (index % 251) as u8));
    payload.extend_from_slice(b"KERM-INPUT-END");
    payload
}

fn assert_payload_matches(actual: &[u8], expected: &[u8]) {
    assert_eq!(actual.len(), expected.len());
    let first_difference = actual
        .iter()
        .zip(expected)
        .position(|(actual_byte, expected_byte)| actual_byte != expected_byte);
    assert_eq!(first_difference, None);
}

fn limits(max_output_bytes: usize) -> CommandExecutionLimits {
    CommandExecutionLimits {
        timeout: Duration::from_secs(10),
        max_output_bytes,
    }
}
