//! Three-column layout of the workbench.

use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Entity, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    StatefulInteractiveElement as _, Window,
    assets::IconName,
    canvas,
    component::{
        Disableable, FocusTrapElement as _, Icon, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants},
        resizable::{h_resizable, resizable_panel, v_resizable},
        spinner::Spinner,
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px,
};
use dustterm_application::{
    preferences::{
        InterfaceDensity, SettingsSnapshot, ToolRailPanelPlacement, ToolRailSettings,
        ToolRailToolId, ToolbarItemId, ToolbarZone, WorkbenchActionItemId, WorkbenchLayoutSettings,
    },
    workspace::{WorkspaceSessionSnapshot, WorkspaceSessionTab},
};
use dustterm_domain::identity::{PaneId, TabId};

use crate::theme::ThemeTokens;

#[cfg(target_os = "windows")]
use super::windows_title_bar::windows_workbench_title_bar;
use super::{
    CenterPanel, RootConfirmationOwner, RootView, logical_input_modal_blocked,
    notice_kind::NoticeKind, workbench_drawers, workbench_layout, workbench_motion::MotionTargets,
    workspace_files::WorkspaceFileRestoreState,
};
#[cfg(not(target_os = "windows"))]
use gpui_kit::component::TitleBar;

const HOST_NAVIGATION_WIDTH: f32 = 220.0;
const HOST_NAVIGATION_MIN_WIDTH: f32 = 168.0;
const HOST_NAVIGATION_MAX_WIDTH: f32 = 360.0;
const WORKBENCH_MIN_HEIGHT: f32 = 240.0;
const LEFT_TOOL_PANEL_MIN_WIDTH: f32 = 300.0;
const ATTACHED_DOCK_MAX_WIDTH: f32 = 1_360.0;
const WORKBENCH_PANEL_GUTTER: f32 = 4.0;
const WORKBENCH_TITLE_BAR_HEIGHT: f32 = 36.0;
const TOP_BAR_TOOLBAR_ITEM_GAP: f32 = 4.0;
const TOP_BAR_ZONE_CHROME_WIDTH: f32 = 14.0;
const TOP_BAR_TABS_LEAD_PADDING: f32 = 4.0;
const TITLE_BAR_DRAG_SPACE_WIDTH: f32 = 64.0;
#[cfg(target_os = "windows")]
const WINDOWS_TITLE_BAR_CONTROL_WIDTH: f32 = 34.0;
#[cfg(not(target_os = "windows"))]
const NON_WINDOWS_TITLE_BAR_SYSTEM_CHROME_WIDTH: f32 = 80.0 + TITLE_BAR_DRAG_SPACE_WIDTH;
#[cfg(target_os = "macos")]
const MACOS_FULLSCREEN_TITLE_BAR_CHROME_WIDTH: f32 = 12.0 + TITLE_BAR_DRAG_SPACE_WIDTH;
const SIDEBAR_FOOTER_ITEM_GAP: f32 = 4.0;
const FILES_BOTTOM_TOOL_MIN_HEIGHT: f32 = 320.0;

pub(super) use super::workbench_layout::{RESIZABLE_EDGE_GUTTER, TOOL_RAIL_WIDTH};

