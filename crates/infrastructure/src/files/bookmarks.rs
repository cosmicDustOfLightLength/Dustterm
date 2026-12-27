//! Path bookmarks in JSON.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use crate::storage::{AtomicCommitError, CommitMode, commit_staged_file};
use async_trait::async_trait;
use dustterm_application::{AppError, AppResult, files::FileBookmarkRepository};
use dustterm_domain::files::{BookmarkTarget, FileBookmark};
use serde::{Deserialize, Serialize};
use tokio::{
    fs::{self, OpenOptions},
    io::AsyncWriteExt,
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const BOOKMARK_SCHEMA_VERSION: u32 = 1;
const BOOKMARK_LIMIT_PER_TARGET: usize = 100;
const MAX_BOOKMARK_PATH_BYTES: usize = 4_096;
const MAX_BOOKMARK_LABEL_CHARS: usize = 200;

#[derive(Clone)]
pub struct JsonFileBookmarkRepository {
    path: Arc<PathBuf>,
    write_lock: Arc<Mutex<()>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BookmarkDocument {
    bookmarks: Vec<FileBookmark>,
    schema_version: u32,
}

impl JsonFileBookmarkRepository {
    pub fn new(config_root: impl Into<PathBuf>) -> Self {
        Self {
            path: Arc::new(config_root.into().join("data").join("sftp-bookmarks.json")),
            write_lock: Arc::new(Mutex::new(())),
        }
    }

    async fn read_document(&self, cancellation: &CancellationToken) -> AppResult<BookmarkDocument> {
        let raw = match tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Reading the bookmarks was cancelled")),
            result = fs::read_to_string(self.path.as_ref()) => result,
        } {
            Ok(raw) => raw,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(empty_document()),
            Err(error) => return Err(map_io_error(error)),
        };
        let document: BookmarkDocument = serde_json::from_str(&raw)
            .map_err(|_| AppError::configuration_corrupt("SFTP path bookmark"))?;
        validate_document(&document)?;
        Ok(document)
    }

    async fn write_document(
        &self,
        document: &BookmarkDocument,
        cancellation: &CancellationToken,
    ) -> AppResult<()> {
        validate_document(document)?;
        ensure_not_cancelled(cancellation)?;
        let mut encoded = serde_json::to_vec_pretty(document)
            .map_err(|_| AppError::infrastructure("The SFTP path bookmark cannot be encoded"))?;
        encoded.push(b'\n');
        let parent = self
            .path
            .parent()
            .ok_or_else(|| AppError::invalid("The SFTP bookmark file path is invalid"))?;
        fs::create_dir_all(parent).await.map_err(map_io_error)?;
        ensure_not_cancelled(cancellation)?;
        let temporary = temporary_sibling(self.path.as_ref());
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .await
            .map_err(map_io_error)?;
        let write_result = tokio::select! {
            biased;
            _ = cancellation.cancelled() => None,
            result = file.write_all(&encoded) => Some(result),
        };
        match write_result {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                drop(file);
                cleanup_temporary(&temporary).await;
                return Err(map_io_error(error));
            }
            None => {
                drop(file);
                cleanup_temporary(&temporary).await;
                return Err(AppError::cancelled("Updating the bookmark was cancelled"));
            }
        }
        let sync_result = tokio::select! {
            biased;
            _ = cancellation.cancelled() => None,
            result = file.sync_all() => Some(result),
        };
        match sync_result {
            Some(Ok(())) => {}
            Some(Err(error)) => {
                drop(file);
                cleanup_temporary(&temporary).await;
                return Err(map_io_error(error));
            }
            None => {
                drop(file);
                cleanup_temporary(&temporary).await;
                return Err(AppError::cancelled("Updating the bookmark was cancelled"));
            }
        }
        drop(file);
        ensure_before_commit(cancellation, &temporary).await?;
        let mode = match fs::symlink_metadata(self.path.as_ref()).await {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                cleanup_temporary(&temporary).await;
                return Err(AppError::conflict("The SFTP bookmark target is not a regular file"));
            }
            Ok(_) => CommitMode::ReplaceExisting,
            Err(error) if error.kind() == io::ErrorKind::NotFound => CommitMode::CreateNew,
            Err(error) => {
                cleanup_temporary(&temporary).await;
                return Err(map_io_error(error));
            }
        };
        ensure_before_commit(cancellation, &temporary).await?;
        let source = absolute_path(&temporary).map_err(map_io_error)?;
        let destination = absolute_path(self.path.as_ref()).map_err(map_io_error)?;
        let commit =
            tokio::task::spawn_blocking(move || commit_staged_file(&source, &destination, mode))
                .await
                .map_err(|error| {
                    AppError::outcome_unknown_with_source(
                        "The result of the SFTP bookmark commit task is unknown; reload to confirm",
                        error,
                    )
                })?;
        if let Err(error) = commit {
            cleanup_temporary(&temporary).await;
            return Err(map_commit_error(error));
        }
        Ok(())
    }
}

