//! Migration of old data: detection, planning and writing.

mod configuration;
mod inspection;
mod journal;
mod marker;
mod offline_guard;
mod old_names;
mod operational_state;
mod profile_hosts;
mod profile_import;
mod recovery;
mod sqlite;
mod transaction;
mod vault;
mod window_state;
mod workspace;

use std::{
    fmt,
    path::{Path, PathBuf},
};

use dustterm_application::{
    AppError, AppResult,
    data_migration::{
        BackupAndInitializeReport, DataMigrationBlocker, DataMigrationInspection,
        DataMigrationOutcome, DataMigrationReadiness, DataMigrationReport, DataMigrationRepository,
        DataMigrationSubsystem, IsolatedWorkspaceReport, ProfileImportPreview,
        StartupRecoverySummary,
    },
};

pub use old_names::adopt_present_names;

use crate::storage::{RootLease, StorageCoordinator, StorageLock};
use zeroize::Zeroize;

const MAX_QUARANTINE_ROUNDS: usize = 8;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct FileEdit {
    pub relative_path: PathBuf,
    pub before: Option<Vec<u8>>,
    pub after: Vec<u8>,
}

impl fmt::Debug for FileEdit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileEdit")
            .field("relative_path", &self.relative_path)
            .field("before_bytes", &self.before.as_ref().map(Vec::len))
            .field("after_bytes", &self.after.len())
            .finish()
    }
}

impl Drop for FileEdit {
    fn drop(&mut self) {
        if let Some(before) = &mut self.before {
            before.zeroize();
        }
        self.after.zeroize();
    }
}

#[derive(Clone)]
pub struct FileDataMigrationRepository {
    root: PathBuf,
    storage: StorageCoordinator,
    legacy_window_state: Option<PathBuf>,
    legacy_instance_check: bool,
}

impl FileDataMigrationRepository {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            storage: StorageCoordinator::new(root.clone()),
            root,
            legacy_window_state: None,
            legacy_instance_check: false,
        }
    }

    pub fn with_legacy_window_state(mut self, path: impl Into<PathBuf>) -> Self {
        self.legacy_window_state = Some(path.into());
        self
    }

    pub fn with_legacy_instance_check(mut self) -> Self {
        self.legacy_instance_check = true;
        self
    }
}

impl DataMigrationRepository for FileDataMigrationRepository {
    fn inspect(&self) -> AppResult<DataMigrationInspection> {
        inspection::inspect_root(
            &self.root,
            self.legacy_window_state.as_deref(),
        )
    }

    fn migrate(&self) -> AppResult<DataMigrationReport> {
        self.migrate_inner(None)
    }

    fn backup_and_initialize(&self) -> AppResult<BackupAndInitializeReport> {
        recovery::backup_and_initialize(self)
    }

    fn create_isolated_workspace(&self) -> AppResult<IsolatedWorkspaceReport> {
        recovery::create_isolated_workspace(self)
    }

    fn preview_legacy_profiles(&self, source_root: &Path) -> AppResult<ProfileImportPreview> {
        let source = self.validate_import_roots(source_root)?;
        let plan = profile_import::plan_profile_import(&source, &self.root)?;
        inspection::validate_edits(&self.root, &plan.edits)
            .map_err(|_| AppError::conflict("The import file path or source state is invalid"))?;
        Ok(plan.preview)
    }

    fn import_legacy_profiles(&self, source_root: &Path) -> AppResult<DataMigrationReport> {
        let source = self.validate_import_roots(source_root)?;
        let source_storage = StorageCoordinator::new(source.clone());
        let _source_guard = source_storage
            .lock()
            .map_err(|_| AppError::conflict("The import source is in use or its store lock is unavailable"))?;
        let _target_guard = self
            .storage
            .lock()
            .map_err(|_| AppError::conflict("The import target is in use or its store lock is unavailable"))?;
        let source = self.validate_import_roots(&source)?;
        let plan = profile_import::plan_profile_import(&source, &self.root)?;
        inspection::validate_edits(&self.root, &plan.edits)
            .map_err(|_| AppError::conflict("The import file path or source state changed"))?;
        if plan.edits.is_empty() {
            return Ok(already_current_report());
        }
        transaction::apply_current_profile_import_locked(&self.root, plan.edits)
    }
}

