//! Moves data that cannot be migrated to `.dustterm-recovery/`. If a backup fails, the original is
//! never deleted or overwritten.

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

use chrono::{NaiveDateTime, Utc};
use dustterm_application::{
    AppError, AppResult,
    data_migration::{
        BackupAndInitializeReport, DataMigrationReadiness, DataMigrationRepository,
        DataMigrationSubsystem, IsolatedWorkspaceReport, RecoveredItem, RecoveryImpact,
        StartupRecoverySummary,
    },
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::storage::{
    AtomicCommitError, CommitMode, RootLease, StorageLockError, acquire_root_lease_exclusive,
    commit_staged_file, remove_file_with_parent_sync,
};

use super::{FileDataMigrationRepository, journal};

pub(super) const RECOVERY_DIRECTORY: &str = ".dustterm-recovery";
const RECOVERY_SCHEMA: u32 = 1;
const MAX_QUARANTINE_ENTRIES: usize = 100_000;
const MAX_QUARANTINE_DEPTH: usize = 64;
const COPY_BUFFER_BYTES: usize = 64 * 1024;
const STAGING_INTENT_PREFIX: &str = "staging-intent-";
const STAGING_INTENT_SUFFIX: &str = ".json";
const STAGING_PATH_PREFIX: &str = ".dustterm-quarantine-";
const STAGING_PATH_SUFFIX: &str = ".staging";
const PENDING_BACKUP_RECEIPT_FILE: &str = "previous-root-backup.json";
const MAX_RECOVERY_METADATA_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QuarantineItemPlan {
    pub subsystem: DataMigrationSubsystem,
    pub relative_path: PathBuf,
    pub reason_code: String,
    pub impact: RecoveryImpact,
    pub detail: Option<String>,
    pub remove_after_backup: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecoveryManifest {
    schema: u32,
    operation_id: String,
    created_at: String,
    entries: Vec<RecoveryManifestEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecoveryManifestEntry {
    subsystem: DataMigrationSubsystem,
    original_relative_path: String,
    backup_relative_path: String,
    reason_code: String,
    sha256: String,
    size_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecoveryReceiptRef<'a> {
    schema: u32,
    operation_id: &'a str,
    created_at: &'a str,
    recovery_directory: String,
    completed: bool,
    entries: &'a [RecoveryManifestEntry],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StagingIntent {
    operation_id: String,
    original_relative_path: String,
    staging_relative_path: String,
    backup_relative_path: String,
}

#[derive(Clone)]
struct ResolvedStagingIntent {
    intent_path: PathBuf,
    operation_dir: PathBuf,
    operation_id: String,
    original_relative: PathBuf,
    staging_relative: PathBuf,
    backup_relative: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PreviousRootBackupReceipt {
    backup_directory_name: String,
}

#[derive(Clone, Debug)]
struct VerifiedTarget {
    sha256: String,
    size_bytes: u64,
    entries: Vec<VerifiedEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct VerifiedEntry {
    relative_path: String,
    is_dir: bool,
    sha256: Option<String>,
}

pub(super) fn execute_quarantine(
    root: &Path,
    plans: &[QuarantineItemPlan],
) -> AppResult<StartupRecoverySummary> {
    if plans.is_empty() {
        return Ok(StartupRecoverySummary::default());
    }
    ensure_real_directory(root, "The isolated data root is not a safe directory")?;
    let now = Utc::now();
    let timestamp = now.format("%Y%m%dT%H%M%SZ").to_string();
    let created_at = now.to_rfc3339();
    let operation_id = Uuid::new_v4().to_string();
    let operation_dir_name = format!("{timestamp}-{operation_id}");
    let recovery_root = root.join(RECOVERY_DIRECTORY);
    let operation_dir = recovery_root.join(&operation_dir_name);
    ensure_private_directory_chain(root, &operation_dir)?;
    let originals_root = operation_dir.join("originals");
    ensure_private_directory_chain(root, &originals_root)?;
    let recovery_dir_relative_path = format!("{RECOVERY_DIRECTORY}/{operation_dir_name}");

    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    let mut recovered_items = Vec::new();
    let mut renamed_sources: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut staged_sources: Vec<(PathBuf, PathBuf, PathBuf)> = Vec::new();
    let mut pending_removals: Vec<(PathBuf, VerifiedTarget)> = Vec::new();

    let operation_result = (|| -> AppResult<()> {
        for plan in plans {
            let normalized = normalize_plan_relative(&plan.relative_path)?;
            if !seen.insert(normalized.clone()) {
                continue;
            }
            let Some(source) = checked_plan_source(root, &normalized)? else {
                continue;
            };
            let metadata = fs::symlink_metadata(&source).map_err(|source| {
                AppError::infrastructure_with_source("Checking the entry to isolate failed", source)
            })?;
            if metadata.file_type().is_symlink() {
                return Err(AppError::conflict("The entry to isolate cannot be a symbolic link"));
            }
            let dest = originals_root.join(&normalized);
            if let Some(parent) = dest.parent() {
                ensure_private_directory_chain(root, parent)?;
            }
            let original_relative_path = normalized
                .iter()
                .map(|part| part.to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let backup_relative_path = format!(
                "{RECOVERY_DIRECTORY}/{operation_dir_name}/originals/{original_relative_path}"
            );
            let verified = if plan.remove_after_backup {
                match fs::rename(&source, &dest) {
                    Ok(()) => {
                        renamed_sources.push((source.clone(), dest.clone()));
                        hash_target_at_path(&dest)?
                    }
                    Err(error) if is_cross_device_error(&error) => {
                        let staging = prepare_staging_path(&source)?;
                        let intent = StagingIntent {
                            operation_id: operation_id.clone(),
                            original_relative_path: original_relative_path.clone(),
                            staging_relative_path: portable_relative_path(root, &staging)?,
                            backup_relative_path: backup_relative_path.clone(),
                        };
                        let intent_name = format!(
                            "{STAGING_INTENT_PREFIX}{}{STAGING_INTENT_SUFFIX}",
                            Uuid::new_v4().simple()
                        );
                        write_recovery_json(root, &operation_dir, &intent_name, &intent)?;
                        let intent_path = operation_dir.join(&intent_name);
                        staged_sources.push((staging.clone(), source.clone(), intent_path));
                        stage_source_at_path(&source, &staging)?;
                        let verified = copy_target_with_inventory(&staging, &dest)?;
                        pending_removals.push((staging, verified.clone()));
                        verified
                    }
                    Err(error) => {
                        return Err(AppError::infrastructure_with_source(
                            "Moving the entry to isolate failed",
                            error,
                        ));
                    }
                }
            } else {
                copy_target_with_inventory(&source, &dest)?
            };
            let reason_code = normalized_reason_code(&plan.reason_code);
            entries.push(RecoveryManifestEntry {
                subsystem: plan.subsystem,
                original_relative_path: original_relative_path.clone(),
                backup_relative_path: backup_relative_path.clone(),
                reason_code: reason_code.clone(),
                sha256: verified.sha256,
                size_bytes: verified.size_bytes,
            });
            recovered_items.push(RecoveredItem {
                subsystem: plan.subsystem,
                original_relative_path,
                backup_relative_path,
                reason_code,
                impact: plan.impact,
            });
        }

        let manifest = RecoveryManifest {
            schema: RECOVERY_SCHEMA,
            operation_id: operation_id.clone(),
            created_at: created_at.clone(),
            entries: entries.clone(),
        };
        write_recovery_json(root, &operation_dir, "manifest.json", &manifest)?;
        for (staging, expected) in &pending_removals {
            remove_original_verified(staging, expected)?;
        }
        let receipt = RecoveryReceiptRef {
            schema: RECOVERY_SCHEMA,
            operation_id: &operation_id,
            created_at: &created_at,
            recovery_directory: recovery_dir_relative_path.clone(),
            completed: true,
            entries: &entries,
        };
        write_recovery_json(root, &operation_dir, "receipt.json", &receipt)?;
        for (_, _, intent_path) in &staged_sources {
            remove_recovery_metadata_file(intent_path)?;
        }
        Ok(())
    })();

    if let Err(error) = operation_result {
        if !operation_dir.join("manifest.json").exists() {
            rollback_renamed_sources(&mut renamed_sources);
            rollback_staged_sources(&mut staged_sources);
        }
        return Err(error);
    }

    Ok(StartupRecoverySummary {
        recovery_dir_relative_path: Some(recovery_dir_relative_path),
        items: recovered_items,
        isolated_workspace: false,
        previous_root_backup_name: None,
    })
}

pub(super) fn validate_staging_intents(root: &Path) -> AppResult<()> {
    for intent_path in staging_intent_paths(root)? {
        read_staging_intent(root, &intent_path)?;
    }
    Ok(())
}

pub(super) fn has_staging_intents(root: &Path) -> AppResult<bool> {
    Ok(!staging_intent_paths(root)?.is_empty())
}

#[derive(Default)]
struct StagingIntentScan {
    paths: Vec<PathBuf>,
    degraded: Option<AppError>,
    active_evidence: bool,
}

impl StagingIntentScan {
    fn record(&mut self, error: AppError, active_evidence: bool) {
        self.active_evidence |= active_evidence;
        if self.degraded.is_none() {
            self.degraded = Some(error);
        }
    }
}

fn staging_intent_paths(root: &Path) -> AppResult<Vec<PathBuf>> {
    let recovery_root = root.join(RECOVERY_DIRECTORY);
    let mut scan = StagingIntentScan::default();
    match fs::symlink_metadata(&recovery_root) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            scan.record(
                AppError::conflict("The recovery directory is not a regular directory"),
                active_migration_transaction(root),
            );
            return finish_staging_intent_scan(root, scan);
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            scan.record(
                AppError::infrastructure_with_source("Checking the recovery directory failed", source),
                active_migration_transaction(root),
            );
            return finish_staging_intent_scan(root, scan);
        }
    }
    collect_staging_intent_paths(&recovery_root, 0, &mut scan);
    finish_staging_intent_scan(root, scan)
}

fn finish_staging_intent_scan(root: &Path, scan: StagingIntentScan) -> AppResult<Vec<PathBuf>> {
    let StagingIntentScan {
        mut paths,
        degraded,
        active_evidence,
    } = scan;
    paths.sort();
    if let Some(error) = degraded {
        if active_evidence || !paths.is_empty() || active_migration_transaction(root) {
            return Err(error);
        }
        tracing::warn!(
            error_code = error.public_code().as_str(),
            message = error.public_message(),
            "Part of the recovery history directory is damaged; it was skipped and does not block startup"
        );
    }
    Ok(paths)
}

fn active_migration_transaction(root: &Path) -> bool {
    match journal::read_active_journal(root) {
        Ok(Some(journal)) => journal.state != journal::JournalState::Committed,
        Ok(None) => false,
        Err(_) => true,
    }
}

fn collect_staging_intent_paths(directory: &Path, depth: usize, scan: &mut StagingIntentScan) {
    if depth >= 3 {
        return;
    }
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(source) => {
            scan.record(
                AppError::infrastructure_with_source("Reading the recovery directory failed", source),
                false,
            );
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(source) => {
                scan.record(
                    AppError::infrastructure_with_source("Reading the recovery directory failed", source),
                    false,
                );
                continue;
            }
        };
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(source) => {
                scan.record(
                    AppError::infrastructure_with_source("Checking the recovery directory entry failed", source),
                    false,
                );
                continue;
            }
        };
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        let intent_name = name_text.starts_with(STAGING_INTENT_PREFIX)
            && name_text.ends_with(STAGING_INTENT_SUFFIX);
        if metadata.file_type().is_symlink() {
            scan.record(AppError::conflict("The recovery directory contains a link"), intent_name);
            continue;
        }
        if metadata.is_dir() {
            if name_text == "originals" {
                continue;
            }
            collect_staging_intent_paths(&path, depth + 1, scan);
        } else if metadata.is_file() && intent_name {
            scan.active_evidence = true;
            scan.paths.push(path);
        }
    }
}

fn read_staging_intent(root: &Path, path: &Path) -> AppResult<ResolvedStagingIntent> {
    let intent: StagingIntent = read_recovery_json(path)?;
    let original_relative = normalize_plan_relative(Path::new(&intent.original_relative_path))?;
    let staging_relative = normalize_plan_relative(Path::new(&intent.staging_relative_path))?;
    let backup_relative = normalize_plan_relative(Path::new(&intent.backup_relative_path))?;
    let operation_dir = path
        .parent()
        .ok_or_else(|| AppError::conflict("The staging intent has no operation directory"))?
        .to_path_buf();
    let operation_relative = operation_dir
        .strip_prefix(root)
        .map_err(|_| AppError::conflict("The staging intent leaves the data root"))?;

    let mut operation_components = operation_relative.components();
    let valid_recovery_parent = matches!(
        operation_components.next(),
        Some(Component::Normal(part)) if part.to_string_lossy() == RECOVERY_DIRECTORY
    );
    let operation_dir_name = match operation_components.next() {
        Some(Component::Normal(name)) => name
            .to_str()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| AppError::conflict("The staging operation directory name is invalid"))?,
        _ => return Err(AppError::conflict("The staging intent is not in the operation directory")),
    };
    if !valid_recovery_parent || operation_components.next().is_some() {
        return Err(AppError::conflict("The staging intent operation directory level is invalid"));
    }

    let parsed_operation_id = Uuid::parse_str(&intent.operation_id)
        .map_err(|_| AppError::conflict("The staging intent operationId is invalid"))?;
    if intent.operation_id != parsed_operation_id.to_string()
        && intent.operation_id != parsed_operation_id.simple().to_string()
    {
        return Err(AppError::conflict("The staging intent operationId format is invalid"));
    }
    let operation_suffix = format!("-{}", intent.operation_id);
    let timestamp = operation_dir_name
        .strip_suffix(&operation_suffix)
        .filter(|timestamp| timestamp.len() == 16)
        .ok_or_else(|| AppError::conflict("The staging operation directory does not match the operationId"))?;
    NaiveDateTime::parse_from_str(timestamp, "%Y%m%dT%H%M%SZ")
        .map_err(|_| AppError::conflict("The staging operation directory timestamp is invalid"))?;

    let staging_name = staging_relative
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| AppError::conflict("The staging file name is invalid"))?;
    if !valid_staging_file_name(staging_name) {
        return Err(AppError::conflict("The staging file name is not a controlled UUID path"));
    }

    let expected_backup = operation_relative
        .join("originals")
        .join(&original_relative);
    if backup_relative != expected_backup
        || is_recovery_relative(&original_relative)
        || is_recovery_relative(&staging_relative)
        || staging_relative == original_relative
        || original_relative.parent() != staging_relative.parent()
    {
        return Err(AppError::conflict("The staging intent path relation is invalid"));
    }
    Ok(ResolvedStagingIntent {
        intent_path: path.to_path_buf(),
        operation_dir,
        operation_id: intent.operation_id,
        original_relative,
        staging_relative,
        backup_relative,
    })
}

