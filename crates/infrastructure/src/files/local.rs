//! Local files. Deleting a folder does not follow symbolic links; edits are written to a temporary
//! file first.

use std::{
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use crate::storage::{AtomicCommitError, CommitMode, commit_staged_file};
use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    files::{FileAccessProvider, drag_out::DragStaging},
};
use dustterm_domain::files::{
    DeleteTargetKind, DirectoryListing, FileEndpoint, FileEntry, FileEntryKind, FilePreview,
    FileRevision, LineEnding, TextDocument, WriteTextRequest, WriteTextResult, WriteTextStrategy,
};
use sha2::{Digest, Sha256};
use tokio::{
    fs::{self, File, OpenOptions},
    io::{AsyncReadExt, AsyncWriteExt},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Default)]
pub struct LocalFileProvider;

struct LocalDragStaging {
    root: PathBuf,
    directory: Mutex<Option<tempfile::TempDir>>,
    preserve: AtomicBool,
    removed: AtomicBool,
}

#[async_trait]
impl DragStaging for LocalDragStaging {
    fn path_for(&self, name: &str) -> AppResult<PathBuf> {
        if !valid_drag_name(name) {
            return Err(AppError::invalid(
                "The file name cannot be saved safely on this computer; rename it and try again",
            ));
        }
        Ok(self.root.join(name))
    }

    fn directory(&self) -> PathBuf {
        self.root.clone()
    }

    fn preserve(&self) {
        if !self.removed.load(Ordering::Acquire) {
            self.preserve.store(true, Ordering::Release);
        }
    }

    fn is_preserved(&self) -> bool {
        self.preserve.load(Ordering::Acquire) && !self.removed.load(Ordering::Acquire)
    }

    async fn cleanup(&self) -> AppResult<()> {
        let directory = self
            .directory
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let Some(directory) = directory else {
            return if self.preserve.load(Ordering::Acquire) {
                Err(AppError::outcome_unknown("The result of the drag-out staging cleanup is unknown"))
            } else {
                Ok(())
            };
        };
        tokio::task::spawn_blocking(move || directory.close())
            .await
            .map_err(|error| AppError::infrastructure_with_source("The drag-out staging cleanup task failed", error))?
            .map_err(|error| AppError::infrastructure_with_source("Cleaning up the drag-out staging directory failed", error))?;
        self.removed.store(true, Ordering::Release);
        self.preserve.store(false, Ordering::Release);
        Ok(())
    }
}

impl Drop for LocalDragStaging {
    fn drop(&mut self) {
        let directory = self
            .directory
            .get_mut()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        let Some(directory) = directory else { return };
        let path = directory.keep();
        if self.preserve.load(Ordering::Acquire) {
            return;
        }
        if let Err(error) = std::thread::Builder::new()
            .name("dustterm-drag-cleanup".into())
            .spawn(move || {
                if let Err(error) = std::fs::remove_dir_all(&path) {
                    tracing::warn!(kind = ?error.kind(), "drag staging cleanup failed");
                }
            })
        {
            tracing::warn!(kind = ?error.kind(), "drag staging cleanup thread failed");
        }
    }
}

fn valid_drag_name(name: &str) -> bool {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.ends_with([' ', '.'])
        || name.encode_utf16().count() > 255
        || name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) {
        return false;
    }
    if let Some(number) = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        && matches!(
            number,
            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
        )
    {
        return false;
    }
    true
}

#[async_trait]
impl FileAccessProvider for LocalFileProvider {
    fn supports(&self, endpoint: &FileEndpoint) -> bool {
        matches!(endpoint, FileEndpoint::Local { .. })
    }

    async fn create_drag_staging(&self) -> AppResult<Arc<dyn DragStaging>> {
        let directory = tokio::task::spawn_blocking(|| {
            tempfile::Builder::new().prefix("dustterm-drag-").tempdir()
        })
        .await
        .map_err(|error| AppError::infrastructure_with_source("The drag-out staging creation task failed", error))?
        .map_err(|error| AppError::infrastructure_with_source("Creating the drag-out staging directory failed", error))?;
        Ok(Arc::new(LocalDragStaging {
            root: directory.path().to_path_buf(),
            directory: Mutex::new(Some(directory)),
            preserve: AtomicBool::new(false),
            removed: AtomicBool::new(false),
        }))
    }

