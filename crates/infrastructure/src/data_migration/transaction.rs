//! Migration transaction: short lock, compare and write, read back, marker last.

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use dustterm_application::{
    AppError, AppResult,
    data_migration::{
        DataMigrationInspection, DataMigrationOutcome, DataMigrationReadiness, DataMigrationReport,
    },
};
use uuid::Uuid;

use crate::storage::{AtomicCommitError, CommitMode, commit_staged_file};

use super::{
    FileEdit, inspection,
    journal::{self, FileJournalEntry, JournalState, MigrationJournal},
    marker, operational_state, recovery, sqlite,
    workspace::outcome::{PlannerCompletion, PlannerOutcome},
};

pub(super) fn inspect_journals(root: &Path) -> AppResult<journal::JournalScan> {
    journal::inspect_journals(root)
}

pub(super) fn inspect_active_journals(root: &Path) -> AppResult<journal::JournalScan> {
    journal::inspect_active_journals(root)
}

pub(super) fn apply_locked(
    root: &Path,
    legacy_window_state: &Option<PathBuf>,
) -> AppResult<DataMigrationReport> {
    apply_locked_with_planner_fault(root, legacy_window_state, &|_: &'static str| {
        None
    })
}

fn apply_locked_with_planner_fault<F>(
    root: &Path,
    legacy_window_state: &Option<PathBuf>,
    fault: &F,
) -> AppResult<DataMigrationReport>
where
    F: Fn(&'static str) -> Option<AppError> + ?Sized,
{
    let mut inspection_result =
        inspection::inspect_root(root, legacy_window_state.as_deref())?;
    if inspection_result.requires_recovery() {
        return Err(AppError::conflict("The data migration precheck found blockers"));
    }
    if inspection_result.readiness == DataMigrationReadiness::Current
        && !inspection_result.recovery_pending
    {
        let current_report = match super::configuration::plan_current_config_guide_edit(root) {
            Ok(Some(guide_edit)) => apply_current_guide_locked(root, guide_edit)?,
            Ok(None) => report(DataMigrationOutcome::AlreadyCurrent, 0, false, None),
            Err(error) => {
                tracing::warn!(
                    error_code = error.public_code().as_str(),
                    message = error.public_message(),
                    "Planning the configuration guide failed; it was skipped"
                );
                report(DataMigrationOutcome::AlreadyCurrent, 0, false, None)
            }
        };
        return with_retained_backups(root, current_report);
    }

    const MAX_MAINTENANCE_ROUNDS: usize = 8;

    let original_readiness = inspection_result.readiness;
    let mut accumulated = report(DataMigrationOutcome::AlreadyCurrent, 0, false, None);
    let mut previous_committed = None;
    let mut maintenance_rounds = 0usize;

    loop {
        if let Some(mut active) = journal::read_active_journal(root)? {
            if active.state != JournalState::Committed {
                let changed = changed_file_count(&active) + usize::from(active.sqlite.is_some());
                let backup = backup_relative_path(&active.operation_id);
                resume_journal(root, active.clone())?;
                active.state = JournalState::Committed;
                absorb_report(
                    &mut accumulated,
                    report(DataMigrationOutcome::Resumed, changed, true, Some(backup)),
                );
            }
            inspection_result =
                inspection::inspect_root(root, legacy_window_state.as_deref())?;
            if inspection_result.requires_recovery() {
                return Err(AppError::conflict("The old migration was recovered, but the new contract precheck still found blockers"));
            }
            if inspection_result.readiness == DataMigrationReadiness::Current
                && !inspection_result.recovery_pending
            {
                if accumulated.resumed {
                    accumulated.outcome = DataMigrationOutcome::Resumed;
                }
                return with_retained_backups(root, accumulated);
            }
            journal::archive_committed_journal(root, &active)?;
            let previous_backup = backup_relative_path(&active.operation_id);
            if !accumulated.backup_relative_paths.contains(&previous_backup) {
                accumulated.backup_relative_paths.push(previous_backup);
            }
            previous_committed = Some(active);
        }

        let plan = inspection::collect_plan_detailed_with(
            root,
            legacy_window_state.as_deref(),
            inspection_result.migration_contract,
            fault,
        )
        .map_err(|blocker| {
            tracing::warn!(?blocker, "The key migration plan cannot run safely; the original files were kept");
            AppError::conflict("The user data does not meet the current migration rules")
        })?;
        if !plan.quarantine.is_empty() {
            maintenance_rounds += 1;
            if maintenance_rounds > MAX_MAINTENANCE_ROUNDS {
                return Err(AppError::outcome_unknown("The migration isolation plan could not settle"));
            }
            let summary = recovery::execute_quarantine(root, &plan.quarantine)?;
            absorb_report(
                &mut accumulated,
                DataMigrationReport {
                    recovery_summary: Some(summary),
                    ..report(DataMigrationOutcome::AlreadyCurrent, 0, false, None)
                },
            );
            inspection_result =
                inspection::inspect_root(root, legacy_window_state.as_deref())?;
            continue;
        }

        if plan.completion == PlannerCompletion::Deferred {
            return Err(AppError::conflict(
                "A key migration planner has not settled; the old format marker was kept and you can retry",
            ));
        }

        inspection::validate_edits(root, &plan.edits).map_err(|blocker| {
            tracing::warn!(?blocker, "A linked migration edit changed before the commit");
            AppError::conflict("A migration file path or its original content changed")
        })?;

        let migrated = apply_new_transaction_with_plan(
            root,
            inspection_result,
            plan,
            previous_committed.as_ref(),
        )?;
        let final_inspection =
            inspection::inspect_root_detailed(root, legacy_window_state.as_deref())?;
        if final_inspection.inspection.readiness != DataMigrationReadiness::Current
            || final_inspection.inspection.recovery_pending
            || final_inspection.inspection.requires_recovery()
            || !final_inspection.quarantine.is_empty()
        {
            return Err(AppError::outcome_unknown("After the migration commit the full current contract was not reached"));
        }
        let final_outcome =
            if original_readiness == DataMigrationReadiness::Fresh && !accumulated.resumed {
                DataMigrationOutcome::Initialized
            } else {
                migrated.outcome
            };
        let mut combined = accumulated;
        absorb_report(&mut combined, migrated);
        combined.outcome = if combined.resumed {
            DataMigrationOutcome::Resumed
        } else {
            final_outcome
        };
        return with_retained_backups(root, combined);
    }
}

fn absorb_report(target: &mut DataMigrationReport, next: DataMigrationReport) {
    target.changed_file_count += next.changed_file_count;
    target.resumed |= next.resumed;
    if let Some(path) = next.backup_relative_path {
        if !target.backup_relative_paths.contains(&path) {
            target.backup_relative_paths.push(path.clone());
        }
        target.backup_relative_path = Some(path);
    }
    for path in next.backup_relative_paths {
        if !target.backup_relative_paths.contains(&path) {
            target.backup_relative_paths.push(path);
        }
    }
    if let Some(summary) = next.recovery_summary {
        super::merge_recovery_summary(&mut target.recovery_summary, summary);
    }
}

fn with_retained_backups(
    root: &Path,
    mut report: DataMigrationReport,
) -> AppResult<DataMigrationReport> {
    let scan = journal::inspect_journals(root)?;
    if !scan.blockers.is_empty() || scan.recovery_pending || scan.has_root_protected() {
        return Err(AppError::outcome_unknown("The recovery data state is inconsistent after the migration"));
    }
    let mut retained = Vec::new();
    for path in report.backup_relative_paths {
        if !retained.contains(&path) {
            retained.push(path);
        }
    }
    if let Some(path) = report.backup_relative_path.as_ref() {
        retained.retain(|retained| retained != path);
        retained.push(path.clone());
    }
    for id in &scan.archived_operation_ids {
        let path = backup_relative_path(id);
        if !retained.contains(&path) {
            retained.push(path);
        }
    }
    report.backup_relative_paths = retained;
    Ok(report)
}

#[allow(dead_code)]
fn apply_new_transaction(
    root: &Path,
    legacy_window_state: &Option<PathBuf>,
    inspection_result: DataMigrationInspection,
    previous_committed: Option<&MigrationJournal>,
) -> AppResult<DataMigrationReport> {
    let plan = inspection::collect_plan_detailed(
        root,
        legacy_window_state.as_deref(),
        inspection_result.migration_contract,
    )
    .map_err(|blocker| {
        tracing::warn!(?blocker, "The key migration plan cannot run safely; the original files were kept");
        AppError::conflict("The user data does not meet the current migration rules")
    })?;
    apply_new_transaction_with_plan(root, inspection_result, plan, previous_committed)
}

fn apply_new_transaction_with_plan(
    root: &Path,
    inspection_result: DataMigrationInspection,
    plan: PlannerOutcome,
    previous_committed: Option<&MigrationJournal>,
) -> AppResult<DataMigrationReport> {
    if plan.completion != PlannerCompletion::Complete || !plan.quarantine.is_empty() {
        return Err(AppError::conflict("The migration plan has not settled; the final marker must not be committed"));
    }
    let mut edits = plan.edits;
    if inspection_result.readiness == DataMigrationReadiness::Fresh {
        match super::profile_hosts::plan_initial_profiles() {
            Ok(profiles) => edits.extend(profiles),
            Err(error) => {
                tracing::warn!(
                    error_code = error.public_code().as_str(),
                    message = error.public_message(),
                    "Planning the initial profile failed; it was skipped"
                );
            }
        }
    }
    inspection::validate_edits(root, &edits)
        .map_err(|_| AppError::conflict("A migration file path or its original content changed"))?;
    edits.retain(|edit| {
        edit.before.as_deref() != Some(edit.after.as_slice())
            || edit.relative_path.starts_with("profiles")
            || edit.relative_path == Path::new(operational_state::LEGACY_FORWARDS)
            || edit.relative_path == Path::new("data/port-forwards/definitions.json")
    });
    let marker_before = marker_before_upgrade(root)?;

    let operation_id = Uuid::new_v4().to_string();
    let operation_dir = journal::operation_directory(root, &operation_id);
    journal::ensure_directory(root, &operation_dir)?;
    secure_operation_directory(root, &operation_dir)?;
    let prepared_sqlite = match sqlite::prepare(root, &operation_dir) {
        Ok(prepared) => prepared,
        Err(error) => {
            cleanup_unpublished_operation(root, &operation_id);
            return Err(error);
        }
    };
    edits.push(FileEdit {
        relative_path: PathBuf::from(marker::MARKER_FILE_NAME),
        before: marker_before,
        after: marker::current_marker_bytes(),
    });
    let outcome = match inspection_result.readiness {
        DataMigrationReadiness::Fresh => DataMigrationOutcome::Initialized,
        DataMigrationReadiness::Current
        | DataMigrationReadiness::Legacy
        | DataMigrationReadiness::Blocked => DataMigrationOutcome::Migrated,
    };
    let mut report = apply_prepared_transaction(
        root,
        &operation_id,
        edits,
        prepared_sqlite.journal,
        prepared_sqlite.changed,
        outcome,
        previous_committed,
    )?;
    report.recovery_summary = prepared_sqlite.recovery_summary;
    Ok(report)
}

/// A current-contract guide correction uses the same journal, backup, CAS and recovery path while
/// supplying only its frozen guide edit and a same-value marker CAS sentinel.
pub(super) fn apply_current_guide_locked(
    root: &Path,
    guide_edit: FileEdit,
) -> AppResult<DataMigrationReport> {
    match apply_current_guide_locked_inner(root, guide_edit) {
        Ok(report) => Ok(report),
        Err(GuideApplyError::BeforePublish(error)) => {
            tracing::warn!(
                error_code = error.public_code().as_str(),
                message = error.public_message(),
                "Updating the configuration guide before publishing failed; it was skipped"
            );
            Ok(report(DataMigrationOutcome::AlreadyCurrent, 0, false, None))
        }
        Err(GuideApplyError::Published(error) | GuideApplyError::Fatal(error)) => Err(error),
    }
}

#[derive(Debug)]
enum GuideApplyError {
    BeforePublish(AppError),
    Published(AppError),
    Fatal(AppError),
}

fn apply_current_guide_locked_inner(
    root: &Path,
    guide_edit: FileEdit,
) -> Result<DataMigrationReport, GuideApplyError> {
    apply_current_guide_locked_inner_with_fault(root, guide_edit, || Ok(()))
}

fn apply_current_guide_locked_inner_with_fault(
    root: &Path,
    guide_edit: FileEdit,
    mut fault: impl FnMut() -> AppResult<()>,
) -> Result<DataMigrationReport, GuideApplyError> {
    if guide_edit.relative_path != Path::new("dustterm-config.md")
        || guide_edit.before.is_none()
        || guide_edit.after != crate::configuration::managed_config_guide()
    {
        return Err(GuideApplyError::Fatal(AppError::conflict(
            "The format guide edit does not match the frozen plan",
        )));
    }
    let marker_before = fs::read(root.join(marker::MARKER_FILE_NAME)).map_err(|source| {
        GuideApplyError::BeforePublish(AppError::infrastructure_with_source(
            "Reading the current format marker failed",
            source,
        ))
    })?;
    let marker_state =
        marker::classify_marker_bytes(&marker_before).map_err(GuideApplyError::BeforePublish)?;
    if !matches!(marker_state, marker::MarkerRead::Current) {
        return Err(GuideApplyError::Fatal(AppError::conflict(
            "The format marker changed while the guide update was being prepared",
        )));
    }
    let edits = vec![
        guide_edit,
        FileEdit {
            relative_path: PathBuf::from(marker::MARKER_FILE_NAME),
            before: Some(marker_before.clone()),
            after: marker_before,
        },
    ];
    inspection::validate_edits(root, &edits).map_err(|_| {
        GuideApplyError::Fatal(AppError::conflict("The format guide or marker changed after the precheck"))
    })?;

    let previous_committed =
        match journal::read_active_journal(root).map_err(GuideApplyError::Published)? {
            Some(active) if active.state == JournalState::Committed => {
                journal::archive_committed_journal(root, &active)
                    .map_err(GuideApplyError::Published)?;
                Some(active)
            }
            Some(_) => {
                return Err(GuideApplyError::Fatal(AppError::conflict(
                    "The current format still has a migration transaction to recover",
                )));
            }
            None => None,
        };
    let operation_id = Uuid::new_v4().to_string();
    let operation_dir = journal::operation_directory(root, &operation_id);
    if let Err(error) = journal::ensure_directory(root, &operation_dir)
        .and_then(|()| secure_operation_directory(root, &operation_dir))
    {
        cleanup_unpublished_operation(root, &operation_id);
        return Err(GuideApplyError::BeforePublish(error));
    }
    let journal = match prepare_file_journal(root, &operation_id, edits, None) {
        Ok(journal) => journal,
        Err(error) => {
            cleanup_unpublished_operation(root, &operation_id);
            return Err(GuideApplyError::BeforePublish(error));
        }
    };
    let changed = changed_file_count(&journal);
    let publish = match previous_committed.as_ref() {
        Some(previous) => journal::replace_archived_journal(root, previous, &journal),
        None => journal::write_journal(root, &journal, true),
    };
    if let Err(error) = publish {
        let published = previous_committed.is_some()
            || matches!(error, AppError::OutcomeUnknown { .. })
            || match journal::read_active_journal(root) {
                Ok(Some(active)) => {
                    active.operation_id == journal.operation_id
                        && serde_json::to_vec(&active).ok() == serde_json::to_vec(&journal).ok()
                }
                Ok(None) => false,
                Err(_) => true,
            };
        if published {
            return Err(GuideApplyError::Published(error));
        }
        cleanup_unpublished_operation(root, &operation_id);
        return Err(GuideApplyError::BeforePublish(error));
    }

    fault().map_err(GuideApplyError::Published)?;
    resume_journal(root, journal).map_err(GuideApplyError::Published)?;
    let report = report(
        DataMigrationOutcome::Migrated,
        changed,
        false,
        Some(backup_relative_path(&operation_id)),
    );
    with_retained_backups(root, report).map_err(GuideApplyError::Published)
}

pub(super) fn apply_current_profile_import_locked(
    root: &Path,
    mut edits: Vec<FileEdit>,
) -> AppResult<DataMigrationReport> {
    if edits.is_empty()
        || edits.len() >= 4096
        || edits
            .iter()
            .any(|edit| !is_profile_import_path(&edit.relative_path))
    {
        return Err(AppError::conflict("The profile import plan contains an unsupported target"));
    }
    inspection::validate_edits(root, &edits)
        .map_err(|_| AppError::conflict("The import target changed after the precheck"))?;
    let before = fs::read(root.join(marker::MARKER_FILE_NAME))
        .map_err(|source| AppError::infrastructure_with_source("Reading the current format marker failed", source))?;
    if !matches!(
        marker::classify_marker_bytes(&before)?,
        marker::MarkerRead::Current
    ) {
        return Err(AppError::conflict("The format marker changed; the import did not rewrite the file"));
    }
    edits.push(FileEdit {
        relative_path: PathBuf::from(marker::MARKER_FILE_NAME),
        before: Some(before.clone()),
        after: before,
    });
    let previous_committed = match journal::read_active_journal(root)? {
        Some(active) if active.state == JournalState::Committed => {
            journal::archive_committed_journal(root, &active)?;
            Some(active)
        }
        Some(_) => return Err(AppError::conflict("An existing migration transaction must be recovered first")),
        None => None,
    };
    let operation_id = Uuid::new_v4().to_string();
    let operation_dir = journal::operation_directory(root, &operation_id);
    journal::ensure_directory(root, &operation_dir)?;
    secure_operation_directory(root, &operation_dir)?;
    let report = apply_prepared_transaction(
        root,
        &operation_id,
        edits,
        None,
        false,
        DataMigrationOutcome::Migrated,
        previous_committed.as_ref(),
    )?;
    with_retained_backups(root, report)
}

fn is_profile_import_path(path: &Path) -> bool {
    if path == Path::new("hosts/groups.toml")
        || path == Path::new("secrets/vault.toml")
        || path == Path::new("secrets/vault-key.toml")
    {
        return true;
    }
    let mut components = path.components();
    matches!(components.next(), Some(Component::Normal(name)) if name == "profiles" || name == "hosts")
        && matches!(components.next(), Some(Component::Normal(name)) if Path::new(name).extension().is_some_and(|extension| extension == "toml"))
        && components.next().is_none()
}

/// Commit a caller-supplied, already planned edit set through the single durable journal engine.
fn apply_prepared_transaction(
    root: &Path,
    operation_id: &str,
    edits: Vec<FileEdit>,
    sqlite_entry: Option<sqlite::SqliteJournalEntry>,
    sqlite_changed: bool,
    outcome: DataMigrationOutcome,
    previous_committed: Option<&MigrationJournal>,
) -> AppResult<DataMigrationReport> {
    let journal = match prepare_file_journal(root, operation_id, edits, sqlite_entry) {
        Ok(journal) => journal,
        Err(error) => {
            cleanup_unpublished_operation(root, operation_id);
            return Err(error);
        }
    };
    let publish = match previous_committed {
        Some(previous) => journal::replace_archived_journal(root, previous, &journal),
        None => journal::write_journal(root, &journal, true),
    };
    if let Err(error) = publish {
        return Err(handle_journal_publish_error(root, operation_id, error));
    }

    let changed = changed_file_count(&journal) + usize::from(sqlite_changed);
    resume_journal(root, journal)?;
    Ok(report(
        outcome,
        changed,
        false,
        Some(backup_relative_path(operation_id)),
    ))
}

fn changed_file_count(journal: &MigrationJournal) -> usize {
    journal
        .files
        .iter()
        .filter(|entry| entry.before_sha256.as_deref() != Some(entry.after_sha256.as_str()))
        .count()
}

fn marker_before_upgrade(root: &Path) -> AppResult<Option<Vec<u8>>> {
    match marker::read_marker(root)? {
        marker::MarkerRead::Missing => Ok(None),
        marker::MarkerRead::PreviousSupported(_) => fs::read(root.join(marker::MARKER_FILE_NAME))
            .map(Some)
            .map_err(|source| AppError::infrastructure_with_source("Reading the old format marker failed", source)),
        marker::MarkerRead::Current | marker::MarkerRead::Blocked(_) => {
            Err(AppError::conflict("The format marker changed while the migration was being prepared"))
        }
    }
}

fn prepare_file_journal(
    root: &Path,
    operation_id: &str,
    edits: Vec<FileEdit>,
    sqlite_entry: Option<sqlite::SqliteJournalEntry>,
) -> AppResult<MigrationJournal> {
    let same_value_current_marker = |edit: &FileEdit| -> bool {
        edit.relative_path == Path::new(marker::MARKER_FILE_NAME)
            && edit.before.is_some()
            && edit.before.as_deref() == Some(edit.after.as_slice())
            && edit.before.as_deref().is_some_and(|bytes| {
                matches!(
                    marker::classify_marker_bytes(bytes),
                    Ok(marker::MarkerRead::Current)
                )
            })
    };
    let current_guide_transaction = if sqlite_entry.is_none() && edits.len() == 2 {
        let guide_edit = edits
            .iter()
            .find(|edit| edit.relative_path == Path::new("dustterm-config.md"));
        let marker_edit = edits
            .iter()
            .find(|edit| edit.relative_path == Path::new(marker::MARKER_FILE_NAME));
        match (
            guide_edit,
            marker_edit,
            super::configuration::plan_current_config_guide_edit(root)?,
        ) {
            (Some(guide_edit), Some(marker_edit), Some(planned)) => {
                guide_edit.before.as_deref() == planned.before.as_deref()
                    && guide_edit.after.as_slice() == planned.after.as_slice()
                    && same_value_current_marker(marker_edit)
            }
            _ => false,
        }
    } else {
        false
    };
    let current_profile_import = sqlite_entry.is_none()
        && edits
            .iter()
            .any(|edit| is_profile_import_path(&edit.relative_path))
        && edits.iter().all(|edit| {
            is_profile_import_path(&edit.relative_path)
                || edit.relative_path == Path::new(marker::MARKER_FILE_NAME)
        })
        && edits
            .iter()
            .find(|edit| edit.relative_path == Path::new(marker::MARKER_FILE_NAME))
            .is_some_and(same_value_current_marker);
    let operation_dir = journal::operation_directory(root, operation_id);
    let mut entries = Vec::with_capacity(edits.len());
    for edit in edits {
        let entry = journal::file_entry(&edit);
        let supported_marker_before = match edit.before.as_deref() {
            None => true,
            Some(bytes) => {
                matches!(
                    marker::classify_marker_bytes(bytes),
                    Ok(marker::MarkerRead::PreviousSupported(_))
                ) || (current_guide_transaction || current_profile_import)
                    && same_value_current_marker(&edit)
            }
        };
        if !journal::is_managed_path(&entry.relative_path)
            || entry.relative_path == marker::MARKER_FILE_NAME && !supported_marker_before
        {
            return Err(AppError::conflict("The migration planner returned an unsafe file path"));
        }
        ensure_file_state(root, &entry, false)?;
        let stage = staged_path(&operation_dir, &entry.relative_path)?;
        journal::write_new_file(root, &stage, &edit.after)?;
        if let Some(before) = edit.before.as_deref() {
            let backup = backup_path(&operation_dir, &entry.relative_path)?;
            journal::write_new_file(root, &backup, before)?;
        }
        entries.push(entry);
    }
    entries.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    if let Some(index) = entries
        .iter()
        .position(|entry| entry.relative_path == marker::MARKER_FILE_NAME)
    {
        let marker_entry = entries.remove(index);
        entries.push(marker_entry);
    }
    let journal = MigrationJournal {
        schema_version: 1,
        operation_id: operation_id.to_owned(),
        state: JournalState::Prepared,
        files: entries,
        sqlite: sqlite_entry,
    };
    if !journal::validate_journal(&journal) {
        return Err(AppError::conflict("The transaction digest produced by the migration planner is invalid"));
    }
    Ok(journal)
}

fn resume_journal(root: &Path, mut journal_value: MigrationJournal) -> AppResult<()> {
    resume_journal_with_hook(root, &mut journal_value, |_| Ok(()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FaultPoint {
    BeforeSqliteCommit,
    AfterSqliteCommit,
    AfterManagedPending(usize),
    AfterManagedFile(usize),
    AfterManagedReadback,
    AfterMarkerCommit,
}

fn resume_journal_with_hook(
    root: &Path,
    journal_value: &mut MigrationJournal,
    mut fault: impl FnMut(FaultPoint) -> AppResult<()>,
) -> AppResult<()> {
    if !journal::validate_journal(journal_value) {
        return Err(AppError::conflict("The migration journal cannot be recovered safely"));
    }
    let operation_dir = journal::operation_directory(root, &journal_value.operation_id);
    journal::require_operation_directory(root, &journal_value.operation_id)?;
    secure_operation_directory(root, &operation_dir)?;
    verify_marker_before(root, &operation_dir, journal_value)?;
    if journal_value.state == JournalState::Committed {
        return verify_committed_journal(root, &operation_dir, journal_value);
    }
    if journal_value.state == JournalState::Prepared {
        journal_value.state = JournalState::Committing;
        journal::write_journal(root, journal_value, false)?;
    }
    fault(FaultPoint::BeforeSqliteCommit)?;

    if let Some(sqlite_entry) = journal_value.sqlite.as_ref() {
        match sqlite::inspect_entry(root, &operation_dir, sqlite_entry)? {
            sqlite::SqliteRecoveryState::Committed => {
                sqlite::verify_committed(root, &operation_dir, sqlite_entry)?
            }
            sqlite::SqliteRecoveryState::Prepared
            | sqlite::SqliteRecoveryState::CommitInterrupted => {
                sqlite::apply(root, &operation_dir, sqlite_entry)?;
                sqlite::verify_committed(root, &operation_dir, sqlite_entry)?;
            }
        }
    }
    fault(FaultPoint::AfterSqliteCommit)?;

    for (index, entry) in journal_value.files[..journal_value.files.len() - 1]
        .iter()
        .enumerate()
    {
        apply_file_entry(
            root,
            &operation_dir,
            &journal_value.operation_id,
            index,
            entry,
            &mut fault,
        )?;
        fault(FaultPoint::AfterManagedFile(index))?;
    }
    verify_files_before_marker(root, &operation_dir, journal_value)?;
    fault(FaultPoint::AfterManagedReadback)?;
    let marker_index = journal_value.files.len() - 1;
    apply_file_entry(
        root,
        &operation_dir,
        &journal_value.operation_id,
        marker_index,
        &journal_value.files[marker_index],
        &mut fault,
    )?;
    if !marker_matches_journal(root, journal_value)? {
        return Err(AppError::outcome_unknown("Reading back the committed migration format marker failed"));
    }
    fault(FaultPoint::AfterMarkerCommit)?;
    journal_value.state = JournalState::Committed;
    journal::write_journal(root, journal_value, false)
}

fn verify_committed_journal(
    root: &Path,
    operation_dir: &Path,
    journal_value: &MigrationJournal,
) -> AppResult<()> {
    if !marker_matches_journal(root, journal_value)? {
        return Err(AppError::conflict(
            "The committed migration journal does not match the data format marker",
        ));
    }
    for entry in &journal_value.files {
        let target = checked_target_path(root, &entry.relative_path)?;
        if file_hash_or_missing(&target)?.as_deref() != Some(entry.after_sha256.as_str()) {
            return Err(AppError::conflict("The committed migration files do not match the journal digest"));
        }
    }
    if let Some(entry) = journal_value.sqlite.as_ref() {
        sqlite::verify_committed(root, operation_dir, entry)?;
    }
    Ok(())
}

fn marker_matches_journal(root: &Path, journal_value: &MigrationJournal) -> AppResult<bool> {
    let Some(entry) = journal_value.files.last() else {
        return Ok(false);
    };
    let state = marker::read_marker(root)?;
    if !matches!(
        state,
        marker::MarkerRead::Current | marker::MarkerRead::PreviousSupported(_)
    ) {
        return Ok(false);
    }
    let target = checked_target_path(root, marker::MARKER_FILE_NAME)?;
    Ok(file_hash_or_missing(&target)?.as_deref() == Some(entry.after_sha256.as_str()))
}

fn verify_marker_before(
    root: &Path,
    operation_dir: &Path,
    journal_value: &MigrationJournal,
) -> AppResult<()> {
    let Some(entry) = journal_value.files.last() else {
        return Err(AppError::conflict("The migration journal has no format marker"));
    };
    if entry.before_sha256.is_none() {
        return Ok(());
    }
    ensure_backup(root, operation_dir, entry)?;
    let bytes = fs::read(backup_path(operation_dir, marker::MARKER_FILE_NAME)?)
        .map_err(|source| AppError::infrastructure_with_source("Reading the old format marker backup failed", source))?;
    let marker_state = marker::classify_marker_bytes(&bytes)?;
    let current_guide_hash = journal::sha256(&crate::configuration::managed_config_guide());
    let guide_entry = journal_value
        .files
        .iter()
        .find(|candidate| candidate.relative_path == "dustterm-config.md");
    let same_value_current = matches!(&marker_state, marker::MarkerRead::Current)
        && entry.before_sha256.as_deref() == Some(entry.after_sha256.as_str());
    let same_current_guide_transaction = same_value_current
        && journal_value.sqlite.is_none()
        && journal_value.files.len() == 2
        && guide_entry.is_some_and(|guide| {
            guide.before_sha256.is_some()
                && guide.before_sha256.as_deref() != Some(guide.after_sha256.as_str())
                && guide.after_sha256 == current_guide_hash
        });
    let same_current_profile_import = same_value_current
        && journal_value.sqlite.is_none()
        && journal_value
            .files
            .iter()
            .any(|candidate| is_profile_import_path(Path::new(&candidate.relative_path)))
        && journal_value.files.iter().all(|candidate| {
            candidate.relative_path == marker::MARKER_FILE_NAME
                || is_profile_import_path(Path::new(&candidate.relative_path))
        });
    let frozen_guide_backup = if let Some(guide) =
        guide_entry.filter(|_| same_current_guide_transaction)
    {
        ensure_backup(root, operation_dir, guide)?;
        let guide_before = fs::read(backup_path(operation_dir, &guide.relative_path)?)
            .map_err(|source| AppError::infrastructure_with_source("Reading the old guide backup failed", source))?;
        super::configuration::is_outdated_config_guide(&guide_before)
    } else {
        false
    };
    if !matches!(&marker_state, marker::MarkerRead::PreviousSupported(_))
        && !frozen_guide_backup
        && !same_current_profile_import
    {
        return Err(AppError::conflict("The before value of the format marker is not the supported previous contract"));
    }
    Ok(())
}

fn apply_file_entry(
    root: &Path,
    operation_dir: &Path,
    operation_id: &str,
    index: usize,
    entry: &FileJournalEntry,
    fault: &mut impl FnMut(FaultPoint) -> AppResult<()>,
) -> AppResult<()> {
    let target = checked_target_path(root, &entry.relative_path)?;
    let stage = staged_path(operation_dir, &entry.relative_path)?;
    let pending = pending_path(&target, operation_id, index)?;
    journal::ensure_directory(
        root,
        target
            .parent()
            .ok_or_else(|| AppError::invalid("The migration target has no parent directory"))?,
    )?;
    if entry.relative_path == "secrets/vault-key.toml" {
        crate::vault::profile_migration::secure_directory(&root.join("secrets"))
            .map_err(|source| AppError::infrastructure_with_source("Protecting the credential directory failed", source))?;
    }

    let current = file_hash_or_missing(&target)?;
    if current.as_deref() == Some(entry.after_sha256.as_str()) {
        if entry.relative_path == "secrets/vault-key.toml" {
            crate::vault::profile_migration::secure_file(&target).map_err(|source| {
                AppError::infrastructure_with_source("Protecting the credential key failed", source)
            })?;
        }
        if pending_hash(root, &target, &pending)?.is_some() {
            return Err(AppError::conflict("The migration pending file and its committed target both exist"));
        }
        return Ok(());
    }
    if current != entry.before_sha256 {
        return Err(AppError::conflict(
            "The migration target content matches neither before nor after in the journal",
        ));
    }
    ensure_backup(root, operation_dir, entry)?;

    if pending_hash(root, &target, &pending)?.is_none() {
        let staged_hash = private_file_hash(root, operation_dir, &stage)?;
        if staged_hash.as_deref() != Some(entry.after_sha256.as_str()) {
            return Err(AppError::conflict("The migration staging is missing or its digest does not match"));
        }
        match commit_staged_file(&stage, &pending, CommitMode::MoveStagedNoReplace) {
            Ok(()) => {}
            Err(AtomicCommitError::CommitUnknown(source)) => {
                if pending_hash(root, &target, &pending)?.as_deref()
                    != Some(entry.after_sha256.as_str())
                {
                    return Err(AppError::outcome_unknown_with_source(
                        "The result of moving the migration pending file is unknown",
                        source,
                    ));
                }
            }
            Err(AtomicCommitError::NotCommitted(source)) => {
                return Err(AppError::infrastructure_with_source(
                    "Preparing the migration pending file failed",
                    source,
                ));
            }
        }
    } else if private_file_hash(root, operation_dir, &stage)?.is_some() {
        return Err(AppError::conflict("The migration staging and pending files both exist"));
    }
    if pending_hash(root, &target, &pending)?.as_deref() != Some(entry.after_sha256.as_str()) {
        return Err(AppError::conflict("The migration pending content does not match the target digest"));
    }
    if entry.relative_path == "secrets/vault-key.toml" {
        crate::vault::profile_migration::secure_file(&pending)
            .map_err(|source| AppError::infrastructure_with_source("Protecting the pending key failed", source))?;
    }
    fault(FaultPoint::AfterManagedPending(index))?;
    if file_hash_or_missing(&target)? != entry.before_sha256 {
        return Err(AppError::conflict("The migration target changed before the atomic commit"));
    }
    let mode = if entry.before_sha256.is_some() {
        CommitMode::ReplaceExisting
    } else {
        CommitMode::MoveNoReplace
    };
    match commit_staged_file(&pending, &target, mode) {
        Ok(()) => {}
        Err(AtomicCommitError::CommitUnknown(source)) => {
            if file_hash_or_missing(&target)?.as_deref() != Some(entry.after_sha256.as_str()) {
                return Err(AppError::outcome_unknown_with_source(
                    "The result of the atomic migration file commit is unknown",
                    source,
                ));
            }
        }
        Err(AtomicCommitError::NotCommitted(source)) => {
            return Err(AppError::infrastructure_with_source(
                "Committing a migration file atomically failed",
                source,
            ));
        }
    }
    if file_hash_or_missing(&target)?.as_deref() != Some(entry.after_sha256.as_str()) {
        return Err(AppError::outcome_unknown("The digest read back after the migration file commit does not match"));
    }
    if entry.relative_path == "secrets/vault-key.toml" {
        crate::vault::profile_migration::secure_file(&target)
            .map_err(|source| AppError::infrastructure_with_source("Protecting the credential key failed", source))?;
    }
    Ok(())
}

fn secure_operation_directory(root: &Path, operation_dir: &Path) -> AppResult<()> {
    for directory in [
        root.join(journal::MIGRATION_DIRECTORY),
        operation_dir.to_path_buf(),
    ] {
        crate::vault::profile_migration::secure_directory(&directory)
            .map_err(|source| AppError::infrastructure_with_source("Protecting the migration directory failed", source))?;
    }
    Ok(())
}

fn verify_files_before_marker(
    root: &Path,
    operation_dir: &Path,
    journal_value: &MigrationJournal,
) -> AppResult<()> {
    for entry in &journal_value.files[..journal_value.files.len() - 1] {
        let target = checked_target_path(root, &entry.relative_path)?;
        if file_hash_or_missing(&target)?.as_deref() != Some(entry.after_sha256.as_str()) {
            return Err(AppError::outcome_unknown(
                "Reading back all migrated files failed; the format marker was not committed",
            ));
        }
        ensure_backup(root, operation_dir, entry)?;
    }
    if let Some(entry) = journal_value.sqlite.as_ref() {
        sqlite::verify_committed(root, operation_dir, entry)?;
    }
    Ok(())
}

fn ensure_backup(root: &Path, operation_dir: &Path, entry: &FileJournalEntry) -> AppResult<()> {
    let Some(expected) = entry.before_sha256.as_deref() else {
        return Ok(());
    };
    let backup = backup_path(operation_dir, &entry.relative_path)?;
    if private_file_hash(root, operation_dir, &backup)?.as_deref() != Some(expected) {
        return Err(AppError::conflict("The before backup of the migration is missing or its digest does not match"));
    }
    Ok(())
}

fn ensure_file_state(root: &Path, entry: &FileJournalEntry, allow_after: bool) -> AppResult<()> {
    let target = checked_target_path(root, &entry.relative_path)?;
    let current = file_hash_or_missing(&target)?;
    if current == entry.before_sha256
        || allow_after && current.as_deref() == Some(entry.after_sha256.as_str())
    {
        Ok(())
    } else {
        Err(AppError::conflict("A migration source file changed after the precheck"))
    }
}

fn checked_target_path(root: &Path, relative: &str) -> AppResult<PathBuf> {
    if !journal::is_managed_path(relative) {
        return Err(AppError::conflict("The migration target path is outside the managed range"));
    }
    let mut path = root.to_path_buf();
    let components = Path::new(relative).components().collect::<Vec<_>>();
    if fs::symlink_metadata(root)
        .map_err(|source| AppError::infrastructure_with_source("Checking the migration data root failed", source))?
        .file_type()
        .is_symlink()
    {
        return Err(AppError::conflict("The migration data root cannot be a link"));
    }
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(part) = component else {
            return Err(AppError::conflict("The migration target path contains a segment that is not plain"));
        };
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(AppError::conflict("The migration target path contains a symbolic link"));
            }
            Ok(metadata) if index + 1 == components.len() && !metadata.is_file() => {
                return Err(AppError::conflict("The migration target is not a regular file"));
            }
            Ok(metadata) if index + 1 != components.len() && !metadata.is_dir() => {
                return Err(AppError::conflict("The parent path of the migration target is not a directory"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Checking the migration target path failed",
                    source,
                ));
            }
        }
    }
    Ok(root.join(relative))
}

fn file_hash_or_missing(path: &Path) -> AppResult<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(AppError::conflict("A migration file path is not a regular file"))
        }
        Ok(_) => {
            let bytes = fs::read(path).map_err(|source| {
                AppError::infrastructure_with_source("Reading the migration file failed", source)
            })?;
            Ok(Some(journal::sha256(&bytes)))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(AppError::infrastructure_with_source(
            "Reading the migration file state failed",
            source,
        )),
    }
}

