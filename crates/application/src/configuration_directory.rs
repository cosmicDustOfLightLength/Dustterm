//! Opens the configuration folder when the user asks for it.

use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use crate::{AppError, AppResult};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigurationDirectoryKind {
    Root,
    Snippets,
    SessionLogs,
    /// Program log and crash reports (logs).
    Logs,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OpenConfigurationDirectoryResult {
    RequestAccepted { kind: ConfigurationDirectoryKind },
}

#[async_trait]
pub trait ConfigurationDirectoryPort: Send + Sync + 'static {
    async fn request_open(
        &self,
        kind: ConfigurationDirectoryKind,
        cancellation: CancellationToken,
    ) -> AppResult<()>;

    async fn request_reveal_session_log(
        &self,
        _file_name: String,
        _cancellation: CancellationToken,
    ) -> AppResult<()> {
        Err(AppError::unsupported("This build cannot locate recording files"))
    }
}

#[derive(Clone)]
pub struct ConfigurationDirectoryService {
    port: Arc<dyn ConfigurationDirectoryPort>,
}

impl ConfigurationDirectoryService {
    pub fn new(port: Arc<dyn ConfigurationDirectoryPort>) -> Self {
        Self { port }
    }

    pub async fn open(
        &self,
        kind: ConfigurationDirectoryKind,
        cancellation: CancellationToken,
    ) -> AppResult<OpenConfigurationDirectoryResult> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The request to open the configuration folder was cancelled"));
        }

        self.port.request_open(kind, cancellation).await?;
        Ok(OpenConfigurationDirectoryResult::RequestAccepted { kind })
    }

    pub async fn reveal_session_log(
        &self,
        file_name: String,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Locating the recording file was cancelled"));
        }

        self.port
            .request_reveal_session_log(file_name, cancellation)
            .await
    }
}