#[derive(Clone, Copy)]
pub(super) struct FloatingPanelKeyLayout {
    rendered_position: workbench_layout::FloatingPanelPosition,
    viewport_width: f32,
    body_height: f32,
    geometry: workbench_layout::FloatingPanelGeometry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PendingWorkbenchLayout {
    pub(super) request_id: u64,
    pub(super) layout: WorkbenchLayoutSettings,
}

pub(super) fn workbench_content_dimension(
    measured: gpui_kit::Pixels,
    gutter: f32,
    minimum: u16,
    maximum: u16,
) -> Option<u16> {
    let content = measured.as_f32() - gutter;
    (content.is_finite() && (f32::from(minimum)..=f32::from(maximum)).contains(&content))
        .then(|| content.round() as u16)
}

pub(super) fn should_restore_workbench_layout(
    previous: Option<&WorkbenchLayoutSettings>,
    incoming: &WorkbenchLayoutSettings,
    has_pending_intent: bool,
) -> bool {
    !has_pending_intent && previous != Some(incoming)
}

pub(super) fn should_restore_workbench_layout_for_window(
    role: super::WindowRole,
    previous: Option<&WorkbenchLayoutSettings>,
    incoming: &WorkbenchLayoutSettings,
    has_pending_intent: bool,
    secondary_customized: bool,
) -> bool {
    match role {
        super::WindowRole::Primary => {
            should_restore_workbench_layout(previous, incoming, has_pending_intent)
        }
        super::WindowRole::Secondary { .. } => {
            !secondary_customized && previous.is_none() && !has_pending_intent
        }
    }
}

pub(super) fn workbench_layout_receipts_complete(
    pending: &Option<PendingWorkbenchLayout>,
    owner_has_pending: bool,
) -> bool {
    pending.is_none() && !owner_has_pending
}

fn accept_workbench_layout_baseline(
    settings: &mut Option<SettingsSnapshot>,
    pending: &mut Option<PendingWorkbenchLayout>,
    request_id: u64,
    layout: WorkbenchLayoutSettings,
) -> bool {
    if let Some(settings) = settings {
        settings.workbench_layout = layout;
    }
    let accepted = pending
        .as_ref()
        .is_some_and(|intent| intent.request_id == request_id);
    if accepted {
        *pending = None;
    }
    accepted
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ToolRailPanelSlots {
    pub(super) attached: Option<ToolRailToolId>,
    pub(super) left: Option<ToolRailToolId>,
    pub(super) top: Option<ToolRailToolId>,
    pub(super) bottom: Option<ToolRailToolId>,
    pub(super) center: Option<ToolRailToolId>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ToolRailLayout {
    pub(super) panels: ToolRailPanelSlots,
}

#[derive(Default)]
pub(super) struct WorkbenchToolPanelRenderers {
    renderers: BTreeMap<ToolRailToolId, AnyElement>,
}

impl WorkbenchToolPanelRenderers {
    fn take_for(&mut self, tool: ToolRailToolId) -> AnyElement {
        self.renderers
            .remove(&tool)
            .unwrap_or_else(|| repeated_tool_panel_renderer(tool))
    }

    pub(super) fn insert(&mut self, tool: ToolRailToolId, renderer: AnyElement) {
        self.renderers.insert(tool, renderer);
    }
}

pub(super) struct WorkbenchToolPanels {
    pub(super) layout: ToolRailLayout,
    pub(super) renderers: WorkbenchToolPanelRenderers,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ToolRailPanelState {
    open_order: Vec<ToolRailToolId>,
    active_tab_id: Option<TabId>,
    tab_open_orders: BTreeMap<Option<TabId>, Vec<ToolRailToolId>>,
    tab_right_dock_collapsed: BTreeMap<Option<TabId>, bool>,
    compact_hidden_tabs: BTreeSet<Option<TabId>>,
    floating_positions: BTreeMap<ToolRailToolId, workbench_layout::FloatingPanelPosition>,
    floating_drag: Option<FloatingPanelDrag>,
    viewport_width: u16,
    attached_tool: Option<ToolRailToolId>,
    attached_default_width: Option<gpui_kit::Pixels>,
    shared_attached_width: Option<gpui_kit::Pixels>,
}

/// A drag uses the original pointer and panel position so every move is independent of event order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FloatingPanelDrag {
    tool: ToolRailToolId,
    pointer_origin_x: i32,
    pointer_origin_y: i32,
    panel_origin: workbench_layout::FloatingPanelPosition,
}

impl Default for ToolRailPanelState {
    fn default() -> Self {
        Self {
            open_order: Vec::new(),
            active_tab_id: None,
            tab_open_orders: BTreeMap::new(),
            tab_right_dock_collapsed: BTreeMap::new(),
            compact_hidden_tabs: BTreeSet::new(),
            floating_positions: BTreeMap::new(),
            floating_drag: None,
            viewport_width: 1_440,
            attached_tool: None,
            attached_default_width: None,
            shared_attached_width: None,
        }
    }
}

impl ToolRailPanelState {
    pub(super) fn activate_tab(
        &mut self,
        tab_id: Option<TabId>,
        live_tab_ids: &[TabId],
        right_dock_collapsed: bool,
    ) -> Option<bool> {
        self.compact_hidden_tabs
            .retain(|id| id.as_ref().is_none_or(|id| live_tab_ids.contains(id)));
        if self.active_tab_id == tab_id {
            self.tab_open_orders.retain(|cached_tab_id, _| {
                cached_tab_id
                    .as_ref()
                    .is_none_or(|cached_tab_id| live_tab_ids.contains(cached_tab_id))
            });
            self.tab_right_dock_collapsed.retain(|cached_tab_id, _| {
                cached_tab_id
                    .as_ref()
                    .is_none_or(|cached_tab_id| live_tab_ids.contains(cached_tab_id))
            });
            return None;
        }

        self.end_floating_drag();
        self.tab_right_dock_collapsed
            .insert(self.active_tab_id.clone(), right_dock_collapsed);
        let previous_open_order = std::mem::take(&mut self.open_order);
        self.tab_open_orders
            .insert(self.active_tab_id.clone(), previous_open_order.clone());
        self.active_tab_id = tab_id.clone();
        self.open_order = self
            .tab_open_orders
            .remove(&tab_id)
            .unwrap_or(previous_open_order);
        let restored_collapsed = self
            .tab_right_dock_collapsed
            .remove(&tab_id)
            .unwrap_or(right_dock_collapsed);
        self.tab_open_orders.retain(|cached_tab_id, _| {
            cached_tab_id
                .as_ref()
                .is_none_or(|cached_tab_id| live_tab_ids.contains(cached_tab_id))
        });
        self.tab_right_dock_collapsed.retain(|cached_tab_id, _| {
            cached_tab_id
                .as_ref()
                .is_none_or(|cached_tab_id| live_tab_ids.contains(cached_tab_id))
        });
        Some(restored_collapsed)
    }

    pub(super) fn hide_compact_drawer_for_tab(&mut self, tab_id: Option<&TabId>) {
        self.compact_hidden_tabs.insert(tab_id.cloned());
    }

    fn show_compact_drawer_for_tab(&mut self, tab_id: Option<&TabId>) {
        self.compact_hidden_tabs.remove(&tab_id.cloned());
    }

    fn compact_drawer_is_hidden(&self) -> bool {
        self.compact_hidden_tabs.contains(&self.active_tab_id)
    }

    /// Remember the latest logical viewport so non-render callbacks can restore the same panel baseline.
    pub(super) fn remember_viewport_width(&mut self, viewport_width: f32) {
        if viewport_width.is_finite() {
            self.viewport_width =
                viewport_width.max(0.0).round().clamp(0.0, u16::MAX as f32) as u16;
        }
    }

    /// Return the last finite logical width used to derive main-shell panel defaults.
    pub(super) fn viewport_width(&self) -> f32 {
        f32::from(self.viewport_width)
    }

    /// Read the per-tool run-time floating position without persisting it to application settings.
    pub(super) fn floating_position(
        &self,
        tool: ToolRailToolId,
    ) -> Option<workbench_layout::FloatingPanelPosition> {
        self.floating_positions.get(&tool).copied()
    }

    /// Clamp and remember a floating position after first render or viewport resizing.
    pub(super) fn set_floating_position(
        &mut self,
        tool: ToolRailToolId,
        position: workbench_layout::FloatingPanelPosition,
    ) {
        self.floating_positions.insert(tool, position);
    }

    /// Start moving only the captured floating tool, using a stable drag origin for all later events.
    pub(super) fn begin_floating_drag(
        &mut self,
        tool: ToolRailToolId,
        pointer_x: f32,
        pointer_y: f32,
        panel_origin: workbench_layout::FloatingPanelPosition,
    ) {
        self.floating_drag = Some(FloatingPanelDrag {
            tool,
            pointer_origin_x: pointer_x.round() as i32,
            pointer_origin_y: pointer_y.round() as i32,
            panel_origin,
        });
    }

    /// Move the captured tool within its current geometry; unchanged coordinates do not rerender the workspace.
    pub(super) fn update_floating_drag(
        &mut self,
        pointer_x: f32,
        pointer_y: f32,
        viewport_width: f32,
        body_height: f32,
        geometry: workbench_layout::FloatingPanelGeometry,
    ) -> bool {
        let Some(drag) = self.floating_drag else {
            return false;
        };
        let position = workbench_layout::clamp_floating_panel_position(
            workbench_layout::FloatingPanelPosition {
                x: drag.panel_origin.x + pointer_x.round() as i32 - drag.pointer_origin_x,
                y: drag.panel_origin.y + pointer_y.round() as i32 - drag.pointer_origin_y,
            },
            viewport_width,
            body_height,
            geometry,
        );
        if self.floating_positions.get(&drag.tool) == Some(&position) {
            return false;
        }
        self.floating_positions.insert(drag.tool, position);
        true
    }

    /// Move the floating panel with a paired keyboard delta using the same clamped runtime geometry as pointer dragging.
    pub(super) fn nudge_floating_position(
        &mut self,
        tool: ToolRailToolId,
        rendered_position: workbench_layout::FloatingPanelPosition,
        delta: (i32, i32),
        viewport_width: f32,
        body_height: f32,
        geometry: workbench_layout::FloatingPanelGeometry,
    ) -> bool {
        let origin = self
            .floating_positions
            .get(&tool)
            .copied()
            .unwrap_or(rendered_position);
        let position = workbench_layout::clamp_floating_panel_position(
            workbench_layout::FloatingPanelPosition {
                x: origin.x.saturating_add(delta.0),
                y: origin.y.saturating_add(delta.1),
            },
            viewport_width,
            body_height,
            geometry,
        );
        if position == origin {
            return false;
        }
        self.floating_positions.insert(tool, position);
        true
    }

    /// Finish a captured drag after mouse release or window focus loss, preserving its last clamped position.
    pub(super) fn finish_floating_drag(&mut self) -> bool {
        self.end_floating_drag().is_some()
    }

    /// Escape cancels a floating drag by restoring the captured origin before the panel closes.
    pub(super) fn cancel_floating_drag(&mut self) -> bool {
        let Some(drag) = self.end_floating_drag() else {
            return false;
        };
        self.floating_positions.insert(drag.tool, drag.panel_origin);
        true
    }

    /// End the data-only drag snapshot so layout state remains cloneable and comparable.
    fn end_floating_drag(&mut self) -> Option<FloatingPanelDrag> {
        self.floating_drag.take()
    }

    /// The paint phase installs global pointer listeners only while a floating drag is active.
    pub(super) fn floating_drag_is_active(&self) -> bool {
        self.floating_drag.is_some()
    }

    pub(super) fn toggle(&mut self, settings: &ToolRailSettings, tool: ToolRailToolId) {
        self.reproject(settings);
        if tool == ToolRailToolId::Context {
            return;
        }
        if self.open_order.contains(&tool) {
            self.open_order.retain(|candidate| *candidate != tool);
            return;
        }

        let placement = panel_placement(settings, tool);
        self.open_order
            .retain(|candidate| panel_placement(settings, *candidate) != placement);
        self.open_order.push(tool);
        if self
            .floating_drag
            .is_some_and(|drag| !self.open_order.contains(&drag.tool))
        {
            self.end_floating_drag();
        }
    }

    pub(super) fn close(&mut self, settings: &ToolRailSettings, tool: ToolRailToolId) -> bool {
        self.reproject(settings);
        let was_open = self.open_order.contains(&tool);
        self.open_order.retain(|candidate| *candidate != tool);
        if self.floating_drag.is_some_and(|drag| drag.tool == tool) {
            self.end_floating_drag();
        }
        was_open
    }

    pub(super) fn activate(&mut self, tool: ToolRailToolId) {
        if let Some(index) = self
            .open_order
            .iter()
            .position(|candidate| *candidate == tool)
        {
            self.open_order.remove(index);
            self.open_order.push(tool);
        }
    }

    pub(super) fn reproject(&mut self, settings: &ToolRailSettings) -> ToolRailPanelSlots {
        let mut slots = ToolRailPanelSlots::default();
        let mut normalized = Vec::with_capacity(self.open_order.len());
        for tool in self.open_order.iter().copied() {
            if tool == ToolRailToolId::Context {
                continue;
            }
            let slot = panel_slot_mut(&mut slots, panel_placement(settings, tool));
            if let Some(previous) = slot.replace(tool) {
                normalized.retain(|candidate| *candidate != previous);
            }
            normalized.retain(|candidate| *candidate != tool);
            normalized.push(tool);
        }
        self.open_order = normalized;
        slots
    }

    pub(super) fn contains_open_tool(&self, tool: ToolRailToolId) -> bool {
        self.open_order.contains(&tool)
    }

    pub(super) fn project(&mut self, settings: &ToolRailSettings) -> ToolRailLayout {
        let panels = self.reproject(settings);
        ToolRailLayout { panels }
    }

    pub(super) fn remember_attached_width(
        &mut self,
        tool: ToolRailToolId,
        measured: gpui_kit::Pixels,
        default: gpui_kit::Pixels,
    ) {
        let width = measured.as_f32();
        let minimum = workbench_layout::ATTACHED_DOCK_CONTENT_MIN_WIDTH + RESIZABLE_EDGE_GUTTER;
        let maximum = ATTACHED_DOCK_MAX_WIDTH + RESIZABLE_EDGE_GUTTER;
        if !width.is_finite() || !(minimum..=maximum).contains(&width) {
            return;
        }

        if tool == ToolRailToolId::Context {
            return;
        }
        if (width - default.as_f32()).abs() <= 0.5 {
            self.shared_attached_width = None;
        } else {
            self.shared_attached_width = Some(measured);
        }
    }

    pub(super) fn restore_attached_widths(&mut self, widths: &BTreeMap<ToolRailToolId, u16>) {
        self.shared_attached_width = self
            .attached_tool
            .filter(|tool| *tool != ToolRailToolId::Context)
            .and_then(|tool| widths.get(&tool).copied())
            .or_else(|| {
                widths
                    .iter()
                    .filter(|(tool, _)| **tool != ToolRailToolId::Context)
                    .map(|(_, width)| *width)
                    .max()
            })
            .map(|width| px(f32::from(width) + RESIZABLE_EDGE_GUTTER));
    }

    pub(super) fn attached_width(&self, tool: ToolRailToolId) -> Option<gpui_kit::Pixels> {
        (tool != ToolRailToolId::Context)
            .then_some(self.shared_attached_width)
            .flatten()
    }

    pub(super) fn attached_tool(&self) -> Option<ToolRailToolId> {
        self.attached_tool
    }

    pub(super) fn remember_user_resize(
        &mut self,
        tool: ToolRailToolId,
        width: gpui_kit::Pixels,
    ) -> bool {
        if self.attached_tool != Some(tool) {
            return false;
        }
        let Some(default) = self.attached_default_width else {
            return false;
        };
        self.remember_attached_width(tool, width, default);
        true
    }

    pub(super) fn update_attached_default_width(
        &mut self,
        tool: ToolRailToolId,
        default_width: gpui_kit::Pixels,
    ) -> bool {
        if self.attached_tool != Some(tool) {
            return false;
        }

        let restore_default = self.attached_default_width != Some(default_width)
            && self.shared_attached_width.is_none();
        self.attached_default_width = Some(default_width);
        let width_is_now_default = self
            .shared_attached_width
            .is_some_and(|width| (width.as_f32() - default_width.as_f32()).abs() <= 0.5);
        if width_is_now_default {
            self.shared_attached_width = None;
        }
        restore_default
    }

    pub(super) fn set_attached_tool(
        &mut self,
        tool: Option<ToolRailToolId>,
        default_width: Option<gpui_kit::Pixels>,
    ) {
        self.attached_tool = tool;
        self.attached_default_width = default_width;
    }
}

impl RootView {
    /// Match main's drag-handle arrow controls using one rendered layout snapshot, keeping movement scoped to the floating tool.
    pub(super) fn handle_floating_tool_panel_key_down(
        &mut self,
        tool: ToolRailToolId,
        layout: FloatingPanelKeyLayout,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.to_ascii_lowercase();
        let (delta_x, delta_y) = match key.as_str() {
            "left" | "arrowleft" => (-1, 0),
            "right" | "arrowright" => (1, 0),
            "up" | "arrowup" => (0, -1),
            "down" | "arrowdown" => (0, 1),
            _ => return,
        };
        let settings = self.current_tool_rail_settings();
        if self.tool_rail_rendered_compact.0
            || self.tool_rail_state.project(&settings).panels.center != Some(tool)
        {
            return;
        }

        let step = if event.keystroke.modifiers.shift {
            40
        } else {
            12
        };
        window.prevent_default();
        cx.stop_propagation();
        if self.tool_rail_state.nudge_floating_position(
            tool,
            layout.rendered_position,
            (delta_x * step, delta_y * step),
            layout.viewport_width,
            layout.body_height,
            layout.geometry,
        ) {
            cx.notify();
        }
    }

    pub(super) fn current_workbench_layout_intent(&self) -> WorkbenchLayoutSettings {
        self.workbench_layout_intent
            .as_ref()
            .map(|intent| intent.layout.clone())
            .or_else(|| {
                self.settings_snapshot
                    .as_ref()
                    .map(|settings| settings.workbench_layout.clone())
            })
            .unwrap_or_default()
    }

    pub(super) fn request_workbench_layout_intent(
        &mut self,
        layout: WorkbenchLayoutSettings,
        cx: &mut Context<Self>,
    ) {
        if self.window_role != super::WindowRole::Primary {
            self.secondary_workbench_layout_customized = true;
            cx.notify();
            return;
        }
        let request_id = self.preferences_panel.update(cx, |panel, cx| {
            panel.request_workbench_layout(layout.clone(), cx)
        });
        self.workbench_layout_intent = Some(PendingWorkbenchLayout { request_id, layout });
        self.workbench_layout_save_error = None;
        cx.notify();
    }

    pub(super) fn restore_workbench_layout(
        &mut self,
        layout: &WorkbenchLayoutSettings,
        cx: &mut Context<Self>,
    ) {
        self.host_sidebar_collapsed = layout.host_sidebar_collapsed;
        self.workbench_sidebar_restore_width = Some(px(
            f32::from(layout.host_sidebar_width) + RESIZABLE_EDGE_GUTTER
        ));
        self.workbench_sidebar_restore_pending = !self.host_sidebar_collapsed;
        self.workbench_top_restore_height = Some(px(f32::from(layout.top_panel_height)));
        self.workbench_top_restore_pending = true;
        self.workbench_bottom_restore_height = Some(px(f32::from(layout.bottom_panel_height)));
        self.workbench_bottom_restore_pending = true;
        self.tool_rail_state
            .restore_attached_widths(&layout.dock_panel_widths);
        self.prepare_attached_dock_width_restore(self.tool_rail_state.attached_tool());
        cx.notify();
    }

    pub(super) fn accept_workbench_layout_receipt(
        &mut self,
        request_id: u64,
        layout: WorkbenchLayoutSettings,
        cx: &mut Context<Self>,
    ) {
        if accept_workbench_layout_baseline(
            &mut self.settings_snapshot,
            &mut self.workbench_layout_intent,
            request_id,
            layout,
        ) {
            self.workbench_layout_save_error = None;
        }
        if super::quit::quit_preparation_is_running(
            self.host_lifecycle,
            self.host_shutdown_requested,
        ) && self.pending_quit_intent.is_some()
            && !self
                .preferences_panel
                .read(cx)
                .is_workbench_layout_save_in_flight()
        {
            let preferences = self.preferences_panel.clone();
            if preferences.update(cx, |panel, cx| panel.request_quit(cx)) {
                let _ = self.continue_quit_after_preferences(cx);
            }
        }
        cx.notify();
    }

    fn record_user_sidebar_width(&mut self, width: gpui_kit::Pixels, cx: &mut Context<Self>) {
        let Some(content) = workbench_content_dimension(width, RESIZABLE_EDGE_GUTTER, 168, 360)
        else {
            return;
        };
        if self.host_sidebar_collapsed {
            return;
        }
        self.workbench_layout_restore_generation =
            self.workbench_layout_restore_generation.wrapping_add(1);
        self.workbench_sidebar_restore_width = Some(width);
        self.workbench_sidebar_restore_pending = false;
        if self.window_role == super::WindowRole::Primary {
            let mut layout = self.current_workbench_layout_intent();
            layout.host_sidebar_width = content;
            self.request_workbench_layout_intent(layout, cx);
        } else {
            self.secondary_workbench_layout_customized = true;
            cx.notify();
        }
    }

    pub(super) fn record_user_top_height(
        &mut self,
        tool: ToolRailToolId,
        height: gpui_kit::Pixels,
        cx: &mut Context<Self>,
    ) {
        let Some(content) = workbench_content_dimension(height, 0.0, 180, 4_000) else {
            return;
        };
        let settings = self.current_tool_rail_settings();
        if self.tool_rail_state.project(&settings).panels.top != Some(tool) {
            return;
        }
        self.workbench_layout_restore_generation =
            self.workbench_layout_restore_generation.wrapping_add(1);
        self.workbench_top_restore_height = Some(height);
        self.workbench_top_restore_pending = false;
        if self.window_role == super::WindowRole::Primary {
            let mut layout = self.current_workbench_layout_intent();
            layout.top_panel_height = content;
            self.request_workbench_layout_intent(layout, cx);
        } else {
            self.secondary_workbench_layout_customized = true;
            cx.notify();
        }
    }

    fn record_user_bottom_height(
        &mut self,
        tool: ToolRailToolId,
        height: gpui_kit::Pixels,
        cx: &mut Context<Self>,
    ) {
        let Some(content) = workbench_content_dimension(height, 0.0, 180, 4_000) else {
            return;
        };
        let settings = self.current_tool_rail_settings();
        if self.tool_rail_state.project(&settings).panels.bottom != Some(tool) {
            return;
        }
        self.workbench_layout_restore_generation =
            self.workbench_layout_restore_generation.wrapping_add(1);
        self.workbench_bottom_restore_height = Some(height);
        self.workbench_bottom_restore_pending = false;
        if self.window_role == super::WindowRole::Primary {
            let mut layout = self.current_workbench_layout_intent();
            layout.bottom_panel_height = content;
            self.request_workbench_layout_intent(layout, cx);
        } else {
            self.secondary_workbench_layout_customized = true;
            cx.notify();
        }
    }

    fn confirm_workbench_layout_readback(&mut self, cx: &mut Context<Self>) {
        if !self
            .preferences_panel
            .update(cx, |panel, cx| panel.confirm_workbench_layout_readback(cx))
        {
            self.workbench_layout_save_error = Some(crate::locale::text(
                "Layout is not verified. Reload in Settings; explicitly retry the current layout if it differs.",
            ));
            cx.notify();
        }
    }

    pub(super) fn close_compact_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.compact_host_drawer_open = false;
        self.compact_tool_drawer_open = false;
        let focus_is_blocked = logical_input_modal_blocked(
            self.connections_modal_is_active(),
            self.snippet_editor_modal_open,
            self.root_confirmation_owner.is_some(),
            self.pending_quit_intent.is_some(),
        ) || window.has_active_prompt();
        if !focus_is_blocked {
            if let Some(focus) = self.compact_drawer_return_focus.take() {
                if self.focus_handle.contains(&focus, window) {
                    window.focus(&focus, cx);
                } else {
                    window.focus(&self.focus_handle, cx);
                }
            } else {
                window.focus(&self.focus_handle, cx);
            }
        } else {
            self.compact_drawer_return_focus = None;
        }
        cx.notify();
    }

    fn toggle_compact_host_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_pending_pane_focus();
        self.pending_tool_rail_placement_focus = None;
        if self.compact_host_drawer_open {
            self.dismiss_compact_drawer(None, window, cx);
            return;
        }

        if !self.compact_host_drawer_open && !self.compact_tool_drawer_open {
            self.compact_drawer_return_focus = window.focused(cx);
        }
        self.compact_tool_drawer_open = false;
        self.compact_host_drawer_open = true;
        window.focus(&self.compact_drawer_focus_handle, cx);
        cx.notify();
    }

    pub(super) fn toggle_host_sidebar_from_toolbar(
        &mut self,
        compact_width: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if compact_width {
            self.toggle_compact_host_drawer(window, cx);
        } else {
            self.set_host_sidebar_collapsed(!self.host_sidebar_collapsed, cx);
            let settings = self.current_tool_rail_settings();
            let panels = self.tool_rail_state.project(&settings).panels;
            let projected = project_workbench_viewport(self, panels, window, cx);
            if sidebar_expansion_needs_drawer(
                self.host_sidebar_collapsed,
                projected.plan.compact_width,
            ) {
                self.toggle_compact_host_drawer(window, cx);
            }
        }
    }

    pub(super) fn project_toolbar_zone_entries(
        &self,
        cx: &Context<Self>,
    ) -> super::toolbar_chrome::ToolbarZoneEntries {
        let settings = self.current_tool_rail_settings();
        let context = self.tool_context(cx);
        let sftp_workbench_available =
            self.files_pane.is_some();
        super::toolbar_chrome::project_toolbar_zones(
            &settings,
            |tool| self.tool_rail_state.contains_open_tool(tool),
            |item| match item {
                ToolbarItemId::Tool(tool) => {
                    self.tool_instances.is_applicable(tool, &context)
                }
                ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench) => {
                    sftp_workbench_available
                }
                ToolbarItemId::Action(WorkbenchActionItemId::KeyVault) => {
                    self.key_vault_unlocked.is_some()
                }
                ToolbarItemId::Action(
                    WorkbenchActionItemId::ToggleHostSidebar
                    | WorkbenchActionItemId::Settings
                    | WorkbenchActionItemId::CreateHost,
                ) => true,
            },
        )
    }

    pub(super) fn close_create_host_menu(&mut self) {
        self.create_host_menu_open = false;
        self.suppress_next_create_host_click = false;
        self.create_host_menu = None;
    }
}

pub(super) struct ActiveToolbarDrag {
    item: ToolbarItemId,
    preview_id: gpui_kit::EntityId,
    preview: gpui_kit::WeakEntity<super::toolbar_chrome::ToolbarChromeDragPreview>,
    _release_subscription: gpui_kit::Subscription,
}

impl ActiveToolbarDrag {
    pub(super) fn is_live(&self, has_active_drag: bool) -> bool {
        has_active_drag && self.preview.upgrade().is_some()
    }
}

impl RootView {
    pub(super) fn begin_toolbar_drag(
        &mut self,
        item: ToolbarItemId,
        preview: &Entity<super::toolbar_chrome::ToolbarChromeDragPreview>,
        cx: &mut Context<Self>,
    ) {
        let preview_id = preview.entity_id();
        let weak_preview = preview.downgrade();
        let release_subscription = cx.observe_release(preview, move |root, _, cx| {
            if root
                .active_toolbar_drag
                .as_ref()
                .is_some_and(|active| active.preview_id == preview_id)
            {
                root.active_toolbar_drag = None;
                cx.notify();
            }
        });
        self.active_toolbar_drag = Some(ActiveToolbarDrag {
            item,
            preview_id,
            preview: weak_preview,
            _release_subscription: release_subscription,
        });
        self.close_create_host_menu();
        cx.notify();
    }

    pub(super) fn reconcile_active_toolbar_drag(&mut self, cx: &App) -> Option<ToolbarItemId> {
        let still_active = self
            .active_toolbar_drag
            .as_ref()
            .is_some_and(|active| active.is_live(cx.has_active_drag()));
        if !still_active {
            self.active_toolbar_drag = None;
        }
        self.active_toolbar_drag.as_ref().map(|active| active.item)
    }

    pub(super) fn reorder_toolbar_item_onto(
        &mut self,
        source: ToolbarItemId,
        target: ToolbarItemId,
        target_zone: ToolbarZone,
        cx: &mut Context<Self>,
    ) {
        self.active_toolbar_drag = None;
        let changed = self.preferences_panel.update(cx, |panel, cx| {
            panel.edit_toolbar_settings(
                |tool_rail| tool_rail.reorder_drop_onto(source, target, target_zone),
                cx,
            )
        });
        if changed {
            cx.notify();
        }
    }

