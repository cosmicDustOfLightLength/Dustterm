//! Reads and writes `workspace/session.json` (v3).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use dustterm_application::workspace::{
    WorkspaceSessionDocument, WorkspaceSessionExpectedRevision, WorkspaceSessionInvalidReason,
    WorkspaceSessionLoad, WorkspaceSessionRepository, WorkspaceSessionRevision,
};
use dustterm_application::{AppError, AppResult};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::task;
use tokio_util::sync::CancellationToken;

use crate::storage::{
    AtomicCommitError, CommitMode, StorageCoordinator, commit_staged_file_with_replace_retry,
};

const SESSION_RELATIVE_PATH: &str = "workspace/session.json";

#[derive(Clone)]
pub struct WorkspaceSessionStore {
    root: PathBuf,
    storage: StorageCoordinator,
    writable: bool,
}

impl WorkspaceSessionStore {
    pub fn new(storage: StorageCoordinator, writable: bool) -> Self {
        Self {
            root: storage.root().to_path_buf(),
            storage,
            writable,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn load_locked(&self, cancellation: &CancellationToken) -> AppResult<WorkspaceSessionLoad> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Reading the workspace was cancelled"));
        }
        let _lock = self
            .storage
            .lock()
            .map_err(|source| AppError::infrastructure_with_source("Could not lock the workspace store", source))?;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Reading the workspace was cancelled"));
        }
        let path = self.root.join(SESSION_RELATIVE_PATH);
        let Some(bytes) = read_regular_file_following_symlink(&path).map_err(|source| {
            AppError::infrastructure_with_source("Reading the workspace session failed", source)
        })?
        else {
            return Ok(WorkspaceSessionLoad::Missing);
        };
        Ok(classify_session_bytes(&bytes))
    }

    fn save_locked(
        &self,
        document: &WorkspaceSessionDocument,
        expected: WorkspaceSessionExpectedRevision,
        cancellation: &CancellationToken,
    ) -> AppResult<WorkspaceSessionRevision> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Saving the workspace was cancelled"));
        }
        self.ensure_writable()?;
        let document = WorkspaceSessionDocument::try_from_value(document.as_value().clone())
            .map_err(map_invalid_document)?;
        let bytes = serde_json::to_vec(document.as_value()).map_err(|source| {
            AppError::infrastructure_with_source("Encoding the workspace session failed", source)
        })?;
        let path = self.root.join(SESSION_RELATIVE_PATH);
        let _lock = self
            .storage
            .lock()
            .map_err(|source| AppError::infrastructure_with_source("Could not lock the workspace store", source))?;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Saving the workspace was cancelled"));
        }
        let current = read_regular_file_following_symlink(&path).map_err(|source| {
            AppError::infrastructure_with_source("Reading the workspace session failed", source)
        })?;
        commit_mode_for_expected(&path, current.as_deref(), &expected)?;

        stage_and_commit(&path, &bytes, cancellation, || {
            if final_path_is_symlink(&path).map_err(|source| {
                AppError::infrastructure_with_source("Checking the workspace session target failed", source)
            })? {
                return Err(AppError::conflict(
                    "A symbolic link workspace session can be read but not overwritten",
                ));
            }
            let latest = read_regular_file_following_symlink(&path).map_err(|source| {
                AppError::infrastructure_with_source("Reading the workspace session again failed", source)
            })?;
            if cancellation.is_cancelled() {
                return Err(AppError::cancelled("Writing the workspace was cancelled before the commit"));
            }
            commit_mode_for_expected(&path, latest.as_deref(), &expected)
        })?;
        Ok(revision_for_bytes(&bytes))
    }

    fn ensure_writable(&self) -> AppResult<()> {
        if self.writable {
            Ok(())
        } else {
            Err(AppError::configuration_corrupt("Workspace session")
                .with_source(WorkspaceWriteBlocked))
        }
    }
}

#[async_trait]
impl WorkspaceSessionRepository for WorkspaceSessionStore {
    async fn load(&self, cancellation: CancellationToken) -> AppResult<WorkspaceSessionLoad> {
        let store = self.clone();
        task::spawn_blocking(move || store.load_locked(&cancellation))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The workspace session read task ended unexpectedly", source)
            })?
    }

    async fn save(
        &self,
        cancellation: CancellationToken,
        document: &WorkspaceSessionDocument,
        expected_revision: WorkspaceSessionExpectedRevision,
    ) -> AppResult<WorkspaceSessionRevision> {
        let store = self.clone();
        let document = document.clone();
        task::spawn_blocking(move || store.save_locked(&document, expected_revision, &cancellation))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The workspace session save task ended unexpectedly", source)
            })?
    }
}

fn classify_session_bytes(bytes: &[u8]) -> WorkspaceSessionLoad {
    let revision = revision_for_bytes(bytes);
    let value: Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(_) => {
            return WorkspaceSessionLoad::Invalid {
                reason: WorkspaceSessionInvalidReason::MalformedJson,
            };
        }
    };
    let Some(object) = value.as_object() else {
        return WorkspaceSessionLoad::Invalid {
            reason: WorkspaceSessionInvalidReason::InvalidRoot,
        };
    };
    match object.get("version").and_then(Value::as_u64) {
        Some(3) => match WorkspaceSessionDocument::try_from_value(value) {
            Ok(document) => WorkspaceSessionLoad::Loaded { document, revision },
            Err(reason) => WorkspaceSessionLoad::Invalid { reason },
        },
        Some(version @ (1 | 2)) => WorkspaceSessionLoad::Unsupported { version },
        Some(version) if version > 3 => WorkspaceSessionLoad::Unsupported { version },
        _ => WorkspaceSessionLoad::Invalid {
            reason: WorkspaceSessionInvalidReason::InvalidSchema,
        },
    }
}

