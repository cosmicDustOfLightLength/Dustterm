//! Works out the layout for the window size without changing the user's settings.

use dustterm_application::preferences::ToolRailToolId;

const BODY_FIXED_WIDTH: f32 = 64.0;
const BODY_HORIZONTAL_PADDING: f32 = 8.0;
pub(super) const TOOL_RAIL_WIDTH: f32 = 44.0;
pub(super) const RESIZABLE_EDGE_GUTTER: f32 = 4.0;
/// BODY_FIXED_WIDTH already includes the rail, so panel budgets reserve only the remaining shell edges.
const NON_RAIL_FIXED_WIDTH: f32 = BODY_FIXED_WIDTH - TOOL_RAIL_WIDTH;
const COMPACT_WIDTH_BREAKPOINT: f32 = 900.0;
const CENTER_EXPANDED_MIN_WIDTH: f32 = 360.0;
const CENTER_COMPACT_TARGET_WIDTH: f32 = 360.0;
pub(super) const TOOL_PANEL_MIN_TOTAL_WIDTH: f32 = 300.0;
pub(super) const ATTACHED_DOCK_CONTENT_MIN_WIDTH: f32 =
    TOOL_PANEL_MIN_TOTAL_WIDTH - TOOL_RAIL_WIDTH;
const TOOL_PANEL_INITIAL_MIN_WIDTH: f32 = 340.0;
const TOOL_PANEL_INITIAL_MAX_WIDTH: f32 = 444.0;
const TITLE_BAR_HEIGHT: f32 = 36.0;
const BODY_BOTTOM_PADDING: f32 = 8.0;
pub(super) const CENTER_MIN_HEIGHT: f32 = 220.0;
pub(super) const TOP_TOOL_MIN_HEIGHT: f32 = 180.0;
pub(super) const BOTTOM_TOOL_MIN_HEIGHT: f32 = 180.0;
pub(super) const MIN_TAB_STRIP_WIDTH: f32 = 220.0;
const BOTTOM_TOOL_MAX_FRACTION: f32 = 0.55;
const RIGHT_RAIL_BOTTOM_MAX_FRACTION: f32 = 0.40;
const RIGHT_RAIL_PARTITION_DIVIDER_HEIGHT: f32 = 1.0;
const FLOATING_PANEL_MAX_WIDTH: f32 = 760.0;
const FLOATING_PANEL_MAX_HEIGHT: f32 = 720.0;
const FLOATING_PANEL_HORIZONTAL_INSET: f32 = 8.0;
const FLOATING_PANEL_VERTICAL_INSET: f32 = 8.0;

/// Floating center panels retain integer logical-pixel positions to keep the enclosing state comparable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FloatingPanelPosition {
    pub(super) x: i32,
    pub(super) y: i32,
}

/// Main-shell dimensions are expressed relative to the body beneath its 36px title bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct FloatingPanelGeometry {
    pub(super) width: f32,
    pub(super) height: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct WorkbenchLayoutInput<'a> {
    pub(super) viewport_width: f32,
    pub(super) viewport_height: f32,
    pub(super) host_sidebar_collapsed: bool,
    pub(super) right_dock_collapsed: bool,
    pub(super) host_sidebar_preferred_width: f32,
    /// GPUI right pane outer width, including its 4px gutter and excluding the 44px rail.
    pub(super) attached_dock_preferred_width: f32,
    pub(super) left_tool_panel_preferred_width: f32,
    pub(super) left_tool_open: bool,
    pub(super) attached_tool_open: bool,
    pub(super) top_tool_open: bool,
    pub(super) bottom_tool_open: bool,
    pub(super) right_rail_visible: bool,
    pub(super) focused_tools_height: f32,
    pub(super) focused_tools_expanded_height: f32,
    pub(super) status_bar_height: f32,
    pub(super) reserved_vertical_height: f32,
    pub(super) open_tool_order: &'a [ToolRailToolId],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct WorkbenchLayoutPlan {
    pub(super) compact_width: bool,
    pub(super) compact_panels: bool,
    pub(super) compact_focused_tools: bool,
    pub(super) effective_host_sidebar_collapsed: bool,
    pub(super) compact_active_tool: Option<ToolRailToolId>,
    pub(super) compact_drawer_left_inset: f32,
    pub(super) right_rail_width: f32,
    pub(super) center_min_width: f32,
    pub(super) top_panel_max_height: f32,
    pub(super) bottom_panel_max_height: f32,
    /// Right pane content width; callers add its resize gutter when configuring the GPUI pane.
    pub(super) attached_dock_max_width: f32,
    pub(super) left_tool_panel_max_width: f32,
}

