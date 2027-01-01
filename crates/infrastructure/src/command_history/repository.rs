//! SQLite adapter of the command history.

use std::{io, sync::Arc};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    commands::{
        CommandHistoryAvailability, CommandHistoryClearRequest, CommandHistoryDraft,
        CommandHistoryRepository, CommandHistoryUnavailableReason,
    },
};
use dustterm_domain::{
    commands::{
        CommandHistoryEntry, CommandHistoryListRequest, CommandHistorySource, CommandHistoryTarget,
        NormalizedCommandHistory, validate_history_context,
    },
    identity::{HostId, PaneId, SessionId, TabId},
};
use rusqlite::{Connection, OptionalExtension, Row, params, types::Type};
use tokio::task;
use uuid::Uuid;

use crate::{storage::StorageCoordinator, vault::VaultStore};

use super::{CommandHistoryInitError, SqliteCommandHistoryInner, open_inner};

const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 500;

#[derive(Clone)]
pub struct SqliteCommandHistoryRepository {
    pub(super) inner: Option<Arc<SqliteCommandHistoryInner>>,
    pub(super) availability: CommandHistoryAvailability,
}

#[async_trait]
impl CommandHistoryRepository for SqliteCommandHistoryRepository {
    fn availability(&self) -> CommandHistoryAvailability {
        self.availability
    }

    fn older_commands_locked(&self) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.cipher.earlier_locked())
    }

    async fn list(
        &self,
        request: CommandHistoryListRequest,
    ) -> AppResult<Vec<CommandHistoryEntry>> {
        let repository = self.clone();
        task::spawn_blocking(move || repository.list_sync(request, None))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The command history query task failed", source)
            })?
    }

    async fn list_prefix(
        &self,
        mut request: CommandHistoryListRequest,
        prefix: String,
    ) -> AppResult<Vec<CommandHistoryEntry>> {
        request.query = None;
        let repository = self.clone();
        task::spawn_blocking(move || repository.list_sync(request, Some(prefix)))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The command history prefix query task failed", source)
            })?
    }

    async fn append(&self, draft: CommandHistoryDraft) -> AppResult<CommandHistoryEntry> {
        let repository = self.clone();
        task::spawn_blocking(move || repository.append_sync(draft))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The command history write task failed", source)
            })?
    }

    async fn delete(&self, entry_id: String) -> AppResult<bool> {
        let repository = self.clone();
        task::spawn_blocking(move || repository.delete_sync(&entry_id))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The command history delete task failed", source)
            })?
    }

    async fn clear(&self, request: CommandHistoryClearRequest) -> AppResult<u64> {
        let repository = self.clone();
        task::spawn_blocking(move || repository.clear_sync(request))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The command history cleanup task failed", source)
            })?
    }
}

impl SqliteCommandHistoryRepository {
    /// For a vault without a master password or a security key.
    pub fn open(storage: StorageCoordinator) -> Result<Self, CommandHistoryInitError> {
        let vault = VaultStore::open(storage.clone());
        Self::open_with_vault(storage, vault)
    }

    /// The vault holds the key of the encrypted commands.
    pub fn open_with_vault(
        storage: StorageCoordinator,
        vault: VaultStore,
    ) -> Result<Self, CommandHistoryInitError> {
        let inner = open_inner(storage, vault)?;
        Ok(Self {
            inner: Some(inner),
            availability: CommandHistoryAvailability::Available,
        })
    }

    /// For a vault without a master password or a security key.
    pub fn open_or_unavailable(storage: StorageCoordinator) -> Self {
        let vault = VaultStore::open(storage.clone());
        Self::open_with_vault_or_unavailable(storage, vault)
    }

    pub fn open_with_vault_or_unavailable(storage: StorageCoordinator, vault: VaultStore) -> Self {
        match Self::open_with_vault(storage, vault) {
            Ok(repository) => repository,
            Err(error) => Self {
                inner: None,
                availability: CommandHistoryAvailability::Unavailable {
                    reason: super::unavailable_reason(&error),
                },
            },
        }
    }