#[async_trait]
impl FileBookmarkRepository for JsonFileBookmarkRepository {
    async fn list(
        &self,
        cancellation: CancellationToken,
        target: BookmarkTarget,
    ) -> AppResult<Vec<FileBookmark>> {
        ensure_not_cancelled(&cancellation)?;
        validate_target(&target)?;
        let _guard = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Reading the bookmarks was cancelled")),
            guard = self.write_lock.lock() => guard,
        };
        let document = self.read_document(&cancellation).await?;
        let mut bookmarks = document
            .bookmarks
            .into_iter()
            .filter(|bookmark| bookmark.target == target)
            .collect::<Vec<_>>();
        sort_bookmarks(&mut bookmarks);
        Ok(bookmarks)
    }

    async fn set(
        &self,
        cancellation: CancellationToken,
        mut bookmark: FileBookmark,
        bookmarked: bool,
    ) -> AppResult<Vec<FileBookmark>> {
        ensure_not_cancelled(&cancellation)?;
        validate_target(&bookmark.target)?;
        bookmark.path = normalize_bookmark_path(&bookmark.target, &bookmark.path)?;
        bookmark.label = normalize_label(bookmark.label.take())?;
        let _guard = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Updating the bookmark was cancelled")),
            guard = self.write_lock.lock() => guard,
        };
        let mut document = self.read_document(&cancellation).await?;
        let existing = document
            .bookmarks
            .iter()
            .position(|item| item.target == bookmark.target && item.path == bookmark.path);
        let changed = if bookmarked {
            if existing.is_some() {
                false
            } else {
                let target_count = document
                    .bookmarks
                    .iter()
                    .filter(|item| item.target == bookmark.target)
                    .count();
                if target_count >= BOOKMARK_LIMIT_PER_TARGET {
                    return Err(AppError::conflict("Each file target can have at most 100 path bookmarks"));
                }
                bookmark.created_at_unix_ms = current_unix_ms();
                document.bookmarks.push(bookmark.clone());
                true
            }
        } else if let Some(index) = existing {
            document.bookmarks.remove(index);
            true
        } else {
            false
        };
        if changed {
            sort_bookmarks(&mut document.bookmarks);
            self.write_document(&document, &cancellation).await?;
        }
        let mut output = document
            .bookmarks
            .into_iter()
            .filter(|item| item.target == bookmark.target)
            .collect::<Vec<_>>();
        sort_bookmarks(&mut output);
        Ok(output)
    }
}

fn empty_document() -> BookmarkDocument {
    BookmarkDocument {
        bookmarks: Vec::new(),
        schema_version: BOOKMARK_SCHEMA_VERSION,
    }
}

fn validate_document(document: &BookmarkDocument) -> AppResult<()> {
    if document.schema_version != BOOKMARK_SCHEMA_VERSION {
        return Err(AppError::configuration_corrupt("SFTP path bookmark"));
    }
    let mut unique = HashSet::new();
    let mut counts = std::collections::HashMap::<BookmarkTarget, usize>::new();
    for bookmark in &document.bookmarks {
        validate_target(&bookmark.target)?;
        if bookmark.created_at_unix_ms < 0
            || normalize_bookmark_path(&bookmark.target, &bookmark.path)? != bookmark.path
        {
            return Err(AppError::configuration_corrupt("SFTP path bookmark"));
        }
        let count = counts.entry(bookmark.target.clone()).or_default();
        *count += 1;
        if *count > BOOKMARK_LIMIT_PER_TARGET
            || !unique.insert((bookmark.target.clone(), bookmark.path.clone()))
        {
            return Err(AppError::configuration_corrupt("SFTP path bookmark"));
        }
        if normalize_label(bookmark.label.clone())? != bookmark.label {
            return Err(AppError::configuration_corrupt("SFTP path bookmark"));
        }
    }
    Ok(())
}

