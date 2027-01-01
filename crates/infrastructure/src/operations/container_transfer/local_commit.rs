//! Merges the downloaded files one by one.

use std::{
    error::Error,
    fmt::{self, Display, Formatter},
    fs, io,
    path::{Path, PathBuf},
};

use dustterm_domain::files::{ConflictPolicy, TransferKind};

use crate::storage::{AtomicCommitError, CommitMode, commit_staged_file};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocalCommitAction {
    CreateDirectory {
        destination: PathBuf,
    },
    ReplaceFile {
        source: PathBuf,
        destination: PathBuf,
        bytes: u64,
        replace_existing: bool,
    },
}

#[derive(Debug)]
pub(crate) enum LocalCommitError {
    Known(io::Error),
    Unknown(io::Error),
}

impl From<io::Error> for LocalCommitError {
    fn from(error: io::Error) -> Self {
        Self::Known(error)
    }
}

pub(crate) fn plan_local_archive(
    staging_root: &Path,
    archive_name: &str,
    destination: &Path,
    kind: TransferKind,
    conflict_policy: ConflictPolicy,
) -> Result<Vec<LocalCommitAction>, LocalCommitError> {
    let staged_object = staging_root.join(archive_name);
    let staged_metadata = fs::symlink_metadata(&staged_object)?;
    if staged_metadata.file_type().is_symlink() {
        return Err(invalid_data("The staging object cannot be a symbolic link").into());
    }
    let mut actions = Vec::new();
    match (kind, staged_metadata.is_file(), staged_metadata.is_dir()) {
        (TransferKind::File, true, _) => {
            plan_file(&staged_object, destination, conflict_policy, &mut actions)?;
        }
        (TransferKind::Directory, _, true) => {
            plan_directory(&staged_object, destination, conflict_policy, &mut actions)?;
        }
        _ => return Err(invalid_data("The local staging object type does not match the transfer request").into()),
    }
    Ok(actions)
}

pub(crate) fn commit_local_action(
    action: &LocalCommitAction,
    owner: &str,
) -> Result<u64, LocalCommitError> {
    match action {
        LocalCommitAction::CreateDirectory { destination } => match fs::create_dir(destination) {
            Ok(()) => Ok(0),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                match fs::symlink_metadata(destination) {
                    Ok(metadata)
                        if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() =>
                    {
                        Ok(0)
                    }
                    Ok(_) => Err(conflict_error("The directory target became a non-directory during the commit")),
                    Err(error) => Err(LocalCommitError::Known(error)),
                }
            }
            Err(error) => Err(LocalCommitError::Known(error)),
        },
        LocalCommitAction::ReplaceFile {
            source,
            destination,
            bytes,
            replace_existing,
        } => {
            commit_file(source, destination, *replace_existing, owner)?;
            Ok(*bytes)
        }
    }
}

fn plan_directory(
    source: &Path,
    destination: &Path,
    conflict_policy: ConflictPolicy,
    actions: &mut Vec<LocalCommitAction>,
) -> Result<(), LocalCommitError> {
    let source_metadata = fs::symlink_metadata(source)?;
    if source_metadata.file_type().is_symlink() || !source_metadata.is_dir() {
        return Err(invalid_data("The staging directory type is invalid").into());
    }
    let merge_existing = match fs::symlink_metadata(destination) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            actions.push(LocalCommitAction::CreateDirectory {
                destination: destination.to_path_buf(),
            });
            false
        }
        Err(error) => return Err(LocalCommitError::Known(error)),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(conflict_error("The directory target type does not match the transfer source"));
        }
        Ok(_) if conflict_policy != ConflictPolicy::Overwrite => {
            return Err(conflict_error("The directory target had a conflict before the commit"));
        }
        Ok(_) => true,
    };

    let mut entries = fs::read_dir(source)?
        .map(|entry| entry.map(|entry| (entry.file_name(), entry.path())))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, source_entry) in entries {
        let destination_entry = destination.join(name);
        let metadata = fs::symlink_metadata(&source_entry)?;
        if metadata.file_type().is_symlink() {
            return Err(invalid_data("The staging directory contains a link").into());
        }
        let child_policy = if merge_existing {
            ConflictPolicy::Overwrite
        } else {
            conflict_policy
        };
        if metadata.is_dir() {
            plan_directory(&source_entry, &destination_entry, child_policy, actions)?;
        } else if metadata.is_file() {
            plan_file(&source_entry, &destination_entry, child_policy, actions)?;
        } else {
            return Err(invalid_data("The staging directory contains a special file").into());
        }
    }
    Ok(())
}