    async fn list_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        cancellable_read(&cancellation, async {
            let directory = local_endpoint(&endpoint)?;
            let metadata = fs::metadata(directory).await.map_err(map_io_error)?;
            if !metadata.is_dir() {
                return Err(AppError::conflict("The chosen path is not a directory"));
            }
            let mut reader = fs::read_dir(directory).await.map_err(map_io_error)?;
            let mut entries = Vec::new();
            while let Some(entry) = reader.next_entry().await.map_err(map_io_error)? {
                let path = entry.path();
                let metadata = fs::symlink_metadata(&path).await.map_err(map_io_error)?;
                let kind = local_entry_kind(&metadata);
                let name = entry.file_name().to_string_lossy().into_owned();
                let is_hidden = local_entry_is_hidden(&name, &metadata);
                entries.push(FileEntry {
                    endpoint: FileEndpoint::Local { path },
                    name,
                    kind,
                    size: metadata.is_file().then_some(metadata.len()),
                    modified: metadata.modified().ok().map(format_time),
                    permissions: local_permissions(&metadata),
                    is_hidden,
                    raw: None,
                });
            }
            entries.sort_by(|left, right| {
                let left_directory = left.kind == FileEntryKind::Directory;
                let right_directory = right.kind == FileEntryKind::Directory;
                right_directory
                    .cmp(&left_directory)
                    .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            });
            Ok(DirectoryListing {
                directory: endpoint,
                entries,
            })
        })
        .await
    }

    async fn preview_file(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        max_bytes: usize,
    ) -> AppResult<FilePreview> {
        cancellable_read(&cancellation, async {
            let path = local_endpoint(&endpoint)?;
            let metadata = fs::metadata(path).await.map_err(map_io_error)?;
            if !metadata.is_file() {
                return Err(AppError::conflict("The preview target is not a regular file"));
            }
            let (bytes, truncated) = read_prefix(path, max_bytes, &cancellation).await?;
            let binary = is_binary_preview(&bytes, truncated);
            Ok(FilePreview {
                endpoint,
                bytes,
                total_size: Some(metadata.len()),
                truncated: truncated || metadata.len() > max_bytes as u64,
                binary,
                revision: Some(local_revision(&metadata, None)),
            })
        })
        .await
    }

    async fn read_text_file(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        max_bytes: usize,
    ) -> AppResult<TextDocument> {
        cancellable_read(&cancellation, async {
            let path = local_endpoint(&endpoint)?;
            let metadata = fs::symlink_metadata(path).await.map_err(map_io_error)?;
            if metadata.file_type().is_symlink() {
                return Err(AppError::unsupported(
                    "A symbolic link can be previewed, but editing needs its real file path",
                ));
            }
            if !metadata.is_file() {
                return Err(AppError::conflict("The edit target is not a regular file"));
            }
            let (bytes, truncated) = read_prefix(path, max_bytes, &cancellation).await?;
            let content = String::from_utf8(bytes.clone())
                .map_err(|_| AppError::unsupported("The file is not UTF-8 text and cannot be edited as text"))?;
            let line_ending = line_ending(&bytes);
            Ok(TextDocument {
                endpoint,
                content,
                line_ending,
                revision: local_revision(&metadata, Some(&bytes)),
                readonly: truncated || metadata.permissions().readonly(),
                truncated,
            })
        })
        .await
    }

    async fn write_text_file(
        &self,
        cancellation: CancellationToken,
        request: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        let path = local_endpoint(&request.endpoint)?;
        ensure_not_cancelled(&cancellation)?;
        let current = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Writing the file was cancelled")),
            result = fs::symlink_metadata(path) => result,
        };
        let expected_revision = match (&request.strategy, current) {
            (WriteTextStrategy::CreateNew, Ok(_)) => {
                return Err(AppError::conflict("The target to create already exists"));
            }
            (WriteTextStrategy::CreateNew, Err(error))
                if error.kind() == io::ErrorKind::NotFound =>
            {
                None
            }
            (WriteTextStrategy::CreateNew, Err(error)) => return Err(map_io_error(error)),
            (WriteTextStrategy::CompareRevision(expected), Ok(metadata)) => {
                if metadata.file_type().is_symlink() {
                    return Err(AppError::unsupported(
                        "A symbolic link can be previewed, but editing needs its real file path",
                    ));
                }
                if !metadata.is_file() {
                    return Err(AppError::conflict("The edit target is not a regular file"));
                }
                let digest = if expected.content_digest.is_some() {
                    Some(read_full_for_revision(path, expected.size, &cancellation).await?)
                } else {
                    None
                };
                if local_revision(&metadata, digest.as_deref()) != *expected {
                    return Err(AppError::conflict("The file was changed by another action while it was being edited"));
                }
                Some(expected.clone())
            }
            (WriteTextStrategy::CompareRevision(_), Err(error)) => return Err(map_io_error(error)),
            (WriteTextStrategy::ExplicitOverwrite, Ok(metadata)) => {
                if metadata.file_type().is_symlink() {
                    return Err(AppError::unsupported(
                        "A symbolic link can be previewed, but editing needs its real file path",
                    ));
                }
                if !metadata.is_file() {
                    return Err(AppError::conflict("The overwrite target is not a regular file"));
                }
                None
            }
            (WriteTextStrategy::ExplicitOverwrite, Err(error)) => return Err(map_io_error(error)),
        };

        let temporary = temporary_sibling(path, "edit");
        ensure_not_cancelled(&cancellation)?;
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .await
            .map_err(map_io_error)?;
        let write_result = tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled")),
            result = file.write_all(request.content.as_bytes()) => result,
        };
        if let Err(error) = write_result {
            drop(file);
            cleanup_temporary(&temporary).await;
            return Err(if cancellation.is_cancelled() {
                AppError::cancelled("Writing the file was cancelled")
            } else {
                map_io_error(error)
            });
        }
        let sync_result = tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled")),
            result = file.sync_all() => result,
        };
        if let Err(error) = sync_result {
            drop(file);
            cleanup_temporary(&temporary).await;
            return Err(if cancellation.is_cancelled() {
                AppError::cancelled("Writing the file was cancelled")
            } else {
                map_io_error(error)
            });
        }
        drop(file);
        match request.strategy {
            WriteTextStrategy::CreateNew => {
                ensure_before_commit(&cancellation, &temporary).await?;
                if let Err(error) = commit_file(&temporary, path, CommitMode::CreateNew).await {
                    cleanup_temporary(&temporary).await;
                    return Err(error);
                }
            }
            WriteTextStrategy::CompareRevision(_) => {
                let expected = expected_revision
                    .as_ref()
                    .ok_or_else(|| AppError::invalid("Updating a file needs the revision from when it was opened"))?;
                if let Err(error) = verify_expected_revision(path, expected, &cancellation).await {
                    cleanup_temporary(&temporary).await;
                    return Err(error);
                }
                ensure_before_commit(&cancellation, &temporary).await?;
                if let Err(error) = commit_file(&temporary, path, CommitMode::ReplaceExisting).await
                {
                    cleanup_temporary(&temporary).await;
                    return Err(error);
                }
            }
            WriteTextStrategy::ExplicitOverwrite => {
                if let Err(error) = verify_regular_edit_target(path).await {
                    cleanup_temporary(&temporary).await;
                    return Err(error);
                }
                ensure_before_commit(&cancellation, &temporary).await?;
                if let Err(error) = commit_file(&temporary, path, CommitMode::ReplaceExisting).await
                {
                    cleanup_temporary(&temporary).await;
                    return Err(error);
                }
            }
        }
        let metadata = fs::metadata(path).await.map_err(|error| {
            AppError::outcome_unknown_with_source("The local file was committed, but reading back its revision failed", error)
        })?;
        let content = request.content.as_bytes();
        Ok(WriteTextResult {
            bytes_written: content.len() as u64,
            revision: local_revision(&metadata, Some(content)),
        })
    }

    async fn create_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        let path = local_endpoint(&endpoint)?;
        ensure_not_cancelled(&cancellation)?;
        fs::create_dir(path).await.map_err(map_io_error)
    }

    async fn rename(
        &self,
        cancellation: CancellationToken,
        source: FileEndpoint,
        destination: FileEndpoint,
    ) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        let source_path = local_endpoint(&source)?;
        let destination_path = local_endpoint(&destination)?;
        ensure_not_cancelled(&cancellation)?;
        commit_file(source_path, destination_path, CommitMode::MoveNoReplace).await
    }

    async fn chmod(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        mode: u32,
    ) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(local_endpoint(&endpoint)?)
                .await
                .map_err(map_io_error)?
                .permissions();
            permissions.set_mode(mode);
            ensure_not_cancelled(&cancellation)?;
            fs::set_permissions(local_endpoint(&endpoint)?, permissions)
                .await
                .map_err(map_io_error)
        }
        #[cfg(not(unix))]
        {
            let _ = (endpoint, mode);
            Err(AppError::unsupported("This platform does not support Unix chmod permission bits"))
        }
    }

    async fn delete(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        kind: DeleteTargetKind,
    ) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        let path = local_endpoint(&endpoint)?;
        let metadata = fs::symlink_metadata(path).await.map_err(map_io_error)?;
        ensure_not_cancelled(&cancellation)?;
        match (kind, local_entry_kind(&metadata)) {
            (DeleteTargetKind::File, FileEntryKind::Directory) => {
                return Err(AppError::conflict("The target is a directory and cannot be deleted as a file"));
            }
            (DeleteTargetKind::Directory, FileEntryKind::Directory) => {
                remove_directory_tree(path, &cancellation).await
            }
            (DeleteTargetKind::Directory, _) => Err(AppError::conflict("The target is not a directory")),
            (DeleteTargetKind::File, _) => fs::remove_file(path).await.map_err(map_io_error),
        }
    }
}