    pub(super) fn reorder_toolbar_item_to_zone_end(
        &mut self,
        source: ToolbarItemId,
        target_zone: ToolbarZone,
        cx: &mut Context<Self>,
    ) {
        self.active_toolbar_drag = None;
        let changed = self.preferences_panel.update(cx, |panel, cx| {
            panel.edit_toolbar_settings(
                |tool_rail| tool_rail.reorder_drop_at_zone_end(source, target_zone),
                cx,
            )
        });
        if changed {
            cx.notify();
        }
    }

    pub(super) fn activate_tool_rail_panel_from_shortcut(
        &mut self,
        tool: ToolRailToolId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (compact_panels, compact_active_tool) = self.tool_rail_rendered_compact;
        self.activate_compact_tool_rail_panel(
            tool,
            compact_active_tool,
            compact_panels,
            window,
            cx,
        );
    }

    pub(super) fn activate_compact_tool_rail_panel(
        &mut self,
        tool: ToolRailToolId,
        compact_active_tool: Option<ToolRailToolId>,
        compact_panels: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_tool_rail_placement_focus = None;
        if !compact_panels {
            self.toggle_tool_rail_panel(tool, window, cx);
            let settings = self.current_tool_rail_settings();
            let panels = self.tool_rail_state.project(&settings).panels;
            let plan = project_workbench_viewport(self, panels, window, cx).plan;
            if let Some(tool) = compact_tool_panel_open_target(tool, panels, plan) {
                self.clear_pending_pane_focus();
                self.pending_tool_rail_placement_focus = None;
                self.show_compact_tool_panel(tool, window, cx);
            }
            return;
        }

        self.clear_pending_pane_focus();
        if compact_tool_rail_panel_should_close(
            self.compact_tool_drawer_open,
            compact_active_tool,
            tool,
        ) {
            self.dismiss_compact_drawer(Some(tool), window, cx);
            return;
        }

        self.show_compact_tool_panel(tool, window, cx);
    }

    pub(super) fn show_compact_tool_panel(
        &mut self,
        tool: ToolRailToolId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_tool_rail_active_tab();
        if tool == ToolRailToolId::Snippets
            && !self.return_workspace_before_snippets_rail(window, cx)
        {
            return;
        }
        let current_tab = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.snapshot().active_tab_id.clone());
        self.tool_rail_state
            .show_compact_drawer_for_tab(current_tab.as_ref());
        if !self.tool_rail_state.open_order.contains(&tool) {
            let right_dock_was_collapsed = self.right_dock_collapsed;
            self.right_dock_collapsed = false;
            // Re-read the projected order after each close so a settings reproject cannot reopen a stale collision.
            while let Some(open_tool) = self.tool_rail_state.open_order.last().copied() {
                self.toggle_tool_rail_panel(open_tool, window, cx);
            }
            self.right_dock_collapsed = right_dock_was_collapsed;
            self.toggle_tool_rail_panel(tool, window, cx);
            self.right_dock_collapsed = right_dock_was_collapsed;
        }
        self.tool_rail_state.activate(tool);
        if !self.compact_host_drawer_open && !self.compact_tool_drawer_open {
            self.compact_drawer_return_focus = window.focused(cx);
        }
        self.compact_host_drawer_open = false;
        self.compact_tool_drawer_open = true;
        window.focus(&self.compact_drawer_focus_handle, cx);
        cx.notify();
    }
}

pub(super) fn compact_tool_drawer_should_be_visible(
    compact_panels: bool,
    active_tool: Option<ToolRailToolId>,
    host_drawer_open: bool,
) -> bool {
    compact_panels && active_tool.is_some() && !host_drawer_open
}

pub(super) fn tool_rail_panel_mounted(
    root: &RootView,
    panels: ToolRailPanelSlots,
    tool: ToolRailToolId,
    window: &mut Window,
    cx: &mut Context<RootView>,
) -> bool {
    let plan = project_workbench_viewport(root, panels, window, cx).plan;
    if !plan.compact_panels {
        return (panels.attached == Some(tool) && !root.right_dock_collapsed)
            || panels.left == Some(tool)
            || panels.top == Some(tool)
            || panels.bottom == Some(tool)
            || panels.center == Some(tool);
    }

    let (blocked, focus_blocked, should_show) =
        compact_tool_drawer_projection(root, plan, window, cx);
    should_show
        && plan.compact_active_tool == Some(tool)
        && !blocked
        && (root.compact_tool_drawer_open || !focus_blocked)
}

fn compact_tool_drawer_projection(
    root: &RootView,
    plan: workbench_layout::WorkbenchLayoutPlan,
    window: &mut Window,
    cx: &mut Context<RootView>,
) -> (bool, bool, bool) {
    let blocked = root.connections_modal_is_active()
        || super::snippet_editor::is_open(root)
        || root.pending_quit_intent.is_some()
        || window.has_active_prompt();
    let focus_blocked = blocked
        || root.connection_prompt_modal_open
        || root.root_confirmation_owner.is_some()
        || window.has_active_dialog(cx);
    let should_show = compact_tool_drawer_should_be_visible(
        plan.compact_panels,
        plan.compact_active_tool,
        root.compact_host_drawer_open,
    ) && !root.tool_rail_state.compact_drawer_is_hidden();
    (blocked, focus_blocked, should_show)
}

pub(super) fn compact_tool_rail_panel_should_close(
    drawer_open: bool,
    active_tool: Option<ToolRailToolId>,
    requested_tool: ToolRailToolId,
) -> bool {
    drawer_open && active_tool == Some(requested_tool)
}

pub(super) fn compact_tool_panel_open_target(
    requested_tool: ToolRailToolId,
    panels: ToolRailPanelSlots,
    plan: workbench_layout::WorkbenchLayoutPlan,
) -> Option<ToolRailToolId> {
    (plan.compact_panels && tool_is_in_panel_slots(requested_tool, panels))
        .then_some(requested_tool)
}

/// All right tools share main's total width after removing the rail while retaining the GPUI resize gutter.
pub(super) fn attached_dock_default_width(viewport_width: f32) -> gpui_kit::Pixels {
    px(
        workbench_layout::main_attached_dock_total_to_gpui_panel_width(
            workbench_layout::initial_tool_panel_width(viewport_width),
        ),
    )
}

fn panel_placement(settings: &ToolRailSettings, tool: ToolRailToolId) -> ToolRailPanelPlacement {
    settings.effective_panel_placement(tool)
}

fn sidebar_expansion_needs_drawer(user_collapsed: bool, compact_width: bool) -> bool {
    !user_collapsed && compact_width
}

fn panel_slot_mut(
    slots: &mut ToolRailPanelSlots,
    placement: ToolRailPanelPlacement,
) -> &mut Option<ToolRailToolId> {
    match placement {
        ToolRailPanelPlacement::Attached => &mut slots.attached,
        ToolRailPanelPlacement::Left => &mut slots.left,
        ToolRailPanelPlacement::Top => &mut slots.top,
        ToolRailPanelPlacement::Bottom => &mut slots.bottom,
        ToolRailPanelPlacement::Center => &mut slots.center,
    }
}

