
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::Poll;
use std::time::Duration;

use async_trait::async_trait;
use dustterm_application::AppResult;
use dustterm_application::sessions::{SessionChange, SessionChangeKind, SessionTransportControl};
use dustterm_domain::connections::RemoteShellDialect;
use dustterm_domain::identity::{HostId, SessionId};
use dustterm_domain::sessions::{
    LocalSessionTarget, SessionExitStatus, SessionInfo, SessionLifecycle, SessionOwner,
    SessionTarget, SshSessionTarget, TerminalSize,
};
use dustterm_terminal::engine::{TerminalEngine, TerminalLimits};
use dustterm_terminal::shell_editing::ShellEditingFrame;
use dustterm_terminal::snapshot::PlainTextSnapshotRequest;
use tokio::io::AsyncWrite;
use tokio::sync::{Mutex, Notify, RwLock, Semaphore, broadcast, watch};
use tokio_util::sync::CancellationToken;

use super::{
    AutoReconnectRuntime, ManagedSession, ReaderDeliveryContext, SessionState,
    deliver_reader_batch, editing_runtime, ssh_parser_failure_keeps_reader,
};

const NONCE: &str = "0123456789abcdef0123456789abcdef";

pub(super) struct NoopControl;

#[async_trait]
impl SessionTransportControl for NoopControl {
    async fn resize(&self, _: TerminalSize) -> AppResult<()> {
        Ok(())
    }

    async fn close_until(&self, _: tokio::time::Instant) -> AppResult<()> {
        Ok(())
    }

    async fn wait_exit(&self) -> AppResult<SessionExitStatus> {
        Ok(SessionExitStatus {
            code: Some(0),
            signal: None,
            success: true,
        })
    }
}

async fn poll_once<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    std::future::poll_fn(|context| Poll::Ready(future.as_mut().poll(context))).await
}

pub(super) async fn test_session() -> (
    Arc<ManagedSession>,
    watch::Receiver<SessionChange>,
    TerminalSize,
) {
    let size = TerminalSize::new(80, 24, 0, 0).expect("size");
    let session_id = SessionId::new();
    let engine =
        TerminalEngine::new(session_id.clone(), size, TerminalLimits::default()).expect("engine");
    let (changes, _) = watch::channel(SessionChange {
        revision: 0,
        kind: SessionChangeKind::Lifecycle,
    });
    let mut receiver = changes.subscribe();
    let _ = receiver.borrow_and_update();
    let (shell_events, _shell_receiver) = broadcast::channel(8);
    let permit = Arc::new(Semaphore::new(1))
        .try_acquire_owned()
        .expect("permit");
    let info = SessionInfo {
        session_id: session_id.clone(),
        target: SessionTarget::Local(LocalSessionTarget {
            program: "test-shell".into(),
            args: Vec::new(),
            working_directory: None,
            environment: Default::default(),
        }),
        owner: SessionOwner::Service {
            name: "test".to_owned(),
        },
        size,
        lifecycle: SessionLifecycle::Running,
        exit_status: None,
    };
    let session = Arc::new(ManagedSession {
        session_id,
        transport_generation: AtomicU64::new(1),
        retiring_transport_generation: Mutex::new(None),
        resize_diagnostic_session_sequence: 1,
        resize_diagnostic_generation: AtomicU64::new(0),
        resize_diagnostic_cpr_generation: AtomicU64::new(0),
        resize_diagnostic_reader_budget: AtomicU64::new(0),
        native_exit_deadline: Mutex::new(None),
        process_id: RwLock::new(None),
        shell_integration_enabled: RwLock::new(false),
        shell_dialect: RwLock::new(RemoteShellDialect::Posix),
        state: Mutex::new(SessionState {
            engine,
            info,
            close_history_proof: None,
        }),
        writer: Mutex::new(Box::pin(tokio::io::sink()) as Pin<Box<dyn AsyncWrite + Send>>),
        writer_shutdown: AtomicBool::new(false),
        control: RwLock::new(Arc::new(NoopControl)),
        cancellation: Mutex::new(CancellationToken::new()),
        changes,
        host_signals: super::HostSignalPublisher::new(broadcast::channel(256).0),
        input_gate: Mutex::new(()),
        shell_integration: Mutex::new(Default::default()),
        shell_editing: Arc::new(StdMutex::new(editing_runtime::EditingRuntime::new(
            1,
            Some(NONCE.to_owned()),
        ))),
        shell_events,
        child_exit_task: Mutex::new(None),
        reader_task: Mutex::new(None),
        output_sequence: AtomicU64::new(0),
        auto_reconnect: Mutex::new(AutoReconnectRuntime::default()),
        auto_reconnect_changed: Notify::new(),
        operation_gate: Mutex::new(()),
        _slot: permit,
    });
    (session, receiver, size)
}

