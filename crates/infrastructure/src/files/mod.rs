//! Local files, SFTP, transfers and bookmarks.

mod bookmarks;
mod local;
mod sftp;
mod transfer;
mod transfer_recovery;

/// Starts the name of a temporary file next to its destination.
const TEMPORARY_PREFIX: &str = ".dustterm-";
/// Versions up to 0.1.18 used this; an interrupted transfer of theirs can still be resumed.
const OLD_TEMPORARY_PREFIX: &str = ".kerminal-";

fn strip_temporary_prefix(name: &str) -> Option<&str> {
    name.strip_prefix(TEMPORARY_PREFIX)
        .or_else(|| name.strip_prefix(OLD_TEMPORARY_PREFIX))
}

pub use bookmarks::JsonFileBookmarkRepository;
pub use local::LocalFileProvider;
pub use sftp::SftpFileProvider;
pub use transfer::SftpTransferBackend;
pub use transfer_recovery::{JsonTransferRecoveryRepository, validate_transfer_recovery_document};
