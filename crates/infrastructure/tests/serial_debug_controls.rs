
use std::{
    pin::Pin,
    sync::{Arc, Mutex, mpsc as std_mpsc},
    task::{Context, Poll},
    time::Duration,
};

use dustterm_application::{
    AppError, AppResult,
    sessions::{SessionOpenCleanupOwner, SessionTransport},
};
use dustterm_domain::sessions::{SerialDisplayOptions, SerialLineControl, SerialLineEnding};
use dustterm_infrastructure::connections::serial::{
    apply_line_ending, format_hex_dump, parse_hex_payload, prepend_line_timestamps,
};
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

#[allow(dead_code)]
#[path = "../src/connections/serial.rs"]
mod serial_source;

#[path = "support/serial_session_binding.rs"]
mod serial_session_binding;

#[test]
fn parses_complete_hex_bytes_and_rejects_bad_tokens() {
    assert_eq!(
        parse_hex_payload("48 65 6C 6c 6F").expect("valid"),
        b"Hello"
    );
    assert_eq!(
        parse_hex_payload("0x48,0X65\n6c6f").expect("valid"),
        b"Helo"
    );
    assert_eq!(parse_hex_payload(" \t,\r\n").expect("empty"), b"");
    for invalid in ["1", "123", "0x", "0x1", "0xZZ", "48;65", "0x480x65", "é"] {
        assert!(
            matches!(parse_hex_payload(invalid), Err(AppError::Invalid { .. })),
            "{invalid}"
        );
    }
}

#[test]
fn formats_aligned_hex_and_printable_ascii_with_per_line_timestamp() {
    let bytes = b"Hello\x00\x7f0123456789";
    let dump = String::from_utf8(format_hex_dump(bytes, Some("12:34:56.789"))).expect("ASCII dump");
    let lines: Vec<_> = dump.split("\r\n").collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with("[12:34:56.789] 48 65 6C 6C 6F 00 7F 30  31"));
    assert!(lines[0].ends_with("|Hello..012345678|"));
    assert!(lines[1].starts_with("[12:34:56.789] 39 "));
    assert!(lines[1].ends_with("|9|"));
    assert_eq!(lines[0].find('|'), lines[1].find('|'));
    assert!(format_hex_dump(b"", Some("12:34:56.789")).is_empty());
}

#[test]
fn converts_all_line_endings_without_double_conversion() {
    let input = b"a\r\nb\rc\nd\x00";
    assert_eq!(
        apply_line_ending(input, SerialLineEnding::Lf),
        b"a\nb\nc\nd\x00"
    );
    assert_eq!(
        apply_line_ending(input, SerialLineEnding::Cr),
        b"a\rb\rc\rd\x00"
    );
    assert_eq!(
        apply_line_ending(input, SerialLineEnding::CrLf),
        b"a\r\nb\r\nc\r\nd\x00"
    );
}

#[test]
fn timestamps_follow_line_state_across_fragments() {
    let mut start = true;
    assert_eq!(
        prepend_line_timestamps(b"", &mut start, "01:02:03.004"),
        b""
    );
    assert_eq!(
        prepend_line_timestamps(b"a\r", &mut start, "01:02:03.004"),
        b"[01:02:03.004] a\r"
    );
    assert!(!start);
    assert_eq!(
        prepend_line_timestamps(b"\nb\n\n", &mut start, "05:06:07.008"),
        b"\n[05:06:07.008] b\n[05:06:07.008] \n"
    );
    assert!(start);
    assert_eq!(
        prepend_line_timestamps(b"z", &mut start, "09:10:11.012"),
        b"[09:10:11.012] z"
    );
    assert!(!start);
}

#[derive(Default)]
struct MockSignals {
    dtr: Option<bool>,
    rts: Option<bool>,
    baud_rate: Option<u32>,
    fail_rts: bool,
    panic_on_dtr: bool,
    block_writes: bool,
    release_writes_on_dtr: bool,
    write_waker: Option<std::task::Waker>,
    allow_read_half_close: bool,
    read_eof_observed: bool,
    fail_after_bytes: Option<usize>,
    written_bytes: usize,
}

