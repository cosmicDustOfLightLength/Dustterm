//! Migration journal: format, allowed paths and atomic writes.

use std::{
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};

use dustterm_application::{
    AppError, AppResult,
    data_migration::{
        DataMigrationBlocker, DataMigrationIssue, DataMigrationSubsystem, RecoveryAction,
        RecoveryImpact,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::storage::{AtomicCommitError, CommitMode, commit_staged_file};

use super::{FileEdit, marker, recovery::QuarantineItemPlan, sqlite};

pub(super) const MIGRATION_DIRECTORY: &str = ".kerminal-migration";
const ACTIVE_JOURNAL: &str = "active.json";
const COMMITTED_RECEIPT: &str = "committed.json";
const JOURNAL_SCHEMA: u32 = 1;
const MAX_JOURNAL_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct MigrationJournal {
    pub schema_version: u32,
    pub operation_id: String,
    pub state: JournalState,
    pub files: Vec<FileJournalEntry>,
    pub sqlite: Option<sqlite::SqliteJournalEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum JournalState {
    Prepared,
    Committing,
    Committed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FileJournalEntry {
    pub relative_path: String,
    pub before_sha256: Option<String>,
    pub after_sha256: String,
}

#[derive(Default)]
pub(super) struct JournalScan {
    pub blockers: Vec<DataMigrationBlocker>,
    pub recovery_pending: bool,
    pub committed: bool,
    pub target_migration_contract: Option<u32>,
    pub archived_operation_ids: Vec<String>,
    pub quarantine_plans: Vec<QuarantineItemPlan>,
    pub issues: Vec<DataMigrationIssue>,
}

impl JournalScan {
    pub(super) fn has_root_protected(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.impact == RecoveryImpact::RootProtected)
    }
}

pub(super) fn inspect_journals(root: &Path) -> AppResult<JournalScan> {
    inspect_journals_inner(root, false)
}

pub(super) fn inspect_active_journals(root: &Path) -> AppResult<JournalScan> {
    inspect_journals_inner(root, true)
}

fn inspect_journals_inner(root: &Path, current_only: bool) -> AppResult<JournalScan> {
    let migration_root = root.join(MIGRATION_DIRECTORY);
    let metadata = match fs::symlink_metadata(&migration_root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(JournalScan::default());
        }
        Err(_) => {
            let mut scan = JournalScan::default();
            protect_active_transaction(&mut scan, "The migration recovery directory cannot be read; an active transaction cannot be ruled out");
            return Ok(scan);
        }
    };
    let mut scan = JournalScan::default();
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        protect_active_transaction(&mut scan, "The migration control directory is not a regular directory; an active transaction cannot be ruled out");
        return Ok(scan);
    }

    let mut items = Vec::new();
    let read_dir = match fs::read_dir(&migration_root) {
        Ok(read_dir) => read_dir,
        Err(_) => {
            protect_active_transaction(&mut scan, "The migration control directory cannot be read; an active transaction cannot be ruled out");
            return Ok(scan);
        }
    };
    for item in read_dir {
        let item = match item {
            Ok(item) => item,
            Err(_) => {
                protect_active_transaction(&mut scan, "A migration control directory entry cannot be read; everything was left untouched");
                return Ok(scan);
            }
        };
        let name = item.file_name().to_string_lossy().into_owned();
        let file_type = match item.file_type() {
            Ok(file_type) => file_type,
            Err(_) => {
                protect_active_transaction(&mut scan, "The migration journal type cannot be confirmed; everything was left untouched");
                return Ok(scan);
            }
        };
        items.push((name, item.path(), file_type));
    }
    items.sort_by(|left, right| left.0.cmp(&right.0));

    let mut active_op_id = None;
    let mut protected = false;
    for (name, _path, file_type) in &items {
        if name != ACTIVE_JOURNAL {
            continue;
        }
        if file_type.is_symlink() || !file_type.is_file() {
            protect_active_transaction(&mut scan, "The active journal is not a regular file; the result cannot be confirmed");
            protected = true;
            continue;
        }
        match read_active_journal(root) {
            Ok(Some(journal)) => {
                if require_operation_directory(root, &journal.operation_id).is_err() {
                    protect_active_transaction(
                        &mut scan,
                        "The operation directory of the active journal is missing or unsafe; the recovery evidence is incomplete",
                    );
                    protected = true;
                    continue;
                }
                let target = target_migration_contract(root, &journal);
                if target.is_none()
                    || current_only
                        && journal.state != JournalState::Committed
                        && target != Some(marker::CURRENT_MIGRATION_CONTRACT)
                {
                    protect_active_transaction(
                        &mut scan,
                        "The target contract of the active journal cannot be confirmed or does not match the current root",
                    );
                    protected = true;
                    continue;
                }
                scan.recovery_pending = journal.state != JournalState::Committed;
                scan.committed = journal.state == JournalState::Committed;
                scan.target_migration_contract = target;
                active_op_id = Some(journal.operation_id.clone());
            }
            Ok(None) => {}
            Err(_) => {
                protect_active_transaction(&mut scan, "The active journal cannot be parsed safely; the result is unknown");
                protected = true;
            }
        }
    }

    for (name, path, file_type) in &items {
        if name == ACTIVE_JOURNAL {
            continue;
        }
        if name.starts_with(".active-") && name.ends_with(".tmp") {
            scan.quarantine_plans.push(journal_plan(
                format!("{MIGRATION_DIRECTORY}/{name}"),
                "corrupt_migration_journal",
                Some("An unpublished migration staging file".to_owned()),
            ));
            continue;
        }
        let relative = format!("{MIGRATION_DIRECTORY}/{name}");
        if file_type.is_dir() && !file_type.is_symlink() && Uuid::parse_str(name).is_ok() {
            if active_op_id.as_deref() == Some(name.as_str()) {
                continue;
            }
            let receipt = path.join(COMMITTED_RECEIPT);
            let historical_archive = matches!(
                fs::symlink_metadata(&receipt),
                Ok(meta) if !meta.file_type().is_symlink() && meta.is_file()
            );
            if historical_archive {
                scan.archived_operation_ids.push(name.clone());
            } else {
                scan.quarantine_plans.push(journal_plan(
                    relative,
                    "orphaned_migration_data",
                    Some("Migration material not referenced by the active journal".to_owned()),
                ));
            }
        } else {
            scan.quarantine_plans.push(journal_plan(
                relative,
                "orphaned_migration_data",
                Some("Unknown entry in the migration directory".to_owned()),
            ));
        }
    }
    if protected || scan.recovery_pending {
        scan.quarantine_plans.clear();
        scan.recovery_pending = true;
    }
    Ok(scan)
}

fn protect_active_transaction(scan: &mut JournalScan, detail: &'static str) {
    scan.recovery_pending = true;
    scan.quarantine_plans.clear();
    if scan.has_root_protected() {
        return;
    }
    scan.issues.push(DataMigrationIssue {
        code: "active_migration_transaction_protected".to_owned(),
        subsystem: DataMigrationSubsystem::MigrationJournal,
        impact: RecoveryImpact::RootProtected,
        relative_path: Some(format!("{MIGRATION_DIRECTORY}/{ACTIVE_JOURNAL}")),
        auto_recoverable: false,
        detail: Some(detail.to_owned()),
        suggested_actions: vec![
            RecoveryAction::OpenIsolatedWorkspace,
            RecoveryAction::BackupAndInitialize,
            RecoveryAction::OpenDataDirectory,
            RecoveryAction::CopyDiagnostics,
            RecoveryAction::Exit,
        ],
    });
}

fn target_migration_contract(root: &Path, journal: &MigrationJournal) -> Option<u32> {
    let entry = journal.files.last()?;
    if entry.after_sha256 == sha256(&marker::current_marker_bytes()) {
        return Some(marker::CURRENT_MIGRATION_CONTRACT);
    }
    if entry.after_sha256 == sha256(&marker::earliest_marker_bytes()) {
        return Some(marker::EARLIEST_MIGRATION_CONTRACT);
    }
    if entry.after_sha256 == sha256(&marker::previous_marker_bytes()) {
        return Some(marker::PREVIOUS_MIGRATION_CONTRACT);
    }
    if entry.after_sha256 == sha256(&marker::file_tabs_marker_bytes()) {
        return Some(marker::FILE_TABS_MIGRATION_CONTRACT);
    }
    if entry.after_sha256 == sha256(&marker::legacy_git_sync_marker_bytes()) {
        return Some(marker::LEGACY_GIT_SYNC_MIGRATION_CONTRACT);
    }
    if entry.before_sha256.as_deref() != Some(entry.after_sha256.as_str()) {
        return None;
    }
    let path = root.join(marker::MARKER_FILE_NAME);
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    let bytes = fs::read(root.join(marker::MARKER_FILE_NAME)).ok()?;
    if sha256(&bytes) != entry.after_sha256 {
        return None;
    }
    match marker::classify_marker_bytes(&bytes).ok()? {
        marker::MarkerRead::Current => Some(marker::CURRENT_MIGRATION_CONTRACT),
        marker::MarkerRead::PreviousSupported(contract) => Some(contract),
        marker::MarkerRead::Missing | marker::MarkerRead::Blocked(_) => None,
    }
}

fn journal_plan(
    relative_path: String,
    reason_code: &str,
    detail: Option<String>,
) -> QuarantineItemPlan {
    QuarantineItemPlan {
        subsystem: DataMigrationSubsystem::MigrationJournal,
        relative_path: PathBuf::from(relative_path),
        reason_code: reason_code.to_owned(),
        impact: RecoveryImpact::Notice,
        detail,
        remove_after_backup: true,
    }
}

pub(super) fn archive_committed_journal(root: &Path, journal: &MigrationJournal) -> AppResult<()> {
    if journal.state != JournalState::Committed || !validate_journal(journal) {
        return Err(AppError::conflict("Only a finished migration journal can be archived"));
    }
    if let Some(receipt) = read_committed_receipt(root, &journal.operation_id)? {
        return if same_journal(&receipt, journal) {
            Ok(())
        } else {
            Err(AppError::conflict("The migration completion receipt conflicts with the active content"))
        };
    }
    let directory = require_operation_directory(root, &journal.operation_id)?;
    let target = directory.join(COMMITTED_RECEIPT);
    let stage = directory.join(format!(".committed-{}.tmp", Uuid::new_v4().simple()));
    let bytes = serde_json::to_vec(journal)
        .map_err(|_| AppError::infrastructure("Encoding the migration completion receipt failed"))?;
    if let Err(error) = write_new_file(root, &stage, &bytes) {
        remove_owned_stage(&stage);
        return Err(error);
    }
    match commit_staged_file(&stage, &target, CommitMode::CreateNew) {
        Ok(()) => {}
        Err(AtomicCommitError::CommitUnknown(source)) => {
            if !matches!(
                read_committed_receipt(root, &journal.operation_id),
                Ok(Some(ref actual)) if same_journal(actual, journal)
            ) {
                return Err(AppError::outcome_unknown_with_source(
                    "The result of publishing the migration completion receipt is unknown",
                    source,
                ));
            }
        }
        Err(AtomicCommitError::NotCommitted(source)) => {
            remove_owned_stage(&stage);
            return Err(io_error("Publishing the migration completion receipt failed", source));
        }
    }
    if !matches!(
        read_committed_receipt(root, &journal.operation_id),
        Ok(Some(ref actual)) if same_journal(actual, journal)
    ) {
        return Err(AppError::outcome_unknown("Reading back the published migration completion receipt failed"));
    }
    Ok(())
}

pub(super) fn replace_archived_journal(
    root: &Path,
    previous: &MigrationJournal,
    next: &MigrationJournal,
) -> AppResult<()> {
    if previous.state != JournalState::Committed
        || !matches!(read_active_journal(root), Ok(Some(ref active)) if same_journal(active, previous))
        || !matches!(
            read_committed_receipt(root, &previous.operation_id),
            Ok(Some(ref receipt)) if same_journal(receipt, previous)
        )
    {
        return Err(AppError::conflict("The active migration or its completion receipt changed"));
    }
    write_journal(root, next, false)
}

fn read_committed_receipt(root: &Path, operation_id: &str) -> AppResult<Option<MigrationJournal>> {
    let directory = require_operation_directory(root, operation_id)?;
    let path = directory.join(COMMITTED_RECEIPT);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io_error("Reading the migration completion receipt failed", source)),
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_JOURNAL_BYTES
    {
        return Err(AppError::conflict("The migration completion receipt is not a safe regular file"));
    }
    let bytes = fs::read(path).map_err(|source| io_error("Reading the migration completion receipt failed", source))?;
    let journal: MigrationJournal =
        serde_json::from_slice(&bytes).map_err(|_| AppError::conflict("The migration completion receipt is damaged"))?;
    if journal.operation_id != operation_id
        || journal.state != JournalState::Committed
        || !validate_journal(&journal)
    {
        return Err(AppError::conflict("The migration completion receipt does not match the operation directory"));
    }
    Ok(Some(journal))
}