    pub(super) fn require_inner(&self) -> AppResult<&Arc<SqliteCommandHistoryInner>> {
        match (self.availability, self.inner.as_ref()) {
            (CommandHistoryAvailability::Available, Some(inner)) => Ok(inner),
            (
                CommandHistoryAvailability::Unavailable {
                    reason:
                        CommandHistoryUnavailableReason::CorruptDatabase
                        | CommandHistoryUnavailableReason::UnsupportedSchemaVersion(_),
                },
                _,
            ) => Err(AppError::configuration_corrupt(
                "The command history is unavailable and needs a check or recovery",
            )),
            (
                CommandHistoryAvailability::Unavailable {
                    reason: CommandHistoryUnavailableReason::MigrationRequired(_),
                },
                _,
            ) => Err(AppError::infrastructure("The command history needs the 0.4 data migration first")),
            _ => Err(AppError::infrastructure("The command history is unavailable right now")),
        }
    }

    fn list_sync(
        &self,
        request: CommandHistoryListRequest,
        prefix: Option<String>,
    ) -> AppResult<Vec<CommandHistoryEntry>> {
        let query = request
            .query
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_lowercase)
            .map(|value| like_contains_pattern(&value));
        let limit = request.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as i64;
        self.require_inner()?.follow_vault();
        let connection = self.lock_connection()?;
        let mut statement = connection
            .prepare(
                "SELECT id, opened(command) AS command, source, target, session_id, pane_id, tab_id, profile_id, remote_host_id, opened(cwd), shell, created_at
                 FROM command_history
                 WHERE (?1 IS NULL OR source = ?1)
                   AND (?2 IS NULL OR target = ?2)
                   AND (?3 IS NULL OR pane_id = ?3)
                   AND (?4 IS NULL OR remote_host_id = ?4)
                   AND (?5 IS NULL OR session_id = ?5)
                   AND (?6 IS NULL OR lower(opened(command)) LIKE ?6 ESCAPE '\\'
                     OR lower(coalesce(opened(cwd), '')) LIKE ?6 ESCAPE '\\'
                     OR lower(coalesce(shell, '')) LIKE ?6 ESCAPE '\\'
                     OR lower(coalesce(remote_host_id, '')) LIKE ?6 ESCAPE '\\'
                     OR lower(coalesce(pane_id, '')) LIKE ?6 ESCAPE '\\')
                   AND (?7 IS NULL OR substr(CAST(opened(command) AS BLOB), 1, length(CAST(?7 AS BLOB))) = CAST(?7 AS BLOB))
                   AND opened(command) IS NOT NULL
                 ORDER BY created_at DESC, rowid DESC LIMIT ?8",
            )
            .map_err(|source| map_sqlite_error("Preparing the command history query failed", source))?;
        let rows = statement
            .query_map(
                params![
                    request.source.map(source_as_str),
                    request.target.map(target_as_str),
                    request.pane_id.as_ref().map(PaneId::as_str),
                    request.remote_host_id.as_ref().map(HostId::as_str),
                    request.session_id.as_ref().map(SessionId::as_str),
                    query,
                    prefix,
                    limit,
                ],
                history_from_row,
            )
            .map_err(|source| map_sqlite_error("Querying the command history failed", source))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|source| map_sqlite_error("Reading the command history results failed", source))
    }

    fn append_sync(&self, draft: CommandHistoryDraft) -> AppResult<CommandHistoryEntry> {
        let normalized = NormalizedCommandHistory::new(&draft.command)
            .map_err(|_| AppError::invalid("The history command is empty or too long"))?;
        if normalized.sensitive_skip_reason().is_some() {
            return Err(AppError::invalid("Sensitive commands are not written to the history"));
        }
        validate_history_context(
            draft.cwd.as_deref(),
            draft.shell.as_deref(),
            &[
                draft.session_id.as_ref().map(SessionId::as_str),
                draft.pane_id.as_ref().map(PaneId::as_str),
                draft.tab_id.as_ref().map(TabId::as_str),
                draft.profile_id.as_deref(),
                draft.remote_host_id.as_ref().map(HostId::as_str),
            ],
        )
        .map_err(|_| AppError::invalid("The history context is too long"))?;

        let inner = self.require_inner()?;
        inner.follow_vault();
        let _storage_guard = inner
            .storage
            .lock()
            .map_err(|_| AppError::infrastructure("The command database store lock is unavailable"))?;
        let mut connection = inner
            .connection
            .lock()
            .map_err(|_| AppError::infrastructure("The command database connection is in a bad state"))?;
        let entry_id = Uuid::new_v4().to_string();
        let transaction = connection
            .transaction()
            .map_err(|source| map_sqlite_error("Starting the command history transaction failed", source))?;
        transaction
            .execute(
                "INSERT INTO command_history (id, command, source, target, session_id, pane_id, tab_id, profile_id, remote_host_id, cwd, shell)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    entry_id,
                    inner.cipher.sealed(&normalized.command),
                    source_as_str(draft.source),
                    target_as_str(draft.target),
                    draft.session_id.as_ref().map(SessionId::as_str),
                    draft.pane_id.as_ref().map(PaneId::as_str),
                    draft.tab_id.as_ref().map(TabId::as_str),
                    draft.profile_id,
                    draft.remote_host_id.as_ref().map(HostId::as_str),
                    inner.cipher.sealed_option(draft.cwd.as_deref()),
                    draft.shell,
                ],
            )
            .map_err(|source| map_sqlite_error("Writing the command history failed", source))?;
        let entry = query_history_by_id(&transaction, &entry_id)
            .map_err(|source| map_sqlite_error("Reading the new command history failed", source))?
            .ok_or_else(|| AppError::infrastructure("The new command history record was lost"))?;
        transaction
            .commit()
            .map_err(|source| map_sqlite_error("Committing the command history transaction failed", source))?;
        Ok(entry)
    }

    fn delete_sync(&self, entry_id: &str) -> AppResult<bool> {
        if entry_id.is_empty()
            || entry_id.chars().count() > 160
            || entry_id.chars().any(char::is_control)
        {
            return Err(AppError::invalid("The command history ID is invalid"));
        }
        let inner = self.require_inner()?;
        let _storage_guard = inner
            .storage
            .lock()
            .map_err(|_| AppError::infrastructure("The command database store lock is unavailable"))?;
        let connection = inner
            .connection
            .lock()
            .map_err(|_| AppError::infrastructure("The command database connection is in a bad state"))?;
        connection
            .execute("DELETE FROM command_history WHERE id = ?1", [entry_id])
            .map(|affected| affected > 0)
            .map_err(|source| map_sqlite_error("Deleting the command history failed", source))
    }

    fn clear_sync(&self, request: CommandHistoryClearRequest) -> AppResult<u64> {
        let inner = self.require_inner()?;
        let _storage_guard = inner
            .storage
            .lock()
            .map_err(|_| AppError::infrastructure("The command database store lock is unavailable"))?;
        let connection = inner
            .connection
            .lock()
            .map_err(|_| AppError::infrastructure("The command database connection is in a bad state"))?;
        let affected = connection
            .execute(
                "DELETE FROM command_history WHERE (?1 IS NULL OR target = ?1)
                   AND (?2 IS NULL OR session_id = ?2)
                   AND (?3 IS NULL OR pane_id = ?3) AND (?4 IS NULL OR remote_host_id = ?4)",
                params![
                    request.target.map(target_as_str),
                    request.session_id.as_ref().map(SessionId::as_str),
                    request.pane_id.as_ref().map(PaneId::as_str),
                    request.remote_host_id.as_ref().map(HostId::as_str),
                ],
            )
            .map_err(|source| map_sqlite_error("Cleaning up the command history failed", source))?;
        u64::try_from(affected).map_err(|_| AppError::infrastructure("The command history delete count overflowed"))
    }

    fn lock_connection(&self) -> AppResult<std::sync::MutexGuard<'_, Connection>> {
        self.require_inner()?
            .connection
            .lock()
            .map_err(|_| AppError::infrastructure("The command database connection is in a bad state"))
    }
}