fn valid_staging_file_name(name: &str) -> bool {
    name.strip_prefix(STAGING_PATH_PREFIX)
        .or_else(|| name.strip_prefix(super::old_names::OLD_STAGING_PREFIX))
        .and_then(|rest| rest.strip_suffix(STAGING_PATH_SUFFIX))
        .is_some_and(|id| Uuid::parse_str(id).is_ok_and(|uuid| uuid.simple().to_string() == id))
}

fn is_recovery_relative(path: &Path) -> bool {
    path.components()
        .next()
        .is_some_and(|component| component.as_os_str().to_string_lossy() == RECOVERY_DIRECTORY)
}

pub(super) fn reconcile_staging_intents(root: &Path) -> AppResult<StartupRecoverySummary> {
    let mut groups: BTreeMap<PathBuf, Vec<ResolvedStagingIntent>> = BTreeMap::new();
    for intent_path in staging_intent_paths(root)? {
        let resolved = read_staging_intent(root, &intent_path)?;
        groups
            .entry(resolved.operation_dir.clone())
            .or_default()
            .push(resolved);
    }

    let mut summary = StartupRecoverySummary::default();
    for (operation_dir, intents) in groups {
        reconcile_staging_operation(root, &operation_dir, intents, &mut summary)?;
    }
    Ok(summary)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IntentBackupAction {
    UseExisting,
    CopyMissing,
    ReplaceMismatch,
    ResumeSubset,
}

struct IntentSnapshot {
    resolved: ResolvedStagingIntent,
    original: Option<PathBuf>,
    staging: Option<PathBuf>,
    backup: Option<PathBuf>,
    staged_verified: Option<VerifiedTarget>,
    backup_verified: Option<VerifiedTarget>,
}

struct PlannedIntentRecovery {
    resolved: ResolvedStagingIntent,
    staging: Option<PathBuf>,
    backup: PathBuf,
    verified: VerifiedTarget,
    action: IntentBackupAction,
}

fn reconcile_staging_operation(
    root: &Path,
    operation_dir: &Path,
    intents: Vec<ResolvedStagingIntent>,
    summary: &mut StartupRecoverySummary,
) -> AppResult<()> {
    let operation_id = intents
        .first()
        .map(|intent| intent.operation_id.clone())
        .ok_or_else(|| AppError::conflict("The staging operation has no intent"))?;
    let mut seen_originals = HashSet::new();
    let mut seen_staging = HashSet::new();
    let mut seen_backups = HashSet::new();
    for intent in &intents {
        if intent.operation_id != operation_id
            || intent.operation_dir != operation_dir
            || !seen_originals.insert(intent.original_relative.clone())
            || !seen_staging.insert(intent.staging_relative.clone())
            || !seen_backups.insert(intent.backup_relative.clone())
        {
            return Err(AppError::conflict("The staging operation contains duplicate or inconsistent intents"));
        }
    }

    let manifest_path = operation_dir.join("manifest.json");
    let existing_manifest = read_optional_recovery_json::<RecoveryManifest>(&manifest_path)?;
    if let Some(manifest) = existing_manifest.as_ref()
        && (manifest.schema != RECOVERY_SCHEMA || manifest.operation_id != operation_id)
    {
        return Err(AppError::conflict("The existing manifest does not match the staging operation"));
    }
    let receipt_path = operation_dir.join("receipt.json");
    let existing_receipt = read_optional_recovery_json::<serde_json::Value>(&receipt_path)?;
    if let Some(receipt) = existing_receipt.as_ref()
        && (receipt
            .get("completed")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
            || receipt
                .get("operationId")
                .and_then(serde_json::Value::as_str)
                != Some(operation_id.as_str())
            || existing_manifest.is_none())
    {
        return Err(AppError::conflict("The existing staging receipt state is invalid"));
    }

    let mut snapshots = Vec::with_capacity(intents.len());
    for resolved in intents {
        let original = checked_plan_source(root, &resolved.original_relative)?;
        let staging = checked_plan_source(root, &resolved.staging_relative)?;
        let backup = checked_plan_source(root, &resolved.backup_relative)?;
        let backup_verified = backup.as_deref().map(hash_target_at_path).transpose()?;
        if let (Some(manifest), Some(verified)) =
            (existing_manifest.as_ref(), backup_verified.as_ref())
        {
            validate_intent_manifest_entry(manifest, &resolved, verified)?;
        }
        let staged_verified = staging.as_deref().map(hash_target_at_path).transpose()?;
        snapshots.push(IntentSnapshot {
            resolved,
            original,
            staging,
            backup,
            staged_verified,
            backup_verified,
        });
    }

    let mut planned = Vec::new();
    let mut stale_intents = Vec::new();
    for snapshot in snapshots {
        let IntentSnapshot {
            resolved,
            original,
            staging,
            backup,
            staged_verified,
            backup_verified,
        } = snapshot;
        match (staging, backup) {
            (Some(staging_path), backup_path) => {
                let staged =
                    staged_verified.ok_or_else(|| AppError::outcome_unknown("The staging source digest is missing"))?;
                let (backup_path, verified, action) = match backup_path {
                    Some(backup_path) => {
                        let backup_verified = backup_verified
                            .ok_or_else(|| AppError::outcome_unknown("The staged backup digest is missing"))?;
                        if verified_targets_equal(&staged, &backup_verified) {
                            (
                                backup_path,
                                backup_verified,
                                IntentBackupAction::UseExisting,
                            )
                        } else if existing_manifest.is_some() {
                            verify_staging_directory_subset(&staged, &backup_verified)?;
                            (
                                backup_path,
                                backup_verified,
                                IntentBackupAction::ResumeSubset,
                            )
                        } else {
                            if existing_receipt.is_some() {
                                return Err(AppError::conflict(
                                    "The staging does not match the proven backup digest; everything was left untouched",
                                ));
                            }
                            (backup_path, staged, IntentBackupAction::ReplaceMismatch)
                        }
                    }
                    None => {
                        if existing_manifest.is_some() || existing_receipt.is_some() {
                            return Err(AppError::outcome_unknown(
                                "The staged backup of the published manifest is missing; the intent was kept",
                            ));
                        }
                        (
                            root.join(&resolved.backup_relative),
                            staged,
                            IntentBackupAction::CopyMissing,
                        )
                    }
                };
                planned.push(PlannedIntentRecovery {
                    resolved,
                    staging: Some(staging_path),
                    backup: backup_path,
                    verified,
                    action,
                });
            }
            (None, Some(backup_path)) => {
                let manifest = existing_manifest.as_ref().ok_or_else(|| {
                    AppError::outcome_unknown("The staged backup has no verifiable manifest; the intent was kept")
                })?;
                let verified =
                    backup_verified.ok_or_else(|| AppError::outcome_unknown("The staged backup digest is missing"))?;
                validate_intent_manifest_entry(manifest, &resolved, &verified)?;
                planned.push(PlannedIntentRecovery {
                    resolved,
                    staging: None,
                    backup: backup_path,
                    verified,
                    action: IntentBackupAction::UseExisting,
                });
            }
            (None, None)
                if original.is_some()
                    && existing_manifest
                        .as_ref()
                        .is_none_or(|manifest| !manifest_has_original(manifest, &resolved)) =>
            {
                stale_intents.push(resolved.intent_path);
            }
            _ => {
                return Err(AppError::outcome_unknown(
                    "The original location, staging and backup state of the staging intent cannot be proven",
                ));
            }
        }
    }

    if let Some(manifest) = existing_manifest.as_ref() {
        for item in &planned {
            validate_intent_manifest_entry(manifest, &item.resolved, &item.verified)?;
        }
    }

    for intent_path in stale_intents {
        remove_recovery_metadata_file(&intent_path)?;
    }
    if planned.is_empty() {
        return Ok(());
    }

    let mut completed = Vec::with_capacity(planned.len());
    for item in planned {
        let PlannedIntentRecovery {
            resolved,
            staging,
            backup,
            verified,
            action,
        } = item;
        match action {
            IntentBackupAction::UseExisting | IntentBackupAction::ResumeSubset => {}
            IntentBackupAction::CopyMissing | IntentBackupAction::ReplaceMismatch => {
                if action == IntentBackupAction::ReplaceMismatch {
                    remove_incomplete_backup(&backup)?;
                }
                if let Some(parent) = backup.parent() {
                    ensure_private_directory_chain(root, parent)?;
                }
                let staging_path = staging
                    .as_deref()
                    .ok_or_else(|| AppError::outcome_unknown("The staging source went missing while copying the backup"))?;
                copy_target_with_inventory(staging_path, &backup)?;
                let copied = hash_target_at_path(&backup)?;
                if !verified_targets_equal(&copied, &verified) {
                    return Err(AppError::conflict("The digest of the staged backup copied again does not match"));
                }
            }
        }
        if let Some(manifest) = existing_manifest.as_ref() {
            validate_intent_manifest_entry(manifest, &resolved, &verified)?;
        }
        completed.push(PlannedIntentRecovery {
            resolved,
            staging,
            backup,
            verified,
            action,
        });
    }

    let manifest = match existing_manifest {
        Some(manifest) => manifest,
        None => {
            let entries = completed
                .iter()
                .map(|item| intent_manifest_entry(&item.resolved, &item.verified))
                .collect();
            let manifest = RecoveryManifest {
                schema: RECOVERY_SCHEMA,
                operation_id: operation_id.clone(),
                created_at: Utc::now().to_rfc3339(),
                entries,
            };
            write_recovery_json(root, operation_dir, "manifest.json", &manifest)?;
            manifest
        }
    };

    for item in &completed {
        if let Some(staging) = item.staging.as_deref() {
            if item.action == IntentBackupAction::ResumeSubset {
                remove_staging_remnants_verified(staging, &item.backup, &item.verified)?;
            } else {
                remove_original_verified(staging, &item.verified)?;
            }
        }
    }
    write_intent_receipt(root, operation_dir, &manifest)?;
    for item in &completed {
        append_reconciled_summary(root, &item.resolved, &manifest, summary)?;
    }
    for item in &completed {
        remove_recovery_metadata_file(&item.resolved.intent_path)?;
    }
    Ok(())
}

fn intent_manifest_entry(
    resolved: &ResolvedStagingIntent,
    verified: &VerifiedTarget,
) -> RecoveryManifestEntry {
    RecoveryManifestEntry {
        subsystem: DataMigrationSubsystem::LegacyTransaction,
        original_relative_path: normalized_portable(&resolved.original_relative),
        backup_relative_path: normalized_portable(&resolved.backup_relative),
        reason_code: "interrupted_staging".to_owned(),
        sha256: verified.sha256.clone(),
        size_bytes: verified.size_bytes,
    }
}

fn manifest_has_original(manifest: &RecoveryManifest, resolved: &ResolvedStagingIntent) -> bool {
    let original = normalized_portable(&resolved.original_relative);
    manifest
        .entries
        .iter()
        .any(|entry| entry.original_relative_path == original)
}

fn validate_intent_manifest_entry(
    manifest: &RecoveryManifest,
    resolved: &ResolvedStagingIntent,
    verified: &VerifiedTarget,
) -> AppResult<()> {
    let expected = intent_manifest_entry(resolved, verified);
    let matching = manifest
        .entries
        .iter()
        .find(|candidate| {
            candidate.original_relative_path == expected.original_relative_path
                && candidate.backup_relative_path == expected.backup_relative_path
        })
        .ok_or_else(|| AppError::conflict("The existing manifest does not contain the current staging intent"))?;
    if matching.sha256 != expected.sha256 || matching.size_bytes != expected.size_bytes {
        return Err(AppError::conflict("The existing manifest digest does not match the backup"));
    }
    Ok(())
}

fn read_optional_recovery_json<T: DeserializeOwned>(path: &Path) -> AppResult<Option<T>> {
    match fs::symlink_metadata(path) {
        Ok(_) => read_recovery_json(path).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(AppError::infrastructure_with_source(
            "Checking the recovery metadata failed",
            source,
        )),
    }
}

fn remove_incomplete_backup(path: &Path) -> AppResult<()> {
    remove_tree_no_follow(path)
}

fn write_intent_receipt(
    root: &Path,
    operation_dir: &Path,
    manifest: &RecoveryManifest,
) -> AppResult<()> {
    let receipt_path = operation_dir.join("receipt.json");
    match fs::symlink_metadata(&receipt_path) {
        Ok(_) => {
            let receipt: serde_json::Value = read_recovery_json(&receipt_path)?;
            if receipt
                .get("completed")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
                && receipt
                    .get("operationId")
                    .and_then(serde_json::Value::as_str)
                    == Some(manifest.operation_id.as_str())
            {
                Ok(())
            } else {
                Err(AppError::conflict("The existing staging receipt is not finished or belongs to another operation"))
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let receipt = RecoveryReceiptRef {
                schema: RECOVERY_SCHEMA,
                operation_id: &manifest.operation_id,
                created_at: &manifest.created_at,
                recovery_directory: portable_relative_path(root, operation_dir)?,
                completed: true,
                entries: &manifest.entries,
            };
            write_recovery_json(root, operation_dir, "receipt.json", &receipt)
        }
        Err(source) => Err(AppError::infrastructure_with_source(
            "Checking the staging receipt failed",
            source,
        )),
    }
}

fn append_reconciled_summary(
    root: &Path,
    resolved: &ResolvedStagingIntent,
    manifest: &RecoveryManifest,
    summary: &mut StartupRecoverySummary,
) -> AppResult<()> {
    let entry = manifest
        .entries
        .iter()
        .find(|candidate| {
            candidate.original_relative_path == normalized_portable(&resolved.original_relative)
                && candidate.backup_relative_path == normalized_portable(&resolved.backup_relative)
        })
        .ok_or_else(|| AppError::conflict("The manifest lacks a finished staging item"))?;
    summary.items.push(RecoveredItem {
        subsystem: entry.subsystem,
        original_relative_path: entry.original_relative_path.clone(),
        backup_relative_path: entry.backup_relative_path.clone(),
        reason_code: entry.reason_code.clone(),
        impact: RecoveryImpact::Notice,
    });
    let operation_relative = resolved
        .operation_dir
        .strip_prefix(root)
        .map_err(|_| AppError::conflict("The staging operation directory leaves the data root"))?;
    let operation_path = normalized_portable(operation_relative);
    match summary.recovery_dir_relative_path.as_deref() {
        None => summary.recovery_dir_relative_path = Some(operation_path),
        Some(existing) if existing != operation_path => {
            summary.recovery_dir_relative_path = Some(RECOVERY_DIRECTORY.to_owned());
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn has_pending_backup_receipt(root: &Path) -> AppResult<bool> {
    Ok(read_pending_backup_receipt(root)?.is_some())
}

pub(super) fn read_pending_backup_receipt(root: &Path) -> AppResult<Option<String>> {
    let relative = Path::new(RECOVERY_DIRECTORY).join(PENDING_BACKUP_RECEIPT_FILE);
    let path = match checked_plan_source(root, &relative) {
        Ok(Some(path)) => path,
        Ok(None) => return Ok(None),
        Err(error) => {
            tracing::warn!(
                error_code = error.public_code().as_str(),
                "A backup history receipt path is not safe; it was ignored"
            );
            return Ok(None);
        }
    };
    let receipt = match read_recovery_json::<PreviousRootBackupReceipt>(&path) {
        Ok(receipt) => receipt,
        Err(error) => {
            tracing::warn!(
                error_code = error.public_code().as_str(),
                "A backup history receipt is damaged or cannot be read safely; it was ignored"
            );
            return Ok(None);
        }
    };
    if let Err(error) = validate_backup_directory_name(&receipt.backup_directory_name) {
        tracing::warn!(
            error_code = error.public_code().as_str(),
            "A backup history receipt directory name is invalid; it was ignored"
        );
        return Ok(None);
    }
    Ok(Some(receipt.backup_directory_name))
}

pub(super) fn write_pending_backup_receipt(
    root: &Path,
    backup_directory_name: &str,
) -> AppResult<()> {
    validate_backup_directory_name(backup_directory_name)?;
    let recovery_root = root.join(RECOVERY_DIRECTORY);
    ensure_private_directory_chain(root, &recovery_root)?;
    let receipt = PreviousRootBackupReceipt {
        backup_directory_name: backup_directory_name.to_owned(),
    };
    write_recovery_json(root, &recovery_root, PENDING_BACKUP_RECEIPT_FILE, &receipt)
}

pub(super) fn clear_pending_backup_receipt(root: &Path) -> AppResult<()> {
    let relative = Path::new(RECOVERY_DIRECTORY).join(PENDING_BACKUP_RECEIPT_FILE);
    let Some(path) = checked_plan_source(root, &relative)? else {
        return Ok(());
    };
    match remove_file_with_parent_sync(&path) {
        Ok(()) => Ok(()),
        Err(AtomicCommitError::NotCommitted(source))
            if source.kind() == io::ErrorKind::NotFound =>
        {
            Ok(())
        }
        Err(AtomicCommitError::NotCommitted(source)) => Err(AppError::infrastructure_with_source(
            "Cleaning up the backup receipt failed",
            source,
        )),
        Err(AtomicCommitError::CommitUnknown(source)) => {
            match fs::symlink_metadata(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                _ => Err(AppError::outcome_unknown_with_source(
                    "The result of the backup receipt cleanup is unknown",
                    source,
                )),
            }
        }
    }
}

fn validate_backup_directory_name(name: &str) -> AppResult<()> {
    let mut components = Path::new(name).components();
    let valid = !name.is_empty()
        && !name.contains(['/', '\\', ':', '\0'])
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none();
    if valid {
        Ok(())
    } else {
        Err(AppError::conflict("The backup directory name is invalid"))
    }
}

fn backup_failure<E>(context: &'static str, backup_directory_name: &str, source: E) -> AppError
where
    E: std::error::Error + Send + Sync + 'static,
{
    AppError::infrastructure_with_detail(
        context,
        format!("previous_root_backup_name={backup_directory_name}"),
        source,
    )
}

#[derive(Debug)]
struct BackupReceiptError {
    backup_directory_name: String,
}

impl std::fmt::Display for BackupReceiptError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "previous_root_backup_name={}",
            self.backup_directory_name
        )
    }
}

impl std::error::Error for BackupReceiptError {}

fn acquire_exclusive_lease(root: &Path) -> AppResult<RootLease> {
    acquire_root_lease_exclusive(root).map_err(|source| match source {
        StorageLockError::Locked => {
            AppError::conflict("Another process is using the data root; a full backup cannot run")
        }
        source => AppError::infrastructure_with_source("Obtaining the exclusive lease outside the root failed", source),
    })
}

pub(super) fn backup_and_initialize(
    repository: &FileDataMigrationRepository,
) -> AppResult<BackupAndInitializeReport> {
    let root = &repository.root;
    validate_sibling_operation_root(root)?;
    let metadata = fs::symlink_metadata(root)
        .map_err(|source| AppError::infrastructure_with_source("Checking the data root to back up failed", source))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(AppError::invalid("The data root to back up must be a regular directory"));
    }
    let parent = root
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| AppError::invalid("The data root has no usable parent directory"))?;
    let basename = root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| AppError::invalid("The data root name is invalid"))?;

    let exclusive_lease = acquire_exclusive_lease(root)?;
    if repository.legacy_instance_check {
        super::offline_guard::ensure_legacy_instance_stopped()?;
    }
    let storage_guard = repository
        .storage
        .lock_under_exclusive_lease(&exclusive_lease)
        .map_err(|_| AppError::conflict("Another process is using the data root; a full backup cannot run"))?;
    drop(storage_guard);
    let metadata = fs::symlink_metadata(root)
        .map_err(|source| AppError::infrastructure_with_source("Checking the data root to back up failed", source))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(AppError::conflict("The data root changed before the backup"));
    }
    match fs::symlink_metadata(root.join(".storage.lock")) {
        Ok(_) => {
            return Err(AppError::conflict(
                "The data root lock appeared again before the backup; the full backup was cancelled",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Checking the data root lock failed",
                source,
            ));
        }
    }

    let backup_dir_name = unique_sibling_name(parent, basename, "backup")?;
    let backup_dir = parent.join(&backup_dir_name);
    fs::rename(root, &backup_dir)
        .map_err(|source| AppError::infrastructure_with_source("Backing up the original data root failed", source))?;
    let backup_ok = fs::symlink_metadata(&backup_dir)
        .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_dir());
    let root_absent =
        matches!(fs::symlink_metadata(root), Err(error) if error.kind() == io::ErrorKind::NotFound);
    if !backup_ok || !root_absent {
        return Err(AppError::outcome_unknown_with_source(
            "The backup state after renaming the original data root could not be confirmed",
            BackupReceiptError {
                backup_directory_name: backup_dir_name.clone(),
            },
        ));
    }
    if let Err(source) = fs::create_dir(root) {
        return match fs::rename(&backup_dir, root) {
            Ok(()) => Err(AppError::infrastructure_with_source(
                "Creating the new data root failed; the original root was restored",
                source,
            )),
            Err(rollback_error) => Err(backup_failure(
                "Creating the new data root and rolling back both failed; the backup directory was kept",
                &backup_dir_name,
                rollback_error,
            )),
        };
    }
    write_pending_backup_receipt(root, &backup_dir_name)
        .map_err(|error| backup_failure("Recording the full backup receipt failed", &backup_dir_name, error))?;
    crate::vault::profile_migration::secure_directory(root).map_err(|error| {
        backup_failure("Protecting the new data root failed; the backup directory was kept", &backup_dir_name, error)
    })?;
    let mut migration_report = repository
        .migrate_under_exclusive_lease(&exclusive_lease)
        .map_err(|error| {
            backup_failure("Initializing the new root failed; the backup directory was kept", &backup_dir_name, error)
        })?;
    let mut recovery_summary = migration_report.recovery_summary.take().unwrap_or_default();
    recovery_summary.previous_root_backup_name = Some(backup_dir_name.clone());
    migration_report.recovery_summary = Some(recovery_summary);
    clear_pending_backup_receipt(root)
        .map_err(|error| backup_failure("Cleaning up after the full backup receipt was delivered failed", &backup_dir_name, error))?;
    Ok(BackupAndInitializeReport {
        backup_directory_name: backup_dir_name,
        migration_report,
    })
}

