
use super::conpty_output_coalescer::{
    BASH_REDRAW_HOLD_DEADLINE, CURSOR_HOLD_DEADLINE, ReaderEvent, SessionOutputReader,
};
use super::editing_runtime::BashProbeGate;
use std::{
    collections::VecDeque,
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWriteExt, ReadBuf, duplex},
    sync::oneshot,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const HIDE: &[u8] = b"\x1b[m\x1b[?25l";
const CAPTURED_REDRAW: &[u8] = b"\x1b[93m\x1b[1;20Hab \x08\x1b[?25h";

async fn next_event(reader: &mut SessionOutputReader, buffer: &mut [u8]) -> ReaderEvent {
    timeout(Duration::from_millis(500), reader.read(buffer))
        .await
        .expect("reader event timed out")
}

async fn poll_once<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    std::future::poll_fn(|context| Poll::Ready(future.as_mut().poll(context))).await
}

async fn read_owned(
    mut reader: SessionOutputReader,
    mut buffer: Vec<u8>,
) -> (ReaderEvent, Vec<u8>, SessionOutputReader) {
    let event = reader.read(&mut buffer).await;
    (event, buffer, reader)
}

#[tokio::test]
async fn ordinary_output_is_delivered_immediately() {
    let (mut writer, reader) = duplex(64);
    writer.write_all(b"plain prompt").await.expect("write");
    let mut reader = SessionOutputReader::new(Box::pin(reader), CancellationToken::new(), true);
    let mut buffer = [0_u8; 128];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), b"plain prompt"),
        _ => panic!("ordinary output must be data"),
    }
}

#[tokio::test]
async fn captured_hide_and_redraw_are_published_atomically() {
    let (mut writer, reader) = duplex(4096);
    writer.write_all(HIDE).await.expect("write hide");
    let mut reader = SessionOutputReader::new(Box::pin(reader), CancellationToken::new(), true);
    let mut buffer = [0_u8; 8192];
    let event = {
        let read = reader.read(&mut buffer);
        tokio::pin!(read);
        assert!(
            poll_once(read.as_mut()).await.is_pending(),
            "hide must not be published before the redraw arrives"
        );

        writer
            .write_all(CAPTURED_REDRAW)
            .await
            .expect("write redraw");
        read.await
    };
    match event {
        ReaderEvent::Data(output) => {
            let combined = [HIDE, CAPTURED_REDRAW].concat();
            assert_eq!(output.visible.as_slice(), combined.as_slice());
        }
        _ => panic!("captured pair must be data"),
    }
}

#[tokio::test]
async fn private_frame_bytes_cannot_close_a_redraw() {
    let (mut writer, reader) = duplex(128);
    writer.write_all(HIDE).await.expect("write hide");
    writer
        .write_all(b"\x1b]6977;Dustterm;\x1b[?25h\x07")
        .await
        .expect("write private frame");
    let mut reader = SessionOutputReader::new(Box::pin(reader), CancellationToken::new(), true);
    let mut buffer = [0_u8; 128];
    let read = reader.read(&mut buffer);
    tokio::pin!(read);
    assert!(poll_once(read.as_mut()).await.is_pending());
    writer
        .write_all(CAPTURED_REDRAW)
        .await
        .expect("write redraw");
    match read.await {
        ReaderEvent::Data(output) => {
            assert_eq!(output.visible, [HIDE, CAPTURED_REDRAW].concat());
            assert_eq!(output.frames.len(), 1);
            assert_eq!(output.frames[0].visible_offset, HIDE.len());
        }
        _ => panic!("the real redraw must close the batch"),
    }
}

#[tokio::test]
async fn chunk_containing_show_does_not_wait() {
    let (mut writer, reader) = duplex(128);
    let mut wire = HIDE.to_vec();
    wire.extend_from_slice(CAPTURED_REDRAW);
    writer.write_all(&wire).await.expect("write");
    let mut reader = SessionOutputReader::new(Box::pin(reader), CancellationToken::new(), true);
    let mut buffer = [0_u8; 256];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), wire.as_slice()),
        _ => panic!("combined chunk must be data"),
    }
}