pub(super) fn resolve_workbench_layout(input: &WorkbenchLayoutInput<'_>) -> WorkbenchLayoutPlan {
    let viewport_width = finite_non_negative(input.viewport_width);
    let viewport_height = finite_non_negative(input.viewport_height);
    let host_width = if input.host_sidebar_collapsed {
        0.0
    } else {
        finite_non_negative(input.host_sidebar_preferred_width)
    };
    let right_rail_width = if input.right_rail_visible {
        TOOL_RAIL_WIDTH
    } else {
        0.0
    };
    let attached_dock_visible = input.attached_tool_open && !input.right_dock_collapsed;
    let left_tool_width = if input.left_tool_open {
        finite_non_negative(input.left_tool_panel_preferred_width)
    } else {
        0.0
    };
    let compact_width = viewport_width < COMPACT_WIDTH_BREAKPOINT;

    let compact_center_budget =
        (viewport_width - (NON_RAIL_FIXED_WIDTH + right_rail_width)).max(0.0);
    let center_min_width = if compact_width {
        compact_center_budget.min(CENTER_COMPACT_TARGET_WIDTH)
    } else {
        CENTER_EXPANDED_MIN_WIDTH
    };

    let reserved_height = finite_non_negative(input.reserved_vertical_height);
    let focused_tools_expanded_height = finite_non_negative(input.focused_tools_expanded_height);
    let available_center_stack = (viewport_height
        - TITLE_BAR_HEIGHT
        - finite_non_negative(input.status_bar_height)
        - BODY_BOTTOM_PADDING
        - reserved_height)
        .max(0.0);
    let vertical_body_height = (viewport_height - TITLE_BAR_HEIGHT - reserved_height).max(0.0);
    let single_vertical_ceiling = (vertical_body_height * BOTTOM_TOOL_MAX_FRACTION)
        .min(vertical_body_height - CENTER_MIN_HEIGHT);
    let (top_panel_max_height, bottom_panel_max_height, vertical_panels_overflow) = if input
        .top_tool_open
        && input.bottom_tool_open
    {
        let min_combined_height = TOP_TOOL_MIN_HEIGHT + BOTTOM_TOOL_MIN_HEIGHT + CENTER_MIN_HEIGHT;
        if vertical_body_height < min_combined_height {
            (TOP_TOOL_MIN_HEIGHT, BOTTOM_TOOL_MIN_HEIGHT, true)
        } else {
            let dual_budget = (vertical_body_height - CENTER_MIN_HEIGHT)
                .max(TOP_TOOL_MIN_HEIGHT + BOTTOM_TOOL_MIN_HEIGHT);
            let half_budget = dual_budget / 2.0;
            let top_max = TOP_TOOL_MIN_HEIGHT
                .max((vertical_body_height * BOTTOM_TOOL_MAX_FRACTION).min(half_budget));
            let bottom_max = BOTTOM_TOOL_MIN_HEIGHT
                .max((vertical_body_height * BOTTOM_TOOL_MAX_FRACTION).min(dual_budget - top_max));
            (top_max, bottom_max, false)
        }
    } else {
        let single_overflow = (input.top_tool_open
            && vertical_body_height < TOP_TOOL_MIN_HEIGHT + CENTER_MIN_HEIGHT)
            || (input.bottom_tool_open
                && vertical_body_height < BOTTOM_TOOL_MIN_HEIGHT + CENTER_MIN_HEIGHT);
        (
            TOP_TOOL_MIN_HEIGHT.max(single_vertical_ceiling),
            BOTTOM_TOOL_MIN_HEIGHT.max(single_vertical_ceiling),
            single_overflow,
        )
    };
    let compact_focused_tools = focused_tools_expanded_height > 0.0
        && available_center_stack < CENTER_MIN_HEIGHT + focused_tools_expanded_height;
    let compact_panels = compact_width || vertical_panels_overflow;
    let compact_active_tool = compact_panels
        .then(|| input.open_tool_order.iter().next_back().copied())
        .flatten();
    let effective_host_sidebar_collapsed = input.host_sidebar_collapsed || compact_width;
    let compact_drawer_left_inset = BODY_HORIZONTAL_PADDING
        + if effective_host_sidebar_collapsed {
            0.0
        } else {
            host_width
        };
    let attached_dock_total_max = resolve_tool_panel_max_width(
        viewport_width,
        host_width + left_tool_width + NON_RAIL_FIXED_WIDTH,
        0.0,
    );
    let attached_dock_max_width = finite_non_negative(attached_dock_total_max - right_rail_width);
    let attached_other_panel_width = if attached_dock_visible {
        finite_non_negative(input.attached_dock_preferred_width - RESIZABLE_EDGE_GUTTER)
            + right_rail_width
    } else {
        0.0
    };

    WorkbenchLayoutPlan {
        compact_width,
        compact_panels,
        compact_focused_tools,
        effective_host_sidebar_collapsed,
        compact_active_tool,
        compact_drawer_left_inset,
        right_rail_width,
        center_min_width,
        top_panel_max_height,
        bottom_panel_max_height,
        attached_dock_max_width,
        left_tool_panel_max_width: resolve_tool_panel_max_width(
            viewport_width,
            host_width + NON_RAIL_FIXED_WIDTH,
            attached_other_panel_width,
        ),
    }
}