pub(super) fn read_active_journal(root: &Path) -> AppResult<Option<MigrationJournal>> {
    let path = root.join(MIGRATION_DIRECTORY).join(ACTIVE_JOURNAL);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(io_error("Reading the migration journal failed", source)),
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_JOURNAL_BYTES
    {
        return Err(AppError::conflict("The migration journal path is not a safe regular file"));
    }
    let bytes = fs::read(path).map_err(|source| io_error("Reading the migration journal failed", source))?;
    let journal = match serde_json::from_slice::<MigrationJournal>(&bytes) {
        Ok(journal) if validate_journal(&journal) => journal,
        _ => return Err(AppError::conflict("The migration journal cannot be recovered safely")),
    };
    Ok(Some(journal))
}

pub(super) fn write_journal(
    root: &Path,
    journal: &MigrationJournal,
    create: bool,
) -> AppResult<()> {
    write_journal_with_commit(root, journal, create, commit_staged_file)
}

fn write_journal_with_commit(
    root: &Path,
    journal: &MigrationJournal,
    create: bool,
    commit: impl FnOnce(&Path, &Path, CommitMode) -> Result<(), AtomicCommitError>,
) -> AppResult<()> {
    if !validate_journal(journal) {
        return Err(AppError::conflict("The migration journal content does not match the current format"));
    }
    let directory = root.join(MIGRATION_DIRECTORY);
    ensure_directory(root, &directory)?;
    let target = directory.join(ACTIVE_JOURNAL);
    let stage = directory.join(format!(".active-{}.tmp", Uuid::new_v4().simple()));
    let bytes = serde_json::to_vec(journal)
        .map_err(|_| AppError::infrastructure("Encoding the migration journal failed"))?;
    if let Err(error) = write_new_file(root, &stage, &bytes) {
        remove_owned_stage(&stage);
        return Err(error);
    }
    let mode = if create {
        CommitMode::CreateNew
    } else {
        CommitMode::ReplaceExisting
    };
    match commit(&stage, &target, mode) {
        Ok(()) => Ok(()),
        Err(AtomicCommitError::CommitUnknown(source)) => {
            let committed = matches!(
                read_active_journal(root),
                Ok(Some(actual)) if same_journal(&actual, journal)
            );
            if committed {
                Ok(())
            } else {
                Err(AppError::outcome_unknown_with_source(
                    "The result of the migration journal commit is unknown",
                    source,
                ))
            }
        }
        Err(AtomicCommitError::NotCommitted(source)) => {
            remove_owned_stage(&stage);
            Err(AppError::infrastructure_with_source(
                "Committing the migration journal failed",
                source,
            ))
        }
    }
}

