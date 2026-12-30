//! Closes tabs only after their resources confirm it.

use gpui_kit::{
    AppContext as _, Context, FocusHandle, SharedString, Window, component::WindowExt as _,
};
use dustterm_application::platform::external_launch::ExternalTargetLease;
use dustterm_application::sessions::{
    DEFAULT_SESSION_CLOSE_BUDGET, SessionDeadline, UiSessionBinding,
};
use dustterm_application::transfers::{TransferOrigin, TransferService};
use dustterm_application::workspace::WorkspaceSessionTab;
use dustterm_domain::{
    files::FileEndpoint,
    identity::{PaneId, SessionId, TabId},
    sessions::{SessionOwner, SessionTarget, TerminalSize},
    workspace::TerminalLayoutNode,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq)]
struct TransferCloseTarget {
    origin: TransferOrigin,
    descriptor: TransferCloseDescriptor,
}

#[derive(Clone, Debug, PartialEq)]
enum TransferCloseDescriptor {
    Tab(WorkspaceSessionTab),
    Pane {
        tab: WorkspaceSessionTab,
        pane_id: PaneId,
    },
}

#[derive(Clone, Debug)]
enum PendingTransferCloseAction {
    WorkspaceEvent(WorkspaceTabEvent),
    ResourceOperation {
        operation: WorkspaceResourceOperation,
        close_focus: Option<Box<CloseSurvivorFocusIntent>>,
        close_tab_focus: Option<CloseTabFocusIntent>,
    },
}

#[derive(Clone, Debug)]
pub(super) struct PendingTransferCloseGuard {
    generation: u64,
    action: PendingTransferCloseAction,
    targets: Vec<TransferCloseTarget>,
}

impl PendingTransferCloseGuard {
    fn new(
        generation: u64,
        action: PendingTransferCloseAction,
        targets: Vec<TransferCloseTarget>,
    ) -> Self {
        Self {
            generation,
            action,
            targets,
        }
    }

    fn is_current(&self, generation: u64, current_tabs: &[WorkspaceSessionTab]) -> bool {
        self.generation == generation
            && self.targets.iter().all(|target| match &target.descriptor {
                TransferCloseDescriptor::Tab(expected) => {
                    current_tabs.iter().any(|current| current == expected)
                }
                TransferCloseDescriptor::Pane { tab, pane_id } => {
                    current_tabs.iter().any(|current| {
                        current == tab
                            && current
                                .terminal_layout()
                                .is_some_and(|layout| layout.contains_pane(pane_id))
                    })
                }
            })
    }
}

fn transfer_close_targets_for_tab(tab: &WorkspaceSessionTab) -> Vec<TransferCloseTarget> {
    match tab {
        WorkspaceSessionTab::Terminal { layout, .. } => layout
            .pane_ids()
            .into_iter()
            .map(|pane_id| TransferCloseTarget {
                origin: TransferOrigin::TerminalPane(pane_id.clone()),
                descriptor: TransferCloseDescriptor::Pane {
                    tab: tab.clone(),
                    pane_id,
                },
            })
            .collect(),
        WorkspaceSessionTab::SftpTransfer { .. } => vec![TransferCloseTarget {
            origin: TransferOrigin::SftpWorkspace(tab.id().clone()),
            descriptor: TransferCloseDescriptor::Tab(tab.clone()),
        }],
        WorkspaceSessionTab::FileWorkspace { id, state, .. } => {
            super::workspace_files::workspace_origins(id, state)
                .into_iter()
                .map(|origin| TransferCloseTarget {
                    origin,
                    descriptor: TransferCloseDescriptor::Tab(tab.clone()),
                })
                .collect()
        }
        WorkspaceSessionTab::WorkspaceFile { .. } => vec![TransferCloseTarget {
            origin: TransferOrigin::WorkspaceFile(tab.id().clone()),
            descriptor: TransferCloseDescriptor::Tab(tab.clone()),
        }],
        WorkspaceSessionTab::Extension { .. } | WorkspaceSessionTab::Unsupported { .. } => {
            Vec::new()
        }
    }
}

fn transfer_close_targets_for_event(
    event: &WorkspaceTabEvent,
    tabs: &[WorkspaceSessionTab],
    workbench_tab_id: &TabId,
) -> Vec<TransferCloseTarget> {
    let ids = match event {
        WorkspaceTabEvent::Close(tab_id) => std::slice::from_ref(tab_id),
        WorkspaceTabEvent::CloseBatch(intent) => intent.tab_ids(),
        _ => return Vec::new(),
    };
    ids.iter()
        .filter(|id| *id != workbench_tab_id)
        .filter_map(|id| tabs.iter().find(|tab| tab.id() == id))
        .flat_map(transfer_close_targets_for_tab)
        .collect()
}

fn transfer_close_targets_for_operation(
    operation: &WorkspaceResourceOperation,
    tabs: &[WorkspaceSessionTab],
) -> Vec<TransferCloseTarget> {
    match operation {
        WorkspaceResourceOperation::ClosePane {
            tab_id, pane_id, ..
        } => tabs
            .iter()
            .find(|tab| tab.id() == tab_id)
            .filter(|tab| {
                tab.terminal_layout()
                    .is_some_and(|layout| layout.contains_pane(pane_id))
            })
            .map(|tab| TransferCloseTarget {
                origin: TransferOrigin::TerminalPane(pane_id.clone()),
                descriptor: TransferCloseDescriptor::Pane {
                    tab: tab.clone(),
                    pane_id: pane_id.clone(),
                },
            })
            .into_iter()
            .collect(),
        WorkspaceResourceOperation::CloseTab { tab, .. } => {
            transfer_close_targets_for_tab(tab.as_ref())
        }
        WorkspaceResourceOperation::CreatePane { .. } => Vec::new(),
    }
}

async fn query_transfer_close_blockers(
    transfers: &TransferService,
    targets: &[TransferCloseTarget],
    cancellation: &CancellationToken,
) -> dustterm_application::AppResult<Vec<TransferCloseTarget>> {
    let mut blockers = Vec::new();
    for target in targets {
        if transfers
            .origin_has_close_blockers(&target.origin, cancellation.clone())
            .await?
        {
            blockers.push(target.clone());
        }
    }
    Ok(blockers)
}

fn should_start_transfer_close_guard(
    host_shutdown_requested: bool,
    transfer_service_available: bool,
    target_count: usize,
) -> bool {
    !host_shutdown_requested && transfer_service_available && target_count > 0
}

fn transfer_close_guard_decision(
    result: dustterm_application::AppResult<Vec<TransferCloseTarget>>,
) -> TransferCloseGuardDecision {
    match result {
        Ok(blockers) if blockers.is_empty() => TransferCloseGuardDecision::Allow,
        Ok(blockers) => TransferCloseGuardDecision::Blocked(blockers),
        Err(error) => TransferCloseGuardDecision::QueryFailed(error),
    }
}

#[derive(Debug)]
enum TransferCloseGuardDecision {
    Allow,
    Blocked(Vec<TransferCloseTarget>),
    QueryFailed(dustterm_application::AppError),
}

use dustterm_terminal::snapshot::RenderSnapshot;
use std::{collections::HashMap, future::Future, time::Duration};

use super::{
    CenterPanel, PendingPaneFocusIntent, RootView, keybinding_focus, keybindings,
    logical_input_modal_blocked,
    session_queue::QueueDropSummary,
    workspace_orphan_cleanup::OrphanCleanupCompletion,
    workspace_runtime::{OrphanCleanupInput, RuntimePanePhase, WorkspaceRuntime},
};
use crate::features::{
    workspace_controller::{
        WorkspaceController, WorkspaceControllerEffect, WorkspaceResourceOperation,
        WorkspaceRestoreFailure, WorkspaceRestoreItemId, WorkspaceRestoreStatus,
    },
    workspace_panes::SplitCandidatePreview,
    workspace_tabs::{
        WorkspaceCloseBatchIntent, WorkspaceTabCloseConfirmationFocusPhase,
        WorkspaceTabCloseConfirmationFocusTarget, WorkspaceTabEvent,
        partition_transient_tabs_close_batch, workspace_tab_event_targets,
    },
};

