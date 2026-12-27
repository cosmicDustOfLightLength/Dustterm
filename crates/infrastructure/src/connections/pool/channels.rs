//! SFTP and command channels of the connection pool. A channel returns its place when it ends; if
//! the pool is full, it owns a separate connection and closes it.

use std::{
    io,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use async_trait::async_trait;
use dustterm_application::{
    AppResult,
    connections::{
        CommandEvent, CommandInputHandle, CommandStreamHandle, RemoteCommandStream,
        RemoteConnectionLease, SftpChannelHandle,
    },
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    time::Instant,
};

use super::{
    POOL_EVICT_CLOSE_TIMEOUT,
    lease::{ActiveChannelGuard, should_evict_entry},
};

pub(super) struct PooledSftpChannel {
    pub(super) inner: SftpChannelHandle,
    pub(super) guard: ActiveChannelGuard,
}

impl PooledSftpChannel {
    fn observe_io_error(&self, error: &io::Error) {
        if matches!(
            error.kind(),
            io::ErrorKind::BrokenPipe
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::UnexpectedEof
        ) {
            self.guard.entry().mark_broken();
        }
    }
}

impl AsyncRead for PooledSftpChannel {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Poll::Ready(Err(ref error)) = result {
            self.observe_io_error(error);
        }
        result
    }
}

impl AsyncWrite for PooledSftpChannel {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, buf);
        if let Poll::Ready(Err(ref error)) = result {
            self.observe_io_error(error);
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.inner).poll_flush(cx);
        if let Poll::Ready(Err(ref error)) = result {
            self.observe_io_error(error);
        }
        result
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub(super) struct PooledCommandStream {
    pub(super) inner: CommandStreamHandle,
    pub(super) guard: Option<ActiveChannelGuard>,
}

#[async_trait]
impl RemoteCommandStream for PooledCommandStream {
    async fn next_event(&mut self) -> AppResult<Option<CommandEvent>> {
        let result = self.inner.next_event().await;
        if let Err(ref error) = result
            && let Some(guard) = self.guard.as_ref()
            && should_evict_entry(guard.entry(), error)
        {
            guard.entry().mark_broken();
        }
        result
    }

    fn input_handle(&self) -> CommandInputHandle {
        self.inner.input_handle()
    }

    async fn close_until(&mut self, deadline: Instant) -> AppResult<()> {
        let result = self.inner.close_until(deadline).await;
        if let Err(ref error) = result
            && let Some(guard) = self.guard.as_ref()
            && should_evict_entry(guard.entry(), error)
        {
            guard.entry().mark_broken();
        }
        if result.is_ok() {
            self.guard.take();
        }
        result
    }
}

pub(super) struct UnpooledSftpChannel {
    inner: SftpChannelHandle,
    lease: Option<Arc<RemoteConnectionLease>>,
}

impl UnpooledSftpChannel {
    pub(super) fn new(inner: SftpChannelHandle, lease: RemoteConnectionLease) -> Self {
        Self {
            inner,
            lease: Some(Arc::new(lease)),
        }
    }
}

impl Drop for UnpooledSftpChannel {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let deadline = Instant::now() + POOL_EVICT_CLOSE_TIMEOUT;
                let _ = lease
                    .close_until(deadline, "SSH unpooled fallback SFTP channel dropped")
                    .await;
            });
        }
    }
}

impl AsyncRead for UnpooledSftpChannel {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for UnpooledSftpChannel {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub(super) struct UnpooledCommandStream {
    inner: CommandStreamHandle,
    lease: Option<Arc<RemoteConnectionLease>>,
}

impl UnpooledCommandStream {
    pub(super) fn new(inner: CommandStreamHandle, lease: RemoteConnectionLease) -> Self {
        Self {
            inner,
            lease: Some(Arc::new(lease)),
        }
    }
}

impl Drop for UnpooledCommandStream {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take()
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            handle.spawn(async move {
                let deadline = Instant::now() + POOL_EVICT_CLOSE_TIMEOUT;
                let _ = lease
                    .close_until(deadline, "SSH unpooled fallback command stream dropped")
                    .await;
            });
        }
    }
}

#[async_trait]
impl RemoteCommandStream for UnpooledCommandStream {
    async fn next_event(&mut self) -> AppResult<Option<CommandEvent>> {
        self.inner.next_event().await
    }

    fn input_handle(&self) -> CommandInputHandle {
        self.inner.input_handle()
    }

    async fn close_until(&mut self, deadline: Instant) -> AppResult<()> {
        let stream_result = self.inner.close_until(deadline).await;
        if let Some(lease) = self.lease.take() {
            let lease_result = lease
                .close_until(deadline, "SSH unpooled fallback command stream closed")
                .await;
            return stream_result.and(lease_result);
        }
        stream_result
    }
}
