//! One-time migration of command.sqlite with recovery after a crash.

use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};

use dustterm_application::{
    AppError, AppResult,
    data_migration::{DataMigrationSubsystem, RecoveryImpact, StartupRecoverySummary},
};
use rusqlite::{Connection, ErrorCode, OpenFlags, backup::Backup};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{recovery, workspace::outcome::PlannerOutcome};
use crate::{
    command_history::{CommandHistoryMigrationResult, migrate_legacy_command_history},
    storage::{AtomicCommitError, CommitMode, commit_staged_file},
};

const DATABASE_RELATIVE_PATH: &str = "data/command.sqlite";
const DATABASE_WAL_RELATIVE_PATH: &str = "data/command.sqlite-wal";
const DATABASE_SHM_RELATIVE_PATH: &str = "data/command.sqlite-shm";
const SQLITE_HEADER: &[u8] = b"SQLite format 3\0";
const CURRENT_SQLITE_SCHEMA: u32 = 3;
const SQLITE_PRIVATE_DIRECTORY: &str = "sqlite";
const BEFORE_DIRECTORY: &str = "before";
const STAGED_DIRECTORY: &str = "staged";
const RAW_SIDECARS_DIRECTORY: &str = "raw-sidecars";
const DATABASE_FILE_NAME: &str = "command.sqlite";
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub(crate) struct PreparedSqliteMigration {
    pub(crate) journal: Option<SqliteJournalEntry>,
    pub(crate) changed: bool,
    pub(crate) recovery_summary: Option<StartupRecoverySummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SqliteJournalEntry {
    pub(crate) source_schema_version: u32,
    pub(crate) source_database_sha256: String,
    pub(crate) consistent_before_sha256: String,
    pub(crate) staged_database_sha256: String,
    pub(crate) source_wal_sha256: Option<String>,
    pub(crate) source_shm_sha256: Option<String>,
}

pub(super) fn inspect_legacy_command_history_outcome(root: &Path) -> AppResult<PlannerOutcome> {
    let mut outcome = PlannerOutcome::new();
    let data_directory = root.join("data");
    match fs::symlink_metadata(&data_directory) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => {}
        Ok(_) => {
            outcome.push_issue(
                "unsafe_command_history_path",
                DataMigrationSubsystem::CommandHistory,
                RecoveryImpact::FeatureUnavailable,
                Some(DATABASE_RELATIVE_PATH.to_owned()),
                Some("The command history directory is not a safe directory".to_owned()),
            );
            return Ok(outcome);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(outcome),
        Err(error) => {
            let error = io_error("Checking the command history directory failed")(error);
            outcome.push_issue(
                "unsafe_command_history_path",
                DataMigrationSubsystem::CommandHistory,
                RecoveryImpact::FeatureUnavailable,
                Some(DATABASE_RELATIVE_PATH.to_owned()),
                Some("The command history directory cannot be read right now; the original path was kept".to_owned()),
            );
            tracing::warn!(
                error_code = error.public_code().as_str(),
                message = error.public_message(),
                "Checking the command history directory failed; the local self-repair was skipped"
            );
            return Ok(outcome);
        }
    }

    let database = database_presence(&data_directory.join("command.sqlite"), &mut outcome);
    let wal = database_presence(&data_directory.join("command.sqlite-wal"), &mut outcome);
    let shm = database_presence(&data_directory.join("command.sqlite-shm"), &mut outcome);
    let has_database = matches!(database, FilePresence::Regular);
    let has_wal = matches!(wal, FilePresence::Regular);
    let has_shm = matches!(shm, FilePresence::Regular);

    if !has_database {
        if has_wal {
            push_unit_plan(
                &mut outcome,
                &[DATABASE_WAL_RELATIVE_PATH],
                "orphan_command_history_sidecar",
                RecoveryImpact::FeatureUnavailable,
                Some("The command history has an orphan WAL file".to_owned()),
            );
        }
        if has_shm {
            push_unit_plan(
                &mut outcome,
                &[DATABASE_SHM_RELATIVE_PATH],
                "orphan_command_history_sidecar",
                RecoveryImpact::FeatureUnavailable,
                Some("The command history has an orphan SHM file".to_owned()),
            );
        }
        return Ok(outcome);
    }

    let prefix = match read_database_prefix(&data_directory.join("command.sqlite"), 100) {
        Ok(prefix) => prefix,
        Err(_) => {
            outcome.push_issue(
                "command_history_check_deferred",
                DataMigrationSubsystem::CommandHistory,
                RecoveryImpact::Notice,
                Some(DATABASE_RELATIVE_PATH.to_owned()),
                Some("The command history header cannot be read right now; the original file was kept".to_owned()),
            );
            return Ok(outcome);
        }
    };
    if prefix.len() < 100 || !prefix.starts_with(SQLITE_HEADER) {
        push_complete_unit_plan(
            &mut outcome,
            has_wal,
            has_shm,
            "corrupt_command_history_database",
            RecoveryImpact::FeatureUnavailable,
            Some("The command history database header is damaged".to_owned()),
        );
        return Ok(outcome);
    }
    let header_schema_version =
        u32::from_be_bytes([prefix[60], prefix[61], prefix[62], prefix[63]]);
    if has_shm && !has_wal {
        push_complete_unit_plan(
            &mut outcome,
            has_wal,
            has_shm,
            "corrupt_command_history_database",
            RecoveryImpact::FeatureUnavailable,
            Some("The command history SHM has no matching WAL".to_owned()),
        );
        return Ok(outcome);
    }
    if header_schema_version > CURRENT_SQLITE_SCHEMA {
        push_complete_unit_plan(
            &mut outcome,
            has_wal,
            has_shm,
            "unsupported_command_history_schema",
            RecoveryImpact::FeatureUnavailable,
            Some(format!("detected schema version {header_schema_version}")),
        );
        return Ok(outcome);
    }
    if has_wal {
        outcome.push_notice(
            dustterm_application::data_migration::DataMigrationNotice::SqliteWalPresent,
        );
    }
    Ok(outcome)
}

pub(super) fn heal_current_command_history_locked(
    root: &Path,
) -> AppResult<Option<StartupRecoverySummary>> {
    let data_directory = root.join("data");
    let database_path = data_directory.join(DATABASE_FILE_NAME);
    let database = match locked_file_presence(&database_path) {
        Ok(presence) => presence,
        Err(error) => {
            tracing::warn!(
                error_code = error.public_code().as_str(),
                message = error.public_message(),
                "The command history state cannot be read; the SQLite self-repair was skipped and the original path kept"
            );
            return Ok(None);
        }
    };
    let wal = match locked_file_presence(&sidecar_path(&database_path, "-wal")) {
        Ok(presence) => presence,
        Err(error) => {
            tracing::warn!(
                error_code = error.public_code().as_str(),
                message = error.public_message(),
                "The command history WAL state cannot be read; the SQLite self-repair was skipped"
            );
            return Ok(None);
        }
    };
    let shm = match locked_file_presence(&sidecar_path(&database_path, "-shm")) {
        Ok(presence) => presence,
        Err(error) => {
            tracing::warn!(
                error_code = error.public_code().as_str(),
                message = error.public_message(),
                "The command history SHM state cannot be read; the SQLite self-repair was skipped"
            );
            return Ok(None);
        }
    };

    if matches!(database, FilePresence::Missing)
        && matches!(wal, FilePresence::Missing)
        && matches!(shm, FilePresence::Missing)
    {
        return Ok(None);
    }
    if [database, wal, shm]
        .into_iter()
        .any(|presence| matches!(presence, FilePresence::Unsafe))
    {
        tracing::warn!("The command history contains a non-regular file; the SQLite self-repair was skipped and the original path kept");
        return Ok(None);
    }

    let has_database = matches!(database, FilePresence::Regular);
    let has_wal = matches!(wal, FilePresence::Regular);
    let has_shm = matches!(shm, FilePresence::Regular);
    if !has_database {
        return quarantine_current_command_history_unit(
            root,
            has_database,
            has_wal,
            has_shm,
            "orphan_command_history_sidecar",
            "The main command history database is missing; its sidecar files are orphans".to_owned(),
        )
        .map(Some);
    }
    if has_shm && !has_wal {
        return quarantine_current_command_history_unit(
            root,
            has_database,
            has_wal,
            has_shm,
            "corrupt_command_history_database",
            "The command history SHM has no matching WAL".to_owned(),
        )
        .map(Some);
    }

    let prefix = match read_database_prefix(&database_path, 100) {
        Ok(prefix) => prefix,
        Err(error) => {
            tracing::warn!(
                error_code = error.public_code().as_str(),
                message = error.public_message(),
                "The command history header cannot be read; the SQLite self-repair was skipped and the original file kept"
            );
            return Ok(None);
        }
    };
    if prefix.len() < 100 || !prefix.starts_with(SQLITE_HEADER) {
        return quarantine_current_command_history_unit(
            root,
            has_database,
            has_wal,
            has_shm,
            "corrupt_command_history_database",
            "The command history database header is damaged".to_owned(),
        )
        .map(Some);
    }
    let header_schema_version =
        u32::from_be_bytes([prefix[60], prefix[61], prefix[62], prefix[63]]);
    if header_schema_version > CURRENT_SQLITE_SCHEMA {
        return quarantine_current_command_history_unit(
            root,
            has_database,
            has_wal,
            has_shm,
            "unsupported_command_history_schema",
            format!("detected schema version {header_schema_version}"),
        )
        .map(Some);
    }

    let check = match if has_wal {
        deep_check_command_history(&data_directory, true)
    } else {
        check_database_immutable(&database_path)
    } {
        Ok(check) => check,
        Err(error) => {
            tracing::warn!(
                error_code = error.public_code().as_str(),
                message = error.public_message(),
                "The deep check of the command history failed; the SQLite self-repair was skipped and the original file kept"
            );
            return Ok(None);
        }
    };
    match check {
        SqliteDeepCheck::Healthy { .. } => Ok(None),
        SqliteDeepCheck::Corrupt => quarantine_current_command_history_unit(
            root,
            has_database,
            has_wal,
            has_shm,
            "corrupt_command_history_database",
            "The command history database failed its integrity check".to_owned(),
        )
        .map(Some),
        SqliteDeepCheck::UnsupportedSchema(schema_version) => {
            quarantine_current_command_history_unit(
                root,
                has_database,
                has_wal,
                has_shm,
                "unsupported_command_history_schema",
                format!("detected schema version {schema_version}"),
            )
            .map(Some)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SqliteDeepCheck {
    Healthy { schema_version: u32 },
    Corrupt,
    UnsupportedSchema(u32),
}

fn deep_check_command_history(data_directory: &Path, has_wal: bool) -> AppResult<SqliteDeepCheck> {
    let temporary = tempfile::tempdir().map_err(io_error("Creating the isolated command history check directory failed"))?;
    let main_directory = temporary.path().join("main");
    let main_check = check_database_copy(data_directory, &main_directory, false)?;
    if !matches!(main_check, SqliteDeepCheck::Healthy { .. }) || !has_wal {
        return Ok(main_check);
    }
    let wal_directory = temporary.path().join("with-wal");
    check_database_copy(data_directory, &wal_directory, true)
}

fn check_database_copy(
    source_directory: &Path,
    destination_directory: &Path,
    include_wal: bool,
) -> AppResult<SqliteDeepCheck> {
    fs::create_dir_all(destination_directory).map_err(io_error("Creating the isolated command history copy directory failed"))?;
    let source_database = source_directory.join(DATABASE_FILE_NAME);
    let temporary_database = destination_directory.join(DATABASE_FILE_NAME);
    copy_file_stable(&source_database, &temporary_database)?;
    if include_wal {
        let source_wal = source_directory.join(format!("{DATABASE_FILE_NAME}-wal"));
        let temporary_wal = destination_directory.join(format!("{DATABASE_FILE_NAME}-wal"));
        copy_file_stable(&source_wal, &temporary_wal)?;
    }

    let connection =
        match Connection::open_with_flags(&temporary_database, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(connection) => connection,
            Err(read_only_error) => {
                if matches!(
                    read_only_error.sqlite_error_code(),
                    Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
                ) {
                    return Ok(SqliteDeepCheck::Corrupt);
                }
                match Connection::open(&temporary_database) {
                    Ok(connection) => connection,
                    Err(error) => {
                        return classify_sqlite_error(error, "Opening the isolated command history copy failed");
                    }
                }
            }
        };
    check_database_connection(&connection)
}

fn check_database_immutable(database: &Path) -> AppResult<SqliteDeepCheck> {
    let uri = immutable_database_uri(database)?;
    let connection = match Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    ) {
        Ok(connection) => connection,
        Err(error) => {
            return classify_sqlite_error(error, "Opening the current command history database failed");
        }
    };
    check_database_connection(&connection)
}

fn immutable_database_uri(path: &Path) -> AppResult<String> {
    let absolute = std::path::absolute(path).map_err(io_error("Resolving the immutable command database path failed"))?;
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut uri = String::from("file:");
    for byte in absolute.as_os_str().as_encoded_bytes() {
        uri.push('%');
        uri.push(char::from(HEX[usize::from(byte >> 4)]));
        uri.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    uri.push_str("?immutable=1");
    Ok(uri)
}

fn check_database_connection(connection: &Connection) -> AppResult<SqliteDeepCheck> {
    connection
        .busy_timeout(SQLITE_BUSY_TIMEOUT)
        .map_err(sqlite_error("Setting the busy timeout for the command history check failed"))?;
    let schema_version =
        match connection.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0)) {
            Ok(version) => version,
            Err(error) => {
                return classify_sqlite_error(error, "Reading the command history schema failed");
            }
        };
    let Ok(schema_version) = u32::try_from(schema_version) else {
        return Ok(SqliteDeepCheck::Corrupt);
    };
    if schema_version > CURRENT_SQLITE_SCHEMA {
        return Ok(SqliteDeepCheck::UnsupportedSchema(schema_version));
    }
    let quick_check =
        match connection.query_row("PRAGMA quick_check(1)", [], |row| row.get::<_, String>(0)) {
            Ok(result) => result,
            Err(error) => {
                return classify_sqlite_error(error, "Checking the command history integrity failed");
            }
        };
    if quick_check.trim() != "ok" {
        return Ok(SqliteDeepCheck::Corrupt);
    }
    Ok(SqliteDeepCheck::Healthy { schema_version })
}

fn copy_file_stable(source: &Path, destination: &Path) -> AppResult<()> {
    let before = fs::symlink_metadata(source).map_err(io_error("Reading the command history copy source failed"))?;
    if before.file_type().is_symlink() || !before.is_file() {
        return Err(AppError::conflict("The command history copy source is not a regular file"));
    }
    fs::copy(source, destination).map_err(io_error("Copying the isolated command history copy failed"))?;
    let after = fs::symlink_metadata(source).map_err(io_error("Checking the command history copy source failed"))?;
    let copied = fs::metadata(destination).map_err(io_error("Checking the isolated command history copy failed"))?;
    if before.len() != after.len()
        || before.modified().ok() != after.modified().ok()
        || copied.len() != before.len()
    {
        return Err(AppError::conflict("The command history changed during the isolated copy"));
    }
    Ok(())
}

fn classify_sqlite_error(
    error: rusqlite::Error,
    context: &'static str,
) -> AppResult<SqliteDeepCheck> {
    match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Ok(SqliteDeepCheck::Corrupt),
        _ => Err(sqlite_error(context)(error)),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilePresence {
    Missing,
    Regular,
    Unsafe,
}

fn database_presence(path: &Path, outcome: &mut PlannerOutcome) -> FilePresence {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => {
            FilePresence::Regular
        }
        Ok(_) => {
            let relative = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| format!("data/{name}"))
                .unwrap_or_else(|| DATABASE_RELATIVE_PATH.to_owned());
            outcome.push_issue(
                "unsafe_command_history_path",
                DataMigrationSubsystem::CommandHistory,
                RecoveryImpact::FeatureUnavailable,
                Some(relative),
                Some("The command history file path contains a link or a non-regular file".to_owned()),
            );
            FilePresence::Unsafe
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => FilePresence::Missing,
        Err(_) => FilePresence::Unsafe,
    }
}

fn locked_file_presence(path: &Path) -> AppResult<FilePresence> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => {
            Ok(FilePresence::Regular)
        }
        Ok(_) => Ok(FilePresence::Unsafe),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(FilePresence::Missing),
        Err(error) => Err(io_error("Checking the current command history file failed")(error)),
    }
}

