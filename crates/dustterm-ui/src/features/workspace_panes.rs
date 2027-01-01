//! Nested terminal splits with draggable borders.

use gpui_kit::base::Selectable as _;
use std::{
    cell::RefCell,
    collections::{BTreeSet, HashMap},
    rc::Rc,
};

use gpui_kit::base::ElementExt as _;
use gpui_kit::{
    Anchor, AnyElement, AppContext as _, Bounds, ClickEvent, Context, Entity, EventEmitter,
    FocusHandle, Hsla, InteractiveElement as _, IntoElement, MouseButton, Pixels, Render,
    SharedString, StatefulInteractiveElement as _, StyleRefinement, Window,
    assets::IconName,
    component::resizable::{ResizableState, h_resizable, resizable_panel, v_resizable},
    component::{
        Disableable as _,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
        checkbox::Checkbox,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
        spinner::Spinner,
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px,
};
use dustterm_application::sessions::{UiSessionBinding, logging::SessionLogFormat};
use dustterm_domain::{
    identity::{PaneId, TabId},
    sessions::TerminalSize,
    workspace::{SplitDirection, SplitLayoutSizes, TerminalLayoutNode},
};

use crate::{
    features::{
        host_picker::{HostPickerPopoverConfig, HostPickerPopoverProjection, host_picker_popover},
        workspace_broadcast::PaneBroadcastProjection,
    },
    keybindings::KeybindingAction,
    theme::ThemeTokens,
};

pub(crate) type PaneRenderer = dyn for<'a> Fn(
        &PaneId,
        Option<SplitCandidateProbeContext>,
        &mut Window,
        &mut Context<'a, WorkspacePanes>,
    ) -> gpui_kit::AnyElement
    + 'static;

pub(crate) type PaneTitleRenderer = dyn Fn(&PaneId) -> PaneHeaderProjection + 'static;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PaneRecordingProjection {
    pub(crate) available: bool,
    pub(crate) active: bool,
    pub(crate) pending: bool,
    pub(crate) format: Option<SessionLogFormat>,
}

#[derive(Clone)]
pub(crate) struct PaneHeaderProjection {
    pub(crate) title: SharedString,
    pub(crate) split_enabled: bool,
    /// Only one terminal can have a serial port open: no buttons for splitting.
    pub(crate) serial_port: bool,
    pub(crate) session_action: Option<PaneSessionActionProjection>,
    pub(crate) host_picker: Option<HostPickerPopoverProjection>,
    pub(crate) broadcast: PaneBroadcastProjection,
    pub(crate) recording: PaneRecordingProjection,
    pub(crate) session_disconnected: bool,
    pub(crate) candidate_failed: bool,
    pub(crate) clear_shortcut: Option<String>,
    pub(crate) filter_open: bool,
    pub(crate) serial_controls_open: bool,
}

