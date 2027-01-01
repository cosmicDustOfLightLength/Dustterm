//! Moves tabs between windows; only identities and ownership are passed.

use std::{cell::RefCell, collections::BTreeSet, fmt, rc::Rc};

use gpui_kit::{
    Context, Window,
    assets::IconName,
    component::{
        WindowExt as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
};
use dustterm_application::{
    AppError,
    sessions::{SessionSubscription, UiSessionBinding},
    workspace::WorkspaceSessionTab,
};
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::{SessionOwner, SessionTarget},
};
use dustterm_terminal::snapshot::RenderSnapshot;
use tokio_util::sync::CancellationToken;

use super::{
    RootView, RootViewEvent,
    workspace_runtime::{DetachedRuntimeTab, RuntimePanePhase},
};
use crate::features::workspace_controller::DetachedWorkspaceTab;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowRole {
    Primary,
    Secondary { window_id: u64 },
}

#[derive(Clone, Debug)]
pub struct DetachedPaneRuntime {
    pane_id: PaneId,
    session_id: Option<SessionId>,
    session_generation: Option<u64>,
    target: Option<SessionTarget>,
    latest_snapshot: Option<RenderSnapshot>,
}

impl DetachedPaneRuntime {
    pub fn pane_id(&self) -> &PaneId {
        &self.pane_id
    }

    pub fn session_id(&self) -> Option<&SessionId> {
        self.session_id.as_ref()
    }

    pub fn session_generation(&self) -> Option<u64> {
        self.session_generation
    }

    pub fn target(&self) -> Option<&SessionTarget> {
        self.target.as_ref()
    }

    pub fn latest_snapshot(&self) -> Option<&RenderSnapshot> {
        self.latest_snapshot.as_ref()
    }
}

pub(super) struct DetachedTabPayload {
    pub(super) metadata: DetachedWorkspaceTab,
    pub(super) runtime: DetachedRuntimeTab,
    pub(super) panes: Vec<DetachedPaneRuntime>,
    pub(super) bindings: Vec<UiSessionBinding>,
    pub(super) subscriptions: Vec<(SessionId, SessionSubscription)>,
}

fn transfer_payload_is_complete(payload: &DetachedTabPayload) -> bool {
    let Some(layout) = payload.metadata.tab.terminal_layout() else {
        return false;
    };
    if payload.metadata.tab.id() != &payload.runtime.tab_id
        || layout != &payload.runtime.layout
        || payload.metadata.panes.len() != payload.runtime.panes.len()
    {
        return false;
    }
    let mut expected_sessions = BTreeSet::new();
    for (pane_id, pane) in &payload.runtime.panes {
        if !payload
            .metadata
            .panes
            .iter()
            .any(|persisted| persisted == &pane.persisted)
            || &pane.persisted.id != pane_id
        {
            return false;
        }
        if let Some(session_id) = &pane.session_id {
            if !expected_sessions.insert(session_id.clone()) {
                return false;
            }
            let owner = SessionOwner::Ui {
                tab_id: payload.runtime.tab_id.clone(),
                pane_id: pane_id.clone(),
            };
            if !payload
                .bindings
                .iter()
                .any(|binding| binding.session_id == *session_id && binding.owner == owner)
            {
                return false;
            }
        }
    }
    let subscribed = payload
        .subscriptions
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<BTreeSet<_>>();
    subscribed.len() == payload.subscriptions.len()
        && payload.bindings.len() == expected_sessions.len()
        && subscribed == expected_sessions
}

#[derive(Clone)]
pub struct DetachedTabTransfer(Rc<RefCell<Option<DetachedTabPayload>>>);

impl DetachedTabTransfer {
    pub(super) fn new(
        metadata: DetachedWorkspaceTab,
        runtime: DetachedRuntimeTab,
        bindings: Vec<UiSessionBinding>,
        subscriptions: Vec<(SessionId, SessionSubscription)>,
    ) -> Self {
        let panes = runtime
            .panes
            .iter()
            .map(|(pane_id, pane)| {
                let binding = pane.session_id.as_ref().and_then(|session_id| {
                    bindings
                        .iter()
                        .find(|binding| &binding.session_id == session_id)
                });
                DetachedPaneRuntime {
                    pane_id: pane_id.clone(),
                    session_id: pane.session_id.clone(),
                    session_generation: binding.map(|binding| binding.session_generation),
                    target: pane.target.clone(),
                    latest_snapshot: pane.snapshot.clone(),
                }
            })
            .collect();
        Self(Rc::new(RefCell::new(Some(DetachedTabPayload {
            metadata,
            runtime,
            panes,
            bindings,
            subscriptions,
        }))))
    }