pub(super) fn create_isolated_workspace(
    repository: &FileDataMigrationRepository,
) -> AppResult<IsolatedWorkspaceReport> {
    let root = &repository.root;
    let parent = root
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| AppError::invalid("The data root has no usable parent directory"))?;
    let basename = root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| AppError::invalid("The data root name is invalid"))?;
    let parent_meta = fs::symlink_metadata(parent).map_err(|source| {
        AppError::infrastructure_with_source("Checking the parent directory of the isolated workspace failed", source)
    })?;
    if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
        return Err(AppError::invalid("The parent directory of the isolated workspace must be a regular directory"));
    }
    let isolated_name = unique_sibling_name(parent, basename, "isolated")?;
    let isolated_root = parent.join(isolated_name);
    fs::create_dir(&isolated_root)
        .map_err(|source| AppError::infrastructure_with_source("Creating the isolated workspace failed", source))?;
    crate::vault::profile_migration::secure_directory(&isolated_root)
        .map_err(|source| AppError::infrastructure_with_source("Protecting the isolated workspace failed", source))?;
    let isolated_repository = FileDataMigrationRepository::new(isolated_root.clone());
    let mut migration_report = match isolated_repository.migrate() {
        Ok(report) => report,
        Err(error) => {
            let _ = remove_tree_no_follow(&isolated_root);
            return Err(error);
        }
    };
    migration_report.recovery_summary = Some(StartupRecoverySummary {
        isolated_workspace: true,
        ..StartupRecoverySummary::default()
    });
    Ok(IsolatedWorkspaceReport {
        isolated_root,
        migration_report,
    })
}