struct MockSerial {
    stream: io::DuplexStream,
    signals: Arc<Mutex<MockSignals>>,
    gate: Option<std_mpsc::Receiver<()>>,
    started: Option<tokio::sync::oneshot::Sender<()>>,
}

impl AsyncRead for MockSerial {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.stream).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) && buf.filled().len() == before {
            self.signals.lock().expect("signals lock").read_eof_observed = true;
        }
        result
    }
}

impl AsyncWrite for MockSerial {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        {
            let mut signals = self.signals.lock().expect("signals lock");
            if signals.block_writes {
                signals.write_waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            if signals
                .fail_after_bytes
                .is_some_and(|limit| signals.written_bytes >= limit)
            {
                return Poll::Ready(Err(io::Error::other("simulated serial write failure")));
            }
        }
        let result = Pin::new(&mut self.stream).poll_write(cx, &bytes[..bytes.len().min(2)]);
        if let Poll::Ready(Ok(count)) = result {
            self.signals.lock().expect("signals lock").written_bytes += count;
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

impl serial_source::SerialDevice for MockSerial {
    fn write_dtr(&mut self, level: bool) -> AppResult<()> {
        let should_panic = self.signals.lock().expect("signals lock").panic_on_dtr;
        assert!(!should_panic, "simulated serial control panic");
        if let Some(started) = self.started.take() {
            let _ = started.send(());
        }
        if let Some(gate) = self.gate.take() {
            gate.recv()
                .map_err(|error| AppError::infrastructure_with_source("Test text", error))?;
        }
        let waker = {
            let mut signals = self.signals.lock().expect("signals lock");
            signals.dtr = Some(level);
            if signals.release_writes_on_dtr {
                signals.block_writes = false;
                signals.write_waker.take()
            } else {
                None
            }
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        Ok(())
    }

    fn write_rts(&mut self, level: bool) -> AppResult<()> {
        let mut signals = self.signals.lock().expect("signals lock");
        if signals.fail_rts {
            return Err(AppError::infrastructure("Pretended RTS failure"));
        }
        signals.rts = Some(level);
        Ok(())
    }

    fn write_baud_rate(&mut self, baud_rate: u32) -> AppResult<()> {
        self.signals.lock().expect("signals lock").baud_rate = Some(baud_rate);
        Ok(())
    }

    fn read_eof_is_disconnect(&self) -> bool {
        !self
            .signals
            .lock()
            .expect("signals lock")
            .allow_read_half_close
    }
}

fn mock_session(
    gate: Option<std_mpsc::Receiver<()>>,
    started: Option<tokio::sync::oneshot::Sender<()>>,
) -> (
    SessionTransport,
    io::DuplexStream,
    serial_source::SerialControlRegistry,
    Arc<Mutex<MockSignals>>,
) {
    let (device, peer) = io::duplex(512);
    let registry = serial_source::SerialControlRegistry::default();
    let signals = Arc::new(Mutex::new(MockSignals::default()));
    let transport = serial_source::make_serial_transport(
        MockSerial {
            stream: device,
            signals: Arc::clone(&signals),
            gate,
            started,
        },
        128,
        "virtual-device".to_owned(),
        9_600,
        9_600,
        registry.clone(),
    );
    (transport, peer, registry, signals)
}

#[tokio::test]
async fn default_actor_transfers_raw_bytes_and_unregisters_on_disconnect() {
    let (mut transport, mut peer, registry, _) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    assert_eq!(handle.device(), "virtual-device");
    assert_eq!(handle.display_options(), SerialDisplayOptions::default());
    assert!(registry.get(handle.id()).is_some());
    let input = b"\x1b[31m\r\n\0\xff";
    transport
        .writer
        .write_all(input)
        .await
        .expect("terminal sends");
    let mut actual = vec![0; input.len()];
    tokio::time::timeout(Duration::from_secs(2), peer.read_exact(&mut actual))
        .await
        .expect("read deadline")
        .expect("device receives");
    assert_eq!(actual, input);
    let response = b"\r\n\0\xffresponse";
    peer.write_all(response).await.expect("device sends");
    let mut actual = vec![0; response.len()];
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.reader.read_exact(&mut actual),
    )
    .await
    .expect("read deadline")
    .expect("terminal receives");
    assert_eq!(actual, response);
    drop(peer);
    tokio::time::timeout(Duration::from_secs(2), transport.control.wait_exit())
        .await
        .expect("exit deadline")
        .expect("device disconnected");
    assert!(registry.get(handle.id()).is_none());
    assert!(
        handle
            .set_display_options(SerialDisplayOptions::default())
            .is_err()
    );
    assert!(handle.send_hex("41").await.is_err());
}

#[tokio::test]
async fn terminal_write_half_close_preserves_device_output() {
    let (mut transport, mut peer, registry, _) = mock_session(None, None);
    transport
        .writer
        .shutdown()
        .await
        .expect("close terminal write half");
    peer.write_all(b"tail\r\n").await.expect("device output");
    let mut output = [0; 6];
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.reader.read_exact(&mut output),
    )
    .await
    .expect("read deadline")
    .expect("receive tail");
    assert_eq!(&output, b"tail\r\n");
    peer.shutdown().await.expect("close device write half");
    tokio::time::timeout(Duration::from_secs(2), transport.control.wait_exit())
        .await
        .expect("exit deadline")
        .expect("device disconnected");
    assert!(registry.sessions().is_empty());
}

#[tokio::test]
async fn device_read_half_close_preserves_terminal_input() {
    let (mut transport, mut peer, registry, signals) = mock_session(None, None);
    signals.lock().expect("signals lock").allow_read_half_close = true;
    let handle = registry.sessions().pop().expect("registered session");
    handle
        .set_display_options(SerialDisplayOptions {
            local_echo: true,
            ..Default::default()
        })
        .expect("enable echo");
    peer.shutdown().await.expect("close device write half");
    tokio::time::timeout(Duration::from_secs(2), async {
        while !signals.lock().expect("signals lock").read_eof_observed {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("device EOF observed");
    transport
        .writer
        .write_all(b"after EOF")
        .await
        .expect("terminal input");
    let mut received = [0; 9];
    tokio::time::timeout(Duration::from_secs(2), peer.read_exact(&mut received))
        .await
        .expect("input deadline")
        .expect("device receives");
    assert_eq!(&received, b"after EOF");
    let mut echo = [0; 9];
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.reader.read_exact(&mut echo),
    )
    .await
    .expect("echo deadline")
    .expect("local echo");
    assert_eq!(&echo, b"after EOF");
    transport
        .writer
        .write_all(b"!")
        .await
        .expect("further input");
    let mut last = [0; 1];
    peer.read_exact(&mut last)
        .await
        .expect("device receives more");
    assert_eq!(&last, b"!");
    transport
        .reader
        .read_exact(&mut last)
        .await
        .expect("more echo");
    assert_eq!(&last, b"!");
    transport
        .writer
        .shutdown()
        .await
        .expect("close terminal write half");
    tokio::time::timeout(Duration::from_secs(2), transport.control.wait_exit())
        .await
        .expect("exit deadline")
        .expect("session ended");
    let mut empty = [0; 1];
    assert_eq!(
        transport
            .reader
            .read(&mut empty)
            .await
            .expect("terminal EOF"),
        0
    );
    assert!(registry.sessions().is_empty());
}

#[tokio::test]
async fn dropping_transport_releases_idle_device_and_registry_entry() {
    let (transport, _peer, registry, _) = mock_session(None, None);
    assert_eq!(registry.sessions().len(), 1);
    drop(transport);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !registry.sessions().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("device owner released");
}

#[tokio::test]
async fn actor_sends_hex_after_enter_and_echoes_actual_bytes() {
    let (mut transport, mut peer, registry, _) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    let options = SerialDisplayOptions {
        hex_view: true,
        hex_send: true,
        local_echo: true,
        ..Default::default()
    };
    handle
        .set_display_options(options.clone())
        .expect("set options");
    assert_eq!(handle.display_options(), options);
    transport
        .writer
        .write_all(b"48 6")
        .await
        .expect("partial hex");
    let mut first = [0; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(30), peer.read(&mut first))
            .await
            .is_err()
    );
    transport
        .writer
        .write_all(b"5\r\n")
        .await
        .expect("finish hex");
    let mut received = [0; 2];
    tokio::time::timeout(Duration::from_secs(2), peer.read_exact(&mut received))
        .await
        .expect("read deadline")
        .expect("device receives");
    assert_eq!(&received, b"He");
    let expected = format_hex_dump(b"He", None);
    let mut echo = vec![0; expected.len()];
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.reader.read_exact(&mut echo),
    )
    .await
    .expect("echo deadline")
    .expect("echo");
    assert_eq!(echo, expected);
    assert_eq!(handle.send_hex("0xAB,0xcd").await.expect("direct hex"), 2);
    peer.read_exact(&mut received).await.expect("direct bytes");
    assert_eq!(received, [0xab, 0xcd]);
    let expected = format_hex_dump(&received, None);
    let mut echo = vec![0; expected.len()];
    transport
        .reader
        .read_exact(&mut echo)
        .await
        .expect("direct echo");
    assert_eq!(echo, expected);
    let padded = format!("{}0x41{}", " ".repeat(600), ",".repeat(600));
    assert_eq!(handle.send_hex(&padded).await.expect("separated byte"), 1);
    let mut padded_byte = [0; 1];
    peer.read_exact(&mut padded_byte)
        .await
        .expect("separated byte arrives");
    assert_eq!(padded_byte, [0x41]);
    let expected = format_hex_dump(&padded_byte, None);
    let mut echo = vec![0; expected.len()];
    transport
        .reader
        .read_exact(&mut echo)
        .await
        .expect("separated byte echo");
    assert_eq!(echo, expected);
    assert!(matches!(
        handle.send_hex("0x1").await,
        Err(AppError::Invalid { .. })
    ));
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
    assert!(registry.sessions().is_empty());
}

#[tokio::test]
async fn actor_normalizes_crlf_across_input_fragments() {
    let (mut transport, mut peer, registry, _) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    assert!(!handle.is_line_ending_normalization_enabled());
    handle
        .set_display_options(SerialDisplayOptions {
            line_ending: SerialLineEnding::CrLf,
            ..Default::default()
        })
        .expect("set options");
    assert!(handle.is_line_ending_normalization_enabled());
    transport
        .writer
        .write_all(b"x\r")
        .await
        .expect("first fragment");
    let mut first = [0; 3];
    peer.read_exact(&mut first).await.expect("first conversion");
    assert_eq!(&first, b"x\r\n");
    transport
        .writer
        .write_all(b"\ny\n")
        .await
        .expect("second fragment");
    let mut second = [0; 3];
    peer.read_exact(&mut second)
        .await
        .expect("second conversion");
    assert_eq!(&second, b"y\r\n");
    handle.reset_display_options().expect("restore native mode");
    assert!(!handle.is_line_ending_normalization_enabled());
    transport
        .writer
        .write_all(b"raw\r\n")
        .await
        .expect("raw input");
    let mut raw = [0; 5];
    tokio::time::timeout(Duration::from_secs(2), peer.read_exact(&mut raw))
        .await
        .expect("raw deadline")
        .expect("raw bytes");
    assert_eq!(&raw, b"raw\r\n");
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
}

#[tokio::test]
async fn actor_timestamps_fragments_and_local_text_echo() {
    let (mut transport, mut peer, registry, _) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    handle
        .set_display_options(SerialDisplayOptions {
            show_timestamps: true,
            local_echo: true,
            ..Default::default()
        })
        .expect("set options");
    peer.write_all(b"A\r").await.expect("first fragment");
    let mut first = [0; 17];
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.reader.read_exact(&mut first),
    )
    .await
    .expect("first deadline")
    .expect("first output");
    assert_eq!(&first[..1], b"[");
    assert_eq!(&first[13..], b"] A\r");
    peer.write_all(b"\nB\n").await.expect("second fragment");
    let mut second = [0; 19];
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.reader.read_exact(&mut second),
    )
    .await
    .expect("second deadline")
    .expect("second output");
    assert_eq!(&second[..2], b"\n[");
    assert_eq!(&second[14..], b"] B\r\n");
    transport.writer.write_all(b"X\r\n").await.expect("input");
    let mut sent = [0; 2];
    tokio::time::timeout(Duration::from_secs(2), peer.read_exact(&mut sent))
        .await
        .expect("send deadline")
        .expect("device receives");
    assert_eq!(&sent, b"X\n");
    let mut echo = [0; 18];
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.reader.read_exact(&mut echo),
    )
    .await
    .expect("echo deadline")
    .expect("echo output");
    assert_eq!(&echo[..1], b"[");
    assert_eq!(&echo[13..], b"] X\r\n");
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
}