#[derive(Clone)]
pub(crate) struct PaneSessionActionProjection {
    pub(crate) binding: UiSessionBinding,
    pub(crate) kind: PaneSessionActionKind,
    pub(crate) enabled: bool,
    pub(crate) busy: bool,
    pub(crate) attempt_id: Option<u64>,
    pub(crate) auto_reconnecting: bool,
    pub(crate) attempt: u8,
    pub(crate) max_attempts: u8,
    pub(crate) last_error: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PaneSessionActionKind {
    Reconnect,
    CancelReconnect,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SplitCandidatePreview {
    pub(crate) operation_id: String,
    pub(crate) tab_id: TabId,
    pub(crate) source_pane_id: PaneId,
    pub(crate) pane_id: PaneId,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SplitCandidateMeasurement {
    pub(crate) preview: SplitCandidatePreview,
    pub(crate) layout_generation: u64,
    pub(crate) size: TerminalSize,
}

#[derive(Clone)]
pub(crate) struct SplitCandidateProbeContext {
    pub(crate) preview: SplitCandidatePreview,
    pub(crate) layout_generation: u64,
    pub(crate) ancestors: Vec<SplitResizerAncestorProbe>,
}

#[derive(Clone)]
pub(crate) struct SplitResizerAncestorProbe {
    pub(crate) split_id: String,
    pub(crate) direction: SplitDirection,
    pub(crate) child_index: usize,
    pub(crate) state: Entity<ResizableState>,
    pub(crate) group_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    pub(crate) child_bounds: Rc<RefCell<Vec<Option<Bounds<Pixels>>>>>,
}

type PaneBoundsCache = Rc<RefCell<HashMap<PaneId, (u64, Bounds<Pixels>)>>>;

struct CandidateMeasureFrame {
    group_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    child_bounds: Rc<RefCell<Vec<Option<Bounds<Pixels>>>>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkspacePaneEvent {
    Activate(PaneId),
    Split {
        pane_id: PaneId,
        direction: SplitDirection,
        before: bool,
    },
    ChooseSplitTarget {
        pane_id: PaneId,
        direction: SplitDirection,
        before: bool,
    },
    CancelSplitTarget {
        pane_id: PaneId,
        direction: SplitDirection,
        before: bool,
        request_generation: u64,
    },
    ToggleBroadcastTarget {
        pane_id: PaneId,
    },
    ShowBroadcast {
        pane_id: PaneId,
    },
    Close(PaneId),
    CloseFromKeyboard {
        pane_id: PaneId,
        close_focus: FocusHandle,
    },
    Swap {
        first: PaneId,
        second: PaneId,
    },
    Resize {
        split_id: String,
        sizes: SplitLayoutSizes,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorkspacePaneSessionActionEvent {
    pub(crate) pane_id: PaneId,
    pub(crate) binding: UiSessionBinding,
    pub(crate) kind: PaneSessionActionKind,
    pub(crate) attempt_id: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PaneMoreAction {
    Keybinding(KeybindingAction),
    Reconnect,
    ExportOutput,
    OpenRecordings,
    ToggleFilter,
    ToggleSerialControls,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorkspacePaneTerminalActionEvent {
    pub(crate) pane_id: PaneId,
    pub(crate) action: PaneMoreAction,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PaneRecordingAction {
    ToggleDefault,
    Start(SessionLogFormat),
    Stop,
    OpenRecordings,
    OpenDirectory,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct WorkspacePaneRecordingEvent {
    pub(crate) pane_id: PaneId,
    pub(crate) action: PaneRecordingAction,
}

pub struct WorkspacePanes {
    layout: TerminalLayoutNode,
    layout_generation: u64,
    active_pane: PaneId,
    zoomed_pane: Option<PaneId>,
    resizable_states: HashMap<String, Entity<ResizableState>>,
    candidate_preview: Option<SplitCandidatePreview>,
    candidate_split_id: Option<String>,
    candidate_seed_extent: Option<Pixels>,
    candidate_interaction_locked: bool,
    pane_bounds: PaneBoundsCache,
    pane_renderer: Box<PaneRenderer>,
    pane_title_renderer: Box<PaneTitleRenderer>,
}

impl EventEmitter<WorkspacePaneEvent> for WorkspacePanes {}
impl EventEmitter<WorkspacePaneSessionActionEvent> for WorkspacePanes {}
impl EventEmitter<WorkspacePaneTerminalActionEvent> for WorkspacePanes {}
impl EventEmitter<WorkspacePaneRecordingEvent> for WorkspacePanes {}

#[derive(Clone, Copy)]
struct PaneSurfaceStyle {
    border: Hsla,
}

impl PaneSurfaceStyle {
    fn resolve(theme: ThemeTokens, active: bool) -> Self {
        Self {
            border: if active {
                theme.accent.opacity(0.55)
            } else {
                theme.border
            },
        }
    }
}

impl WorkspacePanes {
    pub(crate) fn new(
        layout: TerminalLayoutNode,
        active_pane: PaneId,
        pane_renderer: impl for<'a> Fn(
            &PaneId,
            Option<SplitCandidateProbeContext>,
            &mut Window,
            &mut Context<'a, WorkspacePanes>,
        ) -> gpui_kit::AnyElement
        + 'static,
        pane_title_renderer: impl Fn(&PaneId) -> PaneHeaderProjection + 'static,
    ) -> Self {
        Self {
            layout,
            layout_generation: 0,
            active_pane,
            zoomed_pane: None,
            resizable_states: HashMap::new(),
            candidate_preview: None,
            candidate_split_id: None,
            candidate_seed_extent: None,
            candidate_interaction_locked: false,
            pane_bounds: Rc::new(RefCell::new(HashMap::new())),
            pane_renderer: Box::new(pane_renderer),
            pane_title_renderer: Box::new(pane_title_renderer),
        }
    }

    pub(crate) fn set_projection(
        &mut self,
        layout: TerminalLayoutNode,
        active_pane: PaneId,
        preview: Option<SplitCandidatePreview>,
        source_bounds: Option<(u64, Bounds<Pixels>)>,
        candidate_interaction_locked: bool,
        cx: &mut Context<Self>,
    ) {
        let previous_generation = self.layout_generation;
        let structure_changed = !same_layout_structure(&self.layout, &layout);
        if structure_changed {
            self.layout_generation = self.layout_generation.wrapping_add(1);
            self.resizable_states.clear();
            self.pane_bounds.borrow_mut().clear();
        }
        self.layout = layout;
        self.active_pane = active_pane;
        self.zoomed_pane = zoom_for_projection(
            self.zoomed_pane.as_ref(),
            &self.layout,
            &self.active_pane,
            preview.is_some(),
        );
        self.candidate_interaction_locked = candidate_interaction_locked;

        if self.candidate_preview != preview {
            self.candidate_preview = preview.clone();
            self.candidate_split_id = preview.as_ref().and_then(|preview| {
                find_candidate_split_id(&self.layout, &preview.source_pane_id, &preview.pane_id)
            });
            self.candidate_seed_extent = preview.as_ref().and_then(|preview| {
                source_bounds
                    .filter(|(generation, _)| *generation == previous_generation)
                    .and_then(|(_, bounds)| {
                        candidate_split_direction(&self.layout, preview)
                            .map(|direction| axis_extent(bounds, direction))
                    })
            });
        } else if self.candidate_seed_extent.is_none() && preview.is_some() && !structure_changed {
            // A same-operation refresh may supply a prepaint measured before the preview began.
            self.candidate_seed_extent = preview.as_ref().and_then(|preview| {
                source_bounds
                    .filter(|(generation, _)| *generation == previous_generation)
                    .and_then(|(_, bounds)| {
                        candidate_split_direction(&self.layout, preview)
                            .map(|direction| axis_extent(bounds, direction))
                    })
            });
        }
        cx.notify();
    }

    pub(crate) fn invalidate_pane_contents(&mut self, cx: &mut Context<Self>) {
        cx.notify();
    }

    pub(crate) fn toggle_pane_zoom(&mut self, pane_id: &PaneId, cx: &mut Context<Self>) -> bool {
        if self.candidate_preview.is_some()
            || self.candidate_interaction_locked
            || self.layout.pane_ids().len() <= 1
            || !self.layout.contains_pane(pane_id)
        {
            return false;
        }
        self.zoomed_pane = if self.zoomed_pane.as_ref() == Some(pane_id) {
            None
        } else {
            Some(pane_id.clone())
        };
        cx.notify();
        true
    }

    pub(crate) fn reset_resizable_after_keyboard(&mut self, cx: &mut Context<Self>) {
        self.layout_generation = self.layout_generation.wrapping_add(1);
        self.resizable_states.clear();
        self.pane_bounds.borrow_mut().clear();
        cx.notify();
    }

    pub(crate) fn measured_pane_bounds(&self, pane_id: &PaneId) -> Option<(u64, Bounds<Pixels>)> {
        self.pane_bounds.borrow().get(pane_id).copied()
    }

    pub(crate) fn candidate_matches(
        &self,
        preview: &SplitCandidatePreview,
        layout_generation: u64,
    ) -> bool {
        self.layout_generation == layout_generation
            && self.candidate_preview.as_ref() == Some(preview)
            && self.candidate_split_id.is_some()
    }

    fn render_node(
        &mut self,
        node: &TerminalLayoutNode,
        pane_count: usize,
        theme: ThemeTokens,
        probe_context: Option<SplitCandidateProbeContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        match node {
            TerminalLayoutNode::Pane { pane_id } => self
                .render_pane(pane_id, pane_count, theme, probe_context, window, cx)
                .into_any_element(),
            TerminalLayoutNode::Split {
                id,
                direction,
                children,
                sizes,
            } => {
                let child_ids = children.iter().map(layout_child_id).collect::<Vec<_>>();
                let initial_sizes = normalized_initial_sizes(&child_ids, sizes.as_ref());
                let split_id = id.clone();
                let resizer_key = format!("workspace-split-{}-{id}", self.layout_generation);
                let state = self
                    .resizable_states
                    .entry(resizer_key.clone())
                    .or_insert_with(|| cx.new(|_| ResizableState::default()))
                    .clone();
                let candidate_split = self.candidate_split_id.as_deref() == Some(id.as_str());
                let candidate_child_index = self
                    .candidate_preview
                    .as_ref()
                    .and_then(|preview| candidate_path_child_index(children, &preview.pane_id));
                let candidate_path =
                    candidate_child_index.is_some() && self.candidate_seed_extent.is_some();
                let measure_frame = candidate_path.then(|| CandidateMeasureFrame {
                    group_bounds: Rc::new(RefCell::new(None)),
                    child_bounds: Rc::new(RefCell::new(vec![None; children.len()])),
                });
                let seed_sizes = if candidate_split {
                    self.candidate_seed_extent
                        .map(|extent| initial_panel_sizes(extent, &initial_sizes))
                } else {
                    None
                };
                let resize_ids = child_ids.clone();
                let workspace = cx.weak_entity();
                let on_resize = move |state: &Entity<ResizableState>,
                                      _: &mut Window,
                                      app: &mut gpui_kit::App| {
                    let pixels = state.read(app).sizes().clone();
                    if let Some(sizes) = normalize_child_sizes(&resize_ids, &pixels) {
                        let event = WorkspacePaneEvent::Resize {
                            split_id: split_id.clone(),
                            sizes,
                        };
                        let _ = workspace.update(app, |_, cx| cx.emit(event));
                    }
                };
                let mut group = match direction {
                    SplitDirection::Horizontal => h_resizable(resizer_key),
                    SplitDirection::Vertical => v_resizable(resizer_key),
                }
                .with_state(&state);
                if !candidate_split
                    && self.candidate_preview.is_none()
                    && !self.candidate_interaction_locked
                {
                    group = group.on_resize(on_resize);
                }

                for (index, child) in children.iter().enumerate() {
                    let child_probe = match (
                        self.candidate_preview.as_ref(),
                        candidate_child_index,
                        measure_frame.as_ref(),
                    ) {
                        (Some(preview), Some(candidate_index), Some(frame))
                            if candidate_index == index =>
                        {
                            let mut ancestors = probe_context
                                .as_ref()
                                .filter(|probe| {
                                    &probe.preview == preview
                                        && probe.layout_generation == self.layout_generation
                                })
                                .map(|probe| probe.ancestors.clone())
                                .unwrap_or_default();
                            ancestors.push(SplitResizerAncestorProbe {
                                split_id: id.clone(),
                                direction: *direction,
                                child_index: index,
                                state: state.clone(),
                                group_bounds: frame.group_bounds.clone(),
                                child_bounds: frame.child_bounds.clone(),
                            });
                            Some(SplitCandidateProbeContext {
                                preview: preview.clone(),
                                layout_generation: self.layout_generation,
                                ancestors,
                            })
                        }
                        _ => None,
                    };
                    let child_view =
                        self.render_node(child, pane_count, theme, child_probe, window, cx);
                    let initial_size = seed_sizes
                        .as_ref()
                        .and_then(|sizes| sizes.get(index).copied())
                        .unwrap_or_else(|| {
                            let ratio = initial_sizes.get(index).copied().unwrap_or(1.0);
                            // Candidate topology must never inherit the Kit's 1000px placeholder basis.
                            px(if candidate_split {
                                100.0
                            } else {
                                (ratio * 1_000.0).max(120.0) as f32
                            })
                        });
                    let before = if index == 0 { 0. } else { 2. };
                    let after = if index + 1 == children.len() { 0. } else { 2. };
                    let mut panel_slot = match direction {
                        SplitDirection::Horizontal => div()
                            .size_full()
                            .flex()
                            .flex_row()
                            .when(before > 0., |slot| {
                                slot.child(
                                    div()
                                        .w(px(before))
                                        .h_full()
                                        .flex_shrink_0()
                                        .bg(theme.materials.workspace),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .h_full()
                                    .flex()
                                    .flex_col()
                                    .child(child_view),
                            )
                            .when(after > 0., |slot| {
                                slot.child(
                                    div()
                                        .w(px(after))
                                        .h_full()
                                        .flex_shrink_0()
                                        .bg(theme.materials.workspace),
                                )
                            }),
                        SplitDirection::Vertical => div()
                            .size_full()
                            .flex()
                            .flex_col()
                            .when(before > 0., |slot| {
                                slot.child(
                                    div()
                                        .h(px(before))
                                        .w_full()
                                        .flex_shrink_0()
                                        .bg(theme.materials.workspace),
                                )
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_h(px(0.))
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .child(child_view),
                            )
                            .when(after > 0., |slot| {
                                slot.child(
                                    div()
                                        .h(px(after))
                                        .w_full()
                                        .flex_shrink_0()
                                        .bg(theme.materials.workspace),
                                )
                            }),
                    };
                    if let Some(frame) = measure_frame.as_ref() {
                        let bounds = frame.child_bounds.clone();
                        panel_slot = panel_slot.on_prepaint(move |slot, _, _| {
                            if let Some(measured) = bounds.borrow_mut().get_mut(index) {
                                *measured = Some(slot);
                            }
                        });
                    }
                    group = group.child(resizable_panel().size(initial_size).child(panel_slot));
                }
                let element = group.into_any_element();
                if let Some(frame) = measure_frame {
                    let bounds = frame.group_bounds;
                    div()
                        .size_full()
                        .on_prepaint(move |group, _, _| {
                            *bounds.borrow_mut() = Some(group);
                        })
                        .child(element)
                        .into_any_element()
                } else {
                    element
                }
            }
        }
    }

    fn render_pane(
        &self,
        pane_id: &PaneId,
        pane_count: usize,
        theme: ThemeTokens,
        probe_context: Option<SplitCandidateProbeContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let candidate_pane = self
            .candidate_preview
            .as_ref()
            .is_some_and(|preview| preview.pane_id == *pane_id);
        let preview_locked = self.candidate_preview.is_some();
        let pane_for_click = pane_id.clone();
        let pane_for_drag = pane_id.clone();
        let pane_for_swap = pane_id.clone();
        let pane_for_close = pane_id.clone();
        let header_projection = (self.pane_title_renderer)(pane_id);
        let title = header_projection.title;
        let tooltip_title = title.clone();
        let active = *pane_id == self.active_pane;
        let surface = PaneSurfaceStyle::resolve(theme, active);

        let split_enabled = header_projection.split_enabled && !preview_locked;
        let split_disabled_reason = if preview_locked {
            crate::locale::text("A split is being prepared; retry shortly")
        } else {
            crate::locale::text("Terminal directory syncing; split shortly")
        };

        let mut header =
            div()
                .id(format!("workspace-pane-header-{}", pane_id.as_str()))
                .h(px(32.))
                .w_full()
                .min_w(px(0.))
                .px_2()
                .flex()
                .items_center()
                .gap(px(2.))
                // The same as the selected host in the list on the left.
                .bg(theme.selected)
                .text_color(if active {
                    theme.foreground
                } else {
                    theme.muted
                })
                .text_size(px(12.))
                .children((pane_count >= 2 && !candidate_pane).then(|| {
                    pane_broadcast_control(pane_id.clone(), header_projection.broadcast, cx)
                }))
                .child(
                    div()
                        .id(format!("workspace-pane-title-{}", pane_id.as_str()))
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .tooltip(move |window, cx| {
                            Tooltip::new(tooltip_title.clone()).build(window, cx)
                        })
                        .child(title.clone()),
                );

        let reconnecting = header_projection
            .session_action
            .as_ref()
            .is_some_and(|action| action.busy);
        if header_projection.session_disconnected || reconnecting {
            header = header.child(pane_connection_badge(
                pane_id,
                reconnecting,
                header_projection.session_action.as_ref(),
                theme,
            ));
        }

        if candidate_pane {
            let (badge_label, badge_color) = if header_projection.candidate_failed {
                (crate::locale::text("Start failed"), theme.warning)
            } else {
                (crate::locale::text("Preparing…"), theme.muted)
            };
            header = header.child(
                div()
                    .id(format!("workspace-pane-prepare-{}", pane_id.as_str()))
                    .debug_selector(|| "rr-workspace-pane-prepare".into())
                    .flex_none()
                    .px(px(4.))
                    .text_size(px(11.))
                    .text_color(badge_color)
                    .child(badge_label),
            );
        }

        let reconnect_enabled = header_projection
            .session_action
            .as_ref()
            .is_some_and(|action| {
                action.enabled && action.kind == PaneSessionActionKind::Reconnect
            });
        let recording = header_projection.recording;

        header = header
            .child(pane_session_action_button(
                pane_id.clone(),
                header_projection.session_action,
                header_projection.session_disconnected,
                cx,
            ));

        if !header_projection.serial_port {
            header = header
                .child(split_button(
                    SplitButtonSpec {
                        id: format!("pane-split-horizontal-after-{}", pane_id.as_str()),
                        icon: split_button_icon(SplitDirection::Horizontal),
                        label: crate::locale::text("Split right"),
                        tooltip: crate::locale::text("Split right with a host selected by right-click"),
                        pane_id: pane_id.clone(),
                        enabled: split_enabled,
                        disabled_reason: split_disabled_reason.clone(),
                        primary: SplitDirectionIntent {
                            direction: SplitDirection::Horizontal,
                            before: false,
                        },
                    },
                    header_projection.host_picker.clone(),
                    cx,
                ))
                .child(split_button(
                    SplitButtonSpec {
                        id: format!("pane-split-vertical-after-{}", pane_id.as_str()),
                        icon: split_button_icon(SplitDirection::Vertical),
                        label: crate::locale::text("Split below"),
                        tooltip: crate::locale::text("Split below with a host selected by right-click"),
                        pane_id: pane_id.clone(),
                        enabled: split_enabled,
                        disabled_reason: split_disabled_reason,
                        primary: SplitDirectionIntent {
                            direction: SplitDirection::Vertical,
                            before: false,
                        },
                    },
                    header_projection.host_picker,
                    cx,
                ));
        }

        if !candidate_pane {
            if recording.available {
                header = header.child(pane_recording_button(pane_id.clone(), recording, theme, cx));
            }
            // Logs of devices are what the filter is for; SSH and shells have their own tools.
            if header_projection.serial_port {
                header = header
                    .child(pane_toggle_button(
                        format!("pane-filter-{}", pane_id.as_str()),
                        IconName::ListFilter,
                        crate::locale::text("Filter lines"),
                        header_projection.filter_open,
                        pane_id.clone(),
                        PaneMoreAction::ToggleFilter,
                        theme,
                        cx,
                    ))
                    .child(pane_toggle_button(
                        format!("pane-serial-controls-{}", pane_id.as_str()),
                        IconName::SlidersHorizontal,
                        if header_projection.serial_controls_open {
                            crate::locale::text("Hide serial controls")
                        } else {
                            crate::locale::text("Serial controls")
                        },
                        header_projection.serial_controls_open,
                        pane_id.clone(),
                        PaneMoreAction::ToggleSerialControls,
                        theme,
                        cx,
                    ));
            }
            let zoomed = self.zoomed_pane.as_ref() == Some(pane_id);
            header = header.child(pane_more_actions_button(
                pane_id.clone(),
                pane_count,
                zoomed,
                preview_locked,
                reconnect_enabled,
                recording.available,
                header_projection.clear_shortcut,
                cx,
            ));
        }

        if self.zoomed_pane.as_ref() == Some(pane_id) {
            let pane_for_restore = pane_id.clone();
            let label = crate::locale::text("Restore panes");
            header = header.child(
                Button::new(format!("pane-restore-{}", pane_id.as_str()))
                    .compact()
                    .ghost()
                    .icon(IconName::Minimize)
                    .w(px(22.))
                    .h(px(22.))
                    .flex_none()
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .on_click(cx.listener(move |panes, _, _, cx| {
                        cx.stop_propagation();
                        panes.zoomed_pane = None;
                        cx.emit(WorkspacePaneEvent::Activate(pane_for_restore.clone()));
                        cx.notify();
                    })),
            );
        }

        let close_label = if candidate_pane {
            crate::locale::text("Cancel split")
        } else if pane_count > 1 {
            crate::locale::text("Close pane")
        } else {
            crate::locale::text("Close terminal tab")
        };
        header = header.child(
            Button::new(format!("pane-close-{}", pane_id.as_str()))
                .compact()
                .ghost()
                .icon(IconName::Close)
                .w(px(22.))
                .h(px(22.))
                .flex_none()
                .accessibility_label(close_label.clone())
                .tooltip(close_label)
                .tab_stop(true)
                .on_click(cx.listener(move |_, event: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    if event.is_keyboard() {
                        if let Some(close_focus) = window.focused(cx) {
                            cx.emit(WorkspacePaneEvent::CloseFromKeyboard {
                                pane_id: pane_for_close.clone(),
                                close_focus,
                            });
                        }
                    } else {
                        cx.emit(WorkspacePaneEvent::Close(pane_for_close.clone()));
                    }
                })),
        );

        let renderer = (self.pane_renderer)(pane_id, probe_context, window, cx);
        let preview_title = title;

        let pane_bounds = self.pane_bounds.clone();
        let measured_pane_id = pane_id.clone();
        let pane_generation = self.layout_generation;
        let mut pane = div()
            .id(format!("workspace-pane-{}", pane_id.as_str()))
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(theme.radius_panel)
            .border_1()
            .border_color(surface.border)
            .child(header)
            .child(
                div()
                    .id(format!("workspace-pane-content-{}", pane_id.as_str()))
                    .flex_1()
                    .min_h(px(0.))
                    .child(renderer),
            )
            .on_prepaint(move |bounds, _, _| {
                pane_bounds
                    .borrow_mut()
                    .insert(measured_pane_id.clone(), (pane_generation, bounds));
            });

        if !preview_locked {
            pane = pane
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(WorkspacePaneEvent::Activate(pane_for_click.clone()));
                }))
                .on_drag(pane_for_drag, move |_, _, _, cx| {
                    cx.new(|_| PaneDragPreview {
                        title: preview_title.clone(),
                    })
                })
                .drag_over::<PaneId>(move |style, _, _, _| {
                    style.border_2().border_color(theme.accent)
                })
                .on_drop(cx.listener(move |_, dragged: &PaneId, _, cx| {
                    if dragged != &pane_for_swap {
                        cx.emit(WorkspacePaneEvent::Swap {
                            first: dragged.clone(),
                            second: pane_for_swap.clone(),
                        });
                    }
                }));
        }
        pane
    }
}

/// A button of the pane header that shows whether its bar is open.
fn pane_toggle_button(
    id: String,
    icon: IconName,
    label: SharedString,
    open: bool,
    pane_id: PaneId,
    action: PaneMoreAction,
    theme: ThemeTokens,
    cx: &mut Context<WorkspacePanes>,
) -> Button {
    Button::new(id)
        .compact()
        .ghost()
        .icon(gpui_kit::component::Icon::new(icon).when(open, |icon| icon.text_color(theme.accent)))
        .selected(open)
        .toggled(open)
        .w(px(22.))
        .h(px(22.))
        .flex_none()
        .accessibility_label(label.clone())
        .tooltip(label)
        .on_click(cx.listener(move |_, _, _, cx| {
            cx.stop_propagation();
            cx.emit(WorkspacePaneTerminalActionEvent {
                pane_id: pane_id.clone(),
                action,
            });
        }))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PaneMoreMenuEntry {
    action: PaneMoreAction,
    en_label: &'static str,
    enabled: bool,
}

fn pane_more_menu_groups(
    pane_count: usize,
    zoomed: bool,
    preview_locked: bool,
    reconnect_enabled: bool,
    recording_available: bool,
) -> [Vec<PaneMoreMenuEntry>; 3] {
    let zoom_en = if zoomed { "Restore panes" } else { "Zoom pane" };
    let multi_pane_enabled = pane_count > 1 && !preview_locked;
    [
        vec![
            PaneMoreMenuEntry {
                action: PaneMoreAction::Keybinding(KeybindingAction::TerminalSearch),
                en_label: "Search terminal",
                enabled: true,
            },
            PaneMoreMenuEntry {
                action: PaneMoreAction::Keybinding(KeybindingAction::TerminalDuplicateTab),
                en_label: "Duplicate session",
                enabled: true,
            },
            PaneMoreMenuEntry {
                action: PaneMoreAction::Reconnect,
                en_label: "Reconnect",
                enabled: reconnect_enabled && !preview_locked,
            },
        ],
        vec![
            PaneMoreMenuEntry {
                action: PaneMoreAction::Keybinding(KeybindingAction::TerminalToggleBroadcast),
                en_label: "Broadcast input",
                enabled: multi_pane_enabled,
            },
            PaneMoreMenuEntry {
                action: PaneMoreAction::Keybinding(KeybindingAction::TerminalTogglePaneZoom),
                en_label: zoom_en,
                enabled: multi_pane_enabled,
            },
            PaneMoreMenuEntry {
                action: PaneMoreAction::Keybinding(KeybindingAction::TerminalZoomReset),
                en_label: "Reset font size",
                enabled: true,
            },
        ],
        vec![
            PaneMoreMenuEntry {
                action: PaneMoreAction::ExportOutput,
                en_label: "Export terminal output",
                enabled: recording_available,
            },
            PaneMoreMenuEntry {
                action: PaneMoreAction::OpenRecordings,
                en_label: "View recordings",
                enabled: recording_available,
            },
            PaneMoreMenuEntry {
                action: PaneMoreAction::Keybinding(KeybindingAction::TerminalClearScrollback),
                en_label: "Clear terminal and scrollback",
                enabled: true,
            },
        ],
    ]
}

fn pane_more_icon(action: PaneMoreAction, zoomed: bool) -> IconName {
    match action {
        PaneMoreAction::Reconnect => IconName::RefreshCw,
        PaneMoreAction::ExportOutput => IconName::Download,
        PaneMoreAction::OpenRecordings => IconName::Film,
        PaneMoreAction::Keybinding(KeybindingAction::TerminalSearch) => IconName::Search,
        PaneMoreAction::Keybinding(KeybindingAction::TerminalDuplicateTab) => IconName::CopyPlus,
        PaneMoreAction::Keybinding(KeybindingAction::TerminalToggleBroadcast) => IconName::Send,
        PaneMoreAction::Keybinding(KeybindingAction::TerminalTogglePaneZoom) if zoomed => {
            IconName::Minimize
        }
        PaneMoreAction::Keybinding(KeybindingAction::TerminalTogglePaneZoom) => IconName::Maximize,
        PaneMoreAction::Keybinding(KeybindingAction::TerminalZoomReset) => IconName::ALargeSmall,
        PaneMoreAction::Keybinding(KeybindingAction::TerminalClearScrollback) => IconName::Eraser,
        _ => IconName::SquareTerminal,
    }
}

fn pane_recording_button(
    pane_id: PaneId,
    recording: PaneRecordingProjection,
    theme: ThemeTokens,
    cx: &mut Context<WorkspacePanes>,
) -> impl IntoElement {
    let panes_weak = cx.weak_entity();
    let click_pane_id = pane_id.clone();
    let menu_pane_id = pane_id.clone();
    let active_format_ext = match recording.format {
        Some(SessionLogFormat::AsciicastV2) => ".cast",
        _ => ".log",
    };
    let tooltip = if recording.pending {
        crate::locale::text("Updating recording state…")
    } else if recording.active {
        crate::locale::text(format!(
            "Recording terminal ({active_format_ext}) · click to stop; right-click for more"
        ))
    } else {
        crate::locale::text("Start terminal recording (.log); right-click for format or recordings")
    };
    let accessibility_label = if recording.active {
        crate::locale::text("Stop terminal recording")
    } else {
        crate::locale::text("Start terminal recording")
    };

    let mut trigger = Button::new(format!("pane-recording-{}", pane_id.as_str()))
        .compact()
        .ghost()
        .h(px(22.))
        .flex_none()
        .accessibility_label(accessibility_label)
        .tooltip(tooltip)
        .tab_stop(true)
        .disabled(recording.pending);

    if recording.pending {
        trigger = trigger.w(px(22.)).icon(Spinner::new());
    } else if recording.active {
        let recording_variant = ButtonCustomVariant::new(cx)
            .color(theme.error.opacity(0.38))
            .foreground(theme.error)
            .hover_foreground(theme.error)
            .hover(theme.error.opacity(0.22))
            .active(theme.error.opacity(0.28));
        trigger = trigger
            .custom(recording_variant)
            .px(px(6.))
            .rounded_full()
            .bg(theme.error.opacity(0.14))
            .border_1()
            .border_color(theme.error.opacity(0.38))
            .text_color(theme.error)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .w(px(6.))
                            .h(px(6.))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(theme.error),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(crate::locale::text("REC")),
                    ),
            );
    } else {
        trigger = trigger.w(px(22.)).icon(IconName::CircleDot);
    }

    if !recording.pending {
        let action = if recording.active {
            PaneRecordingAction::Stop
        } else {
            PaneRecordingAction::ToggleDefault
        };
        trigger = trigger.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            cx.emit(WorkspacePaneRecordingEvent {
                pane_id: click_pane_id.clone(),
                action,
            });
        }));
    }

    let is_active = recording.active;
    let is_pending = recording.pending;
    div()
        .id(format!("pane-recording-slot-{}", pane_id.as_str()))
        .flex_none()
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(trigger)
        .context_menu(move |menu, _, _| {
            let mut menu = crate::ui_popup::context_menu(menu, Some(px(196.)));
            if is_active {
                let panes = panes_weak.clone();
                let pane_id = menu_pane_id.clone();
                let mut stop_item =
                    PopupMenuItem::new(crate::locale::text("Stop recording")).disabled(is_pending);
                if !is_pending {
                    stop_item = stop_item.on_click(move |_, _, app| {
                        let _ = panes.update(app, |_, cx| {
                            cx.emit(WorkspacePaneRecordingEvent {
                                pane_id: pane_id.clone(),
                                action: PaneRecordingAction::Stop,
                            });
                        });
                    });
                }
                menu = menu.item(stop_item);
            } else {
                let panes_log = panes_weak.clone();
                let pane_log = menu_pane_id.clone();
                let mut log_item =
                    PopupMenuItem::new(crate::locale::text("Record plain text (.log)"))
                        .disabled(is_pending);
                if !is_pending {
                    log_item = log_item.on_click(move |_, _, app| {
                        let _ = panes_log.update(app, |_, cx| {
                            cx.emit(WorkspacePaneRecordingEvent {
                                pane_id: pane_log.clone(),
                                action: PaneRecordingAction::Start(SessionLogFormat::PlainText),
                            });
                        });
                    });
                }
                let panes_cast = panes_weak.clone();
                let pane_cast = menu_pane_id.clone();
                let mut cast_item =
                    PopupMenuItem::new(crate::locale::text("Record terminal replay (.cast)"))
                        .disabled(is_pending);
                if !is_pending {
                    cast_item = cast_item.on_click(move |_, _, app| {
                        let _ = panes_cast.update(app, |_, cx| {
                            cx.emit(WorkspacePaneRecordingEvent {
                                pane_id: pane_cast.clone(),
                                action: PaneRecordingAction::Start(SessionLogFormat::AsciicastV2),
                            });
                        });
                    });
                }
                menu = menu.item(log_item).item(cast_item);
            }
            let panes_history = panes_weak.clone();
            let pane_history = menu_pane_id.clone();
            let panes_dir = panes_weak.clone();
            let pane_dir = menu_pane_id.clone();
            menu.separator()
                .item(
                    PopupMenuItem::new(crate::locale::text("View recordings")).on_click(
                        move |_, _, app| {
                            let _ = panes_history.update(app, |_, cx| {
                                cx.emit(WorkspacePaneRecordingEvent {
                                    pane_id: pane_history.clone(),
                                    action: PaneRecordingAction::OpenRecordings,
                                });
                            });
                        },
                    ),
                )
                .item(
                    PopupMenuItem::new(crate::locale::text("Open recordings folder")).on_click(
                        move |_, _, app| {
                            let _ = panes_dir.update(app, |_, cx| {
                                cx.emit(WorkspacePaneRecordingEvent {
                                    pane_id: pane_dir.clone(),
                                    action: PaneRecordingAction::OpenDirectory,
                                });
                            });
                        },
                    ),
                )
        })
}

#[allow(clippy::too_many_arguments)]
fn pane_more_actions_button(
    pane_id: PaneId,
    pane_count: usize,
    zoomed: bool,
    preview_locked: bool,
    reconnect_enabled: bool,
    recording_available: bool,
    clear_shortcut: Option<String>,
    cx: &mut Context<WorkspacePanes>,
) -> impl IntoElement {
    let label = crate::locale::text("More terminal actions");
    let panes_weak = cx.weak_entity();
    let groups = pane_more_menu_groups(
        pane_count,
        zoomed,
        preview_locked,
        reconnect_enabled,
        recording_available,
    );
    let menu_pane_id = pane_id.clone();
    let trigger = Button::new(format!("pane-more-actions-{}", pane_id.as_str()))
        .compact()
        .ghost()
        .icon(IconName::Ellipsis)
        .w(px(22.))
        .h(px(22.))
        .flex_none()
        .accessibility_label(label.clone())
        .tooltip(label)
        .tab_stop(true)
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            let mut menu = crate::ui_popup::dropdown_menu(menu)
                .min_w(px(204.))
                .max_h(px(420.));
            for (group_index, group) in groups.iter().enumerate() {
                if group_index > 0 {
                    menu = menu.separator();
                }
                for entry in group {
                    let panes_weak = panes_weak.clone();
                    let pane_id = menu_pane_id.clone();
                    let action = entry.action;
                    let enabled = entry.enabled;
                    let clears = PaneMoreAction::Keybinding(KeybindingAction::TerminalClearScrollback);
                    let label = if action == clears {
                        crate::root::terminal_context_menu::clear_terminal_label(clear_shortcut.as_deref())
                    } else {
                        crate::locale::text(entry.en_label)
                    };
                    let mut item = PopupMenuItem::new(label)
                        .icon(pane_more_icon(action, zoomed))
                        .disabled(!enabled);
                    if enabled {
                        item = item.on_click(move |_, _, app| {
                            let _ = panes_weak.update(app, |_, cx| {
                                cx.emit(WorkspacePaneTerminalActionEvent {
                                    pane_id: pane_id.clone(),
                                    action,
                                });
                            });
                        });
                    }
                    menu = menu.item(item);
                }
            }
            menu
        });

    div()
        .id(format!("pane-more-actions-slot-{}", pane_id.as_str()))
        .flex_none()
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(trigger)
}

fn pane_broadcast_control(
    pane_id: PaneId,
    projection: PaneBroadcastProjection,
    cx: &mut Context<WorkspacePanes>,
) -> AnyElement {
    if projection.visible {
        Checkbox::new(format!("pane-broadcast-target-{}", pane_id.as_str()))
            .w(px(22.))
            .h(px(22.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .checked(projection.selected)
            .disabled(!projection.enabled)
            .accessibility_label(crate::locale::text("Select broadcast target"))
            .tooltip(crate::locale::text("Select broadcast target"))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_change(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(WorkspacePaneEvent::ToggleBroadcastTarget {
                    pane_id: pane_id.clone(),
                });
            }))
            .into_any_element()
    } else {
        Button::new(format!("pane-show-broadcast-{}", pane_id.as_str()))
            .compact()
            .ghost()
            .icon(IconName::Send)
            .w(px(22.))
            .h(px(22.))
            .flex_none()
            .accessibility_label(crate::locale::text("Show broadcast bar"))
            .tooltip(crate::locale::text("Show broadcast bar"))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(WorkspacePaneEvent::ShowBroadcast {
                    pane_id: pane_id.clone(),
                });
            }))
            .into_any_element()
    }
}