impl FileDataMigrationRepository {
    pub(crate) fn migrate_under_exclusive_lease(
        &self,
        exclusive_lease: &RootLease,
    ) -> AppResult<DataMigrationReport> {
        self.migrate_inner(Some(exclusive_lease))
    }

    fn migrate_inner(&self, exclusive_lease: Option<&RootLease>) -> AppResult<DataMigrationReport> {
        ensure_migration_root_precheck(&self.root)?;
        recovery::validate_staging_intents(&self.root)?;
        let staging_pending = recovery::has_staging_intents(&self.root)?;
        let backup_receipt_pending = recovery::has_pending_backup_receipt(&self.root)?;
        let mut recovery_summary: Option<StartupRecoverySummary> = None;
        let sqlite_material_present = has_sqlite_material(&self.root);
        let initial = inspection::inspect_root_detailed(
            &self.root,
            self.legacy_window_state.as_deref(),
        )?;
        if initial.inspection.requires_recovery() {
            return Err(AppError::conflict("The data migration precheck found blockers"));
        }
        let clean_current = initial.inspection.readiness == DataMigrationReadiness::Current
            && !initial.inspection.recovery_pending
            && initial.inspection.issues.is_empty()
            && initial.inspection.blockers.is_empty()
            && initial.quarantine.is_empty()
            && !staging_pending
            && !backup_receipt_pending
            && !sqlite_material_present;
        if clean_current {
            match self.migrate_current_guide_only(exclusive_lease) {
                Ok(Some(report)) => return Ok(report),
                Ok(None) => {}
                Err(error) => return Err(error),
            }
        }
        let _storage_guard = self.lock_storage(exclusive_lease)?;
        ensure_migration_root_precheck(&self.root)?;
        recovery::validate_staging_intents(&self.root)?;
        let staging_under_lock = recovery::has_staging_intents(&self.root)?;
        let marker_before_recovery = marker::read_marker(&self.root)?;
        let mut offline_checked = false;
        if self.legacy_instance_check
            && matches!(marker_before_recovery, marker::MarkerRead::Missing)
            && (staging_under_lock || initial.inspection.readiness != DataMigrationReadiness::Fresh)
        {
            offline_guard::ensure_legacy_instance_stopped()?;
            offline_checked = true;
        }
        if staging_under_lock {
            let summary = recovery::reconcile_staging_intents(&self.root)?;
            merge_recovery_summary(&mut recovery_summary, summary);
        }
        let under_lock = inspection::inspect_root_detailed(
            &self.root,
            self.legacy_window_state.as_deref(),
        )?;
        if under_lock.inspection.requires_recovery() {
            return Err(AppError::conflict("The data migration precheck found blockers"));
        }
        if self.legacy_instance_check
            && !offline_checked
            && under_lock.inspection.readiness != DataMigrationReadiness::Fresh
            && matches!(
                marker::read_marker(&self.root)?,
                marker::MarkerRead::Missing
            )
        {
            offline_guard::ensure_legacy_instance_stopped()?;
        }
        let mut previous_plan_keys: Option<Vec<String>> = None;
        for _ in 0..MAX_QUARANTINE_ROUNDS {
            let detailed = inspection::inspect_root_detailed(
                &self.root,
                self.legacy_window_state.as_deref(),
            )?;
            if detailed.inspection.requires_recovery() {
                return Err(AppError::conflict("The data migration precheck found blockers"));
            }
            if detailed.quarantine.is_empty() {
                break;
            }
            let mut plan_keys = detailed
                .quarantine
                .iter()
                .map(|plan| plan.relative_path.to_string_lossy().replace('\\', "/"))
                .collect::<Vec<_>>();
            plan_keys.sort();
            plan_keys.dedup();
            if previous_plan_keys.as_deref() == Some(plan_keys.as_slice()) {
                break;
            }
            previous_plan_keys = Some(plan_keys);
            let summary = recovery::execute_quarantine(&self.root, &detailed.quarantine)?;
            let made_progress = summary.items.iter().any(|item| {
                std::fs::symlink_metadata(self.root.join(Path::new(&item.original_relative_path)))
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            });
            merge_recovery_summary(&mut recovery_summary, summary);
            if !made_progress {
                break;
            }
        }
        let current = inspection::inspect_root_detailed(
            &self.root,
            self.legacy_window_state.as_deref(),
        )?;
        let command_history_quarantine_pending = current
            .quarantine
            .iter()
            .any(|plan| plan.subsystem == DataMigrationSubsystem::CommandHistory);
        if current.inspection.readiness == DataMigrationReadiness::Current
            && !current.inspection.requires_recovery()
            && current.inspection.blockers.is_empty()
            && !current.inspection.recovery_pending
            && !command_history_quarantine_pending
            && has_sqlite_material(&self.root)
            && let Some(summary) = sqlite::heal_current_command_history_locked(&self.root)?
        {
            merge_recovery_summary(&mut recovery_summary, summary);
        }
        let mut report = transaction::apply_locked(
            &self.root,
            &self.legacy_window_state,
        )?;
        if let Some(apply_summary) = report.recovery_summary.take() {
            merge_recovery_summary(&mut recovery_summary, apply_summary);
        }
        let pending_backup = recovery::read_pending_backup_receipt(&self.root)?;
        if let Some(backup_directory_name) = pending_backup.as_deref() {
            merge_recovery_summary(
                &mut recovery_summary,
                StartupRecoverySummary {
                    previous_root_backup_name: Some(backup_directory_name.to_owned()),
                    ..StartupRecoverySummary::default()
                },
            );
        }
        report.recovery_summary = recovery_summary;
        if pending_backup.is_some() {
            recovery::clear_pending_backup_receipt(&self.root)?;
        }
        Ok(report)
    }

