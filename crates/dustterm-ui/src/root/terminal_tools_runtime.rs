//! Runs search, selection and copying in a terminal one after another and drops answers that came
//! too late, for example after the tab was closed.

use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

use gpui_kit::{App, Context, Entity, EntityId, Task, Window};
use dustterm_application::{
    AppError, PublicErrorCode,
    sessions::{
        UiSessionBinding, UiTerminalSearchCommitGate, UiTerminalSearchRequest,
        UiTerminalSearchViewport,
    },
};
use dustterm_domain::{
    identity::{PaneId, SessionId},
    sessions::SessionOwner,
};
use dustterm_terminal::snapshot::{SelectionViewport, TerminalSearchRequest, TerminalSelection};
use tokio_util::sync::CancellationToken;

use crate::features::terminal_tools::{TerminalToolsEvent, TerminalToolsView};

use super::RootView;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(super) struct TerminalToolsOwner {
    pub(super) source_id: EntityId,
    pub(super) session_id: SessionId,
    scope: TerminalToolsOwnerScope,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum TerminalToolsOwnerScope {
    Workspace { pane_id: PaneId, generation: u64 },
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum TerminalToolsRequestKind {
    Search,
    Selection,
    SelectionAnchor,
    Copy,
    Broadcast,
    LogMutation,
    LogRead,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct TerminalToolsRequest {
    pub(super) owner: TerminalToolsOwner,
    kind: TerminalToolsRequestKind,
    generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TerminalToolsRequestPolicy {
    ReplaceCancellable,
    RejectWhileRunning,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RequestKey {
    source_id: EntityId,
    kind: TerminalToolsRequestKind,
}

struct ActiveRequest {
    owner: TerminalToolsOwner,
    generation: u64,
    correlation: Option<u64>,
    gesture_id: Option<u64>,
    cancellable: bool,
    running: bool,
    cancellation: Option<CancellationToken>,
    search_commit_gate: Option<UiTerminalSearchCommitGate>,
    selection_ack: Option<SelectionAcknowledgement>,
    _task: Option<Task<()>>,
}

struct TerminalSelectionUpdate {
    selection: Option<TerminalSelection>,
    gesture_id: Option<u64>,
    started: bool,
    finalized: bool,
    expected_revision: Option<u64>,
    viewport: Option<SelectionViewport>,
}

#[derive(Clone)]
struct SelectionAcknowledgement {
    result: Arc<AtomicU8>,
    completed: CancellationToken,
}

impl SelectionAcknowledgement {
    fn new() -> Self {
        Self {
            result: Arc::new(AtomicU8::new(0)),
            completed: CancellationToken::new(),
        }
    }

    fn finish(&self, accepted: bool) {
        let _ = self.result.compare_exchange(
            0,
            if accepted { 1 } else { 2 },
            Ordering::AcqRel,
            Ordering::Acquire,
        );
        self.completed.cancel();
    }

    fn result(&self) -> Option<bool> {
        match self.result.load(Ordering::Acquire) {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        }
    }

    async fn wait(&self, cancellation: CancellationToken) -> Result<(), AppError> {
        let result = cancellation
            .run_until_cancelled(async {
                if self.result().is_none() {
                    self.completed.cancelled().await;
                }
                self.result()
            })
            .await;
        match result.flatten() {
            Some(true) => Ok(()),
            Some(false) => Err(AppError::cancelled("The terminal selection has not been confirmed by the server")),
            None => Err(AppError::cancelled("Copying the terminal selection was cancelled")),
        }
    }
}

#[derive(Default)]
pub(super) struct TerminalToolsRuntime {
    next_generation: u64,
    active: HashMap<RequestKey, ActiveRequest>,
    confirmed_selection_present: HashMap<TerminalToolsOwner, u64>,
    next_selection_confirmation: u64,
}

impl TerminalToolsRuntime {
    pub(super) fn begin(
        &mut self,
        owner: TerminalToolsOwner,
        kind: TerminalToolsRequestKind,
        correlation: Option<u64>,
        policy: TerminalToolsRequestPolicy,
    ) -> Option<TerminalToolsRequest> {
        self.begin_with_gesture_id(owner, kind, correlation, policy, None)
    }

    fn begin_with_gesture_id(
        &mut self,
        owner: TerminalToolsOwner,
        kind: TerminalToolsRequestKind,
        correlation: Option<u64>,
        policy: TerminalToolsRequestPolicy,
        gesture_id: Option<u64>,
    ) -> Option<TerminalToolsRequest> {
        if kind == TerminalToolsRequestKind::SelectionAnchor {
            let previous_endpoint_key = RequestKey {
                source_id: owner.source_id,
                kind: TerminalToolsRequestKind::Selection,
            };
            if let Some(previous_endpoint) = self.active.remove(&previous_endpoint_key) {
                cancel_active_request(&previous_endpoint);
            }
        }

        let key = RequestKey {
            source_id: owner.source_id,
            kind,
        };
        if let Some(current) = self.active.get(&key)
            && current.running
            && !current.cancellable
        {
            return None;
        }
        if let Some(previous) = self.active.remove(&key) {
            cancel_active_request(&previous);
        }

        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        let generation = self.next_generation;
        let cancellable = policy == TerminalToolsRequestPolicy::ReplaceCancellable;
        let selection_ack = matches!(
            kind,
            TerminalToolsRequestKind::Selection | TerminalToolsRequestKind::SelectionAnchor
        )
        .then(SelectionAcknowledgement::new);
        self.active.insert(
            key,
            ActiveRequest {
                owner: owner.clone(),
                generation,
                correlation,
                gesture_id,
                cancellable,
                running: true,
                cancellation: cancellable.then(CancellationToken::new),
                search_commit_gate: (kind == TerminalToolsRequestKind::Search)
                    .then(UiTerminalSearchCommitGate::new),
                selection_ack,
                _task: None,
            },
        );
        Some(TerminalToolsRequest {
            owner,
            kind,
            generation,
        })
    }

    pub(super) fn install_task(&mut self, request: &TerminalToolsRequest, task: Task<()>) {
        let Some(active) = self.active.get_mut(&request.key()) else {
            return;
        };
        if active.generation != request.generation || active.owner != request.owner {
            return;
        }
        active._task = Some(task);
    }

    pub(super) fn finish(&mut self, request: &TerminalToolsRequest) {
        if let Some(active) = self.current_mut(request) {
            active.running = false;
        }
    }

    pub(super) fn finish_selection(&mut self, request: &TerminalToolsRequest, accepted: bool) {
        if let Some(active) = self.current_mut(request) {
            if let Some(ack) = &active.selection_ack {
                ack.finish(accepted);
            }
            active.running = false;
        }
    }

    fn selection_ack(&self, owner: &TerminalToolsOwner) -> Option<SelectionAcknowledgement> {
        [
            TerminalToolsRequestKind::Selection,
            TerminalToolsRequestKind::SelectionAnchor,
        ]
        .into_iter()
        .filter_map(|kind| {
            self.active.get(&RequestKey {
                source_id: owner.source_id,
                kind,
            })
        })
        .filter(|active| active.owner == *owner)
        .max_by_key(|active| active.generation)
        .and_then(|active| active.selection_ack.as_ref())
        .cloned()
    }

    fn selection_anchor_ack(
        &self,
        owner: &TerminalToolsOwner,
        gesture_id: u64,
    ) -> Option<SelectionAcknowledgement> {
        self.active
            .get(&RequestKey {
                source_id: owner.source_id,
                kind: TerminalToolsRequestKind::SelectionAnchor,
            })
            .filter(|active| active.owner == *owner && active.gesture_id == Some(gesture_id))
            .and_then(|active| active.selection_ack.as_ref())
            .cloned()
    }

    pub(super) fn has_pending_selection(&self, owner: &TerminalToolsOwner) -> bool {
        [
            TerminalToolsRequestKind::Selection,
            TerminalToolsRequestKind::SelectionAnchor,
        ]
        .into_iter()
        .any(|kind| {
            self.active
                .get(&RequestKey {
                    source_id: owner.source_id,
                    kind,
                })
                .is_some_and(|active| {
                    active.owner == *owner
                        && active.running
                        && active
                            .selection_ack
                            .as_ref()
                            .is_some_and(|ack| ack.result().is_none())
                })
        })
    }

    pub(super) fn selection_may_be_present(&self, owner: &TerminalToolsOwner) -> bool {
        self.confirmed_selection_present.contains_key(owner) || self.has_pending_selection(owner)
    }

    pub(super) fn set_confirmed_selection_present(
        &mut self,
        owner: &TerminalToolsOwner,
        present: bool,
    ) {
        if present {
            self.next_selection_confirmation =
                self.next_selection_confirmation.wrapping_add(1).max(1);
            self.confirmed_selection_present
                .insert(owner.clone(), self.next_selection_confirmation);
        } else {
            self.confirmed_selection_present.remove(owner);
        }
    }

    pub(super) fn confirmed_selection_watermark(&self, owner: &TerminalToolsOwner) -> Option<u64> {
        self.confirmed_selection_present.get(owner).copied()
    }

    pub(super) fn clear_confirmed_selection_if_unchanged(
        &mut self,
        owner: &TerminalToolsOwner,
        watermark: Option<u64>,
    ) -> bool {
        let Some(watermark) = watermark else {
            return false;
        };
        if self.confirmed_selection_present.get(owner).copied() != Some(watermark) {
            return false;
        }
        self.confirmed_selection_present.remove(owner);
        true
    }

    pub(super) fn is_current(&self, request: &TerminalToolsRequest) -> bool {
        self.current(request).is_some()
    }

    pub(super) fn cancellation_token(
        &self,
        request: &TerminalToolsRequest,
    ) -> Option<CancellationToken> {
        self.current(request)?.cancellation.clone()
    }

    fn search_commit_gate(
        &self,
        request: &TerminalToolsRequest,
    ) -> Option<UiTerminalSearchCommitGate> {
        self.current(request)?.search_commit_gate.clone()
    }

    pub(super) fn is_running(
        &self,
        owner: &TerminalToolsOwner,
        kind: TerminalToolsRequestKind,
    ) -> bool {
        let key = RequestKey {
            source_id: owner.source_id,
            kind,
        };
        self.active
            .get(&key)
            .is_some_and(|active| active.owner == *owner && active.running)
    }

    pub(super) fn is_search_current(&self, owner: &TerminalToolsOwner, request_id: u64) -> bool {
        let key = RequestKey {
            source_id: owner.source_id,
            kind: TerminalToolsRequestKind::Search,
        };
        self.active
            .get(&key)
            .is_some_and(|active| active.owner == *owner && active.correlation == Some(request_id))
    }

    pub(super) fn cancel(&mut self, owner: &TerminalToolsOwner, kind: TerminalToolsRequestKind) {
        let key = RequestKey {
            source_id: owner.source_id,
            kind,
        };
        let cancellable = self
            .active
            .get(&key)
            .is_some_and(|active| active.owner == *owner && active.cancellable);
        if cancellable && let Some(active) = self.active.remove(&key) {
            cancel_active_request(&active);
        }
    }

    fn cancel_selection_gesture(&mut self, owner: &TerminalToolsOwner, gesture_id: u64) {
        for kind in [
            TerminalToolsRequestKind::Selection,
            TerminalToolsRequestKind::SelectionAnchor,
        ] {
            let key = RequestKey {
                source_id: owner.source_id,
                kind,
            };
            let should_cancel = self.active.get(&key).is_some_and(|active| {
                active.owner == *owner
                    && active.gesture_id == Some(gesture_id)
                    && active.cancellable
            });
            if should_cancel && let Some(active) = self.active.remove(&key) {
                cancel_active_request(&active);
            }
        }
    }

    pub(super) fn cancel_session(&mut self, session_id: &SessionId) {
        self.confirmed_selection_present
            .retain(|owner, _| &owner.session_id != session_id);
        self.active.retain(|_, active| {
            let keep = &active.owner.session_id != session_id || !active.cancellable;
            if !keep {
                cancel_active_request(active);
            }
            keep
        });
    }

    pub(super) fn cancel_source(&mut self, source_id: EntityId) {
        self.confirmed_selection_present
            .retain(|owner, _| owner.source_id != source_id);
        self.active.retain(|key, active| {
            let keep = key.source_id != source_id || !active.cancellable;
            if !keep {
                cancel_active_request(active);
            }
            keep
        });
    }

    fn current(&self, request: &TerminalToolsRequest) -> Option<&ActiveRequest> {
        self.active.get(&request.key()).filter(|active| {
            active.generation == request.generation && active.owner == request.owner
        })
    }

    fn current_mut(&mut self, request: &TerminalToolsRequest) -> Option<&mut ActiveRequest> {
        self.active.get_mut(&request.key()).filter(|active| {
            active.generation == request.generation && active.owner == request.owner
        })
    }
}

impl Drop for TerminalToolsRuntime {
    fn drop(&mut self) {
        for active in self.active.values() {
            cancel_active_request(active);
        }
    }
}

fn cancel_active_request(active: &ActiveRequest) {
    if let Some(commit_gate) = &active.search_commit_gate {
        commit_gate.cancel();
    }
    if let Some(cancellation) = &active.cancellation {
        cancellation.cancel();
    }
    if let Some(ack) = &active.selection_ack {
        ack.finish(false);
    }
}

impl TerminalToolsRequest {
    fn key(&self) -> RequestKey {
        RequestKey {
            source_id: self.owner.source_id,
            kind: self.kind,
        }
    }
}

#[derive(Clone, Copy)]
enum SearchIntent {
    Reveal {
        selected_match: Option<usize>,
        safe_top_rows: u16,
    },
    PreserveViewport {
        selected_match: Option<usize>,
    },
}

impl RootView {
    pub(super) fn refresh_open_terminal_search_for_view_revision(
        &mut self,
        session_id: &SessionId,
        cx: &mut Context<Self>,
    ) {
        let Some(binding) = self.terminal_view_bindings.get(session_id).cloned() else {
            return;
        };
        if self.terminal_snapshot_for_binding(&binding).is_none() {
            return;
        }

        let mut sources = Vec::new();
        if let Some(source) = self.workspace_tools.get(session_id) {
            sources.push(source.clone());
        }
        let mut seen = HashSet::new();
        for source in sources {
            if !seen.insert(source.entity_id()) {
                continue;
            }
            let Some(owner) = resolve_owner(self, &source, session_id, cx) else {
                continue;
            };
            if !owner_is_current(self, &owner, cx) {
                continue;
            }
            source.update(cx, |tools, cx| {
                tools.refresh_search_after_view_revision(session_id, cx);
            });
        }
    }

    pub(super) fn handle_terminal_tools_event_from(
        &mut self,
        source: Entity<TerminalToolsView>,
        event: &TerminalToolsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            TerminalToolsEvent::Search {
                session_id,
                request_id,
                request,
                navigate,
                safe_top_rows,
            } => {
                if !self.search_from_tools(
                    source.clone(),
                    session_id,
                    *request_id,
                    request.clone(),
                    if *navigate {
                        SearchIntent::Reveal {
                            selected_match: None,
                            safe_top_rows: *safe_top_rows,
                        }
                    } else {
                        SearchIntent::PreserveViewport {
                            selected_match: None,
                        }
                    },
                    cx,
                ) {
                    source.update(cx, |tools, cx| {
                        tools.set_search_busy(session_id, *request_id, false, cx);
                    });
                }
            }
            TerminalToolsEvent::SelectMatch {
                session_id,
                request_id,
                request,
                selected_match,
                safe_top_rows,
            } => {
                if !self.search_from_tools(
                    source.clone(),
                    session_id,
                    *request_id,
                    request.clone(),
                    SearchIntent::Reveal {
                        selected_match: Some(*selected_match),
                        safe_top_rows: *safe_top_rows,
                    },
                    cx,
                ) {
                    source.update(cx, |tools, cx| {
                        tools.set_search_busy(session_id, *request_id, false, cx);
                    });
                }
            }
            TerminalToolsEvent::RefreshSearch {
                session_id,
                request_id,
                request,
                selected_match,
            } => {
                if !self.search_from_tools(
                    source.clone(),
                    session_id,
                    *request_id,
                    request.clone(),
                    SearchIntent::PreserveViewport {
                        selected_match: *selected_match,
                    },
                    cx,
                ) {
                    source.update(cx, |tools, cx| {
                        tools.set_search_busy(session_id, *request_id, false, cx);
                    });
                }
            }
            TerminalToolsEvent::ToggleSearch { session_id } => {
                if let Some(owner) = resolve_owner(self, &source, session_id, cx)
                    && owner_is_current(self, &owner, cx)
                    && let Some(binding) = self.terminal_view_bindings.get(session_id).cloned()
                {
                    if source.read(cx).search_overlay().is_some() {
                        let _ = self.close_terminal_search_for_binding(&binding, window, cx);
                    } else {
                        let _ = self.open_terminal_search_for_binding(&binding, window, cx);
                    }
                }
            }
            TerminalToolsEvent::ClearSearch { session_id } => {
                if let Some(owner) = resolve_owner(self, &source, session_id, cx) {
                    self.terminal_tools_runtime
                        .cancel(&owner, TerminalToolsRequestKind::Search);
                    self.refresh_transient_terminal(cx);
                }
            }
            TerminalToolsEvent::CloseSearch {
                session_id,
                via_escape,
                restore_focus,
            } => {
                if let Some(owner) = resolve_owner(self, &source, session_id, cx) {
                    self.terminal_tools_runtime
                        .cancel(&owner, TerminalToolsRequestKind::Search);
                    self.refresh_transient_terminal(cx);
                    if *restore_focus
                        && let Some(binding) = self.terminal_view_bindings.get(session_id).cloned()
                        && self.restore_terminal_focus_after_search_close(&binding, window, cx)
                        && *via_escape
                        && self.pane_input_binding_is_focused(&binding, window, cx)
                    {
                        self.observe_keybinding_focus(window, cx);
                        self.keybinding_runtime.remember_terminal_shortcut_key(
                            &gpui_kit::Keystroke {
                                key: "escape".into(),
                                key_char: None,
                                modifiers: gpui_kit::Modifiers::default(),
                            },
                        );
                    }
                }
            }
            TerminalToolsEvent::SetSelection {
                session_id,
                selection,
                gesture_id,
                started,
                finalized,
                expected_revision,
                viewport,
            } => {
                self.update_selection_from_tools(
                    source,
                    session_id,
                    TerminalSelectionUpdate {
                        selection: *selection,
                        gesture_id: *gesture_id,
                        started: *started,
                        finalized: *finalized,
                        expected_revision: *expected_revision,
                        viewport: viewport.clone(),
                    },
                    cx,
                );
            }
            TerminalToolsEvent::CancelSelectionGesture {
                session_id,
                gesture_id,
            } => {
                if let Some(owner) = resolve_owner(self, &source, session_id, cx) {
                    self.terminal_tools_runtime
                        .cancel_selection_gesture(&owner, *gesture_id);
                }
            }
            TerminalToolsEvent::ClearSelection { session_id } => self.update_selection_from_tools(
                source,
                session_id,
                TerminalSelectionUpdate {
                    selection: None,
                    gesture_id: None,
                    started: false,
                    finalized: true,
                    expected_revision: None,
                    viewport: None,
                },
                cx,
            ),
            TerminalToolsEvent::CopySelection { session_id } => {
                self.copy_selection_from_tools(source, session_id, cx);
            }
            TerminalToolsEvent::OpenLink { link } => {
                if source_is_current(self, &source, cx) {
                    cx.open_url(link.as_str());
                }
            }
            TerminalToolsEvent::BroadcastStart { .. }
            | TerminalToolsEvent::BroadcastStop
            | TerminalToolsEvent::BroadcastCancel
            | TerminalToolsEvent::LogStart { .. }
            | TerminalToolsEvent::LogStop { .. }
            | TerminalToolsEvent::LogRefresh { .. } => {
                super::terminal_tool_actions::handle_terminal_tools_event_from(
                    self, source, event, window, cx,
                );
            }
            TerminalToolsEvent::CommandBlockAction { .. } => {}
        }
    }

    fn search_from_tools(
        &mut self,
        source: Entity<TerminalToolsView>,
        session_id: &SessionId,
        request_id: u64,
        request: TerminalSearchRequest,
        intent: SearchIntent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(owner) = resolve_owner(self, &source, session_id, cx) else {
            return false;
        };
        let Some(binding) = self.terminal_view_bindings.get(session_id).cloned() else {
            return false;
        };
        if binding.session_id != *session_id
            || self.terminal_snapshot_for_binding(&binding).is_none()
        {
            return false;
        }
        let Some(ticket) = self.terminal_tools_runtime.begin(
            owner,
            TerminalToolsRequestKind::Search,
            Some(request_id),
            TerminalToolsRequestPolicy::ReplaceCancellable,
        ) else {
            return false;
        };
        let Some(caller_cancellation) = self.terminal_tools_runtime.cancellation_token(&ticket)
        else {
            self.terminal_tools_runtime
                .cancel(&ticket.owner, TerminalToolsRequestKind::Search);
            return false;
        };
        let Some(commit_gate) = self.terminal_tools_runtime.search_commit_gate(&ticket) else {
            self.terminal_tools_runtime
                .cancel(&ticket.owner, TerminalToolsRequestKind::Search);
            return false;
        };
        let session_id = session_id.clone();
        let service = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        source.update(cx, |tools, cx| {
            tools.set_search_busy(&session_id, request_id, true, cx);
        });

        let callback_ticket = ticket.clone();
        let callback_owner = ticket.owner.clone();
        let callback_binding = binding.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(caller_cancellation, move |cancellation| async move {
                    let (selected_match, viewport) = match intent {
                        SearchIntent::Reveal {
                            selected_match,
                            safe_top_rows,
                        } => (
                            selected_match,
                            UiTerminalSearchViewport::Reveal { safe_top_rows },
                        ),
                        SearchIntent::PreserveViewport { selected_match } => {
                            (selected_match, UiTerminalSearchViewport::PreserveViewport)
                        }
                    };
                    service
                        .search_ui_cancellable(
                            binding,
                            UiTerminalSearchRequest {
                                request,
                                selected_match,
                                viewport,
                                commit_gate,
                            },
                            cancellation,
                        )
                        .await
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if !root.terminal_tools_runtime.is_current(&callback_ticket)
                    || !root
                        .terminal_tools_runtime
                        .is_search_current(&callback_owner, request_id)
                {
                    return;
                }
                root.terminal_tools_runtime.finish(&callback_ticket);
                if !owner_is_current(root, &callback_owner, cx)
                    || root.terminal_view_bindings.get(&session_id) != Some(&callback_binding)
                {
                    source.update(cx, |tools, cx| {
                        tools.set_search_busy(&session_id, request_id, false, cx);
                    });
                    return;
                }
                source.update(cx, |tools, cx| {
                    tools.set_search_busy(&session_id, request_id, false, cx);
                    match result {
                        Ok(result) => {
                            tools.set_search_result(
                                &session_id,
                                request_id,
                                result.result,
                                result.revision,
                                result.reveal_safe_margin_reached,
                                cx,
                            );
                        }
                        Err(error) => tools.set_search_error(
                            &session_id,
                            request_id,
                            crate::locale::static_text(error.public_message()),
                            cx,
                        ),
                    }
                });
                root.refresh_transient_terminal(cx);
                root.request_visible_snapshot_for_session(&session_id, cx);
            });
        });
        self.terminal_tools_runtime.install_task(&ticket, task);
        true
    }

    fn update_selection_from_tools(
        &mut self,
        source: Entity<TerminalToolsView>,
        session_id: &SessionId,
        update: TerminalSelectionUpdate,
        cx: &mut Context<Self>,
    ) {
        let TerminalSelectionUpdate {
            selection,
            gesture_id,
            started,
            finalized,
            expected_revision,
            viewport,
        } = update;
        let Some(owner) = resolve_owner(self, &source, session_id, cx) else {
            return;
        };
        let Some(binding) = self.terminal_view_bindings.get(session_id).cloned() else {
            return;
        };
        if binding.session_id != *session_id
            || self.terminal_snapshot_for_binding(&binding).is_none()
        {
            return;
        }
        if started
            && (expected_revision.is_none() && viewport.is_none()
                || !selection.is_some_and(|selection| selection.start == selection.end))
        {
            return;
        }
        let expected_revision = (started && viewport.is_none())
            .then_some(expected_revision)
            .flatten();
        let anchor_ack = match (started, gesture_id) {
            (true, Some(_)) => None,
            (false, Some(gesture_id)) => {
                let Some(ack) = self
                    .terminal_tools_runtime
                    .selection_anchor_ack(&owner, gesture_id)
                else {
                    return;
                };
                Some(ack)
            }
            (false, None) => None,
            (true, None) => return,
        };
        self.terminal_tools_runtime
            .cancel(&owner, TerminalToolsRequestKind::Copy);
        if started || gesture_id.is_none() {
            self.terminal_tools_runtime
                .cancel(&owner, TerminalToolsRequestKind::Selection);
        }
        if gesture_id.is_none() {
            self.terminal_tools_runtime
                .cancel(&owner, TerminalToolsRequestKind::SelectionAnchor);
        }
        let kind = if started {
            TerminalToolsRequestKind::SelectionAnchor
        } else {
            TerminalToolsRequestKind::Selection
        };
        let Some(ticket) = self.terminal_tools_runtime.begin_with_gesture_id(
            owner.clone(),
            kind,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
            gesture_id,
        ) else {
            return;
        };
        let copy_on_selection = finalized
            && selection.is_some()
            && super::preferences::interaction_policy(self)
                .is_some_and(|policy| policy.copy_on_selection());
        let started_selection_kind = selection.map(|selection| selection.kind);
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let session_id = session_id.clone();
        let callback_binding = binding.clone();
        let selection_binding = binding.clone();
        let callback_ticket = ticket.clone();
        let callback_owner = owner.clone();
        let Some(caller_cancellation) = self.terminal_tools_runtime.cancellation_token(&ticket)
        else {
            self.terminal_tools_runtime
                .cancel(&owner, TerminalToolsRequestKind::Selection);
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(caller_cancellation, move |cancellation| async move {
                    if let Some(anchor_ack) = anchor_ack {
                        wait_for_selection_ack(anchor_ack, cancellation.clone()).await?;
                    }
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled("Updating the terminal selection was cancelled"));
                    }
                    if let Some(viewport) = viewport {
                        sessions
                            .set_ui_selection_cancellable_in_viewport(
                                binding,
                                selection,
                                gesture_id,
                                viewport,
                                cancellation.clone(),
                            )
                            .await?;
                    } else {
                        sessions
                            .set_ui_selection_cancellable_with_revision(
                                binding,
                                selection,
                                gesture_id,
                                expected_revision,
                                cancellation.clone(),
                            )
                            .await?;
                    }
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled("Updating the terminal selection was cancelled"));
                    }
                    if finalized {
                        sessions.selected_text_ui(selection_binding).await
                    } else {
                        Ok(None)
                    }
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if !root.terminal_tools_runtime.is_current(&callback_ticket) {
                    return;
                }
                let accepted = result.is_ok()
                    && owner_is_current(root, &callback_owner, cx)
                    && root.terminal_view_bindings.get(&session_id) == Some(&callback_binding);
                root.terminal_tools_runtime
                    .finish_selection(&callback_ticket, accepted);
                if !accepted {
                    if let Err(error) = &result
                        && error.public_code()
                            != dustterm_application::PublicErrorCode::Cancelled
                    {
                        let (generation_race, needs_binding_reconcile) =
                            match (&callback_owner.scope, &callback_binding.owner) {
                                (
                                    TerminalToolsOwnerScope::Workspace { pane_id, .. },
                                    SessionOwner::Ui { .. },
                                ) if root
                                    .workspace_runtime
                                    .session_for_pane(pane_id)
                                    == Some(&session_id) =>
                                {
                                    let reconnect_in_flight = root
                                        .session_action_projection(pane_id)
                                        .is_some_and(|action| action.busy);
                                    let current_binding =
                                        root.terminal_view_bindings.get(&session_id);
                                    let race = selection_conflict_is_generation_race(
                                        error.public_code(),
                                        &callback_binding,
                                        current_binding,
                                        reconnect_in_flight,
                                    );
                                    (
                                        race,
                                        race && !reconnect_in_flight
                                            && current_binding != Some(&callback_binding),
                                    )
                                }
                                _ => (false, false),
                            };
                        if !generation_race {
                            root.status = Some(crate::locale::static_text(error.public_message()).into());
                        }
                        if let Some(gesture_id) = gesture_id {
                            root.terminal_tools_runtime
                                .cancel_selection_gesture(&callback_owner, gesture_id);
                            source.update(cx, |tools, cx| {
                                tools.cancel_canvas_selection_gesture_if(gesture_id, cx);
                            });
                        } else {
                            root.terminal_tools_runtime
                                .cancel(&callback_owner, TerminalToolsRequestKind::Selection);
                        }
                        if needs_binding_reconcile
                            && let SessionOwner::Ui { tab_id, pane_id } = &callback_binding.owner
                            && let TerminalToolsOwnerScope::Workspace {
                                pane_id: owner_pane_id,
                                ..
                            } = &callback_owner.scope
                            && owner_pane_id == pane_id
                        {
                            root.request_snapshot_binding_reconcile(
                                tab_id.clone(),
                                pane_id.clone(),
                                session_id.clone(),
                                cx,
                            );
                        }
                        if gesture_id.is_some()
                            && matches!(
                                &result,
                                Err(error)
                                    if error.public_code()
                                        == dustterm_application::PublicErrorCode::Conflict
                            )
                        {
                            root.request_visible_snapshot_for_session(&session_id, cx);
                        }
                        cx.notify();
                    }
                    return;
                }
                match result {
                    Ok(text) => {
                        if started {
                            // The accepted anchor clears an old character/block range; word/line starts immediately select content.
                            root.terminal_tools_runtime
                                .set_confirmed_selection_present(
                                    &callback_owner,
                                    started_selection_kind.is_some_and(|kind| {
                                        matches!(
                                            kind,
                                            dustterm_terminal::snapshot::TerminalSelectionKind::Word
                                                | dustterm_terminal::snapshot::TerminalSelectionKind::Line
                                        )
                                    }),
                                );
                        } else if finalized {
                            root.terminal_tools_runtime
                                .set_confirmed_selection_present(
                                    &callback_owner,
                                    text.as_ref().is_some_and(|text| !text.is_empty()),
                                );
                        }
                        if finalized {
                            let selected_chars = text
                                .as_ref()
                                .filter(|text| !text.is_empty())
                                .map(|text| text.chars().count());
                            if copy_on_selection
                                && let Some(text) = text
                                && !text.is_empty()
                                && !write_selection_clipboard(cx, text)
                            {
                                root.status = Some(crate::locale::text(
                                    "Clipboard copy was not confirmed; the selection is kept so you can retry.",
                                ));
                            }
                            source.update(cx, |tools, cx| {
                                tools.set_selection_summary(&session_id, selected_chars, cx);
                            });
                        }
                        root.request_visible_snapshot_for_session(&session_id, cx);
                    }
                    Err(error) => root.status = Some(crate::locale::static_text(error.public_message()).into()),
                }
                cx.notify();
            });
        });
        self.terminal_tools_runtime.install_task(&ticket, task);
    }

    fn copy_selection_from_tools(
        &mut self,
        source: Entity<TerminalToolsView>,
        session_id: &SessionId,
        cx: &mut Context<Self>,
    ) {
        let Some(owner) = resolve_owner(self, &source, session_id, cx) else {
            return;
        };
        let Some(ticket) = self.terminal_tools_runtime.begin(
            owner,
            TerminalToolsRequestKind::Copy,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        ) else {
            return;
        };
        let Some(caller_cancellation) = self.terminal_tools_runtime.cancellation_token(&ticket)
        else {
            self.terminal_tools_runtime
                .cancel(&ticket.owner, TerminalToolsRequestKind::Copy);
            return;
        };
        let selection_ack = self.terminal_tools_runtime.selection_ack(&ticket.owner);
        let service = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let view_binding = self.terminal_view_bindings.get(session_id).cloned();
        let session_id = session_id.clone();
        let callback_ticket = ticket.clone();
        let callback_owner = ticket.owner.clone();
        let task = cx.spawn(async move |this, cx| {
            let read_session_id = session_id.clone();
            let read_binding = view_binding;
            let result = executor
                .run_cancellable(caller_cancellation, move |cancellation| async move {
                    if let Some(selection_ack) = selection_ack {
                        wait_for_selection_ack(selection_ack, cancellation.clone()).await?;
                    }
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled("Copying the terminal selection was cancelled"));
                    }
                    let result = if let Some(binding) = read_binding {
                        service.selected_text_ui(binding).await
                    } else {
                        service.selected_text(read_session_id).await
                    };
                    if cancellation.is_cancelled() {
                        Err(AppError::cancelled("Copying the terminal selection was cancelled"))
                    } else {
                        result
                    }
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if !root.terminal_tools_runtime.is_current(&callback_ticket) {
                    return;
                }
                root.terminal_tools_runtime.finish(&callback_ticket);
                if !owner_is_current(root, &callback_owner, cx) {
                    return;
                }
                match result {
                    Ok(Some(text)) if !text.is_empty() => {
                        root.status = if write_selection_clipboard(cx, text) {
                            None
                        } else {
                            Some(crate::locale::text(
                                "Clipboard copy was not confirmed; the selection is kept so you can retry.",
                            ))
                        };
                    }
                    Ok(Some(_) | None) => {
                        root.status = Some(crate::locale::text(
                            "There is no terminal selection to copy.",
                        ));
                    }
                    Err(error) => {
                        root.status = Some(if error.public_code()
                            == dustterm_application::PublicErrorCode::Cancelled
                        {
                            crate::locale::text(
                                "The terminal selection was not confirmed; nothing was copied. Confirm it and retry.",
                            )
                        } else {
                            crate::locale::static_text(error.public_message()).into()
                        })
                    }
                }
                cx.notify();
            });
        });
        self.terminal_tools_runtime.install_task(&ticket, task);
    }

    pub(super) fn request_visible_snapshot_for_session(
        &mut self,
        session_id: &SessionId,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane_id) = self.workspace_runtime.pane_for_session(session_id) {
            let Some(pane) = self.workspace_runtime.pane(pane_id) else {
                return;
            };
            let tab_id = pane.tab_id.clone();
            let pane_id = pane_id.clone();
            self.request_workspace_pane_snapshot(tab_id, pane_id, cx);
        }
    }

    pub(crate) fn terminal_selection_may_be_present(
        &self,
        binding: &super::UiSessionBinding,
        source: &Entity<TerminalToolsView>,
        cx: &App,
    ) -> bool {
        if self.terminal_view_bindings.get(&binding.session_id) != Some(binding)
            || self.terminal_snapshot_for_binding(binding).is_none()
        {
            return false;
        }
        if source.read(cx).has_active_selection_gesture(binding) {
            return true;
        }
        resolve_owner(self, source, &binding.session_id, cx)
            .is_some_and(|owner| self.terminal_tools_runtime.selection_may_be_present(&owner))
            || self
                .terminal_snapshot_for_binding(binding)
                .is_some_and(|snapshot| snapshot.selection.is_some())
    }
}

