//! Draws nested splits.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

use gpui_kit::{
    AnyElement, AppContext as _, Bounds, ClickEvent, Context, Entity, EventEmitter, IntoElement,
    Pixels, Render, SharedString, Subscription, Window, component::button::Button, div, prelude::*,
    px,
};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionTarget,
    workspace::TerminalLayoutNode,
};
use dustterm_terminal::snapshot::RenderSnapshot;

use super::session_reconnect::SessionActionProjection;
use super::workspace_runtime::RuntimePanePhase;
use crate::{
    features::host_picker::HostPickerPopoverProjection,
    features::workspace_broadcast::PaneBroadcastProjection,
    features::workspace_controller::WorkspaceResourceOperation,
    features::workspace_panes::{
        PaneHeaderProjection, PaneMoreAction, PaneRecordingAction, PaneRecordingProjection,
        PaneSessionActionKind, PaneSessionActionProjection, SplitCandidatePreview,
        SplitCandidateProbeContext, WorkspacePaneEvent, WorkspacePaneRecordingEvent,
        WorkspacePaneSessionActionEvent, WorkspacePaneTerminalActionEvent, WorkspacePanes,
    },
    theme::ThemeTokens,
};

#[derive(Clone)]
pub(super) struct WorkspacePaneProjection {
    pub pane_id: PaneId,
    pub title: SharedString,
    pub session_id: Option<SessionId>,
    pub target: Option<SessionTarget>,
    pub snapshot: Option<RenderSnapshot>,
    pub status: Option<SharedString>,
    pub is_closing: bool,
    pub split_candidate_cancelable: bool,
    pub close_operation_pending: bool,
    pub close_operation_failure: Option<CloseOperationFailureScope>,
    pub split_enabled: bool,
    pub serial_port: bool,
    pub session_action: Option<SessionActionProjection>,
    pub session_disconnected: bool,
    pub clear_shortcut: Option<String>,
    pub filter_open: bool,
    pub serial_controls_open: bool,
    pub broadcast: PaneBroadcastProjection,
    pub recording: PaneRecordingProjection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CloseOperationFailureScope {
    Pane,
    Tab,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum WorkspaceRenderEvent {
    Pane {
        tab_id: TabId,
        event: WorkspacePaneEvent,
    },
    RetryPane {
        tab_id: TabId,
        pane_id: PaneId,
    },
    KeepPane {
        tab_id: TabId,
        pane_id: PaneId,
    },
    KeepTab {
        tab_id: TabId,
        pane_id: PaneId,
    },
    ReconnectPane {
        tab_id: TabId,
        pane_id: PaneId,
        binding: UiSessionBinding,
    },
    CancelReconnect {
        tab_id: TabId,
        pane_id: PaneId,
        binding: UiSessionBinding,
        attempt_id: Option<u64>,
    },
    CancelSplitCandidate {
        preview: SplitCandidatePreview,
    },
    TerminalAction {
        tab_id: TabId,
        pane_id: PaneId,
        action: PaneMoreAction,
    },
    RecordingAction {
        tab_id: TabId,
        pane_id: PaneId,
        action: PaneRecordingAction,
    },
}

type PaneContentRenderer = dyn for<'a> Fn(
        &WorkspacePaneProjection,
        Option<SplitCandidateProbeContext>,
        &mut Window,
        &mut Context<'a, WorkspacePanes>,
    ) -> AnyElement
    + 'static;

type RetryEmitter = dyn for<'a> Fn(TabId, PaneId, &mut Context<'a, WorkspacePanes>) + 'static;

type ReconnectEmitter =
    dyn for<'a> Fn(WorkspaceRenderEvent, &mut Context<'a, WorkspacePanes>) + 'static;

pub(super) struct SplitCandidateRenderContext {
    pub preview: Option<SplitCandidatePreview>,
    pub source_bounds: Option<(u64, Bounds<Pixels>)>,
    pub interaction_locked: bool,
}

pub(super) struct WorkspaceRenderProjection {
    pub layout: TerminalLayoutNode,
    pub focused_pane: PaneId,
    pub panes: Vec<WorkspacePaneProjection>,
    pub candidate: SplitCandidateRenderContext,
    pub host_picker: Option<HostPickerPopoverProjection>,
}

