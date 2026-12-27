//! Restores tabs that are not terminals, each by its own ID.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use gpui_kit::{AppContext as _, Context, Entity, SharedString, Subscription, Window};
use dustterm_application::{
    AppError, AppResult,
    platform::external_launch::ExternalTargetLease,
    preferences::ToolRailToolId,
    transfers::TransferOrigin,
    workspace::{
        WorkspaceFileAccess, WorkspaceSessionSnapshot, WorkspaceSessionTab, WorkspaceTargetRef,
        WorkspaceTargetUnavailableReason,
    },
};
use dustterm_domain::{
    files::{ContainerRuntime, FileEndpoint, RemotePath},
    identity::{HostId, TabId},
};

use crate::features::{
    editor::EditorWorkspaceProjection,
    files::{
        ActivateEditorFileRequested, CreateSftpHostRequested, FilePaneSide, FilesPane,
        FilesPaneEvent, OpenFileRequested, SftpHostRequested,
    },
    workspace_controller::{WorkspaceRestoreFailure, WorkspaceRestoreItemId},
    workspace_tabs::WorkspaceFileTabAction,
};
#[cfg(test)]
pub(super) use tokio_util::sync::CancellationToken;

use super::{CenterPanel, RootView};

#[path = "host_file_workspace.rs"]
mod host_file_workspace;
pub(super) use host_file_workspace::workspace_origins;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum FilesWorkspaceSelection {
    #[default]
    Workbench,
    TransferTab(TabId),
}

impl FilesWorkspaceSelection {
    fn reconcile_removed_tab(
        &mut self,
        removed_id: &TabId,
        snapshot: Option<&WorkspaceSessionSnapshot>,
    ) {
        if !matches!(self, Self::TransferTab(tab_id) if tab_id == removed_id) {
            return;
        }
        *self = snapshot
            .and_then(|snapshot| {
                let active_id = snapshot.active_tab_id.as_ref()?;
                snapshot.terminal_tabs.iter().find_map(|tab| match tab {
                    WorkspaceSessionTab::SftpTransfer { id, .. }
                        if id == active_id && id != removed_id =>
                    {
                        Some(Self::TransferTab(id.clone()))
                    }
                    _ => None,
                })
            })
            .unwrap_or_default();
    }
}

#[derive(Clone)]
struct FileHostKeyRetry {
    pane: gpui_kit::WeakEntity<FilesPane>,
    side: FilePaneSide,
    generation: u64,
    endpoint: FileEndpoint,
}

impl super::host_key::HostKeyRetryTarget for FileHostKeyRetry {
    fn is_current(&self, root: &RootView, cx: &Context<RootView>) -> bool {
        self.pane.upgrade().is_some_and(|pane| {
            !root.host_shutdown_requested
                && root.pending_quit_intent.is_none()
                && root.quit_ready_intent.is_none()
                && !root.is_cached_sftp_panel(&pane)
                && (root.files_pane.as_ref() == Some(&pane)
                    || root.sftp_panel.as_ref() == Some(&pane)
                    || root.workspace_files.files_panes().contains(&pane))
                && pane.read(cx).host_key_challenge_is_current(
                    self.side,
                    self.generation,
                    &self.endpoint,
                )
        })
    }

    fn resume(self, _: &mut RootView, _: &mut Window, cx: &mut Context<RootView>) {
        if let Some(pane) = self.pane.upgrade() {
            pane.update(cx, |pane, cx| {
                pane.retry_after_host_trust(self.side, self.generation, self.endpoint, cx)
            });
        }
    }
}

#[derive(Default)]
pub(super) struct WorkspaceFileRuntime {
    tabs: BTreeMap<TabId, WorkspaceFileTabRuntime>,
    documents: BTreeMap<(TabId, TabId), WorkspaceFileTabRuntime>,
    directories: BTreeMap<(TabId, TabId), (Entity<FilesPane>, FilesPaneSubscriptions)>,
    host_tab_scroll_handles: BTreeMap<TabId, gpui_kit::ScrollHandle>,
    right_browser_contexts: BTreeMap<TabId, RightBrowserContextHandoff>,
    snapshot_installed: bool,
}

struct RightBrowserContextHandoff {
    snapshot: crate::features::files::FileBrowserContextSnapshot,
    document: FileEndpoint,
    directory: FileEndpoint,
}

struct WorkspaceFileTabRuntime {
    tab: WorkspaceSessionTab,
    status: WorkspaceFileRestoreState,
    endpoint: Option<FileEndpoint>,
    files_pane: Option<Entity<FilesPane>>,
    files_subscriptions: Option<FilesPaneSubscriptions>,
    external_target_lease: Option<ExternalTargetLease>,
    transient: bool,
    pending_transfer_endpoints: Option<(FileEndpoint, Option<FileEndpoint>)>,
}

impl WorkspaceFileTabRuntime {
    fn matches_file_endpoint(&self, endpoint: &FileEndpoint) -> bool {
        let WorkspaceSessionTab::WorkspaceFile {
            target,
            path,
            source,
            ..
        } = &self.tab
        else {
            return false;
        };
        match self.endpoint.as_ref() {
            Some(current) => current == endpoint,
            None => workspace_file_endpoint_parts(target, path, *source)
                .is_ok_and(|current| &current == endpoint),
        }
    }
}

