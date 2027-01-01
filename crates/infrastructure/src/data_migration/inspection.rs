//! Read-only scan of what needs migrating.

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use dustterm_application::{
    AppError, AppResult,
    data_migration::{
        DataMigrationBlocker, DataMigrationInspection, DataMigrationIssue, DataMigrationNotice,
        DataMigrationReadiness, DataMigrationSubsystem, RecoveryAction,
        RecoveryImpact, StartupDisposition,
    },
};
use serde::Deserialize;
use serde_json::Value;

use super::{
    FileEdit, configuration, marker, operational_state, profile_hosts,
    recovery::QuarantineItemPlan,
    sqlite, transaction, vault, window_state,
    workspace::{
        self,
        outcome::{PlannerCompletion, PlannerOutcome},
    },
};

mod legacy_transactions;

const MAX_DOCUMENT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STORAGE_LOCK_BYTES: u64 = 4 * 1024;

pub(super) struct RootInspection {
    pub inspection: DataMigrationInspection,
    pub quarantine: Vec<QuarantineItemPlan>,
}

pub(super) fn inspect_root(
    root: &Path,
    legacy_window_state: Option<&Path>,
) -> AppResult<DataMigrationInspection> {
    inspect_root_detailed(root, legacy_window_state)
        .map(|root_inspection| root_inspection.inspection)
}

pub(super) fn inspect_root_detailed(
    root: &Path,
    legacy_window_state: Option<&Path>,
) -> AppResult<RootInspection> {
    inspect_root_inner(root, legacy_window_state, false)
        .map(|inspection| inspection.expect("A precheck outside the fast path must return the full state"))
}

pub(super) fn inspect_current_fast_path(root: &Path) -> AppResult<Option<DataMigrationInspection>> {
    Ok(inspect_root_inner(root, None, true)?.map(|result| result.inspection))
}

fn inspect_root_inner(
    root: &Path,
    legacy_window_state: Option<&Path>,
    require_current: bool,
) -> AppResult<Option<RootInspection>> {
    let root_metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if require_current {
                return Ok(None);
            }
            return Ok(Some(assemble_inspection(InspectionParts {
                readiness: DataMigrationReadiness::Fresh,
                ..InspectionParts::default()
            })));
        }
        Err(_) => {
            return Ok(Some(root_protected_inspection("Could not read the data root directory")));
        }
    };
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        let detail = if root_metadata.file_type().is_symlink() {
            "The data root path is a symbolic link"
        } else {
            "The data root path is not a directory"
        };
        return Ok(Some(root_protected_inspection(detail)));
    }

    let marker_details = marker::read_marker_detailed(root)?;
    if marker_details.protected_unclassifiable {
        return Ok(Some(protected_marker_inspection(marker_details.fields)));
    }
    if let marker::MarkerRead::Blocked(
        blocker @ (DataMigrationBlocker::FutureDataFormat { .. }
        | DataMigrationBlocker::FutureMigrationContract { .. }),
    ) = marker_details.state.clone()
    {
        return Ok(Some(future_marker_inspection(
            blocker,
            marker_details.fields,
        )));
    }
    if require_current && !matches!(marker_details.state, marker::MarkerRead::Current) {
        return Ok(None);
    }

    let observed_data_format = marker_details.fields.data_format;
    let observed_contract = marker_details.fields.migration_contract;
    let mut plans = Vec::new();
    let mut extra_issues = Vec::new();
    let mut notices = Vec::new();
    let marker_state = match marker_details.state.clone() {
        marker::MarkerRead::Blocked(blocker) => {
            append_recoverable_blocker(root, &blocker, &mut plans, &mut extra_issues);
            marker::MarkerRead::Missing
        }
        state => state,
    };

    match marker_state {
        marker::MarkerRead::Current => {
            let scan = transaction::inspect_active_journals(root)?;
            extra_issues.extend(scan.issues);
            plans.extend(scan.quarantine_plans);
            let recovery_pending = scan.recovery_pending;
            if !recovery_pending {
                extend_planner_result(
                    &mut plans,
                    &mut extra_issues,
                    &mut notices,
                    "configuration",
                    configuration::inspect_current_configuration_outcome(root),
                );
                extend_planner_result(
                    &mut plans,
                    &mut extra_issues,
                    &mut notices,
                    "window_state",
                    window_state::inspect_current_window_state_outcome(root),
                );
                extend_planner_result(
                    &mut plans,
                    &mut extra_issues,
                    &mut notices,
                    "workspace",
                    workspace::validate_current_workspace_outcome(root),
                );
                extend_planner_result(
                    &mut plans,
                    &mut extra_issues,
                    &mut notices,
                    "operational_state",
                    operational_state::plan_current_operational_state_outcome(root),
                );
                extend_planner_result(
                    &mut plans,
                    &mut extra_issues,
                    &mut notices,
                    "vault",
                    vault::inspect_current_vault_outcome(root),
                );
                extend_planner_result(
                    &mut plans,
                    &mut extra_issues,
                    &mut notices,
                    "command_history",
                    sqlite::inspect_legacy_command_history_outcome(root),
                );
            }
            Ok(Some(assemble_inspection(InspectionParts {
                readiness: DataMigrationReadiness::Current,
                data_format: Some(marker::CURRENT_DATA_FORMAT),
                migration_contract: Some(marker::CURRENT_MIGRATION_CONTRACT),
                notices,
                recovery_pending,
                plans,
                extra_issues,
                ..InspectionParts::default()
            })))
        }
        marker::MarkerRead::PreviousSupported(contract) => {
            let scan = transaction::inspect_journals(root)?;
            extra_issues.extend(scan.issues);
            plans.extend(scan.quarantine_plans);
            let recovery_pending = scan.recovery_pending;
            if !recovery_pending {
                extend_planner_result(
                    &mut plans,
                    &mut extra_issues,
                    &mut notices,
                    "command_history",
                    sqlite::inspect_legacy_command_history_outcome(root),
                );
                match collect_plan_outcome(root, legacy_window_state, Some(contract)) {
                    Ok(mut outcome) => {
                        let edits = std::mem::take(&mut outcome.edits);
                        extend_inspection_outcome(
                            &mut plans,
                            &mut extra_issues,
                            &mut notices,
                            outcome,
                        );
                        if let Err(blocker) = validate_edits(root, &edits) {
                            append_planning_conflict(&blocker, &mut extra_issues);
                        }
                    }
                    Err(blocker) => {
                        append_planning_conflict(&blocker, &mut extra_issues);
                    }
                }
            }
            Ok(Some(assemble_inspection(InspectionParts {
                readiness: DataMigrationReadiness::Legacy,
                data_format: Some(marker::CURRENT_DATA_FORMAT),
                migration_contract: Some(contract),
                notices,
                recovery_pending,
                plans,
                extra_issues,
                ..InspectionParts::default()
            })))
        }
        marker::MarkerRead::Missing => {
            let scan = transaction::inspect_journals(root)?;
            extra_issues.extend(scan.issues);
            plans.extend(scan.quarantine_plans);
            if let Err(error) = append_legacy_storage_recovery(root, &mut plans) {
                tracing::warn!(
                    error_code = error.public_code().as_str(),
                    message = error.public_message(),
                    "Checking the old store recovery data failed; it was skipped"
                );
            }
            let recovery_pending = scan.recovery_pending;
            if recovery_pending {
                return Ok(Some(assemble_inspection(InspectionParts {
                    readiness: DataMigrationReadiness::Legacy,
                    data_format: observed_data_format,
                    migration_contract: observed_contract,
                    notices,
                    recovery_pending: true,
                    plans,
                    extra_issues,
                    ..InspectionParts::default()
                })));
            }
            extend_planner_result(
                &mut plans,
                &mut extra_issues,
                &mut notices,
                "command_history",
                sqlite::inspect_legacy_command_history_outcome(root),
            );
            let entries = read_root_entries(root)?;
            let marker_plan = plans
                .iter()
                .any(|plan| plan.relative_path == Path::new(marker::MARKER_FILE_NAME));
            if entries.is_empty() {
                return Ok(Some(assemble_inspection(InspectionParts {
                    readiness: DataMigrationReadiness::Fresh,
                    data_format: observed_data_format,
                    migration_contract: observed_contract,
                    notices,
                    plans,
                    extra_issues,
                    ..InspectionParts::default()
                })));
            }
            let has_signature = has_dustterm_signature(root, &entries)?;
            let known_root = has_signature || marker_plan || has_dustterm_recovery_history(root)?;
            if !known_root {
                return Ok(Some(unknown_non_empty_root_inspection()));
            }
            if !has_signature {
                return Ok(Some(assemble_inspection(InspectionParts {
                    readiness: DataMigrationReadiness::Fresh,
                    data_format: observed_data_format,
                    migration_contract: observed_contract,
                    notices,
                    plans,
                    extra_issues,
                    ..InspectionParts::default()
                })));
            }
            match collect_plan_outcome(root, legacy_window_state, None) {
                Ok(mut outcome) => {
                    let edits = std::mem::take(&mut outcome.edits);
                    extend_inspection_outcome(&mut plans, &mut extra_issues, &mut notices, outcome);
                    if let Err(blocker) = validate_edits(root, &edits) {
                        append_planning_conflict(&blocker, &mut extra_issues);
                    }
                }
                Err(blocker) => {
                    append_planning_conflict(&blocker, &mut extra_issues);
                }
            }
            Ok(Some(assemble_inspection(InspectionParts {
                readiness: DataMigrationReadiness::Legacy,
                data_format: observed_data_format,
                migration_contract: observed_contract,
                notices,
                plans,
                extra_issues,
                ..InspectionParts::default()
            })))
        }
        marker::MarkerRead::Blocked(_) => unreachable!("Future and old control states are handled above"),
    }
}

