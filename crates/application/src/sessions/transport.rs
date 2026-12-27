//! Async input and output that a local PTY, an SSH channel or a container exec provides.

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use dustterm_domain::connections::RemoteShellDialect;
use dustterm_domain::sessions::{SessionExitStatus, TerminalSize};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{AppError, AppResult};
use dustterm_domain::sessions::SessionTarget;

#[async_trait]
pub trait SessionOpenCleanupOwner: Send + Sync {
    async fn close_until(&self, deadline: Instant) -> AppResult<()>;
}

#[must_use = "open cleanup owners must be retained by SessionManager"]
pub struct SessionTransportOpenError {
    error: AppError,
    cleanup: Option<Arc<dyn SessionOpenCleanupOwner>>,
}

impl SessionTransportOpenError {
    pub fn new(error: AppError) -> Self {
        Self {
            error,
            cleanup: None,
        }
    }

    pub fn with_cleanup(error: AppError, cleanup: Arc<dyn SessionOpenCleanupOwner>) -> Self {
        Self {
            error,
            cleanup: Some(cleanup),
        }
    }

    pub fn into_parts(self) -> (AppError, Option<Arc<dyn SessionOpenCleanupOwner>>) {
        (self.error, self.cleanup)
    }
}

impl From<AppError> for SessionTransportOpenError {
    fn from(error: AppError) -> Self {
        Self::new(error)
    }
}

impl std::fmt::Debug for SessionTransportOpenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionTransportOpenError")
            .field("error", &self.error)
            .field("has_cleanup_owner", &self.cleanup.is_some())
            .finish()
    }
}

impl std::fmt::Display for SessionTransportOpenError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&self.error, formatter)
    }
}

impl std::error::Error for SessionTransportOpenError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

pub struct SessionTransport {
    pub reader: Pin<Box<dyn AsyncRead + Send + 'static>>,
    pub writer: Pin<Box<dyn AsyncWrite + Send + 'static>>,
    pub control: Arc<dyn SessionTransportControl>,
    pub shell_dialect: RemoteShellDialect,
    pub process_id: Option<u32>,
    pub shell_integration_enabled: bool,
    pub shell_editing_nonce: Option<String>,
}

impl SessionTransport {
    pub fn new<R, W, C>(reader: R, writer: W, control: C) -> Self
    where
        R: AsyncRead + Send + 'static,
        W: AsyncWrite + Send + 'static,
        C: SessionTransportControl + 'static,
    {
        Self {
            reader: Box::pin(reader),
            writer: Box::pin(writer),
            control: Arc::new(control),
            shell_dialect: RemoteShellDialect::Unknown,
            process_id: None,
            shell_integration_enabled: false,
            shell_editing_nonce: None,
        }
    }

    pub fn with_shell_dialect(mut self, shell_dialect: RemoteShellDialect) -> Self {
        self.shell_dialect = shell_dialect;
        self
    }

    pub fn with_process_id(mut self, process_id: Option<u32>) -> Self {
        self.process_id = process_id;
        self
    }

    pub fn with_shell_integration_enabled(mut self, enabled: bool) -> Self {
        self.shell_integration_enabled = enabled;
        self
    }

    pub fn with_shell_editing_nonce(mut self, nonce: Option<String>) -> Self {
        self.shell_editing_nonce = nonce;
        self
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TerminalResizeCapability {
    #[default]
    Generic,
    WindowsConPty,
}

#[async_trait]
pub trait SessionTransportControl: Send + Sync {
    fn bind_session(
        &self,
        _session_id: &dustterm_domain::identity::SessionId,
        _session_generation: u64,
    ) {
    }

    fn terminal_resize_capability(&self) -> TerminalResizeCapability {
        TerminalResizeCapability::Generic
    }

    async fn resize(&self, size: TerminalSize) -> AppResult<()>;

    async fn observe_child_exit(&self) -> AppResult<Option<SessionExitStatus>> {
        Ok(None)
    }

    async fn release_after_child_exit_until(&self, _deadline: Instant) -> AppResult<()> {
        Err(AppError::unsupported(
            "The terminal transport cannot release the PTY after the native child exits",
        ))
    }

    async fn close_until(&self, deadline: Instant) -> AppResult<()>;

    async fn close(&self) -> AppResult<()> {
        self.close_until(Instant::now() + Duration::from_secs(5))
            .await
    }

    async fn wait_exit(&self) -> AppResult<SessionExitStatus>;
}

#[async_trait]
pub trait SessionTransportFactory: Send + Sync {
    async fn open(
        &self,
        target: &SessionTarget,
        size: TerminalSize,
        cancel: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError>;
}

pub fn io_transport_error(error: io::Error) -> crate::AppError {
    crate::AppError::infrastructure_with_source("The terminal I/O operation failed", error)
}