#[tokio::test]
async fn intentional_hiding_times_out_then_resumes_immediately() {
    let (mut writer, reader) = duplex(256);
    writer.write_all(HIDE).await.expect("write hide");
    let mut reader = SessionOutputReader::new(Box::pin(reader), CancellationToken::new(), true);
    let mut buffer = [0_u8; 256];
    let started = tokio::time::Instant::now();
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), HIDE),
        _ => panic!("deadline must release held hide"),
    }
    assert!(
        started.elapsed() >= CURSOR_HOLD_DEADLINE - Duration::from_millis(8),
        "deadline released too early: {:?}",
        started.elapsed()
    );

    writer.write_all(b"still-hidden").await.expect("write");
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), b"still-hidden"),
        _ => panic!("hidden output after timeout must pass through"),
    }

    let show_hide = b"\x1b[?25h\x1b[?25l";
    writer
        .write_all(show_hide)
        .await
        .expect("write show then hide");
    let read = {
        let read = reader.read(&mut buffer);
        tokio::pin!(read);
        assert!(
            poll_once(read.as_mut()).await.is_pending(),
            "show then hide must start a new hold period"
        );
        writer
            .write_all(CAPTURED_REDRAW)
            .await
            .expect("write redraw");
        read.await
    };
    match read {
        ReaderEvent::Data(output) => {
            let mut combined = show_hide.to_vec();
            combined.extend_from_slice(CAPTURED_REDRAW);
            assert_eq!(output.visible.as_slice(), combined.as_slice());
        }
        _ => panic!("second cycle must publish atomically"),
    }
}

#[tokio::test]
async fn ready_output_does_not_overtake_the_deadline() {
    let (mut writer, reader) = duplex(128);
    writer.write_all(HIDE).await.expect("write hide");
    let mut reader = SessionOutputReader::new(Box::pin(reader), CancellationToken::new(), true);
    let mut buffer = [0_u8; 128];
    let event = {
        let read = reader.read(&mut buffer);
        tokio::pin!(read);
        assert!(poll_once(read.as_mut()).await.is_pending());
        tokio::time::sleep(CURSOR_HOLD_DEADLINE + Duration::from_millis(5)).await;
        writer
            .write_all(CAPTURED_REDRAW)
            .await
            .expect("write redraw");
        read.await
    };
    match event {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), HIDE),
        _ => panic!("deadline must release the held bytes first"),
    }
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), CAPTURED_REDRAW),
        _ => panic!("queued output must remain available after the deadline"),
    }
}

#[tokio::test]
async fn eof_flushes_held_bytes_before_end() {
    let (mut writer, reader) = duplex(128);
    writer.write_all(HIDE).await.expect("write hide");
    drop(writer);
    let mut reader = SessionOutputReader::new(Box::pin(reader), CancellationToken::new(), true);
    let mut buffer = [0_u8; 128];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), HIDE),
        _ => panic!("held bytes must be delivered before EOF"),
    }
    assert!(matches!(
        next_event(&mut reader, &mut buffer).await,
        ReaderEvent::End
    ));
}

#[tokio::test]
async fn cancellation_flushes_held_bytes_before_exit() {
    let (signal, ready) = oneshot::channel();
    let reader = ScriptedReader::with_pending_after(vec![Ok(HIDE.to_vec())], signal);
    let cancellation = CancellationToken::new();
    let reader = SessionOutputReader::new(Box::pin(reader), cancellation.clone(), true);
    let task = tokio::spawn(read_owned(reader, vec![0_u8; 128]));
    timeout(Duration::from_millis(500), ready)
        .await
        .expect("reader must consume hide before cancellation")
        .expect("pending signal dropped");
    cancellation.cancel();
    let (event, mut buffer, mut reader) = timeout(Duration::from_millis(500), task)
        .await
        .expect("cancelled read timed out")
        .expect("read task failed");
    match event {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), HIDE),
        _ => panic!("cancellation must flush consumed bytes first"),
    }
    assert!(matches!(
        next_event(&mut reader, &mut buffer).await,
        ReaderEvent::Cancelled
    ));
}

