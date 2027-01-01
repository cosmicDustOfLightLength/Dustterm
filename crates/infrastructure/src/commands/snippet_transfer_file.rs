//! Reads and exports snippet files, with limits.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    commands::{
        SnippetTransferFileConfirmation, SnippetTransferFilePort, SnippetTransferFileWriteReceipt,
    },
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::storage::{AtomicCommitError, CommitMode, commit_staged_file};

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemSnippetTransferFileAdapter;

#[async_trait]
impl SnippetTransferFilePort for SystemSnippetTransferFileAdapter {
    async fn read_import_file(
        &self,
        path: PathBuf,
        max_bytes: usize,
        cancellation: CancellationToken,
    ) -> AppResult<String> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Reading the snippet import file was cancelled"));
        }
        tokio::task::spawn_blocking(move || {
            read_import_file_blocking(&path, max_bytes, &cancellation)
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The snippet import file read task ended unexpectedly", source)
        })?
    }

    async fn write_export_file(
        &self,
        path: PathBuf,
        source: String,
        max_bytes: usize,
        cancellation: CancellationToken,
    ) -> AppResult<SnippetTransferFileWriteReceipt> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Writing the snippet export file was cancelled"));
        }
        tokio::task::spawn_blocking(move || {
            write_export_file_blocking(&path, source.as_bytes(), max_bytes, &cancellation)
        })
        .await
        .map_err(export_worker_join_error)?
    }
}

fn export_worker_join_error(source: tokio::task::JoinError) -> AppError {
    AppError::outcome_unknown_with_source("The snippet export result is unknown; check the chosen file before deciding what to do", source)
}

fn read_import_file_blocking(
    path: &Path,
    max_bytes: usize,
    cancellation: &CancellationToken,
) -> AppResult<String> {
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("Reading the snippet import file was cancelled"));
    }
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| AppError::infrastructure_with_source("Could not read the chosen snippet file", source))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(AppError::invalid("The snippet import target must be a regular file"));
    }
    if metadata.len() > max_bytes as u64 {
        return Err(AppError::invalid("The snippet import file exceeds the 32 MiB limit"));
    }

    let mut file = File::open(path)
        .map_err(|source| AppError::infrastructure_with_source("Could not open the chosen snippet file", source))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    let mut chunk = [0_u8; 8192];
    loop {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Reading the snippet import file was cancelled"));
        }
        let count = file.read(&mut chunk).map_err(|source| {
            AppError::infrastructure_with_source("Reading the chosen snippet file failed", source)
        })?;
        if count == 0 {
            break;
        }
        if bytes.len().saturating_add(count) > max_bytes {
            return Err(AppError::invalid("The snippet import file exceeds the 32 MiB limit"));
        }
        bytes.extend_from_slice(&chunk[..count]);
    }

    String::from_utf8(bytes).map_err(|_| AppError::invalid("The snippet import file is not valid UTF-8 text"))
}

fn export_destination(path: &Path) -> AppResult<(PathBuf, CommitMode)> {
    if path.as_os_str().is_empty() {
        return Err(AppError::invalid("The snippet export file path is invalid"));
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|source| AppError::infrastructure_with_source("Could not determine the snippet export location", source))?
            .join(path)
    };
    let file_name = absolute
        .file_name()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| AppError::invalid("The snippet export file path is invalid"))?;
    let parent = absolute
        .parent()
        .ok_or_else(|| AppError::invalid("The snippet export location must be an existing directory"))?;
    let parent = fs::canonicalize(parent)
        .map_err(|source| AppError::infrastructure_with_source("Could not access the snippet export location", source))?;
    if !fs::metadata(&parent)
        .map_err(|source| AppError::infrastructure_with_source("Could not check the snippet export location", source))?
        .is_dir()
    {
        return Err(AppError::invalid("The snippet export location must be a directory"));
    }

    let destination = parent.join(file_name);
    let mode = match fs::symlink_metadata(&destination) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(AppError::invalid("The snippet export target must be a regular file"));
        }
        Ok(_) => CommitMode::ReplaceExisting,
        Err(error) if error.kind() == io::ErrorKind::NotFound => CommitMode::CreateNew,
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Could not check the snippet export target",
                source,
            ));
        }
    };
    Ok((destination, mode))
}