pub(super) struct WorkspaceRender {
    tab_id: TabId,
    projections: Rc<RefCell<ProjectionIndex>>,
    host_picker: Rc<RefCell<Option<HostPickerPopoverProjection>>>,
    panes: Entity<WorkspacePanes>,
    _pane_subscription: Subscription,
    _pane_session_action_subscription: Subscription,
    _pane_terminal_action_subscription: Subscription,
    _pane_recording_subscription: Subscription,
}

impl EventEmitter<WorkspaceRenderEvent> for WorkspaceRender {}

impl WorkspaceRender {
    pub(super) fn new(
        tab_id: TabId,
        projection: WorkspaceRenderProjection,
        pane_renderer: impl for<'a> Fn(
            &WorkspacePaneProjection,
            Option<SplitCandidateProbeContext>,
            &mut Window,
            &mut Context<'a, WorkspacePanes>,
        ) -> AnyElement
        + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let WorkspaceRenderProjection {
            layout,
            focused_pane,
            panes: projections,
            candidate,
            host_picker,
        } = projection;
        let projection_index = Rc::new(RefCell::new(ProjectionIndex::build(
            &layout,
            &focused_pane,
            projections,
        )));
        let host_picker_projection = Rc::new(RefCell::new(host_picker));
        let pane_renderer: Rc<PaneContentRenderer> = Rc::new(pane_renderer);
        let parent = cx.weak_entity();
        let retry_parent = parent.clone();
        let retry_emitter: Rc<RetryEmitter> = Rc::new(move |tab_id, pane_id, cx| {
            let _ = retry_parent.update(cx, |_, cx| {
                cx.emit(WorkspaceRenderEvent::RetryPane { tab_id, pane_id });
            });
        });
        let reconnect_parent = parent.clone();
        let reconnect_emitter: Rc<ReconnectEmitter> = Rc::new(move |event, cx| {
            let _ = reconnect_parent.update(cx, |_, cx| cx.emit(event));
        });
        let pane_index = Rc::clone(&projection_index);
        let pane_content = Rc::clone(&pane_renderer);
        let pane_retry = Rc::clone(&retry_emitter);
        let pane_reconnect = Rc::clone(&reconnect_emitter);
        let pane_tab_id = tab_id.clone();
        let pane_projection = PaneProjectionContext {
            tab_id: pane_tab_id,
            projections: pane_index,
            renderer: pane_content,
            retry_emitter: pane_retry,
            reconnect_emitter: pane_reconnect,
        };
        let initial_layout = layout.clone();
        let initial_focus = focused_pane.clone();
        let title_index = Rc::clone(&projection_index);
        let header_host_picker = Rc::clone(&host_picker_projection);
        let header_tab_id = tab_id.clone();
        let panes = cx.new(|_| {
            WorkspacePanes::new(
                layout,
                focused_pane,
                move |pane_id, probe_context, window, cx| {
                    render_pane_projection(&pane_projection, pane_id, probe_context, window, cx)
                },
                move |pane_id| match title_index.borrow().lookup(pane_id) {
                    Ok(projection) => PaneHeaderProjection {
                        title: projection.title.clone(),
                        split_enabled: projection.split_enabled,
                        serial_port: projection.serial_port,
                        session_action: pane_session_action_projection(&projection),
                        host_picker: header_host_picker.borrow().clone().filter(|picker| {
                            picker.request.tab_id == header_tab_id
                                && picker.request.pane_id == *pane_id
                        }),
                        broadcast: projection.broadcast,
                        recording: projection.recording,
                        session_disconnected: projection.session_disconnected,
                        clear_shortcut: projection.clear_shortcut.clone(),
                        filter_open: projection.filter_open,
                        serial_controls_open: projection.serial_controls_open,
                        candidate_failed: pane_surface_state(&projection)
                            == PaneSurfaceState::Failed,
                    },
                    Err(_) => PaneHeaderProjection {
                        title: crate::locale::text("Local terminal"),
                        split_enabled: false,
                        serial_port: false,
                        session_action: None,
                        host_picker: None,
                        broadcast: PaneBroadcastProjection::default(),
                        recording: PaneRecordingProjection::default(),
                        session_disconnected: false,
                        clear_shortcut: None,
                        filter_open: false,
                        serial_controls_open: false,
                        candidate_failed: false,
                    },
                },
            )
        });
        let event_tab_id = tab_id.clone();
        let pane_subscription =
            cx.subscribe(&panes, move |_, _, event: &WorkspacePaneEvent, cx| {
                cx.emit(WorkspaceRenderEvent::Pane {
                    tab_id: event_tab_id.clone(),
                    event: event.clone(),
                });
            });
        let action_tab_id = tab_id.clone();
        let action_projection = Rc::clone(&projection_index);
        let pane_session_action_subscription = cx.subscribe(
            &panes,
            move |_, _, event: &WorkspacePaneSessionActionEvent, cx| {
                let Some(validated) = action_projection
                    .borrow()
                    .lookup(&event.pane_id)
                    .ok()
                    .and_then(|projection| validated_pane_session_action(&projection, event))
                else {
                    return;
                };
                match validated {
                    PaneSessionActionKind::Reconnect => {
                        cx.emit(WorkspaceRenderEvent::ReconnectPane {
                            tab_id: action_tab_id.clone(),
                            pane_id: event.pane_id.clone(),
                            binding: event.binding.clone(),
                        });
                    }
                    PaneSessionActionKind::CancelReconnect => {
                        cx.emit(WorkspaceRenderEvent::CancelReconnect {
                            tab_id: action_tab_id.clone(),
                            pane_id: event.pane_id.clone(),
                            binding: event.binding.clone(),
                            attempt_id: event.attempt_id,
                        });
                    }
                }
            },
        );
        let terminal_action_tab_id = tab_id.clone();
        let terminal_action_projection = Rc::clone(&projection_index);
        let pane_terminal_action_subscription = cx.subscribe(
            &panes,
            move |_, _, event: &WorkspacePaneTerminalActionEvent, cx| {
                if terminal_action_projection
                    .borrow()
                    .lookup(&event.pane_id)
                    .is_err()
                {
                    return;
                }
                cx.emit(WorkspaceRenderEvent::TerminalAction {
                    tab_id: terminal_action_tab_id.clone(),
                    pane_id: event.pane_id.clone(),
                    action: event.action,
                });
            },
        );
        let recording_tab_id = tab_id.clone();
        let recording_projection = Rc::clone(&projection_index);
        let pane_recording_subscription = cx.subscribe(
            &panes,
            move |_, _, event: &WorkspacePaneRecordingEvent, cx| {
                if recording_projection
                    .borrow()
                    .lookup(&event.pane_id)
                    .is_err()
                {
                    return;
                }
                cx.emit(WorkspaceRenderEvent::RecordingAction {
                    tab_id: recording_tab_id.clone(),
                    pane_id: event.pane_id.clone(),
                    action: event.action,
                });
            },
        );
        panes.update(cx, |panes, cx| {
            panes.set_projection(
                initial_layout,
                initial_focus,
                candidate.preview,
                candidate.source_bounds,
                candidate.interaction_locked,
                cx,
            );
        });

