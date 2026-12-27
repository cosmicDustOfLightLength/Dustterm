//! Safe file operations and revisions for snippets and workflows.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use dustterm_application::{AppError, AppResult};
use dustterm_domain::preferences::ConfigRevision;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::storage::{
    AtomicCommitError, CommitMode, StorageCoordinator, StorageLock, commit_staged_file,
};

#[derive(Clone)]
pub struct FileCommandCatalogRepository {
    pub(super) storage: StorageCoordinator,
    pub(super) writable: bool,
}

impl FileCommandCatalogRepository {
    pub fn new(storage: StorageCoordinator, writable: bool) -> Self {
        Self { storage, writable }
    }

    pub(super) fn lock(&self) -> AppResult<StorageLock<'_>> {
        self.storage
            .lock()
            .map_err(|source| AppError::infrastructure_with_source("Could not obtain the configuration store lock", source))
    }

    pub(super) fn ensure_writable(&self) -> AppResult<()> {
        if self.writable {
            Ok(())
        } else {
            Err(AppError::conflict("The configuration is in read-only recovery; the command directory cannot be changed"))
        }
    }

    pub(super) fn document_path(&self, directory: &str, id: &str) -> AppResult<PathBuf> {
        if id.is_empty()
            || id.len() > 160
            || id == "."
            || id == ".."
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(AppError::invalid("The command directory identifier is invalid"));
        }
        Ok(self
            .storage
            .root()
            .join(directory)
            .join(format!("{id}.toml")))
    }

    pub(super) fn list_paths(&self, directory: &str) -> AppResult<Vec<PathBuf>> {
        let directory_path = self.storage.root().join(directory);
        match fs::symlink_metadata(&directory_path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io_failure("Reading the command directory failed", error)),
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(AppError::conflict("The command directory is not a regular directory; reading was blocked"));
            }
            Ok(_) => {}
        }
        let entries = fs::read_dir(&directory_path)
            .map_err(|source| io_failure("Reading the command directory failed", source))?;
        let mut paths = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| io_failure("Listing the command directory failed", source))?;
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "toml") {
                continue;
            }
            let metadata = fs::symlink_metadata(&path)
                .map_err(|source| io_failure("Reading the command directory entry failed", source))?;
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                return Err(AppError::conflict(
                    "The command directory contains an unsafe TOML item; reading was blocked",
                ));
            }
            paths.push(path);
        }
        paths.sort();
        Ok(paths)
    }

    pub(super) fn read_document(&self, path: &Path) -> AppResult<Option<(String, ConfigRevision)>> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io_failure("Reading the command document failed", error)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(AppError::conflict("The command document is not a regular file; reading was blocked"));
        }
        let bytes = fs::read(path).map_err(|source| io_failure("Reading the command document failed", source))?;
        let revision = revision(&bytes);
        let text = String::from_utf8(bytes)
            .map_err(|source| AppError::infrastructure_with_source("The command document is not UTF-8", source))?;
        Ok(Some((text, revision)))
    }

    pub(super) fn write_document(
        &self,
        path: &Path,
        source: &str,
        expected_revision: Option<&ConfigRevision>,
    ) -> AppResult<ConfigRevision> {
        self.ensure_writable()?;
        let parent = path
            .parent()
            .ok_or_else(|| AppError::invalid("The command document path is invalid"))?;
        match fs::symlink_metadata(parent) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
                return Err(AppError::conflict("The command directory is not a regular directory; writing was blocked"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(parent).map_err(|source| io_failure("Creating the command directory failed", source))?;
            }
            Err(error) => return Err(io_failure("Checking the command directory failed", error)),
        }
        let latest = self.read_document(path)?;
        let mode = match (expected_revision, latest.as_ref()) {
            (None, None) => CommitMode::CreateNew,
            (Some(expected), Some((_, actual))) if expected == actual => {
                CommitMode::ReplaceExisting
            }
            _ => {
                return Err(AppError::conflict(
                    "The command document was changed by another action; reload it before saving",
                ));
            }
        };

        let staging = parent.join(format!(".command-{}.tmp", Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
            .map_err(|source| io_failure("Creating the command document staging file failed", source))?;
        file.write_all(source.as_bytes())
            .and_then(|()| file.sync_all())
            .map_err(|source| {
                let _ = fs::remove_file(&staging);
                io_failure("Writing the command document staging file failed", source)
            })?;
        drop(file);

        match commit_staged_file(&staging, path, mode) {
            Ok(()) => Ok(revision(source.as_bytes())),
            Err(AtomicCommitError::NotCommitted(source)) => {
                let _ = fs::remove_file(&staging);
                Err(io_failure("Saving the command document atomically failed", source))
            }
            Err(AtomicCommitError::CommitUnknown(error)) => {
                let committed = self
                    .read_document(path)?
                    .is_some_and(|(actual, _)| actual == source);
                if committed {
                    Ok(revision(source.as_bytes()))
                } else {
                    Err(AppError::infrastructure_with_source(
                        "The result of the command document commit is unknown; reload it",
                        error,
                    ))
                }
            }
        }
    }

    pub(super) fn delete_document(
        &self,
        path: &Path,
        expected_revision: Option<&ConfigRevision>,
    ) -> AppResult<bool> {
        self.ensure_writable()?;
        let Some((_, latest)) = self.read_document(path)? else {
            return Ok(false);
        };
        if expected_revision.is_some_and(|expected| expected != &latest) {
            return Err(AppError::conflict(
                "The command document was changed by another action; reload it before deleting",
            ));
        }
        if let Some((_, confirmed)) = self.read_document(path)? {
            if confirmed != latest {
                return Err(AppError::conflict("The command document was edited externally; reload it before deleting"));
            }
        } else {
            return Ok(false);
        }
        fs::remove_file(path).map_err(|source| io_failure("Deleting the command document failed", source))?;
        #[cfg(unix)]
        if let Some(parent) = path.parent()
            && let Err(source) = fs::File::open(parent).and_then(|directory| directory.sync_all())
        {
            let target_is_gone = matches!(
                fs::symlink_metadata(path),
                Err(ref error) if error.kind() == io::ErrorKind::NotFound
            );
            let context = if target_is_gone {
                "The command document was deleted, but syncing the directory failed; reload to confirm"
            } else {
                "The result of deleting the command document is unknown; reload to confirm"
            };
            return Err(AppError::outcome_unknown_with_source(context, source));
        }
        Ok(true)
    }
}

pub(super) fn io_failure(context: &'static str, source: io::Error) -> AppError {
    AppError::infrastructure_with_source(context, source)
}

fn revision(bytes: &[u8]) -> ConfigRevision {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    ConfigRevision::from_sha256(hex)
}

pub(super) fn document_id(path: &Path) -> AppResult<String> {
    let id = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| AppError::invalid("The command file name is not valid UTF-8"))?;
    if id.is_empty()
        || id == "."
        || id == ".."
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(AppError::invalid("The command file name contains an invalid identifier"));
    }
    Ok(id.to_owned())
}