#[tokio::test]
async fn actor_rejects_bad_hex_line_and_accepts_retry() {
    let (mut transport, mut peer, registry, _) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    handle
        .set_display_options(SerialDisplayOptions {
            hex_send: true,
            ..Default::default()
        })
        .expect("set options");
    transport
        .writer
        .write_all(b"41 GG\r")
        .await
        .expect("invalid line");
    let expected = "\r\n[The hexadecimal input is invalid or exceeds the buffer]\r\n".as_bytes();
    let mut error = vec![0; expected.len()];
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.reader.read_exact(&mut error),
    )
    .await
    .expect("feedback deadline")
    .expect("feedback");
    assert_eq!(error, expected);
    let mut byte = [0; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(30), peer.read(&mut byte))
            .await
            .is_err()
    );
    transport
        .writer
        .write_all(b"42\r")
        .await
        .expect("retry line");
    tokio::time::timeout(Duration::from_secs(2), peer.read_exact(&mut byte))
        .await
        .expect("retry deadline")
        .expect("retry byte");
    assert_eq!(&byte, b"B");
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
}

#[tokio::test]
async fn line_control_panic_releases_device_and_reports_failure() {
    let (transport, _peer, registry, signals) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    signals.lock().expect("signals lock").panic_on_dtr = true;
    let result = tokio::time::timeout(
        Duration::from_secs(2),
        handle.set_line_control(SerialLineControl {
            dtr: Some(true),
            rts: None,
            ..SerialLineControl::default()
        }),
    )
    .await
    .expect("control deadline");
    assert!(result.is_err());
    assert!(transport.control.wait_exit().await.is_err());
    assert!(registry.sessions().is_empty());
}