fn read_database_prefix(path: &Path, count: usize) -> AppResult<Vec<u8>> {
    let metadata = fs::symlink_metadata(path).map_err(io_error("Reading the command history header failed"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(AppError::conflict("The command history path is not a regular file"));
    }
    let mut file = File::open(path).map_err(io_error("Reading the command history header failed"))?;
    let mut bytes = vec![0; count];
    let mut read = 0;
    while read < count {
        let amount = file
            .read(&mut bytes[read..])
            .map_err(io_error("Reading the command history header failed"))?;
        if amount == 0 {
            break;
        }
        read += amount;
    }
    bytes.truncate(read);
    Ok(bytes)
}

fn push_complete_unit_plan(
    outcome: &mut PlannerOutcome,
    has_wal: bool,
    has_shm: bool,
    reason_code: &str,
    impact: RecoveryImpact,
    detail: Option<String>,
) {
    let mut paths = vec![DATABASE_RELATIVE_PATH];
    if has_wal {
        paths.push(DATABASE_WAL_RELATIVE_PATH);
    }
    if has_shm {
        paths.push(DATABASE_SHM_RELATIVE_PATH);
    }
    push_unit_plan(outcome, &paths, reason_code, impact, detail);
}

fn push_unit_plan(
    outcome: &mut PlannerOutcome,
    paths: &[&str],
    reason_code: &str,
    impact: RecoveryImpact,
    detail: Option<String>,
) {
    for path in paths {
        outcome.push_quarantine(
            DataMigrationSubsystem::CommandHistory,
            *path,
            reason_code,
            impact,
            detail.clone(),
            true,
        );
    }
}

fn regular_file_present(path: &Path) -> AppResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Ok(false),
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_error("Checking the command history sidecar failed")(error)),
    }
}