fn plan_file(
    source: &Path,
    destination: &Path,
    conflict_policy: ConflictPolicy,
    actions: &mut Vec<LocalCommitAction>,
) -> Result<(), LocalCommitError> {
    let source_metadata = fs::symlink_metadata(source)?;
    if source_metadata.file_type().is_symlink() || !source_metadata.is_file() {
        return Err(invalid_data("The staging object is not a regular file").into());
    }
    let replace_existing = match fs::symlink_metadata(destination) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(LocalCommitError::Known(error)),
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(conflict_error("The file target type does not match the transfer source"));
        }
        Ok(_) if conflict_policy == ConflictPolicy::Overwrite => true,
        Ok(_) => return Err(conflict_error("The file target had a conflict before the commit")),
    };
    actions.push(LocalCommitAction::ReplaceFile {
        source: source.to_path_buf(),
        destination: destination.to_path_buf(),
        bytes: source_metadata.len(),
        replace_existing,
    });
    Ok(())
}

fn commit_file(
    source: &Path,
    destination: &Path,
    replace_existing: bool,
    owner: &str,
) -> Result<(), LocalCommitError> {
    if replace_existing {
        let staging_sibling = replacement_sibling(destination, owner)?;
        commit_staged_file(source, &staging_sibling, CommitMode::MoveStagedNoReplace)
            .map_err(map_atomic_error)?;
        if let Err(error) =
            commit_staged_file(&staging_sibling, destination, CommitMode::ReplaceExisting)
        {
            return match error {
                AtomicCommitError::NotCommitted(error) => match fs::remove_file(&staging_sibling) {
                    Ok(()) => Err(LocalCommitError::Known(error)),
                    Err(cleanup_error) if cleanup_error.kind() == io::ErrorKind::NotFound => {
                        Err(LocalCommitError::Known(error))
                    }
                    Err(cleanup_error) => {
                        tracing::warn!(
                            commit_error_kind = ?error.kind(),
                            cleanup_error_kind = ?cleanup_error.kind(),
                            "The local atomic replacement was not committed and the staging cleanup failed"
                        );
                        let kind = error.kind();
                        Err(LocalCommitError::Known(io::Error::new(
                            kind,
                            LocalCommitCleanupFailure {
                                commit_error: error,
                                cleanup_error,
                            },
                        )))
                    }
                },
                AtomicCommitError::CommitUnknown(error) => Err(LocalCommitError::Unknown(error)),
            };
        }
        Ok(())
    } else {
        commit_staged_file(source, destination, CommitMode::MoveStagedNoReplace)
            .map_err(map_atomic_error)
    }
}

#[derive(Debug)]
struct LocalCommitCleanupFailure {
    commit_error: io::Error,
    cleanup_error: io::Error,
}

impl Display for LocalCommitCleanupFailure {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "atomic replacement was not committed ({:?}) and staging cleanup failed ({:?})",
            self.commit_error.kind(),
            self.cleanup_error.kind()
        )
    }
}

impl Error for LocalCommitCleanupFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.commit_error)
    }
}

fn replacement_sibling(destination: &Path, owner: &str) -> Result<PathBuf, LocalCommitError> {
    let name = destination
        .file_name()
        .ok_or_else(|| LocalCommitError::Known(invalid_data("The local target has no file name")))?;
    let parent = destination
        .parent()
        .ok_or_else(|| LocalCommitError::Known(invalid_data("The local target has no parent directory")))?;
    Ok(parent.join(format!(
        ".{}.dustterm-{owner}.stage",
        name.to_string_lossy()
    )))
}

fn map_atomic_error(error: AtomicCommitError) -> LocalCommitError {
    match error {
        AtomicCommitError::NotCommitted(error) => LocalCommitError::Known(error),
        AtomicCommitError::CommitUnknown(error) => LocalCommitError::Unknown(error),
    }
}

fn conflict_error(message: &'static str) -> LocalCommitError {
    LocalCommitError::Known(io::Error::new(io::ErrorKind::AlreadyExists, message))
}

fn invalid_data(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