fn selection_conflict_is_generation_race(
    error_code: PublicErrorCode,
    callback_binding: &UiSessionBinding,
    current_binding: Option<&UiSessionBinding>,
    reconnect_in_flight: bool,
) -> bool {
    if error_code != PublicErrorCode::Conflict {
        return false;
    }
    reconnect_in_flight
        || current_binding.is_none_or(|current| {
            current.session_id == callback_binding.session_id
                && current.owner == callback_binding.owner
                && current.session_generation != callback_binding.session_generation
        })
}

async fn wait_for_selection_ack(
    acknowledgement: SelectionAcknowledgement,
    cancellation: CancellationToken,
) -> Result<(), AppError> {
    acknowledgement.wait(cancellation).await
}

fn write_selection_clipboard(cx: &mut Context<RootView>, text: String) -> bool {
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text.clone()));
    cx.read_from_clipboard()
        .and_then(|item| item.text())
        .is_some_and(|clipboard_text| clipboard_text == text)
}

pub(super) fn resolve_owner(
    root: &RootView,
    source: &Entity<TerminalToolsView>,
    session_id: &SessionId,
    cx: &App,
) -> Option<TerminalToolsOwner> {
    if source.read(cx).session_id() != Some(session_id) {
        return None;
    }
    let source_id = source.entity_id();

    if root
        .workspace_tools
        .get(session_id)
        .is_some_and(|tools| tools.entity_id() == source_id)
    {
        let pane_id = root.workspace_runtime.pane_for_session(session_id)?.clone();
        if root.workspace_runtime.session_for_pane(&pane_id) != Some(session_id) {
            return None;
        }
        let generation = root
            .workspace_restore_generations
            .get(&pane_id)
            .copied()
            .unwrap_or_default();
        return Some(TerminalToolsOwner {
            source_id,
            session_id: session_id.clone(),
            scope: TerminalToolsOwnerScope::Workspace {
                pane_id,
                generation,
            },
        });
    }
    None
}