async fn commit_file(source: &Path, destination: &Path, mode: CommitMode) -> AppResult<()> {
    let source = absolute_path(source).map_err(map_io_error)?;
    let destination = absolute_path(destination).map_err(map_io_error)?;
    tokio::task::spawn_blocking(move || commit_staged_file(&source, &destination, mode))
        .await
        .map_err(|error| {
            AppError::outcome_unknown_with_source("The result of the local file commit task is unknown; reload to confirm", error)
        })?
        .map_err(map_atomic_error)
}

fn absolute_path(path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn map_atomic_error(error: AtomicCommitError) -> AppError {
    match error {
        AtomicCommitError::NotCommitted(source) => {
            AppError::infrastructure_with_source("The local file is not committed yet", source)
        }
        AtomicCommitError::CommitUnknown(source) => {
            AppError::outcome_unknown_with_source("The result of the local file commit is unknown; reload to confirm", source)
        }
    }
}

fn local_endpoint(endpoint: &FileEndpoint) -> AppResult<&Path> {
    match endpoint {
        FileEndpoint::Local { path } if !path.as_os_str().is_empty() => Ok(path),
        FileEndpoint::Local { .. } => Err(AppError::invalid("The local file path cannot be empty")),
        _ => Err(AppError::unsupported("The local file adapter does not handle remote targets")),
    }
}

async fn verify_expected_revision(
    path: &Path,
    expected: &FileRevision,
    cancellation: &CancellationToken,
) -> AppResult<()> {
    ensure_not_cancelled(cancellation)?;
    verify_regular_edit_target(path).await?;
    let metadata = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Err(AppError::cancelled("Writing the file was cancelled")),
        result = fs::symlink_metadata(path) => result.map_err(map_io_error)?,
    };
    let digest = if expected.content_digest.is_some() {
        Some(read_full_for_revision(path, expected.size, cancellation).await?)
    } else {
        None
    };
    if local_revision(&metadata, digest.as_deref()) != *expected {
        return Err(AppError::conflict("The file was changed by another action before the save was committed"));
    }
    Ok(())
}