/// Match the desktop tool-panel default while leaving a minimum terminal width beside the panel.
pub(super) fn initial_tool_panel_width(viewport_width: f32) -> f32 {
    (finite_non_negative(viewport_width) * 0.24)
        .clamp(TOOL_PANEL_INITIAL_MIN_WIDTH, TOOL_PANEL_INITIAL_MAX_WIDTH)
}

/// Convert main's total right-dock width into GPUI content width; the frame gutter is added separately.
pub(super) fn main_attached_dock_total_to_gpui_content_width(main_total_width: f32) -> f32 {
    finite_non_negative(main_total_width - TOOL_RAIL_WIDTH)
}

/// Convert a GPUI outer width back to main's total width after removing its frame gutter.
#[allow(dead_code)]
pub(super) fn gpui_attached_dock_panel_width_to_main_total(panel_width: f32) -> f32 {
    finite_non_negative(panel_width - RESIZABLE_EDGE_GUTTER) + TOOL_RAIL_WIDTH
}

/// Configure the GPUI right pane by adding its frame gutter after converting main's content width.
pub(super) fn main_attached_dock_total_to_gpui_panel_width(main_total_width: f32) -> f32 {
    main_attached_dock_total_to_gpui_content_width(main_total_width) + RESIZABLE_EDGE_GUTTER
}

/// Resolve main's total panel width before callers project a right dock into GPUI content units.
pub(super) fn resolve_tool_panel_max_width(
    viewport_width: f32,
    left_columns_width: f32,
    other_panel_width: f32,
) -> f32 {
    let viewport_width = finite_non_negative(viewport_width);
    let midpoint_width = viewport_width * 0.5;
    let terminal_safe_width = viewport_width
        - finite_non_negative(left_columns_width)
        - finite_non_negative(other_panel_width)
        - CENTER_EXPANDED_MIN_WIDTH;
    TOOL_PANEL_MIN_TOTAL_WIDTH.max(midpoint_width.min(terminal_safe_width))
}

/// Size the floating workbench surface to the main shell's max geometry and visible margins.
pub(super) fn floating_panel_geometry(
    viewport_width: f32,
    body_height: f32,
) -> FloatingPanelGeometry {
    FloatingPanelGeometry {
        width: (finite_non_negative(viewport_width) - FLOATING_PANEL_HORIZONTAL_INSET * 4.0)
            .clamp(0.0, FLOATING_PANEL_MAX_WIDTH),
        height: (finite_non_negative(body_height) - FLOATING_PANEL_VERTICAL_INSET * 3.0)
            .clamp(0.0, FLOATING_PANEL_MAX_HEIGHT),
    }
}

/// Center first appearance and every restored position inside the Shell without hiding its title bar.
pub(super) fn clamp_floating_panel_position(
    position: FloatingPanelPosition,
    viewport_width: f32,
    body_height: f32,
    geometry: FloatingPanelGeometry,
) -> FloatingPanelPosition {
    let min_x = FLOATING_PANEL_HORIZONTAL_INSET;
    let min_y = FLOATING_PANEL_VERTICAL_INSET;
    let max_x = (finite_non_negative(viewport_width) - geometry.width - min_x).max(min_x);
    let max_y = (finite_non_negative(body_height) - geometry.height - min_y).max(min_y);
    FloatingPanelPosition {
        x: (position.x as f32).clamp(min_x, max_x).round() as i32,
        y: (position.y as f32).clamp(min_y, max_y).round() as i32,
    }
}

/// The shell body starts below the 36px title bar, so its centered start keeps main's 8px top margin.
pub(super) fn initial_floating_panel_position(
    viewport_width: f32,
    body_height: f32,
    geometry: FloatingPanelGeometry,
) -> FloatingPanelPosition {
    clamp_floating_panel_position(
        FloatingPanelPosition {
            x: ((finite_non_negative(viewport_width) - geometry.width) / 2.0).round() as i32,
            y: ((finite_non_negative(body_height) - geometry.height
                + FLOATING_PANEL_VERTICAL_INSET)
                / 2.0)
                .round() as i32,
        },
        viewport_width,
        body_height,
        geometry,
    )
}

pub(super) fn partition_toolbar_overflow<T>(items: &[T], max_slots: usize) -> (&[T], &[T]) {
    if items.len() <= max_slots {
        return (items, &[]);
    }
    let visible_count = max_slots.saturating_sub(1);
    (&items[..visible_count], &items[visible_count..])
}