fn validate_sibling_operation_root(root: &Path) -> AppResult<()> {
    if !root.is_absolute()
        || root.parent().is_none()
        || root
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| name.is_empty())
    {
        return Err(AppError::invalid("The data root path is not suitable for a full backup"));
    }
    Ok(())
}

fn unique_sibling_name(parent: &Path, basename: &str, kind: &str) -> AppResult<String> {
    for _ in 0..16 {
        let timestamp = Utc::now().format("%Y%m%dT%H%M%SZ");
        let uuid = Uuid::new_v4().simple().to_string();
        let short = &uuid[..8];
        let name = format!("{basename}-{kind}-{timestamp}-{short}");
        let candidate = parent.join(&name);
        match fs::symlink_metadata(&candidate) {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(name),
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Checking the recovery target directory name failed",
                    source,
                ));
            }
        }
    }
    Err(AppError::conflict("Could not generate a unique recovery directory name"))
}

fn normalize_plan_relative(relative: &Path) -> AppResult<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => {
                let text = part
                    .to_str()
                    .ok_or_else(|| AppError::conflict("The isolation path is not valid UTF-8"))?;
                if text.is_empty()
                    || text == "."
                    || text == ".."
                    || text.contains('/')
                    || text.contains('\\')
                    || text.contains(':')
                {
                    return Err(AppError::conflict("The isolation path contains unsafe characters"));
                }
                normalized.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AppError::conflict("The isolation path leaves the data root"));
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(AppError::conflict("The isolation path cannot be empty"));
    }
    Ok(normalized)
}

