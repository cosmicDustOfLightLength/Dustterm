//! Restores and saves the workspace (v3); no windows or sessions are held here.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::{SharedString, assets::IconName};
use dustterm_application::{
    AppError, AppResult,
    workspace::{
        WorkspaceLocalMachineScope, WorkspaceMachineStatus, WorkspacePaneMode,
        WorkspaceSessionDocument, WorkspaceSessionExpectedRevision, WorkspaceSessionLoad,
        WorkspaceSessionPane, WorkspaceSessionRevision, WorkspaceSessionSaveOutcome,
        WorkspaceSessionSnapshot, WorkspaceSessionTab, WorkspaceTabGroup, WorkspaceTabGroupColor,
        WorkspaceTabGroupId, WorkspaceTargetRef, WorkspaceTargetUnavailableReason,
    },
};
use dustterm_domain::{
    connections::RemoteProtocol,
    identity::{PaneId, TabId},
    workspace::{SplitDirection, TerminalLayoutNode},
};

use super::{
    connections::host_icons::{HostIconKind, host_icon_name},
    workspace_panes::WorkspacePaneEvent,
    workspace_tabs::{
        GroupTabMoveDirection, TabDropPlacement, WorkspaceCloseBatchIntent, WorkspaceTabEvent,
        WorkspaceTabGroupProjection, WorkspaceTabKind, WorkspaceTabProjection,
    },
};

fn connection_icon(pane: &WorkspaceSessionPane) -> Option<IconName> {
    let host = match pane.mode {
        WorkspacePaneMode::Local => HostIconKind::Local,
        WorkspacePaneMode::Ssh => HostIconKind::Remote(RemoteProtocol::Ssh),
        WorkspacePaneMode::Telnet => HostIconKind::Remote(RemoteProtocol::Telnet),
        WorkspacePaneMode::Serial => HostIconKind::Remote(RemoteProtocol::Serial),
        WorkspacePaneMode::Container => return Some(IconName::Box),
        WorkspacePaneMode::Preview => return None,
    };
    Some(host_icon_name(host))
}