pub(super) fn operation_directory(root: &Path, operation_id: &str) -> PathBuf {
    root.join(MIGRATION_DIRECTORY).join(operation_id)
}

pub(super) fn require_operation_directory(root: &Path, operation_id: &str) -> AppResult<PathBuf> {
    let parsed =
        Uuid::parse_str(operation_id).map_err(|_| AppError::conflict("The migration operation directory ID is invalid"))?;
    if parsed.hyphenated().to_string() != operation_id {
        return Err(AppError::conflict("The migration operation directory ID format is invalid"));
    }
    let path = operation_directory(root, operation_id);
    let migration_root = root.join(MIGRATION_DIRECTORY);
    for directory in [root, migration_root.as_path(), path.as_path()] {
        let metadata = match fs::symlink_metadata(directory) {
            Ok(metadata) => metadata,
            Err(source) if source.kind() == io::ErrorKind::NotFound => {
                return Err(AppError::conflict("The migration recovery directory or its parent is missing"));
            }
            Err(source) => return Err(io_error("Checking the migration operation directory failed", source)),
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(AppError::conflict("The migration operation directory is missing or contains a link"));
        }
    }
    Ok(path)
}

pub(super) fn validate_journal(journal: &MigrationJournal) -> bool {
    let operation_id = Uuid::parse_str(&journal.operation_id);
    if journal.schema_version != JOURNAL_SCHEMA
        || operation_id.is_err()
        || operation_id.is_ok_and(|id| id.hyphenated().to_string() != journal.operation_id)
        || journal.files.is_empty()
        || journal.files.len() > 4096
    {
        return false;
    }
    let mut seen = std::collections::BTreeSet::new();
    for entry in &journal.files {
        if !is_managed_path(&entry.relative_path)
            || !seen.insert(entry.relative_path.as_str())
            || !valid_hash(&entry.after_sha256)
            || (entry.relative_path == "data/port-forwards/sessions.json"
                && entry.before_sha256.as_deref() != Some(entry.after_sha256.as_str()))
            || entry
                .before_sha256
                .as_deref()
                .is_some_and(|hash| !valid_hash(hash))
        {
            return false;
        }
    }
    if let Some(key) = journal
        .files
        .iter()
        .find(|entry| entry.relative_path == "secrets/vault-key.toml")
        && (key.before_sha256.is_some()
            || !journal.files.iter().any(|entry| {
                entry.relative_path == "secrets/vault.toml" && entry.before_sha256.is_none()
            }))
    {
        return false;
    }
    let Some(marker_entry) = journal.files.last() else {
        return false;
    };
    let current_after = marker_entry.after_sha256 == sha256(&marker::current_marker_bytes());
    let legacy_git_sync_after =
        marker_entry.after_sha256 == sha256(&marker::legacy_git_sync_marker_bytes());
    let previous_after = marker_entry.after_sha256 == sha256(&marker::previous_marker_bytes());
    let file_tabs_after = marker_entry.after_sha256 == sha256(&marker::file_tabs_marker_bytes());
    let earliest_after = marker_entry.after_sha256 == sha256(&marker::earliest_marker_bytes());
    let same_value_sentinel =
        marker_entry.before_sha256.as_deref() == Some(marker_entry.after_sha256.as_str());
    if marker_entry.relative_path != marker::MARKER_FILE_NAME
        || !current_after
            && !legacy_git_sync_after
            && !previous_after
            && !earliest_after
            && !file_tabs_after
            && !same_value_sentinel
        || earliest_after && marker_entry.before_sha256.is_some()
    {
        return false;
    }
    if journal.files[..journal.files.len() - 1]
        .iter()
        .any(|entry| entry.relative_path == marker::MARKER_FILE_NAME)
    {
        return false;
    }
    journal
        .sqlite
        .as_ref()
        .is_none_or(|entry| sqlite::validate_journal(entry).is_ok())
}