pub(super) fn render_workbench(
    root: &mut RootView,
    center_content: AnyElement,
    tool_panels: WorkbenchToolPanels,
    top_banners: Vec<AnyElement>,
    window: &mut Window,
    cx: &mut Context<RootView>,
) -> impl IntoElement + use<> {
    let host_navigation = root.host_navigation.clone();
    super::connections::refresh_host_session_projection(root, cx);
    let higher_priority_modal = root.connection_prompt_modal_open
        || root.pending_quit_intent.is_some()
        || root.quit_ready_intent.is_some()
        || root.split_target_picker.read(cx).is_open()
        || root
            .quick_open_view
            .as_ref()
            .is_some_and(|view| view.read(cx).is_open())
        || window.has_active_prompt();
    let forward_form_status_on_top = forward_form_status_on_top(
        root.root_confirmation_owner == Some(RootConfirmationOwner::Operations),
        root.root_confirmation_operations_view
            .as_ref()
            .is_some_and(|view| view.read(cx).is_forward_form_open()),
        higher_priority_modal,
    );
    let feedback_obscured = !forward_form_status_on_top
        && (logical_input_modal_blocked(
            root.connections_modal_is_active(),
            root.snippet_editor_modal_open,
            root.root_confirmation_owner.is_some(),
            root.pending_quit_intent.is_some() || root.quit_ready_intent.is_some(),
        ) || higher_priority_modal);
    track_workbench_status_toast(root, feedback_obscured, cx);
    let theme = ThemeTokens::current(window, cx).for_workbench();
    let resize_handle_appearance = super::workbench_resize::appearance(theme.accent);
    let ui_font_family =
        cx.read_global::<gpui_kit::component::Theme, _>(|theme, _| theme.font_family.clone());
    let sidebar_background = theme.materials.chrome;
    let workspace_background = theme.materials.workspace;
    let panel_background = theme.materials.panel;
    let show_empty_terminal =
        root.center_panel == CenterPanel::Terminal && !workspace_has_active_tab(root);
    let WorkbenchToolPanels {
        layout,
        mut renderers,
    } = tool_panels;
    let snippet_editor_open = super::snippet_editor::is_open(root);
    if snippet_editor_open {
        renderers.insert(
            ToolRailToolId::Snippets,
            super::snippet_editor::suspended_renderer(),
        );
    }
    let center_content = if snippet_editor_open && root.center_panel == CenterPanel::Commands {
        super::snippet_editor::suspended_renderer()
    } else {
        center_content
    };
    let ToolRailLayout { panels } = layout;
    let zone_entries = root.project_toolbar_zone_entries(cx);
    let right_rail_visible = !zone_entries.right_rail_is_empty();

    let focused_session = (root.center_panel == CenterPanel::Terminal)
        .then(|| {
            root.workspace_controller
                .as_ref()
                .and_then(|controller| focused_workspace_pane(controller.snapshot()))
                .and_then(|pane_id| root.workspace_runtime.session_for_pane(&pane_id).cloned())
        })
        .flatten();
    if let Some((session_id, tools)) = focused_session.as_ref().and_then(|session_id| {
        root.workspace_tools
            .get(session_id)
            .map(|tools| (session_id, tools))
    }) {
        let session_id = session_id.clone();
        tools.update(cx, |tools, cx| {
            tools.set_session(Some(session_id), window, cx);
        });
    }

    let viewport = window.viewport_size();
    root.tool_rail_state
        .remember_viewport_width(viewport.width.as_f32());
    let WorkbenchViewportProjection {
        plan: layout_plan,
        failed_file_tab,
        workspace_notice,
        recovery_max_height,
    } = project_workbench_viewport(root, panels, window, cx);
    if (root.compact_host_drawer_open && !layout_plan.compact_width)
        || (root.compact_tool_drawer_open && !layout_plan.compact_panels)
    {
        root.close_compact_drawer(window, cx);
    }
    root.tool_rail_rendered_compact = (layout_plan.compact_panels, layout_plan.compact_active_tool);
    let effective_host_sidebar_collapsed = layout_plan.effective_host_sidebar_collapsed;
    let compact_panels = layout_plan.compact_panels;
    let compact_active_tool = layout_plan.compact_active_tool;
    let (compact_drawer_blocked, compact_drawer_focus_blocked, should_show_active_compact_tool) =
        compact_tool_drawer_projection(root, layout_plan, window, cx);
    if !compact_drawer_focus_blocked {
        if should_show_active_compact_tool {
            if !root.compact_tool_drawer_open {
                if root.compact_drawer_return_focus.is_none() {
                    root.compact_drawer_return_focus = window.focused(cx);
                }
                root.compact_tool_drawer_open = true;
                window.focus(&root.compact_drawer_focus_handle, cx);
            }
        } else if root.compact_tool_drawer_open && !root.compact_host_drawer_open {
            root.close_compact_drawer(window, cx);
        }
    }
    let show_compact_host_drawer =
        layout_plan.compact_width && root.compact_host_drawer_open && !compact_drawer_blocked;
    let show_compact_tool_drawer =
        should_show_active_compact_tool && root.compact_tool_drawer_open && !compact_drawer_blocked;

    let density = super::preferences::interface_density_metrics(root);
    let rail_button_height =
        tool_rail_button_height(super::preferences::current_interface_density(root));
    let sidebar_toggle_label = if layout_plan.compact_width {
        if root.compact_host_drawer_open {
            crate::locale::text("Close host list")
        } else {
            crate::locale::text("Show host list")
        }
    } else if root.host_sidebar_collapsed {
        crate::locale::text("Show host sidebar")
    } else {
        crate::locale::text("Hide host sidebar")
    };
    let toolbar_locked = root.preferences_panel.read(cx).toolbar_controls_locked();
    let active_toolbar_drag = root.reconcile_active_toolbar_drag(cx);
    let toolbar_ctx = super::toolbar_chrome::ToolbarRenderContext {
        compact_width: layout_plan.compact_width,
        compact_panels,
        compact_active_tool,
        panels,
        preferences_selected: root.preferences_tab_is_selected(),
        sftp_workbench_selected: root.shared_sftp_workbench_is_selected(),
        sidebar_toggle_label,
        rail_button_height,
        toolbar_locked,
        theme,
    };

    let top_bar_zones_chrome_width = TOP_BAR_TABS_LEAD_PADDING
        + if zone_entries.top_left.is_empty() {
            0.0
        } else {
            TOP_BAR_ZONE_CHROME_WIDTH
        }
        + if zone_entries.top_right.is_empty() {
            0.0
        } else {
            TOP_BAR_ZONE_CHROME_WIDTH
        };
    #[cfg(target_os = "windows")]
    let title_bar_system_chrome_width = {
        let supported = window.window_controls();
        let button_count = 1 + usize::from(supported.minimize) + usize::from(supported.maximize);
        TITLE_BAR_DRAG_SPACE_WIDTH
            + WINDOWS_TITLE_BAR_CONTROL_WIDTH * button_count as f32
            + top_bar_zones_chrome_width
    };
    #[cfg(target_os = "macos")]
    let title_bar_system_chrome_width = if window.is_fullscreen() {
        MACOS_FULLSCREEN_TITLE_BAR_CHROME_WIDTH
    } else {
        NON_WINDOWS_TITLE_BAR_SYSTEM_CHROME_WIDTH
    } + top_bar_zones_chrome_width;
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let title_bar_system_chrome_width =
        NON_WINDOWS_TITLE_BAR_SYSTEM_CHROME_WIDTH + top_bar_zones_chrome_width;

    let (top_left_budget, top_right_budget) = workbench_layout::top_bar_toolbar_slot_budgets(
        viewport.width.as_f32(),
        title_bar_system_chrome_width,
        super::toolbar_chrome::TOP_BAR_TOOLBAR_BUTTON_SIZE + TOP_BAR_TOOLBAR_ITEM_GAP,
        zone_entries.top_left.len(),
        zone_entries.top_right.len(),
    );
    let top_left_elements = super::toolbar_chrome::render_toolbar_zone_elements(
        root,
        ToolbarZone::TopLeft,
        &zone_entries.top_left,
        top_left_budget,
        &toolbar_ctx,
        cx,
    );
    let top_right_elements = super::toolbar_chrome::render_toolbar_zone_elements(
        root,
        ToolbarZone::TopRight,
        &zone_entries.top_right,
        top_right_budget,
        &toolbar_ctx,
        cx,
    );
    let mut title_content = div()
        .id("workbench-title-content")
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .flex()
        .items_center();
    let show_top_left = !top_left_elements.is_empty()
        || active_toolbar_drag.is_some_and(|item| item.allows_zone(ToolbarZone::TopLeft));
    if show_top_left {
        let top_left_is_empty = top_left_elements.is_empty();
        let top_left_group = super::toolbar_chrome::attach_toolbar_zone_drop_target(
            div()
                .id("workbench-title-top-left")
                .debug_selector(|| "workbench-title-top-left".into())
                .occlude()
                .flex_shrink_0()
                .h_full()
                .pl_1()
                .pr_1()
                .when(top_left_is_empty, |slot| {
                    slot.min_w(px(super::toolbar_chrome::TOP_BAR_TOOLBAR_BUTTON_SIZE + 8.0))
                        .child(
                            div()
                                .w(px(super::toolbar_chrome::TOP_BAR_TOOLBAR_BUTTON_SIZE))
                                .h(px(super::toolbar_chrome::TOP_BAR_TOOLBAR_BUTTON_SIZE))
                                .rounded(theme.control_radius)
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.subtle_background()),
                        )
                })
                .flex()
                .items_center()
                .gap_1()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(top_left_elements)
                .when(!top_left_is_empty, |slot| {
                    slot.child(div().pl_1().h_full().flex().items_center().child(
                        crate::features::navigation_chrome::navigation_separator(theme.border),
                    ))
                }),
            ToolbarZone::TopLeft,
            toolbar_locked,
            theme,
            cx,
        );
        title_content = title_content.child(top_left_group);
    }
    let show_top_right_zone = !top_right_elements.is_empty()
        || active_toolbar_drag.is_some_and(|item| item.allows_zone(ToolbarZone::TopRight));
    let top_right_toolbar = show_top_right_zone.then(|| {
        let top_right_is_empty = top_right_elements.is_empty();
        let top_right_group = super::toolbar_chrome::attach_toolbar_zone_drop_target(
            div()
                .id("workbench-title-top-right")
                .debug_selector(|| "workbench-title-top-right".into())
                .occlude()
                .flex_shrink_0()
                .h_full()
                .pl_1()
                .pr_1()
                .when(top_right_is_empty, |slot| {
                    slot.min_w(px(super::toolbar_chrome::TOP_BAR_TOOLBAR_BUTTON_SIZE + 8.0))
                        .child(
                            div()
                                .w(px(super::toolbar_chrome::TOP_BAR_TOOLBAR_BUTTON_SIZE))
                                .h(px(super::toolbar_chrome::TOP_BAR_TOOLBAR_BUTTON_SIZE))
                                .rounded(theme.control_radius)
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.subtle_background()),
                        )
                })
                .flex()
                .items_center()
                .gap_1()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .children(top_right_elements)
                .when(
                    cfg!(target_os = "windows") && !top_right_is_empty,
                    |slot| {
                        slot.child(div().pl_1().h_full().flex().items_center().child(
                            crate::features::navigation_chrome::navigation_separator(theme.border),
                        ))
                    },
                ),
            ToolbarZone::TopRight,
            toolbar_locked,
            theme,
            cx,
        );
        top_right_group.into_any_element()
    });
    let update_button = root
        .updates
        .as_ref()
        .and_then(|updates| updates.read(cx).found.clone())
        .map(|update| {
            div()
                .id("workbench-update")
                .occlude()
                .flex_shrink_0()
                .pr_1()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Button::new("workbench-update-button")
                        .compact()
                        .outline()
                        .icon(IconName::Download)
                        .label(update.version.clone())
                        .tooltip(crate::locale::text(format!(
                            "Version {} is available",
                            update.version
                        )))
                        .on_click(cx.listener(|root, _: &ClickEvent, window, cx| {
                            root.open_preferences_tab(window, cx);
                            root.preferences_panel
                                .update(cx, |panel, cx| panel.show_about(window, cx));
                        })),
                )
        });
    let tabs_bar = div()
        .id("workbench-tabs-bar")
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .flex()
        .items_center()
        .pl_1()
        .gap_1()
        .overflow_hidden()
        .child(
            div()
                .id("workbench-tabs-list")
                .flex_1()
                .flex_shrink_1()
                .min_w(px(0.))
                .h_full()
                .overflow_hidden()
                .child(root.workspace_tabs_view.clone()),
        )
        .children(update_button);
    #[cfg(not(target_os = "windows"))]
    let title_content = title_content
        .child(tabs_bar)
        .child(
            div()
                .id("workbench-title-bar-drag-space")
                .debug_selector(|| "workbench-title-bar-drag-space".to_owned())
                .w(px(TITLE_BAR_DRAG_SPACE_WIDTH))
                .h_full()
                .flex_shrink_0()
                .window_control_area(gpui_kit::WindowControlArea::Drag),
        )
        .when_some(top_right_toolbar, |content, toolbar| {
            content.child(div().h_full().flex().items_center().pr_1().child(toolbar))
        })
        .into_any_element();
    #[cfg(target_os = "windows")]
    let title_content = title_content.child(tabs_bar).into_any_element();

    #[cfg(target_os = "windows")]
    let title_bar = windows_workbench_title_bar(
        title_content,
        top_right_toolbar,
        sidebar_background,
        theme,
        window,
    );
    #[cfg(not(target_os = "windows"))]
    let title_bar = {
        let root_entity = cx.entity();
        TitleBar::new()
            .h(px(36.))
            .bg(sidebar_background)
            .border_b_1()
            .border_color(theme.border)
            .on_close_window(move |_: &ClickEvent, window, app| {
                root_entity.update(app, |root, cx| {
                    root.handle_window_close_request(window, cx);
                });
            })
            .child(title_content)
    };

    let compact_host_navigation = host_navigation.clone();
    let (footer_x, footer_y) = match super::preferences::current_interface_density(root) {
        InterfaceDensity::Compact => (12., 3.),
        InterfaceDensity::Comfortable => (14., 3.),
        InterfaceDensity::Spacious => (16., 5.),
    };
    let expanded_sidebar_width = {
        let state = root.workbench_sidebar_resizable_state.read(cx);
        root.workbench_sidebar_restore_width
            .filter(|_| root.workbench_sidebar_restore_pending)
            .or_else(|| state.sizes().first().copied())
            .unwrap_or(px(HOST_NAVIGATION_WIDTH + RESIZABLE_EDGE_GUTTER))
            .as_f32()
            - RESIZABLE_EDGE_GUTTER
    }
    .max(0.0);
    let left_sidebar = {
        let mut sidebar = div()
            .id("workbench-left-sidebar")
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(sidebar_background)
            .border_r_1()
            .border_color(theme.border)
            .text_color(theme.foreground)
            .child(host_navigation.map_or_else(
                || {
                    div()
                        .id("workbench-host-navigation-unavailable")
                        .flex_1()
                        .text_color(theme.muted)
                        .child(crate::locale::text("Host navigation is not configured."))
                },
                |navigation| {
                    div()
                        .id("workbench-host-navigation-slot")
                        .flex_1()
                        .min_h(px(0.))
                        .child(navigation)
                },
            ));
        if !effective_host_sidebar_collapsed
            && let Some(footer) = render_sidebar_footer(
                root,
                &zone_entries.left_bottom,
                &zone_entries.left_bottom_right,
                active_toolbar_drag,
                expanded_sidebar_width,
                footer_x,
                footer_y,
                &toolbar_ctx,
                theme,
                cx,
            )
        {
            sidebar = sidebar.child(footer);
        }
        sidebar.into_any_element()
    };

    let left_tool_panel = (!compact_panels)
        .then_some(panels.left)
        .flatten()
        .map(|tool| {
            let content = renderers.take_for(tool);
            let content = { content };
            div()
                .id("workbench-tool-panel-left-host")
                .on_key_down(cx.listener(move |root, event, window, cx| {
                    root.handle_docked_tool_panel_key_down(
                        ToolRailPanelPlacement::Left,
                        tool,
                        event,
                        window,
                        cx,
                    );
                }))
                .w_full()
                .h_full()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .overflow_hidden()
                .bg(sidebar_background)
                .child(workbench_tool_panel_slot(
                    "workbench-tool-panel-left",
                    content,
                ))
        });

    let mut center_column = div()
        .id("workbench-center-column")
        .flex_1()
        .min_w(px(layout_plan.center_min_width))
        .h_full()
        .flex()
        .flex_col()
        .overflow_hidden();

    if root.configuration_recovery.mode
        == dustterm_domain::preferences::ConfigurationMode::ReadOnlyRecovery
    {
        let recovery_rows = root
            .configuration_recovery
            .issues
            .iter()
            .enumerate()
            .map(|(index, issue)| {
                let path = super::safe_relative_configuration_path(&issue.relative_path);
                let category = match issue.kind {
                    dustterm_domain::preferences::ConfigurationIssueKind::MalformedToml => {
                        crate::locale::text("Invalid TOML")
                    }
                    dustterm_domain::preferences::ConfigurationIssueKind::UnsupportedSchema => {
                        crate::locale::text("Unsupported configuration version")
                    }
                    dustterm_domain::preferences::ConfigurationIssueKind::Unreadable => {
                        crate::locale::text("Configuration could not be read")
                    }
                };
                let location = match (issue.line, issue.column) {
                    (Some(line), Some(column)) => {
                        crate::locale::text(format!("Line {line}, column {column}"))
                    }
                    (Some(line), None) => crate::locale::text(format!("Line {line}")),
                    (None, Some(column)) => crate::locale::text(format!("Column {column}")),
                    (None, None) => crate::locale::text("Location unavailable"),
                };
                let diagnostic = format!("{path} · {category} · {location}");
                let diagnostic_tooltip = diagnostic.clone();
                div()
                    .id(format!(
                        "workbench-configuration-recovery-diagnostic-{index}-{path}"
                    ))
                    .h(px(super::RECOVERY_ISSUE_ROW_HEIGHT))
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .tooltip(move |window, cx| {
                        Tooltip::new(diagnostic_tooltip.clone()).build(window, cx)
                    })
                    .child(diagnostic)
            })
            .collect::<Vec<_>>();
        let recovery_title = crate::locale::text(format!(
            "Configuration is in read-only recovery mode: writes are disabled; {} diagnostics found.",
            root.configuration_recovery.issues.len()
        ));
        let recovery_title_tooltip = recovery_title.clone();
        center_column = center_column.child(
            div()
                .id("workbench-configuration-recovery")
                .w_full()
                .max_h(px(recovery_max_height))
                .flex()
                .flex_col()
                .px_3()
                .overflow_hidden()
                .bg(panel_background)
                .child(
                    div()
                        .id("workbench-configuration-recovery-header")
                        .w_full()
                        .h(px(super::RECOVERY_BANNER_HEADER_HEIGHT))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .id("workbench-configuration-recovery-title")
                                .w_full()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(theme.text_xs)
                                .text_color(theme.error)
                                .tooltip(move |window, cx| {
                                    Tooltip::new(recovery_title_tooltip.clone()).build(window, cx)
                                })
                                .child(recovery_title),
                        ),
                )
                .child(
                    div()
                        .id("workbench-configuration-recovery-rows")
                        .w_full()
                        .max_h(px(
                            recovery_max_height - super::RECOVERY_BANNER_HEADER_HEIGHT
                        ))
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .children(recovery_rows),
                ),
        );
    }

    if let Some(notice) = workspace_notice {
        let notice_tooltip = notice.clone();
        center_column = center_column.child(
            div()
                .id("workbench-workspace-notice")
                .w_full()
                .min_w(px(0.))
                .px_3()
                .py_2()
                .overflow_hidden()
                .bg(panel_background)
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .whitespace_nowrap()
                .text_ellipsis()
                .tooltip(move |window, cx| Tooltip::new(notice_tooltip.clone()).build(window, cx))
                .child(crate::locale::text(notice)),
        );
    }

    if let Some((tab_id, message)) = failed_file_tab {
        let retry_label = crate::locale::text("Retry restore");
        let message_tooltip = message.clone();
        let retry = Button::new("workbench-retry-file-tab-restore")
            .compact()
            .secondary()
            .icon(IconName::RefreshCw)
            .label(retry_label.clone())
            .accessibility_label(retry_label.clone())
            .tooltip(retry_label)
            .tab_stop(true)
            .on_click(cx.listener(move |root, _, window, cx| {
                root.retry_workspace_file_tab(&tab_id, window, cx);
            }));
        center_column = center_column.child(
            div()
                .id("workbench-file-tab-restore-failure")
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .px_3()
                .py_2()
                .bg(panel_background)
                .text_size(theme.text_xs)
                .text_color(theme.error)
                .child(
                    div()
                        .id("workbench-file-tab-restore-failure-message")
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .tooltip(move |window, cx| {
                            Tooltip::new(message_tooltip.clone()).build(window, cx)
                        })
                        .child(crate::locale::text(message)),
                )
                .child(div().flex_shrink_0().child(retry)),
        );
    }

    let active_terminal_renders_own_surface = !show_empty_terminal
        && root.center_panel == CenterPanel::Terminal
        && root
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| {
                let snapshot = controller.snapshot();
                snapshot.active_tab_id.as_ref().is_some_and(|active_id| {
                    snapshot.terminal_tabs.iter().any(|tab| {
                        matches!(tab, WorkspaceSessionTab::Terminal { id, .. } if id == active_id)
                            && root.workspace_renders.contains_key(active_id)
                    })
                })
            });
    let center_content_slot = div()
        .id("workbench-center-content")
        .flex_1()
        .min_h(px(0.))
        .overflow_hidden()
        .child(
            div()
                .id("workbench-center-surface")
                .size_full()
                .overflow_hidden()
                .when(!active_terminal_renders_own_surface, |surface| {
                    surface.bg(workspace_background)
                })
                .child(if show_empty_terminal {
                    empty_terminal_workspace_slot(
                        theme,
                        root.connections_panel.is_some(),
                        cx.listener(RootView::create_local_terminal),
                        cx.listener(|root, _: &ClickEvent, window, cx| {
                            let Some(panel) = root.connections_panel.clone() else {
                                root.report_host_status("Host connection services are unavailable.", cx);
                                return;
                            };
                            if root.prepare_connection_editor_modal(window, cx) {
                                panel.update(cx, |panel, cx| panel.begin_create_host(window, cx));
                            }
                        }),
                    )
                } else {
                    center_content
                }),
        )
        .into_any_element();

    let vertical_center_slot = if compact_panels {
        center_content_slot
    } else {
        let mut center_stack = center_content_slot;
        let mut center_stack_min_height = workbench_layout::CENTER_MIN_HEIGHT;

        if let Some(bottom_tool) = panels.bottom {
            let content = renderers.take_for(bottom_tool);
            let content = { content };
            let bottom_panel = div()
                .id("workbench-tool-panel-bottom-host")
                .on_key_down(cx.listener(move |root, event, window, cx| {
                    root.handle_docked_tool_panel_key_down(
                        ToolRailPanelPlacement::Bottom,
                        bottom_tool,
                        event,
                        window,
                        cx,
                    );
                }))
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .bg(sidebar_background)
                .child(workbench_tool_panel_slot(
                    "workbench-tool-panel-bottom",
                    content,
                ));
            let max_height = layout_plan
                .bottom_panel_max_height
                .max(workbench_layout::BOTTOM_TOOL_MIN_HEIGHT);
            let min_height = vertical_tool_min_height(bottom_tool).min(max_height);
            let preferred_height = root
                .workbench_bottom_restore_height
                .filter(|_| root.workbench_bottom_restore_pending)
                .or_else(|| {
                    root.workbench_bottom_resizable_state
                        .read(cx)
                        .sizes()
                        .get(1)
                        .copied()
                })
                .unwrap_or_else(|| {
                    px(f32::from(
                        root.current_workbench_layout_intent().bottom_panel_height,
                    ))
                })
                .as_f32()
                .clamp(min_height, max_height);
            let bottom_stack = v_resizable("workbench-bottom-tool-split")
                .with_state(&root.workbench_bottom_resizable_state)
                .with_handle_appearance(resize_handle_appearance.clone())
                .on_resize({
                    let root_entity = cx.entity();
                    move |state, _, app| {
                        let height = state.read(app).sizes().get(1).copied();
                        if let Some(height) = height {
                            root_entity.update(app, |root, cx| {
                                root.record_user_bottom_height(bottom_tool, height, cx);
                            });
                        }
                    }
                })
                .child(
                    resizable_panel()
                        .size_range(px(workbench_layout::CENTER_MIN_HEIGHT)..px(4_000.))
                        .child(center_stack),
                )
                .child(
                    resizable_panel()
                        .fixed()
                        .size(px(preferred_height))
                        .size_range(px(min_height)..px(4_000.))
                        .flex_none()
                        .child(bottom_panel),
                );
            center_stack_min_height += min_height;
            center_stack = div()
                .id("workbench-bottom-resizable-stack")
                .size_full()
                .flex_1()
                .min_h(px(workbench_layout::CENTER_MIN_HEIGHT))
                .child(bottom_stack)
                .into_any_element();
        }

        if let Some(top_tool) = panels.top {
            let content = renderers.take_for(top_tool);
            let content = { content };
            let top_panel = div()
                .id("workbench-tool-panel-top-host")
                .on_key_down(cx.listener(move |root, event, window, cx| {
                    root.handle_docked_tool_panel_key_down(
                        ToolRailPanelPlacement::Top,
                        top_tool,
                        event,
                        window,
                        cx,
                    );
                }))
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .bg(sidebar_background)
                .child(workbench_tool_panel_slot(
                    "workbench-tool-panel-top",
                    content,
                ));
            let max_height = layout_plan
                .top_panel_max_height
                .max(workbench_layout::TOP_TOOL_MIN_HEIGHT);
            let min_height = vertical_tool_min_height(top_tool).min(max_height);
            let preferred_height = root
                .workbench_top_restore_height
                .filter(|_| root.workbench_top_restore_pending)
                .or_else(|| {
                    root.workbench_top_resizable_state
                        .read(cx)
                        .sizes()
                        .first()
                        .copied()
                })
                .unwrap_or_else(|| {
                    px(f32::from(
                        root.current_workbench_layout_intent().top_panel_height,
                    ))
                })
                .as_f32()
                .clamp(min_height, max_height);
            let top_stack = v_resizable("workbench-top-tool-split")
                .with_state(&root.workbench_top_resizable_state)
                .with_handle_appearance(resize_handle_appearance.clone())
                .on_resize({
                    let root_entity = cx.entity();
                    move |state, _, app| {
                        let height = state.read(app).sizes().first().copied();
                        if let Some(height) = height {
                            root_entity.update(app, |root, cx| {
                                root.record_user_top_height(top_tool, height, cx);
                            });
                        }
                    }
                })
                .child(
                    resizable_panel()
                        .fixed()
                        .size(px(preferred_height))
                        .size_range(px(min_height)..px(4_000.))
                        .flex_none()
                        .child(top_panel),
                )
                .child(
                    resizable_panel()
                        .size_range(px(center_stack_min_height)..px(4_000.))
                        .child(center_stack),
                );
            center_stack = div()
                .id("workbench-top-resizable-stack")
                .size_full()
                .flex_1()
                .min_h(px(workbench_layout::CENTER_MIN_HEIGHT))
                .child(top_stack)
                .into_any_element();
        }

        center_stack
    };
    center_column = center_column.child(vertical_center_slot);

    let mut tool_rail: Option<AnyElement> = if right_rail_visible {
        let body_height = (viewport.height.as_f32() - WORKBENCH_TITLE_BAR_HEIGHT).max(0.0);
        let rail_gap = density.item_gap / 2.0;
        let (right_main_budget, right_bottom_budget) =
            workbench_layout::right_rail_toolbar_slot_budgets(
                body_height,
                density.tool_rail_padding_y,
                rail_button_height,
                rail_gap,
                zone_entries.right_main.len(),
                zone_entries.right_bottom.len(),
            );
        let right_main_elements = super::toolbar_chrome::render_toolbar_zone_elements(
            root,
            ToolbarZone::RightMain,
            &zone_entries.right_main,
            right_main_budget,
            &toolbar_ctx,
            cx,
        );
        let right_bottom_elements = super::toolbar_chrome::render_toolbar_zone_elements(
            root,
            ToolbarZone::RightBottom,
            &zone_entries.right_bottom,
            right_bottom_budget,
            &toolbar_ctx,
            cx,
        );
        let show_main_drop_cue = right_main_elements.is_empty()
            && active_toolbar_drag.is_some_and(|item| item.allows_zone(ToolbarZone::RightMain));
        let rail_main = super::toolbar_chrome::attach_toolbar_zone_drop_target(
            div()
                .id("workbench-tool-rail-main")
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .gap(px(rail_gap))
                .items_center()
                .overflow_hidden()
                .when(show_main_drop_cue, |slot| {
                    slot.child(
                        div()
                            .w(px(rail_button_height))
                            .h(px(rail_button_height))
                            .rounded(theme.control_radius)
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.subtle_background()),
                    )
                })
                .children(right_main_elements),
            ToolbarZone::RightMain,
            toolbar_locked,
            theme,
            cx,
        );
        let has_both_partitions =
            !zone_entries.right_main.is_empty() && !zone_entries.right_bottom.is_empty();
        let has_bottom_partition = !right_bottom_elements.is_empty();
        let show_bottom_drop_target = has_bottom_partition
            || active_toolbar_drag.is_some_and(|item| item.allows_zone(ToolbarZone::RightBottom));
        let rail = div()
            .id("workbench-tool-rail")
            .debug_selector(|| "workbench-tool-rail".into())
            .w(px(TOOL_RAIL_WIDTH))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .py(px(density.tool_rail_padding_y))
            .border_l_1()
            .border_color(theme.tool_panel_border)
            .overflow_hidden()
            .bg(sidebar_background)
            .text_color(theme.muted)
            .child(rail_main)
            .when(has_both_partitions, |this| {
                this.child(
                    div()
                        .w(px(rail_button_height))
                        .h(px(1.))
                        .flex_none()
                        .bg(theme.tool_panel_border),
                )
            })
            .when(show_bottom_drop_target, |this| {
                this.child(super::toolbar_chrome::attach_toolbar_zone_drop_target(
                    div()
                        .id("workbench-tool-rail-bottom")
                        .w_full()
                        .flex_shrink_0()
                        .when(!has_bottom_partition, |slot| {
                            slot.min_h(px(rail_button_height)).child(
                                div()
                                    .w(px(rail_button_height))
                                    .h(px(rail_button_height))
                                    .rounded(theme.control_radius)
                                    .border_1()
                                    .border_color(theme.border)
                                    .bg(theme.subtle_background()),
                            )
                        })
                        .flex()
                        .flex_col()
                        .gap(px(rail_gap))
                        .items_center()
                        .pt(px(rail_gap))
                        .overflow_hidden()
                        .children(right_bottom_elements),
                    ToolbarZone::RightBottom,
                    toolbar_locked,
                    theme,
                    cx,
                ))
            });
        Some(rail.into_any_element())
    } else {
        None
    };
    let mut dock = div()
        .id("workbench-tool-dock")
        .on_key_down(cx.listener({
            let rendered_tool = panels.attached.unwrap_or(ToolRailToolId::Sftp);
            move |root, event, window, cx| {
                root.handle_docked_tool_panel_key_down(
                    ToolRailPanelPlacement::Attached,
                    rendered_tool,
                    event,
                    window,
                    cx,
                );
            }
        }))
        .w_full()
        .h_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .bg(if compact_panels {
            sidebar_background.opacity(0.)
        } else {
            sidebar_background
        });
    if let Some(tool) = panels.attached {
        let content = renderers.take_for(tool);
        let panel_slot = {
            workbench_tool_panel_slot("workbench-tool-panel-attached", content).into_any_element()
        };
        dock = dock.child(panel_slot);
    }
    let mut dock_element = Some(dock.into_any_element());

    let left_default_width = px(workbench_layout::initial_tool_panel_width(
        viewport.width.as_f32(),
    ) + RESIZABLE_EDGE_GUTTER);
    let initial_left_tool_width = root
        .workbench_left_tool_resizable_state
        .read(cx)
        .sizes()
        .first()
        .copied()
        .unwrap_or(left_default_width);
    let center_area = if let Some(left_panel) = left_tool_panel {
        h_resizable("workbench-left-tool-panel-split")
            .with_state(&root.workbench_left_tool_resizable_state)
            .with_handle_appearance(resize_handle_appearance.clone())
            .child(
                resizable_panel()
                    .fixed()
                    .size(initial_left_tool_width)
                    .size_range(
                        px(LEFT_TOOL_PANEL_MIN_WIDTH + RESIZABLE_EDGE_GUTTER)
                            ..px(layout_plan.left_tool_panel_max_width + RESIZABLE_EDGE_GUTTER),
                    )
                    .flex_none()
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .flex_row()
                            .child(div().flex_1().min_w(px(0.)).h_full().child(left_panel))
                            .child(workbench_horizontal_gutter(
                                RESIZABLE_EDGE_GUTTER,
                                workspace_background,
                            )),
                    ),
            )
            .child(
                resizable_panel()
                    .size_range(px(layout_plan.center_min_width)..px(4_000.0))
                    .child(center_column),
            )
            .into_any_element()
    } else {
        center_column.into_any_element()
    };

    let dock_is_visible =
        !compact_panels && !root.right_dock_collapsed && panels.attached.is_some();
    root.reconcile_workspace_search_visibility(cx);
    let dock_tool = panels.attached.unwrap_or(ToolRailToolId::Sftp);
    let dock_default_width = attached_dock_default_width(viewport.width.as_f32());
    if root
        .tool_rail_state
        .update_attached_default_width(dock_tool, dock_default_width)
    {
        root.prepare_attached_dock_width_restore(Some(dock_tool));
    }
    let initial_dock_width = root
        .tool_rail_state
        .attached_width(dock_tool)
        .unwrap_or(dock_default_width);
    let restore_sidebar_now =
        root.workbench_sidebar_restore_pending && !effective_host_sidebar_collapsed;
    let restore_dock_now = root.workbench_dock_restore_pending && dock_is_visible;
    let restore_top_now =
        root.workbench_top_restore_pending && !compact_panels && panels.top.is_some();
    let restore_bottom_now =
        root.workbench_bottom_restore_pending && !compact_panels && panels.bottom.is_some();
    if restore_sidebar_now || restore_dock_now || restore_top_now || restore_bottom_now {
        let generation = root.workbench_layout_restore_generation;
        let sidebar_width = root.workbench_sidebar_restore_width;
        let dock_width = root.workbench_dock_restore_width;
        let top_tool = panels.top;
        let top_height = root.workbench_top_restore_height.map(|height| {
            let max_height = layout_plan
                .top_panel_max_height
                .max(workbench_layout::TOP_TOOL_MIN_HEIGHT);
            let min_height = top_tool
                .map(vertical_tool_min_height)
                .unwrap_or(workbench_layout::TOP_TOOL_MIN_HEIGHT)
                .min(max_height);
            px(height.as_f32().clamp(min_height, max_height))
        });
        let bottom_tool = panels.bottom;
        let bottom_height = root.workbench_bottom_restore_height.map(|height| {
            let max_height = layout_plan
                .bottom_panel_max_height
                .max(workbench_layout::BOTTOM_TOOL_MIN_HEIGHT);
            let min_height = bottom_tool
                .map(vertical_tool_min_height)
                .unwrap_or(workbench_layout::BOTTOM_TOOL_MIN_HEIGHT)
                .min(max_height);
            px(height.as_f32().clamp(min_height, max_height))
        });
        let root_entity = cx.entity();
        window.on_next_frame(move |window, app| {
            let mut restore_dock_after_sidebar = false;
            let mut restore_bottom_after_top = false;
            root_entity.update(app, |root, cx| {
                if root.workbench_layout_restore_generation != generation {
                    return;
                }
                if restore_sidebar_now
                    && !root.host_sidebar_collapsed
                    && let Some(width) = sidebar_width
                {
                    let restored =
                        root.workbench_sidebar_resizable_state
                            .update(cx, |state, cx| {
                                if state.sizes().len() < 2 {
                                    return false;
                                }
                                state.resize_panel(0, width, window, cx);
                                true
                            });
                    root.workbench_sidebar_restore_pending = !restored;
                }
                if restore_top_now && let Some(height) = top_height {
                    let settings = root.current_tool_rail_settings();
                    if root.tool_rail_state.project(&settings).panels.top == top_tool {
                        let restored =
                            root.workbench_top_resizable_state.update(cx, |state, cx| {
                                if state.sizes().len() < 2 {
                                    return false;
                                }
                                state.resize_panel(0, height, window, cx);
                                true
                            });
                        root.workbench_top_restore_pending = !restored;
                        if restored {
                            cx.notify();
                        }
                    }
                }
                if restore_bottom_now {
                    if restore_top_now {
                        restore_bottom_after_top = bottom_height.is_some();
                    } else if let Some(height) = bottom_height {
                        let settings = root.current_tool_rail_settings();
                        if root.tool_rail_state.project(&settings).panels.bottom == bottom_tool {
                            let restored =
                                root.workbench_bottom_resizable_state
                                    .update(cx, |state, cx| {
                                        if state.sizes().len() < 2 {
                                            return false;
                                        }
                                        state.resize_panel(1, height, window, cx);
                                        true
                                    });
                            root.workbench_bottom_restore_pending = !restored;
                            if restored {
                                cx.notify();
                            }
                        }
                    }
                }
                if restore_dock_now {
                    if root.right_dock_collapsed {
                        root.workbench_dock_restore_pending = dock_width.is_some();
                    } else if restore_sidebar_now {
                        restore_dock_after_sidebar = dock_width.is_some();
                    } else if let Some(width) = dock_width {
                        let restored =
                            root.workbench_dock_resizable_state.update(cx, |state, cx| {
                                if let Some(last_panel_ix) = state.sizes().len().checked_sub(1) {
                                    state.resize_panel(last_panel_ix, width, window, cx);
                                    true
                                } else {
                                    false
                                }
                            });
                        root.workbench_dock_restore_pending = !restored;
                    }
                }
            });

            if restore_bottom_after_top && let Some(height) = bottom_height {
                let root_entity = root_entity.clone();
                window.on_next_frame(move |window, app| {
                    root_entity.update(app, |root, cx| {
                        if root.workbench_layout_restore_generation != generation {
                            return;
                        }
                        let settings = root.current_tool_rail_settings();
                        if root.tool_rail_state.project(&settings).panels.bottom != bottom_tool {
                            return;
                        }
                        let restored =
                            root.workbench_bottom_resizable_state
                                .update(cx, |state, cx| {
                                    if state.sizes().len() < 2 {
                                        return false;
                                    }
                                    state.resize_panel(1, height, window, cx);
                                    true
                                });
                        root.workbench_bottom_restore_pending = !restored;
                        if restored {
                            cx.notify();
                        }
                    });
                });
            }

            if restore_dock_after_sidebar && let Some(width) = dock_width {
                let root_entity = root_entity.clone();
                window.on_next_frame(move |window, app| {
                    root_entity.update(app, |root, cx| {
                        if root.workbench_layout_restore_generation != generation {
                            return;
                        }
                        if root.right_dock_collapsed {
                            root.workbench_dock_restore_pending = true;
                            return;
                        }
                        let restored =
                            root.workbench_dock_resizable_state.update(cx, |state, cx| {
                                if let Some(last_panel_ix) = state.sizes().len().checked_sub(1) {
                                    state.resize_panel(last_panel_ix, width, window, cx);
                                    true
                                } else {
                                    false
                                }
                            });
                        root.workbench_dock_restore_pending = !restored;
                    });
                });
            }
        });
    }
    let center_area_min_width = layout_plan.center_min_width
        + if !compact_panels && panels.left.is_some() {
            LEFT_TOOL_PANEL_MIN_WIDTH + RESIZABLE_EDGE_GUTTER * 2.0
        } else {
            0.0
        };
    let closed_dock_gutter = RESIZABLE_EDGE_GUTTER;
    let center_left_gutter = if effective_host_sidebar_collapsed {
        RESIZABLE_EDGE_GUTTER
    } else {
        0.0
    };
    let main_workspace_min_width = center_area_min_width
        + if dock_is_visible {
            workbench_layout::ATTACHED_DOCK_CONTENT_MIN_WIDTH + RESIZABLE_EDGE_GUTTER * 2.0
        } else {
            RESIZABLE_EDGE_GUTTER + closed_dock_gutter
        };

    let motion_targets = MotionTargets {
        sidebar: !effective_host_sidebar_collapsed,
        dock: dock_is_visible,
        host_drawer: show_compact_host_drawer,
        tool_drawer: show_compact_tool_drawer,
        compact_width: layout_plan.compact_width,
        compact_panels,
    };
    let motion_view = root.workbench_motion.clone();
    let motion = motion_view.update(cx, |motion, cx| {
        motion.update_targets(motion_targets, cx.reduce_motion())
    });

    let main_workspace = if compact_panels {
        div()
            .size_full()
            .flex()
            .flex_row()
            .when(center_left_gutter > 0.0, |row| {
                row.child(workbench_horizontal_gutter(
                    center_left_gutter,
                    workspace_background,
                ))
            })
            .child(div().flex_1().min_w(px(0.)).h_full().child(center_area))
            .when(closed_dock_gutter > 0.0, |row| {
                row.child(workbench_horizontal_gutter(
                    closed_dock_gutter,
                    workspace_background,
                ))
            })
            .into_any_element()
    } else if dock_is_visible {
        let dock_content = dock_element
            .take()
            .unwrap_or_else(|| repeated_tool_panel_renderer(dock_tool));
        h_resizable("workbench-attached-dock-split")
            .with_state(&root.workbench_dock_resizable_state)
            .with_handle_appearance(resize_handle_appearance.clone())
            .on_resize({
                let root_entity = cx.entity();
                move |state, _, app| {
                    let width = state.read(app).sizes().last().copied();
                    if let Some(width) = width {
                        root_entity.update(app, |root, cx| {
                            root.record_user_attached_width(dock_tool, width, cx);
                        });
                    }
                }
            })
            .child(
                resizable_panel()
                    .size_range(
                        px(center_area_min_width + RESIZABLE_EDGE_GUTTER * 2.0)..px(4_000.0),
                    )
                    .child(
                        div()
                            .size_full()
                            .child(center_area),
                    ),
            )
            .child(
                resizable_panel()
                    .fixed()
                    .size(initial_dock_width)
                    .size_range(
                        px(workbench_layout::ATTACHED_DOCK_CONTENT_MIN_WIDTH
                            + RESIZABLE_EDGE_GUTTER)
                            ..px(layout_plan.attached_dock_max_width + RESIZABLE_EDGE_GUTTER),
                    )
                    .flex_none()
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .flex_row()
                            .child(workbench_horizontal_gutter(
                                RESIZABLE_EDGE_GUTTER,
                                workspace_background,
                            ))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .h_full()
                                    .opacity(motion.dock)
                                    .child(dock_content),
                            ),
                    ),
            )
            .into_any_element()
    } else {
        div()
            .size_full()
            .flex()
            .flex_row()
            .when(center_left_gutter > 0.0, |row| {
                row.child(workbench_horizontal_gutter(
                    center_left_gutter,
                    workspace_background,
                ))
            })
            .child(div().flex_1().min_w(px(0.)).h_full().child(center_area))
            .when(closed_dock_gutter > 0.0, |row| {
                row.child(workbench_horizontal_gutter(
                    closed_dock_gutter,
                    workspace_background,
                ))
            })
            .into_any_element()
    };

    let (main_columns, main_columns_min_width) = if effective_host_sidebar_collapsed {
        let min_width = main_workspace_min_width;
        let columns = div()
            .id("workbench-sidebar-collapsed-columns")
            .size_full()
            .flex()
            .child(
                div()
                    .id("workbench-main-workspace-collapsed")
                    .h_full()
                    .flex_1()
                    .min_w(px(main_workspace_min_width))
                    .child(main_workspace),
            )
            .into_any_element();
        (columns, min_width)
    } else {
        let min_width =
            HOST_NAVIGATION_MIN_WIDTH + RESIZABLE_EDGE_GUTTER + main_workspace_min_width;
        let columns = h_resizable("workbench-sidebar-split")
            .with_state(&root.workbench_sidebar_resizable_state)
            .with_handle_appearance(resize_handle_appearance)
            .on_resize({
                let root_entity = cx.entity();
                move |state, _, app| {
                    let width = state.read(app).sizes().first().copied();
                    if let Some(width) = width {
                        root_entity
                            .update(app, |root, cx| root.record_user_sidebar_width(width, cx));
                    }
                }
            })
            .child(
                resizable_panel()
                    .fixed()
                    .size(
                        root.workbench_sidebar_restore_width
                            .unwrap_or(px(HOST_NAVIGATION_WIDTH + RESIZABLE_EDGE_GUTTER)),
                    )
                    .size_range(
                        px(HOST_NAVIGATION_MIN_WIDTH + RESIZABLE_EDGE_GUTTER)
                            ..px(HOST_NAVIGATION_MAX_WIDTH + RESIZABLE_EDGE_GUTTER),
                    )
                    .flex_none()
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .flex_row()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .h_full()
                                    .opacity(motion.sidebar)
                                    .child(left_sidebar),
                            )
                            .child(workbench_horizontal_gutter(
                                RESIZABLE_EDGE_GUTTER,
                                workspace_background,
                            )),
                    ),
            )
            .child(
                resizable_panel()
                    .size_range(px(main_workspace_min_width)..px(4_000.0))
                    .child(main_workspace),
            )
            .into_any_element();
        (columns, min_width)
    };

    let mut workbench_body = div()
        .id("workbench-body")
        .relative()
        .flex_1()
        .min_h(px(WORKBENCH_MIN_HEIGHT))
        .flex()
        .gap_0()
        .px_0()
        .pb_0()
        .overflow_hidden()
        .text_color(theme.foreground)
        .child(
            div()
                .id("workbench-resizable-main")
                .flex_1()
                .min_w(px(main_columns_min_width))
                .min_h(px(WORKBENCH_MIN_HEIGHT))
                .h_full()
                .child(main_columns),
        );

    if show_compact_tool_drawer && let Some(tool_rail) = tool_rail.take() {
        workbench_body = workbench_body.child(tool_rail);
    }

    if !motion_targets.sidebar && motion.sidebar > 0.0 {
        let width = root
            .workbench_sidebar_restore_width
            .unwrap_or(px(HOST_NAVIGATION_WIDTH))
            .as_f32()
            .clamp(0.0, viewport.width.as_f32());
        workbench_body = workbench_body.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(width))
                .bg(sidebar_background)
                .opacity(motion.sidebar),
        );
    }
    if !motion_targets.dock && motion.dock > 0.0 {
        let width = root
            .workbench_dock_restore_width
            .unwrap_or(initial_dock_width)
            .as_f32()
            .clamp(0.0, viewport.width.as_f32());
        workbench_body = workbench_body.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(layout_plan.right_rail_width + WORKBENCH_PANEL_GUTTER))
                .w(px(width))
                .bg(sidebar_background)
                .opacity(motion.dock),
        );
    }
    let host_drawer_width =
        (viewport.width.as_f32() - layout_plan.right_rail_width - WORKBENCH_PANEL_GUTTER - 16.0)
            .clamp(0.0, 360.0);
    if !motion_targets.host_drawer && motion.host_drawer > 0.0 {
        workbench_body = workbench_body.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px(host_drawer_width))
                .bg(panel_background)
                .opacity(motion.host_drawer),
        );
    }
    let tool_drawer_width =
        workbench_drawers::tool_drawer_width(viewport.width.as_f32(), 8.0, 8.0, 440.0);
    if !motion_targets.tool_drawer && motion.tool_drawer > 0.0 {
        workbench_body = workbench_body.child(
            div()
                .absolute()
                .top(px(8.0))
                .bottom(px(8.0))
                .right(px(8.0))
                .w(px(tool_drawer_width))
                .rounded(theme.radius_panel)
                .bg(theme.floating_surface)
                .opacity(motion.tool_drawer),
        );
    }

    if show_compact_host_drawer {
        let drawer_footer = render_sidebar_footer(
            root,
            &zone_entries.left_bottom,
            &zone_entries.left_bottom_right,
            active_toolbar_drag,
            host_drawer_width,
            footer_x,
            footer_y,
            &toolbar_ctx,
            theme,
            cx,
        );
        let drawer_right_inset = if right_rail_visible {
            layout_plan.right_rail_width + WORKBENCH_PANEL_GUTTER
        } else {
            0.0
        };
        workbench_body = workbench_body.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right_0()
                .opacity(motion.host_drawer)
                .child(workbench_drawers::render_compact_host_drawer(
                    compact_host_navigation,
                    drawer_footer,
                    workbench_drawers::HostDrawerLayout {
                        width: host_drawer_width,
                        right_inset: drawer_right_inset,
                    },
                    theme,
                    panel_background,
                    &root.compact_drawer_focus_handle,
                    cx,
                )),
        );
    }

    if show_compact_tool_drawer && let Some(tool) = compact_active_tool {
        let content = if panels.attached == Some(tool) {
            dock_element
                .take()
                .unwrap_or_else(|| repeated_tool_panel_renderer(tool))
        } else {
            workbench_tool_panel_slot(
                "workbench-compact-tool-drawer-content",
                renderers.take_for(tool),
            )
            .into_any_element()
        };
        let content = { content };
        workbench_body = workbench_body.child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right_0()
                .opacity(motion.tool_drawer)
                .child(workbench_drawers::render_compact_tool_drawer(
                    content,
                    tool,
                    workbench_drawers::ToolDrawerLayout {
                        left: 0.0,
                        right: 0.0,
                        width: tool_drawer_width,
                    },
                    theme,
                    theme.tool_panel_floating_surface,
                    &root.compact_drawer_focus_handle,
                    cx,
                )),
        );
    }
    workbench_body = workbench_body.child(motion_view);

    if !right_rail_visible
        && active_toolbar_drag.is_some_and(|item| {
            item.allows_zone(ToolbarZone::RightMain) || item.allows_zone(ToolbarZone::RightBottom)
        })
    {
        let rail_gap = density.item_gap / 2.0;
        let show_main_overlay =
            active_toolbar_drag.is_some_and(|item| item.allows_zone(ToolbarZone::RightMain));
        let show_bottom_overlay =
            active_toolbar_drag.is_some_and(|item| item.allows_zone(ToolbarZone::RightBottom));
        let empty_rail_overlay = div()
            .id("workbench-tool-rail-empty-drop-overlay")
            .debug_selector(|| "workbench-tool-rail-empty-drop-overlay".into())
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(TOOL_RAIL_WIDTH))
            .flex()
            .flex_col()
            .items_center()
            .py(px(density.tool_rail_padding_y))
            .border_l_1()
            .border_color(theme.tool_panel_border)
            .bg(sidebar_background)
            .when(show_main_overlay, |overlay| {
                overlay.child(super::toolbar_chrome::attach_toolbar_zone_drop_target(
                    div()
                        .id("workbench-tool-rail-empty-drop-main")
                        .w_full()
                        .flex_1()
                        .min_h(px(rail_button_height))
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(
                            div()
                                .w(px(rail_button_height))
                                .h(px(rail_button_height))
                                .rounded(theme.control_radius)
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.subtle_background()),
                        ),
                    ToolbarZone::RightMain,
                    toolbar_locked,
                    theme,
                    cx,
                ))
            })
            .when(show_bottom_overlay, |overlay| {
                overlay.child(super::toolbar_chrome::attach_toolbar_zone_drop_target(
                    div()
                        .id("workbench-tool-rail-empty-drop-bottom")
                        .w_full()
                        .flex_shrink_0()
                        .min_h(px(rail_button_height))
                        .pt(px(rail_gap))
                        .flex()
                        .flex_col()
                        .items_center()
                        .child(
                            div()
                                .w(px(rail_button_height))
                                .h(px(rail_button_height))
                                .rounded(theme.control_radius)
                                .border_1()
                                .border_color(theme.border)
                                .bg(theme.subtle_background()),
                        ),
                    ToolbarZone::RightBottom,
                    toolbar_locked,
                    theme,
                    cx,
                ))
            });
        workbench_body = workbench_body.child(empty_rail_overlay);
    }

    if let Some(tool) = super::tool_panels::expanded_center_tool_panel(panels, compact_panels) {
        let content = renderers.take_for(tool);
        let content = { content };
        let close_label = crate::locale::text("Close tool panel");
        let drag_tooltip =
            crate::locale::text("Drag the floating panel; use arrow keys to adjust its position");
        let viewport_width = viewport.width.as_f32();
        let body_height = (viewport.height.as_f32() - WORKBENCH_TITLE_BAR_HEIGHT).max(0.0);
        let floating_geometry =
            workbench_layout::floating_panel_geometry(viewport_width, body_height);
        let floating_position = root
            .tool_rail_state
            .floating_position(tool)
            .map(|position| {
                workbench_layout::clamp_floating_panel_position(
                    position,
                    viewport_width,
                    body_height,
                    floating_geometry,
                )
            })
            .unwrap_or_else(|| {
                workbench_layout::initial_floating_panel_position(
                    viewport_width,
                    body_height,
                    floating_geometry,
                )
            });
        root.tool_rail_state
            .set_floating_position(tool, floating_position);
        workbench_body = workbench_body.child(
            div()
                .id("workbench-tool-panel-center-floating")
                .debug_selector(|| "workbench-tool-panel-center-floating".into())
                .absolute()
                .left(px(floating_position.x as f32))
                .top(px(floating_position.y as f32))
                .w(px(floating_geometry.width))
                .h(px(floating_geometry.height))
                .flex()
                .flex_col()
                .overflow_hidden()
                .rounded(theme.radius_panel)
                .shadow_lg()
                .border_1()
                .border_color(theme.tool_panel_border)
                .bg(theme.floating_surface)
                .on_key_down(cx.listener(move |root, event, window, cx| {
                    root.handle_center_tool_panel_key_down(tool, event, window, cx);
                }))
                .child(
                    crate::ui_surface::panel_header(theme)
                        .id("workbench-tool-panel-center-header")
                        .w_full()
                        .min_h(theme.metrics.toolbar_height)
                        .justify_between()
                        .border_color(theme.tool_panel_border)
                        .child(
                            div()
                                .id("workbench-tool-panel-center-drag-handle")
                                .debug_selector(|| "workbench-tool-panel-center-drag-handle".into())
                                .flex_1()
                                .min_w(px(0.))
                                .h(theme.metrics.control_height)
                                .flex()
                                .items_center()
                                .gap(theme.metrics.gap)
                                .rounded(theme.control_radius)
                                .border_1()
                                .border_color(theme.border.alpha(0.))
                                .cursor(if root.tool_rail_state.floating_drag_is_active() {
                                    gpui_kit::CursorStyle::ClosedHand
                                } else {
                                    gpui_kit::CursorStyle::OpenHand
                                })
                                .role(gpui_kit::Role::Button)
                                .tab_index(0)
                                .tab_stop(true)
                                .aria_label(crate::locale::text("Drag floating tool panel"))
                                .aria_keyshortcuts("ArrowLeft ArrowRight ArrowUp ArrowDown")
                                .tooltip(move |window, cx| {
                                    Tooltip::new(drag_tooltip.clone()).build(window, cx)
                                })
                                .focus_visible(|style| style.border_color(theme.accent))
                                .on_key_down(cx.listener(
                                    move |root, event: &KeyDownEvent, window, cx| {
                                        root.handle_floating_tool_panel_key_down(
                                            tool,
                                            FloatingPanelKeyLayout {
                                                rendered_position: floating_position,
                                                viewport_width,
                                                body_height,
                                                geometry: floating_geometry,
                                            },
                                            event,
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |root, event: &MouseDownEvent, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        root.tool_rail_state.begin_floating_drag(
                                            tool,
                                            event.position.x.as_f32(),
                                            event.position.y.as_f32() - WORKBENCH_TITLE_BAR_HEIGHT,
                                            floating_position,
                                        );
                                        cx.notify();
                                    }),
                                )
                                .child(
                                    Icon::new(IconName::GripVertical)
                                        .rotate(gpui_kit::radians(std::f32::consts::FRAC_PI_2))
                                        .size(theme.metrics.icon_size),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(
                                            root.tool_instances
                                                .presentation(tool)
                                                .map(|presentation| presentation.label())
                                                .unwrap_or_else(|| tool_rail_label(tool)),
                                        ),
                                ),
                        )
                        .child(
                            Button::new("workbench-close-center-tool-panel")
                                .compact()
                                .ghost()
                                .w(theme.metrics.control_height)
                                .h(theme.metrics.control_height)
                                .flex_shrink_0()
                                .icon(IconName::X)
                                .accessibility_label(close_label.clone())
                                .tooltip(close_label)
                                .tab_stop(true)
                                .on_click(cx.listener(move |root, _: &ClickEvent, window, cx| {
                                    root.dismiss_center_tool_panel(tool, window, cx);
                                })),
                        ),
                )
                .child(workbench_tool_panel_slot(
                    "workbench-tool-panel-center",
                    content,
                )),
        );
    }

    if root.tool_rail_state.floating_drag_is_active() {
        let root_entity = cx.entity();
        let viewport_width = viewport.width.as_f32();
        let body_height = (viewport.height.as_f32() - WORKBENCH_TITLE_BAR_HEIGHT).max(0.0);
        let floating_geometry =
            workbench_layout::floating_panel_geometry(viewport_width, body_height);
        workbench_body = workbench_body.child(
            canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    let root_entity_for_move = root_entity.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, app| {
                        if !phase.bubble() || !event.dragging() {
                            return;
                        }
                        let x = event.position.x.as_f32();
                        let y = event.position.y.as_f32() - WORKBENCH_TITLE_BAR_HEIGHT;
                        root_entity_for_move.update(app, |root, cx| {
                            if root.tool_rail_state.update_floating_drag(
                                x,
                                y,
                                viewport_width,
                                body_height,
                                floating_geometry,
                            ) {
                                cx.notify();
                            }
                        });
                    });
                    let root_entity_for_key = root_entity.clone();
                    window.on_key_event(move |event: &KeyDownEvent, phase, window, app| {
                        if !phase.capture() || !event.keystroke.key.eq_ignore_ascii_case("escape") {
                            return;
                        }
                        root_entity_for_key.update(app, |root, cx| {
                            if root.tool_rail_state.cancel_floating_drag() {
                                window.prevent_default();
                                cx.stop_propagation();
                                cx.notify();
                            }
                        });
                    });
                    let root_entity_for_up = root_entity.clone();
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, app| {
                        if phase.bubble() && event.button == MouseButton::Left {
                            root_entity_for_up.update(app, |root, cx| {
                                if root.tool_rail_state.finish_floating_drag() {
                                    cx.notify();
                                }
                            });
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        );
    }

    let feedback_max_width =
        (viewport.width.as_f32() - layout_plan.right_rail_width - 32.0).max(0.0);
    if let Some(feedback) = render_workbench_feedback(
        root,
        theme,
        panel_background,
        FeedbackPlacement {
            max_width: feedback_max_width,
            bottom: 12.,
            right_rail_width: layout_plan.right_rail_width,
        },
        !forward_form_status_on_top,
        true,
        cx,
    ) {
        workbench_body = workbench_body.child(feedback);
    }
    if let Some(tool_rail) = tool_rail {
        workbench_body = workbench_body.child(tool_rail);
    }

    let mut workbench = div()
        .id("dustterm-workbench")
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .font_family(ui_font_family)
        .text_size(theme.text_body)
        .text_color(theme.foreground)
        .child(title_bar)
        .children(top_banners)
        .child(workbench_body);
    if root.connection_prompt_modal_open
        || (root.connections_modal_is_active() && root.root_confirmation_owner.is_none())
    {
        if let Some(connections_panel) = root.connections_panel.clone() {
            let focus_handle = root.connections_modal_focus_handle.clone();
            let editor_open = connections_panel.read(cx).editor_open();
            if root.connection_prompt_modal_open && !editor_open {
                let overlay = connections_panel.update(cx, |panel, cx| {
                    panel.render_root_confirmation_overlay(window, cx)
                });
                if let Some(overlay) = overlay {
                    workbench = workbench.child(
                        div()
                            .id("workbench-connections-confirmation-overlay")
                            .debug_selector(|| {
                                "workbench-connections-confirmation-overlay".to_owned()
                            })
                            .absolute()
                            .inset_0()
                            .occlude()
                            .child(
                                div()
                                    .id("workbench-connections-confirmation-trap")
                                    .size_full()
                                    .focus_trap("workbench-connections-focus-trap", &focus_handle)
                                    .child(overlay),
                            ),
                    );
                }
            } else {
                let editor_size = crate::features::connections::host_editor_size(window);
                let nested_editor_open = connections_panel.read(cx).nested_editor_open();
                let surface = div()
                    .id("workbench-connections-modal-surface")
                    .w(editor_size.width)
                    .h(editor_size.height)
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .occlude()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(theme.radius_dialog)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.panel)
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(connections_panel);
                let surface = if nested_editor_open {
                    surface.into_any_element()
                } else {
                    surface
                        .focus_trap("workbench-connections-focus-trap", &focus_handle)
                        .into_any_element()
                };
                workbench = workbench.child(
                    div()
                        .id("workbench-connections-modal-overlay")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .p_4()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(theme.dialog_scrim)
                        .on_click(cx.listener(|root, _: &ClickEvent, window, cx| {
                            root.request_close_connection_editor(window, cx);
                        }))
                        .child(surface),
                );
            }
        }
    } else if root.root_confirmation_owner.is_none()
        && snippet_editor_open
        && let Some(snippet_editor) = super::snippet_editor::render_overlay(root, theme, window, cx)
    {
        workbench = workbench.child(snippet_editor);
    }
    if root.root_confirmation_owner.is_some() && !root.connection_prompt_modal_open {
        let rail_dialog = matches!(
            root.root_confirmation_owner,
            Some(RootConfirmationOwner::Operations | RootConfirmationOwner::FileDelete)
        );
        let confirmation_width = match root.root_confirmation_owner {
            Some(RootConfirmationOwner::Operations) => root
                .root_confirmation_operations_view
                .as_ref()
                .map_or(680., |view| view.read(cx).root_confirmation_max_width()),
            Some(RootConfirmationOwner::FileDelete) => root
                .root_confirmation_file_pane
                .as_ref()
                .map_or(576., |pane| pane.read(cx).global_dialog_max_width()),
            _ => 680.,
        };
        let confirmation_padding = if rail_dialog { 16. } else { 20. };
        let confirmation_height = if rail_dialog {
            let max_height = match root.root_confirmation_owner {
                Some(RootConfirmationOwner::FileDelete) => root
                    .root_confirmation_file_pane
                    .as_ref()
                    .map_or(704., |pane| pane.read(cx).global_dialog_max_height()),
                _ => 704.,
            };
            (viewport.height.as_f32() - 48.0).clamp(0.0, max_height)
        } else {
            (viewport.height.as_f32() - 40.0).clamp(0.0, 720.0)
        };
        let confirmation = match root.root_confirmation_owner {
            Some(RootConfirmationOwner::Operations) => root
                .root_confirmation_operations_view
                .clone()
                .and_then(|operations| {
                    operations.update(cx, |view, cx| {
                        view.render_root_confirmation(
                            theme,
                            (viewport.width.as_f32() - confirmation_padding * 2.)
                                .min(confirmation_width),
                            (confirmation_height - 2.0).max(0.0),
                            cx,
                        )
                    })
                }),
            Some(RootConfirmationOwner::FileDelete) => root
                .root_confirmation_file_pane
                .clone()
                .and_then(|pane| pane.update(cx, |pane, cx| pane.render_global_dialog(window, cx))),
            Some(RootConfirmationOwner::Editor) => {
                root.root_confirmation_editor.clone().and_then(|editor| {
                    editor.update(cx, |editor, cx| editor.render_root_confirmation(theme, cx))
                })
            }
            None => None,
        };
        if let Some(confirmation) = confirmation {
            let focus_handle = root.connections_modal_focus_handle.clone();
            let form_width =
                (viewport.width.as_f32() - confirmation_padding * 2.).min(confirmation_width);
            let modal_feedback = if forward_form_status_on_top {
                render_workbench_feedback(
                    root,
                    theme,
                    panel_background,
                    FeedbackPlacement {
                        max_width: (form_width - 32.).clamp(0., 360.),
                        bottom: forward_form_status_bottom(form_width),
                        right_rail_width: 0.0,
                    },
                    true,
                    false,
                    cx,
                )
            } else {
                None
            };
            workbench = workbench.child(
                div()
                    .id("workbench-root-confirmation-overlay")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .p(px(confirmation_padding))
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme.dialog_scrim)
                    .on_click(cx.listener(|root, _: &ClickEvent, _, cx| {
                        root.cancel_root_confirmation(cx);
                    }))
                    .child(
                        div()
                            .id("workbench-root-confirmation-surface")
                            .relative()
                            .w_full()
                            .max_w(px(confirmation_width))
                            .max_h(px(confirmation_height))
                            .min_w(px(0.))
                            .min_h(px(0.))
                            .occlude()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .rounded(theme.radius_dialog)
                            .border_1()
                            .border_color(theme.border)
                            .bg(if rail_dialog {
                                theme.floating_surface
                            } else {
                                panel_background
                            })
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(
                                div()
                                    .id("workbench-root-confirmation-content")
                                    .w_full()
                                    .flex_1()
                                    .min_h(px(0.))
                                    .overflow_y_scroll()
                                    .child(confirmation),
                            )
                            .children(modal_feedback)
                            .focus_trap("workbench-root-confirmation-focus-trap", &focus_handle)
                            .map(|surface| {
                                if rail_dialog {
                                    (surface).into_any_element()
                                } else {
                                    surface.into_any_element()
                                }
                            }),
                    )
                    .map(|overlay| {
                        if rail_dialog {
                            (overlay).into_any_element()
                        } else {
                            overlay.into_any_element()
                        }
                    }),
            );
        }
    }
    workbench
}