    pub fn tab_id(&self) -> Option<TabId> {
        self.0
            .borrow()
            .as_ref()
            .map(|payload| payload.metadata.tab.id().clone())
    }

    pub fn tab(&self) -> Option<WorkspaceSessionTab> {
        self.0
            .borrow()
            .as_ref()
            .map(|payload| payload.metadata.tab.clone())
    }

    pub fn panes(&self) -> Vec<DetachedPaneRuntime> {
        self.0
            .borrow()
            .as_ref()
            .map(|payload| payload.panes.clone())
            .unwrap_or_default()
    }

    pub(super) fn take(&self) -> Option<DetachedTabPayload> {
        self.0.borrow_mut().take()
    }

    pub(super) fn put_back(
        &self,
        payload: DetachedTabPayload,
    ) -> Result<(), Box<DetachedTabPayload>> {
        let mut slot = self.0.borrow_mut();
        if slot.is_some() {
            return Err(Box::new(payload));
        }
        *slot = Some(payload);
        Ok(())
    }
}

impl fmt::Debug for DetachedTabTransfer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DetachedTabTransfer")
            .field("pending", &self.0.borrow().is_some())
            .finish()
    }
}

impl PartialEq for DetachedTabTransfer {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for DetachedTabTransfer {}

pub(super) struct SecondaryCloseState {
    round_id: Option<u64>,
    remaining_tabs: std::collections::VecDeque<TabId>,
    merging: bool,
}

#[derive(Default)]
pub struct WindowCoordinator {
    next_id: u64,
    next_close_round: u64,
    secondaries: BTreeSet<u64>,
    pending_close: Option<CloseRound>,
}

struct CloseRound {
    id: u64,
    pending: BTreeSet<u64>,
}

impl WindowCoordinator {
    pub fn reserve_secondary(&mut self) -> Option<u64> {
        if self.pending_close.is_some() {
            return None;
        }
        let id = self.next_id.checked_add(1)?;
        self.next_id = id;
        self.secondaries.insert(id);
        Some(id)
    }

    pub fn remove_secondary(&mut self, id: u64) -> bool {
        let removed = self.secondaries.remove(&id);
        if let Some(round) = self.pending_close.as_mut() {
            round.pending.remove(&id);
        }
        removed
    }

    pub fn begin_global_close(&mut self) -> Option<(u64, Vec<u64>)> {
        if self.pending_close.is_some() {
            return None;
        }
        let round_id = self.next_close_round.checked_add(1)?;
        self.next_close_round = round_id;
        let pending = self.secondaries.clone();
        let ids = pending.iter().copied().collect();
        self.pending_close = Some(CloseRound {
            id: round_id,
            pending,
        });
        Some((round_id, ids))
    }

    pub fn next_secondary_to_close(&self, round_id: u64) -> Option<u64> {
        self.pending_close
            .as_ref()
            .filter(|round| round.id == round_id)?
            .pending
            .first()
            .copied()
    }

    pub fn secondary_close_ready(&mut self, round_id: u64, id: u64) -> bool {
        self.pending_close.as_mut().is_some_and(|round| {
            round.id == round_id && round.pending.first() == Some(&id) && round.pending.remove(&id)
        })
    }

    pub fn global_close_ready(&self, round_id: u64) -> bool {
        self.pending_close
            .as_ref()
            .is_some_and(|round| round.id == round_id && round.pending.is_empty())
    }

    pub fn cancel_global_close(&mut self, round_id: u64) -> bool {
        if !self
            .pending_close
            .as_ref()
            .is_some_and(|round| round.id == round_id)
        {
            return false;
        }
        self.pending_close = None;
        true
    }