fn pending_hash(root: &Path, target: &Path, pending: &Path) -> AppResult<Option<String>> {
    if pending.parent() != target.parent() {
        return Err(AppError::conflict("The migration pending file and its target are not in the same directory"));
    }
    let relative = target
        .strip_prefix(root)
        .map_err(|_| AppError::conflict("The migration pending file leaves the data root"))?;
    let components = relative.components().collect::<Vec<_>>();
    let mut current = root.to_path_buf();
    for component in &components[..components.len().saturating_sub(1)] {
        let Component::Normal(part) = component else {
            return Err(AppError::conflict("The parent path of the migration pending file is invalid"));
        };
        current.push(part);
        let metadata = fs::symlink_metadata(&current).map_err(|source| {
            AppError::infrastructure_with_source("Checking the migration pending directory failed", source)
        })?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err(AppError::conflict("The parent path of the migration pending file contains a link or a non-directory"));
        }
    }
    file_hash_or_missing(pending)
}

fn private_file_hash(root: &Path, operation_dir: &Path, path: &Path) -> AppResult<Option<String>> {
    let root_metadata = fs::symlink_metadata(root).map_err(|source| {
        AppError::infrastructure_with_source("Checking the private migration data root failed", source)
    })?;
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return Err(AppError::conflict("The private migration data root is not a regular directory"));
    }
    let operation_relative = operation_dir
        .strip_prefix(root)
        .map_err(|_| AppError::conflict("The private migration directory leaves the data root"))?;
    let operation_parts = operation_relative.components().collect::<Vec<_>>();
    let [
        Component::Normal(directory),
        Component::Normal(operation_id),
    ] = operation_parts.as_slice()
    else {
        return Err(AppError::conflict("The private migration directory structure is invalid"));
    };
    if directory.to_str() != Some(journal::MIGRATION_DIRECTORY)
        || Uuid::parse_str(&operation_id.to_string_lossy()).is_err()
        || journal::operation_directory(root, &operation_id.to_string_lossy()) != operation_dir
    {
        return Err(AppError::conflict("The private migration directory does not belong to this operation"));
    }
    let relative = path
        .strip_prefix(root)
        .map_err(|_| AppError::conflict("A private migration file leaves the data root"))?;
    if !relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(AppError::conflict("A private migration file path is invalid"));
    }
    let mut current = root.to_path_buf();
    let components = relative.components().collect::<Vec<_>>();
    for (index, component) in components.iter().enumerate() {
        let Component::Normal(part) = component else {
            return Err(AppError::conflict("A private migration file path is invalid"));
        };
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(AppError::conflict("The private migration path contains a link"));
            }
            Ok(metadata) if index + 1 == components.len() && !metadata.is_file() => {
                return Err(AppError::conflict("A private migration file is not a regular file"));
            }
            Ok(metadata) if index + 1 != components.len() && !metadata.is_dir() => {
                return Err(AppError::conflict("The parent path of a private migration file is not a directory"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Reading the private migration file state failed",
                    source,
                ));
            }
        }
    }
    file_hash_or_missing(path)
}

