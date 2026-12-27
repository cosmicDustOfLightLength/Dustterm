//! Favourite snippets and their usage in command.sqlite.

use std::{
    collections::HashSet,
    io,
    time::{SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    commands::{
        CommandHistoryAvailability, CommandHistoryRepository, CommandHistoryUnavailableReason,
        SnippetPreferenceAvailability, SnippetPreferenceRepository,
        SnippetPreferenceUnavailableReason,
    },
};
use dustterm_domain::commands::{
    SnippetCatalogOrigin, SnippetPreference, SnippetPreferenceKey, SnippetUsageAction,
    SnippetUsageClearResult, SnippetUsageReceipt, SnippetUsageRecordRequest,
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, types::Type};

use super::SqliteCommandHistoryRepository;

const MAX_PREFERENCE_KEYS: usize = 500;

#[async_trait]
impl SnippetPreferenceRepository for SqliteCommandHistoryRepository {
    async fn list(&self, keys: Vec<SnippetPreferenceKey>) -> AppResult<Vec<SnippetPreference>> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.list_snippet_preferences_sync(keys))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The snippet preference query task did not finish", source)
            })?
    }

    async fn set_favorite(
        &self,
        key: SnippetPreferenceKey,
        favorite: bool,
    ) -> AppResult<SnippetPreference> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.set_snippet_favorite_sync(key, favorite))
            .await
            .map_err(|source| AppError::infrastructure_with_source("The snippet favourite task did not finish", source))?
    }

    async fn record_usage(
        &self,
        request: SnippetUsageRecordRequest,
    ) -> AppResult<SnippetUsageReceipt> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.record_snippet_usage_sync(request))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The snippet usage recording task did not finish", source)
            })?
    }

    async fn clear_usage(&self) -> AppResult<SnippetUsageClearResult> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.clear_snippet_usage_sync())
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The snippet usage cleanup task did not finish", source)
            })?
    }

    fn availability(&self) -> SnippetPreferenceAvailability {
        let availability = CommandHistoryRepository::availability(self);
        match availability {
            CommandHistoryAvailability::Available => SnippetPreferenceAvailability::Available,
            CommandHistoryAvailability::Unavailable { reason } => {
                SnippetPreferenceAvailability::Unavailable {
                    reason: map_unavailable_reason(reason),
                }
            }
        }
    }
}

impl SqliteCommandHistoryRepository {
    fn list_snippet_preferences_sync(
        &self,
        keys: Vec<SnippetPreferenceKey>,
    ) -> AppResult<Vec<SnippetPreference>> {
        if keys.len() > MAX_PREFERENCE_KEYS {
            return Err(AppError::invalid("A single snippet preference query has too many entries"));
        }
        for key in &keys {
            validate_key(key)?;
        }
        if keys.is_empty() {
            self.require_inner()?;
            return Ok(Vec::new());
        }
        let mut seen = HashSet::with_capacity(keys.len());

        let inner = self.require_inner()?;
        let _storage_guard = inner
            .storage
            .lock()
            .map_err(|_| AppError::infrastructure("The command database store lock is unavailable"))?;
        let connection = inner
            .connection
            .lock()
            .map_err(|_| AppError::infrastructure("The command database connection is in a bad state"))?;
        let mut statement = connection
            .prepare(
                "SELECT origin, snippet_id, favorite, use_count, last_action, last_used_at_unix_ms
                 FROM snippet_preferences WHERE origin = ?1 AND snippet_id = ?2",
            )
            .map_err(|source| sqlite_error("Preparing the snippet preference query failed", source))?;
        let mut preferences = Vec::with_capacity(keys.len());
        for key in keys {
            let identity = (key.origin, key.snippet_id.clone());
            if !seen.insert(identity) {
                continue;
            }
            let preference = statement
                .query_row(
                    params![origin_as_str(key.origin), key.snippet_id],
                    preference_from_row,
                )
                .optional()
                .map_err(|source| sqlite_error("Reading the snippet preferences failed", source))?;
            if let Some(preference) = preference {
                preferences.push(preference);
            }
        }
        Ok(preferences)
    }

