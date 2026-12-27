//! Errors when opening or backing up the command history.

use std::{error::Error, fmt, io};

#[derive(Debug)]
pub enum CommandHistoryInitError {
    Io(io::Error),
    Sqlite(rusqlite::Error),
    BackupFailed(Box<CommandHistoryInitError>),
    MigrationRequired(u32),
    UnsupportedSchemaVersion(u32),
    InvalidSchemaVersion,
    InvalidSchemaStructure,
    IntegrityCheckFailed,
    InvalidBackupPath,
    StorageLockUnavailable,
}

impl fmt::Display for CommandHistoryInitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(_) => formatter.write_str("command history storage I/O failed"),
            Self::Sqlite(_) => formatter.write_str("command history database failed"),
            Self::BackupFailed(_) => formatter.write_str("command history migration backup failed"),
            Self::MigrationRequired(version) => write!(
                formatter,
                "command history schema version {version} requires explicit migration"
            ),
            Self::UnsupportedSchemaVersion(version) => {
                write!(
                    formatter,
                    "unsupported command history schema version {version}"
                )
            }
            Self::InvalidSchemaVersion => {
                formatter.write_str("command history schema version is invalid")
            }
            Self::InvalidSchemaStructure => {
                formatter.write_str("command history schema structure is invalid")
            }
            Self::IntegrityCheckFailed => {
                formatter.write_str("command history database integrity check failed")
            }
            Self::InvalidBackupPath => {
                formatter.write_str("command history backup path is invalid")
            }
            Self::StorageLockUnavailable => {
                formatter.write_str("command history storage lock is unavailable")
            }
        }
    }
}

impl Error for CommandHistoryInitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Sqlite(error) => Some(error),
            Self::BackupFailed(error) => Some(error.as_ref()),
            _ => None,
        }
    }
}

impl From<io::Error> for CommandHistoryInitError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<rusqlite::Error> for CommandHistoryInitError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}