#[allow(dead_code)]
pub(super) fn collect_plan(
    root: &Path,
    legacy_window_state: Option<&Path>,
    source_contract: Option<u32>,
) -> Result<Vec<FileEdit>, DataMigrationBlocker> {
    let outcome = collect_plan_outcome(root, legacy_window_state, source_contract)?;
    if outcome.completion != PlannerCompletion::Complete {
        return Err(DataMigrationBlocker::ConfigurationNotMigratable);
    }
    Ok(outcome.edits)
}

pub(super) fn collect_plan_detailed(
    root: &Path,
    legacy_window_state: Option<&Path>,
    source_contract: Option<u32>,
) -> Result<PlannerOutcome, DataMigrationBlocker> {
    collect_plan_outcome(root, legacy_window_state, source_contract)
}

pub(super) fn collect_plan_detailed_with<F>(
    root: &Path,
    legacy_window_state: Option<&Path>,
    source_contract: Option<u32>,
    fault: &F,
) -> Result<PlannerOutcome, DataMigrationBlocker>
where
    F: Fn(&'static str) -> Option<AppError> + ?Sized,
{
    collect_plan_outcome_with(
        root,
        legacy_window_state,
        source_contract,
        fault,
    )
}

fn collect_plan_outcome(
    root: &Path,
    legacy_window_state: Option<&Path>,
    source_contract: Option<u32>,
) -> Result<PlannerOutcome, DataMigrationBlocker> {
    collect_plan_outcome_with(
        root,
        legacy_window_state,
        source_contract,
        &|_: &'static str| None,
    )
}

fn collect_plan_outcome_with<F>(
    root: &Path,
    legacy_window_state: Option<&Path>,
    source_contract: Option<u32>,
    fault: &F,
) -> Result<PlannerOutcome, DataMigrationBlocker>
where
    F: Fn(&'static str) -> Option<AppError> + ?Sized,
{
    let mut combined = PlannerOutcome::new();
    let mut vault_outcome = vault::plan_vault_migration_outcome(root).map_err(|_| {
        DataMigrationBlocker::ManagedDataInvalid {
            relative_path: "secrets/vault.toml".to_owned(),
        }
    })?;
    if vault_outcome.has_quarantine() || vault_outcome.completion != PlannerCompletion::Complete {
        return Ok(vault_outcome);
    }
    let mut vault_edits = std::mem::take(&mut vault_outcome.edits);
    combined.extend(vault_outcome);

    let mapping: std::collections::BTreeMap<String, String> =
        match profile_hosts::plan_profile_hosts_outcome(
            root,
            root,
            &mut vault_edits,
            &Default::default(),
            profile_hosts::ProfileHostMode::InPlace {
                create_missing: source_contract
                    .is_none_or(|contract| contract < marker::PROFILE_HOST_SPLIT_CONTRACT),
            },
        ) {
            Ok(plan) => {
                combined.extend(plan.outcome);
                plan.mapping
            }
            Err(error) => {
                if combined.has_quarantine() {
                    extend_critical_planner_result(
                        &mut combined,
                        "profile_hosts",
                        DataMigrationSubsystem::Configuration,
                        Err(error),
                    );
                    return Ok(combined);
                }
                warn_planner_failure("profile_hosts", &error);
                return Err(DataMigrationBlocker::ConfigurationNotMigratable);
            }
        };

    let configuration_result = match fault("configuration") {
        Some(error) => Err(error),
        None => configuration::plan_configuration_migration_outcome(root),
    };
    extend_critical_planner_result(
        &mut combined,
        "configuration",
        DataMigrationSubsystem::Configuration,
        configuration_result,
    );
    let workspace_result = match fault("workspace") {
        Some(error) => Err(error),
        None => workspace::plan_workspace_migration_outcome(root, &mapping),
    };
    extend_critical_planner_result(
        &mut combined,
        "workspace",
        DataMigrationSubsystem::Workspace,
        workspace_result,
    );
    let window_state_result = match fault("window_state") {
        Some(error) => Err(error),
        None => window_state::plan_window_state_migration_outcome(root, legacy_window_state),
    };
    extend_critical_planner_result(
        &mut combined,
        "window_state",
        DataMigrationSubsystem::WindowState,
        window_state_result,
    );
    let operational_state_result = match fault("operational_state") {
        Some(error) => Err(error),
        None => operational_state::plan_operational_state_migration_outcome(root),
    };
    extend_critical_planner_result(
        &mut combined,
        "operational_state",
        DataMigrationSubsystem::OperationalState,
        operational_state_result,
    );
    combined.edits.extend(vault_edits);
    combined.dedup_quarantine();
    Ok(combined)
}

fn extend_critical_planner_result(
    combined: &mut PlannerOutcome,
    stage: &'static str,
    subsystem: DataMigrationSubsystem,
    result: AppResult<PlannerOutcome>,
) {
    match result {
        Ok(outcome) => combined.extend(outcome),
        Err(error) => {
            warn_planner_failure(stage, &error);
            combined.push_issue(
                "planner_deferred",
                subsystem,
                RecoveryImpact::Notice,
                None,
                Some(format!("Planning {stage} failed; the old format marker was kept and you can retry")),
            );
            combined.require_completion(PlannerCompletion::Deferred);
        }
    }
}

fn extend_inspection_outcome(
    plans: &mut Vec<QuarantineItemPlan>,
    extra_issues: &mut Vec<DataMigrationIssue>,
    notices: &mut Vec<DataMigrationNotice>,
    mut outcome: PlannerOutcome,
) {
    outcome.dedup_quarantine();
    for plan in outcome.quarantine {
        let key = plan.relative_path.to_string_lossy().replace('\\', "/");
        if plans
            .iter()
            .all(|existing| existing.relative_path.to_string_lossy().replace('\\', "/") != key)
        {
            plans.push(plan);
        }
    }
    extra_issues.extend(outcome.issues);
    for notice in outcome.notices {
        if !notices.contains(&notice) {
            notices.push(notice);
        }
    }
}

fn extend_planner_result(
    plans: &mut Vec<QuarantineItemPlan>,
    extra_issues: &mut Vec<DataMigrationIssue>,
    notices: &mut Vec<DataMigrationNotice>,
    stage: &'static str,
    result: AppResult<PlannerOutcome>,
) {
    match result {
        Ok(outcome) => extend_inspection_outcome(plans, extra_issues, notices, outcome),
        Err(error) => warn_planner_failure(stage, &error),
    }
}

fn warn_planner_failure(stage: &'static str, error: &AppError) {
    tracing::warn!(
        stage,
        error_code = error.public_code().as_str(),
        message = error.public_message(),
        "Planning a data migration part failed; it was skipped"
    );
}
pub(super) fn validate_edits(root: &Path, edits: &[FileEdit]) -> Result<(), DataMigrationBlocker> {
    let mut seen = std::collections::BTreeSet::new();
    for edit in edits {
        validate_edit(root, edit, &mut seen)?;
    }
    Ok(())
}

fn validate_edit(
    root: &Path,
    edit: &FileEdit,
    seen: &mut std::collections::BTreeSet<String>,
) -> Result<(), DataMigrationBlocker> {
    let path = &edit.relative_path;
    let normalized = path.to_string_lossy().replace('\\', "/");
    let safe_components = path
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    let edit_path = Path::new(&normalized);
    let edit_parts = edit_path.components().collect::<Vec<_>>();
    let config_path = match edit_parts.as_slice() {
        [Component::Normal(directory), Component::Normal(file)]
            if matches!(
                directory.to_str(),
                Some("profiles" | "hosts" | "snippets" | "workflows")
            ) =>
        {
            file.to_str().is_some_and(|name| {
                name.ends_with(".toml") && name != ".toml" && name != "groups.toml"
            })
        }
        _ => false,
    };
    let allowed = config_path
        || normalized == "settings.toml"
        || normalized == "hosts/groups.toml"
        || normalized == "secrets/vault.toml"
        || normalized == "secrets/vault-key.toml" && edit.before.is_none()
        || normalized == "dustterm-config.md"
        || normalized == marker::MARKER_FILE_NAME
        || normalized == "workspace/session.json"
        || normalized == "window-state.json";
    let allowed = allowed
        || normalized == "data/port-forwards/definitions.json"
        || normalized == "sync/legacy-git-notice.json"
        || (normalized == operational_state::LEGACY_FORWARDS
            && edit.before.as_deref() == Some(edit.after.as_slice()));
    if !safe_components
        || !allowed
        || !edit_path_is_safe(root, path, edit.before.as_deref())
        || !seen.insert(normalized.clone())
    {
        return Err(DataMigrationBlocker::ManagedDataInvalid {
            relative_path: safe_relative_path(&normalized)
                .unwrap_or_else(|| "managed-path".to_owned()),
        });
    }
    Ok(())
}

fn has_dustterm_signature(
    root: &Path,
    entries: &[String],
) -> AppResult<bool> {
    for name in [
        "settings.toml",
        "storage-manifest.toml",
        ".storage-transactions",
        ".dustterm-migration",
        "logs",
        "agents",
        "sync",
        "window-state.json",
        "dustterm-config.md",
        "backups",
        "plugins",
    ] {
        if entries.iter().any(|entry| entry == name) {
            return Ok(true);
        }
    }
    for (directory, suffix) in [
        ("profiles", ".toml"),
        ("hosts", ".toml"),
        ("snippets", ".toml"),
        ("workflows", ".toml"),
    ] {
        let path = root.join(directory);
        if directory_has_matching_file(&path, suffix)? {
            return Ok(true);
        }
    }
    for name in [
        "workspace/session.json",
        "data/command.sqlite",
        "secrets/vault.toml",
        "secrets/vault-key.toml",
        operational_state::LEGACY_FORWARDS,
        "data/port-forwards/definitions.json",
        "data/transfer-recovery.json",
    ] {
        if path_exists_without_following(&root.join(name))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_dustterm_recovery_history(root: &Path) -> AppResult<bool> {
    Ok(matches!(
        std::fs::symlink_metadata(root.join(".dustterm-recovery")),
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink()
    ))
}

fn is_orphan_staging_residue(name: &str) -> bool {
    name.strip_prefix(".dustterm-quarantine-")
        .or_else(|| name.strip_prefix(super::old_names::OLD_STAGING_PREFIX))
        .and_then(|rest| rest.strip_suffix(".staging"))
        .is_some_and(|id| !id.is_empty())
}

pub(super) fn is_always_preserved_runtime_entry(name: &str) -> bool {
    matches!(
        name,
        "sync-apply.json"
            | "local-host-environment.json"
            | "local-host-operation.lock"
            | "snippet-import"
    )
}

fn is_structurally_valid_current_journal(relative: &str, bytes: &[u8]) -> bool {
    if relative.ends_with("profile-default.json") {
        return is_valid_current_profile_default(bytes);
    }
    if relative.ends_with("host-group.json") {
        return is_valid_current_host_group(bytes);
    }
    false
}

fn is_valid_current_profile_default(bytes: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return false;
    }
    let Some(entries) = object.get("entries").and_then(Value::as_array) else {
        return false;
    };
    if entries.is_empty() {
        return false;
    }
    entries.iter().all(|entry| {
        let Some(entry) = entry.as_object() else {
            return false;
        };
        let Some(path) = entry.get("relative_path").and_then(Value::as_str) else {
            return false;
        };
        let Some(revision) = entry.get("before_revision").and_then(Value::as_str) else {
            return false;
        };
        let Some(after) = entry.get("after_source").and_then(Value::as_str) else {
            return false;
        };
        is_safe_profile_journal_path(path)
            && is_sha256_hex_lower(revision)
            && toml::from_str::<toml::Value>(after).is_ok()
    })
}

fn is_valid_current_host_group(bytes: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return false;
    };
    let Some(object) = value.as_object() else {
        return false;
    };
    if object.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return false;
    }
    let Some(operation) = object.get("operation").and_then(Value::as_object) else {
        return false;
    };
    let deleted_ok = operation
        .get("deleted_group_id")
        .and_then(Value::as_str)
        .is_some_and(is_safe_group_id);
    let destination_ok = match operation.get("destination_group_id") {
        None | Some(Value::Null) => true,
        Some(Value::String(value)) => is_safe_group_id(value),
        _ => false,
    };
    let delete_hosts_ok = matches!(operation.get("delete_hosts"), None | Some(Value::Bool(_)));
    if !deleted_ok || !destination_ok || !delete_hosts_ok {
        return false;
    }
    let Some(entries) = object.get("entries").and_then(Value::as_array) else {
        return false;
    };
    if entries.is_empty() {
        return false;
    }
    entries.iter().all(|entry| {
        let Some(entry) = entry.as_object() else {
            return false;
        };
        let Some(path) = entry.get("relative_path").and_then(Value::as_str) else {
            return false;
        };
        let Some(revision) = entry.get("before_revision").and_then(Value::as_str) else {
            return false;
        };
        let after_ok = match entry.get("after_source") {
            None | Some(Value::Null) => true,
            Some(Value::String(source)) => toml::from_str::<toml::Value>(source).is_ok(),
            _ => false,
        };
        is_safe_host_journal_path(path) && is_sha256_hex_lower(revision) && after_ok
    })
}

fn is_safe_profile_journal_path(path: &str) -> bool {
    path.strip_prefix("profiles/")
        .and_then(|value| value.strip_suffix(".toml"))
        .is_some_and(|id| !id.is_empty() && !id.contains(['/', '\\']))
}

fn is_safe_host_journal_path(path: &str) -> bool {
    path == "hosts/groups.toml"
        || path
            .strip_prefix("hosts/")
            .and_then(|value| value.strip_suffix(".toml"))
            .is_some_and(|id| !id.is_empty() && !id.contains(['/', '\\']))
}

fn is_safe_group_id(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

fn is_sha256_hex_lower(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn append_legacy_storage_recovery(
    root: &Path,
    plans: &mut Vec<QuarantineItemPlan>,
) -> AppResult<()> {
    let manifest = inspect_old_manifest(root, plans)?;
    inspect_old_storage_transactions(root, manifest.as_ref(), plans)
}

fn inspect_old_manifest(
    root: &Path,
    plans: &mut Vec<QuarantineItemPlan>,
) -> AppResult<Option<OldStorageManifest>> {
    let relative = Path::new("storage-manifest.toml");
    let path = root.join(relative);
    match fs::symlink_metadata(&path) {
        Ok(metadata)
            if metadata.is_file()
                && !metadata.file_type().is_symlink()
                && metadata.len() > MAX_DOCUMENT_BYTES =>
        {
            plans.push(legacy_plan(
                "storage-manifest.toml",
                "corrupt_legacy_transaction",
                Some("The old store transaction manifest exceeds the safe read limit".to_owned()),
            ));
            return Ok(None);
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Checking the old store transaction manifest failed",
                source,
            ));
        }
    }
    let Some(bytes) = read_optional_regular_file(root, relative, MAX_DOCUMENT_BYTES)? else {
        return Ok(None);
    };
    let parsed = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|source| toml::from_str::<OldStorageManifest>(source).ok());
    let Some(manifest) = parsed else {
        plans.push(legacy_plan(
            "storage-manifest.toml",
            "corrupt_legacy_transaction",
            Some("The old store transaction manifest cannot be parsed".to_owned()),
        ));
        return Ok(None);
    };
    let malformed = manifest.change_sets.iter().any(|change| {
        change.id.trim().is_empty()
            || change.started_at.trim().is_empty()
            || !matches!(
                change.status.as_str(),
                "started" | "applied" | "failed" | "repaired"
            )
    });
    if malformed {
        plans.push(legacy_plan(
            "storage-manifest.toml",
            "corrupt_legacy_transaction",
            Some("The old store transaction manifest has missing fields".to_owned()),
        ));
        return Ok(None);
    }
    if manifest.schema_version != 1
        || manifest.active_change_set_id.is_some()
        || manifest.repair_state.is_some()
        || manifest
            .change_sets
            .iter()
            .any(|change| matches!(change.status.as_str(), "started" | "failed"))
    {
        plans.push(legacy_plan(
            "storage-manifest.toml",
            "pending_legacy_transaction",
            Some("The old store transaction manifest still has unfinished states".to_owned()),
        ));
    }
    Ok(Some(manifest))
}