    fn set_snippet_favorite_sync(
        &self,
        key: SnippetPreferenceKey,
        favorite: bool,
    ) -> AppResult<SnippetPreference> {
        validate_key(&key)?;
        let inner = self.require_inner()?;
        let _storage_guard = inner
            .storage
            .lock()
            .map_err(|_| AppError::infrastructure("The command database store lock is unavailable"))?;
        let mut connection = inner
            .connection
            .lock()
            .map_err(|_| AppError::infrastructure("The command database connection is in a bad state"))?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("Starting the snippet favourite transaction failed", source))?;
        transaction
            .execute(
                "INSERT INTO snippet_preferences (origin, snippet_id, favorite)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(origin, snippet_id) DO UPDATE SET
                    favorite = excluded.favorite,
                    updated_at = datetime('now')",
                params![origin_as_str(key.origin), key.snippet_id, favorite as i64],
            )
            .map_err(|source| sqlite_error("Saving the snippet favourite failed", source))?;
        let preference = query_preference(&transaction, &key)
            .map_err(|source| sqlite_error("Reading the snippet favourite result failed", source))?
            .ok_or_else(|| AppError::infrastructure("The preference row was not found after writing the snippet favourite"))?;

        if let Err(commit_error) = transaction.commit() {
            return match query_preference(&connection, &key) {
                Ok(Some(current)) if current.favorite == favorite => Ok(current),
                Ok(_) => Err(sqlite_error("Committing the snippet favourite failed", commit_error)),
                Err(read_error) => Err(AppError::outcome_unknown_with_source(
                    "The result of the snippet favourite commit is unknown; reload the catalog to confirm",
                    read_error,
                )),
            };
        }
        Ok(preference)
    }

    fn record_snippet_usage_sync(
        &self,
        request: SnippetUsageRecordRequest,
    ) -> AppResult<SnippetUsageReceipt> {
        validate_key(&request.key)?;
        validate_receipt_id(&request.receipt_id)?;
        let now = unix_timestamp_millis()?;
        let inner = self.require_inner()?;
        let _storage_guard = inner
            .storage
            .lock()
            .map_err(|_| AppError::infrastructure("The command database store lock is unavailable"))?;
        let mut connection = inner
            .connection
            .lock()
            .map_err(|_| AppError::infrastructure("The command database connection is in a bad state"))?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("Starting the snippet usage transaction failed", source))?;

        let inserted = transaction
            .execute(
                "INSERT INTO snippet_usage_receipts (
                    receipt_id, origin, snippet_id, action, created_at_unix_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(receipt_id) DO NOTHING",
                params![
                    request.receipt_id,
                    origin_as_str(request.key.origin),
                    request.key.snippet_id,
                    action_as_str(request.action),
                    now,
                ],
            )
            .map_err(|source| sqlite_error("Writing the snippet usage receipt failed", source))?;

        if inserted == 0 {
            let existing = query_receipt(&transaction, &request.receipt_id)
                .map_err(|source| sqlite_error("Reading the existing snippet usage receipt failed", source))?
                .ok_or_else(|| AppError::infrastructure("The duplicate snippet receipt disappeared during the transaction"))?;
            if existing.key == request.key && existing.action == request.action {
                return Ok(existing);
            }
            return Err(AppError::conflict(
                "The snippet usage receipt identifier was used for another action; the statistics did not change",
            ));
        }

        transaction
            .execute(
                "INSERT INTO snippet_preferences (
                    origin, snippet_id, use_count, last_action, last_used_at_unix_ms
                 ) VALUES (?1, ?2, 1, ?3, ?4)
                 ON CONFLICT(origin, snippet_id) DO UPDATE SET
                    use_count = snippet_preferences.use_count + 1,
                    last_action = excluded.last_action,
                    last_used_at_unix_ms = excluded.last_used_at_unix_ms,
                    updated_at = datetime('now')",
                params![
                    origin_as_str(request.key.origin),
                    request.key.snippet_id,
                    action_as_str(request.action),
                    now,
                ],
            )
            .map_err(|source| sqlite_error("Updating the snippet usage statistics failed", source))?;

        let receipt = SnippetUsageReceipt {
            receipt_id: request.receipt_id.clone(),
            key: request.key.clone(),
            action: request.action,
            occurred_at_unix_ms: now,
        };
        if let Err(commit_error) = transaction.commit() {
            return match query_receipt(&connection, &request.receipt_id) {
                Ok(Some(current))
                    if current.key == request.key && current.action == request.action =>
                {
                    Ok(current)
                }
                Ok(Some(_)) => Err(AppError::conflict(
                    "The snippet usage receipt identifier was used for another action; the statistics did not change",
                )),
                Ok(None) => Err(sqlite_error("Committing the snippet usage transaction failed", commit_error)),
                Err(read_error) => Err(AppError::outcome_unknown_with_source(
                    "The result of the snippet usage transaction is unknown; read it again with the same receipt identifier",
                    read_error,
                )),
            };
        }
        Ok(receipt)
    }

    fn clear_snippet_usage_sync(&self) -> AppResult<SnippetUsageClearResult> {
        let inner = self.require_inner()?;
        let _storage_guard = inner
            .storage
            .lock()
            .map_err(|_| AppError::infrastructure("The command database store lock is unavailable"))?;
        let mut connection = inner
            .connection
            .lock()
            .map_err(|_| AppError::infrastructure("The command database connection is in a bad state"))?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("Starting the snippet statistics cleanup transaction failed", source))?;
        let receipts_removed = transaction
            .execute("DELETE FROM snippet_usage_receipts", [])
            .map_err(|source| sqlite_error("Cleaning up the snippet usage receipt failed", source))?;
        let preferences_reset = transaction
            .execute(
                "UPDATE snippet_preferences SET use_count = 0, last_action = NULL,
                    last_used_at_unix_ms = NULL, updated_at = datetime('now')
                 WHERE use_count <> 0 OR last_action IS NOT NULL OR last_used_at_unix_ms IS NOT NULL",
                [],
            )
            .map_err(|source| sqlite_error("Resetting the snippet usage statistics failed", source))?;
        let result = SnippetUsageClearResult {
            receipts_removed: u64::try_from(receipts_removed)
                .map_err(|_| AppError::infrastructure("The snippet receipt delete count is out of range"))?,
            preferences_reset: u64::try_from(preferences_reset)
                .map_err(|_| AppError::infrastructure("The snippet preference reset count is out of range"))?,
        };

        if let Err(commit_error) = transaction.commit() {
            return match usage_state_is_clear(&connection) {
                Ok(true) => Ok(result),
                Ok(false) => Err(sqlite_error("Committing the snippet statistics cleanup transaction failed", commit_error)),
                Err(read_error) => Err(AppError::outcome_unknown_with_source(
                    "The result of the snippet statistics cleanup is unknown; reload before continuing",
                    read_error,
                )),
            };
        }
        Ok(result)
    }
}

