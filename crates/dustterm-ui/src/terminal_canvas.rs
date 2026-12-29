//! Draws the terminal from a snapshot. Lines are cached by text, font and style, so unchanged lines
//! are reused after an update.

mod enhancements;
mod external_files;
mod geometry;
mod interaction;
mod links;
mod overlay;
mod selection_geometry;
mod style;

pub(crate) use links::{
    TerminalLinkCandidateId, TerminalLinkDiscoveryCache, TerminalLinkSnapshot,
    TerminalLinkSnapshotIdentity, TerminalLinkSource,
};
pub(crate) use overlay::{
    TerminalCellOverlay, TerminalOverlayKind, TerminalOverlayStyle, search_result_revision_matches,
};

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, App, BorderStyle, Bounds, BoxShadow, ContentMask, CursorStyle, ElementInputHandler,
    Entity, ExternalPaths, FocusHandle, FontId, FontWeight, GlyphId, Hsla, IntoElement,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, ScrollEvent,
    ShapedLine, SharedString, TextAlign, TextRun, TextStyle, UnderlineStyle as GpuiUnderlineStyle,
    WeakEntity, Window, canvas, component::menu::ContextMenuExt, div, fill, point, prelude::*, px,
    size,
};
use dustterm_application::preferences::TerminalRightClickBehavior;
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::identity::{PaneId, TabId};
use dustterm_domain::workspace::SplitDirection;
use dustterm_terminal::input::{
    InputModifiers, TerminalInputEvent, TerminalMouseAction, TerminalMouseButton,
    TerminalMouseEvent,
};
use dustterm_terminal::snapshot::{
    MouseTrackingMode, RenderSnapshot, TerminalColor, TerminalCursorShape, TerminalPalette,
    TerminalPoint, TerminalRow, TerminalRun, TerminalSelectionKind, TerminalSelectionSide,
};

use self::enhancements::{align_ascii_ligatures, prompt_marker_offset, visible_cell_origin};
pub(crate) use self::external_files::ExternalFileDropHandler;
pub(crate) use self::geometry::scrollbar_drag_offset;
pub(crate) use self::geometry::{
    CanvasResizeRequest, binding_matches_current, terminal_size_for_canvas,
};
use self::geometry::{
    canvas_pointer_to_cell, canvas_pointer_to_cell_and_side, terminal_scrollbar_geometry,
};
use self::interaction::{allows_osc8_click, should_defer_selection_clear_on_mouse_down};
use self::links::link_at_point;
use self::overlay::{
    CellOverlayPaint, CellOverlaySpan, CellTextSegment, spans_for_row, style_sort_key,
    text_overlay_segments,
};
use self::selection_geometry::{SelectionRowSpan, selection_paths};
use self::style::{
    apply_minimum_contrast, apply_overlay_paint, apply_terminal_style,
    effective_terminal_foreground, hide_text, highlight_colors, readable_foreground, terminal_rgb,
};
use crate::features::terminal_tools::{
    TerminalToolsView,
    selection::{
        TerminalSelectionGestureToken, ViewportCell,
        terminal_point_and_viewport_from_cell_with_side,
    },
};
use crate::features::workspace_panes::{
    SplitCandidateMeasurement, SplitCandidateProbeContext, SplitResizerAncestorProbe,
};
use crate::root::{
    RootView, pane_input::PaneTerminalInputHandler,
    terminal_context_menu::build_terminal_context_menu,
};
use crate::terminal_input_handler::TerminalImePreferenceHandler;
use crate::terminal_interaction::TerminalRightClickAction;
use crate::terminal_metrics::{TerminalMetrics, cursor_visible_in_phase, effective_cursor_shape};
use crate::theme::{
    TerminalSelectionStyle, ThemeTokens, enforce_minimum_contrast, terminal_selection_style,
};

pub(crate) fn workspace_restore_size_probe(
    root: WeakEntity<RootView>,
    tab_id: TabId,
    pane_id: PaneId,
    restore_generation: Option<u64>,
    metrics: TerminalMetrics,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            if !window.is_window_active() {
                return;
            }
            let Some(size) = terminal_size_for_canvas(
                bounds,
                &metrics,
                metrics.cell_width(window),
                window.scale_factor(),
            ) else {
                return;
            };
            let root = root.clone();
            let tab_id = tab_id.clone();
            let pane_id = pane_id.clone();
            cx.defer(move |cx| {
                let _ = root.update(cx, |root, cx| {
                    root.handle_workspace_restore_size_measurement(
                        tab_id,
                        pane_id,
                        restore_generation,
                        size,
                        cx,
                    );
                });
            });
        },
        |_, _, _, _| {},
    )
    .size_full()
}

pub(crate) fn workspace_split_candidate_size_probe(
    root: WeakEntity<RootView>,
    probe: SplitCandidateProbeContext,
    metrics: TerminalMetrics,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            if !window.is_window_active() {
                return;
            }
            let canvas_bounds = split_probe_rect_from_bounds(bounds);
            let clip_bounds = split_probe_rect_from_bounds(window.content_mask().bounds);
            let scale_factor = window.scale_factor();
            let cell_width = metrics.cell_width(window);
            let size = terminal_size_for_canvas(bounds, &metrics, cell_width, scale_factor);

            cx.defer(move |cx| {
                let Some(size) = size else {
                    let failure = SplitCandidateProbeFailure::TerminalGridUnavailable;
                    if should_log_split_probe_failure(
                        &probe.preview.operation_id,
                        probe.layout_generation,
                        failure,
                    ) {
                        tracing::warn!(
                            target: "dustterm::split_measurement",
                            operation_id = %probe.preview.operation_id,
                            layout_generation = probe.layout_generation,
                            reason = ?failure,
                            canvas = ?canvas_bounds,
                            clip = ?clip_bounds,
                            cell_width = %cell_width,
                            line_height = metrics.line_height,
                            inset = metrics.inset,
                            scale_factor,
                            "split candidate measurement was rejected repeatedly"
                        );
                    }
                    defer_split_probe_retry(
                        root,
                        &probe.preview.operation_id,
                        probe.layout_generation,
                        cx,
                    );
                    return;
                };

                let mut path = Vec::with_capacity(probe.ancestors.len());
                let mut unavailable_ancestor = None;
                for ancestor in &probe.ancestors {
                    if let Some(snapshot) = split_resizer_geometry_snapshot(ancestor, cx) {
                        path.push(snapshot);
                    } else {
                        unavailable_ancestor = Some(ancestor.split_id.clone());
                        break;
                    }
                }
                if let Some(split_id) = unavailable_ancestor {
                    let failure = SplitCandidateProbeFailure::AncestorGeometryUnavailable;
                    if should_log_split_probe_failure(
                        &probe.preview.operation_id,
                        probe.layout_generation,
                        failure,
                    ) {
                        tracing::warn!(
                            target: "dustterm::split_measurement",
                            operation_id = %probe.preview.operation_id,
                            layout_generation = probe.layout_generation,
                            reason = ?failure,
                            split_id,
                            canvas = ?canvas_bounds,
                            clip = ?clip_bounds,
                            ancestor_count = probe.ancestors.len(),
                            "split candidate measurement was rejected repeatedly"
                        );
                    }
                    defer_split_probe_retry(
                        root,
                        &probe.preview.operation_id,
                        probe.layout_generation,
                        cx,
                    );
                    return;
                }

                if let Some(geometry_failure) =
                    split_candidate_geometry_failure(canvas_bounds, clip_bounds, &path)
                {
                    let failure = SplitCandidateProbeFailure::Geometry(geometry_failure);
                    if should_log_split_probe_failure(
                        &probe.preview.operation_id,
                        probe.layout_generation,
                        failure,
                    ) {
                        tracing::warn!(
                            target: "dustterm::split_measurement",
                            operation_id = %probe.preview.operation_id,
                            layout_generation = probe.layout_generation,
                            reason = ?failure,
                            canvas = ?canvas_bounds,
                            clip = ?clip_bounds,
                            path = ?path,
                            "split candidate measurement was rejected repeatedly"
                        );
                    }
                    defer_split_probe_retry(
                        root,
                        &probe.preview.operation_id,
                        probe.layout_generation,
                        cx,
                    );
                    return;
                }

                let measurement = SplitCandidateMeasurement {
                    preview: probe.preview,
                    layout_generation: probe.layout_generation,
                    size,
                };
                let _ = root.update(cx, |root, cx| {
                    root.handle_workspace_split_size_measurement(measurement, cx);
                });
            });
        },
        |_, _, _, _| {},
    )
    .size_full()
}

const SPLIT_GEOMETRY_TOLERANCE: f64 = 1.0;
const RESIZABLE_PANEL_MINIMUM: f64 = 100.0;
const SPLIT_PROBE_FAILURE_REPEAT_THRESHOLD: u8 = 12;
const SPLIT_PROBE_FAILURE_CACHE_LIMIT: usize = 24;
const SPLIT_PROBE_RETRY_FRAME_LIMIT: u8 = 24;
const SELECTION_SCROLL_ACK_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, PartialEq)]
struct SplitProbeRect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