fn quarantine_command_history_unit(
    root: &Path,
    has_wal: bool,
    has_shm: bool,
    reason_code: &str,
    detail: String,
) -> AppResult<PreparedSqliteMigration> {
    let mut outcome = PlannerOutcome::new();
    push_complete_unit_plan(
        &mut outcome,
        has_wal,
        has_shm,
        reason_code,
        RecoveryImpact::FeatureUnavailable,
        Some(detail),
    );
    let summary = recovery::execute_quarantine(root, &outcome.quarantine)?;
    Ok(PreparedSqliteMigration {
        journal: None,
        changed: false,
        recovery_summary: Some(summary),
    })
}

fn quarantine_current_command_history_unit(
    root: &Path,
    has_database: bool,
    has_wal: bool,
    has_shm: bool,
    reason_code: &str,
    detail: String,
) -> AppResult<StartupRecoverySummary> {
    let mut paths = Vec::with_capacity(3);
    if has_database {
        paths.push(DATABASE_RELATIVE_PATH);
    }
    if has_wal {
        paths.push(DATABASE_WAL_RELATIVE_PATH);
    }
    if has_shm {
        paths.push(DATABASE_SHM_RELATIVE_PATH);
    }
    if paths.is_empty() {
        return Err(AppError::conflict("The command history has no regular file to isolate"));
    }
    let mut outcome = PlannerOutcome::new();
    push_unit_plan(
        &mut outcome,
        &paths,
        reason_code,
        RecoveryImpact::FeatureUnavailable,
        Some(detail),
    );
    recovery::execute_quarantine(root, &outcome.quarantine)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SqliteRecoveryState {
    Prepared,
    CommitInterrupted,
    Committed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SourceFingerprint {
    database_sha256: String,
    wal_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SidecarLocation {
    Root,
    Backup,
    Absent,
}

pub(crate) fn prepare(root: &Path, operation_dir: &Path) -> AppResult<PreparedSqliteMigration> {
    validate_operation_directory(root, operation_dir)?;
    let database = root.join(DATABASE_RELATIVE_PATH);
    let Some(initial_fingerprint) = source_fingerprint(root)? else {
        return Ok(PreparedSqliteMigration {
            journal: None,
            changed: false,
            recovery_summary: None,
        });
    };

    let has_wal = regular_file_present(&sidecar_path(&database, "-wal"))?;
    let has_shm = regular_file_present(&sidecar_path(&database, "-shm"))?;
    if has_shm && !has_wal {
        return quarantine_command_history_unit(
            root,
            has_wal,
            has_shm,
            "corrupt_command_history_database",
            "The command history SHM has no matching WAL".to_owned(),
        );
    }
    match deep_check_command_history(&root.join("data"), has_wal)? {
        SqliteDeepCheck::Healthy { .. } => {}
        SqliteDeepCheck::Corrupt => {
            return quarantine_command_history_unit(
                root,
                has_wal,
                has_shm,
                "corrupt_command_history_database",
                "The command history database failed its integrity check".to_owned(),
            );
        }
        SqliteDeepCheck::UnsupportedSchema(schema_version) => {
            return quarantine_command_history_unit(
                root,
                has_wal,
                has_shm,
                "unsupported_command_history_schema",
                format!("detected schema version {schema_version}"),
            );
        }
    }

    let (before_database, staged_database) = private_database_paths(operation_dir);
    let (before_wal, before_shm) = private_sidecar_paths(operation_dir);
    ensure_private_layout(operation_dir)?;
    let pending = pending_database_path(root, operation_dir)?;
    ensure_absent(&before_database)?;
    ensure_absent(&staged_database)?;
    ensure_absent(&sidecar_path(&staged_database, "-wal"))?;
    ensure_absent(&sidecar_path(&staged_database, "-shm"))?;
    ensure_absent(&sidecar_path(&before_database, "-wal"))?;
    ensure_absent(&sidecar_path(&before_database, "-shm"))?;
    ensure_absent(&before_wal)?;
    ensure_absent(&before_shm)?;
    ensure_absent(&pending)?;

    let preparation = (|| {
        let (source_schema_version, consistent_before_sha256) = create_consistent_before(
            &database,
            &before_database,
            initial_fingerprint.wal_sha256.is_some(),
        )?;
        let migration_result = migrate_legacy_command_history(&before_database, &staged_database)
            .map_err(|error| {
            AppError::infrastructure_with_source("Verifying the migrated command database copy failed", error)
        })?;
        validate_migration_result(source_schema_version, migration_result)?;

        let final_fingerprint = source_fingerprint(root)?
            .ok_or_else(|| AppError::conflict("The command database disappeared during the migration; the recovery data was kept"))?;
        if final_fingerprint.database_sha256 != initial_fingerprint.database_sha256
            || final_fingerprint.wal_sha256 != initial_fingerprint.wal_sha256
        {
            return Err(AppError::conflict(
                "The command database changed during the migration; the recovery data was kept",
            ));
        }

        if source_schema_version == 3 {
            cleanup_private_database(&staged_database)?;
            cleanup_private_database(&before_database)?;
            return Ok(PreparedSqliteMigration {
                journal: None,
                changed: false,
                recovery_summary: None,
            });
        }

        let entry = SqliteJournalEntry {
            source_schema_version,
            source_database_sha256: final_fingerprint.database_sha256,
            consistent_before_sha256,
            staged_database_sha256: hash_required_regular_file(&staged_database)?,
            source_wal_sha256: final_fingerprint.wal_sha256,
            source_shm_sha256: optional_regular_file_hash(&sidecar_path(&database, "-shm"))?,
        };
        validate_journal(&entry)?;
        Ok(PreparedSqliteMigration {
            journal: Some(entry),
            changed: true,
            recovery_summary: None,
        })
    })();

    if preparation.is_err() {
        cleanup_private_database_best_effort(&before_database);
        cleanup_private_database_best_effort(&staged_database);
    }
    preparation
}

pub(crate) fn validate_journal(entry: &SqliteJournalEntry) -> AppResult<()> {
    if !(0..=2).contains(&entry.source_schema_version)
        || !is_sha256(&entry.source_database_sha256)
        || !is_sha256(&entry.consistent_before_sha256)
        || !is_sha256(&entry.staged_database_sha256)
        || entry
            .source_wal_sha256
            .as_deref()
            .is_some_and(|hash| !is_sha256(hash))
        || entry
            .source_shm_sha256
            .as_deref()
            .is_some_and(|hash| !is_sha256(hash))
    {
        return Err(AppError::invalid("The SQLite migration log structure or checksum is invalid"));
    }
    Ok(())
}

pub(crate) fn inspect_entry(
    root: &Path,
    operation_dir: &Path,
    entry: &SqliteJournalEntry,
) -> AppResult<SqliteRecoveryState> {
    validate_journal(entry)?;
    validate_operation_directory(root, operation_dir)?;
    validate_private_layout(operation_dir)?;
    validate_before_snapshot(operation_dir, entry)?;
    validate_data_directory(root, true)?;

    let database = root.join(DATABASE_RELATIVE_PATH);
    let source_hash = optional_regular_file_hash(&database)?
        .ok_or_else(|| AppError::conflict("The command database is missing; the migration recovery was blocked"))?;
    let database_is_before = source_hash == entry.source_database_sha256;
    let database_is_after = source_hash == entry.staged_database_sha256;
    if !database_is_before && !database_is_after {
        return Err(AppError::conflict(
            "The command database matches neither version in the migration log; everything was left untouched",
        ));
    }

    let pending = pending_database_path(root, operation_dir)?;
    let (_, staged_database) = private_database_paths(operation_dir);
    let (before_wal, before_shm) = private_sidecar_paths(operation_dir);
    let private_stage_hash = optional_regular_file_hash(&staged_database)?;
    let pending_hash = optional_regular_file_hash(&pending)?;
    let stage_available = match (private_stage_hash, pending_hash) {
        (Some(private_hash), None) if private_hash == entry.staged_database_sha256 => true,
        (None, Some(pending_hash)) if pending_hash == entry.staged_database_sha256 => true,
        (None, None) if database_is_after => false,
        (Some(_), Some(_)) => {
            return Err(AppError::conflict(
                "The SQLite migration staging exists in two places; both were left untouched",
            ));
        }
        _ => {
            return Err(AppError::conflict(
                "The SQLite migration staging is missing or does not match its checksum; it was left untouched",
            ));
        }
    };
    if database_is_before && !stage_available {
        return Err(AppError::conflict(
            "The command database is not committed, but the migration staging is missing; everything was left untouched",
        ));
    }
    if database_is_after && stage_available {
        return Err(AppError::conflict(
            "The command database is committed, but the staging still exists; everything was left untouched",
        ));
    }

    let wal_location = inspect_sidecar(
        &sidecar_path(&database, "-wal"),
        &before_wal,
        entry.source_wal_sha256.as_deref(),
    )?;
    let shm_location = inspect_sidecar(
        &sidecar_path(&database, "-shm"),
        &before_shm,
        entry.source_shm_sha256.as_deref(),
    )?;
    let all_sidecars_backed = [wal_location, shm_location]
        .into_iter()
        .all(|location| matches!(location, SidecarLocation::Backup | SidecarLocation::Absent));
    let all_sidecars_at_source = [wal_location, shm_location]
        .into_iter()
        .all(|location| matches!(location, SidecarLocation::Root | SidecarLocation::Absent));

    match (
        database_is_before,
        all_sidecars_backed,
        all_sidecars_at_source,
    ) {
        (true, _, true) => Ok(SqliteRecoveryState::Prepared),
        (true, _, false) => Ok(SqliteRecoveryState::CommitInterrupted),
        (false, true, _) => Ok(SqliteRecoveryState::Committed),
        (false, false, _) => Ok(SqliteRecoveryState::CommitInterrupted),
    }
}

pub(crate) fn apply(
    root: &Path,
    operation_dir: &Path,
    entry: &SqliteJournalEntry,
) -> AppResult<()> {
    match inspect_entry(root, operation_dir, entry)? {
        SqliteRecoveryState::Committed => return verify_committed(root, operation_dir, entry),
        SqliteRecoveryState::Prepared | SqliteRecoveryState::CommitInterrupted => {}
    }

    let database = root.join(DATABASE_RELATIVE_PATH);
    let (_, staged_database) = private_database_paths(operation_dir);
    let (before_wal, before_shm) = private_sidecar_paths(operation_dir);
    move_original_sidecar(
        &sidecar_path(&database, "-wal"),
        &before_wal,
        entry.source_wal_sha256.as_deref(),
    )?;
    move_original_sidecar(
        &sidecar_path(&database, "-shm"),
        &before_shm,
        entry.source_shm_sha256.as_deref(),
    )?;

    let pending = pending_database_path(root, operation_dir)?;
    match inspect_entry(root, operation_dir, entry)? {
        SqliteRecoveryState::Committed => return verify_committed(root, operation_dir, entry),
        SqliteRecoveryState::Prepared | SqliteRecoveryState::CommitInterrupted => {}
    }

    let current_database_hash = hash_required_regular_file(&database)?;
    if current_database_hash != entry.source_database_sha256 {
        return Err(AppError::conflict(
            "The command database changed before the replacement; the migration recovery was blocked",
        ));
    }
    match optional_regular_file_hash(&pending)? {
        Some(hash) if hash == entry.staged_database_sha256 => {}
        None => {
            let stage_hash = hash_required_regular_file(&staged_database)?;
            if stage_hash != entry.staged_database_sha256 {
                return Err(AppError::conflict("Verifying the SQLite migration staging failed"));
            }
            commit_file(&staged_database, &pending, CommitMode::MoveStagedNoReplace)?;
        }
        Some(_) => {
            return Err(AppError::conflict(
                "The pending file of the atomic SQLite replacement holds other content; it was left untouched",
            ));
        }
    }

    validate_pending_replace(root, operation_dir, entry)?;
    match commit_staged_file(&pending, &database, CommitMode::ReplaceExisting) {
        Ok(()) => verify_committed(root, operation_dir, entry),
        Err(AtomicCommitError::NotCommitted(error)) => Err(AppError::infrastructure_with_source(
            "The atomic replacement of the command database did not finish",
            error,
        )),
        Err(AtomicCommitError::CommitUnknown(error)) => {
            if verify_committed(root, operation_dir, entry).is_ok() {
                Ok(())
            } else {
                Err(AppError::outcome_unknown_with_source(
                    "The result of the atomic command database replacement is unknown; the recovery data was kept",
                    error,
                ))
            }
        }
    }
}

fn validate_pending_replace(
    root: &Path,
    operation_dir: &Path,
    entry: &SqliteJournalEntry,
) -> AppResult<()> {
    let _recovery_state = inspect_entry(root, operation_dir, entry)?;
    let database = root.join(DATABASE_RELATIVE_PATH);
    if hash_required_regular_file(&database)? != entry.source_database_sha256 {
        return Err(AppError::conflict(
            "The command database is no longer in its pre-migration state; the atomic replacement was blocked",
        ));
    }

    let pending = pending_database_path(root, operation_dir)?;
    if hash_required_regular_file(&pending)? != entry.staged_database_sha256 {
        return Err(AppError::conflict(
            "Verifying the pending file of the atomic SQLite replacement failed; it was left untouched",
        ));
    }
    let (_, staged_database) = private_database_paths(operation_dir);
    if optional_regular_file_hash(&staged_database)?.is_some() {
        return Err(AppError::conflict(
            "The private stage was not empty before the atomic SQLite replacement; it was left untouched",
        ));
    }

    let (before_wal, before_shm) = private_sidecar_paths(operation_dir);
    for (suffix, backup, expected_hash) in [
        ("-wal", before_wal, entry.source_wal_sha256.as_deref()),
        ("-shm", before_shm, entry.source_shm_sha256.as_deref()),
    ] {
        let location = inspect_sidecar(&sidecar_path(&database, suffix), &backup, expected_hash)?;
        if !matches!(location, SidecarLocation::Backup | SidecarLocation::Absent) {
            return Err(AppError::conflict(
                "The original WAL/SHM is not in the verified backup yet; the atomic replacement was blocked",
            ));
        }
    }
    Ok(())
}

pub(crate) fn verify_committed(
    root: &Path,
    operation_dir: &Path,
    entry: &SqliteJournalEntry,
) -> AppResult<()> {
    if inspect_entry(root, operation_dir, entry)? == SqliteRecoveryState::Committed {
        Ok(())
    } else {
        Err(AppError::conflict(
            "The command database migration is not finished; the format marker cannot be committed",
        ))
    }
}

fn create_consistent_before(
    source_path: &Path,
    destination: &Path,
    source_wal_present: bool,
) -> AppResult<(u32, String)> {
    let mut source = if source_wal_present {
        Connection::open_with_flags(source_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
    } else {
        let uri = immutable_database_uri(source_path)?;
        Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
        )
    }
    .map_err(sqlite_error("Reading the command database snapshot failed"))?;
    source
        .busy_timeout(SQLITE_BUSY_TIMEOUT)
        .map_err(sqlite_error("Reading the command database snapshot failed"))?;
    let snapshot = source
        .transaction()
        .map_err(sqlite_error("Reading the command database snapshot failed"))?;
    let schema_version = snapshot
        .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
        .map_err(sqlite_error("Reading the command database schema failed"))?;
    let schema_version = u32::try_from(schema_version)
        .map_err(|_| AppError::conflict("The command database schema version is invalid"))?;
    if schema_version > 3 {
        return Err(AppError::unsupported("The command database schema version is newer than the current version"));
    }

    let mut target =
        Connection::open(destination).map_err(sqlite_error("Creating the consistent command database backup failed"))?;
    {
        let backup = Backup::new(&snapshot, &mut target)
            .map_err(sqlite_error("Creating the consistent command database backup failed"))?;
        backup
            .run_to_completion(128, Duration::from_millis(20), None)
            .map_err(sqlite_error("Creating the consistent command database backup failed"))?;
    }
    target
        .pragma_update(None, "journal_mode", "DELETE")
        .map_err(sqlite_error("Sealing the consistent command database backup failed"))?;
    target
        .close()
        .map_err(|(_, error)| sqlite_error("Sealing the consistent command database backup failed")(error))?;
    snapshot
        .commit()
        .map_err(sqlite_error("Closing the command database snapshot failed"))?;
    source
        .close()
        .map_err(|(_, error)| sqlite_error("Closing the command database snapshot failed")(error))?;

    let backup_hash = hash_required_regular_file(destination)?;
    Ok((schema_version, backup_hash))
}

fn validate_migration_result(
    expected_source_version: u32,
    result: CommandHistoryMigrationResult,
) -> AppResult<()> {
    if result.source_schema_version != expected_source_version || result.target_schema_version != 3
    {
        return Err(AppError::conflict("The command database migration result does not match the prechecked version"));
    }
    Ok(())
}

fn validate_before_snapshot(operation_dir: &Path, entry: &SqliteJournalEntry) -> AppResult<()> {
    let (before_database, _) = private_database_paths(operation_dir);
    if hash_required_regular_file(&before_database)? != entry.consistent_before_sha256 {
        return Err(AppError::conflict(
            "The consistent before-backup of the command database is missing or failed its check; everything was left untouched",
        ));
    }
    Ok(())
}

fn inspect_sidecar(
    root_path: &Path,
    backup_path: &Path,
    expected_hash: Option<&str>,
) -> AppResult<SidecarLocation> {
    let root_hash = optional_regular_file_hash(root_path)?;
    let backup_hash = optional_regular_file_hash(backup_path)?;
    match (expected_hash, root_hash.as_deref(), backup_hash.as_deref()) {
        (None, None, None) => Ok(SidecarLocation::Absent),
        (Some(expected), Some(root), None) if expected == root => Ok(SidecarLocation::Root),
        (Some(expected), None, Some(backup)) if expected == backup => Ok(SidecarLocation::Backup),
        _ => Err(AppError::conflict(
            "The command database WAL/SHM does not match the migration log; the recovery data was kept",
        )),
    }
}

fn move_original_sidecar(
    root_path: &Path,
    backup_path: &Path,
    expected_hash: Option<&str>,
) -> AppResult<()> {
    match inspect_sidecar(root_path, backup_path, expected_hash)? {
        SidecarLocation::Backup | SidecarLocation::Absent => Ok(()),
        SidecarLocation::Root => {
            match commit_staged_file(root_path, backup_path, CommitMode::MoveNoReplace) {
                Ok(()) => Ok(()),
                Err(AtomicCommitError::NotCommitted(error)) => {
                    match inspect_sidecar(root_path, backup_path, expected_hash) {
                        Ok(SidecarLocation::Backup) => Ok(()),
                        _ => Err(AppError::infrastructure_with_source(
                            "The command database sidecar backup did not finish",
                            error,
                        )),
                    }
                }
                Err(AtomicCommitError::CommitUnknown(error)) => {
                    match inspect_sidecar(root_path, backup_path, expected_hash) {
                        Ok(SidecarLocation::Backup) => Ok(()),
                        _ => Err(AppError::outcome_unknown_with_source(
                            "The result of the command database sidecar backup is unknown; the recovery data was kept",
                            error,
                        )),
                    }
                }
            }
        }
    }
}

fn commit_file(source: &Path, destination: &Path, mode: CommitMode) -> AppResult<()> {
    match commit_staged_file(source, destination, mode) {
        Ok(()) => Ok(()),
        Err(AtomicCommitError::NotCommitted(error)) => Err(AppError::infrastructure_with_source(
            "Publishing the atomic pending command database failed",
            error,
        )),
        Err(AtomicCommitError::CommitUnknown(error)) => Err(AppError::outcome_unknown_with_source(
            "The result of publishing the atomic pending command database is unknown; the recovery data was kept",
            error,
        )),
    }
}

fn source_fingerprint(root: &Path) -> AppResult<Option<SourceFingerprint>> {
    if !validate_data_directory(root, false)? {
        return Ok(None);
    }
    let database = root.join(DATABASE_RELATIVE_PATH);
    let metadata = match fs::symlink_metadata(&database) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error("Reading the command database state failed")(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Ok(None);
    }
    let Some(database_sha256) = optional_regular_file_hash(&database)? else {
        return Ok(None);
    };
    Ok(Some(SourceFingerprint {
        database_sha256,
        wal_sha256: optional_sidecar_hash(&sidecar_path(&database, "-wal"))?,
    }))
}

fn optional_sidecar_hash(path: &Path) -> AppResult<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => Ok(None),
        _ => optional_regular_file_hash(path),
    }
}

fn validate_operation_directory(root: &Path, operation_dir: &Path) -> AppResult<()> {
    let operation_name = operation_dir
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| AppError::invalid("The SQLite migration operation directory is invalid"))?;
    let parsed = uuid::Uuid::parse_str(operation_name)
        .map_err(|_| AppError::invalid("The SQLite migration operation directory is invalid"))?;
    if parsed.hyphenated().to_string() != operation_name
        || operation_dir.parent().and_then(Path::file_name)
            != Some(std::ffi::OsStr::new(".kerminal-migration"))
        || operation_dir.parent().and_then(Path::parent) != Some(root)
    {
        return Err(AppError::invalid("The SQLite migration operation directory is invalid"));
    }
    ensure_existing_directory(root)?;
    ensure_existing_directory(&root.join(".kerminal-migration"))?;
    ensure_existing_directory(operation_dir)
}