#[tokio::test]
async fn read_error_flushes_held_bytes_before_failure() {
    let reader = ScriptedReader::new(vec![Ok(HIDE.to_vec()), Err(io::Error::other("pty failed"))]);
    let mut reader = SessionOutputReader::new(Box::pin(reader), CancellationToken::new(), true);
    let mut buffer = [0_u8; 128];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), HIDE),
        _ => panic!("error path must flush consumed bytes first"),
    }
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Failed(error) => assert_eq!(error.kind(), io::ErrorKind::Other),
        _ => panic!("original error must be preserved"),
    }
}

#[tokio::test]
async fn bounded_buffer_releases_at_read_cap() {
    let reader = ScriptedReader::new(vec![Ok(HIDE.to_vec()), Ok(b"redraw".to_vec())]);
    let mut reader = SessionOutputReader::new(Box::pin(reader), CancellationToken::new(), true);
    let mut buffer = [0_u8; 12];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible, [HIDE, &b"red"[..]].concat()),
        _ => panic!("full buffer must release held bytes"),
    }
    let mut rest = [0_u8; 8];
    match next_event(&mut reader, &mut rest).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible, b"raw"),
        _ => panic!("remaining held bytes must follow"),
    }
}

#[tokio::test]
async fn generic_transport_never_holds() {
    let (mut writer, reader) = duplex(128);
    writer.write_all(HIDE).await.expect("write hide");
    let mut reader = SessionOutputReader::new(Box::pin(reader), CancellationToken::new(), false);
    let mut buffer = [0_u8; 128];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), HIDE),
        _ => panic!("generic transport must pass through"),
    }
}

const BASH_ERASE: &[u8] = b"\r\x1b[K";
const BASH_PROMPT_VISIBLE: &[u8] = b"testuser@host:$ \x1b]133;B\x07a";
const BASH_SNAPSHOT: &[u8] =
    b"\x1b]6977;Dustterm;1;S;0123456789abcdef0123456789abcdef;bash;byte;1;5.1.0;/root;a;0\x07";

#[test]
fn captured_bash_snapshot_payload_parses() {
    use dustterm_terminal::shell_editing::{EditingMessage, parse_editing_message};
    let prefix = dustterm_terminal::shell_editing::SHELL_EDITING_FRAME_PREFIX;
    let payload = &BASH_SNAPSHOT[prefix.len()..BASH_SNAPSHOT.len() - 1];
    assert!(matches!(
        parse_editing_message(payload),
        Some(EditingMessage::Snapshot { .. })
    ));
}

#[tokio::test]
async fn bash_probe_erase_is_published_with_the_prompt_redraw() {
    let (mut writer, transport) = duplex(4096);
    writer.write_all(BASH_ERASE).await.expect("write erase");
    let mut reader = SessionOutputReader::new(Box::pin(transport), CancellationToken::new(), false)
        .with_bash_probe(Some(BashProbeGate::bash_for_test(true)));
    let mut buffer = [0_u8; 4096];
    let event = {
        let read = reader.read(&mut buffer);
        tokio::pin!(read);
        assert!(
            poll_once(read.as_mut()).await.is_pending(),
            "bash erase must wait for the prompt boundary"
        );
        let mut redraw = BASH_SNAPSHOT.to_vec();
        redraw.extend_from_slice(BASH_PROMPT_VISIBLE);
        writer.write_all(&redraw).await.expect("write redraw");
        read.await
    };
    match event {
        ReaderEvent::Data(output) => {
            assert_eq!(output.visible, [BASH_ERASE, BASH_PROMPT_VISIBLE].concat());
            assert_eq!(output.frames.len(), 1);
            assert_eq!(output.frames[0].visible_offset, BASH_ERASE.len());
        }
        _ => panic!("bash erase and redraw must be one batch"),
    }
}

