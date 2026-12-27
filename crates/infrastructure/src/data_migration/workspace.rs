//! Fills missing fields of workspace v3 during the migration only.

use std::{collections::BTreeMap, path::PathBuf};

use dustterm_application::{AppError, AppResult, workspace::WorkspaceSessionDocument};
use serde_json::{Value, json};

use std::path::Path;

use dustterm_application::data_migration::{DataMigrationSubsystem, RecoveryImpact};

use super::{FileEdit, inspection::read_optional_regular_file};

mod file_workspace;
pub(crate) mod outcome;

use outcome::PlannerOutcome;

const SESSION_RELATIVE_PATH: &str = "workspace/session.json";
const MAX_SESSION_BYTES: u64 = 16 * 1024 * 1024;

pub(super) fn normalize_workspace_bytes(source: &[u8]) -> AppResult<Option<Vec<u8>>> {
    let mut value: Value = serde_json::from_slice(source)
        .map_err(|_| AppError::configuration_corrupt("Workspace session"))?;
    if value.get("version").and_then(Value::as_u64) != Some(3) {
        return Err(AppError::configuration_corrupt("Workspace session"));
    }
    let panes = value
        .as_object_mut()
        .and_then(|root| root.get_mut("terminalPanes"))
        .and_then(Value::as_array_mut)
        .ok_or_else(|| AppError::configuration_corrupt("Workspace session"))?;

    let mut changed = false;
    for pane in panes {
        let fields = pane
            .as_object_mut()
            .ok_or_else(|| AppError::configuration_corrupt("Workspace session"))?;
        if matches!(fields.get("prompt"), None | Some(Value::Null)) {
            fields.insert("prompt".to_owned(), json!("PS>"));
            changed = true;
        }
        if matches!(fields.get("status"), None | Some(Value::Null)) {
            fields.insert("status".to_owned(), json!("offline"));
            changed = true;
        }
    }

    WorkspaceSessionDocument::try_from_value(value.clone())
        .map_err(|_| AppError::configuration_corrupt("Workspace session"))?;
    changed |= file_workspace::aggregate(&mut value)?;
    if !changed {
        return Ok(None);
    }
    let after = serde_json::to_vec(&value)
        .map_err(|_| AppError::infrastructure("Could not encode the migrated workspace session"))?;
    Ok(Some(after))
}

pub(super) fn validate_current_workspace_bytes(source: &[u8]) -> AppResult<()> {
    let mut value: Value = serde_json::from_slice(source)
        .map_err(|_| AppError::configuration_corrupt("Workspace session"))?;
    let document = WorkspaceSessionDocument::try_from_value(value.clone())
        .map_err(|_| AppError::configuration_corrupt("Workspace session"))?;
    if document
        .workspace_snapshot()?
        .terminal_tabs
        .iter()
        .any(|tab| {
            matches!(
                tab,
                dustterm_application::workspace::WorkspaceSessionTab::WorkspaceFile { .. }
            )
        })
    {
        return Err(AppError::configuration_corrupt(
            "The workspace still contains old file tabs",
        ));
    }
    file_workspace::aggregate(&mut value)?;
    Ok(())
}

pub(super) fn plan_workspace_migration(
    before: Option<Vec<u8>>,
    profile_mapping: &BTreeMap<String, String>,
) -> AppResult<Option<FileEdit>> {
    let Some(before) = before else {
        return Ok(None);
    };
    let normalized = normalize_workspace_bytes(&before)?;
    let mut value: Value = serde_json::from_slice(normalized.as_deref().unwrap_or(&before))
        .map_err(|_| AppError::configuration_corrupt("Workspace session"))?;
    let changed = remap_known_profile_references(&mut value, profile_mapping)?;
    if normalized.is_none() && !changed {
        return Ok(None);
    }
    WorkspaceSessionDocument::try_from_value(value.clone())
        .map_err(|_| AppError::configuration_corrupt("Workspace session"))?;
    let after = serde_json::to_vec(&value)
        .map_err(|_| AppError::infrastructure("Could not encode the migrated workspace session"))?;
    Ok(Some(FileEdit {
        relative_path: PathBuf::from(SESSION_RELATIVE_PATH),
        before: Some(before),
        after,
    }))
}

pub(super) fn plan_workspace_migration_outcome(
    root: &Path,
    profile_mapping: &BTreeMap<String, String>,
) -> AppResult<PlannerOutcome> {
    let mut outcome = PlannerOutcome::new();
    let relative = Path::new(SESSION_RELATIVE_PATH);
    match read_optional_regular_file(root, relative, MAX_SESSION_BYTES) {
        Ok(None) => return Ok(outcome),
        Ok(Some(before)) => match plan_workspace_migration(Some(before), profile_mapping) {
            Ok(Some(edit)) => outcome.push_edit(edit),
            Ok(None) => {}
            Err(_) => outcome.push_quarantine(
                DataMigrationSubsystem::Workspace,
                relative,
                "corrupt_workspace_session",
                RecoveryImpact::Notice,
                Some("The workspace session cannot be parsed or is not supported by the current format".to_owned()),
                true,
            ),
        },
        Err(_) => outcome.push_issue(
            "unsafe_workspace_session_path",
            DataMigrationSubsystem::Workspace,
            RecoveryImpact::Notice,
            Some(SESSION_RELATIVE_PATH.to_owned()),
            Some("The workspace session path is not a regular file that can be read safely".to_owned()),
        ),
    }
    Ok(outcome)
}

