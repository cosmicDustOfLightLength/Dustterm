//! One-time copy of the data folder of Kerminal, the program Dustterm is based on.
//!
//! The old folder is only read, so Kerminal keeps working next to Dustterm.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use dustterm_application::{AppError, AppResult};
use rusqlite::{Connection, OpenFlags, backup::Backup};

use crate::{storage::StorageCoordinator, vault::restrict_to_owner};

/// Logs, removed features and files that Dustterm writes itself are not copied.
const SKIPPED: [&str; 6] = [
    "logs",
    "plugins",
    "sync",
    "agents",
    "kerminal-config.md",
    ".storage.lock",
];

/// Copies the first existing `sources` folder to `target` when `target` does not exist yet.
///
/// Returns the folder that was copied. The copy is built next to `target` and renamed at the end,
/// so an interrupted copy never looks like a finished one.
pub fn import_once(sources: &[PathBuf], target: &Path) -> AppResult<Option<PathBuf>> {
    if fs::symlink_metadata(target).is_ok() {
        return Ok(None);
    }
    let Some(source) = sources.iter().find(|source| holds_data(source)) else {
        return Ok(None);
    };
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return Err(AppError::invalid("The Dustterm data folder path is invalid"));
    };
    let staging = parent.join(format!(
        "{}.importing-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    let result = copy_locked(source, &staging).and_then(|()| {
        fs::rename(&staging, target).map_err(|error| {
            AppError::infrastructure_with_source("The copied data could not be moved into place", error)
        })
    });
    match result {
        Ok(()) => Ok(Some(source.clone())),
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            Err(error)
        }
    }
}

fn holds_data(source: &Path) -> bool {
    fs::symlink_metadata(source).is_ok_and(|metadata| metadata.is_dir())
        && ["settings.toml", "hosts", "secrets", "profiles", "data", "workspace"]
            .iter()
            .any(|name| source.join(name).exists())
}

/// The lock keeps a running Kerminal from saving hosts or passwords in the middle of the copy.
fn copy_locked(source: &Path, staging: &Path) -> AppResult<()> {
    let storage = StorageCoordinator::new(source.to_path_buf());
    let _guard = storage.lock().map_err(|error| {
        AppError::infrastructure_with_source("The Kerminal data folder is in use", error)
    })?;
    copy_directory(source, staging, true)
        .map_err(|error| AppError::infrastructure_with_source("Copying the Kerminal data failed", error))?;
    let secrets = staging.join("secrets");
    if secrets.is_dir() {
        for entry in fs::read_dir(&secrets).map_err(|error| {
            AppError::infrastructure_with_source("Reading the copied passwords failed", error)
        })? {
            let path = entry
                .map_err(|error| {
                    AppError::infrastructure_with_source("Reading the copied passwords failed", error)
                })?
                .path();
            if path.is_file() {
                restrict_to_owner(&path)?;
            }
        }
    }
    Ok(())
}

fn copy_directory(source: &Path, target: &Path, root: bool) -> io::Result<()> {
    fs::create_dir(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if root && SKIPPED.iter().any(|skipped| name == *skipped) {
            continue;
        }
        let (from, to) = (entry.path(), target.join(&name));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_directory(&from, &to, false)?;
        } else if kind.is_file() {
            match from.extension().and_then(|extension| extension.to_str()) {
                Some("sqlite") => copy_database(&from, &to).map_err(io::Error::other)?,
                Some("sqlite-wal" | "sqlite-shm") => {}
                _ => {
                    fs::copy(&from, &to)?;
                }
            }
        }
    }
    #[cfg(unix)]
    fs::set_permissions(target, fs::metadata(source)?.permissions())?;
    Ok(())
}

/// A plain file copy could miss entries that are still in the write-ahead log.
fn copy_database(from: &Path, to: &Path) -> rusqlite::Result<()> {
    let source = Connection::open_with_flags(from, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    source.busy_timeout(Duration::from_secs(5))?;
    let mut target = Connection::open(to)?;
    Backup::new(&source, &mut target)?.run_to_completion(256, Duration::from_millis(5), None)
}