impl Render for WorkspacePanes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx).for_workbench();
        if self.layout.validate().is_err() {
            return div()
                .id("workspace-invalid-layout")
                .w_full()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.materials.workspace)
                .text_color(theme.error)
                .child(crate::locale::text(
                    "The terminal pane layout is invalid. Restore the session from the workspace.",
                ))
                .into_any_element();
        }
        let pane_count = self.layout.pane_ids().len();
        if let Some(pane_id) = self.zoomed_pane.clone() {
            return self
                .render_pane(&pane_id, pane_count, theme, None, window, cx)
                .into_any_element();
        }
        self.render_node(&self.layout.clone(), pane_count, theme, None, window, cx)
            .into_any_element()
    }
}

fn zoom_for_projection(
    zoomed: Option<&PaneId>,
    layout: &TerminalLayoutNode,
    focused: &PaneId,
    preview_active: bool,
) -> Option<PaneId> {
    let zoomed = zoomed?;
    if preview_active || layout.pane_ids().len() <= 1 || !layout.contains_pane(zoomed) {
        return None;
    }
    layout.contains_pane(focused).then(|| focused.clone())
}

#[cfg(test)]
#[path = "../../tests/unit/workspace_pane_zoom_wp3b.rs"]
mod zoom_tests;

pub fn normalize_child_sizes(child_ids: &[String], pixels: &[Pixels]) -> Option<SplitLayoutSizes> {
    if child_ids.len() < 2 || child_ids.len() != pixels.len() {
        return None;
    }
    let unique_ids = child_ids.iter().collect::<BTreeSet<_>>();
    if unique_ids.len() != child_ids.len() || child_ids.iter().any(|id| id.is_empty()) {
        return None;
    }
    let raw_sizes = pixels.iter().map(|size| size.to_f64()).collect::<Vec<_>>();
    if raw_sizes
        .iter()
        .any(|size| !size.is_finite() || *size <= 0.0)
    {
        return None;
    }
    let total = raw_sizes.iter().sum::<f64>();
    if !total.is_finite() || total <= 0.0 {
        return None;
    }
    Some(
        child_ids
            .iter()
            .cloned()
            .zip(raw_sizes.into_iter().map(|size| size / total))
            .collect(),
    )
}