pub(super) struct FilesPaneSubscriptions {
    _open_file: Subscription,
    _open_directory: Subscription,
    _directory_changed: Subscription,
    _activate_editor_file: Subscription,
    _sftp_host: Subscription,
    _create_sftp_host: Subscription,
    _delete_confirmation_observer: Subscription,
    _pane_events: Subscription,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WorkspaceFileRestoreState {
    Pending,
    Ready,
    Failed {
        failure: WorkspaceRestoreFailure,
        message: SharedString,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SftpTransferEndpoints {
    pub left: FileEndpoint,
    pub right: Option<FileEndpoint>,
    pub locked_left_host_id: Option<HostId>,
    pub initial_right_selection: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkspaceFileRestoreIssue {
    MissingTarget,
    UnsupportedTarget,
    InvalidPath,
    ExternalTarget,
    Unavailable(WorkspaceTargetUnavailableReason),
}

impl WorkspaceFileRuntime {
    pub fn from_snapshot(snapshot: &WorkspaceSessionSnapshot) -> Self {
        let mut tabs = BTreeMap::new();
        for tab in &snapshot.terminal_tabs {
            if matches!(tab, WorkspaceSessionTab::Terminal { .. }) {
                continue;
            }
            tabs.insert(
                tab.id().clone(),
                WorkspaceFileTabRuntime {
                    tab: tab.clone(),
                    status: WorkspaceFileRestoreState::Pending,
                    endpoint: None,
                    files_pane: None,
                    files_subscriptions: None,
                    external_target_lease: None,
                    transient: false,
                    pending_transfer_endpoints: None,
                },
            );
        }
        let host_tab_scroll_handles =
            tabs.iter()
                .map(|(id, runtime)| {
                    let handle = gpui_kit::ScrollHandle::new();
                    if let WorkspaceSessionTab::FileWorkspace { state, .. } = &runtime.tab
                        && let Some(index) = state.active_item_id.as_ref().and_then(|active| {
                            state
                                .items
                                .iter()
                                .filter(|item| {
                                    matches!(
                                        item,
                                        dustterm_application::workspace::FileWorkspaceItem::Document {
                                            ..
                                        }
                                    )
                                })
                                .position(|item| item.id() == active)
                        })
                    {
                        handle.scroll_to_item(index);
                    }
                    (id.clone(), handle)
                })
                .collect();
        Self {
            tabs,
            documents: BTreeMap::new(),
            directories: BTreeMap::new(),
            host_tab_scroll_handles,
            right_browser_contexts: BTreeMap::new(),
            snapshot_installed: true,
        }
    }

    /// Register only a persistent SFTP descriptor after the initial load, leaving actual FilesPane creation to restore.
    pub(super) fn register_pending_sftp_transfer_tab(&mut self, tab: WorkspaceSessionTab) -> bool {
        if !matches!(
            &tab,
            WorkspaceSessionTab::SftpTransfer {
                external_launch_id: None,
                ..
            }
        ) {
            return false;
        }
        self.register_pending_file_tab(tab)
    }

    fn register_pending_file_tab(&mut self, tab: WorkspaceSessionTab) -> bool {
        if !self.snapshot_installed || self.tabs.contains_key(tab.id()) {
            return false;
        }
        let tab_id = tab.id().clone();
        self.tabs.insert(
            tab_id,
            WorkspaceFileTabRuntime {
                tab,
                status: WorkspaceFileRestoreState::Pending,
                endpoint: None,
                files_pane: None,
                files_subscriptions: None,
                external_target_lease: None,
                transient: false,
                pending_transfer_endpoints: None,
            },
        );
        true
    }

    pub(super) fn tab_for_endpoint(&self, endpoint: &FileEndpoint) -> Option<TabId> {
        self.tabs.iter().find_map(|(id, runtime)| {
            if runtime.matches_file_endpoint(endpoint) {
                return Some(id.clone());
            }
            self.host_document_endpoints(id)
                .contains(endpoint)
                .then(|| id.clone())
        })
    }

    pub(super) fn ready_file_endpoints(&self) -> Vec<(TabId, FileEndpoint)> {
        self.tabs
            .iter()
            .filter_map(|(id, runtime)| {
                if runtime.status != WorkspaceFileRestoreState::Ready
                    || !matches!(runtime.tab, WorkspaceSessionTab::WorkspaceFile { .. })
                {
                    return None;
                }
                runtime
                    .endpoint
                    .clone()
                    .map(|endpoint| (id.clone(), endpoint))
            })
            .collect()
    }

    pub(super) fn transient_tab_ids(&self) -> BTreeSet<TabId> {
        self.tabs
            .iter()
            .filter(|(_, runtime)| runtime.transient)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn pending_tab_ids(&self) -> Vec<TabId> {
        self.tabs
            .iter()
            .filter(|(_, tab)| tab.status == WorkspaceFileRestoreState::Pending)
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub fn files_pane(&self, tab_id: &TabId) -> Option<Entity<FilesPane>> {
        self.tabs.get(tab_id)?.files_pane.clone()
    }

    fn transfer_tab_for_pane(&self, pane: &Entity<FilesPane>) -> Option<TabId> {
        self.tabs.iter().find_map(|(id, runtime)| {
            (matches!(runtime.tab, WorkspaceSessionTab::SftpTransfer { .. })
                && runtime
                    .files_pane
                    .as_ref()
                    .is_some_and(|current| current.entity_id() == pane.entity_id()))
            .then(|| id.clone())
        })
    }

    pub(super) fn files_panes(&self) -> Vec<Entity<FilesPane>> {
        self.tabs
            .values()
            .filter_map(|tab| tab.files_pane.clone())
            .chain(self.directories.values().map(|(pane, _)| pane.clone()))
            .collect()
    }

    pub fn file_endpoint(&self, tab_id: &TabId) -> Option<FileEndpoint> {
        if matches!(
            self.tabs.get(tab_id)?.tab,
            WorkspaceSessionTab::FileWorkspace { .. }
        ) {
            return self.host_active_document(tab_id);
        }
        self.tabs.get(tab_id)?.endpoint.clone()
    }

    pub(super) fn file_browser_target(
        &self,
        tab_id: &TabId,
    ) -> Option<(FileEndpoint, Option<ExternalTargetLease>)> {
        let runtime = self.tabs.get(tab_id)?;
        if matches!(runtime.tab, WorkspaceSessionTab::FileWorkspace { .. }) {
            return self
                .host_browser_target(tab_id)
                .filter(|(endpoint, _)| !matches!(endpoint, FileEndpoint::Container { .. }));
        }
        if !matches!(runtime.tab, WorkspaceSessionTab::WorkspaceFile { .. }) {
            return None;
        }
        let endpoint = runtime.endpoint.as_ref()?;
        match endpoint {
            FileEndpoint::Local { .. } if runtime.external_target_lease.is_none() => {}
            FileEndpoint::Remote { host_id, .. } => {
                let lease = runtime.external_target_lease.as_ref();
                if lease.is_some_and(|lease| lease.host_id() != host_id)
                    || (host_id.as_str().starts_with("external:") && lease.is_none())
                {
                    return None;
                }
            }
            FileEndpoint::Local { .. } | FileEndpoint::Container { .. } => return None,
        }
        Some((
            crate::features::files::parent_endpoint(endpoint)?,
            runtime.external_target_lease.clone(),
        ))
    }

    pub fn has_other_workspace_file_endpoint(
        &self,
        closing_tab_id: &TabId,
        endpoint: &FileEndpoint,
    ) -> bool {
        self.tabs.iter().any(|(tab_id, tab)| {
            tab_id != closing_tab_id && tab.endpoint.as_ref() == Some(endpoint)
        })
    }

    pub fn workspace_file_requires_readonly(&self, endpoint: &FileEndpoint) -> bool {
        self.tabs.iter().any(|(owner, tab)| match &tab.tab {
            WorkspaceSessionTab::WorkspaceFile { access, .. } => {
                *access == WorkspaceFileAccess::Readonly && tab.matches_file_endpoint(endpoint)
            }
            WorkspaceSessionTab::FileWorkspace { state, .. } => state.items.iter().any(|item| {
                matches!(
                    item,
                    dustterm_application::workspace::FileWorkspaceItem::Document {
                        access: WorkspaceFileAccess::Readonly,
                        ..
                    }
                ) && self.host_document_endpoint(owner, item.id()).as_ref() == Some(endpoint)
            }),
            _ => false,
        })
    }

    pub fn restore_state(&self, tab_id: &TabId) -> Option<&WorkspaceFileRestoreState> {
        self.tabs.get(tab_id).map(|tab| &tab.status)
    }

    pub fn install_snapshot(&mut self, snapshot: &WorkspaceSessionSnapshot) -> AppResult<()> {
        if self.snapshot_installed {
            return Err(AppError::conflict(
                "A non-terminal workspace still holds active resources; close it before replacing the snapshot",
            ));
        }
        *self = Self::from_snapshot(snapshot);
        Ok(())
    }

    pub fn retry_failed_tab(&mut self, tab_id: &TabId) -> bool {
        let Some(tab) = self.tabs.get_mut(tab_id) else {
            return false;
        };
        if !matches!(tab.status, WorkspaceFileRestoreState::Failed { .. }) {
            return false;
        }
        tab.status = WorkspaceFileRestoreState::Pending;
        if !tab.transient {
            tab.endpoint = None;
        }
        true
    }

    fn set_result(
        &mut self,
        tab_id: &TabId,
        result: Result<Option<FileEndpoint>, (WorkspaceRestoreFailure, SharedString)>,
    ) {
        let Some(tab) = self.tabs.get_mut(tab_id) else {
            return;
        };
        match result {
            Ok(endpoint) => {
                tab.endpoint = endpoint;
                tab.status = WorkspaceFileRestoreState::Ready;
            }
            Err((failure, message)) => {
                tab.status = WorkspaceFileRestoreState::Failed { failure, message };
            }
        }
    }

    fn set_files_pane(
        &mut self,
        tab_id: &TabId,
        pane: Entity<FilesPane>,
        subscriptions: FilesPaneSubscriptions,
    ) {
        let Some(tab) = self.tabs.get_mut(tab_id) else {
            return;
        };
        tab.files_pane = Some(pane);
        tab.files_subscriptions = Some(subscriptions);
        tab.status = WorkspaceFileRestoreState::Ready;
    }
}

impl RootView {
    fn sync_sftp_transfer_endpoints(
        &mut self,
        pane: &Entity<FilesPane>,
        left: &FileEndpoint,
        right: &Option<FileEndpoint>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_id) = self.workspace_files.transfer_tab_for_pane(pane) else {
            return;
        };
        let Some(runtime) = self.workspace_files.tabs.get_mut(&tab_id) else {
            return;
        };
        let endpoints = (left.clone(), right.clone());
        if runtime.pending_transfer_endpoints.as_ref() == Some(&endpoints) {
            return;
        }
        runtime.pending_transfer_endpoints = Some(endpoints);
        if self.flush_pending_sftp_transfer_endpoints(cx) {
            self.refresh_workspace_views(cx);
            self.persist_workspace_snapshot(cx);
        }
    }

    pub(super) fn flush_pending_sftp_transfer_endpoints(&mut self, cx: &mut Context<Self>) -> bool {
        let pending = self
            .workspace_files
            .tabs
            .iter()
            .filter_map(|(tab_id, runtime)| {
                (runtime.files_pane.is_some()
                    && matches!(runtime.tab, WorkspaceSessionTab::SftpTransfer { .. }))
                .then(|| {
                    runtime
                        .pending_transfer_endpoints
                        .clone()
                        .map(|endpoints| (tab_id.clone(), endpoints))
                })
                .flatten()
            })
            .collect::<Vec<_>>();
        if pending.is_empty() {
            return false;
        }
        let Some(controller) = self.workspace_controller.as_mut() else {
            self.status = Some(crate::locale::text(
                "File directories changed, but the workspace is unavailable. Their positions are not saved yet.",
            ));
            cx.notify();
            return false;
        };
        let mut snapshot = controller.snapshot().clone();
        let mut changed_tabs = Vec::new();
        for (tab_id, (left, right)) in &pending {
            let Some(tab) = snapshot
                .terminal_tabs
                .iter_mut()
                .find(|tab| tab.id() == tab_id)
            else {
                continue;
            };
            match update_sftp_transfer_descriptor(tab, left, right) {
                Ok(()) => changed_tabs.push((tab_id.clone(), tab.clone())),
                Err(error) => {
                    self.status = Some(crate::locale::text(format!(
                        "The current position is not saved: {}",
                        crate::locale::static_text(error.public_message())
                    )));
                    cx.notify();
                    return false;
                }
            }
        }
        if changed_tabs.is_empty() {
            return false;
        }
        let changed = match controller.synchronize_snapshot(snapshot) {
            Ok(crate::features::workspace_controller::WorkspaceControllerEffect::Changed {
                ..
            }) => true,
            Ok(crate::features::workspace_controller::WorkspaceControllerEffect::Unchanged) => {
                false
            }
            Ok(
                crate::features::workspace_controller::WorkspaceControllerEffect::ResourceOperation(
                    _,
                ),
            ) => return false,
            Err(error) => {
                self.status = Some(crate::locale::text(format!(
                    "File directories changed but are not saved yet: {}",
                    crate::locale::static_text(error.public_message())
                )));
                cx.notify();
                return false;
            }
        };
        for (tab_id, tab) in changed_tabs {
            if let Some(runtime) = self.workspace_files.tabs.get_mut(&tab_id) {
                runtime.tab = tab;
                runtime.pending_transfer_endpoints = None;
            }
        }
        changed
    }

    pub(super) fn subscribe_files_pane_events(
        pane: &Entity<FilesPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> FilesPaneSubscriptions {
        let open_file = cx.subscribe_in(
            pane,
            window,
            |root, source, event: &OpenFileRequested, window, cx| {
                if root.is_cached_sftp_panel(source) {
                    return;
                }
                let from_compact_sftp = root.compact_tool_drawer_open
                    && root.tool_rail_rendered_compact == (true, Some(ToolRailToolId::Sftp))
                    && root.sftp_panel.as_ref().is_some_and(|pane| pane == source);
                let source_is_right_browser =
                    root.sftp_panel.as_ref().is_some_and(|pane| pane == source);
                let source_view_mode = source_is_right_browser.then(|| source.read(cx).view_mode());
                let browser_context = source_is_right_browser
                    .then(|| {
                        let source = source.read(cx);
                        source
                            .current_directory_endpoint()
                            .same_filesystem(&event.endpoint)
                            .then(|| source.capture_file_browser_context(cx))
                            .flatten()
                    })
                    .flatten();
                let accepted = root.open_file_in_host_workspace_with_browser_context(
                    event.endpoint.clone(),
                    event.external_target_lease.clone(),
                    browser_context,
                    source_view_mode,
                    window,
                    cx,
                );
                if accepted && from_compact_sftp {
                    root.reveal_file_from_compact_sftp(&event.endpoint, window, cx);
                }
            },
        );
        let activate_editor_file = cx.subscribe_in(
            pane,
            window,
            |root, source, event: &ActivateEditorFileRequested, window, cx| {
                if root.is_cached_sftp_panel(source) {
                    return;
                }
                root.activate_open_editor_file(event.endpoint.clone(), window, cx);
            },
        );
        let sftp_host = cx.subscribe_in(
            pane,
            window,
            |root, source, event: &SftpHostRequested, _, cx| {
                root.request_file_sftp_host(
                    source,
                    event.side,
                    event.generation,
                    event.host_id.clone(),
                    cx,
                );
            },
        );
        let create_sftp_host = cx.subscribe_in(
            pane,
            window,
            |root, source, event: &CreateSftpHostRequested, window, cx| {
                root.begin_create_sftp_host_from_workbench(
                    source,
                    event.side,
                    event.generation,
                    window,
                    cx,
                );
            },
        );
        let delete_confirmation_observer =
            cx.observe_in(pane, window, |root, source, window, cx| {
                let active = source.read(cx).pending_global_dialog();
                if active && root.is_cached_sftp_panel(&source) {
                    return;
                }
                root.sync_file_delete_root_confirmation(source.clone(), active, window, cx);
            });
        let pane_events = cx.subscribe_in(
            pane,
            window,
            move |root, source, event: &FilesPaneEvent, window, cx| {
                if root.is_cached_sftp_panel(source) {
                    return;
                }
                match event {
                    FilesPaneEvent::HostKeyChallenge {
                        side,
                        generation,
                        endpoint,
                        issue,
                    } => {
                        root.present_host_key_issue(
                            issue.clone(),
                            FileHostKeyRetry {
                                pane: source.downgrade(),
                                side: *side,
                                generation: *generation,
                                endpoint: endpoint.clone(),
                            },
                            window,
                            cx,
                        );
                    }
                    FilesPaneEvent::TransferEndpointsChanged { left, right } => {
                        root.sync_sftp_transfer_endpoints(source, left, right, cx);
                    }
                    FilesPaneEvent::CancelHostSelection { side, generation } => {
                        root.cancel_file_sftp_selection(source, *side, *generation, cx);
                    }
                    FilesPaneEvent::ViewModeChanged(mode) => {
                        root.preferred_files_view_mode = *mode;
                    }
                }
            },
        );
        let open_directory = cx.subscribe_in(
            pane,
            window,
            |root,
             source,
             event: &crate::features::files::OpenDirectoryInWorkspaceRequested,
             window,
             cx| {
                if !root.is_cached_sftp_panel(source) {
                    root.open_directory_in_host_workspace(
                        event.endpoint.clone(),
                        event.lease.clone(),
                        window,
                        cx,
                    );
                }
            },
        );
        let directory_changed = cx.subscribe_in(
            pane,
            window,
            |root, source, event: &crate::features::files::FileWorkspaceDirectoryChanged, _, cx| {
                root.host_file_directory_changed(source, &event.endpoint, cx);
            },
        );
        FilesPaneSubscriptions {
            _open_file: open_file,
            _open_directory: open_directory,
            _directory_changed: directory_changed,
            _activate_editor_file: activate_editor_file,
            _sftp_host: sftp_host,
            _create_sftp_host: create_sftp_host,
            _delete_confirmation_observer: delete_confirmation_observer,
            _pane_events: pane_events,
        }
    }

    fn reveal_file_from_compact_sftp(
        &mut self,
        endpoint: &FileEndpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_id) = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.snapshot().active_tab_id.clone())
            .filter(|tab_id| {
                self.workspace_files.tab_for_endpoint(endpoint).as_ref() == Some(tab_id)
            })
        else {
            return;
        };
        if self.center_panel != CenterPanel::Editor
            || !self.compact_tool_drawer_open
            || self.tool_rail_rendered_compact != (true, Some(ToolRailToolId::Sftp))
        {
            return;
        }
        let return_to_editor = self
            .compact_drawer_focus_handle
            .contains_focused(window, cx)
            && !self.tool_panel_overlay_focus_is_blocked(window, cx);
        self.tool_rail_state
            .hide_compact_drawer_for_tab(Some(&tab_id));
        self.compact_tool_drawer_open = false;
        self.compact_drawer_return_focus = None;
        if return_to_editor {
            let focused = self.file_editor_workspace.clone().is_some_and(|editor| {
                editor.update(cx, |workspace, cx| {
                    workspace.focus_active_editor(window, cx)
                })
            });
            if !focused {
                window.focus(&self.focus_handle, cx);
            }
        }
        cx.notify();
    }

    pub(super) fn push_editor_workspace_projection(
        &mut self,
        projection: EditorWorkspaceProjection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_editor_navigation(&projection, window, cx);
        let active_tab_is_terminal = self
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| {
                let snapshot = controller.snapshot();
                snapshot.active_tab_id.as_ref().is_some_and(|id| {
                    snapshot
                        .terminal_tabs
                        .iter()
                        .any(|tab| tab.id() == id && tab.terminal_layout().is_some())
                })
            });
        if !self.host_shutdown_requested
            && should_return_to_terminal_after_editor_close(
                self.center_panel,
                &projection,
                active_tab_is_terminal,
            )
        {
            self.set_center_panel(CenterPanel::Terminal, window, cx);
        }
    }

    pub(super) fn activate_open_editor_file(
        &mut self,
        endpoint: FileEndpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.file_editor_workspace.clone() else {
            return;
        };
        if editor_projection_contains_endpoint(&editor.read(cx).workspace_projection(), &endpoint)
            && self.activate_registered_host_document(&endpoint, window, cx)
        {
            return;
        }
        let activated = editor.update(cx, |workspace, cx| {
            let projection = workspace.workspace_projection();
            if !editor_projection_contains_endpoint(&projection, &endpoint) {
                return false;
            }
            workspace.activate_open_file(endpoint.clone(), cx)
        });
        if activated {
            if let Some(id) = self.workspace_files.tab_for_endpoint(&endpoint) {
                let event =
                    crate::features::workspace_tabs::WorkspaceTabEvent::Activate(id.clone());
                if self.handle_workspace_tab_event(&event, window, cx) {
                    self.activate_workspace_tab(&id, window, cx);
                }
                return;
            }
            self.set_center_panel(CenterPanel::Editor, window, cx);
        }
    }

    pub(super) fn install_workspace_file_snapshot(
        &mut self,
        snapshot: &WorkspaceSessionSnapshot,
    ) -> AppResult<()> {
        self.workspace_files.install_snapshot(snapshot)
    }

    pub(super) fn restore_workspace_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending = self.workspace_files.pending_tab_ids();
        for tab_id in pending {
            self.ensure_workspace_file_tab(&tab_id, window, cx);
        }
    }

    pub(super) fn ensure_workspace_file_tab(
        &mut self,
        tab_id: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self
            .workspace_files
            .tabs
            .get(tab_id)
            .map(|runtime| runtime.tab.clone())
        else {
            return;
        };
        if self
            .workspace_files
            .restore_state(tab_id)
            .is_some_and(|state| *state != WorkspaceFileRestoreState::Pending)
        {
            self.activate_workspace_file_tab(tab_id, cx);
            return;
        }

        match tab {
            WorkspaceSessionTab::FileWorkspace { .. } => {
                self.ensure_host_file_workspace(tab_id, window, cx);
            }
            WorkspaceSessionTab::WorkspaceFile {
                title,
                target,
                path,
                access,
                source,
                ..
            } => {
                let resolved = self
                    .workspace_files
                    .file_endpoint(tab_id)
                    .map(Ok)
                    .unwrap_or_else(|| workspace_file_endpoint_parts(&target, &path, source));
                let endpoint = match resolved {
                    Ok(endpoint) => endpoint,
                    Err(issue) => {
                        self.finish_workspace_file_restore(
                            tab_id,
                            Err(issue.restore_failure()),
                            issue.message(),
                            cx,
                        );
                        return;
                    }
                };
                let readonly = self
                    .workspace_files
                    .workspace_file_requires_readonly(&endpoint)
                    || access == dustterm_application::workspace::WorkspaceFileAccess::Readonly;
                let Some(editor) = self.file_editor_workspace.clone() else {
                    self.finish_workspace_file_restore(
                        tab_id,
                        Err(WorkspaceRestoreFailure::ResourceFailure),
                        crate::locale::text("The file editor service is unavailable."),
                        cx,
                    );
                    return;
                };
                let activate = self
                    .workspace_controller
                    .as_ref()
                    .is_some_and(|controller| {
                        controller.snapshot().active_tab_id.as_ref() == Some(tab_id)
                    });
                let result = editor.update(cx, |workspace, cx| {
                    workspace.open_workspace_file(endpoint.clone(), title, readonly, activate, cx)
                });
                match result {
                    Ok(()) => self.finish_workspace_file_restore(
                        tab_id,
                        Ok(Some(endpoint)),
                        SharedString::default(),
                        cx,
                    ),
                    Err(error) => self.finish_workspace_file_restore(
                        tab_id,
                        Err(WorkspaceRestoreFailure::ResourceFailure),
                        crate::locale::static_text(error.public_message()).into(),
                        cx,
                    ),
                }
            }
            WorkspaceSessionTab::SftpTransfer { .. } => {
                self.restore_sftp_transfer_tab(tab_id, tab, window, cx);
            }
            WorkspaceSessionTab::Unsupported { kind, .. } => {
                self.finish_workspace_file_restore(
                    tab_id,
                    Err(WorkspaceRestoreFailure::UnsupportedTab),
                    format!(
                        "{}{}{}",
                        crate::locale::text("This version cannot restore workspace tab type \"",),
                        kind,
                        crate::locale::text("\"; the original snapshot was kept.",),
                    )
                    .into(),
                    cx,
                );
            }
            WorkspaceSessionTab::Terminal { .. } | WorkspaceSessionTab::Extension { .. } => {}
        }
    }

    pub(super) fn retry_workspace_file_tab(
        &mut self,
        tab_id: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_files.retry_failed_tab(tab_id) {
            self.ensure_workspace_file_tab(tab_id, window, cx);
        }
    }

    pub(super) fn remove_workspace_file_tab_after_close(&mut self, tab_id: &TabId) {
        self.workspace_files.right_browser_contexts.remove(tab_id);
        self.workspace_files.host_tab_scroll_handles.remove(tab_id);
        self.workspace_files
            .documents
            .retain(|(owner, _), _| owner != tab_id);
        self.workspace_files
            .directories
            .retain(|(owner, _), _| owner != tab_id);
        self.workspace_files.tabs.remove(tab_id);
        self.files_workspace_selection.reconcile_removed_tab(
            tab_id,
            self.workspace_controller
                .as_ref()
                .map(|controller| controller.snapshot()),
        );
    }

    pub(super) fn activate_workspace_file_tab(&mut self, tab_id: &TabId, cx: &mut Context<Self>) {
        let Some(runtime) = self.workspace_files.tabs.get(tab_id) else {
            return;
        };
        let Some(endpoint) = runtime.endpoint.clone() else {
            return;
        };
        let WorkspaceSessionTab::WorkspaceFile { title, .. } = &runtime.tab else {
            return;
        };
        let readonly = self
            .workspace_files
            .workspace_file_requires_readonly(&endpoint);
        if let Some(editor) = self.file_editor_workspace.clone() {
            let result = editor.update(cx, |workspace, cx| {
                workspace.open_workspace_file(endpoint, title.clone(), readonly, true, cx)
            });
            if let Err(error) = result {
                self.status = Some(crate::locale::static_text(error.public_message()).into());
                cx.notify();
                return;
            }
            self.cancel_visible_transfer_preparation(cx);
            self.center_panel = CenterPanel::Editor;
            cx.notify();
        }
    }

    fn finish_workspace_file_restore(
        &mut self,
        tab_id: &TabId,
        result: Result<Option<FileEndpoint>, WorkspaceRestoreFailure>,
        message: SharedString,
        cx: &mut Context<Self>,
    ) {
        let controller_result = result.as_ref().map(|_| ()).map_err(|failure| *failure);
        self.workspace_files
            .set_result(tab_id, result.map_err(|failure| (failure, message.clone())));
        if let Some(controller) = self.workspace_controller.as_mut()
            && let Err(error) = controller.record_restore_result(
                WorkspaceRestoreItemId::Tab(tab_id.clone()),
                controller_result,
            )
        {
            self.status = Some(crate::locale::static_text(error.public_message()).into());
        }
        if !message.is_empty() {
            self.status = Some(message);
        }
        self.refresh_workspace_views(cx);
        cx.notify();
    }

    fn restore_sftp_transfer_tab(
        &mut self,
        tab_id: &TabId,
        tab: WorkspaceSessionTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let local_root = match std::env::current_dir() {
            Ok(path) => path,
            Err(_) => {
                self.finish_workspace_file_restore(
                    tab_id,
                    Err(WorkspaceRestoreFailure::ResourceFailure),
                    crate::locale::text(
                        "The local file directory is unavailable; the SFTP workspace was not restored.",
                    ),
                    cx,
                );
                return;
            }
        };
        let endpoints = match sftp_transfer_endpoints(&tab, &local_root) {
            Ok(endpoints) => endpoints,
            Err(issue) => {
                self.finish_workspace_file_restore(
                    tab_id,
                    Err(issue.restore_failure()),
                    issue.message(),
                    cx,
                );
                return;
            }
        };
        let (Some(files), Some(transfers)) =
            (self.services.files.clone(), self.services.transfers.clone())
        else {
            self.finish_workspace_file_restore(
                tab_id,
                Err(WorkspaceRestoreFailure::ResourceFailure),
                crate::locale::text(
                    "The file or transfer service is unavailable; the SFTP workspace was not restored.",
                ),
                cx,
            );
            return;
        };

        let executor = self.services.executor.clone();
        let right_endpoint = endpoints.right.clone();
        let initial_endpoint = right_endpoint
            .clone()
            .unwrap_or_else(|| FileEndpoint::Local {
                path: local_root.clone(),
            });
        let target_name_lookup = crate::features::files::FileTargetNameLookup::new(
            self.services.hosts.clone(),
            self.services.operations.clone(),
        );
        let pane = cx.new(|_| {
            FilesPane::new(
                files,
                transfers,
                executor,
                target_name_lookup,
                initial_endpoint,
            )
        });
        let density = super::preferences::current_interface_density(self);
        let open_result = pane.update(cx, |files, cx| {
            files.set_transfer_origin(Some(TransferOrigin::SftpWorkspace(tab_id.clone())), cx);
            files.set_interface_density(density, cx);
            files.open_workspace_transfer(
                endpoints.left.clone(),
                right_endpoint,
                None,
                endpoints.initial_right_selection.clone(),
                cx,
            )
        });
        if let Err(error) = open_result {
            self.finish_workspace_file_restore(
                tab_id,
                Err(WorkspaceRestoreFailure::ResourceFailure),
                crate::locale::static_text(error.public_message()).into(),
                cx,
            );
            return;
        }
        pane.update(cx, |files, cx| files.set_host_picker_enabled(true, cx));
        let subscriptions = Self::subscribe_files_pane_events(&pane, window, cx);
        self.workspace_files
            .set_files_pane(tab_id, pane, subscriptions);
        self.finish_workspace_file_restore(tab_id, Ok(None), SharedString::default(), cx);
    }
}

impl RootView {
    pub(super) fn handle_workspace_file_tab_action(
        &mut self,
        tab_id: &TabId,
        action: WorkspaceFileTabAction,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let snapshot_tab = self.workspace_controller.as_ref().and_then(|controller| {
            controller
                .snapshot()
                .terminal_tabs
                .iter()
                .find(|tab| tab.id() == tab_id)
                .cloned()
        });
        let Some(endpoint) =
            workspace_file_action_endpoint(tab_id, snapshot_tab.as_ref(), &self.workspace_files)
        else {
            self.status = Some(crate::locale::text(
                "The file tab target is stale or not ready. Reopen the file tab and try again.",
            ));
            cx.notify();
            return;
        };

        match action {
            WorkspaceFileTabAction::CopyFullPath => {
                let Some(path) = workspace_file_full_path(&endpoint) else {
                    self.status = Some(crate::locale::text(
                        "This local path cannot be represented losslessly as clipboard text.",
                    ));
                    cx.notify();
                    return;
                };
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(path));
                self.status = None;
                cx.notify();
            }
            WorkspaceFileTabAction::Reload => {
                let Some(editor) = self.file_editor_workspace.clone() else {
                    self.status = Some(crate::locale::text("The file editor is unavailable."));
                    cx.notify();
                    return;
                };
                if !editor_projection_contains_endpoint(
                    &editor.read(cx).workspace_projection(),
                    &endpoint,
                ) {
                    self.status = Some(crate::locale::text(
                        "This file is not open in the editor. Open it from the Files panel first.",
                    ));
                    cx.notify();
                    return;
                }
                let accepted = editor.update(cx, |workspace, cx| {
                    workspace.request_user_reload(endpoint.clone(), None, cx)
                });
                self.status = (!accepted).then(|| {
                    crate::locale::text(
                        "The editor is busy or another confirmation is pending. Finish that action first.",
                    )
                });
                cx.notify();
            }
        }
    }
}

fn workspace_file_endpoint_parts(
    target: &WorkspaceTargetRef,
    path: &str,
    source: dustterm_application::workspace::WorkspaceFileSource,
) -> Result<FileEndpoint, WorkspaceFileRestoreIssue> {
    if path.trim().is_empty() || path.chars().any(char::is_control) {
        return Err(WorkspaceFileRestoreIssue::InvalidPath);
    }
    if let WorkspaceTargetRef::Unavailable { reason, .. } = target {
        return Err(WorkspaceFileRestoreIssue::Unavailable(*reason));
    }
    match (source, target) {
        (
            dustterm_application::workspace::WorkspaceFileSource::Sftp,
            WorkspaceTargetRef::Ssh { host_id },
        ) => ensure_persisted_host(host_id)?,
        (
            dustterm_application::workspace::WorkspaceFileSource::Container,
            WorkspaceTargetRef::DockerContainer { host_id, .. },
        ) => ensure_persisted_host(host_id)?,
        (dustterm_application::workspace::WorkspaceFileSource::Sftp, _)
        | (dustterm_application::workspace::WorkspaceFileSource::Container, _) => {
            return Err(WorkspaceFileRestoreIssue::UnsupportedTarget);
        }
        _ => {}
    }

    match target {
        WorkspaceTargetRef::Local { .. } => Ok(FileEndpoint::Local { path: path.into() }),
        WorkspaceTargetRef::Ssh { host_id } => {
            ensure_persisted_host(host_id)?;
            Ok(FileEndpoint::Remote {
                host_id: host_id.clone(),
                path: RemotePath::parse(path)
                    .map_err(|_| WorkspaceFileRestoreIssue::InvalidPath)?,
            })
        }
        WorkspaceTargetRef::DockerContainer {
            host_id,
            container_id,
            runtime,
            ..
        } => {
            ensure_persisted_host(host_id)?;
            if container_id.trim().is_empty() {
                return Err(WorkspaceFileRestoreIssue::MissingTarget);
            }
            Ok(FileEndpoint::Container {
                host_id: Some(host_id.clone()),
                runtime: match runtime {
                    dustterm_application::workspace::WorkspaceContainerRuntime::Docker => {
                        ContainerRuntime::Docker
                    }
                    dustterm_application::workspace::WorkspaceContainerRuntime::Podman => {
                        ContainerRuntime::Podman
                    }
                },
                container_id: container_id.clone(),
                path: RemotePath::parse(path)
                    .map_err(|_| WorkspaceFileRestoreIssue::InvalidPath)?,
            })
        }
        WorkspaceTargetRef::Telnet { .. }
        | WorkspaceTargetRef::Serial { .. } => {
            Err(WorkspaceFileRestoreIssue::UnsupportedTarget)
        }
        WorkspaceTargetRef::Unavailable { reason, .. } => {
            Err(WorkspaceFileRestoreIssue::Unavailable(*reason))
        }
    }
}

fn stored_sftp_transfer_endpoint(endpoint: &FileEndpoint) -> AppResult<(Option<HostId>, String)> {
    match endpoint {
        FileEndpoint::Local { path } => {
            let path = path
                .to_str()
                .filter(|path| !path.is_empty())
                .ok_or_else(|| AppError::invalid("The local path cannot be saved without loss"))?;
            Ok((None, path.to_owned()))
        }
        FileEndpoint::Remote { host_id, path } if !host_id.as_str().starts_with("external:") => {
            Ok((Some(host_id.clone()), path.as_str().to_owned()))
        }
        FileEndpoint::Remote { .. } | FileEndpoint::Container { .. } => {
            Err(AppError::invalid("The current endpoint cannot be saved as an SFTP transfer tab"))
        }
    }
}

fn update_sftp_transfer_descriptor(
    tab: &mut WorkspaceSessionTab,
    left: &FileEndpoint,
    right: &Option<FileEndpoint>,
) -> AppResult<()> {
    let (left_host, left_path) = stored_sftp_transfer_endpoint(left)?;
    let (right_host, right_path) = match right {
        Some(endpoint) => {
            let (host, path) = stored_sftp_transfer_endpoint(endpoint)?;
            (host, Some(path))
        }
        None => (None, None),
    };
    let WorkspaceSessionTab::SftpTransfer {
        machine_id,
        left_host_id,
        locked_left_host_id,
        right_host_id,
        external_launch_id,
        initial_left_path,
        initial_right_path,
        initial_right_selection,
        ..
    } = tab
    else {
        return Err(AppError::conflict("The workspace tab is no longer an SFTP transfer tab"));
    };
    if external_launch_id.is_some() {
        return Err(AppError::invalid("A temporary connection cannot be saved in a restorable workspace"));
    }
    *machine_id = right_host
        .as_ref()
        .or(left_host.as_ref())
        .map(|host| host.as_str().to_owned())
        .unwrap_or_else(|| "local".to_owned());
    *left_host_id = left_host;
    *locked_left_host_id = None;
    *right_host_id = right_host;
    *initial_left_path = Some(left_path);
    *initial_right_path = right_path;
    *initial_right_selection = None;
    Ok(())
}

fn sftp_transfer_endpoints(
    tab: &WorkspaceSessionTab,
    local_root: &Path,
) -> Result<SftpTransferEndpoints, WorkspaceFileRestoreIssue> {
    let WorkspaceSessionTab::SftpTransfer {
        left_host_id,
        locked_left_host_id,
        right_host_id,
        external_launch_id,
        initial_left_path,
        initial_right_path,
        initial_right_selection,
        ..
    } = tab
    else {
        return Err(WorkspaceFileRestoreIssue::UnsupportedTarget);
    };
    if external_launch_id.is_some() {
        return Err(WorkspaceFileRestoreIssue::ExternalTarget);
    }
    if [initial_left_path.as_deref(), initial_right_path.as_deref()]
        .into_iter()
        .flatten()
        .any(|path| path.chars().any(char::is_control))
    {
        return Err(WorkspaceFileRestoreIssue::InvalidPath);
    }
    let left_host_id = locked_left_host_id.as_ref().or(left_host_id.as_ref());
    if let Some(host_id) = left_host_id {
        ensure_persisted_host(host_id)?;
    }
    if let Some(host_id) = right_host_id {
        ensure_persisted_host(host_id)?;
    }
    let left_path = initial_left_path
        .as_deref()
        .filter(|path| !path.trim().is_empty());
    let left = match left_host_id {
        Some(host_id) => FileEndpoint::Remote {
            host_id: host_id.clone(),
            path: RemotePath::parse(left_path.unwrap_or("/"))
                .map_err(|_| WorkspaceFileRestoreIssue::InvalidPath)?,
        },
        None => FileEndpoint::Local {
            path: left_path
                .map(Path::new)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| local_root.to_path_buf()),
        },
    };
    let right = match right_host_id {
        Some(host_id) => Some(FileEndpoint::Remote {
            host_id: host_id.clone(),
            path: RemotePath::parse(initial_right_path.as_deref().unwrap_or("/"))
                .map_err(|_| WorkspaceFileRestoreIssue::InvalidPath)?,
        }),
        None => initial_right_path
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .map(|path| FileEndpoint::Local {
                path: Path::new(path).to_path_buf(),
            }),
    };
    Ok(SftpTransferEndpoints {
        left,
        right,
        locked_left_host_id: locked_left_host_id.clone(),
        initial_right_selection: initial_right_selection.clone(),
    })
}