fn query_history_by_id(
    connection: &Connection,
    entry_id: &str,
) -> Result<Option<CommandHistoryEntry>, rusqlite::Error> {
    connection
        .query_row(
            "SELECT id, opened(command), source, target, session_id, pane_id, tab_id, profile_id, remote_host_id, opened(cwd), shell, created_at
             FROM command_history WHERE id = ?1",
            [entry_id],
            history_from_row,
        )
        .optional()
}

fn history_from_row(row: &Row<'_>) -> Result<CommandHistoryEntry, rusqlite::Error> {
    let source_text: String = row.get(2)?;
    let target_text: String = row.get(3)?;
    let source = parse_source(&source_text).ok_or_else(|| invalid_column_value(2))?;
    let target = parse_target(&target_text).ok_or_else(|| invalid_column_value(3))?;
    let session_id = row
        .get::<_, Option<String>>(4)?
        .map(|value| SessionId::parse(&value).map_err(|_| invalid_column_value(4)))
        .transpose()?;
    let pane_id = row
        .get::<_, Option<String>>(5)?
        .map(|value| PaneId::parse(&value).map_err(|_| invalid_column_value(5)))
        .transpose()?;
    let tab_id = row
        .get::<_, Option<String>>(6)?
        .map(|value| TabId::parse(&value).map_err(|_| invalid_column_value(6)))
        .transpose()?;
    let remote_host_id = row
        .get::<_, Option<String>>(8)?
        .map(|value| HostId::parse(&value).map_err(|_| invalid_column_value(8)))
        .transpose()?;
    Ok(CommandHistoryEntry {
        id: row.get(0)?,
        command: row.get(1)?,
        source,
        target,
        session_id,
        pane_id,
        tab_id,
        profile_id: row.get(7)?,
        remote_host_id,
        cwd: row.get(9)?,
        shell: row.get(10)?,
        created_at: row.get(11)?,
    })
}