fn ensure_private_layout(operation_dir: &Path) -> AppResult<()> {
    let sqlite_directory = operation_dir.join(SQLITE_PRIVATE_DIRECTORY);
    ensure_directory(&sqlite_directory)?;
    ensure_directory(&sqlite_directory.join(BEFORE_DIRECTORY))?;
    ensure_directory(
        &sqlite_directory
            .join(BEFORE_DIRECTORY)
            .join(RAW_SIDECARS_DIRECTORY),
    )?;
    ensure_directory(&sqlite_directory.join(STAGED_DIRECTORY))
}

fn validate_private_layout(operation_dir: &Path) -> AppResult<()> {
    let sqlite_directory = operation_dir.join(SQLITE_PRIVATE_DIRECTORY);
    ensure_existing_directory(&sqlite_directory)?;
    ensure_existing_directory(&sqlite_directory.join(BEFORE_DIRECTORY))?;
    ensure_existing_directory(
        &sqlite_directory
            .join(BEFORE_DIRECTORY)
            .join(RAW_SIDECARS_DIRECTORY),
    )?;
    ensure_existing_directory(&sqlite_directory.join(STAGED_DIRECTORY))
}

fn validate_data_directory(root: &Path, required: bool) -> AppResult<bool> {
    ensure_existing_directory(root)?;
    let data_directory = root.join("data");
    match fs::symlink_metadata(&data_directory) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => Ok(true),
        Ok(_) => Err(AppError::conflict("The command database directory is not a safe directory; everything was left untouched")),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !required => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(AppError::conflict("The command database directory is missing; the migration recovery was blocked"))
        }
        Err(error) => Err(io_error("Checking the command database directory failed")(error)),
    }
}

