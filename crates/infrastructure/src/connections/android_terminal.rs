//! Counts the bytes of terminals of phones, for the RX and TX lamps.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
};

use async_trait::async_trait;
use dustterm_application::{
    connections::android::{AndroidDeviceService, AndroidTerminal},
    sessions::{SessionTransport, SessionTransportFactory, SessionTransportOpenError},
};
use dustterm_domain::sessions::{SessionTarget, TerminalSize};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::CancellationToken;

/// Opens local terminals and counts the bytes of those that are `adb shell`.
pub struct AndroidTerminalFactory {
    local: Arc<dyn SessionTransportFactory>,
    phones: Arc<AndroidDeviceService>,
}

impl AndroidTerminalFactory {
    pub fn new(local: Arc<dyn SessionTransportFactory>, phones: Arc<AndroidDeviceService>) -> Self {
        Self { local, phones }
    }
}

#[async_trait]
impl SessionTransportFactory for AndroidTerminalFactory {
    async fn open(
        &self,
        target: &SessionTarget,
        size: TerminalSize,
        cancel: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        let mut transport = self.local.open(target, size, cancel).await?;
        let SessionTarget::Local(target) = target else {
            return Ok(transport);
        };
        // The output ends together with the terminal, but the input stays until the tab is
        // closed, so it does not keep the terminal open.
        if let Some(terminal) = self.phones.terminal(target).map(Arc::new) {
            transport.writer = Box::pin(CountedInput {
                stream: transport.writer,
                terminal: Arc::downgrade(&terminal),
            });
            transport.reader = Box::pin(CountedOutput {
                stream: transport.reader,
                terminal,
            });
        }
        Ok(transport)
    }
}

struct CountedOutput {
    stream: Pin<Box<dyn AsyncRead + Send>>,
    terminal: Arc<AndroidTerminal>,
}

impl AsyncRead for CountedOutput {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        ready!(self.stream.as_mut().poll_read(context, buffer))?;
        self.terminal.received(buffer.filled().len() - before);
        Poll::Ready(Ok(()))
    }
}

struct CountedInput {
    stream: Pin<Box<dyn AsyncWrite + Send>>,
    terminal: std::sync::Weak<AndroidTerminal>,
}

impl AsyncWrite for CountedInput {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let count = ready!(self.stream.as_mut().poll_write(context, bytes))?;
        if let Some(terminal) = self.terminal.upgrade() {
            terminal.sent(count);
        }
        Poll::Ready(Ok(count))
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.stream.as_mut().poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.stream.as_mut().poll_shutdown(context)
    }
}