fn ensure_persisted_host(host_id: &HostId) -> Result<(), WorkspaceFileRestoreIssue> {
    if host_id.as_str().starts_with("external:") {
        Err(WorkspaceFileRestoreIssue::ExternalTarget)
    } else {
        Ok(())
    }
}

pub(super) fn sftp_transfer_tab_for_host(
    id: TabId,
    host_id: HostId,
    initial_left_path: Option<String>,
    initial_right_path: &RemotePath,
    title: &str,
) -> WorkspaceSessionTab {
    WorkspaceSessionTab::SftpTransfer {
        id,
        tab_group_id: None,
        title: title.to_owned(),
        machine_id: host_id.as_str().to_owned(),
        left_host_id: None,
        locked_left_host_id: None,
        right_host_id: Some(host_id),
        external_launch_id: None,
        initial_left_path,
        initial_right_path: Some(initial_right_path.as_str().to_owned()),
        initial_right_selection: None,
    }
}

fn editor_projection_contains_endpoint(
    projection: &EditorWorkspaceProjection,
    endpoint: &FileEndpoint,
) -> bool {
    projection.tabs.iter().any(|tab| &tab.endpoint == endpoint)
}

fn workspace_file_action_endpoint(
    tab_id: &TabId,
    snapshot_tab: Option<&WorkspaceSessionTab>,
    runtime: &WorkspaceFileRuntime,
) -> Option<FileEndpoint> {
    if matches!(
        snapshot_tab,
        Some(WorkspaceSessionTab::FileWorkspace { .. })
    ) {
        let registered = runtime.tabs.get(tab_id)?;
        return (registered.status == WorkspaceFileRestoreState::Ready
            && snapshot_tab == Some(&registered.tab))
        .then(|| runtime.host_active_document(tab_id))
        .flatten();
    }
    let WorkspaceSessionTab::WorkspaceFile {
        id,
        target,
        path,
        source,
        ..
    } = snapshot_tab?
    else {
        return None;
    };
    if id != tab_id {
        return None;
    }
    let runtime_tab = runtime.tabs.get(tab_id)?;
    if runtime_tab.status != WorkspaceFileRestoreState::Ready || runtime_tab.tab.id() != tab_id {
        return None;
    }
    if runtime_tab.transient {
        let WorkspaceSessionTab::WorkspaceFile {
            target: registered_target,
            path: registered_path,
            source: registered_source,
            ..
        } = &runtime_tab.tab
        else {
            return None;
        };
        return (target == registered_target
            && path == registered_path
            && source == registered_source)
            .then(|| runtime_tab.endpoint.clone())
            .flatten();
    }
    let endpoint = workspace_file_endpoint_parts(target, path, *source).ok()?;
    (runtime_tab.endpoint.as_ref() == Some(&endpoint)).then_some(endpoint)
}