fn inspect_old_storage_transactions(
    root: &Path,
    manifest: Option<&OldStorageManifest>,
    plans: &mut Vec<QuarantineItemPlan>,
) -> AppResult<()> {
    for relative in [
        ".storage-transactions/profile-default.json",
        ".storage-transactions/host-group.json",
    ] {
        let bytes = match read_optional_regular_file(root, Path::new(relative), MAX_DOCUMENT_BYTES)
        {
            Ok(Some(bytes)) => bytes,
            Ok(None) => continue,
            Err(_) => continue,
        };
        if is_structurally_valid_current_journal(relative, &bytes) {
            continue;
        }
        let valid = if relative.ends_with("profile-default.json") {
            serde_json::from_slice::<OldProfileJournal>(&bytes).is_ok_and(|journal| {
                journal.schema_version == 1
                    && !journal.entries.is_empty()
                    && journal.entries.iter().all(valid_old_journal_entry)
            })
        } else {
            serde_json::from_slice::<OldHostGroupJournal>(&bytes).is_ok_and(|journal| {
                journal.schema_version == 1
                    && !journal.operation.deleted_group_id.is_empty()
                    && !journal.entries.is_empty()
                    && journal
                        .operation
                        .destination_group_id
                        .as_deref()
                        .is_none_or(|id| !id.is_empty())
                    && journal.entries.iter().all(valid_old_journal_entry)
            })
        };
        plans.push(legacy_plan(
            relative,
            if valid {
                "pending_legacy_transaction"
            } else {
                "corrupt_legacy_transaction"
            },
            None,
        ));
    }
    let transactions = root.join(".storage-transactions");
    if path_exists_without_following(&transactions)? {
        let metadata =
            fs::symlink_metadata(&transactions).map_err(io_error("Reading the old transaction directory failed"))?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            plans.push(legacy_plan(
                ".storage-transactions",
                "corrupt_legacy_transaction",
                Some("The old transaction directory is not a regular directory".to_owned()),
            ));
        } else {
            legacy_transactions::inspect_archives(root, manifest, plans)?;
        }
    }
    Ok(())
}