async fn verify_regular_edit_target(path: &Path) -> AppResult<()> {
    match fs::symlink_metadata(path).await {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => Ok(()),
        Ok(_) => Err(AppError::conflict("The edit target type changed while saving")),
        Err(error) => Err(map_io_error(error)),
    }
}

async fn read_prefix(
    path: &Path,
    max_bytes: usize,
    cancellation: &CancellationToken,
) -> AppResult<(Vec<u8>, bool)> {
    cancellable_read(cancellation, async {
        let file = File::open(path).await.map_err(map_io_error)?;
        let mut limited = file.take(max_bytes.saturating_add(1) as u64);
        let mut bytes = Vec::with_capacity(max_bytes.min(64 * 1024));
        limited
            .read_to_end(&mut bytes)
            .await
            .map_err(map_io_error)?;
        let truncated = bytes.len() > max_bytes;
        bytes.truncate(max_bytes);
        Ok((bytes, truncated))
    })
    .await
}

async fn read_full_for_revision(
    path: &Path,
    expected_size: u64,
    cancellation: &CancellationToken,
) -> AppResult<Vec<u8>> {
    if expected_size > dustterm_application::files::MAX_TEXT_FILE_READ_BYTES as u64 {
        return Err(AppError::unsupported(
            "A file above the editing limit cannot be compared by content revision",
        ));
    }
    cancellable_read(cancellation, async {
        let file = File::open(path).await.map_err(map_io_error)?;
        let mut limited = file.take(expected_size.saturating_add(1));
        let mut bytes = Vec::with_capacity(expected_size as usize);
        limited
            .read_to_end(&mut bytes)
            .await
            .map_err(map_io_error)?;
        if bytes.len() as u64 != expected_size {
            return Err(AppError::conflict("The file changed during the revision check"));
        }
        Ok(bytes)
    })
    .await
}

async fn cancellable_read<T>(
    cancellation: &CancellationToken,
    operation: impl Future<Output = AppResult<T>>,
) -> AppResult<T> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(AppError::cancelled("Reading the file was cancelled")),
        result = operation => result,
    }
}

