//! File use cases and ports. This layer knows saved hosts and file metadata only; paths, SFTP and
//! storage belong to the infrastructure.

use std::{path::PathBuf, sync::Arc};

use async_trait::async_trait;
use dustterm_domain::files::{
    BookmarkTarget, DeleteTargetKind, DirectoryListing, FileBookmark, FileEndpoint, FileEntry,
    FilePreview, TextDocument, WriteTextRequest, WriteTextResult, WriteTextStrategy,
};
use tokio_util::sync::CancellationToken;

use crate::{AppError, AppResult};

pub mod clipboard_download;
pub mod drag_manifest;
pub mod drag_out;
pub mod editor;

pub const MAX_TEXT_FILE_READ_BYTES: usize = dustterm_domain::files::editor::MAX_EDITOR_BYTES;

pub const MAX_FILE_PREVIEW_BYTES: usize = 8 * 1024 * 1024;

#[async_trait]
pub trait FileAccessProvider: Send + Sync + 'static {
    fn supports(&self, endpoint: &FileEndpoint) -> bool;

    async fn create_drag_staging(&self) -> AppResult<Arc<dyn drag_out::DragStaging>> {
        Err(AppError::unsupported("The current file adapter does not support drag-out staging"))
    }

    async fn list_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<DirectoryListing>;

    async fn preview_file(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        max_bytes: usize,
    ) -> AppResult<FilePreview>;

    async fn read_text_file(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        max_bytes: usize,
    ) -> AppResult<TextDocument>;

    async fn write_text_file(
        &self,
        cancellation: CancellationToken,
        request: WriteTextRequest,
    ) -> AppResult<WriteTextResult>;

    async fn create_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<()>;

    async fn rename(
        &self,
        cancellation: CancellationToken,
        source: FileEndpoint,
        destination: FileEndpoint,
    ) -> AppResult<()>;

    async fn chmod(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        mode: u32,
    ) -> AppResult<()>;

    async fn delete(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        kind: DeleteTargetKind,
    ) -> AppResult<()>;
}

#[async_trait]
pub trait FileBookmarkRepository: Send + Sync + 'static {
    async fn list(
        &self,
        cancellation: CancellationToken,
        target: BookmarkTarget,
    ) -> AppResult<Vec<FileBookmark>>;

    async fn set(
        &self,
        cancellation: CancellationToken,
        bookmark: FileBookmark,
        bookmarked: bool,
    ) -> AppResult<Vec<FileBookmark>>;
}

#[derive(Clone)]
pub struct FileService {
    providers: Arc<[Arc<dyn FileAccessProvider>]>,
    bookmarks: Arc<dyn FileBookmarkRepository>,
}

impl FileService {
    pub fn new(
        providers: Vec<Arc<dyn FileAccessProvider>>,
        bookmarks: Arc<dyn FileBookmarkRepository>,
    ) -> AppResult<Self> {
        if providers.is_empty() {
            return Err(AppError::unsupported("No file system adapter is registered"));
        }
        Ok(Self {
            providers: providers.into(),
            bookmarks,
        })
    }

    fn provider_for(&self, endpoint: &FileEndpoint) -> AppResult<Arc<dyn FileAccessProvider>> {
        let mut matched = self
            .providers
            .iter()
            .filter(|provider| provider.supports(endpoint));
        let provider = matched
            .next()
            .cloned()
            .ok_or_else(|| AppError::unsupported("The current file target has no usable adapter"))?;
        if matched.next().is_some() {
            return Err(AppError::infrastructure("The file target matches several adapters"));
        }
        Ok(provider)
    }

    pub async fn create_drag_staging(&self) -> AppResult<Arc<dyn drag_out::DragStaging>> {
        self.provider_for(&FileEndpoint::Local {
            path: PathBuf::from("."),
        })?
        .create_drag_staging()
        .await
    }