    pub fn has_secondaries(&self) -> bool {
        !self.secondaries.is_empty()
    }
}

impl RootView {
    pub(super) fn maybe_close_empty_secondary(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.window_role, WindowRole::Secondary { .. })
            || self.secondary_close.is_some()
            || self.sftp_workbench_tab_open
            || self.preferences_tab_open
            || self.workspace_controller.as_ref().is_none_or(|controller| {
                !controller.snapshot().terminal_tabs.is_empty()
                    || controller.pending_resource_operation().is_some()
                    || controller.pending_close_batch_remaining_count().is_some()
            })
        {
            return;
        }
        let handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(handle, |_, window, app| {
                let _ = this.update(app, |root, cx| {
                    if root.secondary_close.is_none()
                        && !root.sftp_workbench_tab_open
                        && !root.preferences_tab_open
                        && root
                            .workspace_controller
                            .as_ref()
                            .is_some_and(|controller| {
                                controller.snapshot().terminal_tabs.is_empty()
                            })
                    {
                        root.request_secondary_window_close(None, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    pub fn request_secondary_window_close(
        &mut self,
        round_id: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let WindowRole::Secondary { .. } = self.window_role else {
            return;
        };
        if self.host_shutdown_requested {
            if self.host_lifecycle == super::RootHostLifecycle::StopFailed {
                self.retry_host_shutdown(cx);
            }
            return;
        }
        if self.secondary_close.is_some()
            || self.window_transfer_preparing.is_some()
            || self.pending_window_transfer.is_some()
            || self.is_creating_session()
            || self
                .workspace_runtime
                .orphan_cleanup_sessions()
                .next()
                .is_some()
            || self.workspace_controller.as_ref().is_none_or(|controller| {
                controller.pending_resource_operation().is_some()
                    || controller.pending_close_batch_remaining_count().is_some()
            })
        {
            self.status = Some("Finish the resource operations or cleanup of the current window first.".into());
            self.emit_secondary_close_cancelled(round_id, cx);
            cx.notify();
            return;
        }
        if let Some(message) = self.window_tool_blocker(None, cx) {
            self.status = Some(message.into());
            self.emit_secondary_close_cancelled(round_id, cx);
            cx.notify();
            return;
        }
        if let Some(controller) = self.workspace_controller.as_ref() {
            let tabs = controller
                .snapshot()
                .terminal_tabs
                .iter()
                .map(|tab| tab.id().clone())
                .collect::<Vec<_>>();
            for tab_id in tabs {
                if let Some(message) = self.window_close_associated_blocker(&tab_id, cx) {
                    self.status = Some(message.into());
                    self.emit_secondary_close_cancelled(round_id, cx);
                    cx.notify();
                    return;
                }
            }
        }
        self.secondary_close = Some(SecondaryCloseState {
            round_id,
            remaining_tabs: Default::default(),
            merging: false,
        });
        if !self
            .workspace_runtime
            .panes()
            .any(|(_, pane)| pane.session_id.is_some())
        {
            self.begin_secondary_quit(cx);
            return;
        }
        let has_non_terminal_tabs = self
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| {
                controller
                    .snapshot()
                    .terminal_tabs
                    .iter()
                    .any(|tab| !matches!(tab, WorkspaceSessionTab::Terminal { .. }))
            });
        let description = if has_non_terminal_tabs {
            crate::locale::text(
                "This window has terminal and other tabs. Moving to the main window transfers terminal sessions and closes non-terminal tabs.",
            )
        } else {
            crate::locale::text(
                "This window still has terminal sessions. Move them to the main window or close them.",
            )
        };
        let root = cx.entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let merge_root = root.clone();
            let close_root = root.clone();
            let cancel_root = root.clone();
            let escape_root = root.clone();
            alert
                .title(crate::locale::text("Close window?"))
                .description(description.clone())
                .footer(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            Button::new("secondary-close-cancel")
                                .icon(IconName::X)
                                .label(crate::locale::text("Cancel"))
                                .on_click(move |_, window, app| {
                                    window.close_dialog(app);
                                    cancel_root
                                        .update(app, |root, cx| root.cancel_secondary_close(cx));
                                }),
                        )
                        .child(
                            Button::new("secondary-close-merge")
                                .icon(IconName::AppWindow)
                                .label(crate::locale::text("Move to main window"))
                                .on_click(move |_, window, app| {
                                    window.close_dialog(app);
                                    merge_root
                                        .update(app, |root, cx| root.begin_secondary_merge(cx));
                                }),
                        )
                        .child(
                            Button::new("secondary-close-sessions")
                                .danger()
                                .icon(IconName::SquareX)
                                .label(crate::locale::text("Close sessions and window"))
                                .on_click(move |_, window, app| {
                                    window.close_dialog(app);
                                    close_root
                                        .update(app, |root, cx| root.begin_secondary_quit(cx));
                                }),
                        ),
                )
                .on_cancel(move |_, _, app| {
                    escape_root.update(app, |root, cx| root.cancel_secondary_close(cx));
                    true
                })
        });
        cx.notify();
    }

    fn emit_secondary_close_cancelled(&self, round_id: Option<u64>, cx: &mut Context<Self>) {
        let WindowRole::Secondary { window_id } = self.window_role else {
            return;
        };
        match round_id {
            Some(round_id) => cx.emit(RootViewEvent::SecondaryWindowCloseCancelledForRound {
                window_id,
                round_id,
            }),
            None => cx.emit(RootViewEvent::SecondaryWindowCloseCancelled { window_id }),
        }
    }

    pub fn cancel_failed_secondary_close(&mut self, cx: &mut Context<Self>) {
        if self.host_lifecycle == super::RootHostLifecycle::StopFailed {
            self.cancel_secondary_close(cx);
        }
    }

    pub(super) fn cancel_secondary_close(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.secondary_close.take() else {
            return;
        };
        self.emit_secondary_close_cancelled(state.round_id, cx);
        cx.notify();
    }

    fn begin_secondary_merge(&mut self, cx: &mut Context<Self>) {
        let tabs = self
            .workspace_controller
            .as_ref()
            .map(|controller| {
                controller
                    .snapshot()
                    .terminal_tabs
                    .iter()
                    .filter(|tab| matches!(tab, WorkspaceSessionTab::Terminal { .. }))
                    .map(|tab| tab.id().clone())
                    .collect()
            })
            .unwrap_or_default();
        let Some(state) = self.secondary_close.as_mut() else {
            return;
        };
        state.remaining_tabs = tabs;
        state.merging = true;
        self.continue_secondary_merge(cx);
    }

    fn continue_secondary_merge(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.secondary_close.as_mut() else {
            return;
        };
        if !state.merging {
            return;
        }
        if let Some(tab_id) = state.remaining_tabs.pop_front() {
            if !self.request_window_transfer(tab_id, cx) {
                self.cancel_secondary_close(cx);
            }
        } else {
            state.merging = false;
            self.begin_secondary_quit(cx);
        }
    }

    fn begin_secondary_quit(&mut self, cx: &mut Context<Self>) {
        let accepted = self.request_quit(super::QuitIntent::Exit, cx);
        if !accepted && self.pending_quit_intent.is_none() && !self.host_shutdown_requested {
            self.cancel_secondary_close(cx);
        }
    }

    pub fn begin_secondary_session_shutdown(
        &mut self,
        deadline: std::time::Instant,
        cx: &mut Context<Self>,
    ) {
        if !matches!(self.window_role, WindowRole::Secondary { .. }) {
            return;
        }
        if self.secondary_close.is_none() {
            if !self.host_shutdown_requested {
                return;
            }
            self.secondary_close = Some(SecondaryCloseState {
                round_id: None,
                remaining_tabs: Default::default(),
                merging: false,
            });
        }
        let requests = self
            .workspace_runtime
            .panes()
            .filter_map(|(pane_id, pane)| {
                pane.session_id
                    .as_ref()
                    .map(|session_id| (pane_id.clone(), session_id.clone(), pane.phase))
            })
            .collect::<Vec<_>>();
        if requests.iter().any(|(_, _, phase)| {
            !matches!(
                phase,
                RuntimePanePhase::Ready | RuntimePanePhase::CloseFailed
            )
        }) {
            self.report_quit_failure(
                super::QuitIntent::Exit,
                "The terminal resource is still busy; the window was not closed.",
                cx,
            );
            self.cancel_secondary_close(cx);
            return;
        }
        let mut closing = Vec::with_capacity(requests.len());
        for (pane_id, session_id, _) in requests {
            match self.workspace_runtime.begin_close(&pane_id) {
                Ok(current) if current == session_id => {
                    self.cancel_workspace_session_input_for_close(&session_id, cx);
                    closing.push((pane_id, session_id));
                }
                _ => {
                    for (pane_id, session_id) in &closing {
                        let _ = self
                            .workspace_runtime
                            .mark_close_failed(pane_id, session_id);
                    }
                    self.report_quit_failure(
                        super::QuitIntent::Exit,
                        "Terminal close ownership changed; the window was not closed.",
                        cx,
                    );
                    self.cancel_secondary_close(cx);
                    return;
                }
            }
        }
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let retained = closing.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    let mut results = Vec::with_capacity(closing.len());
                    let deadline =
                        dustterm_application::sessions::SessionDeadline::from_std(deadline);
                    for (pane_id, session_id) in closing {
                        let outcome = sessions
                            .close_until(session_id.clone(), deadline)
                            .await
                            .map_err(|error| crate::locale::static_text(error.public_message()).to_owned());
                        results.push((pane_id, session_id, outcome));
                    }
                    Ok(results)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                let results = match result {
                    Ok(results) => results,
                    Err(error) => {
                        for (pane_id, session_id) in &retained {
                            let _ = root
                                .workspace_runtime
                                .mark_close_failed(pane_id, session_id);
                        }
                        root.report_quit_failure(
                            super::QuitIntent::Exit,
                            crate::locale::static_text(error.public_message()).to_owned(),
                            cx,
                        );
                        root.cancel_secondary_close(cx);
                        return;
                    }
                };
                let mut failure = None;
                for (pane_id, session_id, outcome) in results {
                    match outcome {
                        Ok(()) => {
                            if let Some(watch) =
                                root.session_watch_cancellations.remove(&session_id)
                            {
                                watch.cancel();
                            }
                            if !matches!(
                                root.workspace_runtime
                                    .remove_closed_session(&pane_id, &session_id),
                                Ok(true)
                            ) {
                                failure = Some("The terminal is closed, but its window resource state could not be cleaned up.".to_owned());
                            }
                        }
                        Err(message) => {
                            let _ = root
                                .workspace_runtime
                                .mark_close_failed(&pane_id, &session_id);
                            failure = Some(message);
                        }
                    }
                }
                if let Some(message) = failure {
                    root.report_quit_failure(super::QuitIntent::Exit, message, cx);
                    root.cancel_secondary_close(cx);
                    return;
                }
                let Some(state) = root.secondary_close.take() else {
                    return;
                };
                let WindowRole::Secondary { window_id } = root.window_role else {
                    return;
                };
                match state.round_id {
                    Some(round_id) => cx.emit(RootViewEvent::SecondaryWindowCloseReadyForRound {
                        window_id,
                        round_id,
                    }),
                    None => cx.emit(RootViewEvent::SecondaryWindowCloseReady { window_id }),
                }
            });
        })
        .detach();
    }

    pub fn accept_window_transfer(
        &mut self,
        transfer: &DetachedTabTransfer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.install_window_transfer(transfer, false, window, cx)
    }

    pub fn rollback_window_transfer(
        &mut self,
        transfer: &DetachedTabTransfer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.pending_window_transfer.as_ref() != Some(transfer) {
            return false;
        }
        if !self.install_window_transfer(transfer, true, window, cx) {
            return false;
        }
        self.pending_window_transfer = None;
        self.status = Some(crate::locale::text(
            "The tab could not be moved; the original terminal was retained.",
        ));
        self.persist_workspace_snapshot(cx);
        if self
            .secondary_close
            .as_ref()
            .is_some_and(|state| state.merging)
        {
            self.cancel_secondary_close(cx);
        }
        true
    }

    pub fn finish_window_transfer(
        &mut self,
        transfer: &DetachedTabTransfer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.pending_window_transfer.as_ref() != Some(transfer) || transfer.tab_id().is_some() {
            return false;
        }
        if !self
            .workspace_controller
            .as_mut()
            .is_some_and(|controller| controller.finish_terminal_tab_transfer())
        {
            self.status = Some("The terminal moved to the target window, but the source workspace is still locked for the move.".into());
            cx.notify();
            return false;
        }
        self.pending_window_transfer = None;
        self.persist_workspace_snapshot(cx);
        self.refresh_workspace_views(cx);
        if self
            .secondary_close
            .as_ref()
            .is_some_and(|state| state.merging)
        {
            self.continue_secondary_merge(cx);
        } else if matches!(self.window_role, WindowRole::Secondary { .. })
            && self
                .workspace_controller
                .as_ref()
                .is_some_and(|controller| controller.snapshot().terminal_tabs.is_empty())
            && !self.sftp_workbench_tab_open
            && !self.preferences_tab_open
        {
            self.request_secondary_window_close(None, window, cx);
        }
        true
    }

    fn install_window_transfer(
        &mut self,
        transfer: &DetachedTabTransfer,
        rollback: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(payload) = transfer.take() else {
            return false;
        };
        if self.host_shutdown_requested
            || self.workspace_controller.is_none()
            || !transfer_payload_is_complete(&payload)
            || !self
                .workspace_runtime
                .can_insert_detached_terminal_tab(&payload.runtime)
        {
            let _ = transfer.put_back(payload);
            return false;
        }
        let DetachedTabPayload {
            metadata,
            runtime,
            panes,
            bindings,
            subscriptions,
        } = payload;
        let tab_id = metadata.tab.id().clone();
        let original_snapshot = self
            .workspace_controller
            .as_ref()
            .map(|controller| controller.snapshot().clone());
        let accepted = self
            .workspace_controller
            .as_mut()
            .is_some_and(|controller| {
                controller
                    .insert_detached_terminal_tab(&metadata, rollback)
                    .is_ok()
            });
        if !accepted {
            let _ = transfer.put_back(DetachedTabPayload {
                metadata,
                runtime,
                panes,
                bindings,
                subscriptions,
            });
            return false;
        }
        if let Err((_, runtime)) = self.workspace_runtime.insert_detached_terminal_tab(runtime) {
            let runtime = *runtime;
            if let (Some(controller), Some(snapshot)) =
                (self.workspace_controller.as_mut(), original_snapshot)
            {
                let _ = controller.synchronize_snapshot(snapshot);
            }
            let _ = transfer.put_back(DetachedTabPayload {
                metadata,
                runtime,
                panes,
                bindings,
                subscriptions,
            });
            return false;
        }
        for binding in &bindings {
            let retired = self
                .workspace_runtime
                .pane_for_session(&binding.session_id)
                .and_then(|pane_id| self.workspace_runtime.pane(pane_id))
                .is_some_and(|pane| pane.retired_history_binding.as_ref() == Some(binding));
            if retired {
                self.terminal_view_bindings
                    .insert(binding.session_id.clone(), binding.clone());
            }
        }
        for (session_id, subscription) in subscriptions {
            let Some(pane_id) = self
                .workspace_runtime
                .pane_for_session(&session_id)
                .cloned()
            else {
                continue;
            };
            self.start_transferred_session_watch(
                tab_id.clone(),
                pane_id.clone(),
                session_id.clone(),
                subscription,
                cx,
            );
            self.restore_kept_workspace_pane_input(&tab_id, &pane_id, cx);
            self.refresh_session_reconnect_state(tab_id.clone(), pane_id, cx);
        }
        self.refresh_workspace_views(cx);
        let active = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.snapshot().active_tab_id.as_ref())
            == Some(&tab_id);
        if active && !rollback {
            self.activate_workspace_tab(&tab_id, window, cx);
        }
        if !rollback {
            self.persist_workspace_snapshot(cx);
        }
        cx.notify();
        true
    }

    fn start_transferred_session_watch(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        session_id: SessionId,
        subscription: SessionSubscription,
        cx: &mut Context<Self>,
    ) {
        let cancellation = CancellationToken::new();
        if let Some(previous) = self
            .session_watch_cancellations
            .insert(session_id.clone(), cancellation.clone())
        {
            previous.cancel();
        }
        self.watch_workspace_terminal_session(
            super::terminal_open::WorkspaceTerminalWatchRequest {
                tab_id,
                pane_id,
                session_id,
                subscription,
                cancellation,
            },
            cx,
        );
    }

    fn window_close_associated_blocker(
        &self,
        tab_id: &TabId,
        cx: &mut Context<Self>,
    ) -> Option<&'static str> {
        if self.window_transfer_broadcast_blocked(tab_id) {
            return Some("Finish the group send draft, synchronized input or unconfirmed results of this tab first.");
        }
        self.window_transfer_tool_blocker(tab_id, cx)
    }

    fn window_transfer_associated_blocker(
        &self,
        tab_id: &TabId,
        cx: &mut Context<Self>,
    ) -> Option<&'static str> {
        if self.window_transfer_broadcast_blocked(tab_id) {
            return Some("Finish the group send draft, synchronized input or unconfirmed results of this tab first.");
        }
        self.window_transfer_tool_blocker(tab_id, cx)
    }

    fn window_transfer_sources(
        &self,
        tab_id: &TabId,
        cx: &mut Context<Self>,
    ) -> Result<Vec<(PaneId, SessionId)>, &'static str> {
        if let Some(message) = self.window_transfer_associated_blocker(tab_id, cx) {
            return Err(message);
        }
        if self.window_coordinator.is_none() {
            return Err("The current window is not connected to the window coordinator.");
        }
        if self.host_shutdown_requested
            || self.pending_quit_intent.is_some()
            || self.is_creating_session()
            || self.pending_window_transfer.is_some()
        {
            return Err("Wait for the current window's operation to finish before moving the tab.");
        }
        let controller = self
            .workspace_controller
            .as_ref()
            .ok_or("The workspace is not ready.")?;
        if controller.pending_resource_operation().is_some()
            || controller.pending_close_batch_remaining_count().is_some()
            || matches!(controller.persistence_state(),
                crate::features::workspace_controller::WorkspacePersistenceState::Saving { .. }
                | crate::features::workspace_controller::WorkspacePersistenceState::Conflict { .. }
                | crate::features::workspace_controller::WorkspacePersistenceState::OutcomeUnknown { .. }
                | crate::features::workspace_controller::WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. })
            || self.workspace_runtime.orphan_cleanup_for_tab(tab_id).next().is_some()
        {
            return Err("Finish saving, closing or cleaning up the workspace first.");
        }
        let layout = controller
            .snapshot()
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)
            .and_then(WorkspaceSessionTab::terminal_layout)
            .ok_or("The target terminal tab no longer exists.")?;
        let mut sources = Vec::new();
        for pane_id in layout.pane_ids() {
            let pane = self
                .workspace_runtime
                .pane(&pane_id)
                .ok_or("The terminal split runtime is no longer valid.")?;
            if pane.tab_id != *tab_id
                || matches!(
                    pane.phase,
                    RuntimePanePhase::Closing | RuntimePanePhase::CloseFailed
                )
                || self.workspace_resource_operations.contains_key(&pane_id)
            {
                return Err("Finish the resource operation of this terminal first.");
            }
            if let Some(session_id) = &pane.session_id {
                if !self.session_commands.is_idle(session_id)
                    || self.pane_input_binding_requests.contains_key(session_id)
                    || self
                        .session_action_projection(&pane_id)
                        .is_none_or(|action| action.busy)
                {
                    return Err("The terminal is handling input or a connection change; try again later.");
                }
                sources.push((pane_id, session_id.clone()));
            } else if self.workspace_restore_cancellations.contains_key(&pane_id) {
                return Err("The terminal is being restored; try again later.");
            }
        }
        Ok(sources)
    }

    pub(super) fn request_window_transfer(
        &mut self,
        tab_id: TabId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.window_transfer_preparing.is_some() {
            self.status = Some("Another tab is being prepared for a window move.".into());
            cx.notify();
            return false;
        }
        let sources = match self.window_transfer_sources(&tab_id, cx) {
            Ok(sources) => sources,
            Err(message) => {
                self.status = Some(message.into());
                cx.notify();
                return false;
            }
        };
        self.window_transfer_preparing = Some(tab_id.clone());
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let expected = sources.clone();
        let requested_tab = tab_id.clone();
        let source_window = self.window_handle;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    let mut prepared = Vec::with_capacity(sources.len());
                    for (pane_id, session_id) in sources {
                        if cancellation.is_cancelled() {
                            return Err(AppError::cancelled("The window move was cancelled"));
                        }
                        let context = sessions
                            .terminal_command_context(session_id.clone())
                            .await?;
                        let owner = SessionOwner::Ui {
                            tab_id: requested_tab.clone(),
                            pane_id,
                        };
                        if context.session_id != session_id || context.owner != owner {
                            return Err(AppError::conflict("The terminal move target changed"));
                        }
                        let subscription = sessions.subscribe(session_id.clone()).await?;
                        prepared.push((
                            UiSessionBinding {
                                session_id,
                                owner,
                                session_generation: context.session_generation,
                            },
                            subscription,
                        ));
                    }
                    Ok(prepared)
                })
                .await;
            let _ = cx.update_window(source_window, |_, window, app| {
                let _ = this.update(app, |root, cx| {
                    if root.window_transfer_preparing.as_ref() != Some(&tab_id) {
                        return;
                    }
                    root.window_transfer_preparing = None;
                    let prepared = match result {
                        Ok(prepared) => prepared,
                        Err(error) => {
                            root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                            if root
                                .secondary_close
                                .as_ref()
                                .is_some_and(|state| state.merging)
                            {
                                root.cancel_secondary_close(cx);
                            }
                            cx.notify();
                            return;
                        }
                    };
                    let current_sources = match root.window_transfer_sources(&tab_id, cx) {
                        Ok(sources) => sources,
                        Err(message) => {
                            root.status = Some(message.into());
                            if root
                                .secondary_close
                                .as_ref()
                                .is_some_and(|state| state.merging)
                            {
                                root.cancel_secondary_close(cx);
                            }
                            cx.notify();
                            return;
                        }
                    };
                    if current_sources != expected
                        || prepared.iter().any(|(binding, _)| {
                            root.terminal_view_bindings
                                .get(&binding.session_id)
                                .is_some_and(|current| current != binding)
                        })
                    {
                        root.status = Some("The terminal state changed; move the tab again.".into());
                        if root
                            .secondary_close
                            .as_ref()
                            .is_some_and(|state| state.merging)
                        {
                            root.cancel_secondary_close(cx);
                        }
                        cx.notify();
                        return;
                    }
                    let metadata = match root
                        .workspace_controller
                        .as_mut()
                        .ok_or_else(|| AppError::conflict("The workspace is closed"))
                        .and_then(|controller| controller.detach_terminal_tab(&tab_id))
                    {
                        Ok(metadata) => metadata,
                        Err(error) => {
                            root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                            if root
                                .secondary_close
                                .as_ref()
                                .is_some_and(|state| state.merging)
                            {
                                root.cancel_secondary_close(cx);
                            }
                            cx.notify();
                            return;
                        }
                    };
                    let runtime = match root.workspace_runtime.detach_terminal_tab(&tab_id) {
                        Ok(runtime) => runtime,
                        Err(_) => {
                            let restored =
                                root.workspace_controller
                                    .as_mut()
                                    .is_some_and(|controller| {
                                        controller
                                            .insert_detached_terminal_tab(&metadata, true)
                                            .is_ok()
                                    });
                            root.status = Some(if restored {
                                "The terminal runtime cannot be moved safely; the original tab was kept.".into()
                            } else {
                                "The original window still holds the terminal, but restoring the tab state failed.".into()
                            });
                            root.refresh_workspace_views(cx);
                            if root
                                .secondary_close
                                .as_ref()
                                .is_some_and(|state| state.merging)
                            {
                                root.cancel_secondary_close(cx);
                            }
                            cx.notify();
                            return;
                        }
                    };
                    let mut bindings = Vec::with_capacity(prepared.len());
                    let mut subscriptions = Vec::with_capacity(prepared.len());
                    for (binding, subscription) in prepared {
                        if let Some(watch) =
                            root.session_watch_cancellations.remove(&binding.session_id)
                        {
                            watch.cancel();
                        }
                        if let dustterm_domain::sessions::SessionOwner::Ui { pane_id, .. } =
                            &binding.owner
                        {
                            root.session_reconnect.cancel_for_pane(pane_id);
                            root.terminal_link_discovery_caches.remove(pane_id);
                        }
                        root.invalidate_pane_input_handler(&binding.session_id, cx);
                        if let Some(tools) = root.workspace_tools.remove(&binding.session_id) {
                            root.terminal_tools_runtime.cancel_source(tools.entity_id());
                        }
                        root.workspace_tool_subscriptions
                            .remove(&binding.session_id);
                        subscriptions.push((binding.session_id.clone(), subscription));
                        bindings.push(binding);
                    }
                    root.workspace_renders.remove(&tab_id);
                    root.workspace_render_subscriptions.remove(&tab_id);
                    let transfer =
                        DetachedTabTransfer::new(metadata, runtime, bindings, subscriptions);
                    root.pending_window_transfer = Some(transfer.clone());
                    root.refresh_workspace_views(cx);
                    root.reconcile_tab_tool_contents(window, cx);
                    match root.window_role {
                        WindowRole::Primary => {
                            cx.emit(RootViewEvent::DetachTabToNewWindow(transfer))
                        }
                        WindowRole::Secondary { .. } => {
                            cx.emit(RootViewEvent::MergeTabToPrimaryWindow(transfer))
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        true
    }
}