fn map_unavailable_reason(
    reason: CommandHistoryUnavailableReason,
) -> SnippetPreferenceUnavailableReason {
    match reason {
        CommandHistoryUnavailableReason::MigrationRequired(version) => {
            SnippetPreferenceUnavailableReason::MigrationRequired(version)
        }
        CommandHistoryUnavailableReason::UnsupportedSchemaVersion(version) => {
            SnippetPreferenceUnavailableReason::UnsupportedSchemaVersion(version)
        }
        CommandHistoryUnavailableReason::CorruptDatabase => {
            SnippetPreferenceUnavailableReason::CorruptDatabase
        }
        CommandHistoryUnavailableReason::StorageUnavailable => {
            SnippetPreferenceUnavailableReason::StorageUnavailable
        }
        CommandHistoryUnavailableReason::BackupFailed => {
            SnippetPreferenceUnavailableReason::BackupFailed
        }
        CommandHistoryUnavailableReason::StorageLockUnavailable => {
            SnippetPreferenceUnavailableReason::StorageLockUnavailable
        }
    }
}

fn validate_key(key: &SnippetPreferenceKey) -> AppResult<()> {
    let id = key.snippet_id.as_str();
    if id.is_empty()
        || id.len() > 160
        || matches!(id, "." | "..")
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(AppError::invalid("The snippet preference identifier is invalid"));
    }
    Ok(())
}

fn validate_receipt_id(receipt_id: &str) -> AppResult<()> {
    if receipt_id.is_empty()
        || receipt_id.chars().count() > 160
        || receipt_id.chars().any(char::is_control)
    {
        return Err(AppError::invalid("The snippet usage receipt identifier is invalid"));
    }
    Ok(())
}

