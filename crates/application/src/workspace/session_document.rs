//! Typed codec for workspace session v3; unknown fields are kept.

use std::collections::{BTreeMap, BTreeSet};

use dustterm_domain::{
    identity::{HostId, PaneId, TabId},
    workspace::{SplitDirection, TerminalLayoutNode},
};
use serde_json::{Map, Value, json};

use super::WorkspaceSessionInvalidReason;

mod file_workspace;
pub use file_workspace::{FileWorkspaceItem, FileWorkspaceState};

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WorkspaceTabGroupId(String);

impl WorkspaceTabGroupId {
    pub fn parse(value: &str) -> Result<Self, WorkspaceSessionInvalidReason> {
        if value.is_empty() || value.chars().any(char::is_control) {
            return Err(WorkspaceSessionInvalidReason::InvalidSchema);
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceTabGroup {
    pub title: String,
    pub color: Option<WorkspaceTabGroupColor>,
    pub collapsed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkspaceTabGroupColor {
    Blue,
    Pink,
    Purple,
    Mint,
    Amber,
    Teal,
    Orange,
    Gray,
    Custom(String),
    Unsupported(String),
}

impl WorkspaceTabGroupColor {
    pub fn parse_custom_hex(raw: &str) -> Option<Self> {
        normalize_custom_group_hex(raw).map(Self::Custom)
    }

    pub fn custom_rgb(&self) -> Option<u32> {
        let Self::Custom(raw) = self else {
            return None;
        };
        let normalized = normalize_custom_group_hex(raw)?;
        u32::from_str_radix(&normalized[1..], 16).ok()
    }
}

fn normalize_custom_group_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", hex.to_ascii_lowercase()))
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkspaceTargetRef {
    Local {
        profile_id: Option<String>,
    },
    Ssh {
        host_id: HostId,
    },
    Telnet {
        host_id: HostId,
    },
    Serial {
        host_id: HostId,
    },
    DockerContainer {
        host_id: HostId,
        container_id: String,
        runtime: WorkspaceContainerRuntime,
        container_name: Option<String>,
        user: Option<String>,
        workdir: Option<String>,
    },
    Unavailable {
        raw: Value,
        reason: WorkspaceTargetUnavailableReason,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceContainerRuntime {
    Docker,
    Podman,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceTargetUnavailableReason {
    Malformed,
    UnknownKind,
    InvalidHostId,
    MissingContainerId,
    UnknownRuntime,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspacePaneMode {
    Local,
    Ssh,
    Telnet,
    Serial,
    Container,
    Preview,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceMachineStatus {
    Online,
    Offline,
    Warning,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceLocalMachineScope {
    Sidebar,
    Workspace,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceSessionPane {
    pub id: PaneId,
    pub title: String,
    pub machine_id: String,
    pub mode: WorkspacePaneMode,
    pub target: Option<WorkspaceTargetRef>,
    pub remote_host_id: Option<HostId>,
    pub container_id: Option<String>,
    pub profile_id: Option<String>,
    pub shell: Option<String>,
    pub args: Option<Vec<String>>,
    pub cwd: Option<String>,
    pub current_cwd: Option<String>,
    pub env: Option<BTreeMap<String, String>>,
    pub remote_command: Option<String>,
    pub tmux_binding: Option<WorkspaceTmuxBinding>,
    pub prompt: String,
    pub status: WorkspaceMachineStatus,
    pub latency_ms: Option<f64>,
    pub local_machine_scope: Option<WorkspaceLocalMachineScope>,
    pub output_history: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceTmuxBinding {
    pub target_ref: String,
    pub session_id: String,
    pub session_name: String,
    pub attached_at: String,
    pub socket_name: Option<String>,
    pub socket_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkspaceSessionTab {
    Terminal {
        id: TabId,
        tab_group_id: Option<WorkspaceTabGroupId>,
        title: String,
        machine_id: String,
        layout: TerminalLayoutNode,
    },
    SftpTransfer {
        id: TabId,
        tab_group_id: Option<WorkspaceTabGroupId>,
        title: String,
        machine_id: String,
        left_host_id: Option<HostId>,
        locked_left_host_id: Option<HostId>,
        right_host_id: Option<HostId>,
        external_launch_id: Option<String>,
        initial_left_path: Option<String>,
        initial_right_path: Option<String>,
        initial_right_selection: Option<String>,
    },
    FileWorkspace {
        id: TabId,
        tab_group_id: Option<WorkspaceTabGroupId>,
        title: String,
        machine_id: String,
        target: WorkspaceTargetRef,
        state: FileWorkspaceState,
    },
    WorkspaceFile {
        id: TabId,
        tab_group_id: Option<WorkspaceTabGroupId>,
        title: String,
        machine_id: String,
        target: WorkspaceTargetRef,
        path: String,
        root_path: Option<String>,
        access: WorkspaceFileAccess,
        source: WorkspaceFileSource,
    },
    Extension {
        id: TabId,
        tab_group_id: Option<WorkspaceTabGroupId>,
        title: String,
        content_id: String,
        state_version: u32,
        state: Value,
        extra_fields: Map<String, Value>,
    },
    Unsupported {
        id: TabId,
        tab_group_id: Option<WorkspaceTabGroupId>,
        title: String,
        kind: String,
        raw: Value,
    },
}

impl WorkspaceSessionTab {
    pub fn id(&self) -> &TabId {
        match self {
            Self::Terminal { id, .. }
            | Self::SftpTransfer { id, .. }
            | Self::FileWorkspace { id, .. }
            | Self::WorkspaceFile { id, .. }
            | Self::Extension { id, .. }
            | Self::Unsupported { id, .. } => id,
        }
    }

    pub fn title(&self) -> &str {
        match self {
            Self::Terminal { title, .. }
            | Self::SftpTransfer { title, .. }
            | Self::FileWorkspace { title, .. }
            | Self::WorkspaceFile { title, .. }
            | Self::Extension { title, .. }
            | Self::Unsupported { title, .. } => title,
        }
    }

    pub fn tab_group_id(&self) -> Option<&WorkspaceTabGroupId> {
        match self {
            Self::Terminal { tab_group_id, .. }
            | Self::SftpTransfer { tab_group_id, .. }
            | Self::FileWorkspace { tab_group_id, .. }
            | Self::WorkspaceFile { tab_group_id, .. }
            | Self::Extension { tab_group_id, .. }
            | Self::Unsupported { tab_group_id, .. } => tab_group_id.as_ref(),
        }
    }

    pub fn terminal_layout(&self) -> Option<&TerminalLayoutNode> {
        match self {
            Self::Terminal { layout, .. } => Some(layout),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceFileAccess {
    Readonly,
    Editable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceFileSource {
    Sftp,
    Container,
    ComposeYaml,
    Workspace,
    Local,
}

impl WorkspaceFileSource {
    fn validate_target(
        self,
        target: &WorkspaceTargetRef,
    ) -> Result<(), WorkspaceSessionInvalidReason> {
        match (self, target) {
            (Self::Workspace | Self::ComposeYaml, _)
            | (Self::Local, WorkspaceTargetRef::Local { .. })
            | (Self::Sftp, WorkspaceTargetRef::Ssh { .. })
            | (Self::Container, WorkspaceTargetRef::DockerContainer { .. })
            | (
                _,
                WorkspaceTargetRef::Unavailable { .. }
                | WorkspaceTargetRef::Telnet { .. }
                | WorkspaceTargetRef::Serial { .. },
            ) => Ok(()),
            _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceSessionSnapshot {
    pub pinned_containers: Vec<WorkspacePinnedContainer>,
    pub active_tab_id: Option<TabId>,
    pub focused_pane_id: Option<PaneId>,
    pub selected_machine_id: Option<String>,
    pub terminal_tabs: Vec<WorkspaceSessionTab>,
    pub terminal_panes: Vec<WorkspaceSessionPane>,
    pub tab_groups: BTreeMap<WorkspaceTabGroupId, WorkspaceTabGroup>,
    /// How much larger the text of a terminal tab is than in the settings; tabs with the usual
    /// size are left out.
    pub text_zoom: BTreeMap<TabId, i8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspacePinnedContainer {
    pub target: dustterm_domain::operations::ContainerTarget,
    pub name: String,
    pub description: String,
    pub group_id: Option<String>,
}

impl WorkspacePinnedContainer {
    pub fn stable_id(&self) -> String {
        use dustterm_domain::operations::ContainerRuntime;
        pinned_container_id(
            match self.target.runtime {
                ContainerRuntime::Docker => WorkspaceContainerRuntime::Docker,
                ContainerRuntime::Podman => WorkspaceContainerRuntime::Podman,
            },
            self.target.host_id.as_ref(),
            &self.target.container_id,
        )
    }
}

/// Id of a pinned container in the host list.
pub fn pinned_container_id(
    runtime: WorkspaceContainerRuntime,
    host_id: Option<&HostId>,
    container_id: &str,
) -> String {
    let runtime = container_runtime_str(runtime);
    format!("{runtime}:{}:{container_id}", host_id.map_or("", HostId::as_str))
}

impl WorkspaceSessionSnapshot {
    /// The same workspace with nothing open; pinned containers stay.
    pub fn without_tabs(mut self) -> Self {
        self.active_tab_id = None;
        self.focused_pane_id = None;
        self.terminal_tabs.clear();
        self.terminal_panes.clear();
        self.tab_groups.clear();
        self.text_zoom.clear();
        self
    }

    pub fn validate(&self) -> Result<(), WorkspaceSessionInvalidReason> {
        let mut pinned_container_ids = BTreeSet::new();
        for container in &self.pinned_containers {
            if container.target.host_id.is_none() {
                return Err(WorkspaceSessionInvalidReason::InvalidSchema);
            }
            if container.target.container_id.is_empty()
                || container.target.container_id.chars().any(char::is_control)
                || container.group_id.as_ref().is_some_and(|group_id| {
                    group_id.is_empty() || group_id.chars().any(char::is_control)
                })
                || !pinned_container_ids.insert(container.stable_id())
            {
                return Err(WorkspaceSessionInvalidReason::InvalidSchema);
            }
        }

        let tab_ids = self
            .terminal_tabs
            .iter()
            .map(|tab| tab.id().clone())
            .collect::<BTreeSet<_>>();
        if tab_ids.len() != self.terminal_tabs.len() {
            return Err(WorkspaceSessionInvalidReason::InvalidSchema);
        }
        let pane_ids = self
            .terminal_panes
            .iter()
            .map(|pane| pane.id.clone())
            .collect::<BTreeSet<_>>();
        if pane_ids.len() != self.terminal_panes.len() {
            return Err(WorkspaceSessionInvalidReason::InvalidSchema);
        }
        if self
            .active_tab_id
            .as_ref()
            .is_some_and(|id| !tab_ids.contains(id))
        {
            return Err(WorkspaceSessionInvalidReason::InvalidSchema);
        }

        let mut referenced_panes = BTreeSet::new();
        let mut file_source_ids = BTreeSet::new();
        let mut file_item_ids = BTreeSet::new();
        for tab in &self.terminal_tabs {
            if let WorkspaceSessionTab::FileWorkspace { id, state, .. } = tab {
                state.validate()?;
                for item in &state.items {
                    if !file_item_ids.insert(item.id().clone())
                        || (item.id() != id && tab_ids.contains(item.id()))
                    {
                        return Err(WorkspaceSessionInvalidReason::InvalidSchema);
                    }
                }
                for source_id in &state.source_tab_ids {
                    if !file_source_ids.insert(source_id.clone())
                        || (source_id != id && tab_ids.contains(source_id))
                    {
                        return Err(WorkspaceSessionInvalidReason::InvalidSchema);
                    }
                }
            }
            if let WorkspaceSessionTab::Extension { content_id, .. } = tab
                && (content_id.trim().is_empty() || content_id.chars().any(char::is_control))
            {
                return Err(WorkspaceSessionInvalidReason::InvalidSchema);
            }
            if tab
                .tab_group_id()
                .is_some_and(|group_id| !self.tab_groups.contains_key(group_id))
            {
                return Err(WorkspaceSessionInvalidReason::InvalidSchema);
            }
            if let Some(layout) = tab.terminal_layout() {
                layout
                    .validate()
                    .map_err(|_| WorkspaceSessionInvalidReason::InvalidSchema)?;
                for pane_id in layout.pane_ids() {
                    if !pane_ids.contains(&pane_id) || !referenced_panes.insert(pane_id) {
                        return Err(WorkspaceSessionInvalidReason::InvalidSchema);
                    }
                }
            }
        }

        if let Some(focused_pane_id) = &self.focused_pane_id {
            let active_layout = self
                .active_tab_id
                .as_ref()
                .and_then(|active_id| self.terminal_tabs.iter().find(|tab| tab.id() == active_id))
                .and_then(WorkspaceSessionTab::terminal_layout);
            if !active_layout.is_some_and(|layout| layout.contains_pane(focused_pane_id)) {
                return Err(WorkspaceSessionInvalidReason::InvalidSchema);
            }
        }
        Ok(())
    }

    fn validate_persistent_file_sources(&self) -> Result<(), WorkspaceSessionInvalidReason> {
        for tab in &self.terminal_tabs {
            match tab {
                WorkspaceSessionTab::FileWorkspace { target, state, .. } => {
                    for item in &state.items {
                        if let FileWorkspaceItem::Document { source, .. } = item {
                            source.validate_target(target)?;
                        }
                    }
                }
                WorkspaceSessionTab::WorkspaceFile { target, source, .. } => {
                    source.validate_target(target)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceSessionDocument {
    value: Value,
}

impl WorkspaceSessionDocument {
    pub fn empty_v3() -> Self {
        Self {
            value: json!({
                "version": 3,
                "activeTabId": "",
                "focusedPaneId": "",
                "selectedMachineId": "",
                "sidebarMachines": [],
                "terminalTabGroups": {},
                "terminalPanes": [],
                "terminalTabs": []
            }),
        }
    }

    pub fn try_from_value(value: Value) -> Result<Self, WorkspaceSessionInvalidReason> {
        let object = value
            .as_object()
            .ok_or(WorkspaceSessionInvalidReason::InvalidRoot)?;
        if object.get("version").and_then(Value::as_u64) != Some(3) {
            return Err(WorkspaceSessionInvalidReason::InvalidSchema);
        }
        for field in ["sidebarMachines", "terminalPanes", "terminalTabs"] {
            if !object.get(field).is_some_and(Value::is_array) {
                return Err(WorkspaceSessionInvalidReason::InvalidSchema);
            }
        }
        if contains_credential_material(&value) {
            return Err(WorkspaceSessionInvalidReason::CredentialMaterial);
        }
        let document = Self { value };
        document.workspace_snapshot()?;
        Ok(document)
    }

    pub fn as_value(&self) -> &Value {
        &self.value
    }

    pub fn into_value(self) -> Value {
        self.value
    }

    pub fn workspace_snapshot(
        &self,
    ) -> Result<WorkspaceSessionSnapshot, WorkspaceSessionInvalidReason> {
        decode_workspace_snapshot(&self.value)
    }

    pub fn update_known_fields(
        &mut self,
        snapshot: &WorkspaceSessionSnapshot,
    ) -> Result<(), WorkspaceSessionInvalidReason> {
        snapshot.validate()?;
        snapshot.validate_persistent_file_sources()?;
        let mut next = self.value.clone();
        let root = next
            .as_object_mut()
            .ok_or(WorkspaceSessionInvalidReason::InvalidRoot)?;
        update_pinned_sidebar(root, snapshot)?;
        let old_tabs = index_rows(root.get("terminalTabs"))?;
        let old_panes = index_rows(root.get("terminalPanes"))?;
        let old_groups = root
            .get("terminalTabGroups")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let tabs = snapshot
            .terminal_tabs
            .iter()
            .map(|tab| {
                let mut row = merge_tab(old_tabs.get(tab.id().as_str()), tab)?;
                if let Some(object) = row.as_object_mut() {
                    match snapshot.text_zoom.get(tab.id()) {
                        Some(zoom) => object.insert("textZoom".to_owned(), Value::from(*zoom)),
                        None => object.remove("textZoom"),
                    };
                }
                Ok(row)
            })
            .collect::<Result<Vec<_>, WorkspaceSessionInvalidReason>>()?;
        let panes = snapshot
            .terminal_panes
            .iter()
            .map(|pane| merge_pane(old_panes.get(pane.id.as_str()), pane))
            .collect::<Result<Vec<_>, _>>()?;
        let groups = snapshot
            .tab_groups
            .iter()
            .map(|(id, group)| {
                let raw = old_groups.get(id.as_str());
                (id.as_str().to_owned(), merge_group(raw, group))
            })
            .collect::<Map<_, _>>();

        root.insert("terminalTabs".to_owned(), Value::Array(tabs));
        root.insert("terminalPanes".to_owned(), Value::Array(panes));
        root.insert("terminalTabGroups".to_owned(), Value::Object(groups));
        root.insert(
            "activeTabId".to_owned(),
            Value::String(
                snapshot
                    .active_tab_id
                    .as_ref()
                    .map_or_else(String::new, |id| id.as_str().to_owned()),
            ),
        );
        root.insert(
            "focusedPaneId".to_owned(),
            Value::String(
                snapshot
                    .focused_pane_id
                    .as_ref()
                    .map_or_else(String::new, |id| id.as_str().to_owned()),
            ),
        );
        root.insert(
            "selectedMachineId".to_owned(),
            Value::String(snapshot.selected_machine_id.clone().unwrap_or_default()),
        );
        Self::try_from_value(next.clone())?;
        self.value = next;
        Ok(())
    }

    pub fn terminal_layouts(
        &self,
    ) -> Result<Vec<(TabId, TerminalLayoutNode)>, WorkspaceSessionInvalidReason> {
        Ok(self
            .workspace_snapshot()?
            .terminal_tabs
            .into_iter()
            .filter_map(|tab| match tab {
                WorkspaceSessionTab::Terminal { id, layout, .. } => Some((id, layout)),
                _ => None,
            })
            .collect())
    }
}

fn decode_workspace_snapshot(
    value: &Value,
) -> Result<WorkspaceSessionSnapshot, WorkspaceSessionInvalidReason> {
    let root = value
        .as_object()
        .ok_or(WorkspaceSessionInvalidReason::InvalidRoot)?;
    let panes = root
        .get("terminalPanes")
        .and_then(Value::as_array)
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?
        .iter()
        .map(decode_pane)
        .collect::<Result<Vec<_>, _>>()?;
    let groups = decode_groups(root.get("terminalTabGroups"))?;
    let tabs = root
        .get("terminalTabs")
        .and_then(Value::as_array)
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?
        .iter()
        .map(decode_tab)
        .collect::<Result<Vec<_>, _>>()?;
    // A damaged number is not worth losing the tabs.
    let text_zoom = root
        .get("terminalTabs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let zoom = i8::try_from(row.get("textZoom")?.as_i64()?).ok()?;
            Some((parse_tab_id(row.get("id")).ok()?, zoom))
        })
        .collect();
    let snapshot = WorkspaceSessionSnapshot {
        pinned_containers: root
            .get("sidebarMachines")
            .and_then(Value::as_array)
            .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?
            .iter()
            .map(decode_pinned_container)
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .flatten()
            .collect(),
        active_tab_id: decode_optional_identity::<TabId>(root.get("activeTabId"), TabId::parse)?,
        focused_pane_id: decode_optional_identity::<PaneId>(
            root.get("focusedPaneId"),
            PaneId::parse,
        )?,
        selected_machine_id: optional_string(root.get("selectedMachineId"))?,
        terminal_tabs: tabs,
        terminal_panes: panes,
        tab_groups: groups,
        text_zoom,
    };
    snapshot.validate()?;
    snapshot.validate_persistent_file_sources()?;
    Ok(snapshot)
}

fn update_pinned_sidebar(
    root: &mut Map<String, Value>,
    snapshot: &WorkspaceSessionSnapshot,
) -> Result<(), WorkspaceSessionInvalidReason> {
    let old_sidebar = root
        .get("sidebarMachines")
        .and_then(Value::as_array)
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    let mut retained_rows = Vec::with_capacity(old_sidebar.len());
    let mut old_pins = BTreeMap::new();
    for row in old_sidebar {
        if let Some(pin) = decode_pinned_container(row)? {
            old_pins.insert(pin.stable_id(), (pin, row.clone()));
        } else {
            retained_rows.push(row.clone());
        }
    }

    let had_removed = root.contains_key("removedSidebarMachineIds");
    let mut removed = match root.get("removedSidebarMachineIds") {
        Some(value) => value
            .as_array()
            .cloned()
            .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?,
        None => Vec::new(),
    };
    let previous_removed = removed.clone();
    let desired_ids = snapshot
        .pinned_containers
        .iter()
        .map(WorkspacePinnedContainer::stable_id)
        .collect::<BTreeSet<_>>();
    for id in old_pins.keys().filter(|id| !desired_ids.contains(*id)) {
        if !removed
            .iter()
            .any(|value| value.as_str() == Some(id.as_str()))
        {
            removed.push(Value::String(id.clone()));
        }
    }
    removed.retain(|value| value.as_str().is_none_or(|id| !desired_ids.contains(id)));

    let mut pins_by_host: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for container in &snapshot.pinned_containers {
        let id = container.stable_id();
        let host_id = container
            .target
            .host_id
            .as_ref()
            .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
        let host_id_str = host_id.as_str();
        let runtime = match container.target.runtime {
            dustterm_domain::operations::ContainerRuntime::Docker => "docker",
            dustterm_domain::operations::ContainerRuntime::Podman => "podman",
        };
        let mut row = old_pins
            .get(&id)
            .map(|(_, row)| row.clone())
            .unwrap_or_else(|| json!({}));
        let fields = row
            .as_object_mut()
            .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
        fields.extend(
            json!({
                "id": id,
                "kind": "dockerContainer",
                "name": container.name,
                "description": container.description,
                "parentMachineId": host_id_str,
                "containerId": container.target.container_id,
                "containerName": container.name,
                "runtime": runtime,
                "status": "offline",
                "tags": ["container", runtime],
                "target": {
                    "kind": "dockerContainer",
                    "hostId": host_id_str,
                    "containerId": container.target.container_id,
                    "containerName": container.name,
                    "runtime": runtime
                }
            })
            .as_object()
            .expect("object literal")
            .clone(),
        );
        set_optional_string(fields, "remoteGroupId", container.group_id.as_deref());
        pins_by_host
            .entry(host_id_str.to_owned())
            .or_default()
            .push(row);
    }

    let mut sidebar = Vec::with_capacity(retained_rows.len() + snapshot.pinned_containers.len());
    for row in retained_rows {
        let parent_id = row.get("id").and_then(Value::as_str).map(str::to_owned);
        sidebar.push(row);
        if let Some(children) = parent_id.and_then(|id| pins_by_host.remove(&id)) {
            sidebar.extend(children);
        }
    }
    for (_, children) in pins_by_host {
        sidebar.extend(children);
    }
    root.insert("sidebarMachines".to_owned(), Value::Array(sidebar));
    if had_removed || removed != previous_removed {
        root.insert("removedSidebarMachineIds".to_owned(), Value::Array(removed));
    }
    Ok(())
}

fn decode_pinned_container(
    row: &Value,
) -> Result<Option<WorkspacePinnedContainer>, WorkspaceSessionInvalidReason> {
    let Some(object) = row.as_object() else {
        return Ok(None);
    };
    if object.get("kind").and_then(Value::as_str) != Some("dockerContainer") {
        return Ok(None);
    }
    let target = decode_target(
        object
            .get("target")
            .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?,
    )?;
    let target = match target {
        WorkspaceTargetRef::DockerContainer {
            host_id,
            container_id,
            runtime,
            ..
        } => dustterm_domain::operations::ContainerTarget {
            host_id: Some(host_id),
            container_id,
            runtime: match runtime {
                WorkspaceContainerRuntime::Docker => {
                    dustterm_domain::operations::ContainerRuntime::Docker
                }
                WorkspaceContainerRuntime::Podman => {
                    dustterm_domain::operations::ContainerRuntime::Podman
                }
            },
        },
        _ => return Err(WorkspaceSessionInvalidReason::InvalidSchema),
    };
    let id = required_string(object.get("id"))?;
    let parent_id = required_string(object.get("parentMachineId"))?;
    let host_id = target
        .host_id
        .as_ref()
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    let runtime = match target.runtime {
        dustterm_domain::operations::ContainerRuntime::Docker => "docker",
        dustterm_domain::operations::ContainerRuntime::Podman => "podman",
    };
    if id != format!("{runtime}:{}:{}", host_id.as_str(), target.container_id)
        || parent_id != host_id.as_str()
    {
        return Err(WorkspaceSessionInvalidReason::InvalidSchema);
    }
    Ok(Some(WorkspacePinnedContainer {
        target,
        name: required_string(object.get("name"))?,
        description: optional_string(object.get("description"))?.unwrap_or_default(),
        group_id: optional_string(object.get("remoteGroupId"))?,
    }))
}

fn decode_groups(
    value: Option<&Value>,
) -> Result<BTreeMap<WorkspaceTabGroupId, WorkspaceTabGroup>, WorkspaceSessionInvalidReason> {
    let Some(value) = value else {
        return Ok(BTreeMap::new());
    };
    let object = value
        .as_object()
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    object
        .iter()
        .map(|(raw_id, value)| {
            let id = WorkspaceTabGroupId::parse(raw_id)?;
            let fields = value
                .as_object()
                .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
            let title = required_string(fields.get("title"))?;
            let color = fields.get("color").map(decode_group_color).transpose()?;
            let collapsed = optional_bool(fields.get("collapsed"))?.unwrap_or(false);
            Ok((
                id,
                WorkspaceTabGroup {
                    title,
                    color,
                    collapsed,
                },
            ))
        })
        .collect()
}

fn decode_group_color(
    value: &Value,
) -> Result<WorkspaceTabGroupColor, WorkspaceSessionInvalidReason> {
    let raw = value
        .as_str()
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    Ok(match raw {
        "blue" => WorkspaceTabGroupColor::Blue,
        "pink" => WorkspaceTabGroupColor::Pink,
        "purple" => WorkspaceTabGroupColor::Purple,
        "mint" => WorkspaceTabGroupColor::Mint,
        "amber" => WorkspaceTabGroupColor::Amber,
        "teal" => WorkspaceTabGroupColor::Teal,
        "orange" => WorkspaceTabGroupColor::Orange,
        "gray" => WorkspaceTabGroupColor::Gray,
        other => WorkspaceTabGroupColor::parse_custom_hex(other)
            .unwrap_or_else(|| WorkspaceTabGroupColor::Unsupported(other.to_owned())),
    })
}

fn decode_pane(value: &Value) -> Result<WorkspaceSessionPane, WorkspaceSessionInvalidReason> {
    let object = value
        .as_object()
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    let id = parse_pane_id(object.get("id"))?;
    let title = required_string(object.get("title"))?;
    let machine_id = required_string(object.get("machineId"))?;
    let mode = decode_pane_mode(object.get("mode"))?;
    let target = object
        .get("target")
        .filter(|value| !value.is_null())
        .map(decode_target)
        .transpose()?;
    let remote_host_id = optional_host_id(object.get("remoteHostId"))?;
    let container_id = optional_string(object.get("containerId"))?;
    let profile_id = optional_string(object.get("profileId"))?;
    let shell = optional_string(object.get("shell"))?;
    let args = optional_string_array(object.get("args"))?;
    let cwd = optional_string(object.get("cwd"))?;
    let current_cwd = optional_string(object.get("currentCwd"))?;
    let env = optional_string_map(object.get("env"))?;
    let remote_command = optional_string(object.get("remoteCommand"))?;
    let tmux_binding = object
        .get("tmuxBinding")
        .filter(|value| !value.is_null())
        .map(decode_tmux_binding)
        .transpose()?;
    let prompt = decode_prompt(object.get("prompt"))?;
    let status = decode_status(object.get("status"))?;
    let latency_ms = optional_f64(object.get("latencyMs"))?;
    let local_machine_scope = decode_local_scope(object.get("localMachineScope"))?;
    let output_history = optional_string(object.get("outputHistory"))?;
    Ok(WorkspaceSessionPane {
        id,
        title,
        machine_id,
        mode,
        target,
        remote_host_id,
        container_id,
        profile_id,
        shell,
        args,
        cwd,
        current_cwd,
        env,
        remote_command,
        tmux_binding,
        prompt,
        status,
        latency_ms,
        local_machine_scope,
        output_history,
    })
}

fn decode_target(value: &Value) -> Result<WorkspaceTargetRef, WorkspaceSessionInvalidReason> {
    let Some(object) = value.as_object() else {
        return Ok(unavailable_target(
            value,
            WorkspaceTargetUnavailableReason::Malformed,
        ));
    };
    let Some(kind) = object.get("kind").and_then(Value::as_str) else {
        return Ok(unavailable_target(
            value,
            WorkspaceTargetUnavailableReason::Malformed,
        ));
    };
    let invalid_host =
        || unavailable_target(value, WorkspaceTargetUnavailableReason::InvalidHostId);
    match kind {
        "local" => Ok(WorkspaceTargetRef::Local {
            profile_id: optional_string(object.get("profileId"))?,
        }),
        "ssh" | "telnet" | "serial" => {
            let Some(raw_host) = object.get("hostId").and_then(Value::as_str) else {
                return Ok(unavailable_target(
                    value,
                    WorkspaceTargetUnavailableReason::InvalidHostId,
                ));
            };
            let Ok(host_id) = HostId::parse(raw_host) else {
                return Ok(invalid_host());
            };
            Ok(match kind {
                "ssh" => WorkspaceTargetRef::Ssh { host_id },
                "telnet" => WorkspaceTargetRef::Telnet { host_id },
                _ => WorkspaceTargetRef::Serial { host_id },
            })
        }
        "dockerContainer" => {
            let Some(raw_host) = object.get("hostId").and_then(Value::as_str) else {
                return Ok(invalid_host());
            };
            let Ok(host_id) = HostId::parse(raw_host) else {
                return Ok(invalid_host());
            };
            let Some(container_id) = object.get("containerId").and_then(Value::as_str) else {
                return Ok(unavailable_target(
                    value,
                    WorkspaceTargetUnavailableReason::MissingContainerId,
                ));
            };
            if container_id.is_empty() || container_id.chars().any(char::is_control) {
                return Ok(unavailable_target(
                    value,
                    WorkspaceTargetUnavailableReason::MissingContainerId,
                ));
            }
            let runtime = match object
                .get("runtime")
                .and_then(Value::as_str)
                .unwrap_or("docker")
            {
                "docker" => WorkspaceContainerRuntime::Docker,
                "podman" => WorkspaceContainerRuntime::Podman,
                _ => {
                    return Ok(unavailable_target(
                        value,
                        WorkspaceTargetUnavailableReason::UnknownRuntime,
                    ));
                }
            };
            Ok(WorkspaceTargetRef::DockerContainer {
                host_id,
                container_id: container_id.to_owned(),
                runtime,
                container_name: optional_string(object.get("containerName"))?,
                user: optional_string(object.get("user"))?,
                workdir: optional_string(object.get("workdir"))?,
            })
        }
        _ => Ok(unavailable_target(
            value,
            WorkspaceTargetUnavailableReason::UnknownKind,
        )),
    }
}

fn unavailable_target(
    value: &Value,
    reason: WorkspaceTargetUnavailableReason,
) -> WorkspaceTargetRef {
    WorkspaceTargetRef::Unavailable {
        raw: value.clone(),
        reason,
    }
}

fn decode_tab(value: &Value) -> Result<WorkspaceSessionTab, WorkspaceSessionInvalidReason> {
    let object = value
        .as_object()
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    let id = parse_tab_id(object.get("id"))?;
    let title = required_string(object.get("title"))?;
    let tab_group_id = object
        .get("tabGroupId")
        .filter(|value| !value.is_null())
        .map(parse_group_id_value)
        .transpose()?;
    match object.get("kind").and_then(Value::as_str) {
        None | Some("terminal") => {
            let machine_id = optional_string(object.get("machineId"))?
                .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
            let layout = object
                .get("layout")
                .cloned()
                .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
            let layout: TerminalLayoutNode = serde_json::from_value(layout)
                .map_err(|_| WorkspaceSessionInvalidReason::InvalidSchema)?;
            layout
                .validate()
                .map_err(|_| WorkspaceSessionInvalidReason::InvalidSchema)?;
            Ok(WorkspaceSessionTab::Terminal {
                id,
                tab_group_id,
                title,
                machine_id,
                layout,
            })
        }
        Some("sftpTransfer") => Ok(WorkspaceSessionTab::SftpTransfer {
            id,
            tab_group_id,
            title,
            machine_id: optional_string(object.get("machineId"))?
                .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?,
            left_host_id: optional_host_id(object.get("leftHostId"))?,
            locked_left_host_id: optional_host_id(object.get("lockedLeftHostId"))?,
            right_host_id: optional_host_id(object.get("rightHostId"))?,
            external_launch_id: optional_string(object.get("externalLaunchId"))?,
            initial_left_path: optional_string(object.get("initialLeftPath"))?,
            initial_right_path: optional_string(object.get("initialRightPath"))?,
            initial_right_selection: optional_string(object.get("initialRightSelection"))?,
        }),
        Some("fileWorkspace") => Ok(WorkspaceSessionTab::FileWorkspace {
            id,
            tab_group_id,
            title,
            machine_id: required_string(object.get("machineId"))?,
            target: object
                .get("target")
                .map(decode_target)
                .transpose()?
                .unwrap_or_else(|| {
                    unavailable_target(&Value::Null, WorkspaceTargetUnavailableReason::Malformed)
                }),
            state: file_workspace::decode_state(object)?,
        }),
        Some("workspaceFile") => Ok(WorkspaceSessionTab::WorkspaceFile {
            id,
            tab_group_id,
            title,
            machine_id: optional_string(object.get("machineId"))?
                .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?,
            target: object
                .get("target")
                .map(decode_target)
                .transpose()?
                .unwrap_or_else(|| {
                    unavailable_target(&Value::Null, WorkspaceTargetUnavailableReason::Malformed)
                }),
            path: required_string(object.get("path"))?,
            root_path: optional_string(object.get("rootPath"))?,
            access: decode_file_access(object.get("access"))?,
            source: decode_file_source(object.get("source"))?,
        }),
        Some("extension")
            if object
                .get("contentId")
                .and_then(Value::as_str)
                .is_some_and(|content_id| {
                    !content_id.trim().is_empty() && !content_id.chars().any(char::is_control)
                })
                && object
                    .get("stateVersion")
                    .and_then(Value::as_u64)
                    .is_some_and(|version| u32::try_from(version).is_ok())
                && object.contains_key("state") =>
        {
            let content_id = required_string(object.get("contentId"))?;
            let state_version = object
                .get("stateVersion")
                .and_then(Value::as_u64)
                .and_then(|version| u32::try_from(version).ok())
                .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
            let state = object
                .get("state")
                .cloned()
                .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
            let mut extra_fields = object.clone();
            for name in [
                "id",
                "tabGroupId",
                "title",
                "kind",
                "contentId",
                "stateVersion",
                "state",
            ] {
                extra_fields.remove(name);
            }
            Ok(WorkspaceSessionTab::Extension {
                id,
                tab_group_id,
                title,
                content_id,
                state_version,
                state,
                extra_fields,
            })
        }
        Some(kind) => Ok(WorkspaceSessionTab::Unsupported {
            id,
            tab_group_id,
            title,
            kind: kind.to_owned(),
            raw: value.clone(),
        }),
    }
}

fn parse_group_id_value(
    value: &Value,
) -> Result<WorkspaceTabGroupId, WorkspaceSessionInvalidReason> {
    WorkspaceTabGroupId::parse(
        value
            .as_str()
            .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?,
    )
}

fn decode_pane_mode(
    value: Option<&Value>,
) -> Result<WorkspacePaneMode, WorkspaceSessionInvalidReason> {
    match value.and_then(Value::as_str) {
        Some("local") => Ok(WorkspacePaneMode::Local),
        Some("ssh") => Ok(WorkspacePaneMode::Ssh),
        Some("telnet") => Ok(WorkspacePaneMode::Telnet),
        Some("serial") => Ok(WorkspacePaneMode::Serial),
        Some("container") => Ok(WorkspacePaneMode::Container),
        Some("preview") => Ok(WorkspacePaneMode::Preview),
        _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
    }
}

fn decode_file_access(
    value: Option<&Value>,
) -> Result<WorkspaceFileAccess, WorkspaceSessionInvalidReason> {
    match value.and_then(Value::as_str) {
        Some("readonly") => Ok(WorkspaceFileAccess::Readonly),
        Some("editable") => Ok(WorkspaceFileAccess::Editable),
        _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
    }
}

fn decode_file_source(
    value: Option<&Value>,
) -> Result<WorkspaceFileSource, WorkspaceSessionInvalidReason> {
    match value.and_then(Value::as_str) {
        Some("sftp") => Ok(WorkspaceFileSource::Sftp),
        Some("container") => Ok(WorkspaceFileSource::Container),
        Some("composeYaml") => Ok(WorkspaceFileSource::ComposeYaml),
        Some("workspace") => Ok(WorkspaceFileSource::Workspace),
        Some("local") => Ok(WorkspaceFileSource::Local),
        _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
    }
}

fn decode_status(
    value: Option<&Value>,
) -> Result<WorkspaceMachineStatus, WorkspaceSessionInvalidReason> {
    match value {
        Some(Value::String(status)) => match status.as_str() {
            "online" => Ok(WorkspaceMachineStatus::Online),
            "offline" => Ok(WorkspaceMachineStatus::Offline),
            "warning" => Ok(WorkspaceMachineStatus::Warning),
            _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
        },
        _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
    }
}

fn decode_local_scope(
    value: Option<&Value>,
) -> Result<Option<WorkspaceLocalMachineScope>, WorkspaceSessionInvalidReason> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(scope)) => match scope.as_str() {
            "workspace" => Ok(Some(WorkspaceLocalMachineScope::Workspace)),
            "sidebar" => Ok(Some(WorkspaceLocalMachineScope::Sidebar)),
            _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
        },
        _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
    }
}

fn decode_tmux_binding(
    value: &Value,
) -> Result<WorkspaceTmuxBinding, WorkspaceSessionInvalidReason> {
    let object = value
        .as_object()
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    Ok(WorkspaceTmuxBinding {
        target_ref: required_string(object.get("targetRef"))?,
        session_id: required_string(object.get("sessionId"))?,
        session_name: required_string(object.get("sessionName"))?,
        attached_at: required_string(object.get("attachedAt"))?,
        socket_name: optional_string(object.get("socketName"))?,
        socket_path: optional_string(object.get("socketPath"))?,
    })
}

fn parse_identity<T>(
    value: Option<&Value>,
    parse: impl FnOnce(&str) -> Result<T, dustterm_domain::DomainError>,
) -> Result<T, WorkspaceSessionInvalidReason> {
    let raw = value
        .and_then(Value::as_str)
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    parse(raw).map_err(|_| WorkspaceSessionInvalidReason::InvalidSchema)
}

fn parse_tab_id(value: Option<&Value>) -> Result<TabId, WorkspaceSessionInvalidReason> {
    parse_identity(value, TabId::parse)
}

fn parse_pane_id(value: Option<&Value>) -> Result<PaneId, WorkspaceSessionInvalidReason> {
    parse_identity(value, PaneId::parse)
}

fn optional_host_id(
    value: Option<&Value>,
) -> Result<Option<HostId>, WorkspaceSessionInvalidReason> {
    value
        .filter(|value| !value.is_null())
        .map(|value| parse_identity(Some(value), HostId::parse))
        .transpose()
}

fn decode_optional_identity<T>(
    value: Option<&Value>,
    parse: impl FnOnce(&str) -> Result<T, dustterm_domain::DomainError>,
) -> Result<Option<T>, WorkspaceSessionInvalidReason> {
    let Some(raw) = value.and_then(Value::as_str) else {
        return if value.is_none() || value.is_some_and(Value::is_null) {
            Ok(None)
        } else {
            Err(WorkspaceSessionInvalidReason::InvalidSchema)
        };
    };
    if raw.is_empty() {
        return Ok(None);
    }
    parse(raw)
        .map(Some)
        .map_err(|_| WorkspaceSessionInvalidReason::InvalidSchema)
}

fn required_string(value: Option<&Value>) -> Result<String, WorkspaceSessionInvalidReason> {
    value
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)
}

fn optional_string(value: Option<&Value>) -> Result<Option<String>, WorkspaceSessionInvalidReason> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if !value.is_empty() => Ok(Some(value.clone())),
        Some(Value::String(_)) => Ok(None),
        _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
    }
}

fn decode_prompt(value: Option<&Value>) -> Result<String, WorkspaceSessionInvalidReason> {
    match value {
        Some(Value::String(prompt)) => Ok(prompt.clone()),
        _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
    }
}

fn optional_bool(value: Option<&Value>) -> Result<Option<bool>, WorkspaceSessionInvalidReason> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
    }
}

fn optional_f64(value: Option<&Value>) -> Result<Option<f64>, WorkspaceSessionInvalidReason> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(value)) => value
            .as_f64()
            .filter(|value| value.is_finite())
            .map(Some)
            .ok_or(WorkspaceSessionInvalidReason::InvalidSchema),
        _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
    }
}

fn optional_string_array(
    value: Option<&Value>,
) -> Result<Option<Vec<String>>, WorkspaceSessionInvalidReason> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(str::to_owned)
                    .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some),
        _ => Err(WorkspaceSessionInvalidReason::InvalidSchema),
    }
}

fn optional_string_map(
    value: Option<&Value>,
) -> Result<Option<BTreeMap<String, String>>, WorkspaceSessionInvalidReason> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let object = value
        .as_object()
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    object
        .iter()
        .map(|(key, value)| {
            value
                .as_str()
                .map(|value| (key.clone(), value.to_owned()))
                .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)
        })
        .collect::<Result<BTreeMap<_, _>, _>>()
        .map(Some)
}

fn index_rows(
    value: Option<&Value>,
) -> Result<BTreeMap<String, Value>, WorkspaceSessionInvalidReason> {
    let rows = value
        .and_then(Value::as_array)
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    let mut indexed = BTreeMap::new();
    for row in rows {
        let id = row
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
        if indexed.insert(id.to_owned(), row.clone()).is_some() {
            return Err(WorkspaceSessionInvalidReason::InvalidSchema);
        }
    }
    Ok(indexed)
}

fn merge_tab(
    existing: Option<&Value>,
    tab: &WorkspaceSessionTab,
) -> Result<Value, WorkspaceSessionInvalidReason> {
    if let WorkspaceSessionTab::Unsupported {
        id,
        tab_group_id,
        raw,
        ..
    } = tab
    {
        let mut row = raw.clone();
        let object = row
            .as_object_mut()
            .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
        object.insert("id".to_owned(), Value::String(id.as_str().to_owned()));
        set_optional_string(
            object,
            "tabGroupId",
            tab_group_id.as_ref().map(WorkspaceTabGroupId::as_str),
        );
        return Ok(row);
    }
    let mut row = existing
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let object = row
        .as_object_mut()
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    match tab {
        WorkspaceSessionTab::Terminal {
            id,
            tab_group_id,
            title,
            machine_id,
            layout,
        } => {
            set_common_tab_fields(object, id, tab_group_id.as_ref(), title, Some(machine_id));
            let old_layout = object.get("layout");
            object.insert("layout".to_owned(), merge_layout(old_layout, layout));
        }
        WorkspaceSessionTab::SftpTransfer {
            id,
            tab_group_id,
            title,
            machine_id,
            left_host_id,
            locked_left_host_id,
            right_host_id,
            external_launch_id,
            initial_left_path,
            initial_right_path,
            initial_right_selection,
        } => {
            set_common_tab_fields(object, id, tab_group_id.as_ref(), title, Some(machine_id));
            object.insert("kind".to_owned(), Value::String("sftpTransfer".to_owned()));
            set_optional_string(
                object,
                "leftHostId",
                left_host_id.as_ref().map(HostId::as_str),
            );
            set_optional_string(
                object,
                "lockedLeftHostId",
                locked_left_host_id.as_ref().map(HostId::as_str),
            );
            set_optional_string(
                object,
                "rightHostId",
                right_host_id.as_ref().map(HostId::as_str),
            );
            set_optional_string(object, "externalLaunchId", external_launch_id.as_deref());
            set_optional_string(object, "initialLeftPath", initial_left_path.as_deref());
            set_optional_string(object, "initialRightPath", initial_right_path.as_deref());
            set_optional_string(
                object,
                "initialRightSelection",
                initial_right_selection.as_deref(),
            );
        }
        WorkspaceSessionTab::FileWorkspace {
            id,
            tab_group_id,
            title,
            machine_id,
            target,
            state,
        } => {
            set_common_tab_fields(object, id, tab_group_id.as_ref(), title, Some(machine_id));
            object.insert("kind".to_owned(), json!("fileWorkspace"));
            object.insert("stateVersion".to_owned(), json!(1));
            let target_value = merge_target(object.get("target"), target);
            object.insert("target".to_owned(), target_value);
            let state_value = file_workspace::merge_state(object.get("state"), state)?;
            object.insert("state".to_owned(), state_value);
        }
        WorkspaceSessionTab::WorkspaceFile {
            id,
            tab_group_id,
            title,
            machine_id,
            target,
            path,
            root_path,
            access,
            source,
        } => {
            set_common_tab_fields(object, id, tab_group_id.as_ref(), title, Some(machine_id));
            object.insert("kind".to_owned(), Value::String("workspaceFile".to_owned()));
            let target_value = merge_target(object.get("target"), target);
            object.insert("target".to_owned(), target_value);
            object.insert("path".to_owned(), Value::String(path.clone()));
            set_optional_string(object, "rootPath", root_path.as_deref());
            object.insert(
                "access".to_owned(),
                Value::String(file_access_str(*access).to_owned()),
            );
            object.insert(
                "source".to_owned(),
                Value::String(file_source_str(*source).to_owned()),
            );
        }
        WorkspaceSessionTab::Extension {
            id,
            tab_group_id,
            title,
            content_id,
            state_version,
            state,
            extra_fields,
        } => {
            for (key, value) in extra_fields {
                object.insert(key.clone(), value.clone());
            }
            object.insert("id".to_owned(), Value::String(id.as_str().to_owned()));
            object.insert("title".to_owned(), Value::String(title.clone()));
            if let Some(group_id) = tab_group_id {
                object.insert(
                    "tabGroupId".to_owned(),
                    Value::String(group_id.as_str().to_owned()),
                );
            } else if object
                .get("tabGroupId")
                .is_some_and(|value| !value.is_null())
            {
                object.remove("tabGroupId");
            }
            object.insert("kind".to_owned(), Value::String("extension".to_owned()));
            object.insert("contentId".to_owned(), Value::String(content_id.clone()));
            object.insert("stateVersion".to_owned(), json!(state_version));
            object.insert("state".to_owned(), state.clone());
        }
        WorkspaceSessionTab::Unsupported { raw, .. } => return Ok(raw.clone()),
    }
    Ok(row)
}

fn set_common_tab_fields(
    object: &mut Map<String, Value>,
    id: &TabId,
    group: Option<&WorkspaceTabGroupId>,
    title: &str,
    machine_id: Option<&String>,
) {
    object.insert("id".to_owned(), Value::String(id.as_str().to_owned()));
    object.insert("title".to_owned(), Value::String(title.to_owned()));
    set_optional_string(object, "tabGroupId", group.map(WorkspaceTabGroupId::as_str));
    set_optional_string(object, "machineId", machine_id.map(String::as_str));
}

fn merge_layout(existing: Option<&Value>, layout: &TerminalLayoutNode) -> Value {
    let mut node = existing
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let Some(object) = node.as_object_mut() else {
        return node;
    };
    match layout {
        TerminalLayoutNode::Pane { pane_id } => {
            object.insert("type".to_owned(), Value::String("pane".to_owned()));
            object.insert(
                "paneId".to_owned(),
                Value::String(pane_id.as_str().to_owned()),
            );
        }
        TerminalLayoutNode::Split {
            id,
            direction,
            children,
            sizes,
        } => {
            object.insert("type".to_owned(), Value::String("split".to_owned()));
            object.insert("id".to_owned(), Value::String(id.clone()));
            object.insert(
                "direction".to_owned(),
                Value::String(split_direction_str(*direction).to_owned()),
            );
            let old_children = object
                .get("children")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let by_key = old_children
                .iter()
                .filter_map(|child| layout_node_key(child).map(|key| (key, child)))
                .collect::<BTreeMap<_, _>>();
            let next_children = children
                .iter()
                .map(|child| {
                    let key = terminal_layout_key(child);
                    merge_layout(by_key.get(&key).copied(), child)
                })
                .collect();
            object.insert("children".to_owned(), Value::Array(next_children));
            if let Some(sizes) = sizes {
                object.insert(
                    "sizes".to_owned(),
                    Value::Object(
                        sizes
                            .iter()
                            .map(|(key, value)| (key.clone(), json!(value)))
                            .collect(),
                    ),
                );
            } else {
                object.remove("sizes");
            }
        }
    }
    node
}

fn layout_node_key(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    match object.get("type")?.as_str()? {
        "pane" => object
            .get("paneId")?
            .as_str()
            .map(|id| format!("pane:{id}")),
        "split" => object.get("id")?.as_str().map(|id| format!("split:{id}")),
        _ => None,
    }
}

fn terminal_layout_key(node: &TerminalLayoutNode) -> String {
    match node {
        TerminalLayoutNode::Pane { pane_id } => format!("pane:{}", pane_id.as_str()),
        TerminalLayoutNode::Split { id, .. } => format!("split:{id}"),
    }
}

fn merge_group(existing: Option<&Value>, group: &WorkspaceTabGroup) -> Value {
    let mut value = existing
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let Some(object) = value.as_object_mut() else {
        return value;
    };
    object.insert("title".to_owned(), Value::String(group.title.clone()));
    object.insert("collapsed".to_owned(), Value::Bool(group.collapsed));
    if let Some(color) = &group.color {
        object.insert(
            "color".to_owned(),
            Value::String(group_color_str(color).to_owned()),
        );
    } else {
        object.remove("color");
    }
    value
}

fn merge_pane(
    existing: Option<&Value>,
    pane: &WorkspaceSessionPane,
) -> Result<Value, WorkspaceSessionInvalidReason> {
    if existing.is_none() {
        return Ok(encode_new_pane(pane));
    }
    let mut row = existing
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let object = row
        .as_object_mut()
        .ok_or(WorkspaceSessionInvalidReason::InvalidSchema)?;
    object.insert("id".to_owned(), Value::String(pane.id.as_str().to_owned()));
    object.insert("title".to_owned(), Value::String(pane.title.clone()));
    object.insert(
        "machineId".to_owned(),
        Value::String(pane.machine_id.clone()),
    );
    object.insert(
        "mode".to_owned(),
        Value::String(pane_mode_str(pane.mode).to_owned()),
    );
    if let Some(target) = &pane.target {
        let value = merge_target(object.get("target"), target);
        object.insert("target".to_owned(), value);
    } else {
        object.remove("target");
    }
    set_optional_string(
        object,
        "remoteHostId",
        pane.remote_host_id.as_ref().map(HostId::as_str),
    );
    set_optional_string(object, "containerId", pane.container_id.as_deref());
    set_optional_string(object, "profileId", pane.profile_id.as_deref());
    set_optional_string(object, "shell", pane.shell.as_deref());
    set_optional_string_array(object, "args", pane.args.as_deref());
    set_optional_string(object, "cwd", pane.cwd.as_deref());
    set_optional_string(object, "currentCwd", pane.current_cwd.as_deref());
    set_optional_string_map(object, "env", pane.env.as_ref());
    set_optional_string(object, "remoteCommand", pane.remote_command.as_deref());
    set_tmux_binding(object, pane.tmux_binding.as_ref());
    object.insert("prompt".to_owned(), Value::String(pane.prompt.clone()));
    object.insert(
        "status".to_owned(),
        Value::String(status_str(pane.status).to_owned()),
    );
    if let Some(latency) = pane.latency_ms {
        object.insert("latencyMs".to_owned(), json!(latency));
    } else {
        object.remove("latencyMs");
    }
    if let Some(scope) = pane.local_machine_scope {
        object.insert(
            "localMachineScope".to_owned(),
            Value::String(local_scope_str(scope).to_owned()),
        );
    } else {
        object.remove("localMachineScope");
    }
    set_optional_string(object, "outputHistory", pane.output_history.as_deref());
    Ok(row)
}

fn merge_target(existing: Option<&Value>, target: &WorkspaceTargetRef) -> Value {
    if let WorkspaceTargetRef::Unavailable { raw, .. } = target {
        return raw.clone();
    }
    let mut value = existing
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let Some(object) = value.as_object_mut() else {
        return value;
    };
    match target {
        WorkspaceTargetRef::Local { profile_id } => {
            object.insert("kind".to_owned(), Value::String("local".to_owned()));
            set_optional_string(object, "profileId", profile_id.as_deref());
        }
        WorkspaceTargetRef::Ssh { host_id }
        | WorkspaceTargetRef::Telnet { host_id }
        | WorkspaceTargetRef::Serial { host_id } => {
            let kind = match target {
                WorkspaceTargetRef::Ssh { .. } => "ssh",
                WorkspaceTargetRef::Telnet { .. } => "telnet",
                _ => "serial",
            };
            object.insert("kind".to_owned(), Value::String(kind.to_owned()));
            object.insert(
                "hostId".to_owned(),
                Value::String(host_id.as_str().to_owned()),
            );
        }
        WorkspaceTargetRef::DockerContainer {
            host_id,
            container_id,
            runtime,
            container_name,
            user,
            workdir,
        } => {
            object.insert(
                "kind".to_owned(),
                Value::String("dockerContainer".to_owned()),
            );
            object.insert(
                "hostId".to_owned(),
                Value::String(host_id.as_str().to_owned()),
            );
            object.insert(
                "containerId".to_owned(),
                Value::String(container_id.clone()),
            );
            object.insert(
                "runtime".to_owned(),
                Value::String(container_runtime_str(*runtime).to_owned()),
            );
            set_optional_string(object, "containerName", container_name.as_deref());
            set_optional_string(object, "user", user.as_deref());
            set_optional_string(object, "workdir", workdir.as_deref());
        }
        WorkspaceTargetRef::Unavailable { raw, .. } => return raw.clone(),
    }
    value
}

fn encode_new_pane(pane: &WorkspaceSessionPane) -> Value {
    let mut object = Map::new();
    object.insert("id".to_owned(), Value::String(pane.id.as_str().to_owned()));
    object.insert("title".to_owned(), Value::String(pane.title.clone()));
    object.insert(
        "machineId".to_owned(),
        Value::String(pane.machine_id.clone()),
    );
    object.insert(
        "mode".to_owned(),
        Value::String(pane_mode_str(pane.mode).to_owned()),
    );
    if let Some(target) = &pane.target {
        object.insert("target".to_owned(), merge_target(None, target));
    }
    set_optional_string(
        &mut object,
        "remoteHostId",
        pane.remote_host_id.as_ref().map(HostId::as_str),
    );
    set_optional_string(&mut object, "containerId", pane.container_id.as_deref());
    set_optional_string(&mut object, "profileId", pane.profile_id.as_deref());
    set_optional_string(&mut object, "shell", pane.shell.as_deref());
    set_optional_string_array(&mut object, "args", pane.args.as_deref());
    set_optional_string(&mut object, "cwd", pane.cwd.as_deref());
    set_optional_string(&mut object, "currentCwd", pane.current_cwd.as_deref());
    set_optional_string_map(&mut object, "env", pane.env.as_ref());
    set_optional_string(&mut object, "remoteCommand", pane.remote_command.as_deref());
    set_tmux_binding(&mut object, pane.tmux_binding.as_ref());
    object.insert("prompt".to_owned(), Value::String(pane.prompt.clone()));
    object.insert(
        "status".to_owned(),
        Value::String(status_str(pane.status).to_owned()),
    );
    if let Some(latency) = pane.latency_ms {
        object.insert("latencyMs".to_owned(), json!(latency));
    }
    if let Some(scope) = pane.local_machine_scope {
        object.insert(
            "localMachineScope".to_owned(),
            Value::String(local_scope_str(scope).to_owned()),
        );
    }
    set_optional_string(&mut object, "outputHistory", pane.output_history.as_deref());
    object.insert("lines".to_owned(), Value::Array(Vec::new()));
    Value::Object(object)
}

fn set_tmux_binding(object: &mut Map<String, Value>, binding: Option<&WorkspaceTmuxBinding>) {
    let Some(binding) = binding else {
        object.remove("tmuxBinding");
        return;
    };
    let mut value = object
        .get("tmuxBinding")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let Some(fields) = value.as_object_mut() else {
        return;
    };
    fields.insert(
        "targetRef".to_owned(),
        Value::String(binding.target_ref.clone()),
    );
    fields.insert(
        "sessionId".to_owned(),
        Value::String(binding.session_id.clone()),
    );
    fields.insert(
        "sessionName".to_owned(),
        Value::String(binding.session_name.clone()),
    );
    fields.insert(
        "attachedAt".to_owned(),
        Value::String(binding.attached_at.clone()),
    );
    set_optional_string(fields, "socketName", binding.socket_name.as_deref());
    set_optional_string(fields, "socketPath", binding.socket_path.as_deref());
    object.insert("tmuxBinding".to_owned(), value);
}

fn group_color_str(color: &WorkspaceTabGroupColor) -> &str {
    match color {
        WorkspaceTabGroupColor::Blue => "blue",
        WorkspaceTabGroupColor::Pink => "pink",
        WorkspaceTabGroupColor::Purple => "purple",
        WorkspaceTabGroupColor::Mint => "mint",
        WorkspaceTabGroupColor::Amber => "amber",
        WorkspaceTabGroupColor::Teal => "teal",
        WorkspaceTabGroupColor::Orange => "orange",
        WorkspaceTabGroupColor::Gray => "gray",
        WorkspaceTabGroupColor::Custom(value) | WorkspaceTabGroupColor::Unsupported(value) => value,
    }
}

fn file_access_str(access: WorkspaceFileAccess) -> &'static str {
    match access {
        WorkspaceFileAccess::Readonly => "readonly",
        WorkspaceFileAccess::Editable => "editable",
    }
}

fn file_source_str(source: WorkspaceFileSource) -> &'static str {
    match source {
        WorkspaceFileSource::Sftp => "sftp",
        WorkspaceFileSource::Container => "container",
        WorkspaceFileSource::ComposeYaml => "composeYaml",
        WorkspaceFileSource::Workspace => "workspace",
        WorkspaceFileSource::Local => "local",
    }
}

fn split_direction_str(direction: SplitDirection) -> &'static str {
    match direction {
        SplitDirection::Horizontal => "horizontal",
        SplitDirection::Vertical => "vertical",
    }
}

fn pane_mode_str(mode: WorkspacePaneMode) -> &'static str {
    match mode {
        WorkspacePaneMode::Local => "local",
        WorkspacePaneMode::Ssh => "ssh",
        WorkspacePaneMode::Telnet => "telnet",
        WorkspacePaneMode::Serial => "serial",
        WorkspacePaneMode::Container => "container",
        WorkspacePaneMode::Preview => "preview",
    }
}

fn status_str(status: WorkspaceMachineStatus) -> &'static str {
    match status {
        WorkspaceMachineStatus::Online => "online",
        WorkspaceMachineStatus::Offline => "offline",
        WorkspaceMachineStatus::Warning => "warning",
    }
}

fn local_scope_str(scope: WorkspaceLocalMachineScope) -> &'static str {
    match scope {
        WorkspaceLocalMachineScope::Sidebar => "sidebar",
        WorkspaceLocalMachineScope::Workspace => "workspace",
    }
}

fn container_runtime_str(runtime: WorkspaceContainerRuntime) -> &'static str {
    match runtime {
        WorkspaceContainerRuntime::Docker => "docker",
        WorkspaceContainerRuntime::Podman => "podman",
    }
}

fn set_optional_string(object: &mut Map<String, Value>, name: &str, value: Option<&str>) {
    if let Some(value) = value {
        object.insert(name.to_owned(), Value::String(value.to_owned()));
    } else {
        object.remove(name);
    }
}

fn set_optional_string_array(
    object: &mut Map<String, Value>,
    name: &str,
    values: Option<&[String]>,
) {
    if let Some(values) = values {
        object.insert(
            name.to_owned(),
            Value::Array(values.iter().cloned().map(Value::String).collect()),
        );
    } else {
        object.remove(name);
    }
}

fn set_optional_string_map(
    object: &mut Map<String, Value>,
    name: &str,
    values: Option<&BTreeMap<String, String>>,
) {
    if let Some(values) = values {
        object.insert(
            name.to_owned(),
            Value::Object(
                values
                    .iter()
                    .map(|(key, value)| (key.clone(), Value::String(value.clone())))
                    .collect(),
            ),
        );
    } else {
        object.remove(name);
    }
}

fn contains_credential_material(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(contains_credential_material),
        Value::Object(fields) => fields.iter().any(|(name, value)| {
            let normalized = name.to_ascii_lowercase().replace('-', "_");
            matches!(
                normalized.as_str(),
                "password"
                    | "credential_secret"
                    | "inline_private_key"
                    | "key_passphrase"
                    | "private_key"
            ) || contains_credential_material(value)
        }),
        _ => false,
    }
}