fn forward_form_status_on_top(
    operations_confirmation: bool,
    forward_form_open: bool,
    higher_priority_modal: bool,
) -> bool {
    operations_confirmation && forward_form_open && !higher_priority_modal
}

fn forward_form_status_bottom(form_width: f32) -> f32 {
    const BUTTON_HEIGHT: f32 = 36.;
    const FOOTER_PADDING: f32 = 16.;
    const FOOTER_ROW_GAP: f32 = 8.;
    const STATUS_GAP: f32 = 12.;
    const TWO_ROW_FOOTER_WIDTH: f32 = 420.;
    let extra_row = if form_width < TWO_ROW_FOOTER_WIDTH {
        BUTTON_HEIGHT + FOOTER_ROW_GAP
    } else {
        0.
    };
    2. * FOOTER_PADDING + BUTTON_HEIGHT + extra_row + STATUS_GAP
}

struct WorkbenchViewportProjection {
    plan: workbench_layout::WorkbenchLayoutPlan,
    failed_file_tab: Option<(TabId, gpui_kit::SharedString)>,
    workspace_notice: Option<gpui_kit::SharedString>,
    recovery_max_height: f32,
}

fn project_workbench_viewport(
    root: &RootView,
    panels: ToolRailPanelSlots,
    window: &Window,
    cx: &Context<RootView>,
) -> WorkbenchViewportProjection {
    let failed_file_tab = root.workspace_controller.as_ref().and_then(|controller| {
        let snapshot = controller.snapshot();
        let tab_id = snapshot.active_tab_id.as_ref()?;
        let tab = snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)?;
        let expected_panel = match tab {
            WorkspaceSessionTab::FileWorkspace { .. }
            | WorkspaceSessionTab::WorkspaceFile { .. } => CenterPanel::Editor,
            WorkspaceSessionTab::SftpTransfer { .. } => {
                if root.files_workspace_selection
                    != super::workspace_files::FilesWorkspaceSelection::TransferTab(tab_id.clone())
                {
                    return None;
                }
                CenterPanel::Files
            }
            WorkspaceSessionTab::Terminal { .. }
            | WorkspaceSessionTab::Extension { .. }
            | WorkspaceSessionTab::Unsupported { .. } => {
                return None;
            }
        };
        if root.center_panel != expected_panel {
            return None;
        }
        match root.workspace_files.restore_state(tab_id)? {
            WorkspaceFileRestoreState::Failed { message, .. } => {
                Some((tab_id.clone(), message.clone()))
            }
            WorkspaceFileRestoreState::Pending | WorkspaceFileRestoreState::Ready => None,
        }
    });

    let viewport = window.viewport_size();
    let host_sidebar_preferred_width = {
        let state = root.workbench_sidebar_resizable_state.read(cx);
        root.workbench_sidebar_restore_width
            .filter(|_| root.workbench_sidebar_restore_pending)
            .or_else(|| state.sizes().first().copied())
            .unwrap_or(px(HOST_NAVIGATION_WIDTH + RESIZABLE_EDGE_GUTTER))
            .as_f32()
    };
    let attached_dock_preferred_width = panels
        .attached
        .map(|tool| {
            root.tool_rail_state
                .attached_width(tool)
                .unwrap_or_else(|| root.current_attached_default_width(tool))
                .as_f32()
        })
        .unwrap_or(workbench_layout::ATTACHED_DOCK_CONTENT_MIN_WIDTH + RESIZABLE_EDGE_GUTTER);
    let left_tool_panel_preferred_width = root
        .workbench_left_tool_resizable_state
        .read(cx)
        .sizes()
        .first()
        .copied()
        .unwrap_or_else(|| {
            px(
                workbench_layout::initial_tool_panel_width(viewport.width.as_f32())
                    + RESIZABLE_EDGE_GUTTER,
            )
        })
        .as_f32();
    let workspace_notice = super::workspace_session_notice(
        root.workspace_session_state.as_ref(),
        root.workspace_session_error.as_deref(),
    );
    let workspace_notice_height = if workspace_notice.is_some() {
        40.0
    } else {
        0.0
    };
    let file_restore_notice_height = if failed_file_tab.is_some() { 40.0 } else { 0.0 };
    let recovery_max_height = (viewport.height.as_f32()
        - 36.0
        - 8.0
        - workbench_layout::CENTER_MIN_HEIGHT
        - workspace_notice_height
        - file_restore_notice_height)
        .max(0.0)
        .min(viewport.height.as_f32() * 0.25)
        .max(super::RECOVERY_BANNER_HEADER_HEIGHT);
    let recovery_height =
        super::recovery_banner_height(&root.configuration_recovery).min(recovery_max_height);
    let reserved_vertical_height =
        recovery_height + workspace_notice_height + file_restore_notice_height;
    let right_rail_visible = !root.project_toolbar_zone_entries(cx).right_rail_is_empty();
    let layout_plan =
        workbench_layout::resolve_workbench_layout(&workbench_layout::WorkbenchLayoutInput {
            viewport_width: viewport.width.as_f32(),
            viewport_height: viewport.height.as_f32(),
            host_sidebar_collapsed: root.host_sidebar_collapsed,
            right_dock_collapsed: root.right_dock_collapsed,
            host_sidebar_preferred_width,
            attached_dock_preferred_width,
            left_tool_panel_preferred_width,
            left_tool_open: panels.left.is_some(),
            attached_tool_open: panels.attached.is_some(),
            top_tool_open: panels.top.is_some(),
            bottom_tool_open: panels.bottom.is_some(),
            right_rail_visible,
            focused_tools_height: 0.0,
            focused_tools_expanded_height: 0.0,
            status_bar_height: 0.0,
            reserved_vertical_height,
            open_tool_order: &root.tool_rail_state.open_order,
        });
    WorkbenchViewportProjection {
        plan: layout_plan,
        failed_file_tab,
        workspace_notice,
        recovery_max_height,
    }
}