#[tokio::test]
async fn bash_erase_split_across_reads_is_still_held() {
    let (mut writer, transport) = duplex(4096);
    writer.write_all(b"\r\x1b[").await.expect("write prefix");
    let mut reader = SessionOutputReader::new(Box::pin(transport), CancellationToken::new(), false)
        .with_bash_probe(Some(BashProbeGate::bash_for_test(true)));
    let mut buffer = [0_u8; 4096];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), b"\r\x1b["),
        _ => panic!("partial erase prefix must pass through"),
    }
    writer.write_all(b"K").await.expect("write erase tail");
    let event = {
        let read = reader.read(&mut buffer);
        tokio::pin!(read);
        assert!(
            poll_once(read.as_mut()).await.is_pending(),
            "split erase must still wait for the prompt boundary"
        );
        writer
            .write_all(b"$ \x1b]133;B\x07")
            .await
            .expect("write prompt boundary");
        read.await
    };
    match event {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), b"K$ \x1b]133;B\x07"),
        _ => panic!("erase tail and prompt must be one batch"),
    }
}

#[tokio::test]
async fn bash_prompt_boundary_split_and_st_terminator_are_held() {
    let (mut writer, transport) = duplex(4096);
    writer.write_all(BASH_ERASE).await.expect("write erase");
    let mut reader = SessionOutputReader::new(Box::pin(transport), CancellationToken::new(), false)
        .with_bash_probe(Some(BashProbeGate::bash_for_test(true)));
    let mut buffer = [0_u8; 4096];
    let event = {
        let read = reader.read(&mut buffer);
        tokio::pin!(read);
        assert!(poll_once(read.as_mut()).await.is_pending());
        writer
            .write_all(b"testuser@host:$ \x1b]133;")
            .await
            .expect("write partial boundary");
        assert!(
            poll_once(read.as_mut()).await.is_pending(),
            "partial prompt marker must not close the hold"
        );
        writer
            .write_all(b"B\x1b")
            .await
            .expect("write boundary with ST prefix");
        assert!(
            poll_once(read.as_mut()).await.is_pending(),
            "unfinished ST must not close the hold"
        );
        writer
            .write_all(b"\\a")
            .await
            .expect("write ST terminator and echo");
        read.await
    };
    match event {
        ReaderEvent::Data(output) => assert_eq!(
            output.visible,
            [BASH_ERASE, b"testuser@host:$ \x1b]133;B\x1b\\a"].concat()
        ),
        _ => panic!("complete ST must close the batch"),
    }
}

#[tokio::test]
async fn bash_probe_hold_releases_at_deadline() {
    let (mut writer, transport) = duplex(256);
    writer.write_all(BASH_ERASE).await.expect("write erase");
    let mut reader = SessionOutputReader::new(Box::pin(transport), CancellationToken::new(), false)
        .with_bash_probe(Some(BashProbeGate::bash_for_test(true)));
    let mut buffer = [0_u8; 256];
    let started = tokio::time::Instant::now();
    let event = {
        let read = reader.read(&mut buffer);
        tokio::pin!(read);
        assert!(poll_once(read.as_mut()).await.is_pending());
        tokio::time::sleep(BASH_REDRAW_HOLD_DEADLINE + Duration::from_millis(5)).await;
        read.await
    };
    match event {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), BASH_ERASE),
        _ => panic!("deadline must release the held erase"),
    }
    assert!(
        started.elapsed() >= BASH_REDRAW_HOLD_DEADLINE - Duration::from_millis(8),
        "deadline released too early: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn bash_probe_hold_flushes_before_eof() {
    let (mut writer, transport) = duplex(256);
    writer.write_all(BASH_ERASE).await.expect("write erase");
    drop(writer);
    let mut reader = SessionOutputReader::new(Box::pin(transport), CancellationToken::new(), false)
        .with_bash_probe(Some(BashProbeGate::bash_for_test(true)));
    let mut buffer = [0_u8; 256];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), BASH_ERASE),
        _ => panic!("held erase must be delivered before EOF"),
    }
    assert!(matches!(
        next_event(&mut reader, &mut buffer).await,
        ReaderEvent::End
    ));
}