        Self {
            tab_id,
            projections: projection_index,
            host_picker: host_picker_projection,
            panes,
            _pane_subscription: pane_subscription,
            _pane_session_action_subscription: pane_session_action_subscription,
            _pane_terminal_action_subscription: pane_terminal_action_subscription,
            _pane_recording_subscription: pane_recording_subscription,
        }
    }

    pub(super) fn set_projection(
        &mut self,
        projection: WorkspaceRenderProjection,
        cx: &mut Context<Self>,
    ) {
        let WorkspaceRenderProjection {
            layout,
            focused_pane,
            panes: projections,
            candidate,
            host_picker,
        } = projection;
        *self.projections.borrow_mut() =
            ProjectionIndex::build(&layout, &focused_pane, projections);
        *self.host_picker.borrow_mut() = host_picker;
        self.panes.update(cx, |panes, cx| {
            panes.set_projection(
                layout,
                focused_pane,
                candidate.preview,
                candidate.source_bounds,
                candidate.interaction_locked,
                cx,
            );
        });
        cx.notify();
    }

    pub(super) fn invalidate_pane_contents(&mut self, cx: &mut Context<Self>) {
        self.panes
            .update(cx, |panes, cx| panes.invalidate_pane_contents(cx));
    }

    pub(super) fn toggle_pane_zoom(&mut self, pane_id: &PaneId, cx: &mut Context<Self>) -> bool {
        self.panes
            .update(cx, |panes, cx| panes.toggle_pane_zoom(pane_id, cx))
    }

    pub(super) fn reset_resizable_after_keyboard(&mut self, cx: &mut Context<Self>) {
        self.panes
            .update(cx, |panes, cx| panes.reset_resizable_after_keyboard(cx));
    }

    pub(super) fn measured_pane_bounds(
        &self,
        pane_id: &PaneId,
        cx: &gpui_kit::App,
    ) -> Option<(u64, Bounds<Pixels>)> {
        self.panes.read(cx).measured_pane_bounds(pane_id)
    }

    pub(super) fn split_candidate_matches(
        &self,
        preview: &SplitCandidatePreview,
        layout_generation: u64,
        cx: &gpui_kit::App,
    ) -> bool {
        self.panes
            .read(cx)
            .candidate_matches(preview, layout_generation)
    }
}