pub(super) fn workspace_tab_activation_accepted<E>(
    event: &WorkspaceTabEvent,
    result: Option<&Result<WorkspaceControllerEffect, E>>,
) -> bool {
    matches!(event, WorkspaceTabEvent::Activate(_))
        && matches!(
            result,
            Some(Ok(
                WorkspaceControllerEffect::Unchanged | WorkspaceControllerEffect::Changed { .. }
            ))
        )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum WorkspaceDeferredCloseIntent {
    Pane { tab_id: TabId, pane_id: PaneId },
    Tab { tab_id: TabId },
    Batch(WorkspaceCloseBatchIntent),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorkspaceDeferredCloseRequest {
    Stored,
    Duplicate,
    AlreadyPending,
}

impl WorkspaceDeferredCloseIntent {
    pub(super) fn targets_split(
        &self,
        split_tab_id: &TabId,
        source_pane_id: &PaneId,
        candidate_pane_id: &PaneId,
    ) -> bool {
        match self {
            Self::Pane { tab_id, pane_id } => {
                tab_id == split_tab_id
                    && (pane_id == source_pane_id || pane_id == candidate_pane_id)
            }
            Self::Tab { tab_id } => tab_id == split_tab_id,
            Self::Batch(intent) => intent.tab_ids().contains(split_tab_id),
        }
    }
}

pub(super) fn is_last_committed_workspace_pane(
    layout: Option<&TerminalLayoutNode>,
    pane_id: &PaneId,
) -> bool {
    layout.is_some_and(|layout| {
        let pane_ids = layout.pane_ids();
        pane_ids.len() == 1 && pane_ids.first() == Some(pane_id)
    })
}

pub(super) fn is_removed_uncommitted_workspace_pane(
    layout: Option<&TerminalLayoutNode>,
    runtime_has_pane: bool,
    pane_id: &PaneId,
) -> bool {
    !runtime_has_pane && !layout.is_some_and(|layout| layout.contains_pane(pane_id))
}

fn is_split_creation_status(status: &str) -> bool {
    crate::locale::is_text(
        status,
        &[
            "Creating split terminal…",
            "Cancelling split creation; close will continue after its cleanup receipt.",
        ],
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct WorkspaceResourceOperationEntry {
    operation_id: String,
    cancel_requested: bool,
    deferred_close: Option<WorkspaceDeferredCloseIntent>,
    split_measured_layout_generation: Option<u64>,
    close_focus: Option<CloseSurvivorFocusIntent>,
    close_tab_focus: Option<CloseTabFocusIntent>,
}

impl WorkspaceResourceOperationEntry {
    pub(super) fn new(operation_id: String) -> Self {
        Self {
            operation_id,
            cancel_requested: false,
            deferred_close: None,
            split_measured_layout_generation: None,
            close_focus: None,
            close_tab_focus: None,
        }
    }

    pub(super) fn new_deferred_close(
        operation_id: String,
        intent: WorkspaceDeferredCloseIntent,
        close_focus: Option<CloseSurvivorFocusIntent>,
        close_tab_focus: Option<CloseTabFocusIntent>,
    ) -> Self {
        Self {
            operation_id,
            cancel_requested: true,
            deferred_close: Some(intent),
            split_measured_layout_generation: None,
            close_focus,
            close_tab_focus,
        }
    }

    pub(super) fn operation_id(&self) -> &str {
        &self.operation_id
    }

    pub(super) fn split_measurement_started(&self) -> bool {
        self.split_measured_layout_generation.is_some()
    }

    pub(super) fn try_admit_split_measurement(
        &mut self,
        operation_id: &str,
        layout_generation: u64,
    ) -> bool {
        if self.operation_id != operation_id
            || self.cancel_requested
            || self.split_measured_layout_generation.is_some()
        {
            return false;
        }
        self.split_measured_layout_generation = Some(layout_generation);
        true
    }

    pub(super) fn reset_split_measurement_for_retry(&mut self, operation_id: &str) -> bool {
        if self.operation_id != operation_id
            || self.cancel_requested
            || self.deferred_close.is_some()
        {
            return false;
        }
        self.split_measured_layout_generation = None;
        true
    }

    pub(super) fn defer_close(
        &mut self,
        intent: WorkspaceDeferredCloseIntent,
    ) -> WorkspaceDeferredCloseRequest {
        match self.deferred_close.as_ref() {
            Some(existing) if existing == &intent => WorkspaceDeferredCloseRequest::Duplicate,
            Some(_) => WorkspaceDeferredCloseRequest::AlreadyPending,
            None => {
                self.cancel_requested = true;
                self.deferred_close = Some(intent);
                WorkspaceDeferredCloseRequest::Stored
            }
        }
    }

    fn defer_close_with_focus_tickets(
        &mut self,
        intent: WorkspaceDeferredCloseIntent,
        close_focus: Option<CloseSurvivorFocusIntent>,
        close_tab_focus: Option<CloseTabFocusIntent>,
    ) -> WorkspaceDeferredCloseRequest {
        let request = self.defer_close(intent);
        if request == WorkspaceDeferredCloseRequest::Stored {
            self.close_focus = close_focus;
            self.close_tab_focus = close_tab_focus;
        }
        request
    }

    fn retain_tab_close_after_failed_pane(
        &mut self,
        operation_id: &str,
        tab_id: &TabId,
        close_tab_focus: Option<CloseTabFocusIntent>,
    ) -> bool {
        if self.operation_id != operation_id {
            return false;
        }
        let intent = WorkspaceDeferredCloseIntent::Tab {
            tab_id: tab_id.clone(),
        };
        match self.deferred_close.as_ref() {
            Some(existing) if existing == &intent => {}
            Some(_) => return true,
            None => {
                self.cancel_requested = true;
                self.deferred_close = Some(intent);
            }
        }
        if self.close_tab_focus.is_none() {
            self.close_tab_focus = close_tab_focus;
        }
        true
    }

    fn retain_restore_close_focus(
        &mut self,
        operation_id: &str,
        close_focus: Option<CloseSurvivorFocusIntent>,
    ) -> bool {
        if self.operation_id != operation_id
            || self.cancel_requested
            || self.deferred_close.is_some()
            || self.close_focus.is_some()
            || close_focus.is_none()
        {
            return false;
        }
        self.close_focus = close_focus;
        true
    }

    fn retain_restore_close_tab_focus(
        &mut self,
        operation_id: &str,
        close_tab_focus: Option<CloseTabFocusIntent>,
    ) -> bool {
        if self.operation_id != operation_id
            || self.cancel_requested
            || self.deferred_close.is_some()
            || self.close_tab_focus.is_some()
            || close_tab_focus.is_none()
        {
            return false;
        }
        self.close_tab_focus = close_tab_focus;
        true
    }

    pub(super) fn cancel_requested(&self) -> bool {
        self.cancel_requested
    }

    fn take_deferred_close_after_cleanup_with_focus(
        &mut self,
        operation_id: &str,
        cleanup_confirmed: bool,
    ) -> Option<(
        WorkspaceDeferredCloseIntent,
        Option<CloseSurvivorFocusIntent>,
        Option<CloseTabFocusIntent>,
    )> {
        if self.operation_id != operation_id || !self.cancel_requested || !cleanup_confirmed {
            return None;
        }
        self.deferred_close
            .take()
            .map(|intent| (intent, self.close_focus.take(), self.close_tab_focus.take()))
    }
}

#[derive(Clone)]
enum WorkspaceCloseResource {
    Pane(PaneId),
    Orphan { generation: u64 },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RestoreCloseAction {
    WaitForAcknowledgement,
    CloseSession,
    RemoveEmptyPane,
    Reject,
}

fn restore_close_action(
    phase: RuntimePanePhase,
    has_session: bool,
    has_restore_admission: bool,
) -> RestoreCloseAction {
    match phase {
        RuntimePanePhase::RestorePending if !has_session && !has_restore_admission => {
            RestoreCloseAction::RemoveEmptyPane
        }
        RuntimePanePhase::RestorePending => RestoreCloseAction::WaitForAcknowledgement,
        RuntimePanePhase::Ready | RuntimePanePhase::CloseFailed if has_session => {
            RestoreCloseAction::CloseSession
        }
        RuntimePanePhase::RestoreFailed if !has_session => RestoreCloseAction::RemoveEmptyPane,
        RuntimePanePhase::Closing => RestoreCloseAction::Reject,
        _ if has_session => RestoreCloseAction::Reject,
        _ => RestoreCloseAction::RemoveEmptyPane,
    }
}

fn cancel_unadmitted_restore_for_close(
    runtime: &mut WorkspaceRuntime,
    controller: &mut WorkspaceController,
    pane_id: &PaneId,
) -> bool {
    let item_id = WorkspaceRestoreItemId::Pane(pane_id.clone());
    if !runtime.pane(pane_id).is_some_and(|pane| {
        pane.phase == RuntimePanePhase::RestorePending && pane.session_id.is_none()
    }) || controller.restore_status(&item_id) != Some(WorkspaceRestoreStatus::Pending)
    {
        return false;
    }
    if runtime.mark_restore_failed(pane_id).is_err() {
        return false;
    }
    controller
        .record_restore_result(item_id, Err(WorkspaceRestoreFailure::Cancelled))
        .is_ok()
}

#[derive(Clone)]
struct SessionCloseRequest {
    resource: WorkspaceCloseResource,
    session_id: SessionId,
    owner: CleanupOwnerSnapshot,
}

#[derive(Clone)]
struct CleanupOwnerSnapshot {
    tab_id: TabId,
    pane_id: PaneId,
    target: Option<SessionTarget>,
    size: TerminalSize,
    snapshot: Option<RenderSnapshot>,
    external_lease: Option<ExternalTargetLease>,
    transient: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CloseSurvivorFocusIntent {
    focus: PendingPaneFocusIntent,
    binding: UiSessionBinding,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CloseTabFocusIntent {
    tab_id: TabId,
    navigation_generation: u64,
    pane_focus_generation: u64,
    expected_focus: Option<FocusHandle>,
    closing_pane_focus: Option<FocusHandle>,
    closing_search_focus: Option<FocusHandle>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PendingCloseTabConfirmationFocus {
    request_id: u64,
    tab_id: TabId,
    focus: Option<CloseTabFocusIntent>,
    confirmed: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PendingCloseBatchConfirmationFocus {
    request_id: u64,
    intent: WorkspaceCloseBatchIntent,
    target_tab_id: Option<TabId>,
    focus: Option<CloseTabFocusIntent>,
    confirmed: bool,
}

impl PendingCloseBatchConfirmationFocus {
    pub(super) fn new(
        request_id: u64,
        intent: WorkspaceCloseBatchIntent,
        target_tab_id: Option<TabId>,
        focus: Option<CloseTabFocusIntent>,
    ) -> Self {
        let target_tab_id = target_tab_id.filter(|tab_id| intent.tab_ids().contains(tab_id));
        let focus = target_tab_id
            .as_ref()
            .and(focus)
            .filter(|focus| Some(&focus.tab_id) == target_tab_id.as_ref());
        Self {
            request_id,
            intent,
            target_tab_id,
            focus,
            confirmed: false,
        }
    }

    pub(super) fn confirm(&mut self, request_id: u64, intent: &WorkspaceCloseBatchIntent) -> bool {
        if self.request_id != request_id || self.intent != *intent {
            return false;
        }
        self.confirmed = true;
        true
    }

    pub(super) fn cancel(&self, request_id: u64, intent: &WorkspaceCloseBatchIntent) -> bool {
        self.request_id == request_id && self.intent == *intent
    }

    pub(super) fn take_confirmed(
        &mut self,
        request_id: u64,
        intent: &WorkspaceCloseBatchIntent,
    ) -> Option<(Option<TabId>, Option<CloseTabFocusIntent>)> {
        if !self.confirmed || self.request_id != request_id || self.intent != *intent {
            return None;
        }
        self.confirmed = false;
        Some((self.target_tab_id.take(), self.focus.take()))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PendingCloseBatchFocus {
    intent: WorkspaceCloseBatchIntent,
    target_tab_id: Option<TabId>,
    focus: Option<CloseTabFocusIntent>,
    target_closed: bool,
    consumed: bool,
}

impl PendingCloseBatchFocus {
    pub(super) fn new(
        intent: WorkspaceCloseBatchIntent,
        target_tab_id: Option<TabId>,
        focus: Option<CloseTabFocusIntent>,
    ) -> Self {
        let target_tab_id = target_tab_id.filter(|tab_id| intent.tab_ids().contains(tab_id));
        let focus = target_tab_id
            .as_ref()
            .and(focus)
            .filter(|focus| Some(&focus.tab_id) == target_tab_id.as_ref());
        Self {
            intent,
            target_tab_id,
            focus,
            target_closed: false,
            consumed: false,
        }
    }

    pub(super) fn note_tab_closed(&mut self, tab_id: &TabId) {
        if self.target_tab_id.as_ref() == Some(tab_id) {
            self.target_closed = true;
        }
    }

    pub(super) fn take_after_successful_batch(
        &mut self,
        intent: &WorkspaceCloseBatchIntent,
    ) -> Option<Option<CloseTabFocusIntent>> {
        if self.intent != *intent || self.consumed {
            return None;
        }
        self.consumed = true;
        Some(self.target_closed.then(|| self.focus.take()).flatten())
    }

    fn matches_intent(&self, intent: &WorkspaceCloseBatchIntent) -> bool {
        self.intent == *intent
    }
}

impl PendingCloseTabConfirmationFocus {
    pub(super) fn new(request_id: u64, tab_id: TabId, focus: Option<CloseTabFocusIntent>) -> Self {
        Self {
            request_id,
            tab_id,
            focus,
            confirmed: false,
        }
    }

    pub(super) fn confirm(&mut self, request_id: u64, tab_id: &TabId) -> bool {
        if self.request_id != request_id || self.tab_id != *tab_id {
            return false;
        }
        self.confirmed = true;
        true
    }

    pub(super) fn cancel(&self, request_id: u64, tab_id: &TabId) -> bool {
        self.request_id == request_id && self.tab_id == *tab_id
    }

    pub(super) fn take_confirmed(
        &mut self,
        request_id: u64,
        tab_id: &TabId,
    ) -> Option<Option<CloseTabFocusIntent>> {
        if !self.confirmed || self.request_id != request_id || self.tab_id != *tab_id {
            return None;
        }
        self.confirmed = false;
        Some(self.focus.take())
    }
}

fn take_restore_close_focus(
    owners: &mut HashMap<PaneId, WorkspaceResourceOperationEntry>,
    pane_id: &PaneId,
    operation_id: &str,
) -> Option<CloseSurvivorFocusIntent> {
    let owner = owners.get(pane_id)?;
    if owner.operation_id() != operation_id
        || owner.cancel_requested
        || owner.deferred_close.is_some()
        || owner.close_focus.is_none()
    {
        return None;
    }
    owners.remove(pane_id)?.close_focus
}

fn take_restore_close_tab_focus(
    owners: &mut HashMap<PaneId, WorkspaceResourceOperationEntry>,
    pane_id: &PaneId,
    operation_id: &str,
) -> Option<CloseTabFocusIntent> {
    let owner = owners.get(pane_id)?;
    if owner.operation_id() != operation_id
        || owner.cancel_requested
        || owner.deferred_close.is_some()
        || owner.close_tab_focus.is_none()
    {
        return None;
    }
    owners.remove(pane_id)?.close_tab_focus
}

fn close_survivor_pane(
    layout: &TerminalLayoutNode,
    closing: &PaneId,
    focused: &PaneId,
) -> Option<PaneId> {
    if !layout.contains_pane(closing) || !layout.contains_pane(focused) {
        return None;
    }
    if focused == closing {
        layout.pane_ids().into_iter().find(|pane| pane != closing)
    } else {
        Some(focused.clone())
    }
}

fn close_survivor_focus_is_current(
    expected_generation: u64,
    current_generation: u64,
    focus_allowed_and_unchanged: bool,
    expected_binding: &UiSessionBinding,
    current_binding: Option<&UiSessionBinding>,
    expected_restore_generation: Option<u64>,
    current_restore_generation: Option<u64>,
) -> bool {
    expected_generation == current_generation
        && focus_allowed_and_unchanged
        && current_binding == Some(expected_binding)
        && expected_restore_generation == current_restore_generation
}

fn close_tab_focus_is_current(
    intent: &CloseTabFocusIntent,
    closing_tab_id: &TabId,
    current_navigation_generation: u64,
    current_pane_focus_generation: u64,
    focus_still_owned: bool,
) -> bool {
    intent.tab_id == *closing_tab_id
        && intent.navigation_generation == current_navigation_generation
        && intent.pane_focus_generation == current_pane_focus_generation
        && focus_still_owned
}

fn close_tab_focus_owner_is_current<T: Eq>(
    current_focus: Option<&T>,
    expected_focus: Option<&T>,
    closing_pane_focus: Option<&T>,
    closing_search_focus: Option<&T>,
    root_focus: &T,
    focus_scope: keybindings::KeybindingFocusScope,
) -> bool {
    if focus_scope == keybindings::KeybindingFocusScope::Modal {
        return false;
    }

    if let Some(search_focus) = closing_search_focus {
        return match current_focus {
            None => true,
            Some(current) if current == search_focus => matches!(
                focus_scope,
                keybindings::KeybindingFocusScope::Editor
                    | keybindings::KeybindingFocusScope::Terminal
                    | keybindings::KeybindingFocusScope::Workspace
                    | keybindings::KeybindingFocusScope::App
            ),
            Some(current) if current == root_focus => matches!(
                focus_scope,
                keybindings::KeybindingFocusScope::App
                    | keybindings::KeybindingFocusScope::Workspace
                    | keybindings::KeybindingFocusScope::Terminal
            ),
            Some(current) if closing_pane_focus == Some(current) => matches!(
                focus_scope,
                keybindings::KeybindingFocusScope::Terminal
                    | keybindings::KeybindingFocusScope::Workspace
            ),
            Some(_) => false,
        };
    }

    current_focus.is_none_or(|current| {
        let is_original_pane_focus = closing_pane_focus == Some(current);
        let focus_scope_is_owned = matches!(
            focus_scope,
            keybindings::KeybindingFocusScope::Terminal
                | keybindings::KeybindingFocusScope::Workspace
        ) || (is_original_pane_focus
            && focus_scope == keybindings::KeybindingFocusScope::App);
        (expected_focus == Some(current) || is_original_pane_focus || root_focus == current)
            && focus_scope_is_owned
    })
}

async fn close_sessions_until<F, Fut>(
    requests: Vec<SessionCloseRequest>,
    deadline: SessionDeadline,
    mut close_one: F,
) -> Vec<(SessionCloseRequest, Result<(), String>)>
where
    F: FnMut(SessionId, SessionDeadline) -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let mut results = Vec::with_capacity(requests.len());
    for request in requests {
        let result = close_one(request.session_id.clone(), deadline).await;
        results.push((request, result));
    }
    results
}

impl RootView {
    fn capture_close_survivor_focus(
        &mut self,
        operation: &WorkspaceResourceOperation,
        keyboard_close_focus: Option<&FocusHandle>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<CloseSurvivorFocusIntent> {
        let WorkspaceResourceOperation::ClosePane {
            tab_id, pane_id, ..
        } = operation
        else {
            return None;
        };
        self.capture_close_survivor_focus_for_pane(
            tab_id,
            pane_id,
            keyboard_close_focus,
            window,
            cx,
        )
    }

    fn capture_close_survivor_focus_for_pane(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        keyboard_close_focus: Option<&FocusHandle>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<CloseSurvivorFocusIntent> {
        if !window.is_window_active()
            || window.has_active_prompt()
            || self.host_shutdown_requested
            || self.center_panel != CenterPanel::Terminal
            || self.connection_prompt_modal_open
            || self.split_target_picker.read(cx).is_open()
            || logical_input_modal_blocked(
                self.connections_modal_is_active(),
                self.snippet_editor_modal_open,
                self.root_confirmation_owner.is_some(),
                self.pending_quit_intent.is_some() || self.quit_ready_intent.is_some(),
            )
        {
            return None;
        }
        if let Some(close_focus) = keyboard_close_focus {
            if !close_focus.is_focused(window) {
                return None;
            }
        } else {
            let closing_binding = self.logical_focused_pane_binding(cx)?;
            if closing_binding.owner
                != (SessionOwner::Ui {
                    tab_id: tab_id.clone(),
                    pane_id: pane_id.clone(),
                })
                || !self.pane_input_binding_is_focused(&closing_binding, window, cx)
            {
                return None;
            }
        }
        let snapshot = self.workspace_controller.as_ref()?.snapshot();
        if snapshot.active_tab_id.as_ref() != Some(tab_id) {
            return None;
        }
        let committed_layout = snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)?
            .terminal_layout()?;
        let preview = self.pending_workspace_split_preview(cx);
        let layout = preview
            .as_ref()
            .filter(|(preview, _, _)| {
                preview.tab_id == *tab_id
                    && preview.pane_id == *pane_id
                    && snapshot
                        .focused_pane_id
                        .as_ref()
                        .is_some_and(|focused| committed_layout.contains_pane(focused))
            })
            .map_or(committed_layout, |(_, layout, _)| layout);
        let survivor_pane =
            close_survivor_pane(layout, pane_id, snapshot.focused_pane_id.as_ref()?)?;
        let survivor = self.workspace_runtime.pane(&survivor_pane)?;
        if survivor.phase != RuntimePanePhase::Ready || survivor.tab_id != *tab_id {
            return None;
        }
        let session_id = survivor.session_id.as_ref()?;
        let binding = self.pane_input_handlers.get(session_id)?.binding.clone();
        if binding.session_id != *session_id
            || binding.owner
                != (SessionOwner::Ui {
                    tab_id: tab_id.clone(),
                    pane_id: survivor_pane.clone(),
                })
        {
            return None;
        }
        let expected_focus = window.focused(cx)?;
        self.clear_pending_pane_focus();
        Some(CloseSurvivorFocusIntent {
            focus: PendingPaneFocusIntent {
                generation: self.pane_focus_intent_generation,
                tab_id: tab_id.clone(),
                pane_id: survivor_pane.clone(),
                session_id: Some(binding.session_id.clone()),
                restore_generation: self
                    .workspace_restore_generations
                    .get(&survivor_pane)
                    .copied(),
                expected_focus: Some(expected_focus),
            },
            binding,
        })
    }

    fn complete_close_survivor_focus(
        &mut self,
        handoff: Option<CloseSurvivorFocusIntent>,
        cx: &mut Context<Self>,
    ) {
        let Some(handoff) = handoff else {
            return;
        };
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(window_handle, move |_, window, app| {
                let _ = this.update(app, |root, cx| {
                    let current_binding = root.logical_focused_pane_binding(cx);
                    let focus_allowed_and_unchanged = window.is_window_active()
                        && !window.has_active_prompt()
                        && !root.host_shutdown_requested
                        && root.center_panel == CenterPanel::Terminal
                        && !root.connection_prompt_modal_open
                        && !root.split_target_picker.read(cx).is_open()
                        && root
                            .workspace_controller
                            .as_ref()
                            .is_some_and(|controller| {
                                let snapshot = controller.snapshot();
                                snapshot.active_tab_id.as_ref() == Some(&handoff.focus.tab_id)
                                    && snapshot.focused_pane_id.as_ref()
                                        == Some(&handoff.focus.pane_id)
                            })
                        && !logical_input_modal_blocked(
                            root.connections_modal_is_active(),
                            root.snippet_editor_modal_open,
                            root.root_confirmation_owner.is_some(),
                            root.pending_quit_intent.is_some() || root.quit_ready_intent.is_some(),
                        )
                        && window.focused(cx) == handoff.focus.expected_focus;
                    if close_survivor_focus_is_current(
                        handoff.focus.generation,
                        root.pane_focus_intent_generation,
                        focus_allowed_and_unchanged,
                        &handoff.binding,
                        current_binding.as_ref(),
                        handoff.focus.restore_generation,
                        root.workspace_restore_generations
                            .get(&handoff.focus.pane_id)
                            .copied(),
                    ) {
                        root.request_workspace_pane_focus(
                            handoff.focus.tab_id,
                            handoff.focus.pane_id,
                            window,
                            cx,
                        );
                    }
                });
            });
        })
        .detach();
    }

    fn complete_close_tab_focus(
        &mut self,
        handoff: Option<CloseTabFocusIntent>,
        cx: &mut Context<Self>,
    ) {
        let Some(handoff) = handoff else {
            return;
        };
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            // Dialog callbacks emit Close before GPUI releases the dialog focus scope. Defer once
            // so its normal dismissal can run; if a dialog is still active next frame, refuse the
            // handoff instead of retaining a retry task or taking focus from a newer modal.
            cx.background_executor()
                .timer(Duration::from_millis(16))
                .await;
            let _ = cx.update_window(window_handle, move |_, window, app| {
                if !window.is_window_active() || window.has_active_dialog(app) {
                    return;
                }
                let _ = this.update(app, |root, cx| {
                    let current_focus = window.focused(cx);
                    let root_modal_open = window.has_active_prompt()
                        || root.connection_prompt_modal_open
                        || root.split_target_picker.read(cx).is_open()
                        || root.connections_modal_is_active()
                        || root.snippet_editor_modal_open
                        || root.root_confirmation_owner.is_some()
                        || root.pending_quit_intent.is_some()
                        || root.quit_ready_intent.is_some();
                    let focus_scope = keybinding_focus::classify_focus_scope(
                        &window.context_stack(),
                        root_modal_open,
                    );
                    let focus_still_owned = close_tab_focus_owner_is_current(
                        current_focus.as_ref(),
                        handoff.expected_focus.as_ref(),
                        handoff.closing_pane_focus.as_ref(),
                        handoff.closing_search_focus.as_ref(),
                        &root.focus_handle,
                        focus_scope,
                    );
                    if !window.is_window_active()
                        || root_modal_open
                        || root.host_shutdown_requested
                        || root.center_panel != CenterPanel::Terminal
                        || logical_input_modal_blocked(
                            root.connections_modal_is_active(),
                            root.snippet_editor_modal_open,
                            root.root_confirmation_owner.is_some(),
                            root.pending_quit_intent.is_some() || root.quit_ready_intent.is_some(),
                        )
                        || !close_tab_focus_is_current(
                            &handoff,
                            &handoff.tab_id,
                            root.surface_navigation_generation,
                            root.pane_focus_intent_generation,
                            focus_still_owned,
                        )
                        || root
                            .workspace_controller
                            .as_ref()
                            .is_some_and(|controller| {
                                controller.pending_close_batch_remaining_count().is_some()
                            })
                    {
                        return;
                    }

                    let Some((active_tab_id, next_pane, workspace_is_empty)) =
                        root.workspace_controller.as_ref().map(|controller| {
                            let snapshot = controller.snapshot();
                            let next_pane = snapshot.active_tab_id.as_ref().and_then(|tab_id| {
                                snapshot
                                    .terminal_tabs
                                    .iter()
                                    .find(|tab| tab.id() == tab_id)
                                    .and_then(WorkspaceSessionTab::terminal_layout)
                                    .and_then(|layout| {
                                        snapshot
                                            .focused_pane_id
                                            .as_ref()
                                            .filter(|pane_id| layout.contains_pane(pane_id))
                                            .cloned()
                                            .or_else(|| layout.pane_ids().into_iter().next())
                                    })
                            });
                            (
                                snapshot.active_tab_id.clone(),
                                next_pane,
                                snapshot.active_tab_id.is_none()
                                    && snapshot.terminal_tabs.is_empty(),
                            )
                        })
                    else {
                        return;
                    };
                    if active_tab_id.as_ref() == Some(&handoff.tab_id) {
                        return;
                    }
                    if let Some(tab_id) = active_tab_id {
                        if let Some(pane_id) = next_pane {
                            root.request_workspace_pane_focus(tab_id, pane_id, window, cx);
                        } else {
                            root.activate_workspace_tab(&tab_id, window, cx);
                        }
                    } else if workspace_is_empty {
                        root.clear_pending_pane_focus();
                        root.set_reported_focus_session(None, cx);
                        window.focus(&root.focus_handle, cx);
                    }
                });
            });
        })
        .detach();
    }

    pub(super) fn request_workspace_tab_close_with_confirmation(
        &mut self,
        tab_id: TabId,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) {
        if !window.has_active_dialog(cx) {
            self.pending_close_tab_confirmation_focus = None;
            self.pending_close_batch_confirmation_focus = None;
        }
        let focus = self.capture_close_tab_focus_for_tab(&tab_id, window, cx);
        if let Some(request_id) = self.workspace_tabs_view.update(cx, |tabs, tabs_cx| {
            tabs.request_close_tab_from_root_with_prepared_focus(tab_id.clone(), window, tabs_cx)
        }) {
            self.pending_close_tab_confirmation_focus = Some(
                PendingCloseTabConfirmationFocus::new(request_id, tab_id, focus),
            );
        }
    }

    fn capture_close_tab_focus(
        &self,
        operation: &WorkspaceResourceOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<CloseTabFocusIntent> {
        let WorkspaceResourceOperation::CloseTab { tab_id, tab, .. } = operation else {
            return None;
        };
        if !matches!(tab.as_ref(), WorkspaceSessionTab::Terminal { .. }) {
            return None;
        }
        self.capture_close_tab_focus_for_tab(tab_id, window, cx)
    }

    pub(super) fn capture_close_tab_focus_for_tab(
        &self,
        tab_id: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<CloseTabFocusIntent> {
        if !window.is_window_active()
            || window.has_active_dialog(cx)
            || window.has_active_prompt()
            || self.host_shutdown_requested
            || self.center_panel != CenterPanel::Terminal
            || self.connection_prompt_modal_open
            || self.split_target_picker.read(cx).is_open()
            || logical_input_modal_blocked(
                self.connections_modal_is_active(),
                self.snippet_editor_modal_open,
                self.root_confirmation_owner.is_some(),
                self.pending_quit_intent.is_some() || self.quit_ready_intent.is_some(),
            )
        {
            return None;
        }
        let focus_scope = keybinding_focus::classify_focus_scope(&window.context_stack(), false);
        let expected_focus = window.focused(cx);
        let snapshot = self.workspace_controller.as_ref()?.snapshot();
        if snapshot.active_tab_id.as_ref() != Some(tab_id) {
            return None;
        }
        let closing_tab = snapshot
            .terminal_tabs
            .iter()
            .find(|candidate| candidate.id() == tab_id)?;
        if !matches!(closing_tab, WorkspaceSessionTab::Terminal { .. }) {
            return None;
        }
        let closing_search_focus = expected_focus.as_ref().and_then(|current_focus| {
            self.focused_terminal_search_focus_for_tab(tab_id, closing_tab, current_focus, cx)
        });
        if matches!(
            focus_scope,
            keybindings::KeybindingFocusScope::Editor | keybindings::KeybindingFocusScope::App
        ) && expected_focus.is_some()
            && closing_search_focus.is_none()
        {
            return None;
        }
        if closing_search_focus.is_some()
            && focus_scope != keybindings::KeybindingFocusScope::Editor
        {
            return None;
        }
        let closing_pane_focus = closing_tab
            .terminal_layout()
            .and_then(|layout| {
                snapshot
                    .focused_pane_id
                    .as_ref()
                    .filter(|pane_id| layout.contains_pane(pane_id))
            })
            .and_then(|pane_id| {
                let pane = self.workspace_runtime.pane(pane_id)?;
                if pane.tab_id != *tab_id {
                    return None;
                }
                let session_id = pane.session_id.as_ref()?;
                let registration = self.pane_input_handlers.get(session_id)?;
                (registration.binding.session_id == *session_id
                    && registration.binding.owner
                        == (SessionOwner::Ui {
                            tab_id: tab_id.clone(),
                            pane_id: pane_id.clone(),
                        }))
                .then(|| registration.entity.read(cx).focus_handle())
            });
        Some(CloseTabFocusIntent {
            tab_id: tab_id.clone(),
            navigation_generation: self.surface_navigation_generation,
            pane_focus_generation: self.pane_focus_intent_generation,
            expected_focus,
            closing_pane_focus,
            closing_search_focus,
        })
    }

    fn focused_terminal_search_focus_for_tab(
        &self,
        tab_id: &TabId,
        closing_tab: &WorkspaceSessionTab,
        current_focus: &FocusHandle,
        cx: &Context<Self>,
    ) -> Option<FocusHandle> {
        let layout = closing_tab.terminal_layout()?;
        for pane_id in layout.pane_ids() {
            let Some(pane) = self.workspace_runtime.pane(&pane_id) else {
                continue;
            };
            if pane.tab_id != *tab_id {
                continue;
            }
            let Some(session_id) = pane.session_id.as_ref() else {
                continue;
            };
            let Some(binding) = self.terminal_view_bindings.get(session_id) else {
                continue;
            };
            if binding.session_id != *session_id
                || binding.owner
                    != (SessionOwner::Ui {
                        tab_id: tab_id.clone(),
                        pane_id: pane_id.clone(),
                    })
            {
                continue;
            }
            let Some(tools) = self.workspace_tools.get(session_id) else {
                continue;
            };
            let Some(search) = tools.read(cx).search_overlay() else {
                continue;
            };
            let search_focus = search.read(cx).query_focus_handle(cx);
            if &search_focus == current_focus {
                return Some(search_focus);
            }
        }
        None
    }

    pub(super) fn handle_workspace_resource_operation_from_window(
        &mut self,
        operation: WorkspaceResourceOperation,
        keyboard_close_focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_workspace_resource_operation_from_window_with_tab_focus(
            operation,
            keyboard_close_focus,
            None,
            window,
            cx,
        );
    }

    pub(super) fn handle_workspace_resource_operation_from_window_with_tab_focus(
        &mut self,
        operation: WorkspaceResourceOperation,
        keyboard_close_focus: Option<FocusHandle>,
        tab_close_focus: Option<Option<CloseTabFocusIntent>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handoff = self.capture_close_survivor_focus(
            &operation,
            keyboard_close_focus.as_ref(),
            window,
            cx,
        );
        let tab_handoff =
            tab_close_focus.unwrap_or_else(|| self.capture_close_tab_focus(&operation, window, cx));
        self.handle_workspace_resource_operation_with_focus(operation, handoff, tab_handoff, cx);
    }

    pub(super) fn handle_workspace_tab_close_confirmation_focus(
        &mut self,
        phase: WorkspaceTabCloseConfirmationFocusPhase,
        target: WorkspaceTabCloseConfirmationFocusTarget,
        request_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match phase {
            WorkspaceTabCloseConfirmationFocusPhase::Requested => match target {
                WorkspaceTabCloseConfirmationFocusTarget::Tab(tab_id) => {
                    let focus = self.capture_close_tab_focus_for_tab(&tab_id, window, cx);
                    self.pending_close_tab_confirmation_focus = Some(
                        PendingCloseTabConfirmationFocus::new(request_id, tab_id, focus),
                    );
                }
                WorkspaceTabCloseConfirmationFocusTarget::Batch(intent) => {
                    let (target_tab_id, focus) =
                        self.capture_close_batch_focus_for_intent(&intent, window, cx);
                    self.pending_close_batch_confirmation_focus =
                        Some(PendingCloseBatchConfirmationFocus::new(
                            request_id,
                            intent,
                            target_tab_id,
                            focus,
                        ));
                }
            },
            WorkspaceTabCloseConfirmationFocusPhase::Confirmed => match target {
                WorkspaceTabCloseConfirmationFocusTarget::Tab(tab_id) => {
                    if let Some(pending) = self.pending_close_tab_confirmation_focus.as_mut() {
                        let _ = pending.confirm(request_id, &tab_id);
                    }
                }
                WorkspaceTabCloseConfirmationFocusTarget::Batch(intent) => {
                    if let Some(pending) = self.pending_close_batch_confirmation_focus.as_mut() {
                        let _ = pending.confirm(request_id, &intent);
                    }
                }
            },
            WorkspaceTabCloseConfirmationFocusPhase::Cancelled => match target {
                WorkspaceTabCloseConfirmationFocusTarget::Tab(tab_id) => {
                    if self
                        .pending_close_tab_confirmation_focus
                        .as_ref()
                        .is_some_and(|pending| pending.cancel(request_id, &tab_id))
                    {
                        self.pending_close_tab_confirmation_focus = None;
                    }
                }
                WorkspaceTabCloseConfirmationFocusTarget::Batch(intent) => {
                    if self
                        .pending_close_batch_confirmation_focus
                        .as_ref()
                        .is_some_and(|pending| pending.cancel(request_id, &intent))
                    {
                        self.pending_close_batch_confirmation_focus = None;
                    }
                }
            },
        }
    }

    fn capture_close_batch_focus_for_intent(
        &self,
        intent: &WorkspaceCloseBatchIntent,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) -> (Option<TabId>, Option<CloseTabFocusIntent>) {
        let Some(snapshot) = self
            .workspace_controller
            .as_ref()
            .map(WorkspaceController::snapshot)
        else {
            return (None, None);
        };
        let Some(target_tab_id) = snapshot
            .active_tab_id
            .as_ref()
            .filter(|tab_id| intent.tab_ids().contains(tab_id))
            .filter(|tab_id| {
                snapshot.terminal_tabs.iter().any(|tab| {
                    tab.id() == *tab_id && matches!(tab, WorkspaceSessionTab::Terminal { .. })
                })
            })
            .cloned()
        else {
            return (None, None);
        };
        let focus = self.capture_close_tab_focus_for_tab(&target_tab_id, window, cx);
        (Some(target_tab_id), focus)
    }

    /// Confirmed Close consumes only its own pre-modal ticket; mismatch leaves newer requests untouched.
    fn take_confirmed_close_tab_confirmation_focus(
        &mut self,
        tab_id: &TabId,
    ) -> Option<Option<CloseTabFocusIntent>> {
        let pending = self.pending_close_tab_confirmation_focus.as_mut()?;
        let request_id = pending.request_id;
        let focus = pending.take_confirmed(request_id, tab_id)?;
        self.pending_close_tab_confirmation_focus = None;
        Some(focus)
    }

    fn take_confirmed_close_batch_confirmation_focus(
        &mut self,
        intent: &WorkspaceCloseBatchIntent,
    ) -> Option<(Option<TabId>, Option<CloseTabFocusIntent>)> {
        let pending = self.pending_close_batch_confirmation_focus.as_mut()?;
        let request_id = pending.request_id;
        let focus = pending.take_confirmed(request_id, intent)?;
        self.pending_close_batch_confirmation_focus = None;
        Some(focus)
    }

    pub(super) fn cancel_workspace_session_input_for_close(
        &mut self,
        session_id: &SessionId,
        cx: &mut Context<RootView>,
    ) -> QueueDropSummary {
        if self.reported_focus_session.as_ref() == Some(session_id) {
            self.reported_focus_session = None;
        }
        let retired_history_binding = self
            .workspace_runtime
            .pane_for_session(session_id)
            .and_then(|pane_id| {
                self.terminal_view_bindings
                    .get(session_id)
                    .filter(|binding| {
                        self.workspace_runtime
                            .retired_history_binding_matches(pane_id, binding)
                    })
                    .cloned()
            });
        self.invalidate_pane_input_handler(session_id, cx);
        if let Some(binding) = retired_history_binding {
            // Preserve only the exact naturally retired view ticket; runtime phase gates it until close ACK.
            self.terminal_view_bindings
                .insert(session_id.clone(), binding);
        }
        self.session_commands.cancel_pending(session_id)
    }

    fn prepare_transfer_panes_for_close(
        &mut self,
        tab_ids: &[TabId],
        cx: &mut Context<RootView>,
    ) -> bool {
        let panes = tab_ids
            .iter()
            .flat_map(|tab_id| {
                let mut panes = if *tab_id == self.sftp_workbench_tab_id {
                    self.sftp_workbench_tab_open
                        .then(|| self.files_pane.clone())
                        .flatten()
                        .into_iter()
                        .collect::<Vec<_>>()
                } else {
                    self.workspace_files
                        .files_pane(tab_id)
                        .into_iter()
                        .collect::<Vec<_>>()
                };
                panes.extend(self.workspace_files.host_directory_panes(tab_id));
                panes
            })
            .collect::<Vec<_>>();
        if panes
            .iter()
            .any(|pane| pane.read(cx).file_workspace_directory_close_blocked())
        {
            self.status = Some(crate::locale::text(
                "Transfer tasks are being queued. Wait for the result before closing.",
            ));
            cx.notify();
            return false;
        }
        for pane in panes {
            pane.update(cx, |pane, cx| pane.cancel_transfer_preparation(cx));
        }
        true
    }

    fn defer_transfer_close_until_clear(
        &mut self,
        event: &WorkspaceTabEvent,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) -> bool {
        if self.host_shutdown_requested || !matches!(event, WorkspaceTabEvent::CloseBatch(_)) {
            return false;
        }
        let tabs = self
            .workspace_controller
            .as_ref()
            .map(|controller| controller.snapshot().terminal_tabs.clone())
            .unwrap_or_default();
        let targets = transfer_close_targets_for_event(event, &tabs, &self.sftp_workbench_tab_id);
        self.begin_transfer_close_guard(
            PendingTransferCloseAction::WorkspaceEvent(event.clone()),
            targets,
            Some(window),
            cx,
        )
    }

    fn defer_transfer_resource_operation(
        &mut self,
        operation: WorkspaceResourceOperation,
        close_focus: Option<CloseSurvivorFocusIntent>,
        close_tab_focus: Option<CloseTabFocusIntent>,
        cx: &mut Context<RootView>,
    ) -> bool {
        if self.host_shutdown_requested {
            return false;
        }
        let tabs = self
            .workspace_controller
            .as_ref()
            .map(|controller| controller.snapshot().terminal_tabs.clone())
            .unwrap_or_default();
        let targets = transfer_close_targets_for_operation(&operation, &tabs);
        self.begin_transfer_close_guard(
            PendingTransferCloseAction::ResourceOperation {
                operation,
                close_focus: close_focus.map(Box::new),
                close_tab_focus,
            },
            targets,
            None,
            cx,
        )
    }

    fn begin_transfer_close_guard(
        &mut self,
        action: PendingTransferCloseAction,
        targets: Vec<TransferCloseTarget>,
        window: Option<&mut Window>,
        cx: &mut Context<RootView>,
    ) -> bool {
        let transfers = self.services.transfers.clone();
        if !should_start_transfer_close_guard(
            self.host_shutdown_requested,
            transfers.is_some(),
            targets.len(),
        ) {
            return false;
        }
        if self.pending_transfer_close_guard.is_some() {
            let message =
                crate::locale::text("Transfer status is being checked. Try closing again shortly.");
            self.reject_transfer_blocked_resource_operation(&action, message, cx);
            return true;
        }
        if !self.prepare_transfer_close_targets(&targets, cx) {
            if let PendingTransferCloseAction::ResourceOperation { operation, .. } = &action {
                self.complete_workspace_resource_failure(
                    operation.operation_id(),
                    crate::locale::text("A transfer is still being queued; the close was not run."),
                    cx,
                );
            }
            return true;
        }
        let Some(transfers) = transfers else {
            return false;
        };

        self.transfer_close_guard_generation = self.transfer_close_guard_generation.wrapping_add(1);
        let generation = self.transfer_close_guard_generation;
        let ticket = PendingTransferCloseGuard::new(generation, action, targets);
        let query_targets = ticket.targets.clone();
        self.pending_transfer_close_guard = Some(ticket);
        let executor = self.services.executor.clone();
        let query = async move {
            executor
                .run(move |cancellation| async move {
                    query_transfer_close_blockers(&transfers, &query_targets, &cancellation).await
                })
                .await
        };
        if let Some(window) = window {
            cx.spawn_in(window, async move |this, cx| {
                let result = query.await;
                let _ = this.update_in(cx, |root, window, cx| {
                    root.finish_transfer_close_guard(generation, result, Some(window), cx);
                });
            })
            .detach();
        } else {
            cx.spawn(async move |this, cx| {
                let result = query.await;
                let _ = this.update(cx, |root, cx| {
                    root.finish_transfer_close_guard(generation, result, None, cx);
                });
            })
            .detach();
        }
        true
    }

    fn prepare_transfer_close_targets(
        &mut self,
        targets: &[TransferCloseTarget],
        cx: &mut Context<RootView>,
    ) -> bool {
        let mut panes = Vec::new();
        for target in targets {
            let pane = match &target.origin {
                TransferOrigin::TerminalPane(_) | TransferOrigin::WorkspaceFile(_) => self
                    .sftp_panel
                    .clone()
                    .filter(|pane| pane.read(cx).transfer_origin_matches(&target.origin)),
                TransferOrigin::SftpWorkspace(tab_id) => self.workspace_files.files_pane(tab_id),
                TransferOrigin::SharedWorkbench => None,
            };
            if let Some(pane) = pane
                && !panes.iter().any(
                    |existing: &gpui_kit::Entity<crate::features::files::FilesPane>| {
                        existing.entity_id() == pane.entity_id()
                    },
                )
            {
                panes.push(pane);
            }
        }
        let compact_enqueue_pending = self.sftp_panel.as_ref().is_some_and(|pane| {
            targets.iter().any(|target| {
                pane.read(cx)
                    .transfer_enqueue_in_progress_for_origin(&target.origin)
            })
        });
        if compact_enqueue_pending
            || panes
                .iter()
                .any(|pane| pane.read(cx).file_workspace_directory_close_blocked())
        {
            self.status = Some(crate::locale::text(
                "Transfer tasks are being queued. Wait for the result before closing.",
            ));
            cx.notify();
            return false;
        }
        for pane in panes {
            pane.update(cx, |pane, cx| pane.cancel_transfer_preparation(cx));
        }
        true
    }

    fn finish_transfer_close_guard(
        &mut self,
        generation: u64,
        result: dustterm_application::AppResult<Vec<TransferCloseTarget>>,
        window: Option<&mut Window>,
        cx: &mut Context<RootView>,
    ) {
        let Some(current_ticket) = self.pending_transfer_close_guard.as_ref() else {
            return;
        };
        if current_ticket.generation != generation {
            return;
        }
        let Some(ticket) = self.pending_transfer_close_guard.take() else {
            return;
        };
        if self.host_shutdown_requested {
            return;
        }
        let current_tabs = self
            .workspace_controller
            .as_ref()
            .map(|controller| controller.snapshot().terminal_tabs.clone())
            .unwrap_or_default();
        if !ticket.is_current(generation, &current_tabs) {
            if let PendingTransferCloseAction::ResourceOperation { operation, .. } = &ticket.action
            {
                self.complete_workspace_resource_failure(
                    operation.operation_id(),
                    crate::locale::text(
                        "The close target changed; the original resource operation was not run.",
                    ),
                    cx,
                );
            }
            return;
        }
        if !self.prepare_transfer_close_targets(&ticket.targets, cx) {
            if let PendingTransferCloseAction::ResourceOperation { operation, .. } = &ticket.action
            {
                self.complete_workspace_resource_failure(
                    operation.operation_id(),
                    crate::locale::text("A transfer is still being queued; the close was not run."),
                    cx,
                );
            }
            return;
        }
        match transfer_close_guard_decision(result) {
            TransferCloseGuardDecision::Allow => match ticket.action {
                PendingTransferCloseAction::WorkspaceEvent(event) => {
                    if let Some(window) = window {
                        self.apply_workspace_tab_event(&event, window, cx);
                    }
                }
                PendingTransferCloseAction::ResourceOperation {
                    operation,
                    close_focus,
                    close_tab_focus,
                } => self.apply_workspace_resource_operation_with_focus(
                    operation,
                    close_focus.map(|intent| *intent),
                    close_tab_focus,
                    cx,
                ),
            },
            TransferCloseGuardDecision::Blocked(blockers) => {
                if let Some(window) = window {
                    self.reveal_transfer_close_sources(&blockers, Some(window), cx);
                } else {
                    self.reveal_transfer_close_sources(&blockers, None, cx);
                }
                let message = crate::locale::text(
                    "Transfers still need attention. The tab remains open; review the transfer queue first.",
                );
                self.reject_transfer_blocked_resource_operation(&ticket.action, message, cx);
            }
            TransferCloseGuardDecision::QueryFailed(error) => {
                if let Some(window) = window {
                    self.reveal_transfer_close_sources(&ticket.targets, Some(window), cx);
                } else {
                    self.reveal_transfer_close_sources(&ticket.targets, None, cx);
                }
                let message = crate::locale::text(format!(
                    "Transfer status check failed; the tab remains open: {}",
                    crate::locale::static_text(error.public_message())
                ));
                self.reject_transfer_blocked_resource_operation(&ticket.action, message, cx);
            }
        }
    }

    fn reveal_transfer_close_sources(
        &mut self,
        targets: &[TransferCloseTarget],
        window: Option<&mut Window>,
        cx: &mut Context<RootView>,
    ) {
        if let (Some(first), Some(window)) = (targets.first(), window) {
            match (&first.origin, &first.descriptor) {
                (
                    TransferOrigin::TerminalPane(_),
                    TransferCloseDescriptor::Pane { tab, pane_id },
                ) => {
                    self.activate_workspace_tab_surface(tab.id(), true, window, cx);
                    self.focus_workspace_pane(tab.id().clone(), pane_id.clone(), window, cx);
                    self.reveal_sftp_tool_if_needed(window, cx);
                    self.try_bind_files_from_active_terminal(cx);
                }
                (_, TransferCloseDescriptor::Tab(tab)) => {
                    self.activate_workspace_tab_surface(tab.id(), true, window, cx);
                    if matches!(
                        tab,
                        WorkspaceSessionTab::WorkspaceFile { .. }
                            | WorkspaceSessionTab::FileWorkspace { .. }
                    ) {
                        self.reveal_sftp_tool_if_needed(window, cx);
                        self.try_bind_files_from_active_terminal(cx);
                    }
                }
                _ => {}
            }
        }
        for target in targets {
            match &target.origin {
                TransferOrigin::SftpWorkspace(tab_id) => {
                    if let Some(pane) = self.workspace_files.files_pane(tab_id) {
                        pane.update(cx, |pane, cx| pane.reveal_transfer_queue(cx));
                    }
                }
                TransferOrigin::TerminalPane(_) | TransferOrigin::WorkspaceFile(_) => {
                    if let Some(pane) = self.sftp_panel.clone()
                        && pane.read(cx).transfer_origin_matches(&target.origin)
                    {
                        pane.update(cx, |pane, cx| pane.reveal_transfer_queue(cx));
                    }
                }
                TransferOrigin::SharedWorkbench => {}
            }
        }
    }

    fn reveal_sftp_tool_if_needed(&mut self, window: &mut Window, cx: &mut Context<RootView>) {
        let tool = dustterm_application::preferences::ToolRailToolId::Sftp;
        if self.tool_rail_state.attached_tool() != Some(tool) {
            self.activate_tool_rail_panel_from_shortcut(tool, window, cx);
        }
    }

    fn reject_transfer_blocked_resource_operation(
        &mut self,
        action: &PendingTransferCloseAction,
        message: SharedString,
        cx: &mut Context<RootView>,
    ) {
        if let PendingTransferCloseAction::ResourceOperation { operation, .. } = action {
            self.complete_workspace_resource_failure(operation.operation_id(), message, cx);
        } else {
            self.status = Some(message);
            cx.notify();
        }
    }

    pub(super) fn handle_workspace_tab_event(
        &mut self,
        event: &WorkspaceTabEvent,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) -> bool {
        if self.window_transfer_preparing.is_some() || self.pending_window_transfer.is_some() {
            self.status = Some("Moving the terminal tab; please wait.".into());
            cx.notify();
            return false;
        }
        if let WorkspaceTabEvent::TransferWindow(tab_id) = event {
            self.request_window_transfer(tab_id.clone(), cx);
            return false;
        }
        if let WorkspaceTabEvent::Duplicate(tab_id) = event {
            self.duplicate_terminal_tab(tab_id, window, cx);
            return false;
        }
        if let WorkspaceTabEvent::Disconnect(tab_id) = event {
            let focused = self.workspace_controller.as_ref().and_then(|controller| {
                let workspace = controller.snapshot();
                (workspace.active_tab_id.as_ref() == Some(tab_id))
                    .then(|| workspace.focused_pane_id.clone())
                    .flatten()
            });
            for pane_id in self.tab_pane_ids(tab_id) {
                let focus = focused.as_ref() == Some(&pane_id);
                self.disconnect_workspace_pane(tab_id.clone(), pane_id, focus, cx);
            }
            return false;
        }
        if self.defer_transfer_close_until_clear(event, window, cx) {
            return false;
        }
        if !matches!(event, WorkspaceTabEvent::Activate(_)) {
            self.discard_unresourced_failed_split_candidate(cx);
        }
        self.apply_workspace_tab_event(event, window, cx)
    }

    pub(super) fn tab_pane_ids(&self, tab_id: &TabId) -> Vec<PaneId> {
        self.workspace_runtime
            .panes()
            .filter(|(_, pane)| &pane.tab_id == tab_id)
            .map(|(pane_id, _)| pane_id.clone())
            .collect()
    }

    fn apply_workspace_tab_event(
        &mut self,
        event: &WorkspaceTabEvent,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) -> bool {
        let closing_tab_ids = match event {
            WorkspaceTabEvent::Close(tab_id) => vec![tab_id.clone()],
            WorkspaceTabEvent::CloseBatch(intent) => intent.tab_ids().to_vec(),
            _ => Vec::new(),
        };
        if !self.prepare_transfer_panes_for_close(&closing_tab_ids, cx) {
            return false;
        }
        let confirmed_batch_focus = match event {
            WorkspaceTabEvent::CloseBatch(intent) => {
                self.take_confirmed_close_batch_confirmation_focus(intent)
            }
            _ => None,
        };
        let batch_was_pending_at_event_start = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_close_batch_remaining_count())
            .is_some();
        let workbench_tab_id = self.sftp_workbench_tab_id.clone();
        let preferences_tab_id = self.preferences_tab_id.clone();
        let targets_workbench = workspace_tab_event_targets(event, &workbench_tab_id);
        let targets_preferences = workspace_tab_event_targets(event, &preferences_tab_id);
        if targets_workbench && !self.sftp_workbench_tab_open {
            self.status = Some(crate::locale::text(
                "The SFTP workbench tab is closed; this action was ignored.",
            ));
            cx.notify();
            return false;
        }
        if targets_preferences && !self.preferences_tab_open {
            self.status = Some(crate::locale::text(
                "The Settings tab is closed; this action was ignored.",
            ));
            cx.notify();
            return false;
        }
        if targets_workbench && !matches!(event, WorkspaceTabEvent::CloseBatch(_)) {
            match event {
                WorkspaceTabEvent::Activate(_) => {
                    return self.open_shared_sftp_workbench(window, cx);
                }
                WorkspaceTabEvent::Close(_) => {
                    self.close_shared_sftp_workbench(window, cx);
                    self.maybe_close_empty_secondary(cx);
                    return false;
                }
                _ => {
                    self.status = Some(crate::locale::text(
                        "The SFTP workbench can only be activated or closed; it cannot be renamed, grouped, or dragged.",
                    ));
                    cx.notify();
                    return false;
                }
            }
        }
        if targets_preferences && !matches!(event, WorkspaceTabEvent::CloseBatch(_)) {
            match event {
                WorkspaceTabEvent::Activate(_) => {
                    self.open_preferences_tab(window, cx);
                    return self.preferences_tab_is_selected();
                }
                WorkspaceTabEvent::Close(_) => {
                    self.request_close_preferences_tab(window, cx);
                    return false;
                }
                _ => {
                    self.status = Some(crate::locale::text(
                        "The Settings tab can only be activated or closed; it cannot be renamed, grouped, or dragged.",
                    ));
                    cx.notify();
                    return false;
                }
            }
        }
        if let WorkspaceTabEvent::FileAction { tab_id, action } = event {
            self.handle_workspace_file_tab_action(tab_id, *action, window, cx);
            return false;
        }
        let mut effective_event = event.clone();
        let mut close_workbench_after_batch = false;
        let mut close_preferences_after_batch = false;
        let mut close_after_batch_targets = None;
        if let WorkspaceTabEvent::CloseBatch(intent) = event
            && (targets_workbench || targets_preferences)
        {
            let mut transient_ids = Vec::with_capacity(2);
            if self.sftp_workbench_tab_open {
                transient_ids.push(&workbench_tab_id);
            }
            if self.preferences_tab_open {
                transient_ids.push(&preferences_tab_id);
            }
            let Some((removed_transient_ids, filtered_intent)) =
                partition_transient_tabs_close_batch(intent, &transient_ids)
            else {
                self.status = Some(crate::locale::text(
                    "Transient tabs cannot be a batch-close anchor or group member.",
                ));
                cx.notify();
                return false;
            };
            close_workbench_after_batch = removed_transient_ids.contains(&workbench_tab_id);
            close_preferences_after_batch = removed_transient_ids.contains(&preferences_tab_id);
            if filtered_intent.tab_ids().is_empty() {
                if close_workbench_after_batch {
                    self.close_shared_sftp_workbench(window, cx);
                    self.maybe_close_empty_secondary(cx);
                }
                if close_preferences_after_batch {
                    self.request_close_preferences_tab(window, cx);
                }
                return false;
            }
            close_after_batch_targets = Some(filtered_intent.tab_ids().to_vec());
            effective_event = WorkspaceTabEvent::CloseBatch(filtered_intent);
        } else if matches!(event, WorkspaceTabEvent::CloseBatch(_)) {
            self.sftp_workbench_close_after_batch = None;
            self.preferences_close_after_batch = None;
        }
        let mut close_batch_focus_override = match (&effective_event, confirmed_batch_focus) {
            (WorkspaceTabEvent::CloseBatch(intent), Some((target_tab_id, focus))) => Some(
                PendingCloseBatchFocus::new(intent.clone(), target_tab_id, focus),
            ),
            _ => None,
        };
        let tab_close_focus_override = match &effective_event {
            WorkspaceTabEvent::Close(tab_id) => {
                self.take_confirmed_close_tab_confirmation_focus(tab_id)
            }
            _ => None,
        };
        let deferred_intent = match event {
            WorkspaceTabEvent::Close(tab_id) => Some(WorkspaceDeferredCloseIntent::Tab {
                tab_id: tab_id.clone(),
            }),
            WorkspaceTabEvent::CloseBatch(intent) => {
                Some(WorkspaceDeferredCloseIntent::Batch(intent.clone()))
            }
            _ => None,
        };
        if let Some(intent) = deferred_intent
            && self.defer_workspace_split_close_intent(
                intent,
                true,
                None,
                tab_close_focus_override.clone(),
                window,
                cx,
            )
        {
            if let Some(ticket) = close_batch_focus_override.take() {
                self.retain_close_batch_focus(ticket, !batch_was_pending_at_event_start);
            }
            return false;
        }
        if close_workbench_after_batch {
            self.pending_sftp_navigation = None;
            self.surface_navigation_generation = self.surface_navigation_generation.wrapping_add(1);
        }
        if let WorkspaceTabEvent::CloseBatch(intent) = &effective_event {
            let retry = self
                .workspace_controller
                .as_ref()
                .and_then(|controller| controller.retry_pending_close_batch(intent));
            if let Some(operation) = retry {
                if close_workbench_after_batch {
                    self.sftp_workbench_close_after_batch = close_after_batch_targets.clone();
                }
                if close_preferences_after_batch {
                    self.preferences_close_after_batch = close_after_batch_targets.clone();
                }
                if let Some(controller) = self.workspace_controller.as_mut() {
                    controller.mark_resource_operation_retrying(operation.operation_id());
                }
                self.handle_workspace_resource_operation(operation, cx);
                return false;
            }
        }
        if let WorkspaceTabEvent::Close(tab_id) = &effective_event {
            let retry = self
                .workspace_controller
                .as_ref()
                .and_then(|controller| controller.retry_pending_resource_operation())
                .filter(|operation| match operation {
                    WorkspaceResourceOperation::CloseTab {
                        tab_id: pending_tab,
                        ..
                    }
                    | WorkspaceResourceOperation::ClosePane {
                        tab_id: pending_tab,
                        ..
                    } => pending_tab == tab_id,
                    WorkspaceResourceOperation::CreatePane { .. } => false,
                });
            if let Some(operation) = retry {
                if matches!(operation, WorkspaceResourceOperation::ClosePane { .. })
                    && !self.retain_failed_close_tab_intent(
                        &operation,
                        tab_close_focus_override.clone().flatten(),
                    )
                {
                    self.status = Some(crate::locale::text(
                        "This pane already has another close intent; the original target was not replaced. Finish or keep that close first.",
                    ));
                    cx.notify();
                    return false;
                }
                if let Some(controller) = self.workspace_controller.as_mut() {
                    controller.mark_resource_operation_retrying(operation.operation_id());
                }
                self.handle_workspace_resource_operation_from_window_with_tab_focus(
                    operation,
                    None,
                    tab_close_focus_override.clone(),
                    window,
                    cx,
                );
                return false;
            }
        }
        let refresh_commands_presentation =
            matches!(&effective_event, WorkspaceTabEvent::RenameTab { .. });
        let capture_tab_close_focus = matches!(&effective_event, WorkspaceTabEvent::Close(_));
        let result = self
            .workspace_controller
            .as_mut()
            .map(|controller| controller.apply_tab_event(effective_event));
        let activation_accepted = workspace_tab_activation_accepted(event, result.as_ref());
        if activation_accepted {
            self.sftp_workbench_close_after_batch = None;
            self.preferences_close_after_batch = None;
        }
        match result {
            Some(Ok(WorkspaceControllerEffect::Unchanged)) => {}
            Some(Ok(WorkspaceControllerEffect::Changed { .. })) => {
                self.refresh_workspace_views(cx);
                if refresh_commands_presentation {
                    self.refresh_commands_target_presentation(cx);
                }
                self.persist_workspace_snapshot(cx);
            }
            Some(Ok(WorkspaceControllerEffect::ResourceOperation(operation))) => {
                if close_workbench_after_batch {
                    self.sftp_workbench_close_after_batch = close_after_batch_targets.clone();
                }
                if close_preferences_after_batch {
                    self.preferences_close_after_batch = close_after_batch_targets;
                }
                if let Some(ticket) = close_batch_focus_override.take() {
                    self.retain_close_batch_focus(ticket, !batch_was_pending_at_event_start);
                }
                if capture_tab_close_focus {
                    self.handle_workspace_resource_operation_from_window_with_tab_focus(
                        operation,
                        None,
                        tab_close_focus_override,
                        window,
                        cx,
                    );
                } else {
                    self.handle_workspace_resource_operation(operation, cx);
                }
            }
            Some(Err(error)) => {
                self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                cx.notify();
            }
            None => {
                self.status = Some(crate::locale::text(
                    "The workspace is not ready to change tabs.",
                ));
                cx.notify();
            }
        }
        activation_accepted
    }

    pub(super) fn close_shared_sftp_workbench(
        &mut self,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) {
        if !self.sftp_workbench_tab_open {
            return;
        }
        let workbench_tab_id = self.sftp_workbench_tab_id.clone();
        if !self.prepare_transfer_panes_for_close(std::slice::from_ref(&workbench_tab_id), cx) {
            return;
        }
        let was_selected = self.shared_sftp_workbench_is_selected();
        self.sftp_workbench_tab_open = false;
        self.sftp_workbench_close_after_batch = None;
        self.pending_sftp_navigation = None;
        self.surface_navigation_generation = self.surface_navigation_generation.wrapping_add(1);
        if was_selected {
            let fallback_tab_id = self.workspace_controller.as_ref().and_then(|controller| {
                let snapshot = controller.snapshot();
                let active_tab_id = snapshot.active_tab_id.as_ref()?;
                snapshot
                    .terminal_tabs
                    .iter()
                    .any(|tab| tab.id() == active_tab_id)
                    .then(|| active_tab_id.clone())
            });
            if let Some(tab_id) = fallback_tab_id {
                self.activate_workspace_tab(&tab_id, window, cx);
            } else {
                self.set_center_panel(CenterPanel::Terminal, window, cx);
            }
        }
        self.refresh_workspace_views(cx);
        cx.notify();
    }

    fn close_shared_sftp_workbench_after_successful_batch(&mut self, cx: &mut Context<RootView>) {
        let Some(targets) = self.sftp_workbench_close_after_batch.as_ref() else {
            return;
        };
        let Some(controller) = self.workspace_controller.as_ref() else {
            return;
        };
        let snapshot = controller.snapshot();
        let targets_remain = targets
            .iter()
            .any(|target| snapshot.terminal_tabs.iter().any(|tab| tab.id() == target));
        if controller.pending_close_batch_remaining_count().is_some() || targets_remain {
            return;
        }
        self.sftp_workbench_close_after_batch = None;
        if !self.sftp_workbench_tab_open {
            return;
        }
        let workbench_tab_id = self.sftp_workbench_tab_id.clone();
        self.workspace_tabs_view.update(cx, |_, cx| {
            cx.emit(WorkspaceTabEvent::Close(workbench_tab_id));
            cx.notify();
        });
    }

    fn close_preferences_tab_after_successful_batch(&mut self, cx: &mut Context<RootView>) {
        let Some(targets) = self.preferences_close_after_batch.as_ref() else {
            return;
        };
        let Some(controller) = self.workspace_controller.as_ref() else {
            return;
        };
        let snapshot = controller.snapshot();
        let targets_remain = targets
            .iter()
            .any(|target| snapshot.terminal_tabs.iter().any(|tab| tab.id() == target));
        if controller.pending_close_batch_remaining_count().is_some() || targets_remain {
            return;
        }
        self.preferences_close_after_batch = None;
        if !self.preferences_tab_open {
            return;
        }
        let preferences_tab_id = self.preferences_tab_id.clone();
        self.workspace_tabs_view.update(cx, |_, cx| {
            cx.emit(WorkspaceTabEvent::Close(preferences_tab_id));
            cx.notify();
        });
    }

    pub(super) fn handle_workspace_resource_operation(
        &mut self,
        operation: WorkspaceResourceOperation,
        cx: &mut Context<RootView>,
    ) {
        self.handle_workspace_resource_operation_with_focus(operation, None, None, cx);
    }

    fn handle_workspace_resource_operation_with_focus(
        &mut self,
        operation: WorkspaceResourceOperation,
        close_focus: Option<CloseSurvivorFocusIntent>,
        close_tab_focus: Option<CloseTabFocusIntent>,
        cx: &mut Context<RootView>,
    ) {
        if self.defer_transfer_resource_operation(
            operation.clone(),
            close_focus.clone(),
            close_tab_focus.clone(),
            cx,
        ) {
            return;
        }
        self.apply_workspace_resource_operation_with_focus(
            operation,
            close_focus,
            close_tab_focus,
            cx,
        );
    }

    pub(super) fn apply_workspace_resource_operation_with_focus(
        &mut self,
        operation: WorkspaceResourceOperation,
        close_focus: Option<CloseSurvivorFocusIntent>,
        close_tab_focus: Option<CloseTabFocusIntent>,
        cx: &mut Context<RootView>,
    ) {
        if let WorkspaceResourceOperation::CloseTab {
            operation_id, tab, ..
        } = &operation
            && !matches!(
                tab.as_ref(),
                WorkspaceSessionTab::Terminal { .. } | WorkspaceSessionTab::Extension { .. }
            )
        {
            self.begin_workspace_file_tab_close(operation_id.clone(), tab.as_ref().clone(), cx);
            return;
        }
        if self.defer_tab_tool_close(
            &operation,
            close_focus.clone(),
            close_tab_focus.clone(),
            cx,
        ) {
            return;
        }
        if let WorkspaceResourceOperation::CloseTab {
            operation_id, tab, ..
        } = &operation
            && matches!(tab.as_ref(), WorkspaceSessionTab::Extension { .. })
        {
            self.begin_content_tab_close(operation_id.clone(), tab.id().clone(), cx);
            return;
        }
        let (operation_id, tab_id, pane_ids, remove_tab_layout_on_success) = match operation {
            WorkspaceResourceOperation::ClosePane {
                operation_id,
                tab_id,
                pane_id,
            } => (operation_id, tab_id, vec![pane_id], false),
            WorkspaceResourceOperation::CloseTab {
                operation_id,
                tab_id,
                pane_ids,
                ..
            } => (operation_id, tab_id, pane_ids, true),
            create @ WorkspaceResourceOperation::CreatePane { .. } => {
                self.begin_workspace_split(create, cx);
                return;
            }
        };

        let restore_pending = pane_ids
            .iter()
            .filter(|pane_id| {
                self.workspace_runtime.pane(pane_id).is_some_and(|pane| {
                    restore_close_action(
                        pane.phase,
                        pane.session_id.is_some(),
                        self.has_recorded_workspace_restore_admission(pane_id),
                    ) == RestoreCloseAction::WaitForAcknowledgement
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        if !restore_pending.is_empty() {
            if pane_ids.len() == 1 && close_focus.is_some() {
                self.workspace_resource_operations
                    .entry(pane_ids[0].clone())
                    .or_insert_with(|| WorkspaceResourceOperationEntry::new(operation_id.clone()))
                    .retain_restore_close_focus(&operation_id, close_focus);
            }
            if remove_tab_layout_on_success
                && close_tab_focus.is_some()
                && let Some(pane_id) = pane_ids.first()
            {
                self.workspace_resource_operations
                    .entry(pane_id.clone())
                    .or_insert_with(|| WorkspaceResourceOperationEntry::new(operation_id.clone()))
                    .retain_restore_close_tab_focus(&operation_id, close_tab_focus);
            }
            for pane_id in &restore_pending {
                self.cancel_workspace_restore(pane_id);
            }
            self.status = Some(crate::locale::text(
                "Terminal startup is being cancelled. Close will continue after its resource receipt arrives.",
            ));
            self.refresh_workspace_views(cx);
            cx.notify();
            return;
        }

        let retained_focus = pane_ids.first().and_then(|pane_id| {
            if remove_tab_layout_on_success {
                None
            } else {
                take_restore_close_focus(
                    &mut self.workspace_resource_operations,
                    pane_id,
                    &operation_id,
                )
            }
        });
        let close_focus = retained_focus.or(close_focus);
        let retained_tab_focus = pane_ids.first().and_then(|pane_id| {
            if remove_tab_layout_on_success {
                take_restore_close_tab_focus(
                    &mut self.workspace_resource_operations,
                    pane_id,
                    &operation_id,
                )
            } else {
                None
            }
        });
        let close_tab_focus = retained_tab_focus.or(close_tab_focus);

        let mut sessions_to_close = Vec::new();
        for pane_id in &pane_ids {
            let Some((phase, session_id, owner)) =
                self.workspace_runtime.pane(pane_id).map(|pane| {
                    (
                        pane.phase,
                        pane.session_id.clone(),
                        CleanupOwnerSnapshot {
                            tab_id: pane.tab_id.clone(),
                            pane_id: pane_id.clone(),
                            target: pane.target.clone(),
                            size: pane.size,
                            snapshot: pane.snapshot.clone(),
                            external_lease: pane.external_lease.clone(),
                            transient: pane.transient,
                        },
                    )
                })
            else {
                continue;
            };
            match restore_close_action(
                phase,
                session_id.is_some(),
                self.has_recorded_workspace_restore_admission(pane_id),
            ) {
                RestoreCloseAction::RemoveEmptyPane => {
                    // Invalidate prepaint callbacks before any sibling session close can yield.
                    self.cancel_workspace_restore(pane_id);
                    if phase == RuntimePanePhase::RestorePending {
                        let cancelled = match self.workspace_controller.as_mut() {
                            Some(controller) => cancel_unadmitted_restore_for_close(
                                &mut self.workspace_runtime,
                                controller,
                                pane_id,
                            ),
                            None => false,
                        };
                        if !cancelled {
                            self.complete_workspace_resource_failure(
                                &operation_id,
                                crate::locale::text(
                                    "The unstarted pane cancellation could not be verified; close was not committed.",
                                ),
                                cx,
                            );
                            return;
                        }
                    }
                    continue;
                }
                RestoreCloseAction::WaitForAcknowledgement => {
                    self.cancel_workspace_restore(pane_id);
                    self.status = Some(crate::locale::text(
                        "Terminal startup is being cancelled. Close will continue after its resource receipt arrives.",
                    ));
                    cx.notify();
                    return;
                }
                RestoreCloseAction::Reject => {
                    self.complete_workspace_resource_failure(
                        &operation_id,
                        crate::locale::text(
                            "A terminal is already in another lifecycle operation; close was not committed.",
                        ),
                        cx,
                    );
                    return;
                }
                RestoreCloseAction::CloseSession => {}
            }
            let Some(session_id) = session_id else {
                continue;
            };
            match self.workspace_runtime.begin_close(pane_id) {
                Ok(current) if current == session_id => {
                    sessions_to_close.push(SessionCloseRequest {
                        resource: WorkspaceCloseResource::Pane(pane_id.clone()),
                        session_id,
                        owner,
                    });
                }
                _ => {
                    let mut rollback_failed = false;
                    for started in &sessions_to_close {
                        if let WorkspaceCloseResource::Pane(started_pane) = &started.resource
                            && !matches!(
                                self.workspace_runtime
                                    .mark_close_failed(started_pane, &started.session_id),
                                Ok(true)
                            )
                        {
                            rollback_failed = true;
                        }
                    }
                    self.complete_workspace_resource_failure(
                        &operation_id,
                        if rollback_failed {
                            crate::locale::text(
                                "A terminal is in another lifecycle operation; close was not committed and some pane rollback state failed.",
                            )
                        } else {
                            crate::locale::text(
                                "A terminal is already in another lifecycle operation; close was not committed.",
                            )
                        },
                        cx,
                    );
                    return;
                }
            }
        }

        let orphan_ids = if remove_tab_layout_on_success {
            self.workspace_runtime
                .orphan_cleanup_for_tab(&tab_id)
                .map(|(session_id, _)| session_id.clone())
                .collect::<Vec<_>>()
        } else {
            pane_ids
                .iter()
                .flat_map(|pane_id| {
                    self.workspace_runtime
                        .orphan_cleanup_for_pane(pane_id)
                        .map(|(session_id, _)| session_id.clone())
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        };
        for session_id in orphan_ids {
            if !sessions_to_close
                .iter()
                .any(|request: &SessionCloseRequest| request.session_id == session_id)
            {
                let Some(orphan) = self.workspace_runtime.orphan_cleanup(&session_id) else {
                    continue;
                };
                let owner = CleanupOwnerSnapshot {
                    tab_id: orphan.tab_id.clone(),
                    pane_id: orphan.pane_id.clone(),
                    target: Some(orphan.target.clone()),
                    size: orphan.size,
                    snapshot: orphan.snapshot.clone(),
                    external_lease: orphan.external_lease.clone(),
                    transient: orphan.transient,
                };
                let generation = match self.workspace_runtime.begin_orphan_cleanup(
                    &session_id,
                    crate::locale::text(
                        "Closing a terminal resource detached from its workspace layout.",
                    ),
                ) {
                    Ok(generation) => generation,
                    Err(_) => continue,
                };
                sessions_to_close.push(SessionCloseRequest {
                    resource: WorkspaceCloseResource::Orphan { generation },
                    session_id,
                    owner,
                });
            }
        }

        let mut cancelled_work = QueueDropSummary::default();
        for request in &sessions_to_close {
            if matches!(request.resource, WorkspaceCloseResource::Orphan { .. }) {
                cancelled_work
                    .merge(self.cancel_workspace_session_input_for_close(&request.session_id, cx));
                if let Some(watcher) = self.session_watch_cancellations.remove(&request.session_id)
                {
                    watcher.cancel();
                }
                self.terminal_tools_runtime
                    .cancel_session(&request.session_id);
            }
        }
        self.refresh_workspace_orphan_cleanup(cx);

        if sessions_to_close.is_empty() {
            for pane_id in &pane_ids {
                if self
                    .workspace_runtime
                    .pane(pane_id)
                    .is_some_and(|pane| pane.session_id.is_none())
                    && self.workspace_runtime.remove_empty_pane(pane_id).is_err()
                {
                    self.complete_workspace_resource_failure(
                        &operation_id,
                        crate::locale::text(
                            "An empty pane is still owned by an asynchronous resource operation; close was not committed.",
                        ),
                        cx,
                    );
                    return;
                }
            }
            let result = self
                .workspace_controller
                .as_mut()
                .map(|controller| controller.complete_resource_operation(&operation_id, Ok(())));
            match result {
                Some(Ok(_)) => {
                    self.update_runtime_layout_after_close(&tab_id, remove_tab_layout_on_success);
                    if remove_tab_layout_on_success {
                        self.note_close_batch_tab_success(&tab_id);
                    }
                    self.refresh_workspace_views(cx);
                    self.refresh_workspace_orphan_cleanup(cx);
                    self.complete_close_survivor_focus(close_focus, cx);
                    self.complete_close_tab_focus(close_tab_focus, cx);
                    self.persist_workspace_snapshot(cx);
                    if let Some(pane_id) = pane_ids.first() {
                        self.replay_failed_split_close_after_success(pane_id, &operation_id, cx);
                    }
                    self.advance_workspace_tab_close_batch(cx);
                    self.maybe_close_empty_secondary(cx);
                }
                Some(Err(error)) => self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into()),
                None => {}
            }
            cx.notify();
            return;
        }

        let services = self.services.clone();
        let executor = services.executor.clone();
        let session_service = services.sessions.clone();
        let close_deadline = if remove_tab_layout_on_success {
            SessionDeadline::from_std(self.tab_close_deadline(&tab_id))
        } else {
            SessionDeadline::now() + DEFAULT_SESSION_CLOSE_BUDGET
        };
        let completion_targets = sessions_to_close.clone();
        let operation_id_for_task = operation_id.clone();
        let cancelled_work_for_task = cancelled_work;
        cx.spawn(async move |this, cx| {
            let close_results = executor
                .run(move |_cancellation| async move {
                    Ok(close_sessions_until(
                        sessions_to_close,
                        close_deadline,
                        move |session_id, deadline| {
                            let sessions = session_service.clone();
                            async move {
                                sessions
                                    .close_until(session_id, deadline)
                                    .await
                                    .map_err(|error| crate::locale::static_text(error.public_message()).to_owned())
                            }
                        },
                    )
                    .await)
                })
                .await;
            let close_results = match close_results {
                Ok(results) => results,
                Err(error) => completion_targets
                    .into_iter()
                    .map(|request| {
                        (request, Err(crate::locale::static_text(error.public_message()).to_owned()))
                    })
                    .collect(),
            };
            let _ = this.update(cx, |root, cx| {
                let current_operation = root
                    .workspace_controller
                    .as_ref()
                    .and_then(|controller| controller.pending_resource_operation())
                    .is_some_and(|pending| pending.operation_id() == operation_id_for_task);
                if !current_operation {
                    for (request, result) in close_results {
                        let WorkspaceCloseResource::Orphan { generation } = request.resource
                        else {
                            continue;
                        };
                        root.apply_workspace_orphan_cleanup_result(
                            &request.session_id,
                            generation,
                            result,
                            cx,
                        );
                    }
                    root.refresh_workspace_orphan_cleanup(cx);
                    cx.notify();
                    return;
                }
                let mut failures: Vec<String> = Vec::new();
                let mut cancelled_work = cancelled_work_for_task;
                let mut invisible_close_handed_to_orphan = false;
                for (request, result) in close_results {
                    let session_id = request.session_id;
                    match result {
                        Ok(()) => {
                            cancelled_work.merge(
                                root.cancel_workspace_session_input_for_close(&session_id, cx),
                            );
                            if let Some(watcher) =
                                root.session_watch_cancellations.remove(&session_id)
                            {
                                watcher.cancel();
                            }
                            root.terminal_tools_runtime
                                .cancel_session(&session_id);
                            let removed = match request.resource {
                                WorkspaceCloseResource::Pane(pane_id) => {
                                    let removed = matches!(
                                        root.workspace_runtime
                                            .remove_closed_session(&pane_id, &session_id),
                                        Ok(true)
                                    );
                                    if removed {
                                        root.mark_container_exec_target_dirty(&pane_id, cx);
                                    }
                                    removed
                                }
                                WorkspaceCloseResource::Orphan { generation } => {
                                    match root.apply_workspace_orphan_cleanup_result(
                                        &session_id,
                                        generation,
                                        Ok(()),
                                        cx,
                                    ) {
                                        OrphanCleanupCompletion::Removed => continue,
                                        OrphanCleanupCompletion::Retryable
                                        | OrphanCleanupCompletion::Stale => false,
                                    }
                                }
                            };
                            if removed {
                                if let Some(tools) = root.workspace_tools.remove(&session_id) {
                                    root.terminal_tools_runtime.cancel_source(tools.entity_id());
                                }
                                root.workspace_tool_subscriptions.remove(&session_id);
                                root.refresh_recordings_panel(cx);
                            } else {
                                failures.push(crate::locale::text(
                                    "The terminal closed, but its pane runtime could not be cleared.",
                                ).to_string());
                            }
                        }
                        Err(message) => {
                            let visible = SharedString::from(message);
                            match request.resource {
                                WorkspaceCloseResource::Pane(pane_id) => {
                                    let pane_retains_session = root
                                        .workspace_runtime
                                        .pane(&pane_id)
                                        .is_some_and(|pane| {
                                            pane.session_id.as_ref() == Some(&session_id)
                                        });
                                    if pane_retains_session {
                                        let marked = root
                                            .workspace_runtime
                                            .mark_close_failed(&pane_id, &session_id);
                                        let pane_in_committed_layout = root
                                            .workspace_controller
                                            .as_ref()
                                            .is_some_and(|controller| {
                                                controller.snapshot().terminal_tabs.iter().any(|tab| {
                                                    tab.terminal_layout()
                                                        .is_some_and(|layout| layout.contains_pane(&pane_id))
                                                })
                                            });
                                        if matches!(marked, Ok(true))
                                            && !remove_tab_layout_on_success
                                            && !pane_in_committed_layout
                                        {
                                            let orphan_status = crate::locale::text(
                                                "Close failed; the terminal was retained for cleanup. Retry it from the cleanup panel.",
                                            );
                                            if let Ok(orphan_session) = root
                                                .workspace_runtime
                                                .move_close_failed_pane_to_orphan_cleanup(
                                                    &pane_id,
                                                    orphan_status.clone(),
                                                )
                                            {
                                                cancelled_work.merge(
                                                    root.cancel_workspace_session_input_for_close(
                                                        &orphan_session,
                                                        cx,
                                                    ),
                                                );
                                                if let Some(watcher) = root
                                                    .session_watch_cancellations
                                                    .remove(&orphan_session)
                                                {
                                                    watcher.cancel();
                                                }
                                                root.terminal_tools_runtime
                                                    .cancel_session(&orphan_session);
                                                root.discard_invisible_failed_close_pending(
                                                    &operation_id_for_task,
                                                    &pane_id,
                                                );
                                                root.mark_container_exec_target_dirty(&pane_id, cx);
                                                root.status = Some(orphan_status);
                                                root.refresh_workspace_views(cx);
                                                root.refresh_workspace_orphan_cleanup(cx);
                                                invisible_close_handed_to_orphan = true;
                                                continue;
                                            }
                                        }
                                        let retry_message = SharedString::from(format!(
                                            "{visible}{}",
                                            crate::locale::text(
                                                "; close this tab again to retry.",
                                            )
                                        ));
                                        let status_set = root
                                            .workspace_runtime
                                            .set_status(&pane_id, Some(retry_message));
                                        if !matches!(marked, Ok(true)) || status_set.is_err() {
                                            root.status = Some(crate::locale::text(
                                                "Terminal close failed and the original pane retains its session, but retry state could not be fully updated.",
                                            ));
                                        }
                                    } else if let Some(target) = request.owner.target.clone() {
                                        let retained = root.workspace_runtime.retain_orphan_cleanup(
                                            OrphanCleanupInput {
                                                tab_id: request.owner.tab_id.clone(),
                                                pane_id: request.owner.pane_id.clone(),
                                                session_id: session_id.clone(),
                                                target,
                                                size: request.owner.size,
                                                snapshot: request.owner.snapshot.clone(),
                                                status: visible.clone(),
                                                external_lease: request.owner.external_lease.clone(),
                                                transient: request.owner.transient,
                                            },
                                        );
                                        let cleanup_owner_still_exists = root
                                            .workspace_runtime
                                            .orphan_cleanup(&session_id)
                                            .is_some()
                                            || root.workspace_runtime.panes().any(
                                                |(_, pane)| {
                                                    pane.session_id.as_ref() == Some(&session_id)
                                                },
                                            );
                                        if retained.is_err() && !cleanup_owner_still_exists {
                                            failures.push(crate::locale::text(
                                                "Terminal close failed and its original resource owner could not be restored; the workspace close was not committed.",
                                            ).to_string());
                                        }
                                    } else {
                                        failures.push(crate::locale::text(
                                            "Terminal close failed and its pane has no target metadata for cleanup recovery.",
                                        ).to_string());
                                    }
                                }
                                WorkspaceCloseResource::Orphan { generation } => {
                                    if root.apply_workspace_orphan_cleanup_result(
                                        &session_id,
                                        generation,
                                        Err(visible.to_string()),
                                        cx,
                                    ) == OrphanCleanupCompletion::Stale
                                    {
                                        failures.push(crate::locale::text(
                                            "Terminal close failed after its cleanup owner changed; the resource remains pending review.",
                                        ).to_string());
                                    }
                                }
                            }
                            failures.push(visible.to_string());
                        }
                    }
                }
                if invisible_close_handed_to_orphan {
                    root.refresh_workspace_orphan_cleanup(cx);
                    cx.notify();
                    return;
                }
                if !failures.is_empty() {
                    let operation_result = root
                        .workspace_controller
                        .as_mut()
                        .map(|controller| {
                            controller.complete_resource_operation(
                                &operation_id_for_task,
                                Err(WorkspaceRestoreFailure::ResourceFailure),
                            )
                        });
                    if let Some(Err(error)) = operation_result {
                        failures.push(crate::locale::static_text(error.public_message()).to_owned());
                    }
                    let mut message = failures.join(" · ");
                    if cancelled_work.commands > 0 {
                        message.push_str(&format!(
                            "; {} unsent items were cancelled while closing ({} inputs, {} bytes).",
                            cancelled_work.commands,
                            cancelled_work.input_events,
                            cancelled_work.input_bytes,
                        ));
                    }
                    if let Some(remaining) = root
                        .workspace_controller
                        .as_ref()
                        .and_then(|controller| controller.pending_close_batch_remaining_count())
                    {
                        message.push_str(&crate::locale::text(
                            format!(
                                " Batch close stopped with {remaining} targets retained; run the same close action again to retry the remaining targets."
                            ),
                        ));
                    }
                    if root
                        .workspace_controller
                        .as_ref()
                        .and_then(|controller| controller.pending_resource_operation())
                        .is_some_and(|operation| {
                            matches!(operation, WorkspaceResourceOperation::ClosePane { .. })
                        })
                    {
                        message.push_str(&crate::locale::text(
                            " Close this tab again to retry.",
                        ));
                    }
                    root.status = Some(SharedString::from(message));
                    root.refresh_workspace_views(cx);
                    root.refresh_workspace_orphan_cleanup(cx);
                    cx.notify();
                    return;
                }

                let mut removal_error = None;
                for pane_id in &pane_ids {
                    if root.workspace_runtime.pane(pane_id).is_some_and(|pane| pane.session_id.is_none()) {
                        root.cancel_workspace_restore(pane_id);
                        if root.workspace_runtime.remove_empty_pane(pane_id).is_err() {
                            removal_error = Some(crate::locale::text(
                                "An empty pane could not be removed from runtime state.",
                            ));
                            break;
                        }
                    }
                }
                if let Some(error) = removal_error {
                    root.complete_workspace_resource_failure(&operation_id_for_task, error, cx);
                    return;
                }

                let result = root
                    .workspace_controller
                    .as_mut()
                    .map(|controller| {
                        controller.complete_resource_operation(&operation_id_for_task, Ok(()))
                    });
                match result {
                    Some(Ok(_)) => {
                        root.update_runtime_layout_after_close(
                            &tab_id,
                            remove_tab_layout_on_success,
                        );
                        if remove_tab_layout_on_success {
                            root.note_close_batch_tab_success(&tab_id);
                        }
                        root.status = (cancelled_work.commands > 0).then(|| {
                            SharedString::from(format!(
                                "The terminal is closed; {} unsent items were cancelled ({} inputs, {} bytes).",
                                cancelled_work.commands,
                                cancelled_work.input_events,
                                cancelled_work.input_bytes,
                            ))
                        });
                        root.refresh_workspace_views(cx);
                        root.refresh_workspace_orphan_cleanup(cx);
                        root.complete_close_survivor_focus(close_focus, cx);
                        root.complete_close_tab_focus(close_tab_focus, cx);
                        root.persist_workspace_snapshot(cx);
                        if let Some(pane_id) = pane_ids.first() {
                            root.replay_failed_split_close_after_success(
                                pane_id,
                                &operation_id_for_task,
                                cx,
                            );
                        }
                        root.advance_workspace_tab_close_batch(cx);
                        root.maybe_close_empty_secondary(cx);
                    }
                    Some(Err(error)) => {
                        root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                        root.refresh_workspace_views(cx);
                    }
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn begin_workspace_file_tab_close(
        &mut self,
        operation_id: String,
        tab: WorkspaceSessionTab,
        cx: &mut Context<RootView>,
    ) {
        let tab_id = tab.id().clone();
        if !self.prepare_transfer_panes_for_close(std::slice::from_ref(&tab_id), cx) {
            self.complete_workspace_resource_failure(
                &operation_id,
                crate::locale::text(
                    "Transfer tasks are being queued. Wait for the result and retry closing.",
                ),
                cx,
            );
            return;
        }
        if matches!(tab, WorkspaceSessionTab::FileWorkspace { .. }) {
            let endpoints = self.workspace_files.host_document_endpoints(&tab_id);
            if let Some(editor) = self.file_editor_workspace.clone() {
                editor.update(cx, |editor, cx| {
                    editor.request_workspace_group_close(operation_id, endpoints, cx)
                });
            } else {
                self.close_guarded_nonterminal_tab(operation_id, tab_id, cx);
            }
            return;
        }
        let endpoint = self.workspace_files.file_endpoint(&tab_id);
        let needs_editor_guard = matches!(&tab, WorkspaceSessionTab::WorkspaceFile { .. })
            && endpoint.as_ref().is_some_and(|endpoint| {
                !self
                    .workspace_files
                    .has_other_workspace_file_endpoint(&tab_id, endpoint)
                    && self.file_editor_workspace.as_ref().is_some_and(|editor| {
                        editor
                            .read(cx)
                            .workspace_projection()
                            .tabs
                            .iter()
                            .any(|file| &file.endpoint == endpoint)
                    })
            });
        if needs_editor_guard
            && let (Some(endpoint), Some(editor)) = (endpoint, self.file_editor_workspace.clone())
        {
            editor.update(cx, |workspace, cx| {
                workspace.request_workspace_close(endpoint.clone(), operation_id.clone(), cx);
            });
            return;
        }
        self.close_guarded_nonterminal_tab(operation_id, tab_id, cx);
    }

    pub(super) fn handle_workspace_file_close_result(
        &mut self,
        operation_id: String,
        endpoint: FileEndpoint,
        closed: bool,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) {
        let pending = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .cloned();
        let Some(WorkspaceResourceOperation::CloseTab {
            operation_id: pending_id,
            tab,
            ..
        }) = pending
        else {
            return;
        };
        if pending_id != operation_id
            || !matches!(tab.as_ref(), WorkspaceSessionTab::WorkspaceFile { .. })
            || self.workspace_files.file_endpoint(tab.id()).as_ref() != Some(&endpoint)
        {
            return;
        }
        if !closed {
            self.tab_close_deadlines.remove(tab.id());
            if let Some(controller) = self.workspace_controller.as_mut() {
                cancel_unclosed_file_tab_operation(controller, &operation_id, tab.id());
            }
            self.pending_close_batch_focus = None;
            self.sftp_workbench_close_after_batch = None;
            self.preferences_close_after_batch = None;
            self.status = Some(crate::locale::text(
                "File tab close was cancelled or did not complete; the workspace tab was kept.",
            ));
            self.refresh_workspace_views(cx);
            cx.notify();
            return;
        }
        let was_active = self.nonterminal_workspace_tab_is_visible(tab.id());
        self.close_guarded_nonterminal_tab(operation_id, tab.id().clone(), cx);
        if was_active {
            self.activate_current_workspace_surface_after_close(window, cx);
        }
    }

    pub(super) fn handle_workspace_file_group_close_result(
        &mut self,
        operation_id: String,
        closed: bool,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) {
        let pending = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .cloned();
        let Some(WorkspaceResourceOperation::CloseTab {
            operation_id: current,
            tab,
            ..
        }) = pending
        else {
            return;
        };
        if current != operation_id
            || !matches!(tab.as_ref(), WorkspaceSessionTab::FileWorkspace { .. })
        {
            return;
        }
        if !closed {
            self.tab_close_deadlines.remove(tab.id());
            if let Some(controller) = self.workspace_controller.as_mut() {
                cancel_unclosed_file_tab_operation(controller, &operation_id, tab.id());
            }
            self.pending_close_batch_focus = None;
            self.sftp_workbench_close_after_batch = None;
            self.preferences_close_after_batch = None;
            self.status = Some(crate::locale::text(
                "Closing the file workspace was cancelled or did not complete. Its contents were kept.",
            ));
            self.refresh_workspace_views(cx);
            cx.notify();
            return;
        }
        let visible = self.nonterminal_workspace_tab_is_visible(tab.id());
        self.close_guarded_nonterminal_tab(operation_id, tab.id().clone(), cx);
        if visible {
            self.activate_current_workspace_surface_after_close(window, cx);
        }
    }

    fn has_recorded_workspace_restore_admission(&self, pane_id: &PaneId) -> bool {
        self.workspace_restore_generations.contains_key(pane_id)
            || self.workspace_restore_cancellations.contains_key(pane_id)
    }

    pub(super) fn cancel_unadmitted_workspace_split(
        &mut self,
        preview: &SplitCandidatePreview,
        cx: &mut Context<RootView>,
    ) -> bool {
        let preview_is_current = self
            .pending_workspace_split_preview(cx)
            .is_some_and(|(current, _, _)| current == *preview);
        if !preview_is_current {
            return false;
        }
        let Some(owner) = self.workspace_resource_operations.get(&preview.pane_id) else {
            return false;
        };
        if owner.operation_id() != preview.operation_id {
            return false;
        }
        let pane_phase = self
            .workspace_runtime
            .pane(&preview.pane_id)
            .filter(|pane| pane.tab_id == preview.tab_id && pane.session_id.is_none())
            .map(|pane| pane.phase);
        let pane_is_empty_candidate = matches!(
            pane_phase,
            Some(RuntimePanePhase::RestorePending | RuntimePanePhase::RestoreFailed)
        );
        let has_no_resources = self
            .workspace_runtime
            .has_no_session_or_orphan(&preview.pane_id);
        let completed_failure =
            pane_phase == Some(RuntimePanePhase::RestoreFailed) && has_no_resources;
        if owner.split_measurement_started() && !completed_failure {
            self.status = Some(crate::locale::text(
                "Split restoration has started and its in-flight resource operation cannot be cancelled.",
            ));
            cx.notify();
            return true;
        }
        if owner.cancel_requested() || owner.deferred_close.is_some() {
            self.status = Some(crate::locale::text(
                "A close operation already owns this split; wait for its cleanup receipt.",
            ));
            cx.notify();
            return true;
        }
        if !pane_is_empty_candidate || !has_no_resources {
            self.status = Some(crate::locale::text(
                "Split resources are restoring or cleaning up and cannot be discarded; wait for their status receipt.",
            ));
            cx.notify();
            return true;
        }

        self.cancel_workspace_restore(&preview.pane_id);
        if !matches!(
            self.workspace_runtime.remove_empty_pane(&preview.pane_id),
            Ok(true)
        ) {
            self.status = Some(crate::locale::text(
                "The candidate pane is still owned by runtime state and was not cancelled; retry or inspect the workspace state.",
            ));
            cx.notify();
            return true;
        }
        let discarded = self
            .workspace_controller
            .as_mut()
            .is_some_and(|controller| controller.discard_pending_resource_operation());
        if !discarded {
            self.status = Some(crate::locale::text(
                "The candidate pane was cleared, but the controller operation changed; refresh the workspace to reconcile it.",
            ));
            self.refresh_workspace_views(cx);
            cx.notify();
            return true;
        }
        self.workspace_resource_operations.remove(&preview.pane_id);
        self.discard_split_batch_for_pane(&preview.pane_id, cx);
        self.status = Some(crate::locale::text(
            "The new split was cancelled; the original terminal is unchanged.",
        ));
        self.refresh_workspace_views(cx);
        self.refresh_workspace_orphan_cleanup(cx);
        cx.notify();
        true
    }

    fn failed_split_candidate_without_resources(&self, pane_id: &PaneId) -> bool {
        self.workspace_runtime.pane(pane_id).is_some_and(|pane| {
            pane.phase == RuntimePanePhase::RestoreFailed && pane.session_id.is_none()
        }) && self.workspace_runtime.has_no_session_or_orphan(pane_id)
    }

    pub(super) fn fail_workspace_split_after_ready(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        reason: SharedString,
        cx: &mut Context<RootView>,
    ) -> bool {
        if let Some(controller) = self.workspace_controller.as_mut() {
            controller.fail_pending_create_pane(
                tab_id,
                pane_id,
                WorkspaceRestoreFailure::ResourceFailure,
            );
        }
        let batch_aborted = self.abort_split_batch_for_pane(pane_id, Some(reason), cx);
        self.refresh_workspace_views(cx);
        cx.notify();
        batch_aborted
    }

    pub(super) fn discard_unresourced_failed_split_candidate(
        &mut self,
        cx: &mut Context<RootView>,
    ) -> bool {
        let Some((operation_id, tab_id, pane_id)) = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.retry_pending_resource_operation())
            .and_then(|operation| match operation {
                WorkspaceResourceOperation::CreatePane {
                    operation_id,
                    tab_id,
                    pane,
                    ..
                } => Some((operation_id, tab_id, pane.id)),
                WorkspaceResourceOperation::ClosePane { .. }
                | WorkspaceResourceOperation::CloseTab { .. } => None,
            })
        else {
            return false;
        };
        if !self.workspace_runtime.has_no_session_or_orphan(&pane_id) {
            return false;
        }
        if let Some(entry) = self.workspace_resource_operations.get(&pane_id) {
            if entry.operation_id() != operation_id || entry.cancel_requested() {
                return false;
            }
        }
        let mut failed_candidate_status = None;
        let pane_is_failed_candidate = match self.workspace_runtime.pane(&pane_id) {
            None => false,
            Some(pane)
                if pane.tab_id == tab_id && pane.phase == RuntimePanePhase::RestoreFailed =>
            {
                failed_candidate_status = pane.status.clone();
                true
            }
            Some(_) => return false,
        };

        self.cancel_workspace_restore(&pane_id);
        if pane_is_failed_candidate
            && !matches!(self.workspace_runtime.remove_empty_pane(&pane_id), Ok(true))
        {
            return false;
        }
        let discarded = self
            .workspace_controller
            .as_mut()
            .is_some_and(|controller| {
                controller.discard_pending_resource_operation_if(&operation_id);
                controller.pending_resource_operation().is_none()
            });
        if !discarded {
            return false;
        }
        if self
            .workspace_resource_operations
            .get(&pane_id)
            .is_some_and(|entry| entry.operation_id() == operation_id)
        {
            self.workspace_resource_operations.remove(&pane_id);
        }
        self.discard_split_batch_for_pane(&pane_id, cx);
        self.clear_discarded_split_status(failed_candidate_status.as_ref());
        self.refresh_workspace_views(cx);
        cx.notify();
        true
    }

    fn clear_discarded_split_status(&mut self, candidate_status: Option<&SharedString>) {
        let abort_status = self.split_batch_abort_status.take();
        let matches = self.status.as_ref().is_some_and(|status| {
            candidate_status.is_some_and(|candidate| candidate == status)
                || abort_status.as_ref().is_some_and(|abort| abort == status)
                || is_split_creation_status(status.as_ref())
        });
        if matches {
            self.status = None;
        }
    }

    pub(super) fn retry_failed_close_pane_for_target(
        &self,
        tab_id: &TabId,
        pane_id: &PaneId,
    ) -> Option<WorkspaceResourceOperation> {
        self.workspace_controller
            .as_ref()
            .and_then(|controller| controller.retry_pending_resource_operation())
            .filter(|operation| {
                matches!(
                    operation,
                    WorkspaceResourceOperation::ClosePane {
                        tab_id: pending_tab,
                        pane_id: pending_pane,
                        ..
                    } if pending_tab == tab_id && pending_pane == pane_id
                )
            })
    }

    fn retain_failed_close_tab_intent(
        &mut self,
        operation: &WorkspaceResourceOperation,
        close_tab_focus: Option<CloseTabFocusIntent>,
    ) -> bool {
        let WorkspaceResourceOperation::ClosePane {
            operation_id,
            tab_id,
            pane_id,
        } = operation
        else {
            return false;
        };
        self.workspace_resource_operations
            .entry(pane_id.clone())
            .or_insert_with(|| WorkspaceResourceOperationEntry::new(operation_id.clone()))
            .retain_tab_close_after_failed_pane(operation_id, tab_id, close_tab_focus)
    }

    fn discard_invisible_failed_close_pending(&mut self, operation_id: &str, pane_id: &PaneId) {
        let discarded = self
            .workspace_controller
            .as_mut()
            .is_some_and(|controller| {
                controller.discard_pending_resource_operation_if(operation_id);
                controller.pending_resource_operation().is_none()
            });
        if self
            .workspace_resource_operations
            .get(pane_id)
            .is_some_and(|entry| entry.operation_id() == operation_id)
        {
            self.workspace_resource_operations.remove(pane_id);
        }
        if discarded {
            self.pending_close_tab_confirmation_focus = None;
            self.pending_close_batch_focus = None;
        }
    }

    pub(super) fn keep_failed_close_operation(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        keep_tab: bool,
        cx: &mut Context<RootView>,
    ) -> bool {
        let Some(operation) = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .cloned()
        else {
            return false;
        };
        let (operation_id, retained_panes) = match (&operation, keep_tab) {
            (
                WorkspaceResourceOperation::ClosePane {
                    operation_id,
                    tab_id: pending_tab,
                    pane_id: pending_pane,
                },
                false,
            ) if pending_tab == tab_id && pending_pane == pane_id => {
                (operation_id.clone(), vec![pane_id.clone()])
            }
            (
                WorkspaceResourceOperation::CloseTab {
                    operation_id,
                    tab_id: pending_tab,
                    pane_ids,
                    ..
                },
                true,
            ) if pending_tab == tab_id && pane_ids.contains(pane_id) => {
                (operation_id.clone(), pane_ids.clone())
            }
            _ => return false,
        };
        let failed_receipt_arrived = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.retry_pending_resource_operation())
            .is_some_and(|failed| failed.operation_id() == operation_id);
        if !failed_receipt_arrived {
            self.status = Some(crate::locale::text(
                "Close is still waiting for its resource receipt and cannot be kept yet; wait for the close result.",
            ));
            cx.notify();
            return false;
        }
        let all_targets_keepable = retained_panes.iter().all(|retained_pane| {
            self.workspace_runtime
                .pane(retained_pane)
                .is_none_or(|pane| {
                    pane.phase == RuntimePanePhase::CloseFailed
                        || (pane.session_id.is_none() && pane.phase != RuntimePanePhase::Closing)
                })
        });
        if !all_targets_keepable {
            self.status = Some(crate::locale::text(
                "Close is still in progress and the terminal cannot be kept yet; wait for the resource receipt.",
            ));
            cx.notify();
            return false;
        }
        let discarded = self
            .workspace_controller
            .as_mut()
            .is_some_and(|controller| {
                controller.discard_pending_resource_operation_if(&operation_id);
                controller.pending_resource_operation().is_none()
            });
        if !discarded {
            return false;
        }
        for retained_pane in retained_panes {
            if self
                .workspace_resource_operations
                .get(&retained_pane)
                .is_some_and(|entry| entry.operation_id() == operation_id)
            {
                self.workspace_resource_operations.remove(&retained_pane);
            }
            if self
                .workspace_runtime
                .keep_close_failed_pane(&retained_pane)
            {
                self.restore_kept_workspace_pane_input(tab_id, &retained_pane, cx);
            }
        }
        self.pending_close_tab_confirmation_focus = None;
        self.pending_close_batch_focus = None;
        self.sftp_workbench_close_after_batch = None;
        self.preferences_close_after_batch = None;
        self.status = Some(if keep_tab {
            crate::locale::text(
                "The tab and its terminals were kept; the close action was abandoned.",
            )
        } else {
            crate::locale::text("The terminal was kept; the close action was abandoned.")
        });
        self.refresh_workspace_views(cx);
        self.refresh_workspace_orphan_cleanup(cx);
        cx.notify();
        true
    }

    fn failed_split_pending_matches(
        &self,
        operation_id: &str,
        tab_id: &TabId,
        pane_id: &PaneId,
    ) -> bool {
        self.workspace_controller
            .as_ref()
            .and_then(|controller| controller.retry_pending_resource_operation())
            .is_some_and(|operation| {
                matches!(
                    operation,
                    WorkspaceResourceOperation::CreatePane {
                        operation_id: pending_id,
                        tab_id: pending_tab,
                        pane,
                        ..
                    } if pending_id == operation_id
                        && pending_tab == *tab_id
                        && pane.id == *pane_id
                )
            })
    }

    fn abandon_failed_split_with_resources(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        operation_id: &str,
        cx: &mut Context<RootView>,
    ) -> bool {
        let pending_matches = self.failed_split_pending_matches(operation_id, tab_id, pane_id);
        let entry_matches = self
            .workspace_resource_operations
            .get(pane_id)
            .is_some_and(|entry| entry.operation_id() == operation_id && entry.cancel_requested());
        if !pending_matches || !entry_matches {
            return false;
        }
        let Some((intent, close_focus, close_tab_focus)) = self
            .workspace_resource_operations
            .get_mut(pane_id)
            .and_then(|entry| {
                entry.take_deferred_close_after_cleanup_with_focus(operation_id, true)
            })
        else {
            return false;
        };
        let Some(operation) = self.workspace_controller.as_mut().and_then(|controller| {
            controller.replace_failed_create_pane_with_close(tab_id, pane_id, operation_id)
        }) else {
            self.workspace_resource_operations.insert(
                pane_id.clone(),
                WorkspaceResourceOperationEntry::new_deferred_close(
                    operation_id.to_owned(),
                    intent,
                    close_focus,
                    close_tab_focus,
                ),
            );
            return false;
        };
        self.workspace_resource_operations.insert(
            pane_id.clone(),
            WorkspaceResourceOperationEntry::new_deferred_close(
                operation.operation_id().to_owned(),
                intent,
                close_focus,
                close_tab_focus,
            ),
        );
        self.apply_workspace_resource_operation_with_focus(operation, None, None, cx);
        true
    }

    fn replay_failed_split_close_after_success(
        &mut self,
        pane_id: &PaneId,
        operation_id: &str,
        cx: &mut Context<RootView>,
    ) {
        let Some((intent, close_focus, close_tab_focus)) = self
            .workspace_resource_operations
            .get_mut(pane_id)
            .and_then(|entry| {
                entry.take_deferred_close_after_cleanup_with_focus(operation_id, true)
            })
        else {
            return;
        };
        self.workspace_resource_operations.remove(pane_id);
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(window_handle, move |_, window, app| {
                let _ = this.update(app, |root, cx| {
                    root.replay_deferred_workspace_close(
                        intent,
                        close_focus,
                        close_tab_focus,
                        window,
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    pub(super) fn defer_workspace_split_close_intent(
        &mut self,
        intent: WorkspaceDeferredCloseIntent,
        close_confirmed: bool,
        keyboard_close_focus: Option<&FocusHandle>,
        tab_close_focus_override: Option<Option<CloseTabFocusIntent>>,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) -> bool {
        let pending = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .and_then(|operation| match operation {
                WorkspaceResourceOperation::CreatePane {
                    operation_id,
                    tab_id,
                    source_pane_id,
                    pane,
                    ..
                } => Some((
                    operation_id.clone(),
                    tab_id.clone(),
                    source_pane_id.clone(),
                    pane.id.clone(),
                )),
                WorkspaceResourceOperation::ClosePane { .. }
                | WorkspaceResourceOperation::CloseTab { .. } => None,
            });
        let Some((operation_id, split_tab_id, source_pane_id, split_pane_id)) = pending else {
            return false;
        };
        if intent.targets_split(&split_tab_id, &source_pane_id, &split_pane_id) {
            self.discard_split_batch_for_pane(&source_pane_id, cx);
        }
        if !intent.targets_split(&split_tab_id, &source_pane_id, &split_pane_id) {
            self.status = Some(crate::locale::text(
                "A split is being created. This close was not applied and did not cancel it; retry when it finishes.",
            ));
            cx.notify();
            return true;
        }
        let Some(entry) = self.workspace_resource_operations.get(&split_pane_id) else {
            self.status = Some(crate::locale::text(
                "The split operation record could not be verified. Resources were not cancelled; retry close later.",
            ));
            cx.notify();
            return true;
        };
        if entry.operation_id() != operation_id.as_str() {
            self.status = Some(crate::locale::text(
                "The split operation generation could not be verified. Resources were not cancelled; retry close later.",
            ));
            cx.notify();
            return true;
        }
        if !close_confirmed {
            if entry.cancel_requested() {
                self.status = Some(crate::locale::text(
                    "A close is already waiting for split cleanup; finish it before requesting another close.",
                ));
                cx.notify();
                return true;
            }
            return false;
        }
        let capture_first_source = entry.deferred_close.is_none();
        let close_focus = match &intent {
            WorkspaceDeferredCloseIntent::Pane { tab_id, pane_id } if capture_first_source => self
                .capture_close_survivor_focus_for_pane(
                    tab_id,
                    pane_id,
                    keyboard_close_focus,
                    window,
                    cx,
                ),
            _ => None,
        };
        let close_tab_focus = match &intent {
            WorkspaceDeferredCloseIntent::Tab { tab_id } if capture_first_source => {
                tab_close_focus_override
                    .unwrap_or_else(|| self.capture_close_tab_focus_for_tab(tab_id, window, cx))
            }
            _ => None,
        };
        let Some(entry) = self.workspace_resource_operations.get_mut(&split_pane_id) else {
            return false;
        };
        let measurement_started = entry.split_measurement_started();
        match entry.defer_close_with_focus_tickets(intent, close_focus, close_tab_focus) {
            WorkspaceDeferredCloseRequest::AlreadyPending => {
                self.status = Some(crate::locale::text(
                    "A close request is already waiting for split cleanup; finish that request first.",
                ));
                cx.notify();
            }
            WorkspaceDeferredCloseRequest::Duplicate => {}
            WorkspaceDeferredCloseRequest::Stored if measurement_started => {
                self.cancel_workspace_restore(&split_pane_id);
                if self.failed_split_candidate_without_resources(&split_pane_id) {
                    self.finalize_cancelled_workspace_split_after_cleanup(
                        &split_tab_id,
                        &split_pane_id,
                        &operation_id,
                        window,
                        cx,
                    );
                } else if self.failed_split_pending_matches(
                    &operation_id,
                    &split_tab_id,
                    &split_pane_id,
                ) {
                    if !self.abandon_failed_split_with_resources(
                        &split_tab_id,
                        &split_pane_id,
                        &operation_id,
                        cx,
                    ) {
                        self.status = Some(crate::locale::text(
                            "Split resource ownership or close state could not be verified; the record was retained. Retry close shortly.",
                        ));
                        self.refresh_workspace_views(cx);
                        cx.notify();
                    }
                } else {
                    self.status = Some(crate::locale::text(
                        "Cancelling split creation; close will continue after its cleanup receipt.",
                    ));
                    self.refresh_workspace_views(cx);
                    cx.notify();
                }
            }
            WorkspaceDeferredCloseRequest::Stored => {
                self.cancel_workspace_restore(&split_pane_id);
                self.finalize_cancelled_workspace_split_after_cleanup(
                    &split_tab_id,
                    &split_pane_id,
                    &operation_id,
                    window,
                    cx,
                );
            }
        }
        true
    }

    fn finalize_cancelled_workspace_split_after_cleanup(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        operation_id: &str,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) {
        let pending_matches = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .is_some_and(|operation| {
                matches!(
                    operation,
                    WorkspaceResourceOperation::CreatePane {
                        operation_id: pending_id,
                        tab_id: pending_tab,
                        pane,
                        ..
                    } if pending_id.as_str() == operation_id
                        && pending_tab == tab_id
                        && pane.id == *pane_id
                )
            });
        let Some(entry) = self.workspace_resource_operations.get(pane_id) else {
            return;
        };
        if !pending_matches || entry.operation_id() != operation_id || !entry.cancel_requested() {
            return;
        }
        if !self.workspace_runtime.has_no_session_or_orphan(pane_id) {
            self.status = Some(crate::locale::text(
                "Split resources still need cleanup; the original close will continue after confirmation.",
            ));
            cx.notify();
            return;
        }
        if self.workspace_runtime.pane(pane_id).is_some()
            && !matches!(self.workspace_runtime.remove_empty_pane(pane_id), Ok(true))
        {
            self.status = Some(crate::locale::text(
                "Split cancellation was acknowledged, but its empty pane could not be safely removed.",
            ));
            cx.notify();
            return;
        }
        if !self
            .workspace_controller
            .as_mut()
            .is_some_and(|controller| controller.discard_pending_resource_operation())
        {
            self.status = Some(crate::locale::text(
                "The split cancellation receipt did not match the current controller operation; its record was retained.",
            ));
            cx.notify();
            return;
        }
        let deferred_close = self
            .workspace_resource_operations
            .get_mut(pane_id)
            .and_then(|entry| {
                entry.take_deferred_close_after_cleanup_with_focus(operation_id, true)
            });
        self.workspace_resource_operations.remove(pane_id);
        if self
            .status
            .as_ref()
            .is_some_and(|status| is_split_creation_status(status.as_ref()))
        {
            self.status = None;
        }
        self.refresh_workspace_views(cx);
        if let Some((intent, close_focus, close_tab_focus)) = deferred_close {
            self.replay_deferred_workspace_close(intent, close_focus, close_tab_focus, window, cx);
        }
        cx.notify();
    }

    fn replay_deferred_workspace_close(
        &mut self,
        intent: WorkspaceDeferredCloseIntent,
        close_focus: Option<CloseSurvivorFocusIntent>,
        close_tab_focus: Option<CloseTabFocusIntent>,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) {
        match intent {
            WorkspaceDeferredCloseIntent::Pane { tab_id, pane_id } => {
                let layout = self.workspace_controller.as_ref().and_then(|controller| {
                    controller
                        .snapshot()
                        .terminal_tabs
                        .iter()
                        .find(|tab| tab.id() == &tab_id)
                        .and_then(WorkspaceSessionTab::terminal_layout)
                });
                if !is_last_committed_workspace_pane(layout, &pane_id) {
                    if is_removed_uncommitted_workspace_pane(
                        layout,
                        self.workspace_runtime.pane(&pane_id).is_some(),
                        &pane_id,
                    ) {
                        self.complete_close_survivor_focus(close_focus, cx);
                        return;
                    }
                    let result = self.workspace_controller.as_mut().map(|controller| {
                        controller.apply_pane_event(
                            &tab_id,
                            crate::features::workspace_panes::WorkspacePaneEvent::Close(pane_id),
                        )
                    });
                    match result {
                        Some(Ok(WorkspaceControllerEffect::ResourceOperation(operation))) => {
                            self.handle_workspace_resource_operation_with_focus(
                                operation,
                                close_focus,
                                None,
                                cx,
                            );
                        }
                        Some(Err(error)) => {
                            self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                            cx.notify();
                        }
                        _ => {}
                    }
                    return;
                }
                self.handle_workspace_render_event(
                    super::workspace_render::WorkspaceRenderEvent::Pane {
                        tab_id,
                        event: crate::features::workspace_panes::WorkspacePaneEvent::Close(pane_id),
                    },
                    window,
                    cx,
                );
            }
            WorkspaceDeferredCloseIntent::Tab { tab_id } => {
                let result = self
                    .workspace_controller
                    .as_mut()
                    .map(|controller| controller.apply_tab_event(WorkspaceTabEvent::Close(tab_id)));
                match result {
                    Some(Ok(WorkspaceControllerEffect::ResourceOperation(operation))) => {
                        self.handle_workspace_resource_operation_with_focus(
                            operation,
                            None,
                            close_tab_focus,
                            cx,
                        );
                    }
                    Some(Ok(WorkspaceControllerEffect::Changed { .. })) => {
                        self.refresh_workspace_views(cx);
                        self.persist_workspace_snapshot(cx);
                    }
                    Some(Ok(WorkspaceControllerEffect::Unchanged)) => {}
                    Some(Err(error)) => {
                        self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                        cx.notify();
                    }
                    None => {}
                }
            }
            WorkspaceDeferredCloseIntent::Batch(intent) => {
                self.handle_workspace_tab_event(&WorkspaceTabEvent::CloseBatch(intent), window, cx);
            }
        }
    }

    pub(super) fn schedule_cancelled_workspace_split_finalize(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        operation_id: &str,
        cx: &mut Context<RootView>,
    ) {
        let matches = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .is_some_and(|operation| {
                matches!(
                    operation,
                    WorkspaceResourceOperation::CreatePane {
                        operation_id: pending_id,
                        tab_id: pending_tab,
                        pane,
                        ..
                    } if pending_id.as_str() == operation_id
                        && pending_tab == tab_id
                        && pane.id == *pane_id
                )
            });
        let Some(entry) = self.workspace_resource_operations.get(pane_id) else {
            return;
        };
        if !matches || entry.operation_id() != operation_id || !entry.cancel_requested() {
            return;
        }
        if !self.workspace_runtime.has_no_session_or_orphan(pane_id) {
            return;
        }
        let window_handle = self.window_handle;
        let tab_id = tab_id.clone();
        let pane_id = pane_id.clone();
        let operation_id = operation_id.to_owned();
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(window_handle, move |_, window, app| {
                let _ = this.update(app, |root, cx| {
                    root.finalize_cancelled_workspace_split_after_cleanup(
                        &tab_id,
                        &pane_id,
                        &operation_id,
                        window,
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    pub(super) fn complete_pending_workspace_close_after_restore_ack(
        &mut self,
        pane_id: &PaneId,
        cx: &mut Context<RootView>,
    ) {
        let operation = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .filter(|operation| match operation {
                WorkspaceResourceOperation::ClosePane {
                    pane_id: closing, ..
                } => closing == pane_id,
                WorkspaceResourceOperation::CloseTab { pane_ids, .. } => pane_ids.contains(pane_id),
                WorkspaceResourceOperation::CreatePane { .. } => false,
            })
            .cloned();
        let Some(operation) = operation else {
            return;
        };
        let pane_ids = match &operation {
            WorkspaceResourceOperation::ClosePane { pane_id, .. } => vec![pane_id.clone()],
            WorkspaceResourceOperation::CloseTab { pane_ids, .. } => pane_ids.clone(),
            WorkspaceResourceOperation::CreatePane { .. } => return,
        };
        if let Some(pane) = self.workspace_runtime.pane(pane_id)
            && pane.phase == RuntimePanePhase::RestorePending
            && pane.session_id.is_none()
        {
            let marked = self.workspace_runtime.mark_restore_failed(pane_id);
            let status_set = self.workspace_runtime.set_status(
                pane_id,
                Some(crate::locale::text(
                    "Startup was cancelled; this pane can now be closed safely.",
                )),
            );
            if marked.is_err() || status_set.is_err() {
                self.complete_workspace_resource_failure(
                    operation.operation_id(),
                    crate::locale::text(
                        "Startup cancellation was acknowledged, but pane state could not be updated; workspace close remains uncommitted.",
                    ),
                    cx,
                );
                return;
            }
        }
        if pane_ids.iter().any(|id| {
            self.workspace_runtime
                .pane(id)
                .is_some_and(|pane| pane.phase == RuntimePanePhase::RestorePending)
        }) {
            return;
        }
        let orphan_pending = match &operation {
            WorkspaceResourceOperation::ClosePane { pane_id, .. } => self
                .workspace_runtime
                .orphan_cleanup_for_pane(pane_id)
                .next()
                .is_some(),
            WorkspaceResourceOperation::CloseTab { tab_id, .. } => self
                .workspace_runtime
                .orphan_cleanup_for_tab(tab_id)
                .next()
                .is_some(),
            WorkspaceResourceOperation::CreatePane { .. } => false,
        };
        if orphan_pending {
            self.complete_workspace_resource_failure(
                operation.operation_id(),
                crate::locale::text(
                    "A created terminal still needs cleanup. Retry close to continue cleanup; no new session will be created.",
                ),
                cx,
            );
            return;
        }
        self.handle_workspace_resource_operation(operation, cx);
    }

    pub(super) fn nonterminal_workspace_tab_is_visible(&self, tab_id: &TabId) -> bool {
        let Some(controller) = self.workspace_controller.as_ref() else {
            return false;
        };
        let snapshot = controller.snapshot();
        if snapshot.active_tab_id.as_ref() != Some(tab_id) {
            return false;
        }
        snapshot.terminal_tabs.iter().any(|tab| {
            tab.id() == tab_id
                && match tab {
                    WorkspaceSessionTab::WorkspaceFile { .. }
                    | WorkspaceSessionTab::FileWorkspace { .. } => {
                        self.center_panel == CenterPanel::Editor
                    }
                    WorkspaceSessionTab::SftpTransfer { .. } => {
                        self.center_panel == CenterPanel::Files
                            && self.files_workspace_selection
                                == super::workspace_files::FilesWorkspaceSelection::TransferTab(
                                    tab_id.clone(),
                                )
                    }
                    WorkspaceSessionTab::Extension { .. } => {
                        self.center_panel == CenterPanel::Contributed
                            && self.active_content_scope.as_ref()
                                == Some(&tab_id.clone())
                    }
                    _ => false,
                }
        })
    }

    pub(super) fn complete_nonterminal_workspace_tab_close(
        &mut self,
        operation_id: String,
        tab_id: TabId,
        cx: &mut Context<RootView>,
    ) {
        let was_active = self.nonterminal_workspace_tab_is_visible(&tab_id);
        let navigation_generation = self.surface_navigation_generation;
        let result = self
            .workspace_controller
            .as_mut()
            .map(|controller| controller.complete_resource_operation(&operation_id, Ok(())));
        match result {
            Some(Ok(_)) => {
                let scope = tab_id.clone();
                self.content_failures.remove(&scope);
                if self.content_host.phase(&scope)
                    == Some(crate::panels::content::ContentPhase::Closed)
                    && let Err(error) = self.content_host.finalize_close(&scope)
                {
                    self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                    cx.notify();
                    return;
                }
                self.cancel_file_sftp_selections_for_tab(&tab_id, cx);
                self.remove_workspace_file_tab_after_close(&tab_id);
                self.update_runtime_layout_after_close(&tab_id, true);
                self.note_close_batch_tab_success(&tab_id);
                self.status = None;
                self.refresh_workspace_views(cx);
                self.persist_workspace_snapshot(cx);
                self.advance_workspace_tab_close_batch(cx);
                self.maybe_close_empty_secondary(cx);
                if was_active {
                    let window_handle = self.window_handle;
                    cx.spawn(async move |this, cx| {
                        let _ = cx.update_window(window_handle, move |_, window, app| {
                            let _ = this.update(app, |root, cx| {
                                if !root.host_shutdown_requested
                                    && root.pending_quit_intent.is_none()
                                    && root.surface_navigation_generation == navigation_generation
                                {
                                    root.activate_current_workspace_surface_after_close(window, cx);
                                }
                            });
                        });
                    })
                    .detach();
                }
            }
            Some(Err(error)) => self.status = Some(crate::locale::static_text(error.public_message()).into()),
            None => return,
        }
        cx.notify();
    }

    pub(super) fn complete_workspace_resource_failure(
        &mut self,
        operation_id: &str,
        message: SharedString,
        cx: &mut Context<RootView>,
    ) {
        if let Some(WorkspaceResourceOperation::CloseTab {
            operation_id: current,
            tab_id,
            ..
        }) = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            && current == operation_id
        {
            self.tab_close_deadlines.remove(tab_id);
        }
        let completion_error = self.workspace_controller.as_mut().and_then(|controller| {
            controller
                .complete_resource_operation(
                    operation_id,
                    Err(WorkspaceRestoreFailure::ResourceFailure),
                )
                .err()
        });
        let mut visible_message = match completion_error {
            Some(error) => SharedString::from(format!("{} {}", message, crate::locale::static_text(error.public_message()))),
            None => message,
        };
        if let Some(remaining) = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_close_batch_remaining_count())
        {
            visible_message = SharedString::from(format!(
                "{visible_message}{}",
                crate::locale::text(format!(
                    " Batch close stopped with {remaining} targets retained; run the same close action again to retry the remaining targets."
                ),)
            ));
        }
        self.status = Some(visible_message);
        self.refresh_workspace_views(cx);
        cx.notify();
    }

    fn advance_workspace_tab_close_batch(&mut self, cx: &mut Context<RootView>) {
        let batch_was_pending = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_close_batch_remaining_count())
            .is_some();
        let result = self
            .workspace_controller
            .as_mut()
            .map(|controller| controller.advance_close_batch());
        match result {
            Some(Ok(Some(operation))) => {
                self.handle_workspace_resource_operation(operation, cx);
            }
            Some(Ok(None)) => {
                self.close_shared_sftp_workbench_after_successful_batch(cx);
                self.close_preferences_tab_after_successful_batch(cx);
                let batch_finished = batch_was_pending
                    && self
                        .workspace_controller
                        .as_ref()
                        .and_then(|controller| controller.pending_close_batch_remaining_count())
                        .is_none();
                if batch_finished && let Some(pending) = self.pending_close_batch_focus.as_mut() {
                    let intent = pending.intent.clone();
                    let focus = pending.take_after_successful_batch(&intent);
                    self.pending_close_batch_focus = None;
                    if let Some(focus) = focus {
                        self.complete_close_tab_focus(focus, cx);
                    }
                }
            }
            None => {}
            Some(Err(error)) => {
                self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                self.refresh_workspace_views(cx);
            }
        }
    }

    fn retain_close_batch_focus(
        &mut self,
        ticket: PendingCloseBatchFocus,
        may_replace_previous: bool,
    ) {
        if self
            .pending_close_batch_focus
            .as_ref()
            .is_some_and(|pending| pending.matches_intent(&ticket.intent))
        {
            return;
        }
        if !may_replace_previous {
            return;
        }
        let deferred_close_conflict = self.workspace_resource_operations.values().any(|entry| {
            entry.deferred_close.as_ref().is_some_and(|intent| {
                intent != &WorkspaceDeferredCloseIntent::Batch(ticket.intent.clone())
            })
        });
        if deferred_close_conflict {
            return;
        }
        self.pending_close_batch_focus = Some(ticket);
    }

    fn note_close_batch_tab_success(&mut self, tab_id: &TabId) {
        if let Some(pending) = self.pending_close_batch_focus.as_mut() {
            pending.note_tab_closed(tab_id);
        }
    }

    fn update_runtime_layout_after_close(&mut self, tab_id: &TabId, remove_tab: bool) {
        if remove_tab {
            self.finalize_tab_tools(tab_id);
            self.workspace_runtime.remove_tab_layout(tab_id);
            return;
        }
        let layout = self.workspace_controller.as_ref().and_then(|controller| {
            controller
                .snapshot()
                .terminal_tabs
                .iter()
                .find_map(|tab| match tab {
                    dustterm_application::workspace::WorkspaceSessionTab::Terminal {
                        id,
                        layout,
                        ..
                    } if id == tab_id => Some(layout.clone()),
                    _ => None,
                })
        });
        if let Some(layout) = layout {
            self.workspace_runtime
                .register_tab_layout(tab_id.clone(), layout);
        } else {
            self.workspace_runtime.remove_tab_layout(tab_id);
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_workspace_close.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/workspace_close_transfer_guard.rs"]
mod transfer_close_guard_tests;

fn cancel_unclosed_file_tab_operation(
    controller: &mut WorkspaceController,
    operation_id: &str,
    tab_id: &TabId,
) -> bool {
    if !matches!(controller.pending_resource_operation(),
        Some(WorkspaceResourceOperation::CloseTab { operation_id: current, tab, .. })
            if current == operation_id && tab.id() == tab_id
                && matches!(tab.as_ref(), WorkspaceSessionTab::WorkspaceFile { .. } | WorkspaceSessionTab::FileWorkspace { .. }))
    {
        return false;
    }
    controller.discard_pending_resource_operation()
}

#[cfg(test)]
#[path = "../../tests/unit/root_workspace_file_close_cancel.rs"]
mod file_close_cancel_tests;
