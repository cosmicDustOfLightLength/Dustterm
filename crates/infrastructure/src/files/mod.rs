//! Local files, SFTP, transfers and bookmarks.

mod bookmarks;
mod local;
mod sftp;
mod transfer;
mod transfer_recovery;

/// Starts the name of a temporary file next to its destination.
const TEMPORARY_PREFIX: &str = ".dustterm-";

pub use bookmarks::JsonFileBookmarkRepository;
pub use local::LocalFileProvider;
pub use sftp::SftpFileProvider;
pub use transfer::SftpTransferBackend;
pub use transfer_recovery::{JsonTransferRecoveryRepository, validate_transfer_recovery_document};