impl Render for WorkspaceRender {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        let has_issues = self.projections.borrow().has_issues();
        let mut root = div()
            .id(format!("workspace-render-{}", self.tab_id.as_str()))
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden();

        if has_issues {
            root = root.child(
                div()
                    .id("workspace-projection-warning")
                    .w_full()
                    .px_3()
                    .py_1()
                    .bg(theme.sidebar)
                    .text_color(theme.error)
                    .child(crate::locale::text(
                        "Pane layout and session state are out of sync; some panes are unavailable.",
                    )),
            );
        }

        root.child(self.panes.clone())
    }
}

struct ProjectionIndex {
    by_pane: BTreeMap<PaneId, WorkspacePaneProjection>,
    expected: BTreeSet<PaneId>,
    missing: BTreeSet<PaneId>,
    duplicates: BTreeSet<PaneId>,
    unexpected_count: usize,
    layout_valid: bool,
    focus_valid: bool,
}

impl ProjectionIndex {
    fn build(
        layout: &TerminalLayoutNode,
        focused_pane: &PaneId,
        projections: Vec<WorkspacePaneProjection>,
    ) -> Self {
        let layout_valid = layout.validate().is_ok();
        let expected = layout.pane_ids().into_iter().collect::<BTreeSet<_>>();
        let focus_valid = expected.contains(focused_pane);
        let mut by_pane = BTreeMap::new();
        let mut duplicates = BTreeSet::new();
        let mut unexpected_count = 0;

        for projection in projections {
            let pane_id = projection.pane_id.clone();
            if !expected.contains(&pane_id) {
                unexpected_count += 1;
                continue;
            }
            if duplicates.contains(&pane_id) {
                continue;
            }
            if by_pane.insert(pane_id.clone(), projection).is_some() {
                by_pane.remove(&pane_id);
                duplicates.insert(pane_id);
            }
        }

        let missing = expected
            .iter()
            .filter(|pane_id| !by_pane.contains_key(*pane_id) && !duplicates.contains(*pane_id))
            .cloned()
            .collect();

        Self {
            by_pane,
            expected,
            missing,
            duplicates,
            unexpected_count,
            layout_valid,
            focus_valid,
        }
    }

    fn has_issues(&self) -> bool {
        !self.layout_valid
            || !self.focus_valid
            || !self.missing.is_empty()
            || !self.duplicates.is_empty()
            || self.unexpected_count != 0
    }

    fn lookup(&self, pane_id: &PaneId) -> Result<WorkspacePaneProjection, ProjectionLookupError> {
        if self.duplicates.contains(pane_id) {
            return Err(ProjectionLookupError::Duplicate);
        }
        if self.missing.contains(pane_id) || !self.expected.contains(pane_id) {
            return Err(ProjectionLookupError::Missing);
        }
        self.by_pane
            .get(pane_id)
            .cloned()
            .ok_or(ProjectionLookupError::Missing)
    }
}

enum ProjectionLookupError {
    Missing,
    Duplicate,
}

fn pane_session_action_projection(
    projection: &WorkspacePaneProjection,
) -> Option<PaneSessionActionProjection> {
    let action = projection.session_action.as_ref()?;
    let can_cancel = action.attempt_id.is_some() || action.auto_reconnecting;
    Some(PaneSessionActionProjection {
        binding: action.binding.clone(),
        kind: if can_cancel {
            PaneSessionActionKind::CancelReconnect
        } else {
            PaneSessionActionKind::Reconnect
        },
        enabled: !action.cancelling && (!action.busy || can_cancel),
        busy: action.busy,
        attempt_id: action.attempt_id,
        auto_reconnecting: action.auto_reconnecting,
        attempt: action.attempt,
        max_attempts: action.max_attempts,
        last_error: action.last_error.clone(),
    })
}