fn write_export_file_blocking(
    path: &Path,
    source: &[u8],
    max_bytes: usize,
    cancellation: &CancellationToken,
) -> AppResult<SnippetTransferFileWriteReceipt> {
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("Writing the snippet export file was cancelled"));
    }
    if source.len() > max_bytes {
        return Err(AppError::invalid("The snippet export file exceeds the 32 MiB limit"));
    }

    let (destination, mode) = export_destination(path)?;
    let parent = destination
        .parent()
        .ok_or_else(|| AppError::invalid("The snippet export location is invalid"))?;
    let (staging_path, mut file) = create_staging_file(parent)?;
    if let Err(source) = file.write_all(source).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&staging_path);
        return Err(AppError::infrastructure_with_source(
            "Writing the snippet export staging file failed",
            source,
        ));
    }
    drop(file);

    if cancellation.is_cancelled() {
        let _ = fs::remove_file(&staging_path);
        return Err(AppError::cancelled("Writing the snippet export file was cancelled"));
    }

    match commit_staged_file(&staging_path, &destination, mode) {
        Ok(()) => Ok(SnippetTransferFileWriteReceipt {
            bytes_written: source.len(),
            confirmation: SnippetTransferFileConfirmation::AtomicCommit,
        }),
        Err(AtomicCommitError::NotCommitted(error)) => {
            let _ = fs::remove_file(&staging_path);
            if error.kind() == io::ErrorKind::AlreadyExists && mode == CommitMode::CreateNew {
                Err(AppError::conflict("The snippet export target already appeared; confirm the save location again"))
            } else {
                Err(AppError::infrastructure_with_source(
                    "The snippet export file could not be committed",
                    error,
                ))
            }
        }
        Err(AtomicCommitError::CommitUnknown(_)) => {
            reconcile_unknown_export_commit(&staging_path, &destination, source, max_bytes)
        }
    }
}

fn reconcile_unknown_export_commit(
    staging_path: &Path,
    destination: &Path,
    source: &[u8],
    max_bytes: usize,
) -> AppResult<SnippetTransferFileWriteReceipt> {
    if file_matches(destination, source, max_bytes) {
        let _ = fs::remove_file(staging_path);
        Ok(SnippetTransferFileWriteReceipt {
            bytes_written: source.len(),
            confirmation: SnippetTransferFileConfirmation::ReadBackConfirmed,
        })
    } else {
        Err(AppError::outcome_unknown(
            "The snippet export result is unknown; check the chosen file before deciding what to do",
        ))
    }
}

fn create_staging_file(parent: &Path) -> AppResult<(PathBuf, File)> {
    for _ in 0..8 {
        let staging = parent.join(format!(
            ".dustterm-snippets-{}.tmp",
            Uuid::new_v4().simple()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
        {
            Ok(file) => return Ok((staging, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Could not create the snippet export staging file",
                    source,
                ));
            }
        }
    }
    Err(AppError::infrastructure("A unique snippet export staging file could not be allocated"))
}

fn file_matches(path: &Path, expected: &[u8], max_bytes: usize) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > max_bytes as u64
    {
        return false;
    }
    let Ok(file) = File::open(path) else {
        return false;
    };
    let Ok(limit) = u64::try_from(max_bytes.saturating_add(1)) else {
        return false;
    };
    let mut actual = Vec::with_capacity(metadata.len() as usize);
    file.take(limit)
        .read_to_end(&mut actual)
        .is_ok_and(|_| actual.len() <= max_bytes && actual.as_slice() == expected)
}

#[cfg(test)]
#[path = "../../tests/unit/snippet_transfer_file.rs"]
mod tests;