    fn lock_storage<'a>(
        &'a self,
        exclusive_lease: Option<&RootLease>,
    ) -> AppResult<StorageLock<'a>> {
        match exclusive_lease {
            Some(lease) => self.storage.lock_under_exclusive_lease(lease),
            None => self.storage.lock(),
        }
        .map_err(|_| AppError::infrastructure("The user data migration store lock is unavailable"))
    }

    fn validate_import_roots(&self, source_root: &Path) -> AppResult<PathBuf> {
        let source_metadata = std::fs::symlink_metadata(source_root)
            .map_err(|_| AppError::invalid("The import source does not exist or cannot be read"))?;
        if source_metadata.file_type().is_symlink() || !source_metadata.is_dir() {
            return Err(AppError::invalid("The import source must be a regular directory"));
        }
        let source = std::fs::canonicalize(source_root)
            .map_err(|_| AppError::invalid("The import source does not exist or cannot be read"))?;
        let target = std::fs::canonicalize(&self.root)
            .map_err(|_| AppError::invalid("The import target does not exist or cannot be read"))?;
        if source.starts_with(&target) || target.starts_with(&source) {
            return Err(AppError::invalid("The import source and target cannot be the same or contain each other"));
        }
        // Only the folder of Dustterm gets the present names, never a folder to import from.
        let old_marker = source.join(old_names::OLD_MARKER);
        let source_marker = if old_marker.exists() {
            marker::read_marker_file(&old_marker)?
        } else {
            marker::read_marker_detailed(&source)?
        };
        if source_marker.protected_unclassifiable {
            return Err(AppError::invalid("The format marker of the import source exceeds the safe read range"));
        }
        match source_marker.state {
            marker::MarkerRead::Missing | marker::MarkerRead::PreviousSupported(_) => {}
            marker::MarkerRead::Current => {
                return Err(AppError::invalid("The source already uses the current format; choose an old data root"));
            }
            marker::MarkerRead::Blocked(
                DataMigrationBlocker::FutureDataFormat { .. }
                | DataMigrationBlocker::FutureMigrationContract { .. },
            ) => {
                return Err(AppError::invalid("The data format of the import source is not supported"));
            }
            marker::MarkerRead::Blocked(_) => {}
        }
        let source_inspection =
            inspection::inspect_root(&source, None)?;
        if source_inspection.requires_recovery() || source_inspection.recovery_pending {
            return Err(AppError::conflict("The import source needs its old transaction recovered first"));
        }
        let current = inspection::inspect_current_fast_path(&self.root)?
            .ok_or_else(|| AppError::invalid("The import target is not initialized in the current format"))?;
        if current.readiness != DataMigrationReadiness::Current || current.recovery_pending {
            return Err(AppError::conflict("The import target must finish its current migration or recovery first"));
        }
        let target_recovery = crate::configuration::inspect_current_configuration(&self.root);
        if target_recovery.mode != dustterm_domain::preferences::ConfigurationMode::ReadWrite {
            return Err(AppError::conflict("The import target configuration must be recovered first"));
        }
        Ok(source)
    }

    /// Only frozen guide edits may use this current-contract branch; recheck readiness under the
    /// shared root lock so a stale read cannot overwrite user edits or bypass pending recovery.
    fn migrate_current_guide_only(
        &self,
        exclusive_lease: Option<&RootLease>,
    ) -> AppResult<Option<DataMigrationReport>> {
        let guide_plan = match configuration::plan_current_config_guide_edit(&self.root) {
            Ok(plan) => plan,
            Err(error) => {
                tracing::warn!(
                    error_code = error.public_code().as_str(),
                    message = error.public_message(),
                    "Planning the configuration guide failed; it was skipped"
                );
                return Ok(Some(already_current_report()));
            }
        };
        if guide_plan.is_none() {
            return Ok(Some(already_current_report()));
        }

        let _storage_guard = self.lock_storage(exclusive_lease)?;
        ensure_migration_root_precheck(&self.root)?;
        if recovery::has_staging_intents(&self.root)? {
            return Ok(None);
        }
        let Some(current) = inspection::inspect_current_fast_path(&self.root)? else {
            return Ok(None);
        };
        if current.requires_recovery() {
            return Err(AppError::conflict("The data migration precheck found blockers"));
        }
        if current.readiness != DataMigrationReadiness::Current
            || current.recovery_pending
            || !current.issues.is_empty()
            || !current.blockers.is_empty()
        {
            return Ok(None);
        }

        let guide_edit = match configuration::plan_current_config_guide_edit(&self.root) {
            Ok(Some(edit)) => edit,
            Ok(None) => return Ok(Some(already_current_report())),
            Err(error) => {
                tracing::warn!(
                    error_code = error.public_code().as_str(),
                    message = error.public_message(),
                    "Planning the configuration guide failed; it was skipped"
                );
                return Ok(Some(already_current_report()));
            }
        };
        transaction::apply_current_guide_locked(&self.root, guide_edit).map(Some)
    }
}