#[tokio::test]
async fn private_frame_between_visible_segments_publishes_only_final_state() {
    let (session, mut receiver, _size) = test_session().await;
    let visible = b"\x1b[6nleftright";
    let frames = [ShellEditingFrame {
        visible_offset: 8,
        payload: format!("1;H;{NONCE};bash;1;5.2").into_bytes(),
    }];
    let writer = session.writer.lock().await;
    let batch = deliver_reader_batch(
        &session,
        visible,
        &frames,
        ReaderDeliveryContext {
            output_recorder: None,
            control: &NoopControl,
            transport_generation: 1,
            close_wait: Duration::from_secs(1),
            editing_invalidated: false,
            write_responses: true,
        },
    );
    tokio::pin!(batch);
    assert!(
        poll_once(batch.as_mut()).await.is_pending(),
        "the batch must wait for the transport writer"
    );
    assert!(
        receiver.has_changed().expect("change sender alive"),
        "the completed batch must publish its final state"
    );
    assert_eq!(
        receiver.borrow_and_update().revision,
        2,
        "only the final segment revision may be published; an intermediate revision means \
         hidden output was exposed between a private frame"
    );
    assert_eq!(
        session
            .output_sequence
            .load(std::sync::atomic::Ordering::Acquire),
        2,
        "both visible segments must be recorded before the transport write"
    );
    drop(writer);
    batch.await.expect("batch delivery");
}

#[tokio::test]
async fn pure_title_batch_keeps_title_kind() {
    let (session, mut receiver, _size) = test_session().await;
    deliver_reader_batch(
        &session,
        b"\x1b]2;hello\x07",
        &[],
        ReaderDeliveryContext {
            output_recorder: None,
            control: &NoopControl,
            transport_generation: 1,
            close_wait: Duration::from_secs(1),
            editing_invalidated: false,
            write_responses: true,
        },
    )
    .await
    .expect("title batch");
    let change = *receiver.borrow_and_update();
    assert_eq!(change.kind, SessionChangeKind::Title);
}

#[tokio::test]
async fn title_with_output_events_publishes_output_kind() {
    let (session, mut receiver, _size) = test_session().await;
    deliver_reader_batch(
        &session,
        b"\x1b]2;hello\x07\x1b]133;A\x07",
        &[],
        ReaderDeliveryContext {
            output_recorder: None,
            control: &NoopControl,
            transport_generation: 1,
            close_wait: Duration::from_secs(1),
            editing_invalidated: false,
            write_responses: true,
        },
    )
    .await
    .expect("title and marker batch");
    let change = *receiver.borrow_and_update();
    assert_eq!(change.kind, SessionChangeKind::Output);
}

#[tokio::test]
async fn private_frame_overflow_publishes_output_kind() {
    let (session, mut receiver, _size) = test_session().await;
    deliver_reader_batch(
        &session,
        &[],
        &[],
        ReaderDeliveryContext {
            output_recorder: None,
            control: &NoopControl,
            transport_generation: 1,
            close_wait: Duration::from_secs(1),
            editing_invalidated: true,
            write_responses: true,
        },
    )
    .await
    .expect("overflow batch");
    let change = *receiver.borrow_and_update();
    assert_eq!(change.kind, SessionChangeKind::Output);
}