const SETTINGS_SAVED: &str = "Settings saved";
const STATUS_TOAST_TIME: Duration = Duration::from_secs(4);
const SETTINGS_SAVED_TIME: Duration = Duration::from_secs(2);

impl RootView {
    /// One bubble for any number of changes: another save only starts its time again.
    pub(super) fn show_settings_saved(&mut self, cx: &mut Context<Self>) {
        let other_message = self
            .status
            .as_ref()
            .is_some_and(|status| !crate::locale::is_text(status, &[SETTINGS_SAVED]));
        if other_message || !self.preferences_tab_is_selected() {
            return;
        }
        self.status = Some(crate::locale::text(SETTINGS_SAVED));
        self.status_toast_observed = None;
        cx.notify();
    }
}

fn track_workbench_status_toast(root: &mut RootView, obscured: bool, cx: &mut Context<RootView>) {
    if obscured {
        if root.status_toast_observed.is_some() {
            root.status_toast_revision = root.status_toast_revision.wrapping_add(1).max(1);
            root.status_toast_observed = None;
        }
        return;
    }

    let observed = root.status.as_ref().map(ToString::to_string);
    if root.status_toast_observed == observed {
        return;
    }

    root.status_toast_revision = root.status_toast_revision.wrapping_add(1).max(1);
    root.status_toast_observed = observed.clone();
    let Some(message) = observed else {
        return;
    };
    tracing::info!(shown = %message, "Message shown to the user");
    let revision = root.status_toast_revision;
    let time = if crate::locale::is_text(&message, &[SETTINGS_SAVED]) {
        SETTINGS_SAVED_TIME
    } else {
        STATUS_TOAST_TIME
    };
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(time).await;
        let _ = this.update(cx, |root, cx| {
            let same_message = root
                .status
                .as_ref()
                .is_some_and(|status| *status == message);
            if root.status_toast_revision != revision || !same_message {
                return;
            }
            root.status = None;
            root.status_toast_observed = None;
            root.status_toast_revision = root.status_toast_revision.wrapping_add(1).max(1);
            cx.notify();
        });
    })
    .detach();
}