#[tokio::test]
async fn line_control_can_release_stalled_device_write() {
    let (mut transport, mut peer, registry, signals) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    {
        let mut state = signals.lock().expect("signals lock");
        state.block_writes = true;
        state.release_writes_on_dtr = true;
    }
    transport
        .writer
        .write_all(b"AB")
        .await
        .expect("enqueue bytes");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if signals.lock().expect("signals lock").write_waker.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("device write stalled");
    let state = tokio::time::timeout(
        Duration::from_secs(2),
        handle.set_line_control(SerialLineControl {
            dtr: Some(true),
            rts: None,
            ..SerialLineControl::default()
        }),
    )
    .await
    .expect("line control deadline")
    .expect("line control succeeds");
    assert_eq!(state.dtr, Some(true));
    assert_eq!(signals.lock().expect("signals lock").dtr, Some(true));
    let mut received = [0; 2];
    tokio::time::timeout(Duration::from_secs(2), peer.read_exact(&mut received))
        .await
        .expect("write deadline")
        .expect("device receives");
    assert_eq!(&received, b"AB");
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
}

#[tokio::test]
async fn line_control_remains_available_during_output_backpressure() {
    let (transport, peer, registry, _) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    handle
        .set_display_options(SerialDisplayOptions {
            local_echo: true,
            ..Default::default()
        })
        .expect("enable echo");
    let (_device_reader, mut device_writer) = io::split(peer);
    let mut output = tokio::spawn(async move { device_writer.write_all(&[b'X'; 2048]).await });
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut output)
            .await
            .is_err()
    );
    let state = tokio::time::timeout(
        Duration::from_secs(2),
        handle.set_line_control(SerialLineControl {
            dtr: Some(true),
            rts: None,
            ..SerialLineControl::default()
        }),
    )
    .await
    .expect("control deadline")
    .expect("line control");
    assert_eq!(state.dtr, Some(true));
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
    let _ = output.await;
}

