//! Stores the window state.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    platform::window_state::{
        WindowRect, WindowStateLoad, WindowStateRepository, WindowStateSnapshot, WindowStateSource,
        WindowStateUnavailableReason,
    },
};
use serde::{Deserialize, Serialize};

use crate::storage::{AtomicCommitError, CommitMode, StorageCoordinator, commit_staged_file};

const CURRENT_SCHEMA_VERSION: u32 = 1;
const MAX_STATE_BYTES: u64 = 16 * 1024 * 1024;
const CURRENT_FILE_NAME: &str = "window-state.json";

#[derive(Clone)]
pub struct WindowStateStore {
    storage: StorageCoordinator,
}

impl WindowStateStore {
    pub fn new(storage: StorageCoordinator) -> Self {
        Self { storage }
    }

    pub fn state_file(&self) -> PathBuf {
        self.storage.root().join(CURRENT_FILE_NAME)
    }

    async fn load_blocking(&self) -> AppResult<WindowStateLoad> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || store.load_sync())
            .await
            .map_err(|error| AppError::infrastructure_with_source("The window state read thread failed", error))?
    }

    async fn compare_and_swap_blocking(
        &self,
        expected_revision: Option<u64>,
        snapshot: WindowStateSnapshot,
    ) -> AppResult<u64> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            store.compare_and_swap_sync(expected_revision, snapshot)
        })
        .await
        .map_err(|error| AppError::infrastructure_with_source("The window state write thread failed", error))?
    }

    fn load_sync(&self) -> AppResult<WindowStateLoad> {
        let _lock = match self.storage.lock() {
            Ok(lock) => lock,
            Err(_) => {
                return Ok(WindowStateLoad::Unavailable {
                    reason: WindowStateUnavailableReason::StorageLockUnavailable,
                });
            }
        };
        let current_path = self.state_file();
        match read_current_file(&current_path) {
            Ok(Some(record)) => Ok(WindowStateLoad::Restored {
                snapshot: record.snapshot,
                revision: Some(record.revision),
                source: WindowStateSource::Current,
            }),
            Ok(None) => Ok(WindowStateLoad::Missing),
            Err(ReadStateError::UnsupportedSchemaVersion(version)) => {
                Ok(WindowStateLoad::Unavailable {
                    reason: WindowStateUnavailableReason::UnsupportedSchemaVersion(version),
                })
            }
            Err(ReadStateError::Corrupt) => Ok(WindowStateLoad::Unavailable {
                reason: WindowStateUnavailableReason::Corrupt,
            }),
            Err(ReadStateError::StorageUnavailable) => Ok(WindowStateLoad::Unavailable {
                reason: WindowStateUnavailableReason::StorageUnavailable,
            }),
        }
    }

    fn compare_and_swap_sync(
        &self,
        expected_revision: Option<u64>,
        snapshot: WindowStateSnapshot,
    ) -> AppResult<u64> {
        if !snapshot.normal_bounds.is_valid() {
            return Err(AppError::invalid("The window state size is outside the allowed range"));
        }
        let _lock = self
            .storage
            .lock()
            .map_err(|_| AppError::infrastructure("The window state store lock is unavailable"))?;
        let destination = self.state_file();
        let current = read_current_file(&destination).map_err(read_error_to_app_error)?;
        let actual_revision = current.as_ref().map(|record| record.revision);
        if actual_revision != expected_revision {
            return Err(AppError::conflict("Another instance changed the window state; reload it"));
        }
        let revision = expected_revision
            .unwrap_or(0)
            .checked_add(1)
            .ok_or_else(|| AppError::conflict("The window state revision is exhausted"))?;
        let document = WindowStateDocument {
            schema_version: CURRENT_SCHEMA_VERSION,
            revision,
            state: PersistedWindowState::from(snapshot),
        };
        let serialized = serde_json::to_vec(&document)
            .map_err(|error| AppError::infrastructure_with_source("Serializing the window state failed", error))?;
        if serialized.len() as u64 >= MAX_STATE_BYTES {
            return Err(AppError::invalid("The window state exceeds the allowed size; the original state was kept"));
        }
        let mut staging = tempfile::Builder::new()
            .prefix(".window-state-")
            .suffix(".tmp")
            .tempfile_in(self.storage.root())
            .map_err(|error| {
                AppError::infrastructure_with_source("Creating the window state staging failed", error)
            })?;
        staging
            .as_file_mut()
            .write_all(&serialized)
            .map_err(|error| {
                AppError::infrastructure_with_source("Writing the window state staging failed", error)
            })?;
        staging.as_file_mut().write_all(b"\n").map_err(|error| {
            AppError::infrastructure_with_source("Writing the window state staging failed", error)
        })?;
        staging.as_file_mut().flush().map_err(|error| {
            AppError::infrastructure_with_source("Writing the window state staging failed", error)
        })?;
        let (_, staging_path) = staging.keep().map_err(|error| {
            AppError::infrastructure_with_source("Closing the window state staging failed", error.error)
        })?;
        let mode = if current.is_some() {
            CommitMode::ReplaceExisting
        } else {
            CommitMode::CreateNew
        };
        match commit_staged_file(&staging_path, &destination, mode) {
            Ok(()) => Ok(revision),
            Err(AtomicCommitError::NotCommitted(error)) => {
                let _ = fs::remove_file(&staging_path);
                Err(AppError::infrastructure_with_source(
                    "The window state could not be committed",
                    error,
                ))
            }
            Err(AtomicCommitError::CommitUnknown(error)) => {
                Err(AppError::outcome_unknown_with_source(
                    "The result of the window state commit is unknown; reload to confirm",
                    error,
                ))
            }
        }
    }
}