#[derive(Clone, Debug, PartialEq)]
struct SplitResizerGeometrySnapshot {
    split_id: String,
    direction: SplitDirection,
    child_index: usize,
    group_bounds: Option<SplitProbeRect>,
    container_extent: Option<f64>,
    child_bounds: Vec<Option<SplitProbeRect>>,
    state_sizes: Vec<f64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SplitCandidateGeometryFailure {
    EmptyPath,
    InvalidCanvas,
    CanvasOutsideClip,
    EmptySplitId,
    DuplicateSplitId,
    MissingGroupBounds,
    InvalidGroupBounds,
    NestedGroupOutsideParentSlot,
    InvalidContainerExtent,
    GroupExtentMismatch,
    InvalidChildCount,
    MissingChildBounds(usize),
    InvalidChildBounds(usize),
    InvalidChildStateSize(usize),
    ChildExtentMismatch(usize),
    MissingCandidateSlot,
    CanvasOutsideLeafSlot,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SplitCandidateProbeFailure {
    TerminalGridUnavailable,
    AncestorGeometryUnavailable,
    Geometry(SplitCandidateGeometryFailure),
    RootAdmission(&'static str),
}

#[derive(Clone, Copy)]
struct SplitProbeFailureRecord {
    failure: SplitCandidateProbeFailure,
    consecutive_frames: u8,
    scheduled_frames: u8,
    reported: bool,
}

#[derive(Default)]
struct SplitProbeFailureCache {
    entries: HashMap<(String, u64), SplitProbeFailureRecord>,
    order: VecDeque<(String, u64)>,
}

static SPLIT_PROBE_FAILURE_CACHE: OnceLock<Mutex<SplitProbeFailureCache>> = OnceLock::new();

fn should_log_split_probe_failure(
    operation_id: &str,
    layout_generation: u64,
    failure: SplitCandidateProbeFailure,
) -> bool {
    let cache = SPLIT_PROBE_FAILURE_CACHE.get_or_init(Default::default);
    let Ok(mut cache) = cache.lock() else {
        return true;
    };
    let key = (operation_id.to_owned(), layout_generation);
    if !cache.entries.contains_key(&key) {
        while cache.entries.len() >= SPLIT_PROBE_FAILURE_CACHE_LIMIT {
            let Some(expired) = cache.order.pop_front() else {
                break;
            };
            cache.entries.remove(&expired);
        }
        cache.order.push_back(key.clone());
        cache.entries.insert(
            key.clone(),
            SplitProbeFailureRecord {
                failure,
                consecutive_frames: 0,
                scheduled_frames: 0,
                reported: false,
            },
        );
    }
    let Some(record) = cache.entries.get_mut(&key) else {
        return false;
    };
    if record.failure != failure {
        record.failure = failure;
        record.consecutive_frames = 0;
    }
    record.consecutive_frames = record.consecutive_frames.saturating_add(1);
    if record.consecutive_frames >= SPLIT_PROBE_FAILURE_REPEAT_THRESHOLD && !record.reported {
        record.reported = true;
        true
    } else {
        false
    }
}

pub(crate) fn clear_split_probe_failure(operation_id: &str, layout_generation: u64) {
    let cache = SPLIT_PROBE_FAILURE_CACHE.get_or_init(Default::default);
    let Ok(mut cache) = cache.lock() else {
        return;
    };
    let key = (operation_id.to_owned(), layout_generation);
    cache.entries.remove(&key);
    cache.order.retain(|candidate| candidate != &key);
}

pub(crate) fn should_log_split_root_rejection(
    operation_id: &str,
    layout_generation: u64,
    stage: &'static str,
) -> bool {
    should_log_split_probe_failure(
        operation_id,
        layout_generation,
        SplitCandidateProbeFailure::RootAdmission(stage),
    )
}

pub(crate) fn should_request_split_probe_retry(operation_id: &str, layout_generation: u64) -> bool {
    let cache = SPLIT_PROBE_FAILURE_CACHE.get_or_init(Default::default);
    let Ok(mut cache) = cache.lock() else {
        return false;
    };
    let key = (operation_id.to_owned(), layout_generation);
    if !cache.entries.contains_key(&key) {
        while cache.entries.len() >= SPLIT_PROBE_FAILURE_CACHE_LIMIT {
            let Some(expired) = cache.order.pop_front() else {
                break;
            };
            cache.entries.remove(&expired);
        }
        cache.order.push_back(key.clone());
        cache.entries.insert(
            key.clone(),
            SplitProbeFailureRecord {
                failure: SplitCandidateProbeFailure::RootAdmission("measurement_pending"),
                consecutive_frames: 0,
                scheduled_frames: 0,
                reported: false,
            },
        );
    }
    let Some(record) = cache.entries.get_mut(&key) else {
        return false;
    };
    if record.scheduled_frames >= SPLIT_PROBE_RETRY_FRAME_LIMIT {
        return false;
    }
    record.scheduled_frames = record.scheduled_frames.saturating_add(1);
    true
}

fn defer_split_probe_retry(
    root: WeakEntity<RootView>,
    operation_id: &str,
    layout_generation: u64,
    cx: &mut App,
) {
    if !should_request_split_probe_retry(operation_id, layout_generation) {
        return;
    }
    cx.defer(move |cx| {
        let _ = root.update(cx, |_, cx| cx.notify());
    });
}

fn split_probe_rect_from_bounds(bounds: Bounds<Pixels>) -> SplitProbeRect {
    SplitProbeRect {
        x: bounds.origin.x.to_f64(),
        y: bounds.origin.y.to_f64(),
        width: bounds.size.width.to_f64(),
        height: bounds.size.height.to_f64(),
    }
}

fn split_resizer_geometry_snapshot(
    ancestor: &SplitResizerAncestorProbe,
    cx: &App,
) -> Option<SplitResizerGeometrySnapshot> {
    let group_bounds = ancestor
        .group_bounds
        .try_borrow()
        .ok()?
        .as_ref()
        .copied()
        .map(split_probe_rect_from_bounds)?;
    let child_bounds = ancestor
        .child_bounds
        .try_borrow()
        .ok()?
        .iter()
        .map(|bounds| bounds.as_ref().copied().map(split_probe_rect_from_bounds))
        .collect();
    let state = ancestor.state.read(cx);

    Some(SplitResizerGeometrySnapshot {
        split_id: ancestor.split_id.clone(),
        direction: ancestor.direction,
        child_index: ancestor.child_index,
        group_bounds: Some(group_bounds),
        container_extent: Some(state.container_size().to_f64()),
        child_bounds,
        state_sizes: state.sizes().iter().map(|size| size.to_f64()).collect(),
    })
}

fn split_candidate_geometry_failure(
    canvas_bounds: SplitProbeRect,
    clip_bounds: SplitProbeRect,
    path: &[SplitResizerGeometrySnapshot],
) -> Option<SplitCandidateGeometryFailure> {
    if path.is_empty() {
        return Some(SplitCandidateGeometryFailure::EmptyPath);
    }
    if !split_probe_rect_is_nonzero(canvas_bounds) {
        return Some(SplitCandidateGeometryFailure::InvalidCanvas);
    }
    if !split_probe_rect_contains(clip_bounds, canvas_bounds) {
        return Some(SplitCandidateGeometryFailure::CanvasOutsideClip);
    }

    let mut previous_child_slot = None;
    let mut seen_split_ids: Vec<&str> = Vec::with_capacity(path.len());
    for ancestor in path {
        if ancestor.split_id.is_empty() {
            return Some(SplitCandidateGeometryFailure::EmptySplitId);
        }
        if seen_split_ids.contains(&ancestor.split_id.as_str()) {
            return Some(SplitCandidateGeometryFailure::DuplicateSplitId);
        }
        seen_split_ids.push(ancestor.split_id.as_str());

        let Some(group_bounds) = ancestor.group_bounds else {
            return Some(SplitCandidateGeometryFailure::MissingGroupBounds);
        };
        let Some(container_extent) = ancestor.container_extent else {
            return Some(SplitCandidateGeometryFailure::InvalidContainerExtent);
        };
        if !split_probe_rect_is_nonzero(group_bounds) {
            return Some(SplitCandidateGeometryFailure::InvalidGroupBounds);
        }
        if let Some(parent_slot) = previous_child_slot
            && !split_probe_rect_contains(parent_slot, group_bounds)
        {
            return Some(SplitCandidateGeometryFailure::NestedGroupOutsideParentSlot);
        }

        let group_extent = split_probe_extent(group_bounds, &ancestor.direction);
        if !container_extent.is_finite() || container_extent <= 0.0 {
            return Some(SplitCandidateGeometryFailure::InvalidContainerExtent);
        }
        if (group_extent - container_extent).abs() > SPLIT_GEOMETRY_TOLERANCE {
            return Some(SplitCandidateGeometryFailure::GroupExtentMismatch);
        }
        if ancestor.child_bounds.len() < 2
            || ancestor.child_bounds.len() != ancestor.state_sizes.len()
            || ancestor.child_index >= ancestor.child_bounds.len()
        {
            return Some(SplitCandidateGeometryFailure::InvalidChildCount);
        }

        for (index, (child_bounds, state_size)) in ancestor
            .child_bounds
            .iter()
            .zip(&ancestor.state_sizes)
            .enumerate()
        {
            let Some(child_bounds) = child_bounds else {
                return Some(SplitCandidateGeometryFailure::MissingChildBounds(index));
            };
            let actual_extent = split_probe_extent(*child_bounds, &ancestor.direction);
            let expected_extent = (*state_size).max(RESIZABLE_PANEL_MINIMUM);
            if !split_probe_rect_is_nonzero(*child_bounds) {
                return Some(SplitCandidateGeometryFailure::InvalidChildBounds(index));
            }
            if !state_size.is_finite() || *state_size < 0.0 {
                return Some(SplitCandidateGeometryFailure::InvalidChildStateSize(index));
            }
            if (actual_extent - expected_extent).abs() > SPLIT_GEOMETRY_TOLERANCE {
                return Some(SplitCandidateGeometryFailure::ChildExtentMismatch(index));
            }
        }

        let Some(child_slot) = ancestor.child_bounds[ancestor.child_index] else {
            return Some(SplitCandidateGeometryFailure::MissingCandidateSlot);
        };
        previous_child_slot = Some(child_slot);
    }

    match previous_child_slot {
        Some(leaf_slot) if split_probe_rect_contains(leaf_slot, canvas_bounds) => None,
        Some(_) => Some(SplitCandidateGeometryFailure::CanvasOutsideLeafSlot),
        None => Some(SplitCandidateGeometryFailure::MissingCandidateSlot),
    }
}

fn split_probe_rect_is_nonzero(bounds: SplitProbeRect) -> bool {
    let right = bounds.x + bounds.width;
    let bottom = bounds.y + bounds.height;
    bounds.x.is_finite()
        && bounds.y.is_finite()
        && bounds.width.is_finite()
        && bounds.height.is_finite()
        && right.is_finite()
        && bottom.is_finite()
        && bounds.width > 0.0
        && bounds.height > 0.0
}

fn split_probe_extent(bounds: SplitProbeRect, direction: &SplitDirection) -> f64 {
    match direction {
        SplitDirection::Horizontal => bounds.width,
        SplitDirection::Vertical => bounds.height,
    }
}

fn split_probe_rect_contains(parent: SplitProbeRect, child: SplitProbeRect) -> bool {
    if !split_probe_rect_is_nonzero(parent) || !split_probe_rect_is_nonzero(child) {
        return false;
    }

    parent.x - SPLIT_GEOMETRY_TOLERANCE <= child.x
        && parent.y - SPLIT_GEOMETRY_TOLERANCE <= child.y
        && child.x + child.width <= parent.x + parent.width + SPLIT_GEOMETRY_TOLERANCE
        && child.y + child.height <= parent.y + parent.height + SPLIT_GEOMETRY_TOLERANCE
}

const VISUAL_BELL_BORDER_OPACITY: f32 = 0.35;
const PROMPT_MARKER_HEIGHT: f32 = 2.0;
const PROMPT_MARKER_NORMAL_WIDTH_RATIO: f32 = 0.5;
const PROMPT_MARKER_MUTED_OPACITY: f32 = 0.55;
const HINT_UNMATCHED_OPACITY: f32 = 0.4;
const HINT_MINIMUM_CONTRAST: f32 = 4.5;
const HINT_HORIZONTAL_PADDING: f32 = 1.0;

struct PaintedRun {
    origin: Point<Pixels>,
    clip: Bounds<Pixels>,
    line_height: Pixels,
    line: ShapedLine,
}

struct TerminalPaintState {
    runs: Vec<PaintedRun>,
    terminal_backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    overlay_backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    selection_backgrounds: Vec<(gpui_kit::Path, Hsla)>,
    cursor_backgrounds: Vec<(Bounds<Pixels>, Hsla)>,
    cursor_glyphs: Vec<PaintedRun>,
    cursor_marks: Vec<(Bounds<Pixels>, Hsla)>,
    copy_cursor: Option<Bounds<Pixels>>,
    hints: Vec<TerminalHintPaint>,
    visual_bell_active: bool,
    scroll_chrome: Option<TerminalScrollChromePaint>,
}

struct TerminalHintPaint {
    bounds: Bounds<Pixels>,
    background: Hsla,
    glyph: ShapedLine,
    origin: Point<Pixels>,
    line_height: Pixels,
}

struct TerminalScrollChromePaint {
    track: Bounds<Pixels>,
    thumb: Bounds<Pixels>,
    prompt_markers: Vec<(Bounds<Pixels>, Hsla)>,
    return_button: Option<Bounds<Pixels>>,
    return_arrow: Option<(ShapedLine, Point<Pixels>, Pixels)>,
    track_color: Hsla,
    thumb_color: Hsla,
    button_color: Hsla,
}

#[derive(Clone, Copy)]
struct TerminalScrollControlLayout {
    track: Bounds<Pixels>,
    thumb: Bounds<Pixels>,
    return_button: Option<Bounds<Pixels>>,
    max_offset: usize,
    thumb_travel: f32,
}

struct TextBatch {
    byte_range: Range<usize>,
    columns: Range<u16>,
    text_runs: Vec<TextRun>,
    last_paint: Option<Option<CellOverlayPaint>>,
}

pub(crate) struct TerminalCanvasFrame {
    pub(crate) view_binding: Option<UiSessionBinding>,
    pub(crate) snapshot: Option<RenderSnapshot>,
    pub(crate) ime_preview: Option<(String, Range<usize>)>,
    pub(crate) mac_option_is_meta: bool,
    pub(crate) metrics: TerminalMetrics,
    pub(crate) overlays: Arc<[TerminalCellOverlay]>,
    pub(crate) cursor_blink_phase_visible: bool,
    pub(crate) visual_bell_active: bool,
    pub(crate) quick_select_matches: Arc<[dustterm_terminal::QuickSelectMatch]>,
    pub(crate) quick_select_prefix: SharedString,
    pub(crate) copy_mode_cursor: Option<TerminalPoint>,
    pub(crate) on_external_files_dropped: Option<ExternalFileDropHandler>,
    pub(crate) theme: ThemeTokens,
}

struct TerminalPointerContext<'a> {
    view_binding: Option<&'a UiSessionBinding>,
    snapshot: Option<&'a RenderSnapshot>,
    bounds: &'a Arc<Mutex<Option<Bounds<Pixels>>>>,
    metrics: &'a TerminalMetrics,
    input_handler: Option<&'a Entity<PaneTerminalInputHandler>>,
}

struct TerminalPaintGrid<'a> {
    canvas_bounds: Bounds<Pixels>,
    metrics: &'a TerminalMetrics,
    cell_width: Pixels,
    line_height: Pixels,
    inset: Pixels,
}

pub(crate) fn terminal_canvas(
    frame: TerminalCanvasFrame,
    view: Entity<RootView>,
    input_handler: Option<Entity<PaneTerminalInputHandler>>,
    tools: Entity<TerminalToolsView>,
    focus_handle: FocusHandle,
    right_click_behavior: TerminalRightClickBehavior,
) -> impl IntoElement {
    let TerminalCanvasFrame {
        view_binding,
        snapshot,
        ime_preview,
        mac_option_is_meta,
        metrics,
        overlays,
        cursor_blink_phase_visible,
        visual_bell_active,
        quick_select_matches,
        quick_select_prefix,
        copy_mode_cursor,
        on_external_files_dropped,
        theme,
    } = frame;
    let pointer_bounds = Arc::new(Mutex::new(None::<Bounds<Pixels>>));
    let paint_bounds = pointer_bounds.clone();
    let paint_snapshot = snapshot.clone();
    let paint_resize_view_binding = view_binding.clone();
    let paint_input_handler = input_handler.clone();
    let paint_resize_handler = input_handler.clone();
    let paint_view = view.clone();
    let paint_metrics = metrics.clone();
    let paint_overlays = overlays.clone();
    let paint_scroll_chrome_enabled = view_binding.is_some();
    let paint_cursor_blink_phase_visible = cursor_blink_phase_visible;
    let paint_theme = theme;
    let paint_drag_snapshot = snapshot.clone();
    let paint_drag_view_binding = view_binding.clone();
    let paint_drag_bounds = pointer_bounds.clone();
    let paint_drag_metrics = metrics.clone();
    let paint_drag_tools = tools.clone();
    let paint_drag_input_handler = input_handler.clone();
    let paint_drag_view = view.clone();
    let canvas = canvas(
        move |bounds, window, cx| {
            let metrics = &paint_metrics;
            let overlays = &paint_overlays;
            let cursor_blink_phase_visible = paint_cursor_blink_phase_visible;
            let theme = paint_theme;
            if let Ok(mut stored_bounds) = paint_bounds.lock() {
                *stored_bounds = Some(bounds);
            }
            let mut runs = Vec::new();
            let mut terminal_backgrounds = Vec::new();
            let mut overlay_backgrounds = Vec::new();
            let mut selection_backgrounds = Vec::new();
            let mut cursor_backgrounds = Vec::new();
            let mut cursor_glyphs = Vec::new();
            let mut cursor_marks = Vec::new();
            let mut copy_cursor = None;
            let mut hints = Vec::new();
            let font_size = px(metrics.font_size);
            let line_height = px(metrics.line_height);
            let inset = px(metrics.inset);
            let cell_width = metrics.cell_width(window);
            let grid = TerminalPaintGrid {
                canvas_bounds: bounds,
                metrics,
                cell_width,
                line_height,
                inset,
            };
            if let Some(snapshot) = paint_snapshot.as_ref() {
                let handler_binding = paint_resize_handler
                    .as_ref()
                    .map(|input_handler| input_handler.read(cx).binding().clone());
                let binding = handler_binding.or_else(|| paint_resize_view_binding.clone());
                if let Some(binding) = binding
                    && paint_resize_view_binding
                        .as_ref()
                        .is_none_or(|view_binding| view_binding == &binding)
                    && snapshot.session_id == binding.session_id
                    && let Some(size) =
                        terminal_size_for_canvas(bounds, metrics, cell_width, window.scale_factor())
                    && snapshot.size != size
                {
                    let request = CanvasResizeRequest { binding, size };
                    let view = paint_view.clone();
                    cx.defer(move |cx| {
                        view.update(cx, |root, cx| {
                            root.handle_terminal_canvas_resize(request, cx);
                        });
                    });
                }
            }
            let text_style = metrics.text_style(window);

            let content_width = (bounds.size.width - inset * 2.0).max(px(0.0));
            let content_height = (bounds.size.height - inset * 2.0).max(px(0.0));
            let row_limit = (content_height / line_height)
                .floor()
                .clamp(0.0, f32::from(u16::MAX)) as u16;
            let column_limit = (content_width / cell_width)
                .floor()
                .clamp(0.0, f32::from(u16::MAX)) as u16;

            if let Some(snapshot) = paint_snapshot.as_ref() {
                let visible_columns = snapshot.size.columns().min(column_limit);
                let selection_style = terminal_selection_style(&snapshot.palette);
                let mut selection_spans: Vec<SelectionRowSpan> = Vec::new();
                for row in snapshot.rows.iter() {
                    if row.viewport_row >= row_limit {
                        continue;
                    }
                    let row_origin =
                        metrics.cell_origin(bounds.origin, row.viewport_row, 0, cell_width);
                    let row_spans =
                        spans_for_row(row, visible_columns, snapshot.selection, overlays);
                    for span in &row_spans {
                        if span.kind == TerminalOverlayKind::Selection {
                            selection_spans.push(SelectionRowSpan {
                                viewport_row: row.viewport_row,
                                start_column: span.start_column,
                                end_column: span.end_column,
                            });
                        }
                    }
                    collect_overlay_backgrounds(
                        &row_spans,
                        row_origin,
                        &grid,
                        &snapshot.palette,
                        &mut overlay_backgrounds,
                    );

                    for run in row.runs.iter() {
                        collect_terminal_background(
                            run,
                            row.viewport_row,
                            visible_columns,
                            &grid,
                            &snapshot.palette,
                            &mut terminal_backgrounds,
                        );
                        if run.text.is_empty() || run.start_column >= visible_columns {
                            continue;
                        }
                        let run_end_column = run.end_column.min(visible_columns);
                        if run_end_column <= run.start_column {
                            continue;
                        }
                        let segments = text_overlay_segments(
                            &run.text,
                            &run.cell_spans,
                            run.start_column,
                            run_end_column,
                            &row_spans,
                        );
                        let mut ascii_batch = None;
                        for segment in &segments {
                            if segment.byte_range.is_empty() {
                                continue;
                            }
                            let grapheme = &run.text[segment.byte_range.clone()];
                            let is_single_ascii_cell = grapheme.len() == 1
                                && grapheme.is_ascii()
                                && segment
                                    .column_range
                                    .end
                                    .saturating_sub(segment.column_range.start)
                                    == 1
                                && segment.visible_columns == segment.column_range;
                            if is_single_ascii_cell {
                                let can_extend =
                                    ascii_batch.as_ref().is_some_and(|batch: &TextBatch| {
                                        batch.byte_range.end == segment.byte_range.start
                                            && batch.columns.end == segment.column_range.start
                                    });
                                if !can_extend {
                                    flush_ascii_batch(
                                        ascii_batch.take(),
                                        &run.text,
                                        row.viewport_row,
                                        &grid,
                                        font_size,
                                        window,
                                        &mut runs,
                                    );
                                    ascii_batch = Some(TextBatch {
                                        byte_range: segment.byte_range.clone(),
                                        columns: segment.column_range.clone(),
                                        text_runs: Vec::new(),
                                        last_paint: None,
                                    });
                                }
                                if let Some(batch) = ascii_batch.as_mut() {
                                    append_text_segment(
                                        batch,
                                        segment,
                                        &text_style,
                                        run.style,
                                        &snapshot.palette,
                                        selection_style,
                                        metrics.minimum_contrast,
                                    );
                                }
                                continue;
                            }

                            flush_ascii_batch(
                                ascii_batch.take(),
                                &run.text,
                                row.viewport_row,
                                &grid,
                                font_size,
                                window,
                                &mut runs,
                            );
                            let text_run = text_run_for_segment(
                                &text_style,
                                segment.byte_range.len(),
                                run.style,
                                segment.paint,
                                &snapshot.palette,
                                selection_style,
                                metrics.minimum_contrast,
                            );
                            let clip_columns = glyph_clip_columns(
                                row,
                                grapheme,
                                segment.column_range.clone(),
                                segment.visible_columns.clone(),
                                visible_columns,
                            );
                            let fit_icon = segment.column_range.end
                                == segment.column_range.start.saturating_add(1)
                                && segment.visible_columns == segment.column_range
                                && clip_columns == segment.visible_columns
                                && is_private_use_icon(grapheme);
                            if let Some(clip) = cell_clip(&grid, row.viewport_row, clip_columns) {
                                let line = shape_cached_line(
                                    window,
                                    grapheme,
                                    font_size,
                                    std::slice::from_ref(&text_run),
                                    None,
                                );
                                let origin = metrics.cell_origin(
                                    bounds.origin,
                                    row.viewport_row,
                                    segment.column_range.start,
                                    cell_width,
                                );
                                let (origin, line) = if fit_icon {
                                    fit_private_use_glyph(
                                        window,
                                        grapheme,
                                        &text_run,
                                        line,
                                        origin,
                                        cell_width,
                                        line_height,
                                    )
                                } else {
                                    (origin, line)
                                };
                                runs.push(PaintedRun {
                                    origin,
                                    clip,
                                    line_height,
                                    line,
                                });
                            }
                        }
                        flush_ascii_batch(
                            ascii_batch,
                            &run.text,
                            row.viewport_row,
                            &grid,
                            font_size,
                            window,
                            &mut runs,
                        );
                    }
                }

                if !selection_spans.is_empty() {
                    let background = terminal_rgb(selection_style.background);
                    for path in
                        selection_paths(&selection_spans, bounds, cell_width, line_height, inset)
                    {
                        selection_backgrounds.push((path, background));
                    }
                }

                if let Some((text, selection)) = &ime_preview
                    && !text.is_empty()
                    && snapshot.cursor.row < row_limit
                {
                    let origin = metrics.cell_origin(
                        bounds.origin,
                        snapshot.cursor.row,
                        snapshot.cursor.column,
                        cell_width,
                    );
                    let foreground = terminal_rgb(enforce_minimum_contrast(
                        snapshot.palette.resolve(TerminalColor::DefaultForeground),
                        snapshot.palette.resolve(TerminalColor::DefaultBackground),
                        metrics.minimum_contrast,
                    ));
                    let selected_background =
                        terminal_rgb(snapshot.palette.resolve(TerminalColor::Cursor));
                    let selected_foreground = terminal_rgb(enforce_minimum_contrast(
                        snapshot.palette.resolve(TerminalColor::DefaultBackground),
                        snapshot.palette.resolve(TerminalColor::Cursor),
                        metrics.minimum_contrast,
                    ));
                    let (selection_start, selection_end) = utf8_safe_range(text, selection.clone());
                    let mut preview_runs = Vec::with_capacity(3);
                    if selection_start > 0 {
                        preview_runs.push(ime_preview_run(
                            text_style.to_run(selection_start),
                            foreground,
                            None,
                        ));
                    }
                    if selection_end > selection_start {
                        preview_runs.push(ime_preview_run(
                            text_style.to_run(selection_end - selection_start),
                            selected_foreground,
                            Some(selected_background),
                        ));
                    }
                    if selection_end < text.len() {
                        preview_runs.push(ime_preview_run(
                            text_style.to_run(text.len() - selection_end),
                            foreground,
                            None,
                        ));
                    }
                    if preview_runs.is_empty() {
                        preview_runs.push(ime_preview_run(
                            text_style.to_run(text.len()),
                            foreground,
                            None,
                        ));
                    }
                    let line = shape_cached_line(window, text, font_size, &preview_runs, None);
                    if let Some(clip) = cell_clip(&grid, snapshot.cursor.row, 0..visible_columns) {
                        runs.push(PaintedRun {
                            origin,
                            clip,
                            line_height,
                            line,
                        });
                    }
                }

                if let Some(point) = copy_mode_cursor
                    && let Some((origin, _)) = visible_cell_origin(
                        &snapshot.rows,
                        point,
                        row_limit,
                        visible_columns,
                        bounds.origin,
                        cell_width,
                        metrics,
                    )
                {
                    copy_cursor = Some(gpui_kit::bounds(origin, size(cell_width, line_height)));
                }
                let hint_foreground = if quick_select_matches.is_empty() {
                    theme.primary_foreground
                } else {
                    readable_foreground(
                        theme.primary_foreground,
                        theme.accent,
                        HINT_MINIMUM_CONTRAST,
                    )
                };
                for item in quick_select_matches.iter() {
                    let Some((origin, column)) = visible_cell_origin(
                        &snapshot.rows,
                        item.range.start,
                        row_limit,
                        visible_columns,
                        bounds.origin,
                        cell_width,
                        metrics,
                    ) else {
                        continue;
                    };
                    let matched = item.hint.starts_with(quick_select_prefix.as_ref());
                    let opacity = if matched { 1.0 } else { HINT_UNMATCHED_OPACITY };
                    let font_size = px(metrics.font_size.min(theme.text_xs.as_f32()));
                    let mut hint_style = text_style.clone();
                    hint_style.font_weight = FontWeight::BOLD;
                    hint_style.color = hint_foreground.opacity(opacity);
                    let glyph = shape_cached_line(
                        window,
                        &item.hint,
                        font_size,
                        &[hint_style.to_run(item.hint.len())],
                        None,
                    );
                    let available_width = cell_width * usize::from(visible_columns - column);
                    let width =
                        (glyph.width() + px(HINT_HORIZONTAL_PADDING * 2.0)).min(available_width);
                    let height = (font_size + px(2.0)).min(line_height);
                    if width > px(0.0) && height > px(0.0) {
                        hints.push(TerminalHintPaint {
                            bounds: gpui_kit::bounds(origin, size(width, height)),
                            background: theme.accent.opacity(opacity),
                            glyph,
                            origin: point(origin.x + px(HINT_HORIZONTAL_PADDING), origin.y),
                            line_height: height,
                        });
                    }
                }

                let ime_is_active = ime_preview
                    .as_ref()
                    .is_some_and(|(text, _)| !text.is_empty());
                if snapshot.cursor.visible
                    && copy_mode_cursor.is_none()
                    && cursor_visible_in_phase(
                        &snapshot.cursor,
                        metrics.cursor_blink,
                        cursor_blink_phase_visible,
                    )
                    && snapshot.scrollback_offset == 0
                    && !ime_is_active
                    && snapshot.cursor.row < row_limit
                    && snapshot.cursor.column < visible_columns
                {
                    let mut cursor_column = snapshot.cursor.column;
                    let mut cursor_columns = 1usize;
                    if let Some(cell) = snapshot.cursor_cell.as_ref() {
                        cursor_column = cell.start_column;
                        cursor_columns = usize::from(cell.columns.max(1));
                    }
                    cursor_columns = cursor_columns
                        .min(usize::from(visible_columns.saturating_sub(cursor_column)));
                    let origin = metrics.cell_origin(
                        bounds.origin,
                        snapshot.cursor.row,
                        cursor_column,
                        cell_width,
                    );
                    let remaining_width =
                        (bounds.origin.x + bounds.size.width - inset - origin.x).max(px(0.0));
                    if cursor_columns > 0 && remaining_width > px(0.0) {
                        let cursor_color =
                            terminal_rgb(snapshot.palette.resolve(TerminalColor::Cursor));
                        let cursor_shape = effective_cursor_shape(
                            metrics.cursor_style,
                            snapshot.cursor.shape,
                            snapshot.cursor.style_from_terminal,
                        );
                        match cursor_shape {
                            TerminalCursorShape::Block => {
                                let width = (cell_width * cursor_columns).min(remaining_width);
                                cursor_backgrounds.push((
                                    gpui_kit::bounds(origin, size(width, line_height)),
                                    cursor_color,
                                ));
                                if let Some(cell) = snapshot.cursor_cell.as_ref() {
                                    let mut glyph_run = text_style.to_run(cell.text.len());
                                    apply_terminal_style(
                                        &mut glyph_run,
                                        cell.style,
                                        &snapshot.palette,
                                    );
                                    if !cell.style.attributes.hidden {
                                        let original_background = if cell.style.attributes.inverse {
                                            cell.style.foreground
                                        } else {
                                            cell.style.background
                                        };
                                        glyph_run.color = terminal_rgb(enforce_minimum_contrast(
                                            snapshot.palette.resolve(original_background),
                                            snapshot.palette.resolve(TerminalColor::Cursor),
                                            metrics.minimum_contrast,
                                        ));
                                        glyph_run.background_color = None;
                                    }
                                    let cursor_icon_columns =
                                        cursor_column..cursor_column.saturating_add(1);
                                    let fit_icon = cell.columns == 1
                                        && cursor_columns == 1
                                        && is_private_use_icon(&cell.text)
                                        && snapshot.rows.iter().any(|row| {
                                            row.viewport_row == snapshot.cursor.row
                                                && glyph_clip_columns(
                                                    row,
                                                    &cell.text,
                                                    cursor_icon_columns.clone(),
                                                    cursor_icon_columns.clone(),
                                                    visible_columns,
                                                ) == cursor_icon_columns
                                        });
                                    let glyph = shape_cached_line(
                                        window,
                                        &cell.text,
                                        font_size,
                                        std::slice::from_ref(&glyph_run),
                                        None,
                                    );
                                    let (origin, glyph) = if fit_icon {
                                        fit_private_use_glyph(
                                            window,
                                            &cell.text,
                                            &glyph_run,
                                            glyph,
                                            origin,
                                            cell_width,
                                            line_height,
                                        )
                                    } else {
                                        (origin, glyph)
                                    };
                                    if let Some(clip) = cell_clip(
                                        &grid,
                                        snapshot.cursor.row,
                                        cursor_column
                                            ..cursor_column.saturating_add(cursor_columns as u16),
                                    ) {
                                        cursor_glyphs.push(PaintedRun {
                                            origin,
                                            clip,
                                            line_height,
                                            line: glyph,
                                        });
                                    }
                                }
                            }
                            TerminalCursorShape::Beam => {
                                cursor_marks.push((
                                    gpui_kit::bounds(
                                        origin,
                                        size(px(1.5).min(remaining_width), line_height),
                                    ),
                                    cursor_color,
                                ));
                            }
                            TerminalCursorShape::Underline => {
                                let height = px(2.0).min(line_height);
                                cursor_marks.push((
                                    gpui_kit::bounds(
                                        point(origin.x, origin.y + line_height - height),
                                        size(cell_width.min(remaining_width), height),
                                    ),
                                    cursor_color,
                                ));
                            }
                        }
                    }
                }
            }

            let scroll_chrome = paint_scroll_chrome_enabled
                .then(|| {
                    paint_snapshot.as_ref().and_then(|snapshot| {
                        let layout = terminal_scroll_control_layout(bounds, snapshot, metrics)?;
                        let arrow = layout.return_button.map(|button| {
                            let mut style = window.text_style();
                            style.font_family = metrics.font_family.clone();
                            style.font_size = px(13.0).into();
                            style.color = theme.foreground;
                            let line =
                                shape_cached_line(window, "↓", px(13.0), &[style.to_run(3)], None);
                            let origin = point(
                                button.origin.x + (button.size.width - line.width()) / 2.0,
                                button.origin.y + px(3.0),
                            );
                            (line, origin, px(18.0))
                        });
                        let prompt_markers = snapshot
                            .prompt_markers
                            .iter()
                            .filter_map(|marker| {
                                let y = prompt_marker_offset(
                                    marker.absolute_line,
                                    snapshot.history_size,
                                    snapshot.size.rows(),
                                    layout.track.size.height.as_f32(),
                                    PROMPT_MARKER_HEIGHT,
                                )?;
                                let failed = marker.exit_code.is_some_and(|code| code != 0);
                                let width = if failed {
                                    layout.track.size.width
                                } else {
                                    layout.track.size.width * PROMPT_MARKER_NORMAL_WIDTH_RATIO
                                };
                                let marker_bounds = gpui_kit::bounds(
                                    point(
                                        layout.track.origin.x + layout.track.size.width - width,
                                        layout.track.origin.y + px(y),
                                    ),
                                    size(
                                        width,
                                        px(PROMPT_MARKER_HEIGHT).min(layout.track.size.height),
                                    ),
                                );
                                let color = if failed {
                                    theme.error
                                } else {
                                    theme.muted.opacity(PROMPT_MARKER_MUTED_OPACITY)
                                };
                                Some((marker_bounds, color))
                            })
                            .collect();
                        Some(TerminalScrollChromePaint {
                            track: layout.track,
                            thumb: layout.thumb,
                            prompt_markers,
                            return_button: layout.return_button,
                            return_arrow: arrow,
                            track_color: theme.border.opacity(0.24),
                            thumb_color: theme.muted.opacity(0.72),
                            button_color: theme.panel,
                        })
                    })
                })
                .flatten();

            TerminalPaintState {
                runs,
                terminal_backgrounds,
                overlay_backgrounds,
                selection_backgrounds,
                cursor_backgrounds,
                cursor_glyphs,
                cursor_marks,
                copy_cursor,
                hints,
                visual_bell_active,
                scroll_chrome,
            }
        },
        move |bounds, state, window, cx| {
            if let Some(input_handler) = paint_input_handler.as_ref() {
                window.handle_input(
                    &focus_handle,
                    TerminalImePreferenceHandler::new(
                        ElementInputHandler::new(bounds, input_handler.clone()),
                        mac_option_is_meta,
                    ),
                    cx,
                );
            }
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for (background, color) in state.terminal_backgrounds {
                    window.paint_quad(fill(background, color));
                }
                for (background, color) in state.overlay_backgrounds {
                    window.paint_quad(fill(background, color));
                }
                for (path, color) in state.selection_backgrounds {
                    window.paint_path(path, color);
                }
                for run in state.runs {
                    let paint_result = window.with_content_mask(
                        Some(ContentMask { bounds: run.clip }),
                        |window| {
                            run.line.paint(
                                run.origin,
                                run.line_height,
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            )
                        },
                    );
                    let _ = paint_result;
                }
                for (cursor, color) in state.cursor_backgrounds {
                    window.paint_quad(fill(cursor, color));
                }
                for run in state.cursor_glyphs {
                    window.with_content_mask(Some(ContentMask { bounds: run.clip }), |window| {
                        let _ = run.line.paint(
                            run.origin,
                            run.line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    });
                }
                for (cursor, color) in state.cursor_marks {
                    window.paint_quad(fill(cursor, color));
                }
                if let Some(chrome) = state.scroll_chrome {
                    window.paint_quad(fill(chrome.track, chrome.track_color));
                    window.paint_quad(fill(chrome.thumb, chrome.thumb_color));
                    for (marker, color) in chrome.prompt_markers {
                        window.paint_quad(fill(marker, color));
                    }
                    if let Some(button) = chrome.return_button {
                        window.paint_quad(fill(button, chrome.button_color));
                    }
                    if let Some((arrow, origin, line_height)) = chrome.return_arrow {
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            let _ = arrow.paint(
                                origin,
                                line_height,
                                TextAlign::Center,
                                None,
                                window,
                                cx,
                            );
                        });
                    }
                }
                if state.visual_bell_active {
                    let inset = px(1.0);
                    let inner_size = size(
                        (bounds.size.width - inset * 2.0).max(px(0.0)),
                        (bounds.size.height - inset * 2.0).max(px(0.0)),
                    );
                    if inner_size.width > px(0.0) && inner_size.height > px(0.0) {
                        let ring = gpui_kit::bounds(
                            point(bounds.origin.x + inset, bounds.origin.y + inset),
                            inner_size,
                        );
                        window.paint_quad(
                            gpui_kit::outline(
                                ring,
                                paint_theme.accent.opacity(VISUAL_BELL_BORDER_OPACITY),
                                BorderStyle::default(),
                            )
                            .corner_radii(paint_theme.radius_sm),
                        );
                    }
                }
                if let Some(cursor) = state.copy_cursor {
                    window.paint_quad(gpui_kit::outline(
                        cursor,
                        paint_theme.accent,
                        BorderStyle::default(),
                    ));
                    let inset = px(1.0);
                    let inner_size = size(
                        (cursor.size.width - inset * 2.0).max(px(0.0)),
                        (cursor.size.height - inset * 2.0).max(px(0.0)),
                    );
                    if inner_size.width > px(0.0) && inner_size.height > px(0.0) {
                        let inner = gpui_kit::bounds(
                            point(cursor.origin.x + inset, cursor.origin.y + inset),
                            inner_size,
                        );
                        window.paint_quad(gpui_kit::outline(
                            inner,
                            readable_foreground(
                                paint_theme.primary_foreground,
                                paint_theme.accent,
                                HINT_MINIMUM_CONTRAST,
                            ),
                            BorderStyle::default(),
                        ));
                    }
                }
                for hint in state.hints {
                    window.paint_quad(
                        fill(hint.bounds, hint.background).corner_radii(paint_theme.radius_sm),
                    );
                    window.with_content_mask(
                        Some(ContentMask {
                            bounds: hint.bounds,
                        }),
                        |window| {
                            let _ = hint.glyph.paint(
                                hint.origin,
                                hint.line_height,
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                        },
                    );
                }
            });
            let drag_move_snapshot = paint_drag_snapshot.clone();
            let drag_move_view_binding = paint_drag_view_binding.clone();
            let drag_move_bounds = paint_drag_bounds.clone();
            let drag_move_metrics = paint_drag_metrics.clone();
            let drag_move_tools = paint_drag_tools.clone();
            let drag_move_input_handler = paint_drag_input_handler.clone();
            let drag_move_view = paint_drag_view.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if !phase.capture() {
                    return;
                }
                let pointer = TerminalPointerContext {
                    view_binding: drag_move_view_binding.as_ref(),
                    snapshot: drag_move_snapshot.as_ref(),
                    bounds: &drag_move_bounds,
                    metrics: &drag_move_metrics,
                    input_handler: drag_move_input_handler.as_ref(),
                };
                let Some(binding) = pointer_binding(&pointer, cx) else {
                    return;
                };
                let active_drag = {
                    let tools_state = drag_move_tools.read(cx);
                    tools_state
                        .active_canvas_selection_gesture(&binding)
                        .is_some()
                        || tools_state.has_active_scrollbar_drag(&binding)
                };
                if !active_drag {
                    return;
                }
                handle_mouse_move(
                    &pointer,
                    &drag_move_tools,
                    &drag_move_view,
                    event,
                    window,
                    cx,
                );
            });
            let drag_up_snapshot = paint_drag_snapshot;
            let drag_up_view_binding = paint_drag_view_binding;
            let drag_up_bounds = paint_drag_bounds;
            let drag_up_metrics = paint_drag_metrics;
            let drag_up_tools = paint_drag_tools;
            let drag_up_input_handler = paint_drag_input_handler;
            let drag_up_view = paint_drag_view;
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if !phase.capture() || event.button != MouseButton::Left {
                    return;
                }
                let pointer = TerminalPointerContext {
                    view_binding: drag_up_view_binding.as_ref(),
                    snapshot: drag_up_snapshot.as_ref(),
                    bounds: &drag_up_bounds,
                    metrics: &drag_up_metrics,
                    input_handler: drag_up_input_handler.as_ref(),
                };
                let Some(binding) = pointer_binding(&pointer, cx) else {
                    return;
                };
                let active_drag = {
                    let tools_state = drag_up_tools.read(cx);
                    tools_state
                        .active_canvas_selection_gesture(&binding)
                        .is_some()
                        || tools_state.has_active_scrollbar_drag(&binding)
                };
                if !active_drag {
                    return;
                }
                handle_mouse_up(&pointer, &drag_up_tools, &drag_up_view, event, window, cx);
            });
        },
    )
    .size_full();

    let down_snapshot = snapshot.clone();
    let down_view_binding = view_binding.clone();
    let down_bounds = pointer_bounds.clone();
    let down_metrics = metrics.clone();
    let down_tools = tools.clone();
    let down_input_handler = input_handler.clone();
    let down_view = view.clone();
    let drop_view = view.clone();
    let drop_binding = view_binding.clone();
    let drop_session_id = snapshot
        .as_ref()
        .map(|snapshot| snapshot.session_id.clone());
    let drop_input_handler = input_handler.clone();
    let drop_tools = tools.clone();
    let text_selection_cursor = snapshot
        .as_ref()
        .is_some_and(|snapshot| snapshot.modes.mouse_tracking == MouseTrackingMode::None);
    let mut element = div()
        .size_full()
        .when(text_selection_cursor, |element| {
            element.cursor(CursorStyle::IBeam)
        })
        .drag_over::<ExternalPaths>(move |style, paths, _, _| {
            if paths.paths().is_empty() {
                style
            } else {
                style.shadow(vec![
                    BoxShadow::new(px(0.0), px(0.0), theme.accent)
                        .spread_radius(px(1.0))
                        .inset(),
                ])
            }
        })
        .on_drop::<ExternalPaths>(move |paths, window, cx| {
            if paths.paths().is_empty() {
                return;
            }
            let result = match (on_external_files_dropped.as_ref(), drop_binding.as_ref()) {
                (Some(handler), Some(binding))
                    if drop_session_id.as_ref() == Some(&binding.session_id) =>
                {
                    match handler {
                        ExternalFileDropHandler::Local(dialect) => drop_input_handler
                            .as_ref()
                            .ok_or(external_files::ExternalFileDropError::Unavailable)
                            .and_then(|input| {
                                let focused = drop_view.update(cx, |root, cx| {
                                    root.focus_terminal_canvas_target(
                                        binding,
                                        input.clone(),
                                        drop_tools.clone(),
                                        window,
                                        cx,
                                    )
                                });
                                if !focused {
                                    return Err(external_files::ExternalFileDropError::Unavailable);
                                }
                                external_files::paste_external_files(
                                    paths, *dialect, binding, input, cx,
                                )
                            }),
                        ExternalFileDropHandler::Remote(callback) => {
                            callback(paths, binding, window, cx);
                            Ok(())
                        }
                    }
                }
                _ => Err(external_files::ExternalFileDropError::Unavailable),
            };
            if let Err(error) = result {
                drop_view.update(cx, |root, cx| root.report_host_status(error.message(), cx));
            }
            cx.stop_propagation();
        })
        .on_any_mouse_down(move |event, window, cx| {
            handle_mouse_down(
                &TerminalPointerContext {
                    view_binding: down_view_binding.as_ref(),
                    snapshot: down_snapshot.as_ref(),
                    bounds: &down_bounds,
                    metrics: &down_metrics,
                    input_handler: down_input_handler.as_ref(),
                },
                &down_tools,
                &down_view,
                right_click_behavior,
                event,
                window,
                cx,
            );
        });

    for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
        let up_snapshot = snapshot.clone();
        let up_view_binding = view_binding.clone();
        let up_bounds = pointer_bounds.clone();
        let up_metrics = metrics.clone();
        let up_tools = tools.clone();
        let up_input_handler = input_handler.clone();
        let up_view = view.clone();
        element = element.on_mouse_up(button, move |event, window, cx| {
            handle_mouse_up(
                &TerminalPointerContext {
                    view_binding: up_view_binding.as_ref(),
                    snapshot: up_snapshot.as_ref(),
                    bounds: &up_bounds,
                    metrics: &up_metrics,
                    input_handler: up_input_handler.as_ref(),
                },
                &up_tools,
                &up_view,
                event,
                window,
                cx,
            );
        });

        let up_snapshot = snapshot.clone();
        let up_view_binding = view_binding.clone();
        let up_bounds = pointer_bounds.clone();
        let up_metrics = metrics.clone();
        let up_tools = tools.clone();
        let up_input_handler = input_handler.clone();
        let up_view = view.clone();
        element = element.on_mouse_up_out(button, move |event, window, cx| {
            handle_mouse_up(
                &TerminalPointerContext {
                    view_binding: up_view_binding.as_ref(),
                    snapshot: up_snapshot.as_ref(),
                    bounds: &up_bounds,
                    metrics: &up_metrics,
                    input_handler: up_input_handler.as_ref(),
                },
                &up_tools,
                &up_view,
                event,
                window,
                cx,
            );
        });
    }

    let wheel_snapshot = snapshot.clone();
    let wheel_bounds = pointer_bounds.clone();
    let wheel_metrics = metrics.clone();
    let wheel_input_handler = input_handler.clone();
    let wheel_view_binding = view_binding.clone();
    let wheel_view = view.clone();
    element = element.on_scroll(move |event: &ScrollEvent, window, cx| {
        let (Some(snapshot), Some(bounds)) =
            (wheel_snapshot.as_ref(), cached_canvas_bounds(&wheel_bounds))
        else {
            return;
        };
        let binding = wheel_view_binding.as_ref().or_else(|| {
            wheel_input_handler
                .as_ref()
                .map(|handler| handler.read(cx).binding())
        });
        let Some(binding) = binding.cloned() else {
            return;
        };
        let cell = pointer_cell(
            snapshot,
            bounds,
            &wheel_metrics,
            event.position,
            wheel_metrics.cell_width(window),
        )
        .map(|cell| (cell.column, cell.row));
        let request = crate::root::terminal_wheel::TerminalWheelRequest {
            binding,
            snapshot_session_id: snapshot.session_id.clone(),
            snapshot_size: snapshot.size,
            delta: event.delta,
            phase: event.touch_phase,
            line_height: px(wheel_metrics.line_height),
            shift: event.modifiers.shift,
            modifiers: InputModifiers {
                shift: event.modifiers.shift,
                alt: event.modifiers.alt,
                control: event.modifiers.control,
                super_key: event.modifiers.platform,
            },
            mouse_tracking: snapshot.modes.mouse_tracking,
            alternate_screen: snapshot.modes.alternate_screen,
            alternate_scroll: snapshot.modes.alternate_scroll,
            application_cursor: snapshot.modes.application_cursor,
            screen_epoch: snapshot.modes.screen_epoch,
            conpty_mouse_recovery: snapshot.modes.conpty_mouse_recovery,
            sgr_mouse: snapshot.modes.sgr_mouse,
            kitty_keyboard_flags: snapshot.modes.kitty_keyboard_flags,
            cell,
        };
        let handled = wheel_view.update(cx, |root, cx| {
            crate::root::terminal_wheel::handle(root, request, cx)
        });
        if handled {
            // Canvas owns wheel routing even for sub-line deltas or alt-screen no-ops; ancestors
            // must not turn a terminal gesture into workbench navigation.
            cx.stop_propagation();
        }
    });

    let move_snapshot = snapshot;
    let move_view_binding = view_binding;
    let move_bounds = pointer_bounds;
    let move_metrics = metrics;
    let move_tools = tools.clone();
    let move_input_handler = input_handler;
    let move_view = view.clone();
    let move_window_tools = tools.clone();
    let menu_snapshot = move_snapshot.clone();
    let menu_input_handler = move_input_handler.clone();
    let menu_view_binding = move_view_binding.clone();
    let menu_tools = move_tools.clone();
    let menu_root = view.clone();
    element = element.on_mouse_move(move |event, window, cx| {
        handle_mouse_move(
            &TerminalPointerContext {
                view_binding: move_view_binding.as_ref(),
                snapshot: move_snapshot.as_ref(),
                bounds: &move_bounds,
                metrics: &move_metrics,
                input_handler: move_input_handler.as_ref(),
            },
            &move_window_tools,
            &move_view,
            event,
            window,
            cx,
        );
    });

    let element: AnyElement = if context_menu_should_attach(
        right_click_behavior,
        menu_snapshot
            .as_ref()
            .map(|snapshot| snapshot.modes.mouse_tracking),
        menu_view_binding.is_some(),
    ) {
        if let (Some(snapshot), Some(binding)) = (menu_snapshot, menu_view_binding) {
            let session_id = snapshot.session_id.clone();
            let snapshot_has_selection = snapshot.selection.is_some();
            element
                .id(format!("terminal-context-menu-{}", session_id.as_str()))
                .context_menu(move |menu, _, cx| {
                    let has_selection = snapshot_has_selection
                        || menu_tools.read(cx).has_active_selection_gesture(&binding)
                        || menu_root.read(cx).terminal_selection_may_be_present(
                            &binding,
                            &menu_tools,
                            cx,
                        );
                    build_terminal_context_menu(
                        menu,
                        menu_root.clone(),
                        menu_input_handler.clone(),
                        menu_tools.clone(),
                        binding.clone(),
                        has_selection,
                        cx,
                    )
                })
                .child(canvas)
                .into_any_element()
        } else {
            element.child(canvas).into_any_element()
        }
    } else {
        element.child(canvas).into_any_element()
    };
    element
}