fn normalized_initial_sizes(child_ids: &[String], stored: Option<&SplitLayoutSizes>) -> Vec<f64> {
    let values = child_ids
        .iter()
        .map(|id| {
            stored
                .and_then(|sizes| sizes.get(id))
                .copied()
                .unwrap_or(1.0)
        })
        .collect::<Vec<_>>();
    let total = values.iter().sum::<f64>();
    if !total.is_finite()
        || total <= 0.0
        || values
            .iter()
            .any(|value| !value.is_finite() || *value <= 0.0)
    {
        let equal = 1.0 / child_ids.len().max(1) as f64;
        return vec![equal; child_ids.len()];
    }
    values.into_iter().map(|value| value / total).collect()
}

fn layout_child_id(node: &TerminalLayoutNode) -> String {
    match node {
        TerminalLayoutNode::Pane { pane_id } => pane_id.as_str().to_owned(),
        TerminalLayoutNode::Split { id, .. } => id.clone(),
    }
}

fn candidate_path_child_index(
    children: &[TerminalLayoutNode],
    candidate_pane_id: &PaneId,
) -> Option<usize> {
    children
        .iter()
        .position(|child| child.contains_pane(candidate_pane_id))
}

fn same_layout_structure(first: &TerminalLayoutNode, second: &TerminalLayoutNode) -> bool {
    match (first, second) {
        (
            TerminalLayoutNode::Pane { pane_id: first_id },
            TerminalLayoutNode::Pane { pane_id: second_id },
        ) => first_id == second_id,
        (
            TerminalLayoutNode::Split {
                id: first_id,
                direction: first_direction,
                children: first_children,
                ..
            },
            TerminalLayoutNode::Split {
                id: second_id,
                direction: second_direction,
                children: second_children,
                ..
            },
        ) => {
            first_id == second_id
                && first_direction == second_direction
                && first_children.len() == second_children.len()
                && first_children
                    .iter()
                    .zip(second_children)
                    .all(|(first, second)| same_layout_structure(first, second))
        }
        _ => false,
    }
}