fn workspace_file_full_path(endpoint: &FileEndpoint) -> Option<String> {
    match endpoint {
        FileEndpoint::Local { path } => path.to_str().map(str::to_owned),
        FileEndpoint::Remote { path, .. } | FileEndpoint::Container { path, .. } => {
            Some(path.as_str().to_owned())
        }
    }
}

fn should_return_to_terminal_after_editor_close(
    center_panel: CenterPanel,
    projection: &EditorWorkspaceProjection,
    active_tab_is_terminal: bool,
) -> bool {
    center_panel == CenterPanel::Editor && projection.tabs.is_empty() && active_tab_is_terminal
}

impl WorkspaceFileRestoreIssue {
    fn restore_failure(self) -> WorkspaceRestoreFailure {
        match self {
            Self::MissingTarget | Self::ExternalTarget => WorkspaceRestoreFailure::MissingTarget,
            Self::Unavailable(reason) => WorkspaceRestoreFailure::UnavailableTarget(reason),
            Self::UnsupportedTarget => WorkspaceRestoreFailure::UnsupportedTab,
            Self::InvalidPath => WorkspaceRestoreFailure::UnavailableTarget(
                WorkspaceTargetUnavailableReason::Malformed,
            ),
        }
    }

    fn message(self) -> SharedString {
        match self {
            Self::MissingTarget => crate::locale::text(
                "The workspace target is missing or unavailable. No other host was selected.",
            ),
            Self::UnsupportedTarget => crate::locale::text(
                "This file target is not supported by the configured file service.",
            ),
            Self::InvalidPath => crate::locale::text(
                "The workspace file path is invalid. The original snapshot was kept.",
            ),
            Self::ExternalTarget => crate::locale::text(
                "This temporary external connection cannot be restored after restart. The original tab was kept.",
            ),
            Self::Unavailable(_) => crate::locale::text(
                "The workspace target could not be restored safely; the original snapshot was kept.",
            ),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_workspace_files.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/root_workspace_file_access.rs"]
mod file_access_tests;