fn checked_plan_source(root: &Path, relative: &Path) -> AppResult<Option<PathBuf>> {
    let mut current = root.to_path_buf();
    let components = relative.components().collect::<Vec<_>>();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(part) = component else {
            return Err(AppError::conflict("The original isolation path is invalid"));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(AppError::conflict("The path to isolate contains a symbolic link"));
                }
                let is_last = index + 1 == components.len();
                if !is_last {
                    if !metadata.is_dir() {
                        return Ok(None);
                    }
                } else if !metadata.is_dir() && !metadata.is_file() {
                    return Err(AppError::conflict("The entry to isolate is not a regular file or directory"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Checking the path to isolate failed",
                    source,
                ));
            }
        }
    }
    Ok(Some(current))
}

fn ensure_private_directory_chain(root: &Path, directory: &Path) -> AppResult<()> {
    let relative = directory
        .strip_prefix(root)
        .map_err(|_| AppError::conflict("The recovery directory leaves the data root"))?;
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return Err(AppError::conflict("The recovery directory path is invalid"));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => {}
            Ok(_) => return Err(AppError::conflict("The recovery directory contains a link or a non-directory item")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(|source| {
                    AppError::infrastructure_with_source("Creating the recovery directory failed", source)
                })?;
                crate::vault::profile_migration::secure_directory(&current).map_err(|source| {
                    AppError::infrastructure_with_source("Protecting the recovery directory failed", source)
                })?;
            }
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Checking the recovery directory failed",
                    source,
                ));
            }
        }
    }
    Ok(())
}