fn validated_pane_session_action(
    projection: &WorkspacePaneProjection,
    event: &WorkspacePaneSessionActionEvent,
) -> Option<PaneSessionActionKind> {
    match event.kind {
        PaneSessionActionKind::Reconnect => projection
            .session_action
            .as_ref()
            .filter(|action| {
                action.binding == event.binding && action.attempt_id.is_none() && !action.busy
            })
            .map(|_| PaneSessionActionKind::Reconnect),
        PaneSessionActionKind::CancelReconnect => projection
            .session_action
            .as_ref()
            .filter(|action| {
                action.binding == event.binding
                    && !action.cancelling
                    && ((action.attempt_id.is_some() && event.attempt_id == action.attempt_id)
                        || (action.attempt_id.is_none()
                            && action.auto_reconnecting
                            && event.attempt_id.is_none()))
            })
            .map(|_| PaneSessionActionKind::CancelReconnect),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PaneSurfaceState {
    Ready,
    Restoring,
    Failed,
    SnapshotSessionMismatch,
    Closing,
}

pub(super) fn workspace_pane_projection_status(
    phase: Option<RuntimePanePhase>,
    status: Option<SharedString>,
) -> Option<SharedString> {
    status.or_else(|| match phase {
        Some(RuntimePanePhase::RestoreFailed) => Some(crate::locale::text(
            "This pane failed to restore and can be retried.",
        )),
        Some(RuntimePanePhase::CloseFailed) => Some(crate::locale::text(
            "The terminal did not close and can be retried.",
        )),
        Some(RuntimePanePhase::Closing) => Some(crate::locale::text("Closing this pane…")),
        _ => None,
    })
}

pub(super) const fn workspace_pane_is_closing(phase: Option<RuntimePanePhase>) -> bool {
    matches!(phase, Some(RuntimePanePhase::Closing))
}

fn workspace_pane_status_banner(
    status: Option<SharedString>,
    is_closing: bool,
) -> Option<SharedString> {
    if is_closing {
        Some(crate::locale::text("Closing this pane…"))
    } else {
        status
    }
}

fn pane_surface_state(projection: &WorkspacePaneProjection) -> PaneSurfaceState {
    classify_surface_state(
        projection.session_id.as_ref(),
        projection
            .snapshot
            .as_ref()
            .map(|snapshot| &snapshot.session_id),
        projection.status.is_some(),
        projection.is_closing,
    )
}

fn classify_surface_state(
    session_id: Option<&SessionId>,
    snapshot_session_id: Option<&SessionId>,
    has_error: bool,
    is_closing: bool,
) -> PaneSurfaceState {
    match (session_id, snapshot_session_id) {
        (Some(session_id), Some(snapshot_session_id)) if session_id != snapshot_session_id => {
            PaneSurfaceState::SnapshotSessionMismatch
        }
        _ if is_closing => PaneSurfaceState::Closing,
        (Some(session_id), Some(snapshot_session_id)) if session_id == snapshot_session_id => {
            PaneSurfaceState::Ready
        }
        _ if has_error => PaneSurfaceState::Failed,
        _ => PaneSurfaceState::Restoring,
    }
}

struct PaneProjectionContext {
    tab_id: TabId,
    projections: Rc<RefCell<ProjectionIndex>>,
    renderer: Rc<PaneContentRenderer>,
    retry_emitter: Rc<RetryEmitter>,
    reconnect_emitter: Rc<ReconnectEmitter>,
}

fn render_pane_projection(
    context: &PaneProjectionContext,
    pane_id: &PaneId,
    probe_context: Option<SplitCandidateProbeContext>,
    window: &mut Window,
    cx: &mut Context<WorkspacePanes>,
) -> AnyElement {
    let tab_id = &context.tab_id;
    let projections = &context.projections;
    let renderer = &context.renderer;
    let retry_emitter = &context.retry_emitter;
    let reconnect_emitter = &context.reconnect_emitter;
    let lookup = projections.borrow().lookup(pane_id);
    let projection = match lookup {
        Ok(projection) => projection,
        Err(ProjectionLookupError::Missing) => {
            return render_placeholder(
                pane_id,
                crate::locale::text("This pane state has not arrived yet and cannot be displayed."),
                None,
                tab_id,
                retry_emitter,
                window,
                cx,
            );
        }
        Err(ProjectionLookupError::Duplicate) => {
            return render_placeholder(
                pane_id,
                crate::locale::text(
                    "Duplicate session state was received for this pane; rendering is paused.",
                ),
                None,
                tab_id,
                retry_emitter,
                window,
                cx,
            );
        }
    };

    if close_operation_blocks_retry_or_measurement(&projection, probe_context.is_some()) {
        let message = projection.status.clone().unwrap_or_else(|| {
            crate::locale::text(
                "This pane is still owned by a close operation. Continue from the close or cleanup controls.",
            )
        });
        if let Some(scope) = projection.close_operation_failure {
            return render_close_failure_placeholder(
                PlaceholderCloseFailure {
                    pane_id,
                    message,
                    scope,
                    tab_id,
                    retry_emitter,
                    event_emitter: reconnect_emitter,
                },
                window,
                cx,
            );
        }
        return render_placeholder(pane_id, message, None, tab_id, retry_emitter, window, cx);
    }

    if let Some(probe_context) = probe_context {
        if pane_id != &probe_context.preview.pane_id {
            return render_placeholder(
                pane_id,
                crate::locale::text(
                    "The split measurement target changed; this placeholder will not start a terminal.",
                ),
                None,
                tab_id,
                retry_emitter,
                window,
                cx,
            );
        }
        if let Some(retry_pane) = candidate_retry_pane(&projection, pane_id) {
            return render_placeholder(
                pane_id,
                projection.status.clone().unwrap_or_else(|| {
                    crate::locale::text("The new pane could not start and can be safely retried.")
                }),
                Some(retry_pane),
                tab_id,
                retry_emitter,
                window,
                cx,
            );
        }
        if matches!(
            pane_surface_state(&projection),
            PaneSurfaceState::Closing | PaneSurfaceState::SnapshotSessionMismatch
        ) {
            return render_placeholder(
                pane_id,
                projection.status.clone().unwrap_or_else(|| {
                    crate::locale::text(
                        "Split resources are being finalized; measurement is paused.",
                    )
                }),
                None,
                tab_id,
                retry_emitter,
                window,
                cx,
            );
        }
        let message = projection.status.clone().unwrap_or_else(|| {
            crate::locale::text(
                "Checking the split layout; cancel and retry if it does not finish.",
            )
        });
        let cancel = Some(PlaceholderCancel {
            pane_id: pane_id.clone(),
            preview: probe_context.preview.clone(),
            discard_candidate: projection.split_candidate_cancelable,
            emitter: reconnect_emitter,
        });
        let probe = renderer(&projection, Some(probe_context), window, cx);
        return render_placeholder_with_probe(
            PlaceholderProbePresentation {
                pane_id,
                message,
                cancel,
                tab_id,
                retry_emitter,
            },
            probe,
            window,
            cx,
        );
    }

    match pane_surface_state(&projection) {
        PaneSurfaceState::Ready => render_ready_pane(&projection, renderer, window, cx),
        PaneSurfaceState::Closing => {
            if projection.session_id.is_some() && projection.snapshot.is_some() {
                render_ready_pane(&projection, renderer, window, cx)
            } else {
                render_placeholder(
                    pane_id,
                    crate::locale::text("Closing this pane…"),
                    None,
                    tab_id,
                    retry_emitter,
                    window,
                    cx,
                )
            }
        }
        PaneSurfaceState::Restoring => {
            let message = crate::locale::text("Restoring this pane session…");
            render_placeholder_with_probe(
                PlaceholderProbePresentation {
                    pane_id,
                    message,
                    cancel: None,
                    tab_id,
                    retry_emitter,
                },
                renderer(&projection, None, window, cx),
                window,
                cx,
            )
        }
        PaneSurfaceState::Failed => render_placeholder(
            pane_id,
            projection
                .status
                .clone()
                .unwrap_or_else(|| crate::locale::text("This pane could not be restored.")),
            projection
                .target
                .as_ref()
                .map(|_| projection.pane_id.clone()),
            tab_id,
            retry_emitter,
            window,
            cx,
        ),
        PaneSurfaceState::SnapshotSessionMismatch => render_placeholder(
            pane_id,
            crate::locale::text(
                "The terminal snapshot does not match this session and was hidden.",
            ),
            None,
            tab_id,
            retry_emitter,
            window,
            cx,
        ),
    }
}

fn close_operation_blocks_retry_or_measurement(
    projection: &WorkspacePaneProjection,
    has_candidate_probe: bool,
) -> bool {
    projection.close_operation_pending
        && (has_candidate_probe
            || projection.close_operation_failure.is_some()
            || pane_surface_state(projection) == PaneSurfaceState::Failed)
}

pub(super) fn close_operation_targets_pane(
    operation: Option<&WorkspaceResourceOperation>,
    pane_id: &PaneId,
) -> bool {
    match operation {
        Some(WorkspaceResourceOperation::ClosePane {
            pane_id: closing_pane,
            ..
        }) => closing_pane == pane_id,
        Some(WorkspaceResourceOperation::CloseTab { pane_ids, .. }) => {
            pane_ids.iter().any(|closing_pane| closing_pane == pane_id)
        }
        Some(WorkspaceResourceOperation::CreatePane { .. }) | None => false,
    }
}

pub(super) fn close_operation_failure_scope(
    failed_operation: Option<&WorkspaceResourceOperation>,
    pane_id: &PaneId,
) -> Option<CloseOperationFailureScope> {
    match failed_operation {
        Some(WorkspaceResourceOperation::ClosePane {
            pane_id: closing_pane,
            ..
        }) if closing_pane == pane_id => Some(CloseOperationFailureScope::Pane),
        Some(WorkspaceResourceOperation::CloseTab { pane_ids, .. })
            if pane_ids.iter().any(|closing_pane| closing_pane == pane_id) =>
        {
            Some(CloseOperationFailureScope::Tab)
        }
        Some(WorkspaceResourceOperation::ClosePane { .. })
        | Some(WorkspaceResourceOperation::CloseTab { .. })
        | Some(WorkspaceResourceOperation::CreatePane { .. })
        | None => None,
    }
}

fn candidate_retry_pane(
    projection: &WorkspacePaneProjection,
    candidate_pane_id: &PaneId,
) -> Option<PaneId> {
    (projection.pane_id == *candidate_pane_id
        && !projection.close_operation_pending
        && projection.session_id.is_none()
        && pane_surface_state(projection) == PaneSurfaceState::Failed)
        .then(|| candidate_pane_id.clone())
}

fn render_ready_pane(
    projection: &WorkspacePaneProjection,
    renderer: &Rc<PaneContentRenderer>,
    window: &mut Window,
    cx: &mut Context<WorkspacePanes>,
) -> AnyElement {
    let content = renderer(projection, None, window, cx);
    let banner = workspace_pane_status_banner(projection.status.clone(), projection.is_closing);
    let theme = ThemeTokens::current(window, cx);
    let mut body = div()
        .id(format!(
            "workspace-pane-status-{}",
            projection.pane_id.as_str()
        ))
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .overflow_hidden();

    if let Some(message) = banner {
        body = body.child(
            div()
                .w_full()
                .px_2()
                .py_1()
                .bg(theme.sidebar)
                .text_color(theme.muted)
                .child(crate::locale::text(message)),
        );
    }

    body.child(div().flex_1().min_h(px(0.)).child(content))
        .into_any_element()
}

struct PlaceholderCancel<'a> {
    pane_id: PaneId,
    preview: SplitCandidatePreview,
    discard_candidate: bool,
    emitter: &'a Rc<ReconnectEmitter>,
}

struct PlaceholderProbePresentation<'a> {
    pane_id: &'a PaneId,
    message: SharedString,
    cancel: Option<PlaceholderCancel<'a>>,
    tab_id: &'a TabId,
    retry_emitter: &'a Rc<RetryEmitter>,
}

