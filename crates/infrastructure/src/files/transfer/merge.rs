//! Merging folders: only files with the same name are replaced, nothing else is deleted.

use dustterm_domain::files::FileEntryKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryMergeAction {
    CreateDirectory,
    MergeDirectory,
    CreateFile,
    ReplaceFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryMergeError {
    TargetTypeMismatch,
    UnsupportedSourceType,
}

pub fn decide_directory_merge(
    source: FileEntryKind,
    destination: Option<FileEntryKind>,
) -> Result<DirectoryMergeAction, DirectoryMergeError> {
    match (source, destination) {
        (FileEntryKind::Directory, None) => Ok(DirectoryMergeAction::CreateDirectory),
        (FileEntryKind::Directory, Some(FileEntryKind::Directory)) => {
            Ok(DirectoryMergeAction::MergeDirectory)
        }
        (FileEntryKind::Directory, Some(_)) => Err(DirectoryMergeError::TargetTypeMismatch),
        (FileEntryKind::File, None) => Ok(DirectoryMergeAction::CreateFile),
        (FileEntryKind::File, Some(FileEntryKind::File)) => Ok(DirectoryMergeAction::ReplaceFile),
        (FileEntryKind::File, Some(_)) => Err(DirectoryMergeError::TargetTypeMismatch),
        (FileEntryKind::Symlink | FileEntryKind::Other, _) => {
            Err(DirectoryMergeError::UnsupportedSourceType)
        }
    }
}