async fn ensure_before_commit(cancellation: &CancellationToken, temporary: &Path) -> AppResult<()> {
    if cancellation.is_cancelled() {
        cleanup_temporary(temporary).await;
        Err(AppError::cancelled("Writing the file was cancelled"))
    } else {
        Ok(())
    }
}

fn ensure_not_cancelled(cancellation: &CancellationToken) -> AppResult<()> {
    if cancellation.is_cancelled() {
        Err(AppError::cancelled("The file action was cancelled"))
    } else {
        Ok(())
    }
}

fn local_revision(metadata: &std::fs::Metadata, content: Option<&[u8]>) -> FileRevision {
    let modified = metadata.modified().ok().map(format_time);
    FileRevision {
        size: metadata.len(),
        modified,
        permissions: local_permissions(metadata),
        content_digest: content.map(sha256_hex),
    }
}

fn local_permissions(metadata: &std::fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(metadata.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        Some(if metadata.permissions().readonly() {
            0o444
        } else {
            0o666
        })
    }
}

fn format_time(value: SystemTime) -> String {
    value
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().to_string())
        .unwrap_or_else(|_| "0".to_owned())
}

fn local_entry_kind(metadata: &std::fs::Metadata) -> FileEntryKind {
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        FileEntryKind::Symlink
    } else if file_type.is_dir() {
        FileEntryKind::Directory
    } else if file_type.is_file() {
        FileEntryKind::File
    } else {
        FileEntryKind::Other
    }
}

#[cfg(windows)]
fn local_entry_is_hidden(name: &str, metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;

    is_dot_hidden_name(name) || metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(not(windows))]
fn local_entry_is_hidden(name: &str, _metadata: &std::fs::Metadata) -> bool {
    is_dot_hidden_name(name)
}

fn is_dot_hidden_name(name: &str) -> bool {
    name.starts_with('.') && name != "." && name != ".."
}

fn line_ending(bytes: &[u8]) -> LineEnding {
    let crlf = bytes.windows(2).filter(|pair| *pair == b"\r\n").count();
    let lf = bytes
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        .saturating_sub(crlf);
    match (crlf > 0, lf > 0) {
        (true, true) => LineEnding::Mixed,
        (true, false) => LineEnding::Crlf,
        _ => LineEnding::Lf,
    }
}

fn temporary_sibling(path: &Path, purpose: &str) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("file");
    path.with_file_name(format!(
        ".{file_name}.dustterm-{purpose}-{}.partial",
        Uuid::new_v4()
    ))
}

fn remove_directory_tree<'a>(
    path: &'a Path,
    cancellation: &'a CancellationToken,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<()>> + Send + 'a>> {
    Box::pin(async move {
        ensure_not_cancelled(cancellation)?;
        let metadata = fs::symlink_metadata(path).await.map_err(map_io_error)?;
        if local_entry_kind(&metadata) != FileEntryKind::Directory {
            return Err(AppError::conflict("The target directory type changed during the recursive delete"));
        }
        let mut entries = fs::read_dir(path).await.map_err(map_io_error)?;
        while let Some(entry) = entries.next_entry().await.map_err(map_io_error)? {
            ensure_not_cancelled(cancellation)?;
            let child = entry.path();
            let child_metadata = fs::symlink_metadata(&child).await.map_err(map_io_error)?;
            if local_entry_kind(&child_metadata) == FileEntryKind::Directory {
                remove_directory_tree(&child, cancellation).await?;
            } else {
                ensure_not_cancelled(cancellation)?;
                fs::remove_file(&child).await.map_err(map_io_error)?;
            }
        }
        ensure_not_cancelled(cancellation)?;
        fs::remove_dir(path).await.map_err(map_io_error)
    })
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn map_io_error(error: io::Error) -> AppError {
    match error.kind() {
        io::ErrorKind::NotFound => AppError::not_found("The local file or directory does not exist"),
        io::ErrorKind::AlreadyExists => AppError::conflict("The local target already exists"),
        io::ErrorKind::PermissionDenied => AppError::conflict("Insufficient permissions for the local file"),
        _ => AppError::infrastructure_with_source("The local file action failed", error),
    }
}

async fn cleanup_temporary(path: &Path) {
    if let Err(error) = fs::remove_file(path).await
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(error_kind = ?error.kind(), "Cleaning up the local temporary file failed");
    }
}

fn is_binary_preview(bytes: &[u8], truncated: bool) -> bool {
    if bytes.contains(&0) {
        return true;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => false,
        Err(error) => !truncated || error.error_len().is_some(),
    }
}

#[cfg(test)]
#[path = "../../tests/files/local_preview.rs"]
mod preview_tests;