#[async_trait]
impl WindowStateRepository for WindowStateStore {
    async fn load(&self) -> AppResult<WindowStateLoad> {
        self.load_blocking().await
    }

    async fn compare_and_swap(
        &self,
        expected_revision: Option<u64>,
        snapshot: WindowStateSnapshot,
    ) -> AppResult<u64> {
        self.compare_and_swap_blocking(expected_revision, snapshot)
            .await
    }
}

#[derive(Serialize)]
struct WindowStateDocument {
    schema_version: u32,
    revision: u64,
    state: PersistedWindowState,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct PersistedWindowState {
    normal_bounds: WindowRect,
    maximized: bool,
    fullscreen: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_navigation:
        Option<dustterm_application::platform::window_state::HostNavigationWindowState>,
}

impl From<WindowStateSnapshot> for PersistedWindowState {
    fn from(snapshot: WindowStateSnapshot) -> Self {
        Self {
            normal_bounds: snapshot.normal_bounds,
            maximized: snapshot.maximized,
            fullscreen: snapshot.fullscreen,
            host_navigation: snapshot.host_navigation,
        }
    }
}

impl From<PersistedWindowState> for WindowStateSnapshot {
    fn from(state: PersistedWindowState) -> Self {
        Self {
            normal_bounds: state.normal_bounds,
            maximized: state.maximized,
            fullscreen: state.fullscreen,
            host_navigation: state.host_navigation,
        }
    }
}

#[derive(Deserialize)]
struct WindowStateEnvelope {
    schema_version: u32,
}

#[derive(Deserialize)]
struct DecodedWindowStateDocument {
    schema_version: u32,
    revision: u64,
    state: PersistedWindowState,
}

struct CurrentWindowState {
    revision: u64,
    snapshot: WindowStateSnapshot,
}

#[derive(Debug)]
enum ReadStateError {
    Corrupt,
    UnsupportedSchemaVersion(u32),
    StorageUnavailable,
}

pub(crate) fn validate_current_window_state(path: &Path) -> AppResult<bool> {
    read_current_file(path)
        .map(|state| state.is_some())
        .map_err(read_error_to_app_error)
}

fn read_current_file(path: &Path) -> Result<Option<CurrentWindowState>, ReadStateError> {
    let Some(bytes) = read_bounded_file(path)? else {
        return Ok(None);
    };
    let envelope = serde_json::from_slice::<WindowStateEnvelope>(&bytes)
        .map_err(|_| ReadStateError::Corrupt)?;
    if envelope.schema_version != CURRENT_SCHEMA_VERSION {
        return Err(ReadStateError::UnsupportedSchemaVersion(
            envelope.schema_version,
        ));
    }
    let document = serde_json::from_slice::<DecodedWindowStateDocument>(&bytes)
        .map_err(|_| ReadStateError::Corrupt)?;
    if document.schema_version != CURRENT_SCHEMA_VERSION
        || document.revision == 0
        || !document.state.normal_bounds.is_valid()
    {
        return Err(ReadStateError::Corrupt);
    }
    Ok(Some(CurrentWindowState {
        revision: document.revision,
        snapshot: document.state.into(),
    }))
}

fn read_bounded_file(path: &Path) -> Result<Option<Vec<u8>>, ReadStateError> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ReadStateError::StorageUnavailable),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAX_STATE_BYTES
    {
        return Err(ReadStateError::Corrupt);
    }
    let file = fs::File::open(path).map_err(|_| ReadStateError::StorageUnavailable)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadStateError::StorageUnavailable)?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(ReadStateError::Corrupt);
    }
    Ok(Some(bytes))
}

fn read_error_to_app_error(error: ReadStateError) -> AppError {
    match error {
        ReadStateError::Corrupt => AppError::conflict("The window state file is damaged; its original content was kept"),
        ReadStateError::UnsupportedSchemaVersion(_) => {
            AppError::conflict("This window state version is not supported; the original content was kept")
        }
        ReadStateError::StorageUnavailable => AppError::infrastructure("The window state store is unavailable"),
    }
}
