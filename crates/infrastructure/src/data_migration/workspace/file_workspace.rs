//! Groups old file tabs during the migration only.

use std::collections::{BTreeMap, BTreeSet};

use dustterm_application::{
    AppError, AppResult,
    workspace::{WorkspaceSessionDocument, WorkspaceSessionTab, WorkspaceTargetRef},
};
use dustterm_domain::files::RemotePath;
use serde_json::{Map, Value, json};

pub(super) fn aggregate(value: &mut Value) -> AppResult<bool> {
    let document =
        WorkspaceSessionDocument::try_from_value(value.clone()).map_err(|_| invalid())?;
    let snapshot = document.workspace_snapshot().map_err(|_| invalid())?;
    let mut groups = BTreeMap::<String, Vec<usize>>::new();
    let mut current = BTreeSet::new();
    for (index, tab) in snapshot.terminal_tabs.iter().enumerate() {
        match tab {
            WorkspaceSessionTab::WorkspaceFile { target, .. } => {
                groups
                    .entry(filesystem_key(target)?)
                    .or_default()
                    .push(index);
            }
            WorkspaceSessionTab::FileWorkspace { target, .. } => {
                let filesystem = filesystem_key(target)?;
                if !current.insert(filesystem) {
                    return Err(invalid());
                }
            }
            _ => {}
        }
    }
    if groups.is_empty() {
        return Ok(false);
    }
    if groups.keys().any(|key| current.contains(key)) {
        return Err(invalid());
    }
    let rows = value
        .get("terminalTabs")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let mut replacements = BTreeMap::new();
    let mut removed = BTreeSet::new();
    let mut used_ids = snapshot
        .terminal_tabs
        .iter()
        .map(|tab| tab.id().as_str().to_owned())
        .collect::<BTreeSet<_>>();
    for tab in &snapshot.terminal_tabs {
        if let WorkspaceSessionTab::FileWorkspace { state, .. } = tab {
            used_ids.extend(state.items.iter().map(|item| item.id().as_str().to_owned()));
            used_ids.extend(state.source_tab_ids.iter().map(|id| id.as_str().to_owned()));
        }
    }
    for indices in groups.values() {
        let first = indices[0];
        let active = indices.iter().copied().find(|index| {
            snapshot.active_tab_id.as_ref() == Some(snapshot.terminal_tabs[*index].id())
        });
        let owner_index = active.unwrap_or(first);
        let owner = &snapshot.terminal_tabs[owner_index];
        let WorkspaceSessionTab::WorkspaceFile { target, path, .. } = owner else {
            return Err(invalid());
        };
        let mut state_items = Vec::<Value>::new();
        let directory_id = available_directory_id(owner.id().as_str(), &mut used_ids)?;
        state_items.push(
            json!({"id":directory_id,"kind":"directory","path":parent_directory(target, path)?}),
        );
        let mut active_item = None;
        let mut sources = Vec::new();
        let mut document_keys = Vec::<String>::new();
        for index in indices {
            let row = rows[*index].as_object().ok_or_else(invalid)?;
            let id = snapshot.terminal_tabs[*index].id().as_str();
            sources.push(json!(id));
            let mut item = row.clone();
            item.insert("kind".into(), json!("document"));
            let key = endpoint_path_key(
                target,
                item.get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?,
            )?;
            let compatible = state_items
                .iter()
                .enumerate()
                .skip(1)
                .find(|(offset, _)| document_keys[*offset - 1] == key)
                .map(|(offset, _)| offset);
            let actual_id = if let Some(offset) = compatible {
                if !compatible_document(&state_items[offset], &item) {
                    return Err(invalid());
                }
                if item.get("access").and_then(Value::as_str) == Some("readonly") {
                    state_items[offset]["access"] = json!("readonly");
                }
                state_items[offset].get("id").cloned().ok_or_else(invalid)?
            } else {
                state_items.push(Value::Object(item));
                document_keys.push(key);
                json!(id)
            };
            if *index == owner_index {
                active_item = Some(actual_id);
            }
            if *index != first {
                removed.insert(*index);
            }
        }
        let readonly_paths = state_items
            .iter()
            .enumerate()
            .skip(1)
            .filter(|(_, item)| item.get("access").and_then(Value::as_str) == Some("readonly"))
            .map(|(offset, _)| document_keys[offset - 1].clone())
            .collect::<BTreeSet<_>>();
        for (offset, item) in state_items.iter_mut().enumerate().skip(1) {
            if readonly_paths.contains(&document_keys[offset - 1]) {
                item["access"] = json!("readonly");
            }
        }
        let mut row = rows[owner_index].as_object().cloned().ok_or_else(invalid)?;
        for key in ["path", "rootPath", "access", "source"] {
            row.remove(key);
        }
        let label = match target {
            WorkspaceTargetRef::Local { .. } => "Local".to_owned(),
            WorkspaceTargetRef::Ssh { host_id } => host_id.as_str().to_owned(),
            WorkspaceTargetRef::DockerContainer { container_id, .. } => container_id.clone(),
            _ => return Err(invalid()),
        };
        row.insert("title".into(), json!(format!("{label} · file")));
        row.insert("kind".into(), json!("fileWorkspace"));
        row.insert("stateVersion".into(), json!(1));
        row.insert(
            "state".into(),
            json!({"items":state_items,"activeItemId":active_item,"sourceTabIds":sources}),
        );
        replacements.insert(first, Value::Object(row));
    }
    let next = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            if let Some(replacement) = replacements.remove(&index) {
                Some(replacement)
            } else if removed.contains(&index) {
                None
            } else {
                Some(row.clone())
            }
        })
        .collect::<Vec<_>>();
    value["terminalTabs"] = Value::Array(next);
    WorkspaceSessionDocument::try_from_value(value.clone()).map_err(|_| invalid())?;
    Ok(true)
}