fn ensure_real_directory(path: &Path, context: &'static str) -> AppResult<()> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| AppError::infrastructure_with_source(context, source))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(AppError::conflict(context));
    }
    Ok(())
}

fn copy_target_with_inventory(source: &Path, dest: &Path) -> AppResult<VerifiedTarget> {
    let metadata = fs::symlink_metadata(source).map_err(|source_err| {
        AppError::infrastructure_with_source("Reading the metadata to isolate failed", source_err)
    })?;
    if metadata.file_type().is_symlink() {
        return Err(AppError::conflict("The entry to isolate cannot be a symbolic link"));
    }
    if metadata.is_file() {
        let (hash, size) = copy_file_verified(source, dest)?;
        return Ok(VerifiedTarget {
            sha256: hash.clone(),
            size_bytes: size,
            entries: vec![VerifiedEntry {
                relative_path: String::new(),
                is_dir: false,
                sha256: Some(hash),
            }],
        });
    }
    if metadata.is_dir() {
        let mut entries = Vec::new();
        let mut total_size = 0u64;
        let mut count = 0usize;
        copy_directory_with_inventory(
            source,
            dest,
            "",
            &mut entries,
            &mut total_size,
            &mut count,
            0,
        )?;
        let sha256 = tree_digest(&entries);
        return Ok(VerifiedTarget {
            sha256,
            size_bytes: total_size,
            entries,
        });
    }
    Err(AppError::conflict("The entry to isolate is not a regular file or directory"))
}

#[allow(clippy::too_many_arguments)]
fn copy_directory_with_inventory(
    source: &Path,
    dest: &Path,
    prefix: &str,
    entries: &mut Vec<VerifiedEntry>,
    total_size: &mut u64,
    count: &mut usize,
    depth: usize,
) -> AppResult<()> {
    if depth > MAX_QUARANTINE_DEPTH {
        return Err(AppError::conflict("The directory to isolate is too deep"));
    }
    fs::create_dir(dest)
        .map_err(|source| AppError::infrastructure_with_source("Creating the isolated backup directory failed", source))?;
    crate::vault::profile_migration::secure_directory(dest)
        .map_err(|source| AppError::infrastructure_with_source("Protecting the isolated backup directory failed", source))?;
    entries.push(VerifiedEntry {
        relative_path: prefix.to_owned(),
        is_dir: true,
        sha256: None,
    });
    let mut children = fs::read_dir(source)
        .map_err(|source_err| {
            AppError::infrastructure_with_source("Reading the directory to isolate failed", source_err)
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source_err| {
            AppError::infrastructure_with_source("Reading the directory to isolate failed", source_err)
        })?;
    children.sort_by_key(|entry| entry.file_name());
    for entry in children {
        *count += 1;
        if *count > MAX_QUARANTINE_ENTRIES {
            return Err(AppError::conflict("The directory to isolate has too many entries"));
        }
        let name = entry.file_name();
        let name_text = name.to_string_lossy().into_owned();
        let relative = if prefix.is_empty() {
            name_text.clone()
        } else {
            format!("{prefix}/{name_text}")
        };
        let source_path = entry.path();
        let metadata = fs::symlink_metadata(&source_path).map_err(|source_err| {
            AppError::infrastructure_with_source("Checking an item to isolate failed", source_err)
        })?;
        if metadata.file_type().is_symlink() {
            return Err(AppError::conflict("The directory to isolate contains a symbolic link"));
        }
        let dest_path = dest.join(&name);
        if metadata.is_dir() {
            copy_directory_with_inventory(
                &source_path,
                &dest_path,
                &relative,
                entries,
                total_size,
                count,
                depth + 1,
            )?;
        } else if metadata.is_file() {
            let (hash, size) = copy_file_verified(&source_path, &dest_path)?;
            *total_size = total_size
                .checked_add(size)
                .ok_or_else(|| AppError::conflict("The isolated backup size overflowed"))?;
            entries.push(VerifiedEntry {
                relative_path: relative,
                is_dir: false,
                sha256: Some(hash),
            });
        } else {
            return Err(AppError::conflict("The directory to isolate contains a non-regular file"));
        }
    }
    Ok(())
}

fn hash_target_at_path(path: &Path) -> AppResult<VerifiedTarget> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| AppError::infrastructure_with_source("Reading the isolated backup metadata failed", source))?;
    if metadata.file_type().is_symlink() {
        return Err(AppError::conflict("The isolated backup contains a symbolic link"));
    }
    if metadata.is_file() {
        let (hash, size) = hash_file_streaming(path)?;
        return Ok(VerifiedTarget {
            sha256: hash.clone(),
            size_bytes: size,
            entries: vec![VerifiedEntry {
                relative_path: String::new(),
                is_dir: false,
                sha256: Some(hash),
            }],
        });
    }
    if metadata.is_dir() {
        let mut entries = Vec::new();
        let mut total_size = 0u64;
        let mut count = 0usize;
        collect_target_inventory(path, "", &mut entries, &mut total_size, &mut count, 0)?;
        let sha256 = tree_digest(&entries);
        return Ok(VerifiedTarget {
            sha256,
            size_bytes: total_size,
            entries,
        });
    }
    Err(AppError::conflict("The isolated backup is not a regular file or directory"))
}

fn collect_target_inventory(
    source: &Path,
    prefix: &str,
    entries: &mut Vec<VerifiedEntry>,
    total_size: &mut u64,
    count: &mut usize,
    depth: usize,
) -> AppResult<()> {
    if depth > MAX_QUARANTINE_DEPTH {
        return Err(AppError::conflict("The isolated backup directory is too deep"));
    }
    let metadata = fs::symlink_metadata(source).map_err(|source_err| {
        AppError::infrastructure_with_source("Checking the isolated backup entry failed", source_err)
    })?;
    if metadata.file_type().is_symlink() {
        return Err(AppError::conflict("The isolated backup contains a symbolic link"));
    }
    if metadata.is_file() {
        let (hash, size) = hash_file_streaming(source)?;
        *total_size = total_size
            .checked_add(size)
            .ok_or_else(|| AppError::conflict("The isolated backup size overflowed"))?;
        entries.push(VerifiedEntry {
            relative_path: prefix.to_owned(),
            is_dir: false,
            sha256: Some(hash),
        });
        return Ok(());
    }
    if !metadata.is_dir() {
        return Err(AppError::conflict("The isolated backup contains a non-regular file"));
    }
    entries.push(VerifiedEntry {
        relative_path: prefix.to_owned(),
        is_dir: true,
        sha256: None,
    });
    let mut children = fs::read_dir(source)
        .map_err(|source_err| {
            AppError::infrastructure_with_source("Reading the isolated backup directory failed", source_err)
        })?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source_err| {
            AppError::infrastructure_with_source("Reading the isolated backup directory failed", source_err)
        })?;
    children.sort_by_key(|entry| entry.file_name());
    for entry in children {
        *count += 1;
        if *count > MAX_QUARANTINE_ENTRIES {
            return Err(AppError::conflict("The isolated backup directory has too many entries"));
        }
        let name = entry.file_name();
        let name_text = name.to_string_lossy().into_owned();
        let relative = if prefix.is_empty() {
            name_text
        } else {
            format!("{prefix}/{name_text}")
        };
        collect_target_inventory(
            &entry.path(),
            &relative,
            entries,
            total_size,
            count,
            depth + 1,
        )?;
    }
    Ok(())
}