fn split_dual_toolbar_slots(
    total_slots: usize,
    first_count: usize,
    second_count: usize,
) -> (usize, usize) {
    if first_count == 0 && second_count == 0 {
        return (0, 0);
    }
    if first_count.saturating_add(second_count) <= total_slots {
        return (first_count, second_count);
    }
    if first_count == 0 {
        return (0, total_slots.max(1).min(second_count));
    }
    if second_count == 0 {
        return (total_slots.max(1).min(first_count), 0);
    }
    if total_slots <= 2 {
        return (1, 1);
    }

    let remaining = total_slots - 2;
    let first_need = first_count - 1;
    let second_need = second_count - 1;
    let total_need = first_need.saturating_add(second_need);
    if total_need == 0 {
        return (1, 1);
    }
    let first_extra = ((remaining as u64)
        .saturating_mul(first_need as u64)
        .saturating_add((total_need as u64) / 2)
        / (total_need as u64)) as usize;
    let first_extra = first_extra.min(first_need).min(remaining);
    let second_extra = remaining.saturating_sub(first_extra).min(second_need);
    let first_extra = remaining.saturating_sub(second_extra).min(first_need);
    (1 + first_extra, 1 + second_extra)
}

pub(super) fn top_bar_toolbar_slot_budgets(
    viewport_width: f32,
    system_chrome_width: f32,
    slot_step: f32,
    top_left_count: usize,
    top_right_count: usize,
) -> (usize, usize) {
    if top_left_count == 0 && top_right_count == 0 {
        return (0, 0);
    }
    let slot_step = finite_non_negative(slot_step);
    if slot_step <= 0.0 {
        return (
            usize::from(top_left_count > 0),
            usize::from(top_right_count > 0),
        );
    }
    let available_width = (finite_non_negative(viewport_width)
        - finite_non_negative(system_chrome_width)
        - MIN_TAB_STRIP_WIDTH)
        .max(0.0);
    let total_slots = (available_width / slot_step).floor() as usize;
    split_dual_toolbar_slots(total_slots, top_left_count, top_right_count)
}

pub(super) fn left_bottom_toolbar_slot_budget(
    sidebar_width: f32,
    horizontal_padding: f32,
    button_width: f32,
    gap: f32,
) -> usize {
    let button_width = finite_non_negative(button_width);
    if button_width <= 0.0 {
        return 1;
    }
    let gap = finite_non_negative(gap);
    let inner_width = (finite_non_negative(sidebar_width)
        - finite_non_negative(horizontal_padding) * 2.0)
        .max(0.0);
    (((inner_width + gap) / (button_width + gap)).floor() as usize).max(1)
}

pub(super) fn left_bottom_toolbar_slot_budgets(
    sidebar_width: f32,
    horizontal_padding: f32,
    button_width: f32,
    gap: f32,
    left_count: usize,
    right_count: usize,
) -> (usize, usize) {
    if left_count == 0 && right_count == 0 {
        return (0, 0);
    }
    let total_slots =
        left_bottom_toolbar_slot_budget(sidebar_width, horizontal_padding, button_width, gap);
    split_dual_toolbar_slots(total_slots, left_count, right_count)
}

pub(super) fn right_rail_toolbar_slot_budgets(
    body_height: f32,
    vertical_padding: f32,
    button_height: f32,
    gap: f32,
    main_count: usize,
    bottom_count: usize,
) -> (usize, usize) {
    if main_count == 0 && bottom_count == 0 {
        return (0, 0);
    }
    let button_height = finite_non_negative(button_height);
    let gap = finite_non_negative(gap);
    let total_slots = if button_height <= 0.0 {
        usize::from(main_count > 0) + usize::from(bottom_count > 0)
    } else {
        let partition_overhead = if main_count > 0 && bottom_count > 0 {
            RIGHT_RAIL_PARTITION_DIVIDER_HEIGHT + gap
        } else {
            0.0
        };
        let inner_height = (finite_non_negative(body_height)
            - finite_non_negative(vertical_padding) * 2.0
            - partition_overhead)
            .max(0.0);
        (((inner_height + gap) / (button_height + gap)).floor() as usize).max(1)
    };
    if bottom_count == 0 {
        return (total_slots.max(1).min(main_count), 0);
    }
    if main_count == 0 {
        return (0, total_slots.max(1).min(bottom_count));
    }
    if main_count.saturating_add(bottom_count) <= total_slots {
        return (main_count, bottom_count);
    }
    if total_slots <= 2 {
        return (1, 1);
    }
    let bottom_cap = ((total_slots as f32 * RIGHT_RAIL_BOTTOM_MAX_FRACTION).floor() as usize)
        .max(1)
        .min(total_slots - 1);
    let bottom_slots = bottom_count.min(bottom_cap);
    let main_slots = (total_slots - bottom_slots).min(main_count).max(1);
    (main_slots, bottom_slots)
}

fn finite_non_negative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}