pub(super) fn is_managed_path(path: &str) -> bool {
    if path.contains('\\')
        || path.starts_with('/')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return false;
    }
    if path == "settings.toml"
        || path == "hosts/groups.toml"
        || path == "secrets/vault.toml"
        || path == "secrets/vault-key.toml"
        || path == "dustterm-config.md"
        || path == "kerminal-config.md"
        || path == "window-state.json"
        || path == "workspace/session.json"
        || path == "data/port-forwards/definitions.json"
        || path == "data/port-forwards/sessions.json"
        || path == "sync/legacy-git-notice.json"
        || path == marker::MARKER_FILE_NAME
    {
        return true;
    }
    let parts = path.split('/').collect::<Vec<_>>();
    match parts.as_slice() {
        [directory, file]
            if matches!(*directory, "profiles" | "hosts" | "snippets" | "workflows") =>
        {
            file.ends_with(".toml") && *file != ".toml" && *file != "groups.toml"
        }
        // Receipts written by the original Kerminal may list its agent sessions; they stay readable.
        ["agents", "sessions", id, file] if !id.is_empty() => {
            matches!(*file, "session.toml" | "provider.toml")
        }
        ["agents", "sessions", id, "context", file] if !id.is_empty() => matches!(
            *file,
            "mcp-endpoint.json" | "target-binding.json" | "terminal-snapshot.json"
        ),
        _ => false,
    }
}