pub(super) fn validate_current_workspace_outcome(root: &Path) -> AppResult<PlannerOutcome> {
    let mut outcome = PlannerOutcome::new();
    let relative = Path::new(SESSION_RELATIVE_PATH);
    match read_optional_regular_file(root, relative, MAX_SESSION_BYTES) {
        Ok(Some(bytes)) => {
            if validate_current_workspace_bytes(&bytes).is_err() {
                outcome.push_quarantine(
                    DataMigrationSubsystem::Workspace,
                    relative,
                    "incompatible_workspace_session",
                    RecoveryImpact::Notice,
                    Some("The workspace session contains incompatible content".to_owned()),
                    true,
                );
            }
        }
        Ok(None) => {}
        Err(_) => outcome.push_issue(
            "unsafe_workspace_session_path",
            DataMigrationSubsystem::Workspace,
            RecoveryImpact::Notice,
            Some(SESSION_RELATIVE_PATH.to_owned()),
            Some("The workspace session path is not a regular file that can be read safely".to_owned()),
        ),
    }
    Ok(outcome)
}

fn remap_known_profile_references(
    value: &mut Value,
    mapping: &BTreeMap<String, String>,
) -> AppResult<bool> {
    let root = value
        .as_object_mut()
        .ok_or_else(|| AppError::configuration_corrupt("Workspace session"))?;
    let mut changed = remap_prefixed_field(root, "selectedMachineId", "profile:", mapping, false);
    if let Some(machines) = root
        .get_mut("sidebarMachines")
        .and_then(Value::as_array_mut)
    {
        for machine in machines {
            if let Some(fields) = machine.as_object_mut() {
                changed |= remap_prefixed_field(fields, "id", "profile:", mapping, false);
            }
        }
    }
    if let Some(panes) = root.get_mut("terminalPanes").and_then(Value::as_array_mut) {
        for pane in panes {
            let fields = pane
                .as_object_mut()
                .ok_or_else(|| AppError::configuration_corrupt("Workspace session"))?;
            changed |= remap_prefixed_field(fields, "machineId", "profile:", mapping, false);
            if fields.get("mode").and_then(Value::as_str) == Some("local") {
                changed |= remap_id_field(fields, "profileId", mapping);
            }
            if let Some(target) = fields.get_mut("target").and_then(Value::as_object_mut)
                && target.get("kind").and_then(Value::as_str) == Some("local")
            {
                changed |= remap_id_field(target, "profileId", mapping);
            }
            if let Some(tmux) = fields.get_mut("tmuxBinding").and_then(Value::as_object_mut) {
                changed |= remap_prefixed_field(tmux, "targetRef", "local:", mapping, true);
            }
        }
    }
    if let Some(tabs) = root.get_mut("terminalTabs").and_then(Value::as_array_mut) {
        for tab in tabs {
            if let Some(fields) = tab.as_object_mut() {
                changed |= remap_prefixed_field(fields, "machineId", "profile:", mapping, false);
                if let Some(target) = fields.get_mut("target").and_then(Value::as_object_mut)
                    && target.get("kind").and_then(Value::as_str) == Some("local")
                {
                    changed |= remap_id_field(target, "profileId", mapping);
                }
            }
        }
    }
    Ok(changed)
}

fn remap_id_field(
    fields: &mut serde_json::Map<String, Value>,
    key: &str,
    mapping: &BTreeMap<String, String>,
) -> bool {
    let Some(replacement) = fields
        .get(key)
        .and_then(Value::as_str)
        .and_then(|id| mapping.get(id))
    else {
        return false;
    };
    fields.insert(key.to_owned(), Value::String(replacement.clone()));
    true
}

pub(super) fn remap_reference(
    value: &str,
    prefix: &str,
    mapping: &BTreeMap<String, String>,
    socket_suffix: bool,
) -> Option<String> {
    let remaining = value.strip_prefix(prefix)?;
    let (id, suffix) = if socket_suffix {
        remaining
            .split_once('|')
            .map_or((remaining, ""), |(id, _)| (id, &remaining[id.len()..]))
    } else {
        (remaining, "")
    };
    let next = mapping.get(id)?;
    Some(format!("{prefix}{next}{suffix}"))
}

fn remap_prefixed_field(
    fields: &mut serde_json::Map<String, Value>,
    key: &str,
    prefix: &str,
    mapping: &BTreeMap<String, String>,
    socket_suffix: bool,
) -> bool {
    let replacement = fields
        .get(key)
        .and_then(Value::as_str)
        .and_then(|value| remap_reference(value, prefix, mapping, socket_suffix));
    if let Some(replacement) = replacement {
        fields.insert(key.to_owned(), Value::String(replacement));
        true
    } else {
        false
    }
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_workspace_unit.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/support/data_migration_file_workspace_unit.rs"]
mod file_workspace_tests;