fn validate_target(target: &BookmarkTarget) -> AppResult<()> {
    let safe_identifier = |value: &str| {
        !value.trim().is_empty() && value.len() <= 512 && !value.chars().any(char::is_control)
    };
    match target {
        BookmarkTarget::Local => Ok(()),
        BookmarkTarget::Remote { host_id } if safe_identifier(host_id.as_str()) => Ok(()),
        BookmarkTarget::Container {
            host_id,
            container_id,
            ..
        } if host_id
            .as_ref()
            .is_none_or(|id| safe_identifier(id.as_str()))
            && safe_identifier(container_id) =>
        {
            Ok(())
        }
        _ => Err(AppError::invalid("The file bookmark target is invalid")),
    }
}

fn normalize_bookmark_path(target: &BookmarkTarget, path: &str) -> AppResult<String> {
    if path.chars().any(char::is_control) {
        return Err(AppError::invalid("The file bookmark path cannot contain control characters"));
    }
    let normalized = match target {
        BookmarkTarget::Local => path.trim().to_owned(),
        BookmarkTarget::Remote { .. } | BookmarkTarget::Container { .. } => {
            let mut value = path.trim().replace('\\', "/");
            if value.is_empty() {
                value.push('/');
            } else if !value.starts_with('/') {
                value.insert(0, '/');
            }
            while value.contains("//") {
                value = value.replace("//", "/");
            }
            if value.len() > 1 {
                value = value.trim_end_matches('/').to_owned();
            }
            value
        }
    };
    if normalized.is_empty() || normalized.len() > MAX_BOOKMARK_PATH_BYTES {
        return Err(AppError::invalid("The file bookmark path length is invalid"));
    }
    Ok(normalized)
}

fn normalize_label(label: Option<String>) -> AppResult<Option<String>> {
    let Some(label) = label else { return Ok(None) };
    let label = label.trim();
    if label.chars().any(char::is_control) || label.chars().count() > MAX_BOOKMARK_LABEL_CHARS {
        return Err(AppError::invalid("The file bookmark name is invalid"));
    }
    Ok((!label.is_empty()).then(|| label.to_owned()))
}

fn sort_bookmarks(bookmarks: &mut [FileBookmark]) {
    bookmarks.sort_by(|left, right| {
        right
            .created_at_unix_ms
            .cmp(&left.created_at_unix_ms)
            .then_with(|| left.path.cmp(&right.path))
    });
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn temporary_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("bookmarks");
    path.with_file_name(format!(".{name}-{}.partial", Uuid::new_v4()))
}

fn absolute_path(path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn map_commit_error(error: AtomicCommitError) -> AppError {
    match error {
        AtomicCommitError::NotCommitted(source) => {
            AppError::infrastructure_with_source("The SFTP bookmark is not committed yet", source)
        }
        AtomicCommitError::CommitUnknown(source) => {
            AppError::outcome_unknown_with_source("The result of the SFTP bookmark commit is unknown; reload to confirm", source)
        }
    }
}

fn ensure_not_cancelled(cancellation: &CancellationToken) -> AppResult<()> {
    if cancellation.is_cancelled() {
        Err(AppError::cancelled("The bookmark action was cancelled"))
    } else {
        Ok(())
    }
}

async fn ensure_before_commit(cancellation: &CancellationToken, temporary: &Path) -> AppResult<()> {
    if cancellation.is_cancelled() {
        cleanup_temporary(temporary).await;
        Err(AppError::cancelled("Updating the bookmark was cancelled"))
    } else {
        Ok(())
    }
}

async fn cleanup_temporary(path: &Path) {
    if let Err(error) = fs::remove_file(path).await
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(error_kind = ?error.kind(), "Cleaning up the temporary bookmark file failed");
    }
}

fn map_io_error(error: io::Error) -> AppError {
    match error.kind() {
        io::ErrorKind::PermissionDenied => AppError::conflict("Insufficient permissions for the SFTP bookmark file"),
        _ => AppError::infrastructure_with_source("The SFTP bookmark store failed", error),
    }
}