fn legacy_plan(
    relative_path: &str,
    reason_code: &str,
    detail: Option<String>,
) -> QuarantineItemPlan {
    QuarantineItemPlan {
        subsystem: DataMigrationSubsystem::LegacyTransaction,
        relative_path: PathBuf::from(relative_path),
        reason_code: reason_code.to_owned(),
        impact: RecoveryImpact::Notice,
        detail,
        remove_after_backup: true,
    }
}

fn read_root_entries(root: &Path) -> AppResult<Vec<String>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(root).map_err(io_error("Reading the user data root failed"))? {
        let item = item.map_err(io_error("Reading the user data root failed"))?;
        let name = item.file_name().to_string_lossy().into_owned();
        if matches!(
            name.as_str(),
            ".dustterm-recovery" | ".DS_Store" | "Thumbs.db" | "desktop.ini"
        ) {
            continue;
        }
        if name == ".storage.lock" && is_valid_storage_lock(root)? {
            continue;
        }
        if name == ".dustterm-migration" && is_empty_migration_directory(root)? {
            continue;
        }
        if is_orphan_staging_residue(&name) {
            continue;
        }
        entries.push(name);
    }
    Ok(entries)
}

fn is_valid_storage_lock(root: &Path) -> AppResult<bool> {
    let Some(bytes) =
        read_optional_regular_file(root, Path::new(".storage.lock"), MAX_STORAGE_LOCK_BYTES)?
    else {
        return Ok(false);
    };
    let parsed = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|source| toml::from_str::<StorageLockDocument>(source).ok());
    Ok(parsed.is_some_and(|lock| {
        lock.schema_version == 1
            && lock.pid > 0
            && lock.process_started_at_unix_seconds > 0
            && lock.created_at_unix_ms > 0
            && uuid::Uuid::parse_str(&lock.nonce).is_ok()
    }))
}