fn find_candidate_split_id(
    layout: &TerminalLayoutNode,
    source_pane_id: &PaneId,
    candidate_pane_id: &PaneId,
) -> Option<String> {
    let TerminalLayoutNode::Split { id, children, .. } = layout else {
        return None;
    };
    for child in children {
        if let Some(found) = find_candidate_split_id(child, source_pane_id, candidate_pane_id) {
            return Some(found);
        }
    }
    let source_child = children
        .iter()
        .position(|child| child.contains_pane(source_pane_id));
    let candidate_child = children
        .iter()
        .position(|child| child.contains_pane(candidate_pane_id));
    (source_child.is_some() && candidate_child.is_some() && source_child != candidate_child)
        .then(|| id.clone())
}

fn candidate_split_direction(
    layout: &TerminalLayoutNode,
    preview: &SplitCandidatePreview,
) -> Option<SplitDirection> {
    let TerminalLayoutNode::Split { id, direction, .. } = layout else {
        return None;
    };
    if find_candidate_split_id(layout, &preview.source_pane_id, &preview.pane_id).as_deref()
        == Some(id.as_str())
    {
        return Some(*direction);
    }
    match layout {
        TerminalLayoutNode::Split { children, .. } => children
            .iter()
            .find_map(|child| candidate_split_direction(child, preview)),
        TerminalLayoutNode::Pane { .. } => None,
    }
}