    pub async fn list_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        ensure_not_cancelled(&cancellation)?;
        self.provider_for(&endpoint)?
            .list_directory(cancellation, endpoint)
            .await
    }

    pub async fn inspect_local_transfer_source(
        &self,
        cancellation: CancellationToken,
        path: PathBuf,
    ) -> AppResult<FileEntry> {
        ensure_not_cancelled(&cancellation)?;
        let endpoint = FileEndpoint::Local { path: path.clone() };
        let parent = path
            .parent()
            .ok_or_else(|| AppError::invalid("The upload source must be a specific local item"))?;
        let parent_endpoint = FileEndpoint::Local {
            path: parent.to_path_buf(),
        };
        let provider = self.provider_for(&parent_endpoint)?;
        if !provider.supports(&endpoint) {
            return Err(AppError::unsupported("The local file adapter does not support this upload source"));
        }
        let listing = provider
            .list_directory(cancellation, parent_endpoint)
            .await?;
        listing
            .entries
            .into_iter()
            .find(|entry| entry.endpoint == endpoint)
            .ok_or_else(|| AppError::not_found("The local upload source no longer exists or cannot be listed"))
    }

    pub async fn preview_file(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        max_bytes: usize,
    ) -> AppResult<FilePreview> {
        ensure_not_cancelled(&cancellation)?;
        if max_bytes == 0 {
            return Err(AppError::invalid("The preview limit must be greater than zero"));
        }
        self.provider_for(&endpoint)?
            .preview_file(
                cancellation,
                endpoint,
                max_bytes.min(MAX_FILE_PREVIEW_BYTES),
            )
            .await
    }

    pub async fn read_text_file(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        max_bytes: usize,
    ) -> AppResult<TextDocument> {
        ensure_not_cancelled(&cancellation)?;
        if max_bytes == 0 {
            return Err(AppError::invalid("The text read limit must be greater than zero"));
        }
        self.provider_for(&endpoint)?
            .read_text_file(
                cancellation,
                endpoint,
                max_bytes.min(MAX_TEXT_FILE_READ_BYTES),
            )
            .await
    }

    pub async fn write_text_file(
        &self,
        cancellation: CancellationToken,
        request: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        ensure_not_cancelled(&cancellation)?;
        validate_write_text_request(&request)?;
        self.provider_for(&request.endpoint)?
            .write_text_file(cancellation, request)
            .await
    }

    pub async fn create_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        self.provider_for(&endpoint)?
            .create_directory(cancellation, endpoint)
            .await
    }

    pub async fn rename(
        &self,
        cancellation: CancellationToken,
        source: FileEndpoint,
        destination: FileEndpoint,
    ) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        if !source.same_filesystem(&destination) {
            return Err(AppError::unsupported("The rename source and target must be on the same file system"));
        }
        let provider = self.provider_for(&source)?;
        if !provider.supports(&destination) {
            return Err(AppError::unsupported("The rename target must be on the same file system"));
        }
        provider.rename(cancellation, source, destination).await
    }

    pub async fn chmod(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        mode: u32,
    ) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        if mode > 0o7777 {
            return Err(AppError::invalid("The file permissions are outside the supported range"));
        }
        self.provider_for(&endpoint)?
            .chmod(cancellation, endpoint, mode)
            .await
    }

    pub async fn delete(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        kind: DeleteTargetKind,
    ) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        self.provider_for(&endpoint)?
            .delete(cancellation, endpoint, kind)
            .await
    }

    pub async fn list_bookmarks(
        &self,
        cancellation: CancellationToken,
        target: BookmarkTarget,
    ) -> AppResult<Vec<FileBookmark>> {
        ensure_not_cancelled(&cancellation)?;
        self.bookmarks.list(cancellation, target).await
    }

    pub async fn set_bookmark(
        &self,
        cancellation: CancellationToken,
        bookmark: FileBookmark,
        bookmarked: bool,
    ) -> AppResult<Vec<FileBookmark>> {
        ensure_not_cancelled(&cancellation)?;
        self.bookmarks.set(cancellation, bookmark, bookmarked).await
    }
}

fn ensure_not_cancelled(cancellation: &CancellationToken) -> AppResult<()> {
    if cancellation.is_cancelled() {
        Err(AppError::cancelled("The file action was cancelled"))
    } else {
        Ok(())
    }
}

fn validate_write_text_request(request: &WriteTextRequest) -> AppResult<()> {
    if request.content.len() > MAX_TEXT_FILE_READ_BYTES {
        return Err(AppError::invalid("The text exceeds the 10 MiB editing limit"));
    }
    match &request.strategy {
        WriteTextStrategy::CompareRevision(revision)
            if revision.content_digest.as_ref().is_some_and(|digest| {
                digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            }) =>
        {
            Err(AppError::invalid("The text revision digest is invalid"))
        }
        _ => Ok(()),
    }
}