fn commit_mode_for_expected(
    path: &Path,
    current: Option<&[u8]>,
    expected: &WorkspaceSessionExpectedRevision,
) -> AppResult<CommitMode> {
    if final_path_is_symlink(path).map_err(|source| {
        AppError::infrastructure_with_source("Checking the workspace session target failed", source)
    })? {
        return Err(AppError::conflict(
            "A symbolic link workspace session can be read but not overwritten",
        ));
    }
    match (expected, current) {
        (WorkspaceSessionExpectedRevision::Missing, None) => Ok(CommitMode::CreateNew),
        (WorkspaceSessionExpectedRevision::Revision(expected), Some(current))
            if revision_for_bytes(current).as_str() == expected.as_str() =>
        {
            match classify_session_bytes(current) {
                WorkspaceSessionLoad::Loaded { .. } => Ok(CommitMode::ReplaceExisting),
                WorkspaceSessionLoad::Invalid { .. } => {
                    Err(AppError::configuration_corrupt("The workspace session format is invalid"))
                }
                WorkspaceSessionLoad::Unsupported { .. } => Err(AppError::unsupported(
                    "A workspace session of this version cannot be overwritten by the current version",
                )),
                WorkspaceSessionLoad::Missing => Err(AppError::conflict(
                    "The workspace session was changed by another action; reload it before saving",
                )),
            }
        }
        _ => Err(AppError::conflict(
            "The workspace session was changed by another action; reload it before saving",
        )),
    }
}

fn stage_and_commit(
    destination: &Path,
    bytes: &[u8],
    cancellation: &CancellationToken,
    before_commit: impl Fn() -> AppResult<CommitMode>,
) -> AppResult<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| AppError::invalid("The workspace session path is invalid"))?;
    fs::create_dir_all(parent)
        .map_err(|source| AppError::infrastructure_with_source("Creating the workspace directory failed", source))?;
    let mut temp_name = destination
        .file_name()
        .ok_or_else(|| AppError::invalid("The workspace session path is invalid"))?
        .to_os_string();
    temp_name.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let temp_path = parent.join(temp_name);
    let result = (|| {
        #[cfg(unix)]
        let mut file = {
            use std::os::unix::fs::OpenOptionsExt;
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp_path)
        }
        .map_err(|source| AppError::infrastructure_with_source("Creating the workspace staging file failed", source))?;
        #[cfg(not(unix))]
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|source| {
                AppError::infrastructure_with_source("Creating the workspace staging file failed", source)
            })?;

        file.write_all(bytes).map_err(|source| {
            AppError::infrastructure_with_source("Writing the workspace staging file failed", source)
        })?;
        file.sync_all().map_err(|source| {
            AppError::infrastructure_with_source("Syncing the workspace staging file failed", source)
        })?;
        drop(file);
        let mode = before_commit()?;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Writing the workspace was cancelled before the commit"));
        }
        commit_staged_file_with_replace_retry(&temp_path, destination, mode, bytes, || {
            before_commit().is_ok_and(|retried| retried == mode)
        })
        .map_err(|source| match source {
            AtomicCommitError::NotCommitted(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
                ) =>
            {
                AppError::conflict("The workspace session file changed; reload it before saving")
                    .with_source(error)
            }
            AtomicCommitError::NotCommitted(error) => {
                AppError::infrastructure_with_source("Committing the workspace session failed", error)
            }
            AtomicCommitError::CommitUnknown(error) => AppError::outcome_unknown_with_source(
                "The result of the workspace session commit is unknown; reload it",
                error,
            ),
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

fn read_regular_file_following_symlink(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let link_metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = if link_metadata.file_type().is_symlink() {
        fs::metadata(path)?
    } else {
        link_metadata
    };
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "workspace session target is not a regular file",
        ));
    }
    fs::read(path).map(Some)
}

fn final_path_is_symlink(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_symlink()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn revision_for_bytes(bytes: &[u8]) -> WorkspaceSessionRevision {
    let digest = Sha256::digest(bytes);
    let value = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    WorkspaceSessionRevision::new(value)
}

fn map_invalid_document(reason: WorkspaceSessionInvalidReason) -> AppError {
    match reason {
        WorkspaceSessionInvalidReason::CredentialMaterial => {
            AppError::configuration_corrupt("The workspace session contains credential content")
        }
        WorkspaceSessionInvalidReason::MalformedJson
        | WorkspaceSessionInvalidReason::InvalidRoot
        | WorkspaceSessionInvalidReason::InvalidSchema => {
            AppError::configuration_corrupt("The workspace session format is invalid")
        }
    }
}

#[derive(Debug)]
struct WorkspaceWriteBlocked;

impl std::fmt::Display for WorkspaceWriteBlocked {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("workspace persistence is disabled during recovery")
    }
}

impl std::error::Error for WorkspaceWriteBlocked {}