fn is_empty_migration_directory(root: &Path) -> AppResult<bool> {
    let path = root.join(".dustterm-migration");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(source) => return Err(io_error("Checking the migration control directory failed")(source)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Ok(false);
    }
    let mut entries = fs::read_dir(path).map_err(io_error("Reading the migration control directory failed"))?;
    match entries.next() {
        None => Ok(true),
        Some(Ok(_)) => Ok(false),
        Some(Err(source)) => Err(io_error("Reading the migration control directory failed")(source)),
    }
}

fn directory_has_matching_file(directory: &Path, suffix: &str) -> AppResult<bool> {
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Reading the configuration directory failed",
                source,
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Ok(false);
    }
    for entry in fs::read_dir(directory).map_err(io_error("Reading the configuration directory failed"))? {
        let entry = entry.map_err(io_error("Reading the configuration directory failed"))?;
        let item_meta = entry.metadata().map_err(io_error("Reading the configuration directory failed"))?;
        if item_meta.is_file() && entry.file_name().to_string_lossy().ends_with(suffix) {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn read_optional_regular_file(
    root: &Path,
    relative: &Path,
    max_bytes: u64,
) -> AppResult<Option<Vec<u8>>> {
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(AppError::invalid("The migration precheck path is invalid"));
    }
    let mut current = root.to_path_buf();
    let parts = relative.components().collect::<Vec<_>>();
    for (index, part) in parts.iter().enumerate() {
        current.push(part.as_os_str());
        let metadata = match fs::symlink_metadata(&current) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Reading the migration precheck file failed",
                    source,
                ));
            }
        };
        let is_last = index + 1 == parts.len();
        if metadata.file_type().is_symlink()
            || if is_last {
                !metadata.is_file() || metadata.len() > max_bytes
            } else {
                !metadata.is_dir()
            }
        {
            return Err(AppError::conflict("The migration precheck path contains a link or a non-regular file"));
        }
    }
    fs::read(current)
        .map(Some)
        .map_err(|source| AppError::infrastructure_with_source("Reading the migration precheck file failed", source))
}

fn path_exists_without_following(path: &Path) -> AppResult<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(AppError::infrastructure_with_source(
            "Checking the migration path failed",
            source,
        )),
    }
}

#[derive(Deserialize)]
struct OldStorageManifest {
    schema_version: u32,
    active_change_set_id: Option<String>,
    repair_state: Option<serde_json::Value>,
    change_sets: Vec<OldManifestChangeSet>,
}