fn preference_from_row(row: &Row<'_>) -> Result<SnippetPreference, rusqlite::Error> {
    let origin_text: String = row.get(0)?;
    let origin = parse_origin(&origin_text).ok_or_else(|| invalid_text_column(0))?;
    let snippet_id: String = row.get(1)?;
    let favorite_value: i64 = row.get(2)?;
    let favorite = match favorite_value {
        0 => false,
        1 => true,
        _ => return Err(invalid_integer_column(2)),
    };
    let use_count: i64 = row.get(3)?;
    let use_count = u64::try_from(use_count).map_err(|_| invalid_integer_column(3))?;
    let action = row
        .get::<_, Option<String>>(4)?
        .map(|value| parse_action(&value).ok_or_else(|| invalid_text_column(4)))
        .transpose()?;
    Ok(SnippetPreference {
        key: SnippetPreferenceKey { origin, snippet_id },
        favorite,
        use_count,
        last_action: action,
        last_used_at_unix_ms: row.get(5)?,
    })
}

fn query_receipt(
    connection: &Connection,
    receipt_id: &str,
) -> Result<Option<SnippetUsageReceipt>, rusqlite::Error> {
    connection
        .query_row(
            "SELECT receipt_id, origin, snippet_id, action, created_at_unix_ms
             FROM snippet_usage_receipts WHERE receipt_id = ?1",
            [receipt_id],
            |row| {
                let origin_text: String = row.get(1)?;
                let action_text: String = row.get(3)?;
                Ok(SnippetUsageReceipt {
                    receipt_id: row.get(0)?,
                    key: SnippetPreferenceKey {
                        origin: parse_origin(&origin_text).ok_or_else(|| invalid_text_column(1))?,
                        snippet_id: row.get(2)?,
                    },
                    action: parse_action(&action_text).ok_or_else(|| invalid_text_column(3))?,
                    occurred_at_unix_ms: row.get(4)?,
                })
            },
        )
        .optional()
}

fn query_preference(
    connection: &Connection,
    key: &SnippetPreferenceKey,
) -> Result<Option<SnippetPreference>, rusqlite::Error> {
    connection
        .query_row(
            "SELECT origin, snippet_id, favorite, use_count, last_action, last_used_at_unix_ms
             FROM snippet_preferences WHERE origin = ?1 AND snippet_id = ?2",
            params![origin_as_str(key.origin), key.snippet_id],
            preference_from_row,
        )
        .optional()
}

fn usage_state_is_clear(connection: &Connection) -> Result<bool, rusqlite::Error> {
    let remaining_receipts: i64 =
        connection.query_row("SELECT count(*) FROM snippet_usage_receipts", [], |row| {
            row.get(0)
        })?;
    if remaining_receipts != 0 {
        return Ok(false);
    }
    connection.query_row(
        "SELECT NOT EXISTS (
            SELECT 1 FROM snippet_preferences
            WHERE use_count <> 0 OR last_action IS NOT NULL OR last_used_at_unix_ms IS NOT NULL
         )",
        [],
        |row| row.get(0),
    )
}

const fn origin_as_str(origin: SnippetCatalogOrigin) -> &'static str {
    match origin {
        SnippetCatalogOrigin::User => "user",
        SnippetCatalogOrigin::Builtin => "builtin",
    }
}

fn parse_origin(value: &str) -> Option<SnippetCatalogOrigin> {
    match value {
        "user" => Some(SnippetCatalogOrigin::User),
        "builtin" => Some(SnippetCatalogOrigin::Builtin),
        _ => None,
    }
}

const fn action_as_str(action: SnippetUsageAction) -> &'static str {
    match action {
        SnippetUsageAction::Insert => "insert",
        SnippetUsageAction::Run => "run",
        SnippetUsageAction::CopyRendered => "copyRendered",
    }
}

fn parse_action(value: &str) -> Option<SnippetUsageAction> {
    match value {
        "insert" => Some(SnippetUsageAction::Insert),
        "run" => Some(SnippetUsageAction::Run),
        "copyRendered" => Some(SnippetUsageAction::CopyRendered),
        _ => None,
    }
}

fn unix_timestamp_millis() -> AppResult<i64> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|source| {
            AppError::infrastructure_with_source("The system time is before the Unix epoch", source)
        })?;
    i64::try_from(duration.as_millis())
        .map_err(|_| AppError::infrastructure("The system time is outside the snippet preference range"))
}

fn invalid_text_column(index: usize) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        index,
        Type::Text,
        Box::new(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown snippet preference value",
        )),
    )
}

fn invalid_integer_column(index: usize) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        index,
        Type::Integer,
        Box::new(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid snippet preference integer",
        )),
    )
}

fn sqlite_error(context: &'static str, source: rusqlite::Error) -> AppError {
    AppError::infrastructure_with_source(context, source)
}