#[tokio::test]
async fn suppressed_parser_responses_still_deliver_output() {
    let (session, receiver, _size) = test_session().await;
    let writer = session.writer.lock().await;
    tokio::time::timeout(
        Duration::from_secs(1),
        deliver_reader_batch(
            &session,
            b"\x1b[6nafter-failure",
            &[],
            ReaderDeliveryContext {
                output_recorder: None,
                control: &NoopControl,
                transport_generation: 1,
                close_wait: Duration::from_secs(1),
                editing_invalidated: false,
                write_responses: false,
            },
        ),
    )
    .await
    .expect("delivery must not wait for the failed transport writer")
    .expect("batch delivery");
    assert!(receiver.has_changed().expect("change sender alive"));
    let text = session
        .state
        .lock()
        .await
        .engine
        .plaintext_snapshot(PlainTextSnapshotRequest::default())
        .text;
    assert!(text.contains("after-failure"));
    drop(writer);
}

#[tokio::test]
async fn accepted_editing_frame_with_title_publishes_output_kind() {
    let (session, mut receiver, _size) = test_session().await;
    let frames = [ShellEditingFrame {
        visible_offset: 0,
        payload: format!("1;H;{NONCE};bash;1;5.2").into_bytes(),
    }];
    deliver_reader_batch(
        &session,
        b"\x1b]2;hello\x07",
        &frames,
        ReaderDeliveryContext {
            output_recorder: None,
            control: &NoopControl,
            transport_generation: 1,
            close_wait: Duration::from_secs(1),
            editing_invalidated: false,
            write_responses: true,
        },
    )
    .await
    .expect("editing and title batch");
    let change = *receiver.borrow_and_update();
    assert_eq!(change.kind, SessionChangeKind::Output);
}

#[tokio::test]
async fn parser_write_failure_guard_requires_current_running_ssh_generation() {
    let (session, _receiver, _size) = test_session().await;
    session.state.lock().await.info.target = SessionTarget::Ssh(SshSessionTarget {
        host_id: HostId::new(),
        working_directory: None,
        command: None,
    });
    assert!(ssh_parser_failure_keeps_reader(&session, 1).await);
    assert!(!ssh_parser_failure_keeps_reader(&session, 0).await);
    *session.retiring_transport_generation.lock().await = Some(1);
    assert!(!ssh_parser_failure_keeps_reader(&session, 1).await);
    *session.retiring_transport_generation.lock().await = None;
    session.state.lock().await.info.lifecycle = SessionLifecycle::Closing;
    assert!(!ssh_parser_failure_keeps_reader(&session, 1).await);
    session.state.lock().await.info.lifecycle = SessionLifecycle::Running;
    let (local, _local_receiver, _local_size) = test_session().await;
    assert!(!ssh_parser_failure_keeps_reader(&local, 1).await);
}

struct PendingWriter;

impl AsyncWrite for PendingWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        _buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Poll::Pending
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Pending
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        Poll::Pending
    }
}

#[tokio::test]
async fn parser_response_write_times_out_on_stalled_writer() {
    let (session, _receiver, _size) = test_session().await;
    *session.writer.lock().await = Box::pin(PendingWriter);

    let error = deliver_reader_batch(
        &session,
        b"\x1b[6n",
        &[],
        ReaderDeliveryContext {
            output_recorder: None,
            control: &NoopControl,
            transport_generation: 1,
            close_wait: Duration::from_millis(50),
            editing_invalidated: false,
            write_responses: true,
        },
    )
    .await
    .expect_err("stalled writer must time out instead of hanging reader");
    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Timeout
    );
}