fn axis_extent(bounds: Bounds<Pixels>, direction: SplitDirection) -> Pixels {
    match direction {
        SplitDirection::Horizontal => bounds.size.width,
        SplitDirection::Vertical => bounds.size.height,
    }
}

fn initial_panel_sizes(extent: Pixels, ratios: &[f64]) -> Vec<Pixels> {
    let total = extent.to_f64();
    if !total.is_finite() || total <= 0.0 || ratios.is_empty() {
        return Vec::new();
    }
    ratios
        .iter()
        .map(|ratio| px((total * ratio).max(100.0) as f32))
        .collect()
}

#[derive(Clone, Copy)]
struct SplitDirectionIntent {
    direction: SplitDirection,
    before: bool,
}

struct SplitButtonSpec {
    id: String,
    icon: IconName,
    label: SharedString,
    tooltip: SharedString,
    pane_id: PaneId,
    enabled: bool,
    disabled_reason: SharedString,
    primary: SplitDirectionIntent,
}

fn split_button(
    spec: SplitButtonSpec,
    picker: Option<HostPickerPopoverProjection>,
    cx: &mut Context<WorkspacePanes>,
) -> impl IntoElement {
    let SplitButtonSpec {
        id,
        icon,
        label,
        tooltip,
        pane_id,
        enabled,
        disabled_reason,
        primary,
    } = spec;
    let view = cx.entity();
    let picker_matches = picker.as_ref().is_some_and(|picker| {
        picker.request.pane_id == pane_id
            && picker.request.direction == primary.direction
            && picker.request.before == primary.before
    });
    let open = picker_matches && enabled;
    let request_generation = picker
        .as_ref()
        .map_or(0, |picker| picker.request.generation);
    let focus_handle = picker.as_ref().map(|picker| picker.focus_handle.clone());
    let content = picker.as_ref().map(|picker| picker.content.clone());
    let choose_pane_id = pane_id.clone();
    host_picker_popover(HostPickerPopoverConfig {
        id: id.clone().into(),
        trigger: Button::new(format!("{id}-trigger"))
            .compact()
            .ghost()
            .icon(icon)
            .w(px(22.))
            .h(px(22.))
            .accessibility_label(label.clone())
            .tooltip(if enabled { tooltip } else { disabled_reason })
            .tab_stop(true)
            .disabled(!enabled)
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if enabled {
                    cx.emit(split_event(pane_id.clone(), primary));
                }
            })),
        mouse_button: Some(MouseButton::Right),
        open,
        trigger_style: StyleRefinement::default().w(px(22.)).h(px(22.)).flex_none(),
        focus_handle,
        on_open_change: move |open: &bool, _: &mut Window, app: &mut gpui_kit::App| {
            let pane_id = choose_pane_id.clone();
            let generation = request_generation;
            view.update(app, |_, cx| {
                if *open && enabled {
                    cx.emit(split_target_request_event(pane_id, primary));
                } else if picker_matches {
                    cx.emit(WorkspacePaneEvent::CancelSplitTarget {
                        pane_id,
                        direction: primary.direction,
                        before: primary.before,
                        request_generation: generation,
                    });
                }
            });
        },
        content: move |_: &mut gpui_kit::component::popover::PopoverState,
                       _: &mut Window,
                       _: &mut Context<gpui_kit::component::popover::PopoverState>|
              -> AnyElement {
            content
                .clone()
                .map(|content| content.into_any_element())
                .unwrap_or_else(|| div().id("split-target-picker-pending").into_any_element())
        },
    })
}