fn right_click_action(behavior: TerminalRightClickBehavior) -> TerminalRightClickAction {
    match behavior {
        TerminalRightClickBehavior::None => TerminalRightClickAction::FocusOnly,
        TerminalRightClickBehavior::Paste => TerminalRightClickAction::Paste,
        TerminalRightClickBehavior::Menu => TerminalRightClickAction::Menu,
    }
}

fn mouse_down_should_focus_target(
    button: MouseButton,
    mouse_tracking: bool,
    right_click_action: TerminalRightClickAction,
) -> bool {
    if mouse_tracking {
        return terminal_mouse_button(button).is_some();
    }
    match button {
        MouseButton::Left => true,
        MouseButton::Right => right_click_action != TerminalRightClickAction::Menu,
        MouseButton::Middle | MouseButton::Navigate(_) => false,
    }
}

fn pointer_binding(pointer: &TerminalPointerContext<'_>, cx: &App) -> Option<UiSessionBinding> {
    let handler_binding = pointer
        .input_handler
        .map(|handler| handler.read(cx).binding());
    match (pointer.view_binding, handler_binding) {
        (Some(view_binding), Some(handler_binding)) if view_binding == handler_binding => {
            Some(view_binding.clone())
        }
        (Some(_), Some(_)) => None,
        (Some(view_binding), None) => Some(view_binding.clone()),
        (None, Some(handler_binding)) => Some(handler_binding.clone()),
        (None, None) => None,
    }
}