/// Identifier of the remote or local host; a container keeps its own icon.
fn saved_host(pane: &WorkspaceSessionPane) -> Option<String> {
    match pane.target.as_ref()? {
        WorkspaceTargetRef::Local { profile_id } => profile_id.clone(),
        WorkspaceTargetRef::Ssh { host_id }
        | WorkspaceTargetRef::Telnet { host_id }
        | WorkspaceTargetRef::Serial { host_id } => Some(host_id.as_str().to_owned()),
        WorkspaceTargetRef::DockerContainer { .. } | WorkspaceTargetRef::Unavailable { .. } => None,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkspaceRestoreItem {
    TerminalPane {
        tab_id: TabId,
        pane: Box<WorkspaceSessionPane>,
    },
    SftpTransfer {
        tab: Box<WorkspaceSessionTab>,
    },
    WorkspaceFile {
        tab: Box<WorkspaceSessionTab>,
    },
    Extension {
        tab: Box<WorkspaceSessionTab>,
    },
    UnsupportedTab {
        tab: Box<WorkspaceSessionTab>,
    },
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum WorkspaceRestoreItemId {
    Pane(PaneId),
    Tab(TabId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceRestoreFailure {
    MissingTarget,
    UnavailableTarget(WorkspaceTargetUnavailableReason),
    UnsupportedTab,
    Cancelled,
    ResourceFailure,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkspaceRestoreStatus {
    Pending,
    Ready,
    Failed(WorkspaceRestoreFailure),
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkspaceResourceOperation {
    CreatePane {
        operation_id: String,
        tab_id: TabId,
        source_pane_id: PaneId,
        pane: Box<WorkspaceSessionPane>,
    },
    ClosePane {
        operation_id: String,
        tab_id: TabId,
        pane_id: PaneId,
    },
    CloseTab {
        operation_id: String,
        tab_id: TabId,
        tab: Box<WorkspaceSessionTab>,
        pane_ids: Vec<PaneId>,
    },
}

#[derive(Clone, Copy)]
struct TransientLocalContainerBinding<'a> {
    tab_id: &'a TabId,
    pane_id: &'a PaneId,
    container_id: &'a str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceSplitTargetOption {
    pub target: WorkspaceTargetRef,
    pub title: String,
    pub detail: Option<String>,
    pub group_id: Option<String>,
}

pub struct WorkspaceSplitInsertion {
    pub neighbor_pane_id: PaneId,
    pub target: WorkspaceTargetRef,
    pub title: String,
    pub direction: SplitDirection,
    pub before: bool,
}

impl WorkspaceResourceOperation {
    pub fn operation_id(&self) -> &str {
        match self {
            Self::CreatePane { operation_id, .. }
            | Self::ClosePane { operation_id, .. }
            | Self::CloseTab { operation_id, .. } => operation_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkspaceControllerEffect {
    Unchanged,
    Changed { generation: u64 },
    ResourceOperation(WorkspaceResourceOperation),
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceSaveRequest {
    pub request_id: String,
    pub generation: u64,
    pub base_document: WorkspaceSessionDocument,
    pub expected_revision: WorkspaceSessionExpectedRevision,
    pub base_snapshot: WorkspaceSessionSnapshot,
    pub source_snapshot: WorkspaceSessionSnapshot,
    pub desired_snapshot: WorkspaceSessionSnapshot,
    pub candidate_document: WorkspaceSessionDocument,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkspacePersistenceState {
    Clean,
    Dirty,
    Saving { request_id: String, generation: u64 },
    Conflict { latest: Box<WorkspaceSessionLoad> },
    OutcomeUnknown { request: Box<WorkspaceSaveRequest> },
    ReadbackConfirmedUncommitted { latest: Box<WorkspaceSessionLoad> },
    Failed,
}

pub struct WorkspaceController {
    base_document: WorkspaceSessionDocument,
    base_revision: WorkspaceSessionExpectedRevision,
    base_snapshot: WorkspaceSessionSnapshot,
    snapshot: WorkspaceSessionSnapshot,
    clean_working_snapshot: WorkspaceSessionSnapshot,
    generation: u64,
    save_state: WorkspacePersistenceState,
    in_flight_save: Option<WorkspaceSaveRequest>,
    pending_resource: Option<PendingResourceChange>,
    close_batch: Option<PendingTabCloseBatch>,
    restore_status: BTreeMap<WorkspaceRestoreItemId, WorkspaceRestoreStatus>,
    memory_only: bool,
    transfer_pending: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DetachedWorkspaceTab {
    pub(crate) tab: WorkspaceSessionTab,
    pub(crate) panes: Vec<WorkspaceSessionPane>,
    group: Option<WorkspaceTabGroup>,
    index: usize,
    active_tab_id: Option<TabId>,
    focused_pane_id: Option<PaneId>,
    selected_machine_id: Option<String>,
    restore_status: BTreeMap<WorkspaceRestoreItemId, WorkspaceRestoreStatus>,
    text_zoom: Option<i8>,
}

struct PendingResourceChange {
    operation: WorkspaceResourceOperation,
    candidate: WorkspaceSessionSnapshot,
    failed: Option<WorkspaceRestoreFailure>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingTabCloseBatch {
    intent: WorkspaceCloseBatchIntent,
    next_index: usize,
}

impl WorkspaceController {
    pub fn from_loaded(
        document: WorkspaceSessionDocument,
        revision: WorkspaceSessionRevision,
    ) -> AppResult<Self> {
        Self::from_baseline(
            document,
            WorkspaceSessionExpectedRevision::Revision(revision),
        )
    }

    /// Starts with no tabs, whatever the file holds; the next save clears them there too.
    pub fn forget_tabs(&mut self) {
        self.snapshot = self.snapshot.clone().without_tabs();
        self.restore_status.clear();
        self.mark_changed();
    }

    pub fn from_missing() -> AppResult<Self> {
        Self::from_baseline(
            WorkspaceSessionDocument::empty_v3(),
            WorkspaceSessionExpectedRevision::Missing,
        )
    }

    fn from_baseline(
        document: WorkspaceSessionDocument,
        base_revision: WorkspaceSessionExpectedRevision,
    ) -> AppResult<Self> {
        let snapshot = document.workspace_snapshot()?;
        let restore_status = initial_restore_status(&snapshot);
        Ok(Self {
            base_document: document,
            base_revision,
            base_snapshot: snapshot.clone(),
            snapshot: snapshot.clone(),
            clean_working_snapshot: snapshot,
            generation: 0,
            save_state: WorkspacePersistenceState::Clean,
            in_flight_save: None,
            pending_resource: None,
            close_batch: None,
            restore_status,
            memory_only: false,
            transfer_pending: false,
        })
    }

    pub(crate) fn from_memory() -> AppResult<Self> {
        let mut controller = Self::from_missing()?;
        controller.memory_only = true;
        Ok(controller)
    }

    pub(crate) fn detach_terminal_tab(
        &mut self,
        tab_id: &TabId,
    ) -> AppResult<DetachedWorkspaceTab> {
        self.ensure_transfer_available(false, false)?;
        let index = self
            .snapshot
            .terminal_tabs
            .iter()
            .position(|tab| tab.id() == tab_id)
            .ok_or_else(|| AppError::not_found("The workspace tab does not exist"))?;
        let tab = self.snapshot.terminal_tabs[index].clone();
        let layout = tab
            .terminal_layout()
            .ok_or_else(|| AppError::invalid("Only terminal tabs can be moved"))?;
        let pane_ids = layout.pane_ids();
        let panes = pane_ids
            .iter()
            .map(|id| {
                self.snapshot
                    .terminal_panes
                    .iter()
                    .find(|pane| &pane.id == id)
                    .cloned()
                    .ok_or_else(|| AppError::invalid("The terminal layout has no split metadata"))
            })
            .collect::<AppResult<Vec<_>>>()?;
        let group = tab
            .tab_group_id()
            .and_then(|id| self.snapshot.tab_groups.get(id))
            .cloned();
        let restore_status = pane_ids
            .iter()
            .filter_map(|id| {
                let key = WorkspaceRestoreItemId::Pane(id.clone());
                self.restore_status
                    .get(&key)
                    .copied()
                    .map(|status| (key, status))
            })
            .collect();
        let detached = DetachedWorkspaceTab {
            text_zoom: self.snapshot.text_zoom.get(tab.id()).copied(),
            tab,
            panes,
            group,
            index,
            active_tab_id: self.snapshot.active_tab_id.clone(),
            focused_pane_id: self.snapshot.focused_pane_id.clone(),
            selected_machine_id: self.snapshot.selected_machine_id.clone(),
            restore_status,
        };
        let detached_group_id = detached.tab.tab_group_id().cloned();
        let mut candidate = self.snapshot.clone();
        remove_tab_from_snapshot(&mut candidate, index);
        prune_empty_tab_group(&mut candidate, detached_group_id.as_ref());
        candidate
            .validate()
            .map_err(|_| AppError::invalid("The workspace snapshot after the move is invalid"))?;
        self.snapshot = candidate;
        self.reconcile_restore_status_after_runtime_sync();
        self.transfer_pending = true;
        self.mark_changed();
        Ok(detached)
    }

    pub(crate) fn insert_detached_terminal_tab(
        &mut self,
        detached: &DetachedWorkspaceTab,
        rollback: bool,
    ) -> AppResult<()> {
        self.ensure_transfer_available(rollback, !rollback)?;
        let tab_id = detached.tab.id();
        let layout = detached
            .tab
            .terminal_layout()
            .ok_or_else(|| AppError::invalid("Only terminal tabs can be moved"))?;
        let pane_ids = layout.pane_ids();
        if pane_ids.len() != detached.panes.len()
            || pane_ids
                .iter()
                .any(|id| !detached.panes.iter().any(|pane| &pane.id == id))
            || self
                .snapshot
                .terminal_tabs
                .iter()
                .any(|tab| tab.id() == tab_id)
            || detached.panes.iter().any(|pane| {
                self.snapshot
                    .terminal_panes
                    .iter()
                    .any(|current| current.id == pane.id)
            })
        {
            return Err(AppError::conflict("The terminal tab or split identity is already in use"));
        }
        let mut candidate = self.snapshot.clone();
        if let Some(group_id) = detached.tab.tab_group_id() {
            let group = detached
                .group
                .as_ref()
                .ok_or_else(|| AppError::invalid("The tab group metadata is missing"))?;
            if candidate
                .tab_groups
                .get(group_id)
                .is_some_and(|current| current != group)
            {
                return Err(AppError::conflict("The target window has a different tab group with the same name"));
            }
            candidate
                .tab_groups
                .entry(group_id.clone())
                .or_insert_with(|| group.clone());
        }
        let index = if rollback {
            detached.index.min(candidate.terminal_tabs.len())
        } else {
            candidate.terminal_tabs.len()
        };
        candidate.terminal_tabs.insert(index, detached.tab.clone());
        if let Some(zoom) = detached.text_zoom {
            candidate.text_zoom.insert(tab_id.clone(), zoom);
        }
        candidate
            .terminal_panes
            .extend(detached.panes.iter().cloned());
        if rollback {
            candidate.active_tab_id = detached.active_tab_id.clone();
            candidate.focused_pane_id = detached.focused_pane_id.clone();
            candidate.selected_machine_id = detached.selected_machine_id.clone();
        } else {
            candidate.active_tab_id = Some(tab_id.clone());
            candidate.focused_pane_id = detached
                .focused_pane_id
                .as_ref()
                .filter(|id| pane_ids.contains(id))
                .cloned()
                .or_else(|| pane_ids.first().cloned());
            candidate.selected_machine_id = candidate.focused_pane_id.as_ref().and_then(|id| {
                detached
                    .panes
                    .iter()
                    .find(|pane| &pane.id == id)
                    .map(|pane| pane.machine_id.clone())
            });
        }
        candidate
            .validate()
            .map_err(|_| AppError::invalid("The workspace snapshot after the move is invalid"))?;
        self.snapshot = candidate;
        self.reconcile_restore_status_after_runtime_sync();
        self.restore_status.extend(detached.restore_status.clone());
        if rollback {
            self.transfer_pending = false;
        }
        self.mark_changed();
        Ok(())
    }

    pub(crate) fn finish_terminal_tab_transfer(&mut self) -> bool {
        if !self.transfer_pending {
            return false;
        }
        self.transfer_pending = false;
        true
    }

    fn ensure_transfer_available(&self, rollback: bool, receiving: bool) -> AppResult<()> {
        if self.transfer_pending != rollback {
            return Err(AppError::conflict("The workspace window-move transaction state does not match"));
        }
        if self.pending_resource.is_some()
            || matches!(
                &self.save_state,
                WorkspacePersistenceState::Conflict { .. }
                    | WorkspacePersistenceState::OutcomeUnknown { .. }
                    | WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. }
            )
        {
            return Err(AppError::conflict("The workspace has unfinished resource or save operations"));
        }
        if self.close_batch.is_some() || (self.in_flight_save.is_some() && !receiving) {
            return Err(AppError::conflict("Wait for the workspace to close or save before moving the tab"));
        }
        Ok(())
    }

    pub fn snapshot(&self) -> &WorkspaceSessionSnapshot {
        &self.snapshot
    }

    pub fn tab_projections(&self) -> Vec<WorkspaceTabProjection> {
        ordered_tab_indices(&self.snapshot)
            .into_iter()
            .filter_map(|index| self.snapshot.terminal_tabs.get(index))
            .map(|tab| {
                let (kind, layout) = match tab {
                    WorkspaceSessionTab::Terminal { layout, .. } => {
                        (WorkspaceTabKind::Terminal, Some(layout.clone()))
                    }
                    WorkspaceSessionTab::SftpTransfer { .. } => {
                        (WorkspaceTabKind::SftpTransfer, None)
                    }
                    WorkspaceSessionTab::FileWorkspace { .. } => {
                        (WorkspaceTabKind::FileWorkspace, None)
                    }
                    WorkspaceSessionTab::WorkspaceFile { .. } => {
                        (WorkspaceTabKind::WorkspaceFile, None)
                    }
                    WorkspaceSessionTab::Extension { content_id, .. } => (
                        WorkspaceTabKind::Extension(SharedString::from(content_id.clone())),
                        None,
                    ),
                    WorkspaceSessionTab::Unsupported { kind, .. } => (
                        WorkspaceTabKind::Unsupported(SharedString::from(kind.clone())),
                        None,
                    ),
                };
                // The first pane decides, so the icon stays while the focus moves.
                let first_pane = layout.as_ref().and_then(|layout: &TerminalLayoutNode| {
                    let first = layout.pane_ids().into_iter().next()?;
                    let mut panes = self.snapshot.terminal_panes.iter();
                    panes.find(|pane| pane.id == first)
                });
                WorkspaceTabProjection {
                    id: tab.id().clone(),
                    title: SharedString::from(tab.title().to_owned()),
                    group_id: tab
                        .tab_group_id()
                        .map(|group_id| group_id.as_str().to_owned()),
                    active: self.snapshot.active_tab_id.as_ref() == Some(tab.id()),
                    kind,
                    icon: first_pane.and_then(connection_icon),
                    host: first_pane.and_then(saved_host),
                    layout,
                }
            })
            .collect()
    }

    pub fn tab_group_projections(&self) -> Vec<WorkspaceTabGroupProjection> {
        ordered_tab_group_ids(&self.snapshot)
            .into_iter()
            .enumerate()
            .filter_map(|(order, id)| {
                self.snapshot
                    .tab_groups
                    .get(&id)
                    .map(|group| WorkspaceTabGroupProjection {
                        id: id.as_str().to_owned(),
                        title: SharedString::from(group.title.clone()),
                        color: group.color.clone(),
                        collapsed: group.collapsed,
                        order,
                    })
            })
            .collect()
    }

    pub fn restore_plan(&self) -> Vec<WorkspaceRestoreItem> {
        let panes = self
            .snapshot
            .terminal_panes
            .iter()
            .map(|pane| (pane.id.clone(), pane.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut items = Vec::new();
        for tab in &self.snapshot.terminal_tabs {
            match tab {
                WorkspaceSessionTab::Terminal { id, layout, .. } => {
                    for pane_id in layout.pane_ids() {
                        if let Some(pane) = panes.get(&pane_id) {
                            items.push(WorkspaceRestoreItem::TerminalPane {
                                tab_id: id.clone(),
                                pane: Box::new(pane.clone()),
                            });
                        }
                    }
                }
                WorkspaceSessionTab::SftpTransfer { .. } => {
                    items.push(WorkspaceRestoreItem::SftpTransfer {
                        tab: Box::new(tab.clone()),
                    });
                }
                WorkspaceSessionTab::FileWorkspace { .. }
                | WorkspaceSessionTab::WorkspaceFile { .. } => {
                    items.push(WorkspaceRestoreItem::WorkspaceFile {
                        tab: Box::new(tab.clone()),
                    });
                }
                WorkspaceSessionTab::Extension { .. } => {
                    items.push(WorkspaceRestoreItem::Extension {
                        tab: Box::new(tab.clone()),
                    });
                }
                WorkspaceSessionTab::Unsupported { .. } => {
                    items.push(WorkspaceRestoreItem::UnsupportedTab {
                        tab: Box::new(tab.clone()),
                    });
                }
            }
        }
        items
    }

    pub fn record_restore_result(
        &mut self,
        item_id: WorkspaceRestoreItemId,
        result: Result<(), WorkspaceRestoreFailure>,
    ) -> AppResult<()> {
        let status = self
            .restore_status
            .get_mut(&item_id)
            .ok_or_else(|| AppError::not_found("The workspace restore item does not exist"))?;
        *status = match result {
            Ok(()) => WorkspaceRestoreStatus::Ready,
            Err(failure) => WorkspaceRestoreStatus::Failed(failure),
        };
        Ok(())
    }

    pub fn restore_status(
        &self,
        item_id: &WorkspaceRestoreItemId,
    ) -> Option<WorkspaceRestoreStatus> {
        self.restore_status.get(item_id).copied()
    }

    pub fn persistence_state(&self) -> &WorkspacePersistenceState {
        &self.save_state
    }

    pub fn has_unsaved_or_pending_work(&self) -> bool {
        self.snapshot != self.clean_working_snapshot
            || self.transfer_pending
            || self.pending_resource.is_some()
            || self.close_batch.is_some()
            || self.in_flight_save.is_some()
            || matches!(
                &self.save_state,
                WorkspacePersistenceState::Conflict { .. }
                    | WorkspacePersistenceState::OutcomeUnknown { .. }
                    | WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. }
            )
    }

    /// How much larger the text of a tab is than in the settings.
    pub(crate) fn text_zoom(&self, tab_id: &TabId) -> i8 {
        self.snapshot.text_zoom.get(tab_id).copied().unwrap_or(0)
    }

    pub(crate) fn set_text_zoom(&mut self, tab_id: &TabId, zoom: i8) {
        if self.text_zoom(tab_id) == zoom {
            return;
        }
        // A split that is being opened replaces the snapshot when it is ready.
        let candidate = self.pending_resource.as_mut().map(|change| &mut change.candidate);
        for snapshot in candidate.into_iter().chain([&mut self.snapshot]) {
            let tabs = &snapshot.terminal_tabs;
            snapshot
                .text_zoom
                .retain(|id, _| id != tab_id && tabs.iter().any(|tab| tab.id() == id));
            if zoom != 0 {
                snapshot.text_zoom.insert(tab_id.clone(), zoom);
            }
        }
        self.mark_changed();
    }

    pub fn synchronize_snapshot(
        &mut self,
        snapshot: WorkspaceSessionSnapshot,
    ) -> AppResult<WorkspaceControllerEffect> {
        self.synchronize_snapshot_inner(snapshot, None)
    }

    pub fn update_content_tab_state(
        &mut self,
        tab_id: &TabId,
        state_version: u32,
        state: serde_json::Value,
    ) -> AppResult<bool> {
        let mut snapshot = self.snapshot.clone();
        let tab = snapshot
            .terminal_tabs
            .iter_mut()
            .find(|tab| tab.id() == tab_id)
            .ok_or_else(|| AppError::not_found("The extension tab does not exist"))?;
        let WorkspaceSessionTab::Extension {
            state_version: current_version,
            state: current_state,
            ..
        } = tab
        else {
            return Err(AppError::invalid("The workspace tab is not extension content"));
        };
        if *current_version == state_version && *current_state == state {
            return Ok(false);
        }
        *current_version = state_version;
        *current_state = state;
        self.synchronize_snapshot(snapshot)?;
        Ok(true)
    }

    pub(crate) fn synchronize_snapshot_for_transient_local_container(
        &mut self,
        snapshot: WorkspaceSessionSnapshot,
        tab_id: &TabId,
        pane_id: &PaneId,
        container_id: &str,
    ) -> AppResult<WorkspaceControllerEffect> {
        self.synchronize_snapshot_inner(
            snapshot,
            Some(TransientLocalContainerBinding {
                tab_id,
                pane_id,
                container_id,
            }),
        )
    }

    fn synchronize_snapshot_inner(
        &mut self,
        snapshot: WorkspaceSessionSnapshot,
        transient_local_container: Option<TransientLocalContainerBinding<'_>>,
    ) -> AppResult<WorkspaceControllerEffect> {
        self.ensure_no_pending_resource()?;
        let state_is_saving = matches!(&self.save_state, WorkspacePersistenceState::Saving { .. });
        if state_is_saving != self.in_flight_save.is_some() {
            return Err(AppError::conflict("The workspace save state does not match the request in progress"));
        }
        snapshot
            .validate()
            .map_err(|_| AppError::invalid("The runtime workspace snapshot failed validation"))?;
        if snapshot == self.snapshot {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        validate_new_runtime_targets(&self.snapshot, &snapshot, transient_local_container)?;

        self.snapshot = snapshot;
        self.reconcile_restore_status_after_runtime_sync();
        self.mark_changed();
        Ok(WorkspaceControllerEffect::Changed {
            generation: self.generation,
        })
    }

    pub fn apply_tab_event(
        &mut self,
        event: WorkspaceTabEvent,
    ) -> AppResult<WorkspaceControllerEffect> {
        self.ensure_selection_allowed_during_failed_resource(matches!(
            &event,
            WorkspaceTabEvent::Activate(_)
        ))?;
        let effect = match event {
            WorkspaceTabEvent::FileAction { .. } => Ok(WorkspaceControllerEffect::Unchanged),
            WorkspaceTabEvent::TransferWindow(_) => {
                Err(AppError::unsupported("A window move must be handled by the workspace root"))
            }
            WorkspaceTabEvent::Duplicate(_) => {
                Err(AppError::unsupported("Duplicating a tab must be handled by the workspace root"))
            }
            WorkspaceTabEvent::Disconnect(_) => {
                Err(AppError::unsupported("Disconnecting a tab must be handled by the workspace root"))
            }
            WorkspaceTabEvent::Activate(tab_id) => self.activate_tab(&tab_id),
            WorkspaceTabEvent::Close(tab_id) => self.begin_close_tab(&tab_id),
            WorkspaceTabEvent::CloseBatch(intent) => self.begin_close_batch(intent),
            WorkspaceTabEvent::Reorder {
                tab_id,
                target_index,
            } => self.reorder_tab(&tab_id, target_index),
            WorkspaceTabEvent::DropOnTab {
                tab_id,
                target_tab_id,
                placement,
            } => self.drop_tab_on_tab(&tab_id, &target_tab_id, placement),
            WorkspaceTabEvent::MoveToUngroupedEnd(tab_id) => {
                self.move_tab_to_ungrouped_end(&tab_id)
            }
            WorkspaceTabEvent::MoveWithinGroup {
                tab_id,
                group_id,
                direction,
            } => self.move_tab_within_group(&tab_id, &group_id, direction),
            WorkspaceTabEvent::MoveToGroup { tab_id, group_id } => {
                self.move_tab_to_group(&tab_id, group_id.as_deref())
            }
            WorkspaceTabEvent::CreateGroupForTab { tab_id, title } => {
                self.create_tab_group_for_tab(&tab_id, &title)
            }
            WorkspaceTabEvent::RenameTab { tab_id, title } => self.rename_tab(&tab_id, &title),
            WorkspaceTabEvent::RenameGroup { group_id, title } => {
                self.rename_tab_group(&group_id, &title)
            }
            WorkspaceTabEvent::SetGroupColor { group_id, color } => {
                self.set_tab_group_color(&group_id, color)
            }
            WorkspaceTabEvent::SetGroupCollapsed {
                group_id,
                collapsed,
            } => self.set_tab_group_collapsed(&group_id, collapsed),
            WorkspaceTabEvent::MoveGroup {
                group_id,
                before_group_id,
            } => self.move_tab_group(&group_id, before_group_id.as_deref()),
            WorkspaceTabEvent::MoveGroupStep {
                group_id,
                direction,
            } => self.move_tab_group_step(&group_id, direction),
            WorkspaceTabEvent::DropGroupOnTab {
                group_id,
                target_tab_id,
                placement,
            } => self.drop_group_on_tab(&group_id, &target_tab_id, placement),
            WorkspaceTabEvent::Ungroup(group_id) => self.ungroup_tabs(&group_id),
        }?;
        self.mirror_selection_into_failed_split_candidate();
        Ok(effect)
    }

    pub fn apply_pane_event(
        &mut self,
        tab_id: &TabId,
        event: WorkspacePaneEvent,
    ) -> AppResult<WorkspaceControllerEffect> {
        self.ensure_selection_allowed_during_failed_resource(matches!(
            &event,
            WorkspacePaneEvent::Activate(_)
        ))?;
        let effect = match event {
            WorkspacePaneEvent::Activate(pane_id) => self.activate_pane(tab_id, &pane_id),
            WorkspacePaneEvent::Split {
                pane_id,
                direction,
                before,
            } => self.begin_split(tab_id, &pane_id, direction, before, None),
            WorkspacePaneEvent::ChooseSplitTarget { .. } => {
                Err(AppError::unsupported("Choosing a split target must be handled by the workspace root"))
            }
            WorkspacePaneEvent::CancelSplitTarget { .. } => Err(AppError::unsupported(
                "Cancelling a split target must be verified by the workspace root",
            )),
            WorkspacePaneEvent::Close(pane_id) => self.begin_close_pane(tab_id, &pane_id),
            WorkspacePaneEvent::CloseFromKeyboard { .. } => {
                Err(AppError::unsupported("A close requested from the keyboard must be verified by the workspace root first"))
            }
            WorkspacePaneEvent::ToggleBroadcastTarget { .. }
            | WorkspacePaneEvent::ShowBroadcast { .. } => {
                Err(AppError::unsupported("The group send target must be handled by the workspace root"))
            }
            WorkspacePaneEvent::Swap { first, second } => self.swap_panes(tab_id, &first, &second),
            WorkspacePaneEvent::Resize { split_id, sizes } => {
                self.resize_split(tab_id, &split_id, sizes)
            }
        }?;
        self.mirror_selection_into_failed_split_candidate();
        Ok(effect)
    }

    pub fn pending_resource_operation(&self) -> Option<&WorkspaceResourceOperation> {
        self.pending_resource
            .as_ref()
            .map(|pending| &pending.operation)
    }

    pub fn pending_create_pane_candidate(
        &self,
        operation_id: &str,
    ) -> Option<&WorkspaceSessionSnapshot> {
        let pending = self.pending_resource.as_ref()?;
        if pending.operation.operation_id() != operation_id
            || !matches!(
                &pending.operation,
                WorkspaceResourceOperation::CreatePane { .. }
            )
        {
            return None;
        }
        Some(&pending.candidate)
    }

    pub fn complete_resource_operation(
        &mut self,
        operation_id: &str,
        result: Result<(), WorkspaceRestoreFailure>,
    ) -> AppResult<WorkspaceControllerEffect> {
        let pending = self
            .pending_resource
            .as_ref()
            .ok_or_else(|| AppError::not_found("There is no pending workspace resource operation"))?;
        if pending.operation.operation_id() != operation_id {
            return Err(AppError::conflict("The workspace resource receipt expired"));
        }
        match result {
            Ok(()) => {
                let completed_tab_id = match &pending.operation {
                    WorkspaceResourceOperation::CloseTab { tab_id, .. } => Some(tab_id.clone()),
                    WorkspaceResourceOperation::CreatePane { .. }
                    | WorkspaceResourceOperation::ClosePane { .. } => None,
                };
                if let Some(batch) = &self.close_batch
                    && let Some(expected_tab_id) = batch.intent.tab_ids().get(batch.next_index)
                    && completed_tab_id.as_ref() != Some(expected_tab_id)
                {
                    return Err(AppError::conflict("The close receipt does not match the current bulk-close target"));
                }
                let pending = self
                    .pending_resource
                    .take()
                    .ok_or_else(|| AppError::conflict("The workspace resource operation state changed"))?;
                let mut candidate = pending.candidate;
                if matches!(
                    &pending.operation,
                    WorkspaceResourceOperation::ClosePane { .. }
                        | WorkspaceResourceOperation::CloseTab { .. }
                ) {
                    let (active_tab_id, focused_pane_id, selected_machine_id) =
                        reconciled_close_candidate_selection(&self.snapshot, &candidate);
                    candidate.active_tab_id = active_tab_id;
                    candidate.focused_pane_id = focused_pane_id;
                    candidate.selected_machine_id = selected_machine_id;
                }
                self.snapshot = candidate;
                self.sync_restore_status_after_change(&pending.operation);
                if completed_tab_id.is_some()
                    && let Some(batch) = self.close_batch.as_mut()
                {
                    batch.next_index += 1;
                }
                self.mark_changed();
                Ok(WorkspaceControllerEffect::Changed {
                    generation: self.generation,
                })
            }
            Err(failure) => {
                if let Some(pending) = self.pending_resource.as_mut() {
                    pending.failed = Some(failure);
                }
                Ok(WorkspaceControllerEffect::Unchanged)
            }
        }
    }

    pub fn fail_pending_create_pane(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        failure: WorkspaceRestoreFailure,
    ) {
        let Some(operation_id) = self.pending_resource.as_ref().and_then(|pending| {
            let WorkspaceResourceOperation::CreatePane {
                operation_id,
                tab_id: pending_tab,
                pane,
                ..
            } = &pending.operation
            else {
                return None;
            };
            (pending_tab == tab_id && pane.id == *pane_id).then(|| operation_id.clone())
        }) else {
            return;
        };
        let _ = self.complete_resource_operation(&operation_id, Err(failure));
    }

    pub fn replace_failed_create_pane_with_close(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        operation_id: &str,
    ) -> Option<WorkspaceResourceOperation> {
        let matches = self.pending_resource.as_ref().is_some_and(|pending| {
            pending.failed.is_some()
                && matches!(
                    &pending.operation,
                    WorkspaceResourceOperation::CreatePane {
                        operation_id: pending_id,
                        tab_id: pending_tab,
                        pane,
                        ..
                    } if pending_id == operation_id
                        && pending_tab == tab_id
                        && pane.id == *pane_id
                )
        });
        if !matches {
            return None;
        }
        let operation = WorkspaceResourceOperation::ClosePane {
            operation_id: uuid::Uuid::new_v4().to_string(),
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        };
        self.pending_resource = Some(PendingResourceChange {
            operation: operation.clone(),
            candidate: self.snapshot.clone(),
            failed: None,
        });
        Some(operation)
    }

    pub fn discard_pending_resource_operation_if(&mut self, operation_id: &str) {
        if !self
            .pending_resource
            .as_ref()
            .is_some_and(|pending| pending.operation.operation_id() == operation_id)
        {
            return;
        }
        self.discard_pending_resource_operation();
    }

    pub fn retry_pending_resource_operation(&self) -> Option<WorkspaceResourceOperation> {
        self.pending_resource
            .as_ref()
            .filter(|pending| pending.failed.is_some())
            .map(|pending| pending.operation.clone())
    }

    pub fn mark_resource_operation_retrying(&mut self, operation_id: &str) -> bool {
        let Some(pending) = self.pending_resource.as_mut() else {
            return false;
        };
        if pending.operation.operation_id() != operation_id {
            return false;
        }
        pending.failed.take().is_some()
    }

    pub fn discard_pending_resource_operation(&mut self) -> bool {
        let discarded = self.pending_resource.take().is_some();
        if discarded {
            self.close_batch = None;
        }
        discarded
    }

    pub fn retry_pending_close_batch(
        &self,
        intent: &WorkspaceCloseBatchIntent,
    ) -> Option<WorkspaceResourceOperation> {
        let batch = self.close_batch.as_ref()?;
        if !same_close_batch_intent(&batch.intent, intent)
            || batch.intent.tab_ids().get(batch.next_index..) != Some(intent.tab_ids())
        {
            return None;
        }
        self.retry_pending_resource_operation()
    }

    pub fn pending_close_batch_remaining_count(&self) -> Option<usize> {
        self.close_batch.as_ref().map(|batch| {
            batch
                .intent
                .tab_ids()
                .len()
                .saturating_sub(batch.next_index)
        })
    }

    pub fn advance_close_batch(&mut self) -> AppResult<Option<WorkspaceResourceOperation>> {
        if self.pending_resource.is_some() {
            return Ok(None);
        }
        let Some(batch) = self.close_batch.as_ref() else {
            return Ok(None);
        };
        let Some(tab_id) = batch.intent.tab_ids().get(batch.next_index).cloned() else {
            self.close_batch = None;
            return Ok(None);
        };
        match self.begin_close_tab(&tab_id)? {
            WorkspaceControllerEffect::ResourceOperation(operation) => Ok(Some(operation)),
            _ => Err(AppError::conflict("The next bulk-close item has no resource operation")),
        }
    }

    pub fn begin_save(&mut self) -> AppResult<Option<WorkspaceSaveRequest>> {
        let snapshot = self.snapshot.clone();
        self.begin_save_projected(snapshot)
    }

    pub fn begin_save_projected(
        &mut self,
        mut projected_snapshot: WorkspaceSessionSnapshot,
    ) -> AppResult<Option<WorkspaceSaveRequest>> {
        // The size is written with its tab. One left by a closed or a temporary tab would make the
        // saved file look different from what was to be saved.
        let tabs = &projected_snapshot.terminal_tabs;
        projected_snapshot
            .text_zoom
            .retain(|id, _| tabs.iter().any(|tab| tab.id() == id));
        if self.transfer_pending {
            return Ok(None);
        }
        if self.memory_only {
            projected_snapshot
                .validate()
                .map_err(|_| AppError::invalid("The in-memory workspace snapshot failed validation"))?;
            return Ok(None);
        }
        if self.pending_resource.is_some() || self.in_flight_save.is_some() {
            return Ok(None);
        }
        if !matches!(
            &self.save_state,
            WorkspacePersistenceState::Clean
                | WorkspacePersistenceState::Dirty
                | WorkspacePersistenceState::Failed
        ) {
            return Ok(None);
        }
        projected_snapshot
            .validate()
            .map_err(|_| AppError::invalid("The persistent workspace projection failed validation"))?;
        if projected_snapshot == self.base_snapshot {
            self.clean_working_snapshot = self.snapshot.clone();
            self.save_state = WorkspacePersistenceState::Clean;
            return Ok(None);
        }

        let mut candidate_document = self.base_document.clone();
        candidate_document.update_known_fields(&projected_snapshot)?;
        let request = WorkspaceSaveRequest {
            request_id: uuid::Uuid::new_v4().to_string(),
            generation: self.generation,
            base_document: self.base_document.clone(),
            expected_revision: self.base_revision.clone(),
            base_snapshot: self.base_snapshot.clone(),
            source_snapshot: self.snapshot.clone(),
            desired_snapshot: projected_snapshot,
            candidate_document,
        };
        self.save_state = WorkspacePersistenceState::Saving {
            request_id: request.request_id.clone(),
            generation: request.generation,
        };
        self.in_flight_save = Some(request.clone());
        Ok(Some(request))
    }

    pub fn finish_save(
        &mut self,
        request_id: &str,
        outcome: WorkspaceSessionSaveOutcome,
    ) -> AppResult<()> {
        let request = self
            .in_flight_save
            .as_ref()
            .filter(|request| request.request_id == request_id)
            .cloned()
            .ok_or_else(|| AppError::conflict("The workspace save receipt expired"))?;
        self.in_flight_save = None;
        match outcome {
            WorkspaceSessionSaveOutcome::Saved { revision, document } => {
                if document.workspace_snapshot().ok().as_ref() != Some(&request.desired_snapshot) {
                    self.save_state = WorkspacePersistenceState::OutcomeUnknown {
                        request: Box::new(request),
                    };
                    return Err(AppError::outcome_unknown(
                        "The workspace save receipt does not match the commit; check the file on disk first",
                    ));
                }
                self.base_document = document;
                self.base_revision = WorkspaceSessionExpectedRevision::Revision(revision);
                self.base_snapshot = request.desired_snapshot;
                self.clean_working_snapshot = request.source_snapshot;
                self.refresh_save_state();
            }
            WorkspaceSessionSaveOutcome::Conflict { latest } => {
                self.save_state = WorkspacePersistenceState::Conflict {
                    latest: Box::new(latest),
                };
            }
            WorkspaceSessionSaveOutcome::OutcomeUnknown => {
                self.save_state = WorkspacePersistenceState::OutcomeUnknown {
                    request: Box::new(request),
                };
            }
        }
        Ok(())
    }

    pub fn finish_save_failure(&mut self, request_id: &str) -> AppResult<()> {
        let active = self
            .in_flight_save
            .as_ref()
            .is_some_and(|request| request.request_id == request_id);
        if !active {
            return Err(AppError::conflict("The workspace save receipt expired"));
        }
        self.in_flight_save = None;
        self.save_state = WorkspacePersistenceState::Failed;
        Ok(())
    }

    pub fn resolve_unknown_readback(&mut self, latest: WorkspaceSessionLoad) -> AppResult<()> {
        let WorkspacePersistenceState::OutcomeUnknown { request } = &self.save_state else {
            return Err(AppError::conflict("There is no workspace commit result to confirm"));
        };
        let request = request.as_ref().clone();
        match &latest {
            WorkspaceSessionLoad::Loaded { document, revision } => {
                let latest_snapshot = document.workspace_snapshot()?;
                if latest_snapshot == request.desired_snapshot {
                    self.adopt_baseline(
                        document.clone(),
                        WorkspaceSessionExpectedRevision::Revision(revision.clone()),
                        latest_snapshot.clone(),
                    );
                    self.clean_working_snapshot = request.source_snapshot.clone();
                    self.refresh_save_state();
                    return Ok(());
                }
                if latest_snapshot == request.base_snapshot {
                    self.adopt_baseline(
                        document.clone(),
                        WorkspaceSessionExpectedRevision::Revision(revision.clone()),
                        latest_snapshot.clone(),
                    );
                    self.clean_working_snapshot = latest_snapshot;
                    self.save_state = WorkspacePersistenceState::ReadbackConfirmedUncommitted {
                        latest: Box::new(latest),
                    };
                    return Ok(());
                }
            }
            WorkspaceSessionLoad::Missing
                if request.expected_revision == WorkspaceSessionExpectedRevision::Missing =>
            {
                self.save_state = WorkspacePersistenceState::ReadbackConfirmedUncommitted {
                    latest: Box::new(latest),
                };
                return Ok(());
            }
            _ => {}
        }
        self.save_state = WorkspacePersistenceState::Conflict {
            latest: Box::new(latest),
        };
        Ok(())
    }

    pub(crate) fn refresh_conflicting_readback(
        &mut self,
        latest: WorkspaceSessionLoad,
    ) -> AppResult<()> {
        if !matches!(&self.save_state, WorkspacePersistenceState::Conflict { .. }) {
            return Err(AppError::conflict("There is no workspace conflict to check"));
        }
        if let WorkspaceSessionLoad::Loaded { document, .. } = &latest {
            document.workspace_snapshot()?;
        }
        self.save_state = WorkspacePersistenceState::Conflict {
            latest: Box::new(latest),
        };
        Ok(())
    }

    pub fn confirm_overwrite_latest(&mut self) -> AppResult<()> {
        let latest = match &self.save_state {
            WorkspacePersistenceState::Conflict { latest }
            | WorkspacePersistenceState::ReadbackConfirmedUncommitted { latest } => {
                latest.as_ref().clone()
            }
            _ => return Err(AppError::conflict("There is no workspace conflict to overwrite")),
        };
        let (document, revision) = match latest {
            WorkspaceSessionLoad::Loaded { document, revision } => (
                document,
                WorkspaceSessionExpectedRevision::Revision(revision),
            ),
            WorkspaceSessionLoad::Missing => (
                WorkspaceSessionDocument::empty_v3(),
                WorkspaceSessionExpectedRevision::Missing,
            ),
            _ => return Err(AppError::conflict("The latest workspace cannot be overwritten safely; reload it first")),
        };
        let latest_snapshot = document.workspace_snapshot()?;
        self.adopt_baseline(document, revision, latest_snapshot.clone());
        self.clean_working_snapshot = latest_snapshot;
        self.refresh_save_state();
        Ok(())
    }

    pub fn reload_latest(&mut self) -> AppResult<()> {
        let latest = match &self.save_state {
            WorkspacePersistenceState::Conflict { latest }
            | WorkspacePersistenceState::ReadbackConfirmedUncommitted { latest } => {
                latest.as_ref().clone()
            }
            _ => return Err(AppError::conflict("There is no workspace conflict to reload")),
        };
        let (document, revision) = match latest {
            WorkspaceSessionLoad::Loaded { document, revision } => (
                document,
                WorkspaceSessionExpectedRevision::Revision(revision),
            ),
            WorkspaceSessionLoad::Missing => (
                WorkspaceSessionDocument::empty_v3(),
                WorkspaceSessionExpectedRevision::Missing,
            ),
            _ => return Err(AppError::conflict("The latest workspace has no restorable v3 snapshot")),
        };
        let snapshot = document.workspace_snapshot()?;
        self.adopt_baseline(document, revision, snapshot.clone());
        self.snapshot = snapshot.clone();
        self.clean_working_snapshot = snapshot.clone();
        self.restore_status = initial_restore_status(&snapshot);
        self.pending_resource = None;
        self.generation = self.generation.wrapping_add(1);
        self.save_state = WorkspacePersistenceState::Clean;
        Ok(())
    }

    pub fn retry_after_readback(&mut self) -> AppResult<()> {
        if !matches!(
            &self.save_state,
            WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. }
        ) {
            return Err(AppError::conflict("The unknown commit has not been read back and confirmed yet"));
        }
        self.refresh_save_state();
        Ok(())
    }

    fn adopt_baseline(
        &mut self,
        document: WorkspaceSessionDocument,
        revision: WorkspaceSessionExpectedRevision,
        snapshot: WorkspaceSessionSnapshot,
    ) {
        self.base_document = document;
        self.base_revision = revision;
        self.base_snapshot = snapshot;
    }

    fn activate_tab(&mut self, tab_id: &TabId) -> AppResult<WorkspaceControllerEffect> {
        let tab = self
            .snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)
            .cloned()
            .ok_or_else(|| AppError::not_found("The workspace tab does not exist"))?;
        let old = (
            self.snapshot.active_tab_id.clone(),
            self.snapshot.focused_pane_id.clone(),
            self.snapshot.selected_machine_id.clone(),
        );
        self.select_tab(&tab);
        self.changed_if_selection_differs(old)
    }

    fn activate_pane(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
    ) -> AppResult<WorkspaceControllerEffect> {
        let tab = self.terminal_tab(tab_id)?.clone();
        let layout = tab
            .terminal_layout()
            .ok_or_else(|| AppError::invalid("A non-terminal tab has no pane to focus"))?;
        if !layout.contains_pane(pane_id) {
            return Err(AppError::not_found("The terminal pane does not belong to the current tab"));
        }
        let pane = self.pane(pane_id)?.clone();
        let old = (
            self.snapshot.active_tab_id.clone(),
            self.snapshot.focused_pane_id.clone(),
            self.snapshot.selected_machine_id.clone(),
        );
        self.snapshot.active_tab_id = Some(tab_id.clone());
        self.snapshot.focused_pane_id = Some(pane_id.clone());
        self.snapshot.selected_machine_id = Some(pane.machine_id);
        self.changed_if_selection_differs(old)
    }

    pub fn begin_split(
        &mut self,
        tab_id: &TabId,
        source_pane_id: &PaneId,
        direction: SplitDirection,
        before: bool,
        current_cwd: Option<&str>,
    ) -> AppResult<WorkspaceControllerEffect> {
        self.ensure_no_pending_resource()?;
        let tab = self.terminal_tab(tab_id)?.clone();
        let layout = tab
            .terminal_layout()
            .ok_or_else(|| AppError::invalid("A non-terminal tab cannot be split"))?;
        let mut source = self.pane(source_pane_id)?.clone();
        if !layout.contains_pane(source_pane_id) {
            return Err(AppError::not_found("The terminal pane does not belong to the current tab"));
        }
        if !matches!(
            source.target.as_ref(),
            Some(
                WorkspaceTargetRef::Local { .. }
                    | WorkspaceTargetRef::Ssh { .. }
                    | WorkspaceTargetRef::Telnet { .. }
                    | WorkspaceTargetRef::Serial { .. }
                    | WorkspaceTargetRef::DockerContainer { .. }
            )
        ) {
            return Err(AppError::unsupported("The current pane target cannot be used to create a split"));
        }
        if matches!(
            source.target.as_ref(),
            Some(WorkspaceTargetRef::Local { .. } | WorkspaceTargetRef::Ssh { .. })
        ) && let Some(directory) = current_cwd.filter(|directory| !directory.is_empty())
        {
            source.current_cwd = Some(directory.to_owned());
        }
        self.begin_split_with_pane(tab_id, source_pane_id, source, direction, before, None)
    }

    pub fn begin_split_for_target(
        &mut self,
        tab_id: &TabId,
        source_pane_id: &PaneId,
        target: WorkspaceTargetRef,
        title: String,
        direction: SplitDirection,
        before: bool,
    ) -> AppResult<WorkspaceControllerEffect> {
        self.ensure_no_pending_resource()?;
        let tab = self.terminal_tab(tab_id)?.clone();
        let layout = tab
            .terminal_layout()
            .ok_or_else(|| AppError::invalid("A non-terminal tab cannot be split"))?;
        if !layout.contains_pane(source_pane_id) {
            return Err(AppError::not_found("The terminal pane does not belong to the current tab"));
        }
        let source = self.pane(source_pane_id)?.clone();
        let pane = Self::pane_for_explicit_split_target(source, target, title)?;
        self.begin_split_with_pane(tab_id, source_pane_id, pane, direction, before, None)
    }

    pub fn append_split_for_target(
        &mut self,
        tab_id: &TabId,
        source_pane_id: &PaneId,
        insertion: WorkspaceSplitInsertion,
    ) -> AppResult<WorkspaceControllerEffect> {
        self.ensure_no_pending_resource()?;
        let WorkspaceSplitInsertion {
            neighbor_pane_id,
            target,
            title,
            direction,
            before,
        } = insertion;
        let tab = self.terminal_tab(tab_id)?.clone();
        let layout = tab
            .terminal_layout()
            .ok_or_else(|| AppError::invalid("A non-terminal tab cannot be split"))?;
        if !layout.contains_pane(source_pane_id) {
            return Err(AppError::not_found("The terminal pane does not belong to the current tab"));
        }
        if !layout.contains_pane(&neighbor_pane_id) {
            return Err(AppError::not_found("The split position is no longer in the current tab"));
        }
        let source = self.pane(source_pane_id)?.clone();
        let pane = Self::pane_for_explicit_split_target(source, target, title)?;
        self.begin_split_with_pane(
            tab_id,
            source_pane_id,
            pane,
            direction,
            before,
            Some(&neighbor_pane_id),
        )
    }

    fn begin_split_with_pane(
        &mut self,
        tab_id: &TabId,
        source_pane_id: &PaneId,
        mut new_pane: WorkspaceSessionPane,
        direction: SplitDirection,
        before: bool,
        insert_neighbor: Option<&PaneId>,
    ) -> AppResult<WorkspaceControllerEffect> {
        let tab = self.terminal_tab(tab_id)?.clone();
        let layout = tab
            .terminal_layout()
            .ok_or_else(|| AppError::invalid("A non-terminal tab cannot be split"))?;
        if !layout.contains_pane(source_pane_id) {
            return Err(AppError::not_found("The terminal pane does not belong to the current tab"));
        }
        if let Some(neighbor) = insert_neighbor
            && !layout.contains_pane(neighbor)
        {
            return Err(AppError::not_found("The split position is no longer in the current tab"));
        }
        let new_pane_id = PaneId::new();
        let next_layout = match insert_neighbor {
            Some(neighbor) => {
                match self.workspace_service().add_sibling_pane(
                    layout,
                    neighbor,
                    new_pane_id.clone(),
                    direction,
                    before,
                )? {
                    Some(next) => next,
                    None => self.workspace_service().split_pane(
                        layout,
                        neighbor,
                        new_pane_id.clone(),
                        direction,
                        format!("split-{}", uuid::Uuid::new_v4()),
                        before,
                    )?,
                }
            }
            None => self.workspace_service().split_pane(
                layout,
                source_pane_id,
                new_pane_id.clone(),
                direction,
                format!("split-{}", uuid::Uuid::new_v4()),
                before,
            )?,
        };
        let mut candidate = self.snapshot.clone();
        let Some(WorkspaceSessionTab::Terminal { layout, .. }) = candidate
            .terminal_tabs
            .iter_mut()
            .find(|tab| tab.id() == tab_id)
        else {
            return Err(AppError::not_found("The terminal tab does not exist"));
        };
        *layout = next_layout;
        new_pane.id = new_pane_id.clone();
        new_pane.status = WorkspaceMachineStatus::Offline;
        new_pane.latency_ms = None;
        new_pane.tmux_binding = None;
        new_pane.output_history = None;
        candidate.terminal_panes.push(new_pane.clone());
        candidate.active_tab_id = Some(tab_id.clone());
        candidate.focused_pane_id = Some(new_pane_id);
        candidate.selected_machine_id = Some(new_pane.machine_id.clone());
        let operation = WorkspaceResourceOperation::CreatePane {
            operation_id: uuid::Uuid::new_v4().to_string(),
            tab_id: tab_id.clone(),
            source_pane_id: source_pane_id.clone(),
            pane: Box::new(new_pane),
        };
        self.pending_resource = Some(PendingResourceChange {
            operation: operation.clone(),
            candidate,
            failed: None,
        });
        Ok(WorkspaceControllerEffect::ResourceOperation(operation))
    }

    fn pane_for_explicit_split_target(
        mut pane: WorkspaceSessionPane,
        target: WorkspaceTargetRef,
        title: String,
    ) -> AppResult<WorkspaceSessionPane> {
        let (machine_id, mode, remote_host_id, profile_id, local_machine_scope) = match &target {
            WorkspaceTargetRef::Local {
                profile_id: Some(profile_id),
            } if !profile_id.trim().is_empty() => (
                "machine-local".to_owned(),
                WorkspacePaneMode::Local,
                None,
                Some(profile_id.clone()),
                Some(WorkspaceLocalMachineScope::Sidebar),
            ),
            WorkspaceTargetRef::Ssh { host_id } => (
                host_id.as_str().to_owned(),
                WorkspacePaneMode::Ssh,
                Some(host_id.clone()),
                None,
                None,
            ),
            WorkspaceTargetRef::Telnet { host_id } => (
                host_id.as_str().to_owned(),
                WorkspacePaneMode::Telnet,
                Some(host_id.clone()),
                None,
                None,
            ),
            WorkspaceTargetRef::Serial { host_id } => (
                host_id.as_str().to_owned(),
                WorkspacePaneMode::Serial,
                Some(host_id.clone()),
                None,
                None,
            ),
            _ => {
                return Err(AppError::unsupported(
                    "A split target must be a local profile, SSH, Telnet or serial host",
                ));
            }
        };
        pane.title = if title.trim().is_empty() {
            "Terminal".to_owned()
        } else {
            title
        };
        pane.machine_id = machine_id;
        pane.mode = mode;
        pane.target = Some(target);
        pane.remote_host_id = remote_host_id;
        pane.container_id = None;
        pane.profile_id = profile_id;
        pane.shell = None;
        pane.args = None;
        pane.cwd = None;
        pane.current_cwd = None;
        pane.env = None;
        pane.remote_command = None;
        pane.tmux_binding = None;
        pane.prompt.clear();
        pane.status = WorkspaceMachineStatus::Offline;
        pane.latency_ms = None;
        pane.local_machine_scope = local_machine_scope;
        pane.output_history = None;
        Ok(pane)
    }

    fn begin_close_tab(&mut self, tab_id: &TabId) -> AppResult<WorkspaceControllerEffect> {
        let index = self
            .snapshot
            .terminal_tabs
            .iter()
            .position(|tab| tab.id() == tab_id)
            .ok_or_else(|| AppError::not_found("The workspace tab does not exist"))?;
        let tab = self.snapshot.terminal_tabs[index].clone();
        let pane_ids = tab
            .terminal_layout()
            .map(TerminalLayoutNode::pane_ids)
            .unwrap_or_default();
        let closed_group_id = tab.tab_group_id().cloned();
        let mut candidate = self.snapshot.clone();
        remove_tab_from_snapshot(&mut candidate, index);
        prune_empty_tab_group(&mut candidate, closed_group_id.as_ref());
        let operation = WorkspaceResourceOperation::CloseTab {
            operation_id: uuid::Uuid::new_v4().to_string(),
            tab_id: tab_id.clone(),
            tab: Box::new(tab),
            pane_ids,
        };
        self.pending_resource = Some(PendingResourceChange {
            operation: operation.clone(),
            candidate,
            failed: None,
        });
        Ok(WorkspaceControllerEffect::ResourceOperation(operation))
    }

    fn begin_close_pane(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
    ) -> AppResult<WorkspaceControllerEffect> {
        let tab = self.terminal_tab(tab_id)?.clone();
        let layout = tab
            .terminal_layout()
            .ok_or_else(|| AppError::invalid("A non-terminal tab has no pane"))?;
        if !layout.contains_pane(pane_id) {
            return Err(AppError::not_found("The terminal pane does not belong to the current tab"));
        }
        let candidate_layout = self.workspace_service().close_pane(layout, pane_id)?;
        let Some(candidate_layout) = candidate_layout else {
            return self.begin_close_tab(tab_id);
        };
        let mut candidate = self.snapshot.clone();
        let Some(WorkspaceSessionTab::Terminal { layout, .. }) = candidate
            .terminal_tabs
            .iter_mut()
            .find(|tab| tab.id() == tab_id)
        else {
            return Err(AppError::not_found("The terminal tab does not exist"));
        };
        *layout = candidate_layout;
        candidate.terminal_panes.retain(|pane| &pane.id != pane_id);
        if candidate.focused_pane_id.as_ref() == Some(pane_id) {
            candidate.focused_pane_id = layout.pane_ids().first().cloned();
            candidate.active_tab_id = Some(tab_id.clone());
            if let Some(focused) = candidate.focused_pane_id.as_ref()
                && let Some(pane) = candidate
                    .terminal_panes
                    .iter()
                    .find(|pane| &pane.id == focused)
            {
                candidate.selected_machine_id = Some(pane.machine_id.clone());
            }
        }
        let operation = WorkspaceResourceOperation::ClosePane {
            operation_id: uuid::Uuid::new_v4().to_string(),
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        };
        self.pending_resource = Some(PendingResourceChange {
            operation: operation.clone(),
            candidate,
            failed: None,
        });
        Ok(WorkspaceControllerEffect::ResourceOperation(operation))
    }

    fn reorder_tab(
        &mut self,
        tab_id: &TabId,
        target_index: usize,
    ) -> AppResult<WorkspaceControllerEffect> {
        let ordered_indices = ordered_tab_indices(&self.snapshot);
        let Some(current_index) = ordered_indices
            .iter()
            .position(|index| self.snapshot.terminal_tabs[*index].id() == tab_id)
        else {
            return Err(AppError::not_found("The workspace tab does not exist"));
        };
        let mut candidate = self.snapshot.clone();
        let mut ordered_tabs = ordered_indices
            .into_iter()
            .map(|index| candidate.terminal_tabs[index].clone())
            .collect::<Vec<_>>();
        let tab = ordered_tabs.remove(current_index);
        let destination = target_index.min(ordered_tabs.len());
        if current_index == destination {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        ordered_tabs.insert(destination, tab);
        candidate.terminal_tabs = ordered_tabs;
        self.commit_local_change(candidate)
    }

    fn move_tab_within_group(
        &mut self,
        tab_id: &TabId,
        raw_group_id: &str,
        direction: GroupTabMoveDirection,
    ) -> AppResult<WorkspaceControllerEffect> {
        let group_id = WorkspaceTabGroupId::parse(raw_group_id)?;
        if !self.snapshot.tab_groups.contains_key(&group_id) {
            return Err(AppError::not_found("The workspace tab group does not exist"));
        }
        let ordered_indices = ordered_tab_indices(&self.snapshot);
        let Some(source_index) = ordered_indices
            .iter()
            .copied()
            .find(|index| self.snapshot.terminal_tabs[*index].id() == tab_id)
        else {
            return Err(AppError::not_found("The workspace tab does not exist"));
        };
        if self.snapshot.terminal_tabs[source_index].tab_group_id() != Some(&group_id) {
            return Err(AppError::conflict("The tab no longer belongs to the original group; reopen the menu"));
        }

        let group_indices = ordered_indices
            .into_iter()
            .filter(|index| self.snapshot.terminal_tabs[*index].tab_group_id() == Some(&group_id))
            .collect::<Vec<_>>();
        let Some(position) = group_indices
            .iter()
            .position(|index| *index == source_index)
        else {
            return Err(AppError::not_found("The tab in the group no longer exists"));
        };
        let target_position = match direction {
            GroupTabMoveDirection::Earlier => position.checked_sub(1),
            GroupTabMoveDirection::Later => group_indices.get(position + 1).map(|_| position + 1),
        };
        let Some(target_position) = target_position else {
            return Ok(WorkspaceControllerEffect::Unchanged);
        };
        let target_index = group_indices[target_position];
        let mut candidate = self.snapshot.clone();
        candidate.terminal_tabs.swap(source_index, target_index);
        self.commit_local_change(candidate)
    }

    fn drop_tab_on_tab(
        &mut self,
        tab_id: &TabId,
        target_tab_id: &TabId,
        placement: TabDropPlacement,
    ) -> AppResult<WorkspaceControllerEffect> {
        if tab_id == target_tab_id {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }

        let ordered_indices = ordered_tab_indices(&self.snapshot);
        let Some(source_index) = ordered_indices
            .iter()
            .position(|index| self.snapshot.terminal_tabs[*index].id() == tab_id)
        else {
            return Err(AppError::not_found("The dragged workspace tab does not exist"));
        };
        let Some(target_index) = ordered_indices
            .iter()
            .position(|index| self.snapshot.terminal_tabs[*index].id() == target_tab_id)
        else {
            return Err(AppError::not_found("The target tab does not exist"));
        };

        let source_group_id = self.snapshot.terminal_tabs[ordered_indices[source_index]]
            .tab_group_id()
            .cloned();
        let target_group_id = self.snapshot.terminal_tabs[ordered_indices[target_index]]
            .tab_group_id()
            .cloned();
        if target_group_id
            .as_ref()
            .is_some_and(|group_id| !self.snapshot.tab_groups.contains_key(group_id))
        {
            return Err(AppError::not_found("The target tab group does not exist"));
        }

        let mut candidate = self.snapshot.clone();
        let mut ordered_tabs = ordered_indices
            .into_iter()
            .map(|index| candidate.terminal_tabs[index].clone())
            .collect::<Vec<_>>();
        let mut source_tab = ordered_tabs.remove(source_index);
        let Some(current_target_index) = ordered_tabs
            .iter()
            .position(|tab| tab.id() == target_tab_id)
        else {
            return Err(AppError::not_found("The target tab is no longer valid"));
        };

        set_tab_group(&mut source_tab, target_group_id.clone());
        let destination = match placement {
            TabDropPlacement::Before => current_target_index,
            TabDropPlacement::After => current_target_index + 1,
        };
        ordered_tabs.insert(destination, source_tab);
        candidate.terminal_tabs = ordered_tabs;

        if Some(&source_group_id) != Some(&target_group_id) {
            prune_empty_tab_group(&mut candidate, source_group_id.as_ref());
        }

        self.commit_local_change(candidate)
    }

    fn move_tab_to_ungrouped_end(
        &mut self,
        tab_id: &TabId,
    ) -> AppResult<WorkspaceControllerEffect> {
        let ordered_indices = ordered_tab_indices(&self.snapshot);
        let Some(source_position) = ordered_indices
            .iter()
            .position(|index| self.snapshot.terminal_tabs[*index].id() == tab_id)
        else {
            return Err(AppError::not_found("The tab dragged to the end does not exist"));
        };
        let source_index = ordered_indices[source_position];
        let source_group_id = self.snapshot.terminal_tabs[source_index]
            .tab_group_id()
            .cloned();
        if source_group_id.is_none() && source_position + 1 == ordered_indices.len() {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }

        let mut candidate = self.snapshot.clone();
        let mut ordered_tabs = ordered_indices
            .into_iter()
            .map(|index| candidate.terminal_tabs[index].clone())
            .collect::<Vec<_>>();
        let mut source_tab = ordered_tabs.remove(source_position);
        set_tab_group(&mut source_tab, None);
        ordered_tabs.push(source_tab);
        candidate.terminal_tabs = ordered_tabs;
        prune_empty_tab_group(&mut candidate, source_group_id.as_ref());

        self.commit_local_change(candidate)
    }

    fn move_tab_to_group(
        &mut self,
        tab_id: &TabId,
        raw_group_id: Option<&str>,
    ) -> AppResult<WorkspaceControllerEffect> {
        let group_id = raw_group_id.map(WorkspaceTabGroupId::parse).transpose()?;
        if group_id
            .as_ref()
            .is_some_and(|group_id| !self.snapshot.tab_groups.contains_key(group_id))
        {
            return Err(AppError::not_found("The workspace tab group does not exist"));
        }
        let ordered_indices = ordered_tab_indices(&self.snapshot);
        let Some(source_position) = ordered_indices
            .iter()
            .position(|index| self.snapshot.terminal_tabs[*index].id() == tab_id)
        else {
            return Err(AppError::not_found("The workspace tab does not exist"));
        };
        let source_index = ordered_indices[source_position];
        let previous_group_id = self.snapshot.terminal_tabs[source_index]
            .tab_group_id()
            .cloned();
        if previous_group_id == group_id {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        let mut candidate = self.snapshot.clone();
        let mut ordered_tabs = ordered_indices
            .into_iter()
            .map(|index| candidate.terminal_tabs[index].clone())
            .collect::<Vec<_>>();
        let mut source_tab = ordered_tabs.remove(source_position);
        set_tab_group(&mut source_tab, group_id.clone());
        let insert_at = if let Some(target_group_id) = &group_id {
            ordered_tabs
                .iter()
                .rposition(|tab| tab.tab_group_id() == Some(target_group_id))
                .map(|last_member| last_member + 1)
                .unwrap_or(source_position.min(ordered_tabs.len()))
        } else {
            source_position.min(ordered_tabs.len())
        };
        ordered_tabs.insert(insert_at, source_tab);
        candidate.terminal_tabs = ordered_tabs;
        normalize_contiguous_tab_order(&mut candidate);
        prune_empty_tab_group(&mut candidate, previous_group_id.as_ref());
        self.commit_local_change(candidate)
    }

    fn create_tab_group_for_tab(
        &mut self,
        tab_id: &TabId,
        raw_title: &str,
    ) -> AppResult<WorkspaceControllerEffect> {
        let title = validate_workspace_title(raw_title)?;
        let Some(source_index) = self
            .snapshot
            .terminal_tabs
            .iter()
            .position(|tab| tab.id() == tab_id)
        else {
            return Err(AppError::not_found("The tab used to create the group no longer exists"));
        };
        ensure_unique_group_title(&self.snapshot, &title, None)?;
        let group_id = loop {
            let candidate = format!("group-{}", uuid::Uuid::new_v4());
            let parsed = WorkspaceTabGroupId::parse(&candidate)
                .map_err(|_| AppError::invalid("A workspace group ID could not be generated"))?;
            if !self.snapshot.tab_groups.contains_key(&parsed) {
                break parsed;
            }
        };
        let previous_group_id = self.snapshot.terminal_tabs[source_index]
            .tab_group_id()
            .cloned();
        let auto_color = next_auto_tab_group_color(&self.snapshot.tab_groups);
        let mut candidate = self.snapshot.clone();
        candidate.tab_groups.insert(
            group_id.clone(),
            WorkspaceTabGroup {
                title,
                color: Some(auto_color),
                collapsed: false,
            },
        );
        set_tab_group(&mut candidate.terminal_tabs[source_index], Some(group_id));
        normalize_contiguous_tab_order(&mut candidate);
        prune_empty_tab_group(&mut candidate, previous_group_id.as_ref());
        self.commit_local_change(candidate)
    }

    fn rename_tab(
        &mut self,
        tab_id: &TabId,
        raw_title: &str,
    ) -> AppResult<WorkspaceControllerEffect> {
        let title = validate_workspace_title(raw_title)?;
        let Some(tab) = self
            .snapshot
            .terminal_tabs
            .iter_mut()
            .find(|tab| tab.id() == tab_id)
        else {
            return Err(AppError::not_found("The workspace tab does not exist"));
        };
        if tab.title() == title {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        set_tab_title(tab, title);
        self.mark_changed();
        Ok(WorkspaceControllerEffect::Changed {
            generation: self.generation,
        })
    }

    fn rename_tab_group(
        &mut self,
        raw_group_id: &str,
        raw_title: &str,
    ) -> AppResult<WorkspaceControllerEffect> {
        let group_id = WorkspaceTabGroupId::parse(raw_group_id)?;
        let title = validate_workspace_title(raw_title)?;
        ensure_unique_group_title(&self.snapshot, &title, Some(&group_id))?;
        let group = self
            .snapshot
            .tab_groups
            .get_mut(&group_id)
            .ok_or_else(|| AppError::not_found("The workspace tab group does not exist"))?;
        if group.title == title {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        group.title = title;
        self.mark_changed();
        Ok(WorkspaceControllerEffect::Changed {
            generation: self.generation,
        })
    }

    fn set_tab_group_color(
        &mut self,
        raw_group_id: &str,
        color: Option<WorkspaceTabGroupColor>,
    ) -> AppResult<WorkspaceControllerEffect> {
        let group_id = WorkspaceTabGroupId::parse(raw_group_id)?;
        let normalized_color = match color {
            Some(WorkspaceTabGroupColor::Custom(raw)) => Some(
                WorkspaceTabGroupColor::parse_custom_hex(&raw)
                    .ok_or_else(|| AppError::invalid("Invalid custom group color; use #RRGGBB"))?,
            ),
            other => other,
        };
        let group = self
            .snapshot
            .tab_groups
            .get_mut(&group_id)
            .ok_or_else(|| AppError::not_found("The workspace tab group does not exist"))?;
        if group.color == normalized_color {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        group.color = normalized_color;
        self.mark_changed();
        Ok(WorkspaceControllerEffect::Changed {
            generation: self.generation,
        })
    }

    fn set_tab_group_collapsed(
        &mut self,
        raw_group_id: &str,
        collapsed: bool,
    ) -> AppResult<WorkspaceControllerEffect> {
        let group_id = WorkspaceTabGroupId::parse(raw_group_id)?;
        let group = self
            .snapshot
            .tab_groups
            .get_mut(&group_id)
            .ok_or_else(|| AppError::not_found("The workspace tab group does not exist"))?;
        if group.collapsed == collapsed {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        group.collapsed = collapsed;
        self.mark_changed();
        Ok(WorkspaceControllerEffect::Changed {
            generation: self.generation,
        })
    }

    fn move_tab_group(
        &mut self,
        raw_group_id: &str,
        raw_before_group_id: Option<&str>,
    ) -> AppResult<WorkspaceControllerEffect> {
        let group_id = WorkspaceTabGroupId::parse(raw_group_id)?;
        let mut blocks = ordered_tab_blocks(&self.snapshot);
        let Some(source_block_index) = blocks.iter().position(
            |block| matches!(block, TabBarBlock::Group { group_id: id, .. } if id == &group_id),
        ) else {
            return Err(AppError::not_found("The workspace tab group does not exist"));
        };
        let before_group_id = raw_before_group_id
            .map(WorkspaceTabGroupId::parse)
            .transpose()?;
        if before_group_id.as_ref() == Some(&group_id) {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        if let Some(before) = &before_group_id
            && !self.snapshot.tab_groups.contains_key(before)
        {
            return Err(AppError::not_found("The target tab group does not exist"));
        }

        let original_order = flatten_tab_blocks(&blocks);
        let source_block = blocks.remove(source_block_index);
        let destination = match &before_group_id {
            Some(before) => blocks
                .iter()
                .position(|block| {
                    matches!(block, TabBarBlock::Group { group_id: id, .. } if id == before)
                })
                .ok_or_else(|| AppError::conflict("An empty tab group has no position that can be saved"))?,
            None => blocks
                .iter()
                .rposition(|block| matches!(block, TabBarBlock::Group { .. }))
                .map(|last| last + 1)
                .unwrap_or(source_block_index),
        };
        blocks.insert(destination, source_block);
        let next_order = flatten_tab_blocks(&blocks);
        if next_order == original_order {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        let mut candidate = self.snapshot.clone();
        candidate.terminal_tabs = next_order
            .into_iter()
            .map(|index| candidate.terminal_tabs[index].clone())
            .collect();
        self.commit_local_change(candidate)
    }

    fn move_tab_group_step(
        &mut self,
        raw_group_id: &str,
        direction: GroupTabMoveDirection,
    ) -> AppResult<WorkspaceControllerEffect> {
        let group_id = WorkspaceTabGroupId::parse(raw_group_id)?;
        let mut blocks = ordered_tab_blocks(&self.snapshot);
        let Some(source_block_index) = blocks.iter().position(
            |block| matches!(block, TabBarBlock::Group { group_id: id, .. } if id == &group_id),
        ) else {
            return Err(AppError::not_found("The workspace tab group does not exist"));
        };
        let target_block_index = match direction {
            GroupTabMoveDirection::Earlier => source_block_index.checked_sub(1),
            GroupTabMoveDirection::Later => {
                (source_block_index + 1 < blocks.len()).then_some(source_block_index + 1)
            }
        };
        let Some(target_block_index) = target_block_index else {
            return Ok(WorkspaceControllerEffect::Unchanged);
        };
        blocks.swap(source_block_index, target_block_index);
        let next_order = flatten_tab_blocks(&blocks);
        let mut candidate = self.snapshot.clone();
        candidate.terminal_tabs = next_order
            .into_iter()
            .map(|index| candidate.terminal_tabs[index].clone())
            .collect();
        self.commit_local_change(candidate)
    }

    fn drop_group_on_tab(
        &mut self,
        raw_group_id: &str,
        target_tab_id: &TabId,
        placement: TabDropPlacement,
    ) -> AppResult<WorkspaceControllerEffect> {
        let group_id = WorkspaceTabGroupId::parse(raw_group_id)?;
        let mut blocks = ordered_tab_blocks(&self.snapshot);
        let Some(source_block_index) = blocks.iter().position(
            |block| matches!(block, TabBarBlock::Group { group_id: id, .. } if id == &group_id),
        ) else {
            return Err(AppError::not_found("The workspace tab group does not exist"));
        };
        let Some(target_tab_index) = self
            .snapshot
            .terminal_tabs
            .iter()
            .position(|tab| tab.id() == target_tab_id)
        else {
            return Err(AppError::not_found("The target tab does not exist"));
        };
        if self.snapshot.terminal_tabs[target_tab_index].tab_group_id() == Some(&group_id) {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }

        let original_order = flatten_tab_blocks(&blocks);
        let source_block = blocks.remove(source_block_index);
        let Some(target_block_index) = blocks.iter().position(|block| match block {
            TabBarBlock::Ungrouped(index) => *index == target_tab_index,
            TabBarBlock::Group { indices, .. } => indices.contains(&target_tab_index),
        }) else {
            return Err(AppError::not_found("The target tab does not exist"));
        };
        let destination = match placement {
            TabDropPlacement::Before => target_block_index,
            TabDropPlacement::After => target_block_index + 1,
        };
        blocks.insert(destination, source_block);
        let next_order = flatten_tab_blocks(&blocks);
        if next_order == original_order {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        let mut candidate = self.snapshot.clone();
        candidate.terminal_tabs = next_order
            .into_iter()
            .map(|index| candidate.terminal_tabs[index].clone())
            .collect();
        self.commit_local_change(candidate)
    }

    fn ungroup_tabs(&mut self, raw_group_id: &str) -> AppResult<WorkspaceControllerEffect> {
        let group_id = WorkspaceTabGroupId::parse(raw_group_id)?;
        if !self.snapshot.tab_groups.contains_key(&group_id) {
            return Err(AppError::not_found("The workspace tab group does not exist"));
        }
        for tab in &mut self.snapshot.terminal_tabs {
            if tab.tab_group_id() == Some(&group_id) {
                set_tab_group(tab, None);
            }
        }
        self.snapshot.tab_groups.remove(&group_id);
        self.mark_changed();
        Ok(WorkspaceControllerEffect::Changed {
            generation: self.generation,
        })
    }

    fn begin_close_batch(
        &mut self,
        intent: WorkspaceCloseBatchIntent,
    ) -> AppResult<WorkspaceControllerEffect> {
        let targets = intent.tab_ids();
        if targets
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            != targets.len()
        {
            return Err(AppError::invalid("The bulk close contains duplicate tabs"));
        }
        validate_close_batch_intent(&self.snapshot, &intent)?;
        if targets.is_empty() {
            if let WorkspaceCloseBatchIntent::Group { group_id, .. } = intent {
                let parsed = WorkspaceTabGroupId::parse(&group_id)?;
                self.snapshot
                    .tab_groups
                    .remove(&parsed)
                    .ok_or_else(|| AppError::not_found("The workspace tab group does not exist"))?;
                self.mark_changed();
                return Ok(WorkspaceControllerEffect::Changed {
                    generation: self.generation,
                });
            }
            return Ok(WorkspaceControllerEffect::Unchanged);
        }

        let first_tab_id = targets[0].clone();
        self.close_batch = Some(PendingTabCloseBatch {
            intent,
            next_index: 0,
        });
        match self.begin_close_tab(&first_tab_id) {
            Ok(effect) => Ok(effect),
            Err(error) => {
                self.close_batch = None;
                Err(error)
            }
        }
    }

    fn resize_split(
        &mut self,
        tab_id: &TabId,
        split_id: &str,
        sizes: dustterm_domain::workspace::SplitLayoutSizes,
    ) -> AppResult<WorkspaceControllerEffect> {
        let layout = self
            .terminal_tab(tab_id)?
            .terminal_layout()
            .ok_or_else(|| AppError::invalid("A non-terminal tab has no split"))?;
        let candidate_layout = self
            .workspace_service()
            .resize_split(layout, split_id, sizes)?;
        let mut candidate = self.snapshot.clone();
        let Some(WorkspaceSessionTab::Terminal { layout, .. }) = candidate
            .terminal_tabs
            .iter_mut()
            .find(|tab| tab.id() == tab_id)
        else {
            return Err(AppError::not_found("The terminal tab does not exist"));
        };
        *layout = candidate_layout;
        self.commit_local_change(candidate)
    }

    fn swap_panes(
        &mut self,
        tab_id: &TabId,
        first: &PaneId,
        second: &PaneId,
    ) -> AppResult<WorkspaceControllerEffect> {
        let layout = self
            .terminal_tab(tab_id)?
            .terminal_layout()
            .ok_or_else(|| AppError::invalid("A non-terminal tab has no pane"))?;
        let candidate_layout = self.workspace_service().swap_panes(layout, first, second)?;
        let mut candidate = self.snapshot.clone();
        let Some(WorkspaceSessionTab::Terminal { layout, .. }) = candidate
            .terminal_tabs
            .iter_mut()
            .find(|tab| tab.id() == tab_id)
        else {
            return Err(AppError::not_found("The terminal tab does not exist"));
        };
        *layout = candidate_layout;
        self.commit_local_change(candidate)
    }

    fn select_tab(&mut self, tab: &WorkspaceSessionTab) {
        self.snapshot.active_tab_id = Some(tab.id().clone());
        match tab {
            WorkspaceSessionTab::Terminal {
                layout, machine_id, ..
            } => {
                let focus = self
                    .snapshot
                    .focused_pane_id
                    .as_ref()
                    .filter(|focused| layout.contains_pane(focused))
                    .cloned()
                    .or_else(|| layout.pane_ids().first().cloned());
                self.snapshot.focused_pane_id = focus;
                self.snapshot.selected_machine_id = self
                    .snapshot
                    .focused_pane_id
                    .as_ref()
                    .and_then(|focused| {
                        self.snapshot
                            .terminal_panes
                            .iter()
                            .find(|pane| &pane.id == focused)
                    })
                    .map(|pane| pane.machine_id.clone())
                    .or_else(|| Some(machine_id.clone()));
            }
            WorkspaceSessionTab::SftpTransfer { machine_id, .. }
            | WorkspaceSessionTab::FileWorkspace { machine_id, .. }
            | WorkspaceSessionTab::WorkspaceFile { machine_id, .. } => {
                self.snapshot.focused_pane_id = None;
                self.snapshot.selected_machine_id = Some(machine_id.clone());
            }
            WorkspaceSessionTab::Extension { .. } | WorkspaceSessionTab::Unsupported { .. } => {
                self.snapshot.focused_pane_id = None;
                self.snapshot.selected_machine_id = None;
            }
        }
    }

    fn commit_local_change(
        &mut self,
        candidate: WorkspaceSessionSnapshot,
    ) -> AppResult<WorkspaceControllerEffect> {
        candidate
            .validate()
            .map_err(|_| AppError::invalid("The workspace change failed snapshot validation"))?;
        if candidate == self.snapshot {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        self.snapshot = candidate;
        self.mark_changed();
        Ok(WorkspaceControllerEffect::Changed {
            generation: self.generation,
        })
    }

    fn changed_if_selection_differs(
        &mut self,
        old: (Option<TabId>, Option<PaneId>, Option<String>),
    ) -> AppResult<WorkspaceControllerEffect> {
        if old
            == (
                self.snapshot.active_tab_id.clone(),
                self.snapshot.focused_pane_id.clone(),
                self.snapshot.selected_machine_id.clone(),
            )
        {
            return Ok(WorkspaceControllerEffect::Unchanged);
        }
        self.mark_changed();
        Ok(WorkspaceControllerEffect::Changed {
            generation: self.generation,
        })
    }

    fn mark_changed(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.memory_only {
            self.clean_working_snapshot = self.snapshot.clone();
            self.save_state = WorkspacePersistenceState::Clean;
            return;
        }
        self.save_state = if self.in_flight_save.is_some()
            || matches!(
                &self.save_state,
                WorkspacePersistenceState::Conflict { .. }
                    | WorkspacePersistenceState::OutcomeUnknown { .. }
                    | WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. }
            ) {
            self.save_state.clone()
        } else if self.snapshot == self.clean_working_snapshot {
            WorkspacePersistenceState::Clean
        } else {
            WorkspacePersistenceState::Dirty
        };
    }

    fn refresh_save_state(&mut self) {
        if self.snapshot == self.clean_working_snapshot {
            self.save_state = WorkspacePersistenceState::Clean;
        } else {
            self.save_state = WorkspacePersistenceState::Dirty;
        }
    }

    fn ensure_selection_allowed_during_failed_resource(
        &self,
        selection_event: bool,
    ) -> AppResult<()> {
        if selection_event && self.failed_resource_operation_pending() {
            if matches!(
                &self.save_state,
                WorkspacePersistenceState::Conflict { .. }
                    | WorkspacePersistenceState::OutcomeUnknown { .. }
                    | WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. }
            ) {
                return Err(AppError::conflict("Resolve the workspace save conflict or read back the result first"));
            }
            return Ok(());
        }
        self.ensure_no_pending_resource()
    }

    fn failed_resource_operation_pending(&self) -> bool {
        self.pending_resource
            .as_ref()
            .is_some_and(|pending| pending.failed.is_some())
    }

    fn failed_create_pane_pending(&self) -> bool {
        self.pending_resource.as_ref().is_some_and(|pending| {
            pending.failed.is_some()
                && matches!(
                    &pending.operation,
                    WorkspaceResourceOperation::CreatePane { .. }
                )
        })
    }

    fn mirror_selection_into_failed_split_candidate(&mut self) {
        if !self.failed_create_pane_pending() {
            return;
        }
        let Some(pending) = self.pending_resource.as_mut() else {
            return;
        };
        pending.candidate.active_tab_id = self.snapshot.active_tab_id.clone();
        pending.candidate.focused_pane_id = self.snapshot.focused_pane_id.clone();
        pending.candidate.selected_machine_id = self.snapshot.selected_machine_id.clone();
    }

    pub(crate) fn ensure_no_pending_resource(&self) -> AppResult<()> {
        if self.transfer_pending {
            return Err(AppError::conflict("Wait for the window move to finish"));
        }
        if self.pending_resource.is_some() {
            return Err(AppError::conflict("Finish or cancel the current workspace resource operation first"));
        }
        if matches!(
            &self.save_state,
            WorkspacePersistenceState::Conflict { .. }
                | WorkspacePersistenceState::OutcomeUnknown { .. }
                | WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. }
        ) {
            return Err(AppError::conflict("Resolve the workspace save conflict or read back the result first"));
        }
        Ok(())
    }

    fn pane(&self, pane_id: &PaneId) -> AppResult<&WorkspaceSessionPane> {
        self.snapshot
            .terminal_panes
            .iter()
            .find(|pane| &pane.id == pane_id)
            .ok_or_else(|| AppError::not_found("The workspace pane does not exist"))
    }

    fn terminal_tab(&self, tab_id: &TabId) -> AppResult<&WorkspaceSessionTab> {
        self.snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)
            .ok_or_else(|| AppError::not_found("The workspace tab does not exist"))
    }

    fn workspace_service(&self) -> dustterm_application::workspace::WorkspaceService {
        dustterm_application::workspace::WorkspaceService::new()
    }

    fn sync_restore_status_after_change(&mut self, completed: &WorkspaceResourceOperation) {
        self.reconcile_restore_status_after_runtime_sync();
        if let WorkspaceResourceOperation::CreatePane { pane, .. } = completed {
            self.restore_status.insert(
                WorkspaceRestoreItemId::Pane(pane.id.clone()),
                WorkspaceRestoreStatus::Ready,
            );
        }
    }

    fn reconcile_restore_status_after_runtime_sync(&mut self) {
        let previous = std::mem::take(&mut self.restore_status);
        self.restore_status = initial_restore_status(&self.snapshot);
        for (item_id, status) in &mut self.restore_status {
            if let Some(previous_status) = previous.get(item_id) {
                *status = *previous_status;
            } else if *status
                != WorkspaceRestoreStatus::Failed(WorkspaceRestoreFailure::UnsupportedTab)
            {
                *status = WorkspaceRestoreStatus::Ready;
            }
        }
    }
}

fn initial_restore_status(
    snapshot: &WorkspaceSessionSnapshot,
) -> BTreeMap<WorkspaceRestoreItemId, WorkspaceRestoreStatus> {
    let mut status = BTreeMap::new();
    for tab in &snapshot.terminal_tabs {
        match tab {
            WorkspaceSessionTab::Terminal { layout, .. } => {
                for pane_id in layout.pane_ids() {
                    let state = snapshot
                        .terminal_panes
                        .iter()
                        .find(|pane| pane.id == pane_id)
                        .map_or(
                            WorkspaceRestoreStatus::Failed(WorkspaceRestoreFailure::MissingTarget),
                            |pane| restore_status_for_target(pane.target.as_ref()),
                        );
                    status.insert(WorkspaceRestoreItemId::Pane(pane_id), state);
                }
            }
            WorkspaceSessionTab::FileWorkspace { id, target, .. }
            | WorkspaceSessionTab::WorkspaceFile { id, target, .. } => {
                status.insert(
                    WorkspaceRestoreItemId::Tab(id.clone()),
                    restore_status_for_target(Some(target)),
                );
            }
            WorkspaceSessionTab::Unsupported { id, .. } => {
                status.insert(
                    WorkspaceRestoreItemId::Tab(id.clone()),
                    WorkspaceRestoreStatus::Failed(WorkspaceRestoreFailure::UnsupportedTab),
                );
            }
            WorkspaceSessionTab::SftpTransfer { id, .. }
            | WorkspaceSessionTab::Extension { id, .. } => {
                status.insert(
                    WorkspaceRestoreItemId::Tab(id.clone()),
                    WorkspaceRestoreStatus::Pending,
                );
            }
        }
    }
    status
}

fn restore_status_for_target(target: Option<&WorkspaceTargetRef>) -> WorkspaceRestoreStatus {
    match target {
        Some(WorkspaceTargetRef::Unavailable { reason, .. }) => {
            WorkspaceRestoreStatus::Failed(WorkspaceRestoreFailure::UnavailableTarget(*reason))
        }
        Some(WorkspaceTargetRef::Local { .. })
        | Some(WorkspaceTargetRef::Ssh { .. })
        | Some(WorkspaceTargetRef::Telnet { .. })
        | Some(WorkspaceTargetRef::Serial { .. })
        | Some(WorkspaceTargetRef::DockerContainer { .. }) => WorkspaceRestoreStatus::Pending,
        None => WorkspaceRestoreStatus::Failed(WorkspaceRestoreFailure::MissingTarget),
    }
}

fn validate_new_runtime_targets(
    previous: &WorkspaceSessionSnapshot,
    next: &WorkspaceSessionSnapshot,
    transient_local_container: Option<TransientLocalContainerBinding<'_>>,
) -> AppResult<()> {
    for pane in &next.terminal_panes {
        if previous
            .terminal_panes
            .iter()
            .any(|existing| existing.id == pane.id)
        {
            continue;
        }
        if transient_local_container
            .is_some_and(|binding| transient_local_container_matches(next, pane, binding))
        {
            continue;
        }
        if matches!(
            restore_status_for_target(pane.target.as_ref()),
            WorkspaceRestoreStatus::Failed(_)
        ) {
            return Err(AppError::invalid("A new terminal pane needs an explicit, available target"));
        }
    }
    for tab in &next.terminal_tabs {
        if previous
            .terminal_tabs
            .iter()
            .any(|existing| existing.id() == tab.id())
        {
            continue;
        }
        if let WorkspaceSessionTab::WorkspaceFile {
            target: WorkspaceTargetRef::Unavailable { .. },
            ..
        }
        | WorkspaceSessionTab::FileWorkspace {
            target: WorkspaceTargetRef::Unavailable { .. },
            ..
        } = tab
        {
            return Err(AppError::invalid("A new file tab cannot use an unavailable target"));
        }
    }
    Ok(())
}

fn transient_local_container_matches(
    snapshot: &WorkspaceSessionSnapshot,
    pane: &WorkspaceSessionPane,
    binding: TransientLocalContainerBinding<'_>,
) -> bool {
    !binding.container_id.is_empty()
        && pane.id == *binding.pane_id
        && pane.mode == WorkspacePaneMode::Container
        && pane.target.is_none()
        && pane.remote_host_id.is_none()
        && pane.container_id.as_deref() == Some(binding.container_id)
        && snapshot.terminal_tabs.iter().any(|tab| {
            tab.id() == binding.tab_id
                && tab
                    .terminal_layout()
                    .is_some_and(|layout| layout.contains_pane(binding.pane_id))
        })
}

fn remove_tab_from_snapshot(snapshot: &mut WorkspaceSessionSnapshot, index: usize) {
    let tab = snapshot.terminal_tabs.remove(index);
    snapshot.text_zoom.remove(tab.id());
    if let Some(layout) = tab.terminal_layout() {
        let removed = layout
            .pane_ids()
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        snapshot
            .terminal_panes
            .retain(|pane| !removed.contains(&pane.id));
    }
    let was_active = snapshot.active_tab_id.as_ref() == Some(tab.id());
    if was_active {
        let next = snapshot
            .terminal_tabs
            .get(index.min(snapshot.terminal_tabs.len().saturating_sub(1)))
            .cloned();
        if let Some(next) = next {
            set_active_tab(snapshot, &next);
        } else {
            snapshot.active_tab_id = None;
            snapshot.focused_pane_id = None;
            snapshot.selected_machine_id = None;
        }
    } else if snapshot.focused_pane_id.as_ref().is_some_and(|focused| {
        !snapshot
            .terminal_panes
            .iter()
            .any(|pane| &pane.id == focused)
    }) {
        snapshot.focused_pane_id = None;
    }
}

fn reconciled_close_candidate_selection(
    current: &WorkspaceSessionSnapshot,
    candidate: &WorkspaceSessionSnapshot,
) -> (Option<TabId>, Option<PaneId>, Option<String>) {
    let retained_active_tab_id = current.active_tab_id.as_ref().filter(|tab_id| {
        candidate
            .terminal_tabs
            .iter()
            .any(|tab| tab.id() == *tab_id)
    });
    let active_tab_id = retained_active_tab_id
        .cloned()
        .or_else(|| candidate.active_tab_id.clone());
    let active_tab = active_tab_id.as_ref().and_then(|tab_id| {
        candidate
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)
    });
    let active_layout = active_tab.and_then(WorkspaceSessionTab::terminal_layout);

    let current_focus_is_retained = current.focused_pane_id.as_ref().is_some_and(|focused| {
        candidate
            .terminal_panes
            .iter()
            .any(|pane| &pane.id == focused)
            && active_layout.is_some_and(|layout| layout.contains_pane(focused))
    });
    let candidate_focus_is_retained = candidate
        .focused_pane_id
        .as_ref()
        .is_some_and(|focused| active_layout.is_some_and(|layout| layout.contains_pane(focused)));
    let focused_pane_id = if current_focus_is_retained {
        current.focused_pane_id.clone()
    } else if candidate_focus_is_retained {
        candidate.focused_pane_id.clone()
    } else {
        active_layout.and_then(|layout| layout.pane_ids().first().cloned())
    };

    let selected_machine_id = focused_pane_id
        .as_ref()
        .and_then(|focused| {
            candidate
                .terminal_panes
                .iter()
                .find(|pane| &pane.id == focused)
        })
        .map(|pane| pane.machine_id.clone())
        .or_else(|| active_tab.and_then(tab_selected_machine_id));
    (active_tab_id, focused_pane_id, selected_machine_id)
}

fn tab_selected_machine_id(tab: &WorkspaceSessionTab) -> Option<String> {
    match tab {
        WorkspaceSessionTab::Terminal { machine_id, .. }
        | WorkspaceSessionTab::SftpTransfer { machine_id, .. }
        | WorkspaceSessionTab::FileWorkspace { machine_id, .. }
        | WorkspaceSessionTab::WorkspaceFile { machine_id, .. } => Some(machine_id.clone()),
        WorkspaceSessionTab::Extension { .. } | WorkspaceSessionTab::Unsupported { .. } => None,
    }
}

fn set_active_tab(snapshot: &mut WorkspaceSessionSnapshot, tab: &WorkspaceSessionTab) {
    snapshot.active_tab_id = Some(tab.id().clone());
    match tab {
        WorkspaceSessionTab::Terminal {
            layout, machine_id, ..
        } => {
            snapshot.focused_pane_id = layout.pane_ids().first().cloned();
            snapshot.selected_machine_id = snapshot
                .focused_pane_id
                .as_ref()
                .and_then(|focused| {
                    snapshot
                        .terminal_panes
                        .iter()
                        .find(|pane| &pane.id == focused)
                })
                .map(|pane| pane.machine_id.clone())
                .or_else(|| Some(machine_id.clone()));
        }
        WorkspaceSessionTab::SftpTransfer { machine_id, .. }
        | WorkspaceSessionTab::FileWorkspace { machine_id, .. }
        | WorkspaceSessionTab::WorkspaceFile { machine_id, .. } => {
            snapshot.focused_pane_id = None;
            snapshot.selected_machine_id = Some(machine_id.clone());
        }
        WorkspaceSessionTab::Extension { .. } | WorkspaceSessionTab::Unsupported { .. } => {
            snapshot.focused_pane_id = None;
            snapshot.selected_machine_id = None;
        }
    }
}

fn set_tab_group(tab: &mut WorkspaceSessionTab, group_id: Option<WorkspaceTabGroupId>) {
    match tab {
        WorkspaceSessionTab::Terminal { tab_group_id, .. }
        | WorkspaceSessionTab::SftpTransfer { tab_group_id, .. }
        | WorkspaceSessionTab::FileWorkspace { tab_group_id, .. }
        | WorkspaceSessionTab::WorkspaceFile { tab_group_id, .. }
        | WorkspaceSessionTab::Extension { tab_group_id, .. }
        | WorkspaceSessionTab::Unsupported { tab_group_id, .. } => *tab_group_id = group_id,
    }
}

fn ordered_tab_group_ids(snapshot: &WorkspaceSessionSnapshot) -> Vec<WorkspaceTabGroupId> {
    let mut ordered = Vec::with_capacity(snapshot.tab_groups.len());
    let mut seen = BTreeSet::new();
    for tab in &snapshot.terminal_tabs {
        if let Some(group_id) = tab.tab_group_id()
            && seen.insert(group_id.clone())
        {
            ordered.push(group_id.clone());
        }
    }
    for group_id in snapshot.tab_groups.keys() {
        if seen.insert(group_id.clone()) {
            ordered.push(group_id.clone());
        }
    }
    ordered
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum TabBarBlock {
    Ungrouped(usize),
    Group {
        group_id: WorkspaceTabGroupId,
        indices: Vec<usize>,
    },
}

fn ordered_tab_indices(snapshot: &WorkspaceSessionSnapshot) -> Vec<usize> {
    let mut indices = Vec::with_capacity(snapshot.terminal_tabs.len());
    let mut emitted_groups = BTreeSet::new();
    for (index, tab) in snapshot.terminal_tabs.iter().enumerate() {
        match tab.tab_group_id() {
            None => indices.push(index),
            Some(group_id) => {
                if emitted_groups.insert(group_id.clone()) {
                    indices.extend(snapshot.terminal_tabs.iter().enumerate().filter_map(
                        |(candidate_index, candidate)| {
                            (candidate.tab_group_id() == Some(group_id)).then_some(candidate_index)
                        },
                    ));
                }
            }
        }
    }
    indices
}

fn ordered_tab_blocks(snapshot: &WorkspaceSessionSnapshot) -> Vec<TabBarBlock> {
    let mut blocks: Vec<TabBarBlock> = Vec::new();
    for index in ordered_tab_indices(snapshot) {
        match snapshot.terminal_tabs[index].tab_group_id() {
            None => blocks.push(TabBarBlock::Ungrouped(index)),
            Some(group_id) => {
                if let Some(TabBarBlock::Group {
                    group_id: last_id,
                    indices,
                }) = blocks.last_mut()
                    && last_id == group_id
                {
                    indices.push(index);
                } else {
                    blocks.push(TabBarBlock::Group {
                        group_id: group_id.clone(),
                        indices: vec![index],
                    });
                }
            }
        }
    }
    blocks
}

fn flatten_tab_blocks(blocks: &[TabBarBlock]) -> Vec<usize> {
    let mut indices = Vec::new();
    for block in blocks {
        match block {
            TabBarBlock::Ungrouped(index) => indices.push(*index),
            TabBarBlock::Group {
                indices: group_indices,
                ..
            } => indices.extend_from_slice(group_indices),
        }
    }
    indices
}

fn normalize_contiguous_tab_order(snapshot: &mut WorkspaceSessionSnapshot) {
    let ordered = ordered_tab_indices(snapshot);
    let already_ordered = ordered.iter().enumerate().all(|(pos, index)| pos == *index);
    if !already_ordered {
        snapshot.terminal_tabs = ordered
            .into_iter()
            .map(|index| snapshot.terminal_tabs[index].clone())
            .collect();
    }
}

fn prune_empty_tab_group(
    snapshot: &mut WorkspaceSessionSnapshot,
    group_id: Option<&WorkspaceTabGroupId>,
) {
    let Some(group_id) = group_id else {
        return;
    };
    if !snapshot
        .terminal_tabs
        .iter()
        .any(|tab| tab.tab_group_id() == Some(group_id))
    {
        snapshot.tab_groups.remove(group_id);
    }
}

fn next_auto_tab_group_color(
    groups: &BTreeMap<WorkspaceTabGroupId, WorkspaceTabGroup>,
) -> WorkspaceTabGroupColor {
    const AUTO_PALETTE: [WorkspaceTabGroupColor; 7] = [
        WorkspaceTabGroupColor::Blue,
        WorkspaceTabGroupColor::Mint,
        WorkspaceTabGroupColor::Purple,
        WorkspaceTabGroupColor::Amber,
        WorkspaceTabGroupColor::Pink,
        WorkspaceTabGroupColor::Teal,
        WorkspaceTabGroupColor::Orange,
    ];
    AUTO_PALETTE
        .iter()
        .min_by_key(|candidate| {
            groups
                .values()
                .filter(|group| group.color.as_ref() == Some(*candidate))
                .count()
        })
        .cloned()
        .unwrap_or(WorkspaceTabGroupColor::Blue)
}

fn validate_workspace_title(raw_title: &str) -> AppResult<String> {
    let title = raw_title.trim();
    if title.is_empty() {
        return Err(AppError::invalid("The workspace name cannot be empty"));
    }
    if title.chars().any(char::is_control) {
        return Err(AppError::invalid("The workspace name cannot contain control characters"));
    }
    Ok(title.to_owned())
}

fn ensure_unique_group_title(
    snapshot: &WorkspaceSessionSnapshot,
    title: &str,
    excluded_group_id: Option<&WorkspaceTabGroupId>,
) -> AppResult<()> {
    let normalized = title.trim().to_lowercase();
    if snapshot.tab_groups.iter().any(|(group_id, group)| {
        Some(group_id) != excluded_group_id && group.title.trim().to_lowercase() == normalized
    }) {
        return Err(AppError::conflict("A workspace group with this name already exists"));
    }
    Ok(())
}

fn set_tab_title(tab: &mut WorkspaceSessionTab, title: String) {
    match tab {
        WorkspaceSessionTab::Terminal { title: current, .. }
        | WorkspaceSessionTab::SftpTransfer { title: current, .. }
        | WorkspaceSessionTab::FileWorkspace { title: current, .. }
        | WorkspaceSessionTab::WorkspaceFile { title: current, .. }
        | WorkspaceSessionTab::Extension { title: current, .. }
        | WorkspaceSessionTab::Unsupported { title: current, .. } => *current = title,
    }
}

fn same_close_batch_intent(
    original: &WorkspaceCloseBatchIntent,
    retry: &WorkspaceCloseBatchIntent,
) -> bool {
    match (original, retry) {
        (
            WorkspaceCloseBatchIntent::Group {
                group_id: original_group,
                ..
            },
            WorkspaceCloseBatchIntent::Group {
                group_id: retry_group,
                ..
            },
        ) => original_group == retry_group,
        (
            WorkspaceCloseBatchIntent::ToRight {
                anchor_tab_id: original_anchor,
                ..
            },
            WorkspaceCloseBatchIntent::ToRight {
                anchor_tab_id: retry_anchor,
                ..
            },
        ) => original_anchor == retry_anchor,
        (
            WorkspaceCloseBatchIntent::Others {
                keep_tab_id: original_keep,
                ..
            },
            WorkspaceCloseBatchIntent::Others {
                keep_tab_id: retry_keep,
                ..
            },
        ) => original_keep == retry_keep,
        (
            WorkspaceCloseBatchIntent::GroupOthers {
                group_id: original_group,
                keep_tab_id: original_keep,
                ..
            },
            WorkspaceCloseBatchIntent::GroupOthers {
                group_id: retry_group,
                keep_tab_id: retry_keep,
                ..
            },
        ) => original_group == retry_group && original_keep == retry_keep,
        (
            WorkspaceCloseBatchIntent::OutsideGroup {
                group_id: original_group,
                keep_tab_ids: original_keep,
                ..
            },
            WorkspaceCloseBatchIntent::OutsideGroup {
                group_id: retry_group,
                keep_tab_ids: retry_keep,
                ..
            },
        ) => original_group == retry_group && original_keep == retry_keep,
        _ => false,
    }
}

fn validate_close_batch_intent(
    snapshot: &WorkspaceSessionSnapshot,
    intent: &WorkspaceCloseBatchIntent,
) -> AppResult<()> {
    let ordered_ids = ordered_tab_indices(snapshot)
        .into_iter()
        .filter_map(|index| {
            snapshot
                .terminal_tabs
                .get(index)
                .map(|tab| tab.id().clone())
        })
        .collect::<Vec<_>>();
    let expected = match intent {
        WorkspaceCloseBatchIntent::Group { group_id, .. } => {
            let group_id = WorkspaceTabGroupId::parse(group_id)?;
            if !snapshot.tab_groups.contains_key(&group_id) {
                return Err(AppError::not_found("The workspace tab group does not exist"));
            }
            ordered_ids
                .into_iter()
                .filter(|tab_id| {
                    snapshot
                        .terminal_tabs
                        .iter()
                        .find(|tab| tab.id() == tab_id)
                        .and_then(WorkspaceSessionTab::tab_group_id)
                        == Some(&group_id)
                })
                .collect::<Vec<_>>()
        }
        WorkspaceCloseBatchIntent::ToRight { anchor_tab_id, .. } => {
            let Some(anchor_index) = ordered_ids
                .iter()
                .position(|tab_id| tab_id == anchor_tab_id)
            else {
                return Err(AppError::not_found("The anchor tab for closing tabs to the right does not exist"));
            };
            ordered_ids.into_iter().skip(anchor_index + 1).collect()
        }
        WorkspaceCloseBatchIntent::Others { keep_tab_id, .. } => {
            if !ordered_ids.iter().any(|tab_id| tab_id == keep_tab_id) {
                return Err(AppError::not_found("The kept tab does not exist"));
            }
            ordered_ids
                .into_iter()
                .filter(|tab_id| tab_id != keep_tab_id)
                .collect()
        }
        WorkspaceCloseBatchIntent::GroupOthers {
            group_id,
            keep_tab_id,
            ..
        } => {
            let group_id = WorkspaceTabGroupId::parse(group_id)?;
            if !snapshot.tab_groups.contains_key(&group_id) {
                return Err(AppError::not_found("The workspace tab group does not exist"));
            }
            let group_members = ordered_ids
                .iter()
                .filter(|tab_id| {
                    snapshot
                        .terminal_tabs
                        .iter()
                        .find(|tab| tab.id() == *tab_id)
                        .and_then(WorkspaceSessionTab::tab_group_id)
                        == Some(&group_id)
                })
                .collect::<Vec<_>>();
            if !group_members.contains(&keep_tab_id) {
                return Err(AppError::not_found("The kept tab does not belong to this group"));
            }
            group_members
                .into_iter()
                .filter(|tab_id| *tab_id != keep_tab_id)
                .cloned()
                .collect()
        }
        WorkspaceCloseBatchIntent::OutsideGroup {
            group_id,
            keep_tab_ids,
            ..
        } => {
            let group_id = WorkspaceTabGroupId::parse(group_id)?;
            if !snapshot.tab_groups.contains_key(&group_id) {
                return Err(AppError::not_found("The workspace tab group does not exist"));
            }
            let actual_members = ordered_ids
                .iter()
                .filter(|tab_id| {
                    snapshot
                        .terminal_tabs
                        .iter()
                        .find(|tab| tab.id() == *tab_id)
                        .and_then(WorkspaceSessionTab::tab_group_id)
                        == Some(&group_id)
                })
                .cloned()
                .collect::<Vec<_>>();
            if actual_members.as_slice() != keep_tab_ids.as_slice() {
                return Err(AppError::conflict("The kept group members changed; select again"));
            }
            ordered_ids
                .into_iter()
                .filter(|tab_id| !actual_members.contains(tab_id))
                .collect()
        }
    };
    if expected != intent.tab_ids() {
        return Err(AppError::conflict("The bulk-close targets changed; select again"));
    }
    Ok(())
}
