//! Port that reads and exports snippet JSON files with size limits.

use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use super::{AppError, AppResult, MAX_SNIPPET_TRANSFER_BYTES};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnippetTransferFileConfirmation {
    AtomicCommit,
    ReadBackConfirmed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnippetTransferFileWriteReceipt {
    pub bytes_written: usize,
    pub confirmation: SnippetTransferFileConfirmation,
}

#[async_trait]
pub trait SnippetTransferFilePort: Send + Sync + 'static {
    async fn read_import_file(
        &self,
        path: PathBuf,
        max_bytes: usize,
        cancellation: CancellationToken,
    ) -> AppResult<String>;

    async fn write_export_file(
        &self,
        path: PathBuf,
        source: String,
        max_bytes: usize,
        cancellation: CancellationToken,
    ) -> AppResult<SnippetTransferFileWriteReceipt>;
}

#[derive(Clone)]
pub struct SnippetTransferFileService {
    port: Arc<dyn SnippetTransferFilePort>,
}

impl SnippetTransferFileService {
    pub fn new(port: Arc<dyn SnippetTransferFilePort>) -> Self {
        Self { port }
    }

    pub async fn read_import_file(
        &self,
        path: PathBuf,
        cancellation: CancellationToken,
    ) -> AppResult<String> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Reading the snippet import file was cancelled"));
        }
        if path.as_os_str().is_empty() {
            return Err(AppError::invalid("The snippet import file path is invalid"));
        }

        let source = self
            .port
            .read_import_file(path, MAX_SNIPPET_TRANSFER_BYTES, cancellation)
            .await?;
        if source.len() > MAX_SNIPPET_TRANSFER_BYTES {
            return Err(AppError::invalid("The snippet import file exceeds the 32 MiB limit"));
        }
        Ok(source)
    }

    pub async fn write_export_file(
        &self,
        path: PathBuf,
        source: String,
        cancellation: CancellationToken,
    ) -> AppResult<SnippetTransferFileWriteReceipt> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Writing the snippet export file was cancelled"));
        }
        if path.as_os_str().is_empty() {
            return Err(AppError::invalid("The snippet export file path is invalid"));
        }
        if source.len() > MAX_SNIPPET_TRANSFER_BYTES {
            return Err(AppError::invalid("The snippet export file exceeds the 32 MiB limit"));
        }

        self.port
            .write_export_file(path, source, MAX_SNIPPET_TRANSFER_BYTES, cancellation)
            .await
    }
}