fn invalid_column_value(index: usize) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        index,
        Type::Text,
        Box::new(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid persisted enum or identity",
        )),
    )
}

const fn source_as_str(source: CommandHistorySource) -> &'static str {
    match source {
        CommandHistorySource::User => "user",
        CommandHistorySource::Snippet => "snippet",
        CommandHistorySource::Workflow => "workflow",
        CommandHistorySource::Broadcast => "broadcast",
        CommandHistorySource::Tool => "tool",
    }
}

fn parse_source(source: &str) -> Option<CommandHistorySource> {
    match source {
        "user" => Some(CommandHistorySource::User),
        "snippet" => Some(CommandHistorySource::Snippet),
        "workflow" => Some(CommandHistorySource::Workflow),
        "broadcast" => Some(CommandHistorySource::Broadcast),
        "tool" => Some(CommandHistorySource::Tool),
        _ => None,
    }
}

const fn target_as_str(target: CommandHistoryTarget) -> &'static str {
    match target {
        CommandHistoryTarget::Local => "local",
        CommandHistoryTarget::Ssh => "ssh",
        CommandHistoryTarget::Telnet => "telnet",
        CommandHistoryTarget::Serial => "serial",
        CommandHistoryTarget::Container => "dockerContainer",
    }
}

fn parse_target(target: &str) -> Option<CommandHistoryTarget> {
    match target {
        "local" => Some(CommandHistoryTarget::Local),
        "ssh" => Some(CommandHistoryTarget::Ssh),
        "telnet" => Some(CommandHistoryTarget::Telnet),
        "serial" => Some(CommandHistoryTarget::Serial),
        "dockerContainer" => Some(CommandHistoryTarget::Container),
        _ => None,
    }
}

fn like_contains_pattern(query: &str) -> String {
    let mut pattern = String::with_capacity(query.len() + 2);
    pattern.push('%');
    for character in query.chars() {
        if matches!(character, '\\' | '%' | '_') {
            pattern.push('\\');
        }
        pattern.push(character);
    }
    pattern.push('%');
    pattern
}

fn map_sqlite_error(context: &'static str, error: rusqlite::Error) -> AppError {
    AppError::infrastructure_with_source(context, error)
}