fn pane_session_action_button(
    pane_id: PaneId,
    action: Option<PaneSessionActionProjection>,
    disconnected: bool,
    cx: &mut Context<WorkspacePanes>,
) -> impl IntoElement {
    let kind = action.as_ref().map(|action| action.kind);
    let enabled = action.as_ref().is_some_and(|action| action.enabled);
    let busy = action.as_ref().is_some_and(|action| action.busy);
    let auto_reconnecting = action
        .as_ref()
        .is_some_and(|action| action.auto_reconnecting);
    let attempt = action.as_ref().map_or(0, |action| action.attempt);
    let max_attempts = action.as_ref().map_or(0, |action| action.max_attempts);
    let last_error = action
        .as_ref()
        .and_then(|action| action.last_error.as_deref())
        .filter(|reason| !reason.trim().is_empty())
        .map(str::to_owned);
    let binding = action.as_ref().map(|action| action.binding.clone());
    let attempt_id = action.as_ref().and_then(|action| action.attempt_id);
    let label: SharedString = match kind {
        Some(PaneSessionActionKind::Reconnect) if busy => crate::locale::text("Reconnecting"),
        Some(PaneSessionActionKind::Reconnect) if disconnected => {
            if let Some(reason) = last_error.as_deref() {
                crate::locale::text(format!(
                    "Terminal disconnected ({reason}); press Enter or click to reconnect"
                ))
            } else {
                crate::locale::text("Terminal is not connected; press Enter or click to reconnect")
            }
        }
        Some(PaneSessionActionKind::Reconnect) => crate::locale::text("Reconnect terminal"),
        Some(PaneSessionActionKind::CancelReconnect) if !enabled => {
            crate::locale::text("Cancelling reconnect")
        }
        Some(PaneSessionActionKind::CancelReconnect)
            if auto_reconnecting && attempt > 0 && max_attempts > 0 =>
        {
            crate::locale::text(format!(
                "Reconnecting automatically ({attempt}/{max_attempts}); click to cancel"
            ))
        }
        Some(PaneSessionActionKind::CancelReconnect) => crate::locale::text("Cancel reconnect"),
        None if disconnected => {
            crate::locale::text("Terminal is not connected; no reconnect action is available yet")
        }
        None => crate::locale::text("No session action available"),
    };
    let emphasize =
        disconnected && enabled && matches!(kind, Some(PaneSessionActionKind::Reconnect));
    let mut button = Button::new(format!("pane-session-action-{}", pane_id.as_str())).compact();
    button = if emphasize {
        button.warning()
    } else {
        button.ghost()
    };
    button = if busy {
        button.icon(Spinner::new())
    } else {
        button.icon(IconName::RefreshCw)
    };
    let mut button = button
        .w(px(22.))
        .h(px(22.))
        .flex_shrink_0()
        .accessibility_label(label.clone())
        .tooltip(label)
        .tab_stop(disconnected || busy)
        .disabled(!enabled);
    if enabled && let (Some(binding), Some(kind)) = (binding, kind) {
        button = button.on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            cx.stop_propagation();
            cx.emit(WorkspacePaneSessionActionEvent {
                pane_id: pane_id.clone(),
                binding: binding.clone(),
                kind,
                attempt_id,
            });
        }));
    }
    button
}