struct FeedbackPlacement {
    max_width: f32,
    bottom: f32,
    right_rail_width: f32,
}

fn render_workbench_feedback(
    root: &RootView,
    theme: ThemeTokens,
    panel_background: gpui_kit::Hsla,
    placement: FeedbackPlacement,
    show_status: bool,
    show_layout: bool,
    cx: &mut Context<RootView>,
) -> Option<AnyElement> {
    let FeedbackPlacement {
        max_width,
        bottom,
        right_rail_width,
    } = placement;
    let status = show_status.then(|| root.status.clone()).flatten();
    let layout_error = show_layout
        .then(|| root.workbench_layout_save_error.clone())
        .flatten();
    let has_pending_layout = show_layout && root.workbench_layout_intent.is_some();
    let has_layout_feedback = has_pending_layout || layout_error.is_some();
    if status.is_none() && !has_layout_feedback {
        return None;
    }

    let layout_in_flight = has_pending_layout
        && root
            .preferences_panel
            .read(cx)
            .is_workbench_layout_save_in_flight();
    let notice = status.as_ref().map(|status| NoticeKind::of(status));
    let mut feedback = div()
        .id(if show_layout {
            "workbench-feedback-toast"
        } else {
            "workbench-modal-status-toast"
        })
        .when(status.is_some(), |feedback| {
            feedback.debug_selector(|| "rr-workbench-feedback-toast".to_owned())
        })
        .absolute()
        .bottom(px(bottom))
        .right(px(if show_layout {
            right_rail_width + 16.0
        } else {
            16.
        }))
        .max_w(px(max_width))
        .min_w(px(max_width.min(220.)))
        .flex()
        .flex_col()
        .gap(theme.metrics.gap)
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap)
        .rounded(theme.radius)
        .border_1()
        .border_color(notice.map_or(theme.border, |kind| kind.color(theme).opacity(0.65)))
        .bg(panel_background);

    if let Some(error) = layout_error {
        feedback = feedback.child(
            div()
                .id("workbench-layout-error-message")
                .text_size(theme.text_xs)
                .text_color(theme.error)
                .child(crate::locale::text(error)),
        );
    }

    if has_layout_feedback {
        let saving_label = if layout_in_flight {
            crate::locale::text("Saving layout")
        } else {
            crate::locale::text("Layout unsaved")
        };
        feedback = feedback.child(
            div()
                .id("workbench-layout-pending-controls")
                .w_full()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(theme.metrics.gap)
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child(saving_label)
                .child(
                    Button::new("workbench-layout-open-settings")
                        .ghost()
                        .compact()
                        .with_size(theme.metrics.control_height)
                        .icon(IconName::Settings)
                        .label(crate::locale::text("Settings"))
                        .disabled(layout_in_flight)
                        .on_click(cx.listener(RootView::open_preferences)),
                )
                .child(
                    Button::new("workbench-layout-confirm-readback")
                        .ghost()
                        .compact()
                        .with_size(theme.metrics.control_height)
                        .icon(IconName::Search)
                        .label(crate::locale::text("Verify"))
                        .disabled(layout_in_flight)
                        .on_click(cx.listener(|root, _, _, cx| {
                            root.confirm_workbench_layout_readback(cx);
                        })),
                )
                .child(
                    Button::new("workbench-layout-retry")
                        .ghost()
                        .compact()
                        .with_size(theme.metrics.control_height)
                        .icon(IconName::RefreshCw)
                        .label(crate::locale::text("Retry"))
                        .disabled(layout_in_flight)
                        .on_click(cx.listener(|root, _, _, cx| {
                            let layout = root.current_workbench_layout_intent();
                            root.request_workbench_layout_intent(layout, cx);
                        })),
                ),
        );
    }

    if let Some(status) = status {
        let dismiss_label = crate::locale::text("Dismiss notification");
        let status_row = div()
            .id("workbench-status-toast-message-row")
            .w_full()
            .flex()
            .items_center()
            .gap_2()
            .text_size(theme.text_xs)
            .text_color(theme.foreground)
            .when_some(notice, |row, kind| {
                row.child(div().flex_none().text_color(kind.color(theme)).map(|slot| {
                    if kind == NoticeKind::Progress && !cx.reduce_motion() {
                        slot.child(Spinner::new().small().color(kind.color(theme)))
                    } else {
                        slot.child(Icon::new(kind.icon()).size(px(16.)))
                    }
                }))
            })
            .child(div().flex_1().min_w(px(0.)).child(crate::locale::text(status)));
        feedback = feedback.child(status_row.when(show_layout, |status_row| {
            status_row.child(
                Button::new("workbench-dismiss-status-toast")
                    .compact()
                    .ghost()
                    .with_size(px(24.))
                    .icon(IconName::X)
                    .accessibility_label(dismiss_label.clone())
                    .tooltip(dismiss_label)
                    .on_click(cx.listener(|root, _, _, cx| {
                        root.status = None;
                        root.status_toast_observed = None;
                        root.status_toast_revision =
                            root.status_toast_revision.wrapping_add(1).max(1);
                        cx.notify();
                    })),
            )
        }));
    }

    Some(feedback.into_any_element())
}