fn merge_recovery_summary(
    target: &mut Option<StartupRecoverySummary>,
    next: StartupRecoverySummary,
) {
    if next.is_empty() {
        return;
    }
    match target {
        None => *target = Some(next),
        Some(existing) => {
            let existing_dir = existing.recovery_dir_relative_path.clone();
            let next_dir = next.recovery_dir_relative_path.clone();
            existing.items.extend(next.items);
            existing.recovery_dir_relative_path = match (existing_dir, next_dir) {
                (Some(left), Some(right)) if left != right => {
                    Some(recovery::RECOVERY_DIRECTORY.to_owned())
                }
                (Some(left), _) => Some(left),
                (None, right) => right,
            };
            existing.isolated_workspace |= next.isolated_workspace;
            if next.previous_root_backup_name.is_some() {
                existing.previous_root_backup_name = next.previous_root_backup_name;
            }
        }
    }
}

fn ensure_migration_root_precheck(root: &Path) -> AppResult<()> {
    let metadata = match std::fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(AppError::conflict("The physical boundary of the user data root could not be confirmed")),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(AppError::conflict("The user data root is not a regular directory"));
    }
    let details = marker::read_marker_detailed(root)?;
    let future = matches!(
        &details.state,
        marker::MarkerRead::Blocked(
            DataMigrationBlocker::FutureDataFormat { .. }
                | DataMigrationBlocker::FutureMigrationContract { .. }
        )
    );
    if details.protected_unclassifiable || future {
        return Err(AppError::conflict("A protected or newer-format data root must not be migrated"));
    }
    Ok(())
}

fn has_sqlite_material(root: &Path) -> bool {
    [
        "data/command.sqlite",
        "data/command.sqlite-wal",
        "data/command.sqlite-shm",
    ]
    .into_iter()
    .any(
        |relative| match std::fs::symlink_metadata(root.join(relative)) {
            Ok(_) => true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => true,
        },
    )
}

fn already_current_report() -> DataMigrationReport {
    DataMigrationReport {
        outcome: DataMigrationOutcome::AlreadyCurrent,
        changed_file_count: 0,
        resumed: false,
        backup_relative_path: None,
        backup_relative_paths: Vec::new(),
        recovery_summary: None,
    }
}