#[tokio::test]
async fn prompt_marker_inside_private_frame_does_not_close_the_batch() {
    let (mut writer, transport) = duplex(4096);
    writer.write_all(BASH_ERASE).await.expect("write erase");
    let mut reader = SessionOutputReader::new(Box::pin(transport), CancellationToken::new(), false)
        .with_bash_probe(Some(BashProbeGate::bash_for_test(true)));
    let mut buffer = [0_u8; 4096];
    let event = {
        let read = reader.read(&mut buffer);
        tokio::pin!(read);
        assert!(poll_once(read.as_mut()).await.is_pending());
        writer
            .write_all(
                b"\x1b]6977;Dustterm;1;S;nonce;bash;byte;8;5.1.0;L3RtcA==;YQ==;0\x1b]133;B\x07",
            )
            .await
            .expect("write private frame with boundary text");
        assert!(
            poll_once(read.as_mut()).await.is_pending(),
            "private payload must not close the hold"
        );
        writer
            .write_all(BASH_PROMPT_VISIBLE)
            .await
            .expect("write prompt boundary");
        read.await
    };
    match event {
        ReaderEvent::Data(output) => {
            assert_eq!(output.visible, [BASH_ERASE, BASH_PROMPT_VISIBLE].concat());
            assert_eq!(output.frames.len(), 1);
        }
        _ => panic!("real prompt boundary must close the batch"),
    }
}

#[tokio::test]
async fn expired_probe_does_not_hold_the_erase() {
    let (mut writer, transport) = duplex(256);
    writer.write_all(BASH_ERASE).await.expect("write erase");
    let mut reader = SessionOutputReader::new(Box::pin(transport), CancellationToken::new(), false)
        .with_bash_probe(Some(BashProbeGate::bash_with_expired_probe_for_test()));
    let mut buffer = [0_u8; 256];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), BASH_ERASE),
        _ => panic!("expired probe must not hold ordinary output"),
    }
}

#[tokio::test]
async fn bash_erase_without_probe_passes_through() {
    let (mut writer, transport) = duplex(256);
    writer.write_all(BASH_ERASE).await.expect("write erase");
    let mut reader = SessionOutputReader::new(Box::pin(transport), CancellationToken::new(), false)
        .with_bash_probe(Some(BashProbeGate::bash_for_test(false)));
    let mut buffer = [0_u8; 256];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => assert_eq!(output.visible.as_slice(), BASH_ERASE),
        _ => panic!("erase without an in-flight probe must pass through"),
    }
}

#[tokio::test]
async fn ordinary_output_with_pending_probe_is_immediate() {
    let (mut writer, transport) = duplex(256);
    writer
        .write_all(b"ordinary command output")
        .await
        .expect("write output");
    let mut reader = SessionOutputReader::new(Box::pin(transport), CancellationToken::new(), false)
        .with_bash_probe(Some(BashProbeGate::bash_for_test(true)));
    let mut buffer = [0_u8; 256];
    match next_event(&mut reader, &mut buffer).await {
        ReaderEvent::Data(output) => {
            assert_eq!(output.visible.as_slice(), b"ordinary command output")
        }
        _ => panic!("ordinary output must not wait for the probe"),
    }
}

struct ScriptedReader {
    chunks: VecDeque<io::Result<Vec<u8>>>,
    pending: bool,
    pending_signal: Option<oneshot::Sender<()>>,
}

impl ScriptedReader {
    fn new(chunks: Vec<io::Result<Vec<u8>>>) -> Self {
        Self {
            chunks: chunks.into(),
            pending: false,
            pending_signal: None,
        }
    }

    fn with_pending_after(chunks: Vec<io::Result<Vec<u8>>>, signal: oneshot::Sender<()>) -> Self {
        Self {
            chunks: chunks.into(),
            pending: true,
            pending_signal: Some(signal),
        }
    }
}

impl AsyncRead for ScriptedReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if let Some(chunk) = this.chunks.pop_front() {
            return match chunk {
                Ok(bytes) => {
                    let length = bytes.len().min(buffer.remaining());
                    buffer.put_slice(&bytes[..length]);
                    if length < bytes.len() {
                        this.chunks.push_front(Ok(bytes[length..].to_vec()));
                    }
                    Poll::Ready(Ok(()))
                }
                Err(error) => Poll::Ready(Err(error)),
            };
        }
        if this.pending {
            if let Some(signal) = this.pending_signal.take() {
                let _ = signal.send(());
            }
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    }
}