fn vertical_tool_min_height(tool: ToolRailToolId) -> f32 {
    if tool == ToolRailToolId::Sftp {
        FILES_BOTTOM_TOOL_MIN_HEIGHT
    } else {
        workbench_layout::BOTTOM_TOOL_MIN_HEIGHT
    }
}

fn workbench_tool_panel_slot(id: &'static str, content: AnyElement) -> impl IntoElement {
    div()
        .id(id)
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(content)
}

pub(super) fn tool_rail_button_id(tool: ToolRailToolId) -> gpui_kit::SharedString {
    match tool {
        ToolRailToolId::Context => "workbench-tool-context",
        ToolRailToolId::Sftp => "workbench-tool-sftp",
        ToolRailToolId::Containers => "workbench-tool-containers",
        ToolRailToolId::Snippets => "workbench-tool-snippets",
        ToolRailToolId::Tmux => "workbench-tool-tmux",
        ToolRailToolId::Ports => "workbench-tool-ports",
        ToolRailToolId::System => "workbench-tool-system",
        ToolRailToolId::Logs => "workbench-tool-logs",
    }
    .into()
}

#[allow(clippy::too_many_arguments)]
fn render_sidebar_footer(
    root: &RootView,
    left_items: &[ToolbarItemId],
    right_items: &[ToolbarItemId],
    active_toolbar_drag: Option<ToolbarItemId>,
    sidebar_width: f32,
    footer_x: f32,
    footer_y: f32,
    toolbar_ctx: &super::toolbar_chrome::ToolbarRenderContext,
    theme: ThemeTokens,
    cx: &mut Context<RootView>,
) -> Option<AnyElement> {
    let drag_allows_footer = active_toolbar_drag.is_some_and(|item| {
        item.allows_zone(ToolbarZone::LeftBottom) || item.allows_zone(ToolbarZone::LeftBottomRight)
    });
    if left_items.is_empty() && right_items.is_empty() && !drag_allows_footer {
        return None;
    }
    let (left_budget, right_budget) = workbench_layout::left_bottom_toolbar_slot_budgets(
        sidebar_width,
        footer_x,
        theme.metrics.control_height.as_f32(),
        SIDEBAR_FOOTER_ITEM_GAP,
        left_items.len(),
        right_items.len(),
    );
    let left_elements = super::toolbar_chrome::render_toolbar_zone_elements(
        root,
        ToolbarZone::LeftBottom,
        left_items,
        left_budget,
        toolbar_ctx,
        cx,
    );
    let right_elements = super::toolbar_chrome::render_toolbar_zone_elements(
        root,
        ToolbarZone::LeftBottomRight,
        right_items,
        right_budget,
        toolbar_ctx,
        cx,
    );
    if left_elements.is_empty() && right_elements.is_empty() && !drag_allows_footer {
        return None;
    }

    let left_empty = left_elements.is_empty();
    let right_empty = right_elements.is_empty();
    let show_left_drop_cue = left_empty
        && active_toolbar_drag.is_some_and(|item| item.allows_zone(ToolbarZone::LeftBottom));
    let show_right_drop_cue = right_empty
        && active_toolbar_drag.is_some_and(|item| item.allows_zone(ToolbarZone::LeftBottomRight));
    let left_group = super::toolbar_chrome::attach_toolbar_zone_drop_target(
        div()
            .id("workbench-sidebar-footer-left")
            .debug_selector(|| "workbench-sidebar-footer-left".into())
            .min_h(theme.metrics.control_height)
            .flex()
            .items_center()
            .gap(px(SIDEBAR_FOOTER_ITEM_GAP))
            .when(left_empty, |slot| slot.flex_1().min_w(px(0.)))
            .when(!left_empty, |slot| slot.flex_shrink_0())
            .when(show_left_drop_cue, |slot| {
                slot.child(
                    div()
                        .w(theme.metrics.control_height)
                        .h(theme.metrics.control_height)
                        .rounded(theme.control_radius)
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.subtle_background()),
                )
            })
            .children(left_elements),
        ToolbarZone::LeftBottom,
        toolbar_ctx.toolbar_locked,
        theme,
        cx,
    );
    let right_group = super::toolbar_chrome::attach_toolbar_zone_drop_target(
        div()
            .id("workbench-sidebar-footer-right")
            .debug_selector(|| "workbench-sidebar-footer-right".into())
            .min_h(theme.metrics.control_height)
            .flex()
            .items_center()
            .justify_end()
            .gap(px(SIDEBAR_FOOTER_ITEM_GAP))
            .when(right_empty, |slot| slot.flex_1().min_w(px(0.)))
            .when(!right_empty, |slot| slot.flex_shrink_0())
            .when(show_right_drop_cue, |slot| {
                slot.child(
                    div()
                        .w(theme.metrics.control_height)
                        .h(theme.metrics.control_height)
                        .rounded(theme.control_radius)
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.subtle_background()),
                )
            })
            .children(right_elements),
        ToolbarZone::LeftBottomRight,
        toolbar_ctx.toolbar_locked,
        theme,
        cx,
    );

    Some(
        div()
            .id("workbench-sidebar-footer")
            .debug_selector(|| "workbench-sidebar-footer".into())
            .w_full()
            .relative()
            .flex_shrink_0()
            .px(px(footer_x))
            .py(px(footer_y))
            .flex()
            .items_center()
            .justify_between()
            .when(!left_empty && !right_empty, |row| {
                row.gap(px(SIDEBAR_FOOTER_ITEM_GAP))
            })
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(px(footer_x + 8.))
                    .right(px(footer_x + 8.))
                    .h(px(1.))
                    .bg(theme.border),
            )
            .child(left_group)
            .child(right_group)
            .into_any_element(),
    )
}

pub(super) fn tool_rail_label(tool: ToolRailToolId) -> gpui_kit::SharedString {
    crate::panels::tools::builtin_presentation(tool)
        .map(|presentation| presentation.label())
        .unwrap_or_else(|| tool.as_str().to_owned().into())
}

fn repeated_tool_panel_renderer(tool: ToolRailToolId) -> AnyElement {
    div()
        .id("workbench-tool-panel-duplicate-renderer")
        .w_full()
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .text_size(px(12.))
        .child(crate::locale::text(format!(
            "The {} panel cannot be mounted in two slots at once.",
            tool_rail_label(tool)
        )))
        .into_any_element()
}

pub(super) fn tool_is_in_panel_slots(tool: ToolRailToolId, slots: ToolRailPanelSlots) -> bool {
    slots.attached == Some(tool)
        || slots.left == Some(tool)
        || slots.top == Some(tool)
        || slots.bottom == Some(tool)
        || slots.center == Some(tool)
}

fn tool_rail_button_height(density: InterfaceDensity) -> f32 {
    match density {
        InterfaceDensity::Compact => 28.0,
        InterfaceDensity::Comfortable => 32.0,
        InterfaceDensity::Spacious => 36.0,
    }
}

fn workspace_has_active_tab(root: &RootView) -> bool {
    root.workspace_controller
        .as_ref()
        .is_some_and(|controller| controller.snapshot().active_tab_id.is_some())
}

fn empty_terminal_workspace_slot(
    theme: ThemeTokens,
    can_create_host: bool,
    on_create: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_create_host: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let create_label = crate::locale::text("Local terminal");
    let host_label = crate::locale::text("New host");
    let unavailable_label = crate::locale::text(
        "Host connection services are unavailable, so a host cannot be created yet.",
    );
    div()
        .id("workbench-empty-terminal")
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme.metrics.gap)
        .p(theme.metrics.panel_padding)
        .text_color(theme.foreground)
        .child(
            Icon::new(IconName::SquareTerminal)
                .large()
                .text_color(theme.muted),
        )
        .child(
            div()
                .text_size(theme.text_body)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child(crate::locale::text("Open a terminal to get started")),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_center()
                .gap(theme.metrics.gap)
                .child(
                    Button::new("workbench-empty-terminal-create")
                        .outline()
                        .icon(IconName::Plus)
                        .label(create_label.clone())
                        .accessibility_label(create_label)
                        .min_w_24()
                        .tab_stop(true)
                        .on_click(on_create),
                )
                .child(
                    Button::new("workbench-empty-terminal-create-host")
                        .secondary()
                        .icon(IconName::ServerPlus)
                        .label(host_label.clone())
                        .accessibility_label(host_label.clone())
                        .min_w_24()
                        .tooltip(if can_create_host {
                            host_label
                        } else {
                            unavailable_label.clone()
                        })
                        .disabled(!can_create_host)
                        .tab_stop(true)
                        .on_click(on_create_host),
                ),
        )
        .when(!can_create_host, |empty| {
            empty.child(
                div()
                    .max_w(px(420.))
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .text_center()
                    .child(unavailable_label),
            )
        })
        .into_any_element()
}

pub(super) fn focused_workspace_pane(snapshot: &WorkspaceSessionSnapshot) -> Option<PaneId> {
    let active_tab_id = snapshot.active_tab_id.as_ref()?;
    let active_tab = snapshot
        .terminal_tabs
        .iter()
        .find(|tab| tab.id() == active_tab_id)?;
    let layout = active_tab.terminal_layout()?;
    let focused_pane = snapshot.focused_pane_id.as_ref()?;
    layout
        .contains_pane(focused_pane)
        .then(|| focused_pane.clone())
}

fn workbench_horizontal_gutter(width: f32, background: gpui_kit::Hsla) -> gpui_kit::Div {
    div().w(px(width)).h_full().flex_shrink_0().bg(background)
}

#[cfg(test)]
#[path = "../../tests/unit/workbench.rs"]
mod tests;