fn render_placeholder_with_probe(
    presentation: PlaceholderProbePresentation<'_>,
    probe: AnyElement,
    window: &mut Window,
    cx: &mut Context<WorkspacePanes>,
) -> AnyElement {
    let PlaceholderProbePresentation {
        pane_id,
        message,
        cancel,
        tab_id,
        retry_emitter,
    } = presentation;
    let mut body = div()
        .relative()
        .size_full()
        .child(div().absolute().inset_0().child(probe))
        .child(render_placeholder(
            pane_id,
            message,
            None,
            tab_id,
            retry_emitter,
            window,
            cx,
        ));
    if let Some(cancel) = cancel {
        let emitter = Rc::clone(cancel.emitter);
        let tab_id = tab_id.clone();
        body = body.child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(16.))
                .flex()
                .justify_center()
                .child(
                    Button::new(format!(
                        "workspace-pane-cancel-split-{}",
                        cancel.pane_id.as_str()
                    ))
                    .compact()
                    .icon(gpui_kit::assets::IconName::X)
                    .label(crate::locale::text("Cancel split"))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        let event = if cancel.discard_candidate {
                            WorkspaceRenderEvent::CancelSplitCandidate {
                                preview: cancel.preview.clone(),
                            }
                        } else {
                            WorkspaceRenderEvent::Pane {
                                tab_id: tab_id.clone(),
                                event: WorkspacePaneEvent::Close(cancel.pane_id.clone()),
                            }
                        };
                        emitter(event, cx);
                    })),
                ),
        );
    }
    body.into_any_element()
}