#[derive(Deserialize)]
struct OldManifestChangeSet {
    id: String,
    status: String,
    started_at: String,
    completed_at: Option<String>,
    #[serde(default)]
    touched_files: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageLockDocument {
    schema_version: u32,
    pid: u32,
    process_started_at_unix_seconds: u64,
    created_at_unix_ms: u64,
    nonce: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldProfileJournal {
    schema_version: u32,
    entries: Vec<OldJournalEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldHostGroupJournal {
    schema_version: u32,
    operation: OldHostGroupOperation,
    entries: Vec<OldJournalEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldHostGroupOperation {
    deleted_group_id: String,
    destination_group_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OldJournalEntry {
    relative_path: String,
    before_revision: String,
    after_source: String,
}

struct InspectionParts {
    readiness: DataMigrationReadiness,
    data_format: Option<u32>,
    migration_contract: Option<u32>,
    blockers: Vec<DataMigrationBlocker>,
    extra_issues: Vec<DataMigrationIssue>,
    notices: Vec<DataMigrationNotice>,
    recovery_pending: bool,
    plans: Vec<QuarantineItemPlan>,
}

impl Default for InspectionParts {
    fn default() -> Self {
        Self {
            readiness: DataMigrationReadiness::Fresh,
            data_format: None,
            migration_contract: None,
            blockers: Vec::new(),
            extra_issues: Vec::new(),
            notices: Vec::new(),
            recovery_pending: false,
            plans: Vec::new(),
        }
    }
}

fn assemble_inspection(parts: InspectionParts) -> RootInspection {
    let mut issues = Vec::new();
    for blocker in &parts.blockers {
        issues.push(issue_for_blocker(blocker));
    }
    issues.extend(parts.extra_issues);
    for plan in &parts.plans {
        issues.push(issue_for_plan(plan));
    }
    let root_protected = issues
        .iter()
        .any(|issue| issue.impact == RecoveryImpact::RootProtected)
        || parts.blockers.iter().any(blocker_is_root_protected);
    let has_pending_work = parts.recovery_pending
        || !parts.plans.is_empty()
        || !parts.blockers.is_empty()
        || parts.readiness != DataMigrationReadiness::Current;
    let disposition = if root_protected {
        StartupDisposition::RecoveryRequired
    } else if has_pending_work {
        StartupDisposition::MaintenanceRequired
    } else {
        StartupDisposition::Ready
    };
    let available_actions = match disposition {
        StartupDisposition::RecoveryRequired => recovery_root_actions(),
        StartupDisposition::MaintenanceRequired => maintenance_actions(),
        StartupDisposition::Ready => Vec::new(),
    };
    RootInspection {
        inspection: DataMigrationInspection {
            readiness: parts.readiness,
            data_format: parts.data_format,
            migration_contract: parts.migration_contract,
            blockers: parts.blockers,
            notices: parts.notices,
            recovery_pending: parts.recovery_pending,
            disposition,
            issues,
            available_actions,
        },
        quarantine: parts.plans,
    }
}

fn blocker_is_root_protected(blocker: &DataMigrationBlocker) -> bool {
    matches!(
        blocker,
        DataMigrationBlocker::UnknownNonEmptyRoot
            | DataMigrationBlocker::FutureDataFormat { .. }
            | DataMigrationBlocker::FutureMigrationContract { .. }
    )
}

fn unknown_non_empty_root_inspection() -> RootInspection {
    root_protected_inspection("The data root is not empty and cannot be confirmed as Dustterm's; the original files were kept")
}

fn root_protected_inspection(detail: &str) -> RootInspection {
    let actions = recovery_root_actions();
    let issue = DataMigrationIssue {
        code: "unknown_non_empty_root".to_owned(),
        subsystem: DataMigrationSubsystem::Root,
        impact: RecoveryImpact::RootProtected,
        relative_path: None,
        auto_recoverable: false,
        detail: Some(detail.to_owned()),
        suggested_actions: actions.clone(),
    };
    RootInspection {
        inspection: DataMigrationInspection {
            readiness: DataMigrationReadiness::Blocked,
            data_format: None,
            migration_contract: None,
            blockers: vec![DataMigrationBlocker::UnknownNonEmptyRoot],
            notices: Vec::new(),
            recovery_pending: false,
            disposition: StartupDisposition::RecoveryRequired,
            issues: vec![issue],
            available_actions: actions,
        },
        quarantine: Vec::new(),
    }
}

fn future_marker_inspection(
    blocker: DataMigrationBlocker,
    fields: marker::MarkerFields,
) -> RootInspection {
    let actions = recovery_root_actions();
    let (code, detail) = match &blocker {
        DataMigrationBlocker::FutureDataFormat { data_format } => (
            "future_data_format",
            format!("detected data format {data_format}"),
        ),
        DataMigrationBlocker::FutureMigrationContract { migration_contract } => (
            "future_migration_contract",
            format!("detected migration contract {migration_contract}"),
        ),
        _ => ("future_data_format", "detected future format".to_owned()),
    };
    let issue = DataMigrationIssue {
        code: code.to_owned(),
        subsystem: DataMigrationSubsystem::FormatMarker,
        impact: RecoveryImpact::RootProtected,
        relative_path: None,
        auto_recoverable: false,
        detail: Some(detail),
        suggested_actions: actions.clone(),
    };
    RootInspection {
        inspection: DataMigrationInspection {
            readiness: DataMigrationReadiness::Blocked,
            data_format: fields.data_format,
            migration_contract: fields.migration_contract,
            blockers: vec![blocker],
            notices: Vec::new(),
            recovery_pending: false,
            disposition: StartupDisposition::RecoveryRequired,
            issues: vec![issue],
            available_actions: actions,
        },
        quarantine: Vec::new(),
    }
}

fn protected_marker_inspection(fields: marker::MarkerFields) -> RootInspection {
    let actions = recovery_root_actions();
    let issue = DataMigrationIssue {
        code: "protected_marker".to_owned(),
        subsystem: DataMigrationSubsystem::FormatMarker,
        impact: RecoveryImpact::RootProtected,
        relative_path: safe_relative_path(marker::MARKER_FILE_NAME),
        auto_recoverable: false,
        detail: Some("The format marker exceeds the safe read limit; the original file was kept".to_owned()),
        suggested_actions: actions.clone(),
    };
    RootInspection {
        inspection: DataMigrationInspection {
            readiness: DataMigrationReadiness::Blocked,
            data_format: fields.data_format,
            migration_contract: fields.migration_contract,
            blockers: vec![DataMigrationBlocker::MarkerCorrupt],
            notices: Vec::new(),
            recovery_pending: false,
            disposition: StartupDisposition::RecoveryRequired,
            issues: vec![issue],
            available_actions: actions,
        },
        quarantine: Vec::new(),
    }
}

fn recovery_root_actions() -> Vec<RecoveryAction> {
    vec![
        RecoveryAction::OpenIsolatedWorkspace,
        RecoveryAction::BackupAndInitialize,
        RecoveryAction::OpenDataDirectory,
        RecoveryAction::CopyDiagnostics,
        RecoveryAction::Exit,
    ]
}

fn maintenance_actions() -> Vec<RecoveryAction> {
    vec![
        RecoveryAction::Retry,
        RecoveryAction::OpenIsolatedWorkspace,
        RecoveryAction::OpenDataDirectory,
    ]
}

#[allow(clippy::too_many_lines)]
fn issue_for_blocker(blocker: &DataMigrationBlocker) -> DataMigrationIssue {
    let (code, subsystem, impact, relative_path, auto_recoverable, detail) = match blocker {
        DataMigrationBlocker::MarkerCorrupt => (
            "marker_corrupt",
            DataMigrationSubsystem::FormatMarker,
            RecoveryImpact::Notice,
            safe_relative_path(marker::MARKER_FILE_NAME),
            true,
            Some("The format marker file is damaged".to_owned()),
        ),
        DataMigrationBlocker::FutureDataFormat { data_format } => (
            "future_data_format",
            DataMigrationSubsystem::FormatMarker,
            RecoveryImpact::RootProtected,
            None,
            false,
            Some(format!("detected data format {data_format}")),
        ),
        DataMigrationBlocker::UnsupportedDataFormat { data_format } => (
            "unsupported_data_format",
            DataMigrationSubsystem::FormatMarker,
            RecoveryImpact::Notice,
            safe_relative_path(marker::MARKER_FILE_NAME),
            true,
            Some(format!("detected data format {data_format}")),
        ),
        DataMigrationBlocker::FutureMigrationContract { migration_contract } => (
            "future_migration_contract",
            DataMigrationSubsystem::FormatMarker,
            RecoveryImpact::RootProtected,
            None,
            false,
            Some(format!("detected migration contract {migration_contract}")),
        ),
        DataMigrationBlocker::UnsupportedMigrationContract { migration_contract } => (
            "unsupported_migration_contract",
            DataMigrationSubsystem::FormatMarker,
            RecoveryImpact::Notice,
            safe_relative_path(marker::MARKER_FILE_NAME),
            true,
            Some(format!("detected migration contract {migration_contract}")),
        ),
        DataMigrationBlocker::UnknownNonEmptyRoot => (
            "unknown_non_empty_root",
            DataMigrationSubsystem::Root,
            RecoveryImpact::RootProtected,
            None,
            false,
            Some("The data root path is protected".to_owned()),
        ),
        DataMigrationBlocker::PendingLegacyTransaction { relative_path } => (
            "pending_legacy_transaction",
            DataMigrationSubsystem::LegacyTransaction,
            RecoveryImpact::Notice,
            safe_relative_path(relative_path),
            true,
            None,
        ),
        DataMigrationBlocker::CorruptLegacyTransaction { relative_path } => (
            "corrupt_legacy_transaction",
            DataMigrationSubsystem::LegacyTransaction,
            RecoveryImpact::Notice,
            safe_relative_path(relative_path),
            true,
            None,
        ),
        DataMigrationBlocker::CorruptMigrationJournal => (
            "corrupt_migration_journal",
            DataMigrationSubsystem::MigrationJournal,
            RecoveryImpact::Notice,
            safe_relative_path(".dustterm-migration/active.json"),
            true,
            None,
        ),
        DataMigrationBlocker::InputConflict { relative_path } => (
            "input_conflict",
            subsystem_for_path(relative_path),
            impact_for_subsystem(subsystem_for_path(relative_path)),
            safe_relative_path(relative_path),
            true,
            None,
        ),
        DataMigrationBlocker::ManagedDataInvalid { relative_path } => (
            "managed_data_invalid",
            subsystem_for_path(relative_path),
            impact_for_subsystem(subsystem_for_path(relative_path)),
            safe_relative_path(relative_path),
            true,
            None,
        ),
        DataMigrationBlocker::ConfigurationNotMigratable => (
            "configuration_not_migratable",
            DataMigrationSubsystem::Configuration,
            RecoveryImpact::ConfigurationReadOnly,
            None,
            true,
            None,
        ),
        DataMigrationBlocker::WindowStateNotMigratable => (
            "window_state_not_migratable",
            DataMigrationSubsystem::WindowState,
            RecoveryImpact::FeatureUnavailable,
            safe_relative_path("window-state.json"),
            true,
            None,
        ),
        DataMigrationBlocker::UnsupportedWorkspaceSessionSchema { version } => (
            "unsupported_workspace_session_schema",
            DataMigrationSubsystem::Workspace,
            RecoveryImpact::FeatureUnavailable,
            safe_relative_path("workspace/session.json"),
            true,
            Some(format!(
                "detected workspace schema {}",
                version
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "unknown".to_owned())
            )),
        ),
        DataMigrationBlocker::UnsupportedCommandHistorySchema { schema_version } => (
            "unsupported_command_history_schema",
            DataMigrationSubsystem::CommandHistory,
            RecoveryImpact::FeatureUnavailable,
            safe_relative_path("data/command.sqlite"),
            true,
            Some(format!("detected schema version {schema_version}")),
        ),
        DataMigrationBlocker::CorruptCommandHistoryDatabase => (
            "corrupt_command_history_database",
            DataMigrationSubsystem::CommandHistory,
            RecoveryImpact::FeatureUnavailable,
            safe_relative_path("data/command.sqlite"),
            true,
            None,
        ),
        DataMigrationBlocker::OrphanedMigrationData => (
            "orphaned_migration_data",
            DataMigrationSubsystem::MigrationJournal,
            RecoveryImpact::Notice,
            safe_relative_path(".dustterm-migration"),
            true,
            None,
        ),
    };
    let suggested_actions = if impact == RecoveryImpact::RootProtected {
        recovery_root_actions()
    } else {
        maintenance_actions()
    };
    DataMigrationIssue {
        code: code.to_owned(),
        subsystem,
        impact,
        relative_path,
        auto_recoverable,
        detail,
        suggested_actions,
    }
}

fn issue_for_plan(plan: &QuarantineItemPlan) -> DataMigrationIssue {
    let relative = plan.relative_path.to_string_lossy().replace('\\', "/");
    let suggested_actions = if plan.impact == RecoveryImpact::RootProtected {
        recovery_root_actions()
    } else {
        maintenance_actions()
    };
    DataMigrationIssue {
        code: plan.reason_code.clone(),
        subsystem: plan.subsystem,
        impact: plan.impact,
        relative_path: safe_relative_path(&relative),
        auto_recoverable: plan.impact != RecoveryImpact::RootProtected,
        detail: plan.detail.clone(),
        suggested_actions,
    }
}

fn append_planning_conflict(
    blocker: &DataMigrationBlocker,
    extra_issues: &mut Vec<DataMigrationIssue>,
) {
    tracing::warn!(?blocker, "The linked migration edits conflict; all original files were kept and nothing was committed");
    extra_issues.push(issue_for_blocker(blocker));
}

fn append_recoverable_blocker(
    root: &Path,
    blocker: &DataMigrationBlocker,
    plans: &mut Vec<QuarantineItemPlan>,
    extra_issues: &mut Vec<DataMigrationIssue>,
) {
    if let Some(generated) = plans_for_blocker(root, blocker) {
        if generated.is_empty() {
            extra_issues.push(issue_for_blocker(blocker));
        } else {
            plans.extend(generated);
        }
    } else {
        extra_issues.push(issue_for_blocker(blocker));
    }
}

fn plans_for_blocker(
    root: &Path,
    blocker: &DataMigrationBlocker,
) -> Option<Vec<QuarantineItemPlan>> {
    let (subsystem, paths, reason_code, impact, detail): (
        DataMigrationSubsystem,
        Vec<&str>,
        &str,
        RecoveryImpact,
        Option<String>,
    ) = match blocker {
        DataMigrationBlocker::MarkerCorrupt => (
            DataMigrationSubsystem::FormatMarker,
            vec![marker::MARKER_FILE_NAME],
            "marker_corrupt",
            RecoveryImpact::Notice,
            Some("The format marker file is damaged".to_owned()),
        ),
        DataMigrationBlocker::UnsupportedDataFormat { data_format } => (
            DataMigrationSubsystem::FormatMarker,
            vec![marker::MARKER_FILE_NAME],
            "unsupported_data_format",
            RecoveryImpact::Notice,
            Some(format!("detected data format {data_format}")),
        ),
        DataMigrationBlocker::UnsupportedMigrationContract { migration_contract } => (
            DataMigrationSubsystem::FormatMarker,
            vec![marker::MARKER_FILE_NAME],
            "unsupported_migration_contract",
            RecoveryImpact::Notice,
            Some(format!("detected migration contract {migration_contract}")),
        ),
        DataMigrationBlocker::PendingLegacyTransaction { relative_path } => (
            DataMigrationSubsystem::LegacyTransaction,
            vec![relative_path.as_str()],
            "pending_legacy_transaction",
            RecoveryImpact::Notice,
            None,
        ),
        DataMigrationBlocker::CorruptLegacyTransaction { relative_path } => (
            DataMigrationSubsystem::LegacyTransaction,
            vec![relative_path.as_str()],
            "corrupt_legacy_transaction",
            RecoveryImpact::Notice,
            None,
        ),
        DataMigrationBlocker::CorruptMigrationJournal => (
            DataMigrationSubsystem::MigrationJournal,
            vec![".dustterm-migration/active.json"],
            "corrupt_migration_journal",
            RecoveryImpact::Notice,
            None,
        ),
        DataMigrationBlocker::OrphanedMigrationData => (
            DataMigrationSubsystem::MigrationJournal,
            vec![".dustterm-migration"],
            "orphaned_migration_data",
            RecoveryImpact::Notice,
            None,
        ),
        DataMigrationBlocker::InputConflict { relative_path } => {
            let subsystem = subsystem_for_path(relative_path);
            (
                subsystem,
                vec![relative_path.as_str()],
                "input_conflict",
                impact_for_subsystem(subsystem),
                None,
            )
        }
        DataMigrationBlocker::ManagedDataInvalid { relative_path } => {
            let subsystem = subsystem_for_path(relative_path);
            (
                subsystem,
                vec![relative_path.as_str()],
                "managed_data_invalid",
                impact_for_subsystem(subsystem),
                None,
            )
        }
        DataMigrationBlocker::WindowStateNotMigratable => (
            DataMigrationSubsystem::WindowState,
            vec!["window-state.json"],
            "window_state_not_migratable",
            RecoveryImpact::FeatureUnavailable,
            None,
        ),
        DataMigrationBlocker::UnsupportedWorkspaceSessionSchema { version } => (
            DataMigrationSubsystem::Workspace,
            vec!["workspace/session.json"],
            "unsupported_workspace_session_schema",
            RecoveryImpact::FeatureUnavailable,
            Some(format!(
                "detected workspace schema {}",
                version
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "unknown".to_owned())
            )),
        ),
        DataMigrationBlocker::UnsupportedCommandHistorySchema { schema_version } => (
            DataMigrationSubsystem::CommandHistory,
            vec![
                "data/command.sqlite",
                "data/command.sqlite-wal",
                "data/command.sqlite-shm",
            ],
            "unsupported_command_history_schema",
            RecoveryImpact::FeatureUnavailable,
            Some(format!("detected schema version {schema_version}")),
        ),
        DataMigrationBlocker::CorruptCommandHistoryDatabase => (
            DataMigrationSubsystem::CommandHistory,
            vec![
                "data/command.sqlite",
                "data/command.sqlite-wal",
                "data/command.sqlite-shm",
            ],
            "corrupt_command_history_database",
            RecoveryImpact::FeatureUnavailable,
            None,
        ),
        _ => return None,
    };
    let mut plans = Vec::new();
    for path in paths {
        let Some(safe) = safe_relative_path(path) else {
            continue;
        };
        if !path_exists_without_following(&root.join(&safe)).unwrap_or(false) {
            continue;
        }
        plans.push(QuarantineItemPlan {
            subsystem,
            relative_path: PathBuf::from(safe),
            reason_code: reason_code.to_owned(),
            impact,
            detail: detail.clone(),
            remove_after_backup: true,
        });
    }
    Some(plans)
}

fn subsystem_for_path(path: &str) -> DataMigrationSubsystem {
    let normalized = path.replace('\\', "/");
    if normalized == marker::MARKER_FILE_NAME {
        return DataMigrationSubsystem::FormatMarker;
    }
    if normalized == ".dustterm-migration" || normalized.starts_with(".dustterm-migration/") {
        return DataMigrationSubsystem::MigrationJournal;
    }
    if normalized == "storage-manifest.toml"
        || normalized == ".storage-transactions"
        || normalized.starts_with(".storage-transactions/")
    {
        return DataMigrationSubsystem::LegacyTransaction;
    }
    match normalized.split('/').next().unwrap_or_default() {
        "secrets" => DataMigrationSubsystem::Vault,
        "workspace" => DataMigrationSubsystem::Workspace,
        "sync" => DataMigrationSubsystem::Sync,
        "data" if normalized.starts_with("data/command.sqlite") => {
            DataMigrationSubsystem::CommandHistory
        }
        "data"
            if normalized.starts_with("data/port-forwards/")
                || normalized == "data/transfer-recovery.json" =>
        {
            DataMigrationSubsystem::OperationalState
        }
        "window-state.json" => DataMigrationSubsystem::WindowState,
        _ => DataMigrationSubsystem::Configuration,
    }
}

fn impact_for_subsystem(subsystem: DataMigrationSubsystem) -> RecoveryImpact {
    match subsystem {
        DataMigrationSubsystem::Root => RecoveryImpact::RootProtected,
        DataMigrationSubsystem::Configuration => RecoveryImpact::ConfigurationReadOnly,
        DataMigrationSubsystem::FormatMarker
        | DataMigrationSubsystem::MigrationJournal
        | DataMigrationSubsystem::LegacyTransaction
        | DataMigrationSubsystem::OperationalState => RecoveryImpact::Notice,
        _ => RecoveryImpact::FeatureUnavailable,
    }
}

fn safe_relative_path(path: &str) -> Option<String> {
    let normalized = path.replace('\\', "/");
    if normalized.is_empty()
        || normalized.starts_with('/')
        || normalized.contains(':')
        || normalized.contains('\0')
    {
        return None;
    }
    let mut parts = Vec::new();
    for part in normalized.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        parts.push(part);
    }
    let candidate = Path::new(&normalized);
    if !candidate
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return None;
    }
    let candidate_path = parts.iter().collect::<PathBuf>();
    if candidate_path.is_absolute() {
        return None;
    }
    Some(parts.join("/"))
}

#[allow(dead_code)]
fn inspection(
    readiness: DataMigrationReadiness,
    data_format: Option<u32>,
    migration_contract: Option<u32>,
    blockers: Vec<DataMigrationBlocker>,
    notices: Vec<DataMigrationNotice>,
    recovery_pending: bool,
) -> DataMigrationInspection {
    assemble_inspection(InspectionParts {
        readiness,
        data_format,
        migration_contract,
        blockers,
        notices,
        recovery_pending,
        ..InspectionParts::default()
    })
    .inspection
}

fn io_error(context: &'static str) -> impl FnOnce(io::Error) -> AppError {
    move |source| AppError::infrastructure_with_source(context, source)
}

fn valid_old_journal_entry(entry: &OldJournalEntry) -> bool {
    !entry.relative_path.trim().is_empty()
        && entry.before_revision.len() == 64
        && entry
            .before_revision
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
        && !entry.after_source.is_empty()
}

fn edit_path_is_safe(root: &Path, relative: &Path, before: Option<&[u8]>) -> bool {
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return false;
    }
    let mut current = root.to_path_buf();
    let parts = relative.components().collect::<Vec<_>>();
    let mut missing_parent = false;
    for (index, part) in parts.iter().enumerate() {
        current.push(part.as_os_str());
        if missing_parent {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink()
                    || if index + 1 == parts.len() {
                        !metadata.is_file()
                    } else {
                        !metadata.is_dir()
                    }
                {
                    return false;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && before.is_none() => {
                missing_parent = true;
            }
            Err(_) => return false,
        }
    }
    if missing_parent {
        return true;
    }
    match (before, fs::read(current)) {
        (Some(expected), Ok(actual)) => expected == actual,
        (None, Err(error)) if error.kind() == io::ErrorKind::NotFound => true,
        _ => false,
    }
}
