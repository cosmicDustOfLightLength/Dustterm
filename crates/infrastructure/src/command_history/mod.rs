//! Command history in SQLite, with backups.

mod backup;
mod cipher;
mod error;
mod legacy_migration;
mod repository;
mod schema;
mod snippet_preferences;
mod suggestions;

pub use error::CommandHistoryInitError;
pub use legacy_migration::{CommandHistoryMigrationResult, migrate_legacy_command_history};
pub use repository::SqliteCommandHistoryRepository;

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use dustterm_application::commands::CommandHistoryUnavailableReason;
use rusqlite::{Connection, OpenFlags};

use crate::{storage::StorageCoordinator, vault::VaultStore};

pub(super) struct SqliteCommandHistoryInner {
    pub connection: Mutex<Connection>,
    pub storage: StorageCoordinator,
    pub cipher: cipher::HistoryCipher,
}

impl SqliteCommandHistoryInner {
    /// Call it before the locks for the work itself are taken. A failure leaves the history
    /// usable: text that could not be encrypted now is encrypted at the next start.
    pub(super) fn follow_vault(&self) {
        let Some(public) = self.cipher.follow_vault() else {
            return;
        };
        let Ok(_storage_guard) = self.storage.lock() else {
            return;
        };
        let Ok(mut connection) = self.connection.lock() else {
            return;
        };
        if let Err(error) = self.cipher.encrypt_old_entries(&mut connection, public) {
            tracing::warn!(event = "COMMAND_HISTORY_NOT_ENCRYPTED", %error);
        }
    }
}

pub(super) fn open_inner(
    storage: StorageCoordinator,
    vault: VaultStore,
) -> Result<Arc<SqliteCommandHistoryInner>, CommandHistoryInitError> {
    let database_file = storage.root().join("data").join("command.sqlite");
    let _storage_guard = storage
        .lock()
        .map_err(|_| CommandHistoryInitError::StorageLockUnavailable)?;
    fs::create_dir_all(storage.root().join("data"))?;
    let connection = if database_file.try_exists()? {
        let preflight =
            Connection::open_with_flags(&database_file, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        schema::require_current(&preflight)?;
        drop(preflight);
        let connection =
            Connection::open_with_flags(&database_file, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        schema::require_current(&connection)?;
        connection
    } else {
        drop(
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&database_file)?,
        );
        let mut connection =
            Connection::open_with_flags(&database_file, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        schema::initialize_current(&mut connection)?;
        connection
    };
    // SQLite gives new -wal and -shm files the permissions of the first one; old ones may be open.
    for name in ["command.sqlite", "command.sqlite-wal", "command.sqlite-shm"] {
        let file = database_file.with_file_name(name);
        if file.exists()
            && let Err(error) = crate::vault::restrict_to_owner(&file)
        {
            tracing::warn!(event = "COMMAND_HISTORY_NOT_PRIVATE", %error);
        }
    }
    configure_connection(&connection)?;
    let cipher = cipher::HistoryCipher::new(vault);
    cipher.attach(&connection)?;
    drop(_storage_guard);
    Ok(Arc::new(SqliteCommandHistoryInner {
        connection: Mutex::new(connection),
        storage,
        cipher,
    }))
}

pub(super) fn unavailable_reason(
    error: &CommandHistoryInitError,
) -> CommandHistoryUnavailableReason {
    match error {
        CommandHistoryInitError::MigrationRequired(version) => {
            CommandHistoryUnavailableReason::MigrationRequired(*version)
        }
        CommandHistoryInitError::UnsupportedSchemaVersion(version) => {
            CommandHistoryUnavailableReason::UnsupportedSchemaVersion(*version)
        }
        CommandHistoryInitError::InvalidSchemaVersion
        | CommandHistoryInitError::InvalidSchemaStructure
        | CommandHistoryInitError::IntegrityCheckFailed => {
            CommandHistoryUnavailableReason::CorruptDatabase
        }
        CommandHistoryInitError::BackupFailed(_) | CommandHistoryInitError::InvalidBackupPath => {
            CommandHistoryUnavailableReason::BackupFailed
        }
        CommandHistoryInitError::StorageLockUnavailable => {
            CommandHistoryUnavailableReason::StorageLockUnavailable
        }
        CommandHistoryInitError::Sqlite(rusqlite::Error::SqliteFailure(failure, _))
            if matches!(
                failure.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            ) =>
        {
            CommandHistoryUnavailableReason::CorruptDatabase
        }
        CommandHistoryInitError::Io(_) | CommandHistoryInitError::Sqlite(_) => {
            CommandHistoryUnavailableReason::StorageUnavailable
        }
    }
}

fn configure_connection(connection: &Connection) -> Result<(), rusqlite::Error> {
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.pragma_update(None, "journal_mode", "WAL")?;
    connection.pragma_update(None, "foreign_keys", "ON")?;
    // A deleted command is overwritten in the file, not only left out.
    connection.pragma_update(None, "secure_delete", "ON")?;
    Ok(())
}

impl SqliteCommandHistoryRepository {
    pub fn schema_version(&self) -> Result<u32, CommandHistoryInitError> {
        let Some(inner) = self.inner.as_ref() else {
            return Err(CommandHistoryInitError::InvalidSchemaVersion);
        };
        let connection = inner
            .connection
            .lock()
            .map_err(|_| CommandHistoryInitError::InvalidSchemaVersion)?;
        schema::schema_version(&connection)
    }

    pub fn create_consistent_backup(
        &self,
        destination: impl AsRef<Path>,
    ) -> dustterm_application::AppResult<()> {
        let inner = self.require_inner()?;
        let _storage_guard = inner.storage.lock().map_err(|_| {
            dustterm_application::AppError::infrastructure("The command database store lock is unavailable")
        })?;
        let connection = inner.connection.lock().map_err(|_| {
            dustterm_application::AppError::infrastructure("The command database connection is in a bad state")
        })?;
        backup::create_backup(&connection, destination.as_ref()).map_err(|source| {
            dustterm_application::AppError::infrastructure_with_source(
                "Creating the consistent command database backup failed",
                source,
            )
        })
    }
}