pub(super) fn file_entry(edit: &FileEdit) -> FileJournalEntry {
    FileJournalEntry {
        relative_path: edit.relative_path.to_string_lossy().replace('\\', "/"),
        before_sha256: edit.before.as_deref().map(sha256),
        after_sha256: sha256(&edit.after),
    }
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(super) fn write_new_file(root: &Path, path: &Path, bytes: &[u8]) -> AppResult<()> {
    ensure_parent_directories(root, path)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    crate::vault::profile_migration::private_creation_mode(&mut options);
    let mut file = options
        .open(path)
        .map_err(|source| io_error("Creating the migration file failed", source))?;
    crate::vault::profile_migration::secure_new_file(path)
        .map_err(|source| AppError::infrastructure_with_source("Protecting the migration file failed", source))?;
    file.write_all(bytes)
        .map_err(|source| io_error("Writing the migration file failed", source))?;
    file.sync_all()
        .map_err(|source| io_error("Syncing the migration file failed", source))
}

pub(super) fn ensure_directory(root: &Path, directory: &Path) -> AppResult<()> {
    let relative = directory
        .strip_prefix(root)
        .map_err(|_| AppError::conflict("The migration directory leaves the data root"))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(AppError::conflict("The migration directory path is invalid"));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => {}
            Ok(_) => return Err(AppError::conflict("The migration directory contains a link or a non-directory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|source| io_error("Creating the migration directory failed", source))?;
            }
            Err(source) => return Err(io_error("Checking the migration directory failed", source)),
        }
    }
    Ok(())
}

fn ensure_parent_directories(root: &Path, file: &Path) -> AppResult<()> {
    let parent = file
        .parent()
        .ok_or_else(|| AppError::invalid("A migration file has no parent directory"))?;
    let relative = parent
        .strip_prefix(root)
        .map_err(|_| AppError::conflict("A migration file leaves the data root"))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(AppError::conflict("The parent directory path of a migration file is invalid"));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => {}
            Ok(_) => return Err(AppError::conflict("The parent directory of a migration file contains a link or a non-directory")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|source| io_error("Creating the migration directory failed", source))?;
            }
            Err(source) => return Err(io_error("Checking the migration directory failed", source)),
        }
    }
    Ok(())
}

fn remove_owned_stage(stage: &Path) {
    match fs::symlink_metadata(stage) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => {
            let _ = fs::remove_file(stage);
        }
        _ => {}
    }
}

fn same_journal(left: &MigrationJournal, right: &MigrationJournal) -> bool {
    serde_json::to_vec(left).ok() == serde_json::to_vec(right).ok()
}

fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn io_error(context: &'static str, source: io::Error) -> AppError {
    AppError::infrastructure_with_source(context, source)
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_journal_unit.rs"]
mod tests;