#[tokio::test]
async fn line_control_reports_partial_failure_and_keeps_known_state() {
    let (transport, _peer, registry, signals) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    signals.lock().expect("signals lock").fail_rts = true;
    assert!(
        handle
            .set_line_control(SerialLineControl {
                dtr: Some(true),
                rts: Some(true),
                ..SerialLineControl::default()
            })
            .await
            .is_err()
    );
    let state = handle
        .set_line_control(SerialLineControl::default())
        .await
        .expect("query state");
    assert_eq!(state.dtr, Some(true));
    assert_eq!(state.rts, None);
    {
        let device_state = signals.lock().expect("signals lock");
        assert_eq!(device_state.dtr, Some(true));
        assert_eq!(device_state.rts, None);
    }
    signals.lock().expect("signals lock").fail_rts = false;
    let state = handle
        .set_line_control(SerialLineControl {
            dtr: None,
            rts: Some(false),
            ..SerialLineControl::default()
        })
        .await
        .expect("retry RTS");
    assert_eq!(state.dtr, Some(true));
    assert_eq!(state.rts, Some(false));
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rapid_hex_mode_changes_discard_old_partial_input() {
    let (release, gate) = std_mpsc::channel();
    let (started, started_rx) = tokio::sync::oneshot::channel();
    let (mut transport, mut peer, registry, _) = mock_session(Some(gate), Some(started));
    let handle = registry.sessions().pop().expect("registered session");
    let enabled = SerialDisplayOptions {
        hex_send: true,
        ..Default::default()
    };
    handle
        .set_display_options(enabled.clone())
        .expect("enable hex");
    transport
        .writer
        .write_all(b"GG\r41")
        .await
        .expect("invalid and partial lines");
    let feedback = "\r\n[The hexadecimal input is invalid or exceeds the buffer]\r\n".as_bytes();
    let mut received = vec![0; feedback.len()];
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.reader.read_exact(&mut received),
    )
    .await
    .expect("feedback deadline")
    .expect("feedback");
    assert_eq!(received, feedback);
    let control_handle = handle.clone();
    let control = tokio::spawn(async move {
        control_handle
            .set_line_control(SerialLineControl {
                dtr: Some(true),
                rts: None,
                ..SerialLineControl::default()
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx)
        .await
        .expect("control deadline")
        .expect("control started");
    handle
        .set_display_options(SerialDisplayOptions::default())
        .expect("disable hex");
    handle.set_display_options(enabled).expect("reenable hex");
    release.send(()).expect("release control");
    control
        .await
        .expect("control task")
        .expect("control result");
    let canceled = "\r\n[Uncommitted hexadecimal input was cancelled]\r\n".as_bytes();
    let mut received = vec![0; canceled.len()];
    tokio::time::timeout(
        Duration::from_secs(2),
        transport.reader.read_exact(&mut received),
    )
    .await
    .expect("cancel feedback deadline")
    .expect("cancel feedback");
    assert_eq!(received, canceled);
    transport
        .writer
        .write_all(b"\r")
        .await
        .expect("submit empty line");
    let mut byte = [0; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(30), peer.read(&mut byte))
            .await
            .is_err()
    );
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn canceled_queued_hex_request_is_not_sent() {
    let (release, gate) = std_mpsc::channel();
    let (started, started_rx) = tokio::sync::oneshot::channel();
    let (transport, mut peer, registry, _) = mock_session(Some(gate), Some(started));
    let handle = registry.sessions().pop().expect("registered session");
    let control_handle = handle.clone();
    let control = tokio::spawn(async move {
        control_handle
            .set_line_control(SerialLineControl {
                dtr: Some(true),
                rts: None,
                ..SerialLineControl::default()
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx)
        .await
        .expect("control deadline")
        .expect("control started");
    assert!(
        tokio::time::timeout(Duration::from_millis(30), handle.send_hex("41"))
            .await
            .is_err()
    );
    release.send(()).expect("release control");
    control
        .await
        .expect("control task")
        .expect("control result");
    let mut byte = [0; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(30), peer.read(&mut byte))
            .await
            .is_err()
    );
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
}

#[tokio::test]
async fn canceled_hex_request_is_not_sent_after_pending_write() {
    let (transport, mut peer, registry, signals) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    {
        let mut state = signals.lock().expect("signals lock");
        state.block_writes = true;
    }
    let sending_handle = handle.clone();
    let sending = tokio::spawn(async move { sending_handle.send_hex("41").await });
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if signals.lock().expect("signals lock").write_waker.is_some() {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first write pending");
    sending.abort();
    let _ = sending.await;
    let waker = {
        let mut state = signals.lock().expect("signals lock");
        state.block_writes = false;
        state.write_waker.take().expect("pending writer waker")
    };
    waker.wake();
    assert_eq!(handle.send_hex("42").await.expect("new send"), 1);
    let mut received = [0; 1];
    tokio::time::timeout(Duration::from_secs(2), peer.read_exact(&mut received))
        .await
        .expect("read deadline")
        .expect("new byte");
    assert_eq!(&received, b"B");
    assert!(
        tokio::time::timeout(Duration::from_millis(30), peer.read(&mut received))
            .await
            .is_err()
    );
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
}

#[tokio::test]
async fn canceled_pending_hex_request_wakes_actor_without_device_readiness() {
    let (transport, _peer, registry, signals) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    signals.lock().expect("signals lock").block_writes = true;
    let sending_handle = handle.clone();
    let sending = tokio::spawn(async move { sending_handle.send_hex("41").await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while signals.lock().expect("signals lock").write_waker.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("first write pending");
    sending.abort();
    let _ = sending.await;
    let empty = tokio::time::timeout(Duration::from_secs(2), handle.send_hex(""))
        .await
        .expect("actor wakes without device readiness")
        .expect("empty send");
    assert_eq!(empty, 0);
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("close");
}

#[tokio::test]
async fn partial_hex_write_reports_unknown_outcome() {
    let (transport, mut peer, registry, signals) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    signals.lock().expect("signals lock").fail_after_bytes = Some(2);
    let result = tokio::time::timeout(Duration::from_secs(2), handle.send_hex("41 42 43"))
        .await
        .expect("send deadline");
    assert!(matches!(result, Err(AppError::OutcomeUnknown { .. })));
    let mut sent = [0; 2];
    peer.read_exact(&mut sent).await.expect("partial prefix");
    assert_eq!(&sent, b"AB");
    assert!(transport.control.wait_exit().await.is_err());
    assert!(registry.sessions().is_empty());
}

#[test]
fn canceled_line_control_is_skipped_while_blocking_pool_is_full() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .expect("isolated runtime");
    runtime.block_on(async {
        let (release, wait) = std_mpsc::channel();
        let (started, started_rx) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            let _ = started.send(());
            let _ = wait.recv();
        });
        tokio::time::timeout(Duration::from_secs(2), started_rx)
            .await
            .expect("blocker deadline")
            .expect("blocker started");
        let (transport, _peer, registry, signals) = mock_session(None, None);
        let handle = registry.sessions().pop().expect("registered session");
        let first_handle = handle.clone();
        let first = tokio::spawn(async move {
            first_handle
                .set_line_control(SerialLineControl {
                    dtr: Some(true),
                    rts: None,
                    ..SerialLineControl::default()
                })
                .await
        });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if tokio::time::timeout(Duration::from_millis(20), handle.send_hex(""))
                    .await
                    .is_err()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("line worker queued");
        first.abort();
        let _ = first.await;
        release.send(()).expect("release blocker");
        blocker.await.expect("blocker ended");
        let state = tokio::time::timeout(
            Duration::from_secs(2),
            handle.set_line_control(SerialLineControl {
                dtr: None,
                rts: Some(true),
                ..SerialLineControl::default()
            }),
        )
        .await
        .expect("retry deadline")
        .expect("next line request");
        assert_eq!(state.dtr, None);
        assert_eq!(state.rts, Some(true));
        assert_eq!(signals.lock().expect("signals lock").dtr, None);
        transport
            .control
            .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
            .await
            .expect("close");
    });
}

#[tokio::test]
async fn cancelled_open_cleanup_wait_preserves_owner() {
    let (release, wait) = std_mpsc::channel();
    let task = tokio::task::spawn_blocking(move || {
        let _ = wait.recv();
        Err(tokio_serial::Error::new(
            tokio_serial::ErrorKind::Unknown,
            "simulated open failure",
        ))
    });
    let owner = serial_source::SerialOpenCleanupOwner::new(task);
    assert!(
        tokio::time::timeout(
            Duration::from_millis(30),
            owner.close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        )
        .await
        .is_err()
    );
    assert!(
        owner
            .close_until(tokio::time::Instant::now() + Duration::from_millis(30))
            .await
            .is_err()
    );
    release.send(()).expect("release open");
    owner
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("retry cleanup");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_deadline_retains_device_until_blocking_control_returns() {
    let (release, gate) = std_mpsc::channel();
    let (started, started_rx) = tokio::sync::oneshot::channel();
    let (transport, _peer, registry, _) = mock_session(Some(gate), Some(started));
    let handle = registry.sessions().pop().expect("registered session");
    let closing_handle = handle.clone();
    let task = tokio::spawn(async move {
        handle
            .set_line_control(SerialLineControl {
                dtr: Some(true),
                rts: None,
                ..SerialLineControl::default()
            })
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), started_rx)
        .await
        .expect("start deadline")
        .expect("control started");
    assert!(
        tokio::time::timeout(Duration::from_millis(30), transport.control.wait_exit())
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(
            Duration::from_millis(30),
            transport
                .control
                .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        )
        .await
        .is_err()
    );
    assert!(
        transport
            .control
            .close_until(tokio::time::Instant::now() + Duration::from_millis(30))
            .await
            .is_err()
    );
    assert_eq!(registry.sessions().len(), 1);
    assert!(
        closing_handle
            .set_display_options(SerialDisplayOptions::default())
            .is_err()
    );
    assert!(closing_handle.send_hex("41").await.is_err());
    assert!(
        closing_handle
            .set_line_control(SerialLineControl::default())
            .await
            .is_err()
    );
    release.send(()).expect("release control");
    task.await
        .expect("control task")
        .expect("control completes");
    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .expect("retry close");
    assert!(registry.sessions().is_empty());
}

#[tokio::test]
async fn the_speed_changes_while_the_port_stays_open() {
    let (mut transport, mut peer, registry, signals) = mock_session(None, None);
    let handle = registry.sessions().pop().expect("registered session");
    let speed = |baud_rate| SerialLineControl {
        baud_rate: Some(baud_rate),
        ..SerialLineControl::default()
    };
    let state = handle.set_line_control(SerialLineControl::default()).await.unwrap();
    assert_eq!(state.baud_rate, 9_600);
    assert_eq!(signals.lock().unwrap().baud_rate, None);

    let state = handle.set_line_control(speed(115_200)).await.unwrap();
    assert_eq!((state.baud_rate, state.dtr, state.rts), (115_200, None, None));
    assert_eq!(signals.lock().unwrap().baud_rate, Some(115_200));

    assert!(handle.set_line_control(speed(10)).await.is_err());
    let state = handle.set_line_control(SerialLineControl::default()).await.unwrap();
    assert_eq!(state.baud_rate, 115_200);

    transport.writer.write_all(b"ok").await.unwrap();
    let mut received = [0; 2];
    peer.read_exact(&mut received).await.unwrap();
    assert_eq!(&received, b"ok");
}

#[tokio::test]
async fn traffic_is_counted_in_both_directions_while_the_port_is_open() {
    use dustterm_application::sessions::{SerialDebugRegistry as _, SerialTraffic};

    let (mut transport, mut peer, registry, _) = mock_session(None, None);
    assert_eq!(registry.traffic("other-device"), None);
    assert_eq!(registry.traffic("virtual-device"), Some(SerialTraffic::default()));

    transport.writer.write_all(b"abc").await.unwrap();
    peer.read_exact(&mut [0; 3]).await.unwrap();
    peer.write_all(b"hello").await.unwrap();
    transport.reader.read_exact(&mut [0; 5]).await.unwrap();
    assert_eq!(
        registry.traffic("virtual-device"),
        Some(SerialTraffic {
            received: 5,
            sent: 3
        })
    );

    transport
        .control
        .close_until(tokio::time::Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(registry.traffic("virtual-device"), None);
}

#[tokio::test]
async fn closing_after_a_device_error_succeeds_so_the_terminal_can_reconnect() {
    let (mut transport, _peer, _, signals) = mock_session(None, None);
    signals.lock().unwrap().fail_after_bytes = Some(0);
    transport.writer.write_all(b"x").await.unwrap();
    assert!(transport.control.wait_exit().await.is_err());

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    transport.control.close_until(deadline).await.unwrap();
    assert!(transport.control.wait_exit().await.is_ok());
}