struct PlaceholderCloseFailure<'a> {
    pane_id: &'a PaneId,
    message: SharedString,
    scope: CloseOperationFailureScope,
    tab_id: &'a TabId,
    retry_emitter: &'a Rc<RetryEmitter>,
    event_emitter: &'a Rc<ReconnectEmitter>,
}

fn render_close_failure_placeholder(
    presentation: PlaceholderCloseFailure<'_>,
    window: &mut Window,
    cx: &mut Context<WorkspacePanes>,
) -> AnyElement {
    let PlaceholderCloseFailure {
        pane_id,
        message,
        scope,
        tab_id,
        retry_emitter,
        event_emitter,
    } = presentation;
    let theme = ThemeTokens::current(window, cx);
    let retry_tab = tab_id.clone();
    let retry_pane = pane_id.clone();
    let retry_action = Rc::clone(retry_emitter);
    let keep_event = match scope {
        CloseOperationFailureScope::Pane => WorkspaceRenderEvent::KeepPane {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        },
        CloseOperationFailureScope::Tab => WorkspaceRenderEvent::KeepTab {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        },
    };
    let keep_label = match scope {
        CloseOperationFailureScope::Pane => crate::locale::text("Keep terminal"),
        CloseOperationFailureScope::Tab => crate::locale::text("Keep tab"),
    };
    let keep_action = Rc::clone(event_emitter);
    div()
        .id(format!("workspace-pane-close-failure-{}", pane_id.as_str()))
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .px_4()
        .bg(theme.materials.workspace)
        .text_color(theme.muted)
        .child(crate::locale::text(message))
        .child(
            div()
                .flex()
                .gap_2()
                .child(
                    Button::new(format!("workspace-pane-retry-close-{}", pane_id.as_str()))
                        .compact()
                        .icon(gpui_kit::assets::IconName::RefreshCw)
                        .label(crate::locale::text("Retry close"))
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            retry_action(retry_tab.clone(), retry_pane.clone(), cx);
                        })),
                )
                .child(
                    Button::new(format!("workspace-pane-keep-{}", pane_id.as_str()))
                        .compact()
                        .icon(gpui_kit::assets::IconName::ArrowLeft)
                        .label(keep_label)
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            keep_action(keep_event.clone(), cx);
                        })),
                ),
        )
        .into_any_element()
}

fn render_placeholder(
    pane_id: &PaneId,
    message: SharedString,
    retry_pane: Option<PaneId>,
    tab_id: &TabId,
    retry_emitter: &Rc<RetryEmitter>,
    window: &mut Window,
    cx: &mut Context<WorkspacePanes>,
) -> AnyElement {
    let theme = ThemeTokens::current(window, cx);
    let mut body = div()
        .id(format!("workspace-pane-placeholder-{}", pane_id.as_str()))
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .px_4()
        .bg(theme.materials.workspace)
        .text_color(theme.muted)
        .child(crate::locale::text(message));

    if let Some(retry_pane) = retry_pane {
        let retry_tab = tab_id.clone();
        let retry_action = Rc::clone(retry_emitter);
        body = body.child(
            Button::new(format!("workspace-pane-retry-{}", retry_pane.as_str()))
                .compact()
                .icon(gpui_kit::assets::IconName::RefreshCw)
                .label(crate::locale::text("Retry restore"))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    retry_action(retry_tab.clone(), retry_pane.clone(), cx);
                })),
        );
    }

    body.into_any_element()
}

#[cfg(test)]
#[path = "../../tests/unit/root_workspace_render.rs"]
mod tests;