fn context_menu_should_attach(
    behavior: TerminalRightClickBehavior,
    mouse_tracking: Option<MouseTrackingMode>,
    has_view_binding: bool,
) -> bool {
    behavior == TerminalRightClickBehavior::Menu
        && has_view_binding
        && mouse_tracking == Some(MouseTrackingMode::None)
}

fn cached_canvas_bounds(bounds: &Arc<Mutex<Option<Bounds<Pixels>>>>) -> Option<Bounds<Pixels>> {
    bounds.lock().ok().and_then(|bounds| *bounds)
}

fn pointer_cell(
    snapshot: &RenderSnapshot,
    bounds: Bounds<Pixels>,
    metrics: &TerminalMetrics,
    position: Point<Pixels>,
    cell_width: Pixels,
) -> Option<ViewportCell> {
    canvas_pointer_to_cell(
        &snapshot.rows,
        snapshot.size.columns(),
        bounds,
        metrics,
        position,
        cell_width,
    )
}

fn pointer_cell_and_side(
    snapshot: &RenderSnapshot,
    bounds: Bounds<Pixels>,
    metrics: &TerminalMetrics,
    position: Point<Pixels>,
    cell_width: Pixels,
) -> Option<(ViewportCell, TerminalSelectionSide)> {
    canvas_pointer_to_cell_and_side(
        &snapshot.rows,
        snapshot.size.columns(),
        bounds,
        metrics,
        position,
        cell_width,
    )
}

