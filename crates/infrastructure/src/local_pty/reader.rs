//! Reads the output of a local terminal, with a limited queue.

use std::io::{self, Read};
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::task::{Context, Poll};
use std::thread;
use std::time::Duration;

use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::mpsc::{self, Sender, error::TrySendError};
use tokio::task::JoinHandle;

use super::expected_pty_end;

const OUTPUT_CHUNK_BYTES: usize = 4 * 1024;
const OUTPUT_QUEUE_CHUNKS: usize = 16;
const FULL_QUEUE_RETRY: Duration = Duration::from_millis(2);

pub(super) struct PtyOutputReader {
    receiver: mpsc::Receiver<io::Result<Vec<u8>>>,
    current: Vec<u8>,
    offset: usize,
    finished: bool,
}

#[derive(Debug, Default)]
pub(super) struct PtyReaderStats {
    pub(super) bytes_read: u64,
    pub(super) bytes_queued: u64,
    pub(super) end_tail_discarded_bytes: u64,
}

pub(super) fn output_reader_channel() -> (PtyOutputReader, Sender<io::Result<Vec<u8>>>) {
    let (sender, receiver) = mpsc::channel(OUTPUT_QUEUE_CHUNKS);
    (
        PtyOutputReader {
            receiver,
            current: Vec::new(),
            offset: 0,
            finished: false,
        },
        sender,
    )
}

impl AsyncRead for PtyOutputReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if output.remaining() == 0 || self.finished {
            return Poll::Ready(Ok(()));
        }

        loop {
            if self.offset < self.current.len() {
                let available = &self.current[self.offset..];
                let count = available.len().min(output.remaining());
                output.put_slice(&available[..count]);
                self.offset += count;
                return Poll::Ready(Ok(()));
            }

            self.current.clear();
            self.offset = 0;
            match self.receiver.poll_recv(context) {
                Poll::Ready(Some(Ok(chunk))) => self.current = chunk,
                Poll::Ready(Some(Err(error))) => {
                    self.finished = true;
                    return Poll::Ready(Err(error));
                }
                Poll::Ready(None) => {
                    self.finished = true;
                    return Poll::Ready(Ok(()));
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

pub(super) fn spawn_pty_reader(
    mut pty_reader: Box<dyn Read + Send>,
    sender: Sender<io::Result<Vec<u8>>>,
    closing: Arc<AtomicBool>,
    child_exited: Arc<AtomicBool>,
) -> JoinHandle<io::Result<PtyReaderStats>> {
    tokio::task::spawn_blocking(move || {
        let mut stats = PtyReaderStats::default();
        let mut buffer = [0_u8; OUTPUT_CHUNK_BYTES];
        let mut consumer_closed_while_running = false;

        loop {
            let count = match pty_reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => count,
                Err(error) if expected_pty_end(&error, &closing, &child_exited) => break,
                Err(error) => {
                    let marker = io::Error::new(error.kind(), "Reading the local PTY output failed");
                    let _ = send_output(&sender, Err(marker), &closing);
                    return Err(error);
                }
            };

            stats.bytes_read = stats.bytes_read.saturating_add(count as u64);
            if consumer_closed_while_running {
                if is_closing(&closing) {
                    stats.end_tail_discarded_bytes =
                        stats.end_tail_discarded_bytes.saturating_add(count as u64);
                }
                continue;
            }

            let chunk = buffer[..count].to_vec();
            match send_output(&sender, Ok(chunk), &closing) {
                OutputSend::Queued => {
                    stats.bytes_queued = stats.bytes_queued.saturating_add(count as u64);
                }
                OutputSend::DiscardedAfterEnd => {
                    stats.end_tail_discarded_bytes =
                        stats.end_tail_discarded_bytes.saturating_add(count as u64);
                }
                OutputSend::ReceiverClosed => {
                    consumer_closed_while_running = !is_closing(&closing);
                    if !consumer_closed_while_running {
                        stats.end_tail_discarded_bytes =
                            stats.end_tail_discarded_bytes.saturating_add(count as u64);
                    }
                }
            }
        }

        if consumer_closed_while_running {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "The local PTY output receiver closed while the session was running; the native output kept draining",
            ));
        }

        Ok(stats)
    })
}

fn send_output(
    sender: &Sender<io::Result<Vec<u8>>>,
    mut message: io::Result<Vec<u8>>,
    closing: &AtomicBool,
) -> OutputSend {
    loop {
        match sender.try_send(message) {
            Ok(()) => return OutputSend::Queued,
            Err(TrySendError::Closed(_)) => return OutputSend::ReceiverClosed,
            Err(TrySendError::Full(returned)) => {
                message = returned;
                if is_closing(closing) {
                    return OutputSend::DiscardedAfterEnd;
                }
                thread::sleep(FULL_QUEUE_RETRY);
            }
        }
    }
}

fn is_closing(closing: &AtomicBool) -> bool {
    closing.load(Ordering::Acquire)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OutputSend {
    Queued,
    DiscardedAfterEnd,
    ReceiverClosed,
}

#[cfg(test)]
#[path = "../../tests/support/local_pty_output_reader.rs"]
mod tests;