pub(super) fn owner_is_current(root: &RootView, owner: &TerminalToolsOwner, cx: &App) -> bool {
    match &owner.scope {
        TerminalToolsOwnerScope::Workspace {
            pane_id,
            generation,
        } => {
            root.workspace_restore_generations
                .get(pane_id)
                .copied()
                .unwrap_or_default()
                == *generation
                && root.workspace_runtime.session_for_pane(pane_id) == Some(&owner.session_id)
                && root
                    .workspace_tools
                    .get(&owner.session_id)
                    .is_some_and(|tools| tools.entity_id() == owner.source_id)
                && root
                    .workspace_tools
                    .get(&owner.session_id)
                    .is_some_and(|tools| tools.read(cx).session_id() == Some(&owner.session_id))
        }
    }
}

pub(super) fn source_is_current(
    root: &RootView,
    source: &Entity<TerminalToolsView>,
    cx: &App,
) -> bool {
    source
        .read(cx)
        .session_id()
        .and_then(|session_id| resolve_owner(root, source, session_id, cx))
        .is_some_and(|owner| owner_is_current(root, &owner, cx))
}

pub(super) fn selection_reconcile_target(
    root: &RootView,
    source: Option<&Entity<TerminalToolsView>>,
    session_id: &SessionId,
    cx: &App,
) -> Option<(TerminalToolsOwner, Option<u64>)> {
    let source = source?;
    let owner = resolve_owner(root, source, session_id, cx)?;
    let watermark = root
        .terminal_tools_runtime
        .confirmed_selection_watermark(&owner);
    Some((owner, watermark))
}

pub(super) fn reconcile_confirmed_selection_after_snapshot(
    root: &mut RootView,
    target: Option<&(TerminalToolsOwner, Option<u64>)>,
    binding_is_current: bool,
    snapshot_has_selection: bool,
    cx: &mut Context<RootView>,
) {
    if snapshot_has_selection || !binding_is_current {
        return;
    }
    let Some((owner, watermark)) = target else {
        return;
    };
    if !owner_is_current(root, owner, cx)
        || !root
            .terminal_tools_runtime
            .clear_confirmed_selection_if_unchanged(owner, *watermark)
    {
        return;
    }
    let source = match &owner.scope {
        TerminalToolsOwnerScope::Workspace { .. } => root.workspace_tools.get(&owner.session_id),
    };
    if let Some(source) = source {
        source.update(cx, |tools, cx| {
            tools.set_selection_summary(&owner.session_id, None, cx);
        });
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_terminal_tools_runtime.rs"]
mod tests;