fn terminal_scroll_control_layout(
    bounds: Bounds<Pixels>,
    snapshot: &RenderSnapshot,
    metrics: &TerminalMetrics,
) -> Option<TerminalScrollControlLayout> {
    let track_top = bounds.origin.y.as_f32() + metrics.inset;
    let track_height = bounds.size.height.as_f32() - metrics.inset * 2.0;
    let geometry = terminal_scrollbar_geometry(
        track_top,
        track_height,
        snapshot.size.rows(),
        snapshot.history_size,
        snapshot.scrollback_offset,
    )?;
    let track_width = px(4.0);
    let track_x = bounds.origin.x + bounds.size.width - px(6.0);
    let track = gpui_kit::bounds(
        point(track_x, px(geometry.track_top)),
        size(track_width, px(geometry.track_height)),
    );
    let thumb = gpui_kit::bounds(
        point(track_x, px(geometry.thumb_top)),
        size(track_width, px(geometry.thumb_height)),
    );
    let return_button =
        (snapshot.scrollback_offset > 0 && geometry.track_height >= 42.0).then(|| {
            gpui_kit::bounds(
                point(
                    track_x - px(29.0),
                    px(geometry.track_top + geometry.track_height - 32.0),
                ),
                size(px(24.0), px(24.0)),
            )
        });
    Some(TerminalScrollControlLayout {
        track,
        thumb,
        return_button,
        max_offset: geometry.max_offset,
        thumb_travel: geometry.track_height - geometry.thumb_height,
    })
}

fn scroll_control_hit(
    layout: TerminalScrollControlLayout,
    position: Point<Pixels>,
) -> Option<TerminalScrollControlHit> {
    if layout
        .return_button
        .is_some_and(|button| point_in_bounds(button, position))
    {
        return Some(TerminalScrollControlHit::ReturnToBottom);
    }
    if point_in_bounds(
        gpui_kit::bounds(
            point(layout.track.origin.x - px(5.0), layout.track.origin.y),
            size(layout.track.size.width + px(10.0), layout.track.size.height),
        ),
        position,
    ) {
        return Some(if point_in_bounds(layout.thumb, position) {
            TerminalScrollControlHit::Thumb
        } else {
            TerminalScrollControlHit::Track
        });
    }
    None
}

/// GPUI Bounds containment in global logical coordinates shared by the painted controls and handlers.
fn point_in_bounds(bounds: Bounds<Pixels>, position: Point<Pixels>) -> bool {
    position.x >= bounds.origin.x
        && position.y >= bounds.origin.y
        && position.x <= bounds.origin.x + bounds.size.width
        && position.y <= bounds.origin.y + bounds.size.height
}