fn ensure_directory(path: &Path) -> AppResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => Ok(()),
        Ok(_) => Err(AppError::conflict("The SQLite migration directory is not a safe directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(io_error("Creating the private SQLite migration directory failed"))
        }
        Err(error) => Err(io_error("Checking the private SQLite migration directory failed")(error)),
    }
}

fn ensure_existing_directory(path: &Path) -> AppResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => Ok(()),
        Ok(_) => Err(AppError::conflict("The SQLite migration directory is not a safe directory")),
        Err(error) => Err(io_error("The SQLite migration directory is unavailable")(error)),
    }
}

fn private_database_paths(operation_dir: &Path) -> (PathBuf, PathBuf) {
    let sqlite_directory = operation_dir.join(SQLITE_PRIVATE_DIRECTORY);
    (
        sqlite_directory
            .join(BEFORE_DIRECTORY)
            .join(DATABASE_FILE_NAME),
        sqlite_directory
            .join(STAGED_DIRECTORY)
            .join(DATABASE_FILE_NAME),
    )
}

fn private_sidecar_paths(operation_dir: &Path) -> (PathBuf, PathBuf) {
    let raw_sidecars = operation_dir
        .join(SQLITE_PRIVATE_DIRECTORY)
        .join(BEFORE_DIRECTORY)
        .join(RAW_SIDECARS_DIRECTORY);
    (
        sidecar_path(&raw_sidecars.join(DATABASE_FILE_NAME), "-wal"),
        sidecar_path(&raw_sidecars.join(DATABASE_FILE_NAME), "-shm"),
    )
}