fn tree_digest(entries: &[VerifiedEntry]) -> String {
    let mut files = entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .collect::<Vec<_>>();
    files.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    let mut hasher = Sha256::new();
    for entry in files {
        hasher.update(entry.relative_path.as_bytes());
        hasher.update([0]);
        hasher.update(entry.sha256.as_deref().unwrap_or_default().as_bytes());
        hasher.update([0]);
    }
    hex_digest(hasher.finalize())
}

fn copy_file_verified(source: &Path, dest: &Path) -> AppResult<(String, u64)> {
    let source_metadata = fs::symlink_metadata(source).map_err(|source_err| {
        AppError::infrastructure_with_source("Checking the file to isolate failed", source_err)
    })?;
    if source_metadata.file_type().is_symlink() || !source_metadata.is_file() {
        return Err(AppError::conflict("The file to isolate is not a regular file"));
    }
    let mut source_file = fs::File::open(source).map_err(|source_err| {
        AppError::infrastructure_with_source("Opening the file to isolate failed", source_err)
    })?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    crate::vault::profile_migration::private_creation_mode(&mut options);
    let mut dest_file = options.open(dest).map_err(|source_err| {
        AppError::infrastructure_with_source("Creating the isolated backup file failed", source_err)
    })?;
    crate::vault::profile_migration::secure_new_file(dest).map_err(|source_err| {
        AppError::infrastructure_with_source("Protecting the isolated backup file failed", source_err)
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    let mut size = 0u64;
    loop {
        let read = source_file.read(&mut buffer).map_err(|source_err| {
            AppError::infrastructure_with_source("Reading the file to isolate failed", source_err)
        })?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        dest_file.write_all(&buffer[..read]).map_err(|source_err| {
            AppError::infrastructure_with_source("Writing the isolated backup file failed", source_err)
        })?;
        size = size
            .checked_add(read as u64)
            .ok_or_else(|| AppError::conflict("The isolated backup size overflowed"))?;
    }
    dest_file.sync_all().map_err(|source_err| {
        AppError::infrastructure_with_source("Syncing the isolated backup file failed", source_err)
    })?;
    drop(dest_file);
    let source_hash = hex_digest(hasher.finalize());
    let (dest_hash, dest_size) = hash_file_streaming(dest)?;
    if dest_hash != source_hash || dest_size != size {
        return Err(AppError::infrastructure("The isolated backup digest does not match"));
    }
    Ok((source_hash, size))
}

fn hash_file_streaming(path: &Path) -> AppResult<(String, u64)> {
    let mut file = fs::File::open(path)
        .map_err(|source| AppError::infrastructure_with_source("Reading the isolated backup failed", source))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; COPY_BUFFER_BYTES];
    let mut size = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|source| AppError::infrastructure_with_source("Reading the isolated backup failed", source))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        size = size
            .checked_add(read as u64)
            .ok_or_else(|| AppError::conflict("The isolated backup size overflowed"))?;
    }
    Ok((hex_digest(hasher.finalize()), size))
}

fn read_recovery_json<T: DeserializeOwned>(path: &Path) -> AppResult<T> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| AppError::infrastructure_with_source("Reading the recovery metadata failed", source))?;
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_RECOVERY_METADATA_BYTES
    {
        return Err(AppError::conflict("The recovery metadata is not a bounded regular file"));
    }
    let bytes = fs::read(path)
        .map_err(|source| AppError::infrastructure_with_source("Reading the recovery metadata failed", source))?;
    serde_json::from_slice(&bytes)
        .map_err(|source| AppError::infrastructure_with_source("Parsing the recovery metadata failed", source))
}

fn write_recovery_json<T: Serialize>(
    root: &Path,
    operation_dir: &Path,
    file_name: &str,
    value: &T,
) -> AppResult<()> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|_| AppError::infrastructure("Encoding the recovery manifest failed"))?;
    let stage = operation_dir.join(format!(".{file_name}-{}.tmp", Uuid::new_v4().simple()));
    journal::write_new_file(root, &stage, &bytes)?;
    let target = operation_dir.join(file_name);
    match commit_staged_file(&stage, &target, CommitMode::CreateNew) {
        Ok(()) => Ok(()),
        Err(AtomicCommitError::CommitUnknown(source)) => {
            if fs::read(&target).ok().as_deref() == Some(bytes.as_slice()) {
                Ok(())
            } else {
                Err(AppError::outcome_unknown_with_source(
                    "The result of the recovery manifest commit is unknown",
                    source,
                ))
            }
        }
        Err(AtomicCommitError::NotCommitted(source)) => {
            if let Ok(metadata) = fs::symlink_metadata(&stage)
                && !metadata.file_type().is_symlink()
                && metadata.is_file()
            {
                let _ = fs::remove_file(&stage);
            }
            Err(AppError::infrastructure_with_source(
                "Publishing the recovery manifest failed",
                source,
            ))
        }
    }
}

fn remove_original_verified(source: &Path, expected: &VerifiedTarget) -> AppResult<()> {
    let actual = hash_target_at_path(source)?;
    if !verified_targets_equal(&actual, expected) {
        return Err(AppError::conflict("The isolated original changed; content without a backup was not deleted"));
    }
    remove_verified_inventory(source, &actual)
}

fn remove_staging_remnants_verified(
    source: &Path,
    backup: &Path,
    expected_backup: &VerifiedTarget,
) -> AppResult<()> {
    let actual_backup = hash_target_at_path(backup)?;
    if !verified_targets_equal(&actual_backup, expected_backup) {
        return Err(AppError::conflict(
            "The backup of the published manifest changed; the staging was left untouched",
        ));
    }
    let actual_staging = hash_target_at_path(source)?;
    verify_staging_directory_subset(&actual_staging, &actual_backup)?;
    remove_verified_inventory(source, &actual_staging)
}

fn remove_verified_inventory(source: &Path, actual: &VerifiedTarget) -> AppResult<()> {
    let mut files = actual
        .entries
        .iter()
        .filter(|entry| !entry.is_dir)
        .collect::<Vec<_>>();
    files.sort_by(|left, right| {
        path_depth(&right.relative_path).cmp(&path_depth(&left.relative_path))
    });
    for entry in files {
        let path = if entry.relative_path.is_empty() {
            source.to_path_buf()
        } else {
            source.join(&entry.relative_path)
        };
        let (hash, _) = hash_file_streaming(&path)?;
        if entry.sha256.as_deref() != Some(hash.as_str()) {
            return Err(AppError::conflict("The digest of the isolated original file changed; deleting was refused"));
        }
        remove_file_retry_readonly(&path)?;
    }

    let mut directories = actual
        .entries
        .iter()
        .filter(|entry| entry.is_dir)
        .collect::<Vec<_>>();
    directories.sort_by(|left, right| {
        path_depth(&right.relative_path).cmp(&path_depth(&left.relative_path))
    });
    for entry in directories {
        let path = if entry.relative_path.is_empty() {
            source.to_path_buf()
        } else {
            source.join(&entry.relative_path)
        };
        fs::remove_dir(&path).map_err(|source_err| {
            AppError::infrastructure_with_source("Removing the isolated original directory failed", source_err)
        })?;
    }
    Ok(())
}

fn verified_targets_equal(left: &VerifiedTarget, right: &VerifiedTarget) -> bool {
    if left.sha256 != right.sha256 || left.size_bytes != right.size_bytes {
        return false;
    }
    let mut left_entries = left.entries.clone();
    let mut right_entries = right.entries.clone();
    let order = |entry: &VerifiedEntry| (entry.relative_path.clone(), entry.is_dir);
    left_entries.sort_by_key(|entry| order(entry));
    right_entries.sort_by_key(|entry| order(entry));
    left_entries == right_entries
}