fn selection_edge_direction(
    bounds: Bounds<Pixels>,
    metrics: &TerminalMetrics,
    position: Point<Pixels>,
) -> i8 {
    let top = bounds.origin.y.as_f32() + metrics.inset;
    let bottom = bounds.origin.y.as_f32() + bounds.size.height.as_f32() - metrics.inset;
    if !top.is_finite() || !bottom.is_finite() || top >= bottom {
        return 0;
    }
    if position.y.as_f32() < top {
        -1
    } else if position.y.as_f32() >= bottom {
        1
    } else {
        0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TerminalScrollControlHit {
    Thumb,
    Track,
    ReturnToBottom,
}

fn selection_kind_for_gesture(click_count: usize, alt: bool) -> Option<TerminalSelectionKind> {
    if alt {
        Some(TerminalSelectionKind::Block)
    } else if click_count == 0 {
        None
    } else {
        Some(match (click_count - 1) % 3 {
            0 => TerminalSelectionKind::Character,
            1 => TerminalSelectionKind::Word,
            _ => TerminalSelectionKind::Line,
        })
    }
}

fn scrollbar_offset_for_track_click(
    layout: TerminalScrollControlLayout,
    pointer_y: f32,
) -> Option<usize> {
    if !pointer_y.is_finite() || layout.max_offset == 0 || layout.thumb_travel <= 0.0 {
        return None;
    }
    let thumb_top =
        (pointer_y - layout.track.origin.y.as_f32() - layout.thumb.size.height.as_f32() / 2.0)
            .clamp(0.0, layout.thumb_travel);
    let bottom_distance = (f64::from(thumb_top) * layout.max_offset as f64
        / f64::from(layout.thumb_travel))
    .round()
    .clamp(0.0, layout.max_offset as f64) as usize;
    Some(layout.max_offset.saturating_sub(bottom_distance))
}

fn terminal_mouse_button(button: MouseButton) -> Option<TerminalMouseButton> {
    match button {
        MouseButton::Left => Some(TerminalMouseButton::Left),
        MouseButton::Middle => Some(TerminalMouseButton::Middle),
        MouseButton::Right => Some(TerminalMouseButton::Right),
        MouseButton::Navigate(_) => None,
    }
}

fn emit_bound_mouse_event(
    pointer: &TerminalPointerContext<'_>,
    button: TerminalMouseButton,
    action: TerminalMouseAction,
    button_down: bool,
    cell: ViewportCell,
    modifiers: gpui_kit::Modifiers,
    cx: &mut App,
) {
    let (Some(input_handler), Some(snapshot)) = (pointer.input_handler, pointer.snapshot) else {
        return;
    };
    if input_handler.read(cx).binding().session_id != snapshot.session_id {
        return;
    }

    let event = TerminalInputEvent::Mouse(TerminalMouseEvent {
        button,
        action,
        button_down,
        column: cell.column,
        row: cell.row,
        modifiers: InputModifiers {
            shift: modifiers.shift,
            alt: modifiers.alt,
            control: modifiers.control,
            super_key: modifiers.platform,
        },
    });
    let _ = input_handler.update(cx, |handler, cx| handler.emit_input_event(event, cx));
}

fn handle_mouse_down(
    pointer: &TerminalPointerContext<'_>,
    tools: &Entity<TerminalToolsView>,
    view: &Entity<RootView>,
    right_click_behavior: TerminalRightClickBehavior,
    event: &MouseDownEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let TerminalPointerContext {
        snapshot,
        bounds,
        metrics,
        input_handler,
        ..
    } = *pointer;
    let Some(snapshot) = snapshot else {
        tools.update(cx, |tools, tools_cx| {
            tools.cancel_canvas_selection_gesture(tools_cx)
        });
        return;
    };
    let binding =
        pointer_binding(pointer, cx).filter(|binding| binding.session_id == snapshot.session_id);
    tools.update(cx, |tools, tools_cx| {
        tools.cancel_canvas_interaction_for_other_binding(binding.as_ref(), tools_cx)
    });

    if event.button == MouseButton::Left
        && let (Some(binding), Some(bounds)) = (binding.as_ref(), cached_canvas_bounds(bounds))
        && let Some(layout) = terminal_scroll_control_layout(bounds, snapshot, metrics)
        && let Some(hit) = scroll_control_hit(layout, event.position)
    {
        match hit {
            TerminalScrollControlHit::ReturnToBottom => {
                let _ = view.update(cx, |root, cx| {
                    root.handle_terminal_viewport_scroll(binding.clone(), 0, cx)
                });
            }
            TerminalScrollControlHit::Thumb => {
                let _ = tools.update(cx, |tools, _| {
                    tools.begin_terminal_scrollbar_drag(
                        binding.clone(),
                        event.position.y.as_f32(),
                        snapshot.scrollback_offset,
                        layout.max_offset,
                        layout.thumb_travel,
                    )
                });
            }
            TerminalScrollControlHit::Track => {
                if let Some(offset) =
                    scrollbar_offset_for_track_click(layout, event.position.y.as_f32())
                {
                    let _ = view.update(cx, |root, cx| {
                        root.handle_terminal_viewport_scroll(binding.clone(), offset, cx)
                    });
                }
            }
        }
        cx.stop_propagation();
        return;
    }

    let click_action = right_click_action(right_click_behavior);
    let shift_forces_local_selection = event.button == MouseButton::Left && event.modifiers.shift;
    if input_handler.is_none()
        && (event.button == MouseButton::Left
            || (event.button == MouseButton::Right
                && click_action == TerminalRightClickAction::Menu))
    {
        let Some(binding) = binding.as_ref() else {
            cx.stop_propagation();
            return;
        };
        let focused = view.update(cx, |root, cx| {
            root.focus_terminal_history_target(binding, window, cx)
        });
        if !focused {
            cx.stop_propagation();
            return;
        }
    }
    if mouse_down_should_focus_target(
        event.button,
        snapshot.modes.mouse_tracking != MouseTrackingMode::None,
        click_action,
    ) && let Some(input_handler) = input_handler
    {
        let handler_binding = input_handler.read(cx).binding().clone();
        if binding.as_ref() != Some(&handler_binding) {
            cx.stop_propagation();
            return;
        }
        let focused = view.update(cx, |root, cx| {
            root.focus_terminal_canvas_target(
                &handler_binding,
                input_handler.clone(),
                tools.clone(),
                window,
                cx,
            )
        });
        if !focused {
            cx.stop_propagation();
            return;
        }
    }
    if snapshot.modes.mouse_tracking != MouseTrackingMode::None && !shift_forces_local_selection {
        tools.update(cx, |tools, tools_cx| {
            tools.cancel_canvas_selection_gesture(tools_cx)
        });
        let Some(button) = terminal_mouse_button(event.button) else {
            return;
        };
        let (Some(bounds), cell_width) = (cached_canvas_bounds(bounds), metrics.cell_width(window))
        else {
            return;
        };
        let Some(cell) = pointer_cell(snapshot, bounds, metrics, event.position, cell_width) else {
            return;
        };
        emit_bound_mouse_event(
            pointer,
            button,
            TerminalMouseAction::Press,
            true,
            cell,
            event.modifiers,
            cx,
        );
        cx.stop_propagation();
        return;
    }

    if event.button == MouseButton::Right {
        tools.update(cx, |tools, tools_cx| {
            tools.cancel_canvas_selection_gesture(tools_cx)
        });
        let action = click_action;
        let handled = binding.as_ref().is_some_and(|binding| {
            let handler_binding_matches = input_handler
                .is_none_or(|input_handler| input_handler.read(cx).binding() == binding);
            handler_binding_matches
                && view.update(cx, |root, cx| {
                    root.handle_terminal_canvas_right_click(
                        binding.clone(),
                        input_handler.cloned(),
                        tools.clone(),
                        action,
                        window,
                        cx,
                    )
                })
        });
        if action != TerminalRightClickAction::Menu || !handled {
            cx.stop_propagation();
        }
        return;
    }

    if event.button != MouseButton::Left {
        tools.update(cx, |tools, tools_cx| {
            tools.cancel_canvas_selection_gesture(tools_cx)
        });
        return;
    }
    let Some(binding) = binding else {
        tools.update(cx, |tools, tools_cx| {
            tools.cancel_canvas_selection_gesture(tools_cx)
        });
        cx.stop_propagation();
        return;
    };
    let Some(selection_kind) = selection_kind_for_gesture(event.click_count, event.modifiers.alt)
    else {
        tools.update(cx, |tools, tools_cx| {
            tools.cancel_canvas_selection_gesture(tools_cx)
        });
        cx.stop_propagation();
        return;
    };
    let (Some(bounds), cell_width) = (cached_canvas_bounds(bounds), metrics.cell_width(window))
    else {
        return;
    };
    let Some((cell, side)) =
        pointer_cell_and_side(snapshot, bounds, metrics, event.position, cell_width)
    else {
        return;
    };
    let Some((start, viewport)) =
        terminal_point_and_viewport_from_cell_with_side(snapshot, cell, Some(side))
    else {
        return;
    };
    let plain_single_left_click = event.button == MouseButton::Left
        && selection_kind == TerminalSelectionKind::Character
        && !event.modifiers.alt
        && !event.modifiers.shift
        && !event.modifiers.control
        && !event.modifiers.platform;
    let clear_selection_on_click = should_defer_selection_clear_on_mouse_down(
        plain_single_left_click,
        snapshot.selection.is_some(),
    );
    let _ = tools.update(cx, |tools, tools_cx| {
        tools.begin_canvas_selection_gesture(
            binding,
            start,
            cell,
            selection_kind,
            snapshot.revision,
            viewport,
            event.modifiers.secondary(tools_cx),
            clear_selection_on_click,
            tools_cx,
        )
    });
    cx.stop_propagation();
}

fn handle_mouse_up(
    pointer: &TerminalPointerContext<'_>,
    tools: &Entity<TerminalToolsView>,
    view: &Entity<RootView>,
    event: &MouseUpEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let TerminalPointerContext {
        snapshot,
        bounds,
        metrics,
        ..
    } = *pointer;
    let Some(snapshot) = snapshot else {
        tools.update(cx, |tools, tools_cx| {
            tools.cancel_canvas_selection_gesture(tools_cx)
        });
        return;
    };
    let Some(binding) =
        pointer_binding(pointer, cx).filter(|binding| binding.session_id == snapshot.session_id)
    else {
        tools.update(cx, |tools, tools_cx| {
            tools.cancel_canvas_selection_gesture(tools_cx)
        });
        return;
    };
    tools.update(cx, |tools, tools_cx| {
        tools.cancel_canvas_interaction_for_other_binding(Some(&binding), tools_cx)
    });

    if event.button == MouseButton::Left
        && let Some(offset) = tools
            .read(cx)
            .update_terminal_scrollbar_drag(&binding, event.position.y.as_f32())
    {
        let _ = view.update(cx, |root, cx| {
            root.handle_terminal_viewport_scroll(binding.clone(), offset, cx)
        });
        tools.update(cx, |tools, _| {
            tools.finish_terminal_scrollbar_drag(&binding)
        });
        cx.stop_propagation();
        return;
    }

    if event.button == MouseButton::Left
        && let Some(token) = tools.read(cx).active_canvas_selection_gesture(&binding)
    {
        let Some(bounds) = cached_canvas_bounds(bounds) else {
            tools.update(cx, |tools, tools_cx| {
                tools.cancel_canvas_selection_gesture(tools_cx)
            });
            return;
        };
        let cell_width = metrics.cell_width(window);
        let plain_unmodified_release = event.click_count % 3 == 1
            && !event.modifiers.shift
            && !event.modifiers.control
            && !event.modifiers.alt
            && !event.modifiers.platform;
        let completed = view.update(cx, |root, cx| {
            let Some(snapshot) = root.terminal_snapshot_for_binding(&binding).cloned() else {
                tools.update(cx, |tools, tools_cx| {
                    tools.cancel_canvas_selection_gesture(tools_cx)
                });
                return None;
            };
            let Some((cell, side)) =
                pointer_cell_and_side(&snapshot, bounds, metrics, event.position, cell_width)
            else {
                tools.update(cx, |tools, tools_cx| {
                    tools.cancel_canvas_selection_gesture(tools_cx)
                });
                return None;
            };
            let pending_scroll = tools
                .read(cx)
                .canvas_selection_gesture_frame(&token)
                .and_then(|frame| frame.pending_scroll);
            if pending_scroll.is_some_and(|pending| !pending.is_acknowledged_by(snapshot.revision))
            {
                tools.update(cx, |tools, tools_cx| {
                    tools.defer_canvas_selection_release(
                        &token,
                        cell,
                        Some(side),
                        plain_unmodified_release,
                        event.modifiers.secondary(tools_cx),
                        event.click_count,
                    )
                });
                return None;
            }
            let Some((end, viewport)) =
                terminal_point_and_viewport_from_cell_with_side(&snapshot, cell, Some(side))
            else {
                tools.update(cx, |tools, tools_cx| {
                    tools.cancel_canvas_selection_gesture(tools_cx)
                });
                return None;
            };
            let completed = tools.update(cx, |tools, cx| {
                tools.finish_canvas_selection_gesture(
                    &token,
                    end,
                    viewport,
                    plain_unmodified_release,
                    cx,
                )
            });
            completed.map(|completed| (completed, snapshot))
        });
        if let Some((completed, snapshot)) = completed
            && completed.selection.is_none()
            && allows_osc8_click(
                completed.open_link_on_click,
                event.modifiers.secondary(cx),
                event.click_count,
            )
            && let Some(link) = link_at_point(&snapshot.rows, completed.start)
        {
            let _ = tools.update(cx, |tools, cx| tools.emit_open_link(link.as_str(), cx));
        }
        cx.stop_propagation();
        return;
    }

    if snapshot.modes.mouse_tracking != MouseTrackingMode::None {
        let Some(button) = terminal_mouse_button(event.button) else {
            return;
        };
        let (Some(bounds), cell_width) = (cached_canvas_bounds(bounds), metrics.cell_width(window))
        else {
            return;
        };
        let Some(cell) = pointer_cell(snapshot, bounds, metrics, event.position, cell_width) else {
            return;
        };
        emit_bound_mouse_event(
            pointer,
            button,
            TerminalMouseAction::Release,
            false,
            cell,
            event.modifiers,
            cx,
        );
    }
}

fn handle_mouse_move(
    pointer: &TerminalPointerContext<'_>,
    tools: &Entity<TerminalToolsView>,
    view: &Entity<RootView>,
    event: &MouseMoveEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let TerminalPointerContext {
        snapshot,
        bounds,
        metrics,
        ..
    } = *pointer;
    let Some(snapshot) = snapshot else { return };
    let binding =
        pointer_binding(pointer, cx).filter(|binding| binding.session_id == snapshot.session_id);
    tools.update(cx, |tools, tools_cx| {
        tools.cancel_canvas_interaction_for_other_binding(binding.as_ref(), tools_cx)
    });
    let Some(binding) = binding else { return };

    if event.pressed_button != Some(MouseButton::Left) {
        let active_gesture = tools.read(cx).active_canvas_selection_gesture(&binding);
        let had_scrollbar_drag = tools.read(cx).has_active_scrollbar_drag(&binding);
        let release_is_waiting_for_scroll = active_gesture.as_ref().is_some_and(|token| {
            tools
                .read(cx)
                .canvas_selection_gesture_frame(token)
                .is_some_and(|frame| frame.pending_release.is_some())
        });
        let cancelled_selection = active_gesture.is_some() && !release_is_waiting_for_scroll;
        if cancelled_selection {
            tools.update(cx, |tools, tools_cx| {
                tools.cancel_canvas_selection_gesture(tools_cx)
            });
        }
        tools.update(cx, |tools, _| {
            tools.finish_terminal_scrollbar_drag(&binding)
        });
        if (cancelled_selection || had_scrollbar_drag)
            && cached_canvas_bounds(bounds)
                .is_none_or(|canvas_bounds| !point_in_bounds(canvas_bounds, event.position))
        {
            return;
        }
    }

    if let Some(offset) = tools
        .read(cx)
        .update_terminal_scrollbar_drag(&binding, event.position.y.as_f32())
    {
        let _ = view.update(cx, |root, cx| {
            root.handle_terminal_viewport_scroll(binding.clone(), offset, cx)
        });
        cx.stop_propagation();
        return;
    }

    if let Some(token) = tools.read(cx).active_canvas_selection_gesture(&binding) {
        if tools
            .read(cx)
            .canvas_selection_gesture_frame(&token)
            .is_some_and(|frame| frame.pending_release.is_some())
        {
            cx.stop_propagation();
            return;
        }
        let Some(bounds) = cached_canvas_bounds(bounds) else {
            tools.update(cx, |tools, tools_cx| {
                tools.cancel_canvas_selection_gesture(tools_cx)
            });
            return;
        };
        let cell_width = metrics.cell_width(window);
        let now = Instant::now();
        let should_schedule = view.update(cx, |root, cx| {
            let Some(snapshot) = root.terminal_snapshot_for_binding(&binding).cloned() else {
                tools.update(cx, |tools, tools_cx| {
                    tools.cancel_canvas_selection_gesture(tools_cx)
                });
                return false;
            };
            let Some((cell, side)) =
                pointer_cell_and_side(&snapshot, bounds, metrics, event.position, cell_width)
            else {
                tools.update(cx, |tools, tools_cx| {
                    tools.cancel_canvas_selection_gesture(tools_cx)
                });
                return false;
            };
            let edge_direction = selection_edge_direction(bounds, metrics, event.position);
            let pending_scroll = tools
                .read(cx)
                .canvas_selection_gesture_frame(&token)
                .and_then(|frame| frame.pending_scroll);
            let scroll_unresolved = pending_scroll
                .is_some_and(|pending| !pending.is_acknowledged_by(snapshot.revision));
            if scroll_unresolved
                && pending_scroll.is_some_and(|pending| {
                    now.saturating_duration_since(pending.requested_at)
                        >= SELECTION_SCROLL_ACK_TIMEOUT
                })
            {
                tools.update(cx, |tools, tools_cx| {
                    tools.cancel_canvas_selection_gesture(tools_cx)
                });
                return false;
            }
            tools.update(cx, |tools, cx| {
                let pointer_updated = if scroll_unresolved {
                    tools.update_canvas_selection_pointer(&token, cell, Some(side), edge_direction)
                } else {
                    if pending_scroll.is_some() {
                        tools.clear_canvas_pending_scroll(&token);
                    }
                    if let Some((end, viewport)) =
                        terminal_point_and_viewport_from_cell_with_side(&snapshot, cell, Some(side))
                    {
                        tools.update_canvas_selection_gesture(
                            &token,
                            end,
                            cell,
                            edge_direction,
                            viewport,
                            cx,
                        )
                    } else {
                        tools.cancel_canvas_selection_gesture(cx);
                        false
                    }
                };
                pointer_updated && tools.begin_canvas_autoscroll_schedule(&token)
            })
        });
        if should_schedule {
            schedule_selection_autoscroll(view.clone(), tools.clone(), token, window);
        }
        cx.stop_propagation();
        return;
    }

    if snapshot.modes.mouse_tracking == MouseTrackingMode::None {
        return;
    }
    let Some(bounds) = cached_canvas_bounds(bounds) else {
        return;
    };
    let cell_width = metrics.cell_width(window);
    let Some(cell) = pointer_cell(snapshot, bounds, metrics, event.position, cell_width) else {
        return;
    };
    let (button, button_down) = match event.pressed_button {
        Some(button) => {
            let Some(button) = terminal_mouse_button(button) else {
                return;
            };
            (button, true)
        }
        None => (TerminalMouseButton::Left, false),
    };
    emit_bound_mouse_event(
        pointer,
        button,
        TerminalMouseAction::Move,
        button_down,
        cell,
        event.modifiers,
        cx,
    );
}

fn schedule_selection_autoscroll(
    view: Entity<RootView>,
    tools: Entity<TerminalToolsView>,
    token: TerminalSelectionGestureToken,
    window: &mut Window,
) {
    window.on_next_frame(move |window, app| {
        run_selection_autoscroll_frame(view, tools, token, window, app);
    });
}

fn run_selection_autoscroll_frame(
    view: Entity<RootView>,
    tools: Entity<TerminalToolsView>,
    token: TerminalSelectionGestureToken,
    window: &mut Window,
    app: &mut App,
) {
    if !window.is_window_active() {
        tools.update(app, |tools, tools_cx| {
            tools.cancel_canvas_selection_gesture_if(token.gesture_id(), tools_cx);
        });
        return;
    }
    let continue_scheduling = view.update(app, |root, cx| {
        let Some(frame) = tools.read(cx).canvas_selection_gesture_frame(&token) else {
            tools.update(cx, |tools, _| {
                tools.finish_canvas_autoscroll_schedule(&token)
            });
            return false;
        };
        if frame.edge_direction == 0 && frame.pending_scroll.is_none() {
            tools.update(cx, |tools, _| {
                tools.finish_canvas_autoscroll_schedule(&token)
            });
            return false;
        }
        let Some(snapshot) = root.terminal_snapshot_for_binding(token.binding()).cloned() else {
            tools.update(cx, |tools, tools_cx| {
                tools.cancel_canvas_selection_gesture(tools_cx)
            });
            return false;
        };
        let now = Instant::now();
        if let Some(pending) = frame.pending_scroll {
            if !pending.is_acknowledged_by(snapshot.revision) {
                if now.saturating_duration_since(pending.requested_at)
                    >= SELECTION_SCROLL_ACK_TIMEOUT
                {
                    tools.update(cx, |tools, tools_cx| {
                        tools.cancel_canvas_selection_gesture(tools_cx)
                    });
                    return false;
                }
                return true;
            }
            tools.update(cx, |tools, _| tools.clear_canvas_pending_scroll(&token));
        }
        if let Some(release) = frame.pending_release {
            let Some((end, viewport)) = terminal_point_and_viewport_from_cell_with_side(
                &snapshot,
                release.cell,
                release.side,
            ) else {
                tools.update(cx, |tools, tools_cx| {
                    tools.cancel_canvas_selection_gesture(tools_cx)
                });
                return false;
            };
            let completed = tools.update(cx, |tools, cx| {
                tools.finish_canvas_selection_gesture(
                    &token,
                    end,
                    viewport,
                    release.plain_unmodified_release,
                    cx,
                )
            });
            if let Some(completed) = completed
                && completed.selection.is_none()
                && allows_osc8_click(
                    completed.open_link_on_click,
                    release.modifier_is_held,
                    release.click_count,
                )
                && let Some(link) = link_at_point(&snapshot.rows, completed.start)
            {
                let _ = tools.update(cx, |tools, cx| tools.emit_open_link(link.as_str(), cx));
            }
            return false;
        }
        let Some((end, viewport)) =
            terminal_point_and_viewport_from_cell_with_side(&snapshot, frame.cell, frame.side)
        else {
            tools.update(cx, |tools, tools_cx| {
                tools.cancel_canvas_selection_gesture(tools_cx)
            });
            return false;
        };
        let active = tools.update(cx, |tools, cx| {
            tools.update_canvas_selection_gesture(
                &token,
                end,
                frame.cell,
                frame.edge_direction,
                viewport,
                cx,
            )
        });
        if !active {
            tools.update(cx, |tools, _| {
                tools.finish_canvas_autoscroll_schedule(&token)
            });
            return false;
        }
        if frame.edge_direction == 0 {
            tools.update(cx, |tools, _| {
                tools.finish_canvas_autoscroll_schedule(&token)
            });
            return false;
        }
        if !tools.update(cx, |tools, _| {
            tools.should_autoscroll_canvas_gesture(&token, now)
        }) {
            return true;
        }
        let offset = if frame.edge_direction < 0 {
            snapshot
                .scrollback_offset
                .saturating_add(1)
                .min(snapshot.history_size)
        } else {
            snapshot.scrollback_offset.saturating_sub(1)
        };
        if offset == snapshot.scrollback_offset {
            tools.update(cx, |tools, _| {
                tools.finish_canvas_autoscroll_schedule(&token)
            });
            return false;
        }
        let request_id = tools.update(cx, |tools, _| {
            tools.register_canvas_selection_scroll(token.binding(), token.gesture_id(), offset, now)
        });
        let Some(request_id) = request_id else {
            tools.update(cx, |tools, tools_cx| {
                tools.cancel_canvas_selection_gesture(tools_cx)
            });
            return false;
        };
        if !root.handle_terminal_selection_scroll(
            token.binding().clone(),
            offset,
            token.gesture_id(),
            request_id,
            cx,
        ) {
            tools.update(cx, |tools, tools_cx| {
                tools.cancel_canvas_selection_gesture(tools_cx)
            });
            return false;
        }
        true
    });
    if continue_scheduling {
        schedule_selection_autoscroll(view, tools, token, window);
    }
}

fn collect_overlay_backgrounds(
    spans: &[CellOverlaySpan],
    row_origin: Point<Pixels>,
    grid: &TerminalPaintGrid<'_>,
    palette: &TerminalPalette,
    backgrounds: &mut Vec<(Bounds<Pixels>, Hsla)>,
) {
    let TerminalPaintGrid {
        canvas_bounds,
        cell_width,
        line_height,
        inset,
        ..
    } = *grid;
    let right_edge = canvas_bounds.origin.x + canvas_bounds.size.width - inset;
    let bottom_edge = canvas_bounds.origin.y + canvas_bounds.size.height - inset;
    let mut spans = spans.to_vec();
    spans.sort_by_key(|span| (span.kind, style_sort_key(span.style)));
    for span in spans {
        if span.kind == TerminalOverlayKind::Selection {
            continue;
        }
        let background = match span.style {
            Some(style) => style.background,
            None => highlight_colors(span.kind, palette).map(|(_, background)| background),
        };
        let Some(background) = background else {
            continue;
        };
        let x = row_origin.x + cell_width * usize::from(span.start_column);
        let right = (row_origin.x + cell_width * usize::from(span.end_column)).min(right_edge);
        let bottom = (row_origin.y + line_height).min(bottom_edge);
        if right <= x || bottom <= row_origin.y {
            continue;
        }
        backgrounds.push((
            gpui_kit::bounds(
                point(x, row_origin.y),
                size(right - x, bottom - row_origin.y),
            ),
            terminal_rgb(background),
        ));
    }
}

fn collect_terminal_background(
    run: &TerminalRun,
    viewport_row: u16,
    visible_columns: u16,
    grid: &TerminalPaintGrid<'_>,
    palette: &TerminalPalette,
    backgrounds: &mut Vec<(Bounds<Pixels>, Hsla)>,
) {
    if run.start_column >= visible_columns {
        return;
    }
    let inverse = run.style.attributes.inverse;
    let background = if inverse {
        run.style.foreground
    } else {
        run.style.background
    };
    if !inverse && background == TerminalColor::DefaultBackground {
        return;
    }
    let columns = run.start_column..run.end_column.min(visible_columns);
    if let Some(clip) = cell_clip(grid, viewport_row, columns) {
        backgrounds.push((clip, terminal_rgb(palette.resolve(background))));
    }
}

fn glyph_clip_columns(
    row: &TerminalRow,
    glyph: &str,
    glyph_columns: Range<u16>,
    visible_glyph_columns: Range<u16>,
    viewport_columns: u16,
) -> Range<u16> {
    let single_cell = glyph_columns.end == glyph_columns.start.saturating_add(1);
    if glyph.is_ascii()
        || !single_cell
        || visible_glyph_columns != glyph_columns
        || glyph_columns.end >= viewport_columns
        || !terminal_cell_is_blank(row, glyph_columns.end)
    {
        return visible_glyph_columns;
    }
    visible_glyph_columns.start
        ..visible_glyph_columns
            .end
            .saturating_add(1)
            .min(viewport_columns)
}

fn terminal_cell_is_blank(row: &TerminalRow, column: u16) -> bool {
    let run_index = row.runs.partition_point(|run| run.end_column <= column);
    let Some(run) = row.runs.get(run_index) else {
        return false;
    };
    if !(run.start_column..run.end_column).contains(&column) {
        return false;
    }
    let span_index = run
        .cell_spans
        .partition_point(|span| span.column_range.end <= column);
    let Some(span) = run.cell_spans.get(span_index) else {
        return false;
    };
    span.column_range.start == column
        && span.column_range.end == column.saturating_add(1)
        && run.text.as_bytes().get(span.byte_range.clone()) == Some(b" ")
}

fn is_private_use_icon(glyph: &str) -> bool {
    let mut chars = glyph.chars();
    let Some(ch) = chars.next() else {
        return false;
    };
    if chars.next().is_some() {
        return false;
    }
    let code = ch as u32;
    let in_private_use = (0xE000..=0xF8FF).contains(&code)
        || (0xF0000..=0xFFFFD).contains(&code)
        || (0x100000..=0x10FFFD).contains(&code);
    in_private_use && !(0xE0B0..=0xE0D7).contains(&code)
}

fn fit_icon_scale(ink: Bounds<Pixels>, cell_width: Pixels, line_height: Pixels) -> Option<f32> {
    let width = ink.size.width.as_f32();
    let height = ink.size.height.as_f32();
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || !cell_width.as_f32().is_finite()
        || !line_height.as_f32().is_finite()
        || cell_width <= px(0.0)
        || line_height <= px(0.0)
    {
        return None;
    }
    let epsilon = px(0.01);
    if ink.origin.x >= -epsilon
        && ink.origin.y >= -epsilon
        && ink.right() <= cell_width + epsilon
        && ink.bottom() <= line_height + epsilon
    {
        return None;
    }
    let scale = (cell_width.as_f32() / width)
        .min(line_height.as_f32() / height)
        .min(1.0);
    (scale.is_finite() && scale > 0.0).then_some(scale)
}

#[cfg(any(not(target_os = "linux"), test))]
fn fitted_icon_target(
    ink: Bounds<Pixels>,
    scaled_size: gpui_kit::Size<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
) -> Point<Pixels> {
    let center_x = ink.origin.x.as_f32() + ink.size.width.as_f32() * 0.5;
    let center_y = ink.origin.y.as_f32() + ink.size.height.as_f32() * 0.5;
    let left = (center_x - scaled_size.width.as_f32() * 0.5).clamp(
        0.0,
        (cell_width.as_f32() - scaled_size.width.as_f32()).max(0.0),
    );
    let top = (center_y - scaled_size.height.as_f32() * 0.5).clamp(
        0.0,
        (line_height.as_f32() - scaled_size.height.as_f32()).max(0.0),
    );
    point(px(left), px(top))
}

fn single_shaped_glyph(line: &ShapedLine) -> Option<(FontId, GlyphId, Pixels, Point<Pixels>)> {
    let [run] = line.runs.as_slice() else {
        return None;
    };
    let [glyph] = &run.glyphs[..] else {
        return None;
    };
    (!glyph.is_emoji).then_some((run.font_id, glyph.id, line.font_size, glyph.position))
}

fn measure_glyph_ink_bounds(
    window: &mut Window,
    _glyph: &str,
    line: &ShapedLine,
) -> Option<Bounds<Pixels>> {
    let (font_id, glyph_id, font_size, _) = single_shaped_glyph(line)?;
    #[cfg(target_os = "linux")]
    let scale_factor = window.scale_factor();
    let text_system = window.text_system();
    #[cfg(target_os = "linux")]
    let bounds = text_system
        .glyph_ink_bounds(font_id, glyph_id, font_size, scale_factor)
        .ok()?;
    #[cfg(not(target_os = "linux"))]
    let bounds = {
        let _ = glyph_id;
        let ch = _glyph.chars().next()?;
        text_system
            .typographic_bounds(font_id, font_size, ch)
            .ok()?
    };
    let finite = [
        bounds.origin.x,
        bounds.origin.y,
        bounds.size.width,
        bounds.size.height,
    ]
    .iter()
    .all(|value| value.as_f32().is_finite());
    (finite && bounds.size.width > px(0.0) && bounds.size.height > px(0.0)).then_some(bounds)
}

fn shaped_glyph_ink_rect(
    line: &ShapedLine,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> Option<(Bounds<Pixels>, Pixels)> {
    let (_, _, _, position) = single_shaped_glyph(line)?;
    let baseline = (line_height - line.ascent - line.descent) / 2.0 + line.ascent + position.y;
    let ink = Bounds {
        origin: point(
            position.x + bounds.origin.x,
            baseline - bounds.origin.y - bounds.size.height,
        ),
        size: bounds.size,
    };
    Some((ink, baseline))
}

#[cfg(any(target_os = "linux", test))]
fn place_linux_scaled_ink(
    measured: Bounds<Pixels>,
    scale_factor: f32,
    cell_origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    original_center: Point<Pixels>,
) -> Result<(i32, i32, i32, i32), f32> {
    let finite = [
        measured.origin.x,
        measured.origin.y,
        measured.size.width,
        measured.size.height,
    ]
    .iter()
    .all(|value| value.as_f32().is_finite())
        && scale_factor.is_finite();
    if !finite
        || scale_factor <= 0.0
        || measured.size.width <= px(0.0)
        || measured.size.height <= px(0.0)
    {
        return Err(0.0);
    }
    let min_x_dev = (cell_origin.x.as_f32() * scale_factor).ceil() as i32;
    let max_x_dev = ((cell_origin.x.as_f32() + cell_width.as_f32()) * scale_factor).floor() as i32;
    let min_y_dev = (cell_origin.y.as_f32() * scale_factor).ceil() as i32;
    let max_y_dev = ((cell_origin.y.as_f32() + line_height.as_f32()) * scale_factor).floor() as i32;
    let available_width = max_x_dev - min_x_dev;
    let available_height = max_y_dev - min_y_dev;
    if available_width <= 0 || available_height <= 0 {
        return Err(0.0);
    }
    let left_dev = (measured.origin.x.as_f32() * scale_factor).round() as i32;
    let top_dev = (-(measured.origin.y.as_f32() + measured.size.height.as_f32()) * scale_factor)
        .round() as i32;
    let width_dev = (measured.size.width.as_f32() * scale_factor)
        .round()
        .max(1.0) as i32;
    let height_dev = (measured.size.height.as_f32() * scale_factor)
        .round()
        .max(1.0) as i32;
    if width_dev > available_width || height_dev > available_height {
        let ratio = (available_width as f32 / width_dev as f32)
            .min(available_height as f32 / height_dev as f32);
        return Err(if ratio.is_finite() && ratio > 0.0 && ratio < 1.0 {
            ratio
        } else {
            0.0
        });
    }
    let scaled_width = width_dev as f32 / scale_factor;
    let scaled_height = height_dev as f32 / scale_factor;
    let target_left = (original_center.x.as_f32() - scaled_width * 0.5)
        .clamp(0.0, (cell_width.as_f32() - scaled_width).max(0.0));
    let target_top = (original_center.y.as_f32() - scaled_height * 0.5)
        .clamp(0.0, (line_height.as_f32() - scaled_height).max(0.0));
    let desired_baseline_x =
        ((cell_origin.x.as_f32() + target_left) * scale_factor - left_dev as f32).round() as i32;
    let min_baseline_x = min_x_dev - left_dev;
    let max_baseline_x = max_x_dev - left_dev - width_dev;
    let desired_baseline_y =
        ((cell_origin.y.as_f32() + target_top) * scale_factor - top_dev as f32).round() as i32;
    let min_baseline_y = min_y_dev - top_dev;
    let max_baseline_y = max_y_dev - top_dev - height_dev;
    Ok((
        desired_baseline_x.clamp(min_baseline_x, max_baseline_x),
        desired_baseline_y.clamp(min_baseline_y, max_baseline_y),
        width_dev,
        height_dev,
    ))
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn fit_linux_scaled_glyph(
    window: &mut Window,
    glyph: &str,
    text_run: &TextRun,
    font_size: Pixels,
    initial_scale: f32,
    original_ink: Bounds<Pixels>,
    cell_origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
) -> Option<(Point<Pixels>, ShapedLine)> {
    let scale_factor = window.scale_factor();
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return None;
    }
    let original_center = point(
        px(original_ink.origin.x.as_f32() + original_ink.size.width.as_f32() * 0.5),
        px(original_ink.origin.y.as_f32() + original_ink.size.height.as_f32() * 0.5),
    );
    let mut scale = initial_scale;
    for _ in 0..3 {
        let scaled_font_size = px(font_size.as_f32() * scale);
        if !scaled_font_size.as_f32().is_finite() || scaled_font_size <= px(0.0) {
            return None;
        }
        let scaled_line = shape_cached_line(
            window,
            glyph,
            scaled_font_size,
            std::slice::from_ref(text_run),
            None,
        );
        let (font_id, glyph_id, line_font_size, glyph_position) =
            single_shaped_glyph(&scaled_line)?;
        let measured = window
            .text_system()
            .glyph_ink_bounds(font_id, glyph_id, line_font_size, scale_factor)
            .ok()?;
        match place_linux_scaled_ink(
            measured,
            scale_factor,
            cell_origin,
            cell_width,
            line_height,
            original_center,
        ) {
            Ok((baseline_x, baseline_y, _, _)) => {
                let baseline_offset = (line_height - scaled_line.ascent - scaled_line.descent)
                    / 2.0
                    + scaled_line.ascent
                    + glyph_position.y;
                let origin = point(
                    px(baseline_x as f32 / scale_factor) - glyph_position.x,
                    px(baseline_y as f32 / scale_factor) - baseline_offset,
                );
                return Some((origin, scaled_line));
            }
            Err(ratio) if ratio.is_finite() && ratio > 0.0 && ratio < 1.0 => {
                scale *= ratio;
            }
            Err(_) => return None,
        }
    }
    None
}

fn fit_private_use_glyph(
    window: &mut Window,
    glyph: &str,
    text_run: &TextRun,
    line: ShapedLine,
    origin: Point<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
) -> (Point<Pixels>, ShapedLine) {
    let Some(bounds) = measure_glyph_ink_bounds(window, glyph, &line) else {
        return (origin, line);
    };
    let Some((ink, _)) = shaped_glyph_ink_rect(&line, bounds, line_height) else {
        return (origin, line);
    };
    let Some(scale) = fit_icon_scale(ink, cell_width, line_height) else {
        return (origin, line);
    };
    #[cfg(target_os = "linux")]
    {
        fit_linux_scaled_glyph(
            window,
            glyph,
            text_run,
            line.font_size,
            scale,
            ink,
            origin,
            cell_width,
            line_height,
        )
        .unwrap_or((origin, line))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let scaled_font_size = px(line.font_size.as_f32() * scale);
        if !scaled_font_size.as_f32().is_finite() || scaled_font_size <= px(0.0) {
            return (origin, line);
        }
        let scaled_line = shape_cached_line(
            window,
            glyph,
            scaled_font_size,
            std::slice::from_ref(text_run),
            None,
        );
        let Some((_, _, _, scaled_position)) = single_shaped_glyph(&scaled_line) else {
            return (origin, line);
        };
        let scaled_bounds = bounds.map(|value| value * scale);
        let scaled_baseline = (line_height - scaled_line.ascent - scaled_line.descent) / 2.0
            + scaled_line.ascent
            + scaled_position.y;
        let scaled_ink_left = scaled_position.x + scaled_bounds.origin.x;
        let scaled_ink_top = scaled_baseline - scaled_bounds.origin.y - scaled_bounds.size.height;
        let target = fitted_icon_target(ink, scaled_bounds.size, cell_width, line_height);
        (
            origin + point(target.x - scaled_ink_left, target.y - scaled_ink_top),
            scaled_line,
        )
    }
}

fn cell_clip(
    grid: &TerminalPaintGrid<'_>,
    row: u16,
    columns: Range<u16>,
) -> Option<Bounds<Pixels>> {
    let TerminalPaintGrid {
        canvas_bounds,
        metrics,
        cell_width,
        line_height,
        inset,
    } = *grid;
    if columns.end <= columns.start {
        return None;
    }
    let row_origin = metrics.cell_origin(canvas_bounds.origin, row, 0, cell_width);
    let left = metrics
        .cell_origin(canvas_bounds.origin, row, columns.start, cell_width)
        .x
        .max(canvas_bounds.origin.x + inset);
    let right = (metrics
        .cell_origin(canvas_bounds.origin, row, columns.end, cell_width)
        .x)
        .min(canvas_bounds.origin.x + canvas_bounds.size.width - inset);
    let top = row_origin.y.max(canvas_bounds.origin.y + inset);
    let bottom = (row_origin.y + line_height)
        .min(canvas_bounds.origin.y + canvas_bounds.size.height - inset);
    (right > left && bottom > top)
        .then(|| gpui_kit::bounds(point(left, top), size(right - left, bottom - top)))
}

fn shape_cached_line(
    window: &mut Window,
    text: &str,
    font_size: Pixels,
    runs: &[TextRun],
    force_width: Option<Pixels>,
) -> ShapedLine {
    window.text_system().shape_line(
        SharedString::from(Arc::<str>::from(text)),
        font_size,
        runs,
        force_width,
    )
}

fn text_run_for_segment(
    text_style: &TextStyle,
    byte_len: usize,
    terminal_style: dustterm_terminal::snapshot::TerminalStyle,
    paint: Option<CellOverlayPaint>,
    palette: &TerminalPalette,
    selection: TerminalSelectionStyle,
    minimum_contrast: f32,
) -> TextRun {
    let mut run = text_style.to_run(byte_len);
    apply_terminal_style(&mut run, terminal_style, palette);
    if let Some(paint) = paint {
        let effective_foreground = effective_terminal_foreground(terminal_style, palette);
        apply_overlay_paint(&mut run, paint, palette, effective_foreground, selection);
    }
    apply_minimum_contrast(
        &mut run,
        terminal_style,
        paint,
        palette,
        selection,
        minimum_contrast,
    );
    if terminal_style.attributes.hidden {
        hide_text(&mut run);
    }
    run
}

/// Text of the line filter, coloured as in the terminal; the phrase looks like a search result.
pub(crate) fn filtered_text_run(
    text_style: &TextStyle,
    byte_len: usize,
    style: dustterm_terminal::snapshot::TerminalStyle,
    found: bool,
    selected: bool,
    palette: &TerminalPalette,
    minimum_contrast: f32,
) -> TextRun {
    let mut run = text_style.to_run(byte_len);
    apply_terminal_style(&mut run, style, palette);
    if selected && !style.attributes.hidden {
        let background = terminal_rgb(terminal_selection_style(palette).background);
        run.background_color = Some(background);
        run.color = style::readable_foreground(run.color, background, minimum_contrast.max(3.0));
        return run;
    }
    let background = if style.attributes.inverse {
        style.foreground
    } else {
        style.background
    };
    if let Some((foreground, background)) = found
        .then(|| style::highlight_colors(TerminalOverlayKind::ActiveSearch, palette))
        .flatten()
    {
        run.color = terminal_rgb(foreground);
        run.background_color = Some(terminal_rgb(background));
        return run;
    }
    if style.attributes.inverse || background != TerminalColor::DefaultBackground {
        run.background_color = Some(terminal_rgb(palette.resolve(background)));
    }
    run.color = style::readable_foreground(
        run.color,
        terminal_rgb(palette.resolve(background)),
        minimum_contrast.max(1.0),
    );
    if style.attributes.hidden {
        hide_text(&mut run);
    }
    run
}

fn append_text_segment(
    batch: &mut TextBatch,
    segment: &CellTextSegment,
    text_style: &TextStyle,
    terminal_style: dustterm_terminal::snapshot::TerminalStyle,
    palette: &TerminalPalette,
    selection: TerminalSelectionStyle,
    minimum_contrast: f32,
) {
    let length = segment.byte_range.len();
    if batch.last_paint == Some(segment.paint) {
        if let Some(last) = batch.text_runs.last_mut() {
            last.len += length;
        }
    } else {
        batch.text_runs.push(text_run_for_segment(
            text_style,
            length,
            terminal_style,
            segment.paint,
            palette,
            selection,
            minimum_contrast,
        ));
        batch.last_paint = Some(segment.paint);
    }
    batch.byte_range.end = segment.byte_range.end;
    batch.columns.end = segment.column_range.end;
}

fn flush_ascii_batch(
    batch: Option<TextBatch>,
    source: &str,
    viewport_row: u16,
    grid: &TerminalPaintGrid<'_>,
    font_size: Pixels,
    window: &mut Window,
    painted_runs: &mut Vec<PaintedRun>,
) {
    let TerminalPaintGrid {
        canvas_bounds,
        metrics,
        cell_width,
        line_height,
        ..
    } = *grid;
    let Some(batch) = batch else {
        return;
    };
    let Some(clip) = cell_clip(grid, viewport_row, batch.columns.clone()) else {
        return;
    };
    let text = &source[batch.byte_range];
    let mut line = shape_cached_line(window, text, font_size, &batch.text_runs, Some(cell_width));
    if metrics.font_ligatures {
        align_ascii_ligatures(&mut line, cell_width);
    }
    let origin = metrics.cell_origin(
        canvas_bounds.origin,
        viewport_row,
        batch.columns.start,
        cell_width,
    );
    painted_runs.push(PaintedRun {
        origin,
        clip,
        line_height,
        line,
    });
}

fn ime_preview_run(mut run: TextRun, foreground: Hsla, background: Option<Hsla>) -> TextRun {
    run.color = foreground;
    run.background_color = background;
    run.underline = Some(GpuiUnderlineStyle {
        thickness: px(1.0),
        color: Some(foreground),
        wavy: false,
    });
    run
}

fn utf8_safe_range(text: &str, range: Range<usize>) -> (usize, usize) {
    let floor_boundary = |mut index: usize| {
        index = index.min(text.len());
        while !text.is_char_boundary(index) {
            index -= 1;
        }
        index
    };
    let start = floor_boundary(range.start);
    let end = floor_boundary(range.end.max(range.start)).max(start);
    (start, end)
}

#[cfg(test)]
#[path = "../tests/unit/terminal_canvas_context_menu.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/terminal_canvas_selection_geometry.rs"]
mod selection_geometry_tests;

#[cfg(test)]
#[path = "../tests/unit/terminal_canvas_selection_paint.rs"]
mod selection_paint_tests;


#[cfg(test)]
#[path = "../tests/unit/terminal_canvas_split_candidate_geometry.rs"]
mod split_candidate_geometry_tests;

#[cfg(test)]
#[path = "../tests/unit/terminal_canvas_glyph_clip.rs"]
mod glyph_clip_tests;