fn pane_connection_badge(
    pane_id: &PaneId,
    reconnecting: bool,
    action: Option<&PaneSessionActionProjection>,
    theme: ThemeTokens,
) -> impl IntoElement {
    let (label, background, foreground) = if reconnecting {
        (
            crate::locale::text("Reconnecting"),
            theme.secondary,
            theme.muted,
        )
    } else {
        (
            crate::locale::text("Not connected"),
            theme.warning.opacity(0.16),
            theme.warning,
        )
    };
    let badge_tooltip = pane_connection_badge_tooltip(reconnecting, action);
    let mut badge = div()
        .id(format!("workspace-pane-disconnected-{}", pane_id.as_str()))
        .flex_shrink_0()
        .px_1()
        .rounded(theme.radius_sm)
        .bg(background)
        .text_color(foreground)
        .text_size(px(11.))
        .child(label);
    if let Some(tooltip_text) = badge_tooltip {
        badge =
            badge.tooltip(move |window, cx| Tooltip::new(tooltip_text.clone()).build(window, cx));
    }
    badge
}

fn pane_connection_badge_tooltip(
    reconnecting: bool,
    action: Option<&PaneSessionActionProjection>,
) -> Option<SharedString> {
    let action = action?;
    let reason = action
        .last_error
        .as_deref()
        .filter(|text| !text.trim().is_empty());
    if reconnecting && action.auto_reconnecting && action.attempt > 0 && action.max_attempts > 0 {
        let progress = format!("{}/{}", action.attempt, action.max_attempts);
        return Some(match reason {
            Some(reason) => {
                crate::locale::text(format!("Reconnecting automatically ({progress}): {reason}"))
            }
            None => crate::locale::text(format!("Reconnecting automatically ({progress})")),
        });
    }
    reason.map(|reason| {
        if reconnecting {
            crate::locale::text(format!("Reconnecting: {reason}"))
        } else {
            crate::locale::text(format!(
                "Disconnected: {reason}; press Enter or click the button to reconnect"
            ))
        }
    })
}

fn split_button_icon(direction: SplitDirection) -> IconName {
    match direction {
        SplitDirection::Horizontal => IconName::Columns2,
        SplitDirection::Vertical => IconName::Rows2,
    }
}

fn split_event(pane_id: PaneId, intent: SplitDirectionIntent) -> WorkspacePaneEvent {
    WorkspacePaneEvent::Split {
        pane_id,
        direction: intent.direction,
        before: intent.before,
    }
}

fn split_target_request_event(pane_id: PaneId, intent: SplitDirectionIntent) -> WorkspacePaneEvent {
    WorkspacePaneEvent::ChooseSplitTarget {
        pane_id,
        direction: intent.direction,
        before: intent.before,
    }
}

struct PaneDragPreview {
    title: SharedString,
}

impl Render for PaneDragPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx).for_workbench();
        div()
            .px_3()
            .py_2()
            .rounded_md()
            .bg(theme.materials.panel)
            .text_color(theme.foreground)
            .child(self.title.clone())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/workspace_panes_directions.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/workspace_panes_candidate_path.rs"]
mod candidate_path_tests;

#[cfg(test)]
#[path = "../../tests/unit/workspace_panes_candidate_header.rs"]
mod candidate_header_tests;

#[cfg(test)]
#[path = "../../tests/unit/workspace_panes_surface.rs"]
mod surface_tests;