fn staged_path(operation_dir: &Path, relative: &str) -> AppResult<PathBuf> {
    private_relative_path(operation_dir, Path::new("staged/managed").join(relative))
}

fn backup_path(operation_dir: &Path, relative: &str) -> AppResult<PathBuf> {
    private_relative_path(operation_dir, Path::new("before/managed").join(relative))
}

fn private_relative_path(operation_dir: &Path, relative: PathBuf) -> AppResult<PathBuf> {
    if !relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(AppError::conflict("A private migration file path is invalid"));
    }
    Ok(operation_dir.join(relative))
}

fn pending_path(target: &Path, operation_id: &str, index: usize) -> AppResult<PathBuf> {
    let name = target
        .file_name()
        .ok_or_else(|| AppError::invalid("The migration target has no file name"))?;
    Ok(target.with_file_name(format!(
        ".{}.kerminal-{operation_id}-{index}.pending",
        name.to_string_lossy()
    )))
}

fn backup_relative_path(operation_id: &str) -> String {
    format!("{}/{operation_id}", journal::MIGRATION_DIRECTORY)
}

fn cleanup_unpublished_operation(root: &Path, operation_id: &str) {
    let Ok(parsed_id) = Uuid::parse_str(operation_id) else {
        return;
    };
    if parsed_id.hyphenated().to_string() != operation_id {
        return;
    }
    let migration_root = root.join(journal::MIGRATION_DIRECTORY);
    let operation_dir = journal::operation_directory(root, operation_id);
    if operation_dir.parent() != Some(migration_root.as_path()) {
        return;
    }
    for path in [root, migration_root.as_path(), operation_dir.as_path()] {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return;
        }
    }
    let _ = fs::remove_dir_all(operation_dir);
}

fn handle_journal_publish_error(root: &Path, operation_id: &str, error: AppError) -> AppError {
    if !matches!(error, AppError::OutcomeUnknown { .. }) {
        cleanup_unpublished_operation(root, operation_id);
    }
    error
}

fn report(
    outcome: DataMigrationOutcome,
    changed_file_count: usize,
    resumed: bool,
    backup_relative_path: Option<String>,
) -> DataMigrationReport {
    DataMigrationReport {
        outcome,
        changed_file_count,
        resumed,
        backup_relative_paths: backup_relative_path.iter().cloned().collect(),
        backup_relative_path,
        recovery_summary: None,
    }
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_transaction_unit.rs"]
mod tests;