fn pending_database_path(root: &Path, operation_dir: &Path) -> AppResult<PathBuf> {
    let operation_name = operation_dir
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| AppError::invalid("The SQLite migration operation directory is invalid"))?;
    Ok(root.join("data").join(format!(
        ".command.sqlite-migration-{operation_name}.pending"
    )))
}

fn sidecar_path(database: &Path, suffix: &str) -> PathBuf {
    let mut path = database.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

fn ensure_absent(path: &Path) -> AppResult<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_error("Checking the SQLite migration file failed")(error)),
        Ok(_) => Err(AppError::conflict("A private SQLite migration file already exists; it was left untouched")),
    }
}

fn optional_regular_file_hash(path: &Path) -> AppResult<Option<String>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io_error("Reading the SQLite migration file failed")(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(AppError::conflict(
            "The SQLite migration path is not a regular file; it was left untouched",
        ));
    }
    hash_file(path).map(Some)
}

fn hash_required_regular_file(path: &Path) -> AppResult<String> {
    optional_regular_file_hash(path)?
        .ok_or_else(|| AppError::conflict("A file needed for the SQLite migration is missing; everything was left untouched"))
}

fn hash_file(path: &Path) -> AppResult<String> {
    let mut file = File::open(path).map_err(io_error("Reading the SQLite migration file failed"))?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file
            .read(&mut buffer)
            .map_err(io_error("Reading the SQLite migration file failed"))?;
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    Ok(crate::encode_lower_hex(&digest.finalize()))
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn io_error(context: &'static str) -> impl FnOnce(io::Error) -> AppError {
    move |error| AppError::infrastructure_with_source(context, error)
}

fn sqlite_error(context: &'static str) -> impl FnOnce(rusqlite::Error) -> AppError {
    move |error| AppError::infrastructure_with_source(context, error)
}

fn cleanup_private_database(database: &Path) -> AppResult<()> {
    let mut first_error = None;
    for path in [
        database.to_path_buf(),
        sidecar_path(database, "-wal"),
        sidecar_path(database, "-shm"),
    ] {
        if let Err(error) = fs::remove_file(&path)
            && error.kind() != io::ErrorKind::NotFound
            && first_error.is_none()
        {
            first_error = Some(error);
        }
    }
    match first_error {
        Some(error) => Err(io_error("Cleaning up the private SQLite migration copy failed")(error)),
        None => Ok(()),
    }
}

fn cleanup_private_database_best_effort(database: &Path) {
    if let Err(error) = cleanup_private_database(database) {
        tracing::warn!(
            event = "sqlite_migration_private_cleanup_failed",
            error_code = error.public_code().as_str(),
        );
    }
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_sqlite_unit.rs"]
mod tests;