fn verify_staging_directory_subset(
    staging: &VerifiedTarget,
    backup: &VerifiedTarget,
) -> AppResult<()> {
    let staging_root = staging
        .entries
        .iter()
        .find(|entry| entry.relative_path.is_empty());
    let backup_root = backup
        .entries
        .iter()
        .find(|entry| entry.relative_path.is_empty());
    if !staging_root.is_some_and(|entry| entry.is_dir)
        || !backup_root.is_some_and(|entry| entry.is_dir)
    {
        return Err(AppError::conflict("Continued staging deletion allows only a subset of a regular directory"));
    }
    for entry in &staging.entries {
        let Some(backup_entry) = backup
            .entries
            .iter()
            .find(|candidate| candidate.relative_path == entry.relative_path)
        else {
            return Err(AppError::conflict("The staging directory contains extra entries that were not backed up"));
        };
        if backup_entry.is_dir != entry.is_dir
            || backup_entry.sha256.as_deref() != entry.sha256.as_deref()
        {
            return Err(AppError::conflict("The staging directory content or type does not match the verified backup"));
        }
    }
    Ok(())
}

fn path_depth(path: &str) -> usize {
    if path.is_empty() {
        0
    } else {
        path.matches('/').count() + 1
    }
}

fn prepare_staging_path(source: &Path) -> AppResult<PathBuf> {
    let parent = source
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .ok_or_else(|| AppError::invalid("The entry to isolate has no usable parent directory"))?;
    let parent_metadata = fs::symlink_metadata(parent)
        .map_err(|source| AppError::infrastructure_with_source("Checking the parent directory of the isolated staging failed", source))?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        return Err(AppError::conflict("The parent directory of the isolated staging is not a regular directory"));
    }
    for _ in 0..16 {
        let staging = parent.join(format!(
            "{STAGING_PATH_PREFIX}{}{STAGING_PATH_SUFFIX}",
            Uuid::new_v4().simple()
        ));
        match fs::symlink_metadata(&staging) {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(staging),
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Checking the isolated staging path failed",
                    source,
                ));
            }
        }
    }
    Err(AppError::conflict("Could not generate a unique isolated staging path"))
}

fn stage_source_at_path(source: &Path, staging: &Path) -> AppResult<()> {
    if source.parent() != staging.parent() {
        return Err(AppError::conflict("The isolation staging must be in the source's parent directory"));
    }
    match commit_staged_file(source, staging, CommitMode::MoveNoReplace) {
        Ok(()) => Ok(()),
        Err(AtomicCommitError::NotCommitted(source)) => Err(AppError::infrastructure_with_source(
            "Staging the entry to isolate in the same parent directory failed; the live path was kept",
            source,
        )),
        Err(AtomicCommitError::CommitUnknown(source)) => {
            Err(AppError::outcome_unknown_with_source(
                "The result of staging in the same parent directory is unknown; everything was left for recovery",
                source,
            ))
        }
    }
}

fn normalized_portable(path: &Path) -> String {
    path.iter()
        .map(|part| part.to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn portable_relative_path(root: &Path, path: &Path) -> AppResult<String> {
    let relative = path
        .strip_prefix(root)
        .map_err(|_| AppError::conflict("The staging path leaves the data root"))?;
    let normalized = normalize_plan_relative(relative)?;
    Ok(normalized_portable(&normalized))
}

fn remove_recovery_metadata_file(path: &Path) -> AppResult<()> {
    match remove_file_with_parent_sync(path) {
        Ok(()) => Ok(()),
        Err(AtomicCommitError::NotCommitted(source))
            if source.kind() == io::ErrorKind::NotFound =>
        {
            Ok(())
        }
        Err(AtomicCommitError::NotCommitted(source)) => Err(AppError::infrastructure_with_source(
            "Cleaning up the recovery metadata failed",
            source,
        )),
        Err(AtomicCommitError::CommitUnknown(source)) => Err(
            AppError::outcome_unknown_with_source("The result of the recovery metadata cleanup is unknown", source),
        ),
    }
}

fn is_cross_device_error(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::CrossesDevices {
        return true;
    }
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(18) // EXDEV
    }
    #[cfg(windows)]
    {
        error.raw_os_error() == Some(17) // ERROR_NOT_SAME_DEVICE
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

fn rollback_renamed_sources(sources: &mut Vec<(PathBuf, PathBuf)>) {
    for (source, dest) in sources.drain(..).rev() {
        if fs::symlink_metadata(&source).is_err() && fs::symlink_metadata(&dest).is_ok() {
            let _ = commit_staged_file(&dest, &source, CommitMode::MoveNoReplace);
        }
    }
}

fn rollback_staged_sources(sources: &mut Vec<(PathBuf, PathBuf, PathBuf)>) {
    for (staging, source, intent) in sources.drain(..).rev() {
        let staging_exists = fs::symlink_metadata(&staging).is_ok();
        let source_exists = fs::symlink_metadata(&source).is_ok();
        if !source_exists && staging_exists {
            let _ = commit_staged_file(&staging, &source, CommitMode::MoveNoReplace);
        }
        let staging_remaining = fs::symlink_metadata(&staging).is_ok();
        let source_remaining = fs::symlink_metadata(&source).is_ok();
        if !staging_remaining && source_remaining {
            let _ = remove_recovery_metadata_file(&intent);
        }
    }
}

fn remove_tree_no_follow(path: &Path) -> AppResult<()> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|source| AppError::infrastructure_with_source("Checking the directory to remove failed", source))?;
    if metadata.file_type().is_symlink() {
        return Err(AppError::conflict("Removing a symbolic link directory was refused"));
    }
    if metadata.is_file() {
        return remove_file_retry_readonly(path);
    }
    if !metadata.is_dir() {
        return Err(AppError::conflict("Removing a non-regular path was refused"));
    }
    let entries = fs::read_dir(path)
        .map_err(|source| AppError::infrastructure_with_source("Reading the directory to remove failed", source))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|source| AppError::infrastructure_with_source("Reading the directory to remove failed", source))?;
    for entry in entries {
        let child = entry.path();
        let child_meta = fs::symlink_metadata(&child)
            .map_err(|source| AppError::infrastructure_with_source("Checking the item to remove failed", source))?;
        if child_meta.file_type().is_symlink() {
            return Err(AppError::conflict("Removing a symbolic link inside was refused"));
        }
        if child_meta.is_dir() {
            remove_tree_no_follow(&child)?;
        } else if child_meta.is_file() {
            remove_file_retry_readonly(&child)?;
        } else {
            return Err(AppError::conflict("Removing a non-regular item inside was refused"));
        }
    }
    fs::remove_dir(path)
        .map_err(|source| AppError::infrastructure_with_source("Removing the isolated original directory failed", source))
}

#[allow(clippy::permissions_set_readonly_false)]
fn remove_file_retry_readonly(path: &Path) -> AppResult<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(first) if first.kind() == io::ErrorKind::PermissionDenied => {
            if let Ok(metadata) = fs::symlink_metadata(path) {
                let mut permissions = metadata.permissions();
                if permissions.readonly() {
                    permissions.set_readonly(false);
                    let _ = fs::set_permissions(path, permissions);
                }
            }
            fs::remove_file(path).map_err(|source| {
                AppError::infrastructure_with_source("Removing the isolated original file failed", source)
            })
        }
        Err(source) => Err(AppError::infrastructure_with_source(
            "Removing the isolated original file failed",
            source,
        )),
    }
}

fn normalized_reason_code(value: &str) -> String {
    let normalized = value.trim();
    if !normalized.is_empty()
        && normalized.len() <= 128
        && normalized
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        normalized.to_owned()
    } else {
        "quarantined".to_owned()
    }
}

fn hex_digest(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[allow(dead_code)]
pub(super) fn root_requires_recovery(result: &DataMigrationReadiness) -> bool {
    matches!(result, DataMigrationReadiness::Blocked)
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_recovery_unit.rs"]
mod tests;