fn filesystem_key(target: &WorkspaceTargetRef) -> AppResult<String> {
    match target {
        WorkspaceTargetRef::Local { .. } => Ok("local".into()),
        WorkspaceTargetRef::Ssh { host_id } => Ok(format!("ssh:{}", host_id.as_str())),
        WorkspaceTargetRef::DockerContainer {
            host_id,
            container_id,
            runtime,
            ..
        } => Ok(json!([
            "container",
            host_id.as_str(),
            format!("{runtime:?}"),
            container_id
        ])
        .to_string()),
        _ => Err(invalid()),
    }
}

fn endpoint_path_key(target: &WorkspaceTargetRef, path: &str) -> AppResult<String> {
    match target {
        WorkspaceTargetRef::Local { .. } => {
            if path.is_empty() || path.chars().any(char::is_control) {
                return Err(invalid());
            }
            Ok(path.to_owned())
        }
        WorkspaceTargetRef::Ssh { .. } => RemotePath::parse(path)
            .map(|path| path.as_str().to_owned())
            .map_err(|_| invalid()),
        WorkspaceTargetRef::DockerContainer { .. } => RemotePath::parse_container(path)
            .map(|path| path.as_str().to_owned())
            .map_err(|_| invalid()),
        _ => Err(invalid()),
    }
}

fn parent_directory(target: &WorkspaceTargetRef, path: &str) -> AppResult<String> {
    let key = endpoint_path_key(target, path)?;
    if matches!(target, WorkspaceTargetRef::Local { .. }) {
        return Ok(std::path::Path::new(&key)
            .parent()
            .and_then(|parent| parent.to_str())
            .filter(|parent| !parent.is_empty())
            .unwrap_or(".")
            .to_owned());
    }
    let path = RemotePath::parse(&key).map_err(|_| invalid())?;
    Ok(path.parent().unwrap_or(path).as_str().to_owned())
}

fn compatible_document(existing: &Value, item: &Map<String, Value>) -> bool {
    let Some(existing) = existing.as_object() else {
        return false;
    };
    let mut left = existing.clone();
    let mut right = item.clone();
    for key in ["id", "access", "tabGroupId"] {
        left.remove(key);
        right.remove(key);
    }
    left == right
}

fn available_directory_id(owner: &str, used: &mut BTreeSet<String>) -> AppResult<String> {
    for suffix in 0u64.. {
        let id = format!("{owner}:directory:{suffix}");
        if used.insert(id.clone()) {
            return Ok(id);
        }
    }
    Err(invalid())
}

fn invalid() -> AppError {
    AppError::configuration_corrupt("Workspace file aggregation")
}
