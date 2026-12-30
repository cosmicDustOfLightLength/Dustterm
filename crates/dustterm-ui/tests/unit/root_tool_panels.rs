
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::PathBuf,
};

use gpui_kit::{
    Entity, TestAppContext, px, size,
};
use dustterm_application::{
    preferences::{ToolRailPanelPlacement, ToolRailSettings, ToolRailToolId},
    sessions::{
        TerminalCommandAvailability, TerminalCommandContext, TerminalCommandUnavailableReason,
        UiSessionBinding,
    },
    workspace::{
        WorkspaceLocalMachineScope, WorkspaceMachineStatus, WorkspacePaneMode,
        WorkspaceSessionPane, WorkspaceSessionSnapshot, WorkspaceSessionTab, WorkspaceTargetRef,
    },
};
use dustterm_domain::{
    connections::RemoteShellDialect,
    files::FileEndpoint,
    identity::{HostId, PaneId, SessionId, TabId},
    sessions::{LocalSessionTarget, SessionOwner, SessionTarget, SshSessionTarget, TerminalSize},
    workspace::TerminalLayoutNode,
};

use super::super::CenterPanel;
use super::{
    center_preserves_terminal_file_context, center_tool_panel_close_is_current,
    center_tool_panel_escape_target, center_tool_panel_focus_on_open,
    center_tool_placement_focus_is_current, compact_drawer_close_is_current, compact_drawer_escape_is_current, contains_tool,
    docked_tool_panel_escape_target, expanded_center_tool_panel,
    local_files_endpoint, ssh_files_endpoint, ui_binding_matches_pane,
};
use crate::{
    features::workspace_controller::WorkspaceController,
    root::{
        keybinding_focus::classify_focus_scope,
        keybindings::KeybindingFocusScope,
        workbench::{
            ToolRailPanelSlots, ToolRailPanelState, compact_tool_panel_open_target,
            compact_tool_rail_panel_should_close,
        },
        workbench_layout::{WorkbenchLayoutInput, resolve_workbench_layout},
        workspace_runtime::WorkspaceRuntime,
    },
};


#[test]
fn center_tool_open_focus_requires_new_unblocked_center_owner() {
    let tool = ToolRailToolId::Snippets;
    let mut settings = ToolRailSettings::default();
    settings
        .panel_placements
        .insert(tool, ToolRailPanelPlacement::Center);
    let mut state = ToolRailPanelState::default();
    let before = state.project(&settings).panels;
    state.toggle(&settings, tool);
    let after = state.project(&settings).panels;
    assert!(center_tool_panel_focus_on_open(before, after, tool, false));
    assert!(!center_tool_panel_focus_on_open(before, after, tool, true));
    assert!(!center_tool_panel_focus_on_open(after, after, tool, false));
    assert!(!center_tool_panel_focus_on_open(after, before, tool, false));
    assert!(!center_tool_panel_focus_on_open(
        before,
        ToolRailPanelSlots {
            attached: Some(tool),
            ..ToolRailPanelSlots::default()
        },
        tool,
        false,
    ));
}

#[test]
fn center_placement_reprojects_open_but_does_not_open_hidden_tool() {
    let tool = ToolRailToolId::Snippets;
    let mut settings = ToolRailSettings::default();
    settings
        .panel_placements
        .insert(tool, ToolRailPanelPlacement::Attached);
    let mut open = ToolRailPanelState::default();
    let mut closed = ToolRailPanelState::default();
    open.toggle(&settings, tool);
    assert_eq!(open.project(&settings).panels.attached, Some(tool));
    settings
        .panel_placements
        .insert(tool, ToolRailPanelPlacement::Center);
    assert_eq!(open.project(&settings).panels.center, Some(tool));
    assert_eq!(closed.project(&settings).panels.center, None);
}

#[test]
fn rail_tool_compact_projection_recognizes_every_panel_slot() {
    let tool = ToolRailToolId::Snippets;
    for panels in [
        ToolRailPanelSlots {
            attached: Some(tool),
            ..ToolRailPanelSlots::default()
        },
        ToolRailPanelSlots {
            left: Some(tool),
            ..ToolRailPanelSlots::default()
        },
        ToolRailPanelSlots {
            bottom: Some(tool),
            ..ToolRailPanelSlots::default()
        },
        ToolRailPanelSlots {
            center: Some(tool),
            ..ToolRailPanelSlots::default()
        },
    ] {
        assert!(contains_tool(panels, tool));
    }
    assert!(!contains_tool(ToolRailPanelSlots::default(), tool));
}

#[test]
fn center_placement_late_focus_revalidates_navigation_owner_and_mount() {
    assert!(center_tool_placement_focus_is_current(
        7, 7, true, true, true, false
    ));
    for facts in [
        (7, 8, true, true, true, false),
        (7, 7, false, true, true, false),
        (7, 7, true, false, true, false),
        (7, 7, true, true, false, false),
        (7, 7, true, true, true, true),
    ] {
        assert!(!center_tool_placement_focus_is_current(
            facts.0, facts.1, facts.2, facts.3, facts.4, facts.5,
        ));
    }
}

#[test]
fn compact_tool_shortcut_uses_rendered_active_host_and_preserves_expanded_toggle() {
    let tool = ToolRailToolId::Snippets;
    let mut settings = ToolRailSettings::default();
    settings
        .panel_placements
        .insert(tool, ToolRailPanelPlacement::Center);
    let mut state = ToolRailPanelState::default();
    state.toggle(&settings, tool);
    assert_eq!(state.project(&settings).panels.center, Some(tool));
    let tools = [tool];
    for width in [300.0, 1800.0] {
        let plan = resolve_workbench_layout(&WorkbenchLayoutInput {
            viewport_width: width,
            viewport_height: 900.0,
            host_sidebar_collapsed: false,
            right_dock_collapsed: false,
            host_sidebar_preferred_width: 220.0,
            attached_dock_preferred_width: 420.0,
            left_tool_panel_preferred_width: 324.0,
            left_tool_open: false,
            attached_tool_open: false,
            top_tool_open: false,
            bottom_tool_open: false,
            right_rail_visible: true,
            focused_tools_height: 0.0,
            focused_tools_expanded_height: 0.0,
            status_bar_height: 26.0,
            reserved_vertical_height: 0.0,
            open_tool_order: &tools,
        });
        if width == 300.0 {
            assert!(plan.compact_panels);
            assert_eq!(plan.compact_active_tool, Some(tool));
            assert!(!compact_tool_rail_panel_should_close(
                false,
                plan.compact_active_tool,
                tool
            ));
            assert!(compact_tool_rail_panel_should_close(
                true,
                plan.compact_active_tool,
                tool
            ));
            assert!(!compact_tool_rail_panel_should_close(
                true,
                plan.compact_active_tool,
                ToolRailToolId::Logs,
            ));
            assert_eq!(
                expanded_center_tool_panel(state.project(&settings).panels, true),
                None
            );
        } else {
            assert!(!plan.compact_panels);
            assert_eq!(plan.compact_active_tool, None);
            state.toggle(&settings, tool);
            assert_eq!(state.project(&settings).panels.center, None);
        }
    }
}

#[test]
fn first_tool_open_in_compact_width_projects_its_requested_owner() {
    let tool = ToolRailToolId::System;
    let tools = [tool];
    let mut settings = ToolRailSettings::default();
    settings
        .panel_placements
        .insert(tool, ToolRailPanelPlacement::Attached);
    let saved_placements = settings.panel_placements.clone();
    let mut state = ToolRailPanelState::default();
    let mut input = WorkbenchLayoutInput {
        viewport_width: 832.0,
        viewport_height: 833.0,
        host_sidebar_collapsed: false,
        right_dock_collapsed: false,
        host_sidebar_preferred_width: 224.0,
        attached_dock_preferred_width: 324.0,
        left_tool_panel_preferred_width: 324.0,
        left_tool_open: false,
        attached_tool_open: false,
        top_tool_open: false,
        bottom_tool_open: false,
        right_rail_visible: true,
        focused_tools_height: 0.0,
        focused_tools_expanded_height: 0.0,
        status_bar_height: 26.0,
        reserved_vertical_height: 0.0,
        open_tool_order: &[],
    };
    let before = resolve_workbench_layout(&input);
    assert!(before.compact_panels);
    assert!(before.effective_host_sidebar_collapsed);

    state.toggle(&settings, tool);
    let panels = state.project(&settings).panels;
    input.attached_tool_open = panels.attached.is_some();
    input.open_tool_order = &tools;
    let after = resolve_workbench_layout(&input);
    assert!(after.compact_panels);
    assert!(after.effective_host_sidebar_collapsed);
    assert_eq!(
        compact_tool_panel_open_target(tool, panels, after),
        Some(tool)
    );
    assert_eq!(
        state.project(&settings).panels,
        panels,
        "host selection must not toggle a second time"
    );
    assert_eq!(settings.panel_placements, saved_placements);

    assert!(compact_tool_rail_panel_should_close(
        true,
        after.compact_active_tool,
        tool
    ));
    assert!(state.close(&settings, tool));
    assert_eq!(
        compact_tool_panel_open_target(tool, state.project(&settings).panels, after),
        None
    );
}

#[test]
fn first_tool_open_uses_current_placement_geometry_and_never_reopens_a_closed_owner() {
    let tool = ToolRailToolId::System;
    let tools = [tool];
    for (placement, width, height, expected_compact) in [
        (ToolRailPanelPlacement::Attached, 1800.0, 833.0, false),
        (ToolRailPanelPlacement::Center, 832.0, 833.0, true),
        (ToolRailPanelPlacement::Left, 832.0, 833.0, true),
        (ToolRailPanelPlacement::Top, 1800.0, 400.0, true),
        (ToolRailPanelPlacement::Top, 1800.0, 460.0, false),
        (ToolRailPanelPlacement::Bottom, 1800.0, 400.0, true),
        (ToolRailPanelPlacement::Bottom, 1800.0, 460.0, false),
    ] {
        let mut settings = ToolRailSettings::default();
        settings.panel_placements.insert(tool, placement);
        let mut state = ToolRailPanelState::default();
        state.toggle(&settings, tool);
        let panels = state.project(&settings).panels;
        let plan = resolve_workbench_layout(&WorkbenchLayoutInput {
            viewport_width: width,
            viewport_height: height,
            host_sidebar_collapsed: false,
            right_dock_collapsed: false,
            host_sidebar_preferred_width: 224.0,
            attached_dock_preferred_width: 324.0,
            left_tool_panel_preferred_width: 324.0,
            left_tool_open: panels.left.is_some(),
            attached_tool_open: panels.attached.is_some(),
            top_tool_open: panels.top.is_some(),
            bottom_tool_open: panels.bottom.is_some(),
            right_rail_visible: true,
            focused_tools_height: 0.0,
            focused_tools_expanded_height: 0.0,
            status_bar_height: 26.0,
            reserved_vertical_height: 0.0,
            open_tool_order: &tools,
        });
        assert_eq!(plan.compact_panels, expected_compact);
        assert_eq!(
            compact_tool_panel_open_target(tool, panels, plan),
            expected_compact.then_some(tool)
        );
        assert_eq!(
            compact_tool_panel_open_target(ToolRailToolId::Logs, panels, plan),
            None
        );
        assert!(state.close(&settings, tool));
        assert_eq!(
            compact_tool_panel_open_target(tool, state.project(&settings).panels, plan),
            None
        );
    }
}

#[test]
fn compact_first_open_keeps_requested_owner_when_another_tool_was_last_open() {
    let tool = ToolRailToolId::System;
    let other = ToolRailToolId::Logs;
    let tools = [tool, other];
    let panels = ToolRailPanelSlots {
        attached: Some(tool),
        center: Some(other),
        ..ToolRailPanelSlots::default()
    };
    let plan = resolve_workbench_layout(&WorkbenchLayoutInput {
        viewport_width: 832.0,
        viewport_height: 833.0,
        host_sidebar_collapsed: false,
        right_dock_collapsed: false,
        host_sidebar_preferred_width: 224.0,
        attached_dock_preferred_width: 424.0,
        left_tool_panel_preferred_width: 324.0,
        left_tool_open: false,
        attached_tool_open: true,
        top_tool_open: false,
        bottom_tool_open: false,
        right_rail_visible: true,
        focused_tools_height: 0.0,
        focused_tools_expanded_height: 0.0,
        status_bar_height: 26.0,
        reserved_vertical_height: 0.0,
        open_tool_order: &tools,
    });
    assert_eq!(plan.compact_active_tool, Some(other));
    assert_eq!(
        compact_tool_panel_open_target(tool, panels, plan),
        Some(tool)
    );
}

#[test]
fn compact_new_tool_replaces_other_open_placements_without_changing_activation_semantics() {
    let previous = ToolRailToolId::System;
    let other = ToolRailToolId::Logs;
    let target = ToolRailToolId::Containers;
    let mut settings = ToolRailSettings::default();
    settings
        .panel_placements
        .insert(previous, ToolRailPanelPlacement::Attached);
    settings
        .panel_placements
        .insert(other, ToolRailPanelPlacement::Center);
    settings
        .panel_placements
        .insert(target, ToolRailPanelPlacement::Left);
    let mut existing = ToolRailPanelState::default();
    existing.toggle(&settings, previous);
    existing.toggle(&settings, other);
    assert_eq!(existing.project(&settings).panels.attached, Some(previous));
    assert_eq!(existing.project(&settings).panels.center, Some(other));

    let mut compact = existing.clone();
    let mut conflict_settings = settings.clone();
    conflict_settings
        .panel_placements
        .insert(other, ToolRailPanelPlacement::Attached);
    loop {
        let panels = compact.project(&conflict_settings).panels;
        let open_tool = [panels.attached, panels.left, panels.bottom, panels.center]
            .into_iter()
            .flatten()
            .next();
        let Some(open_tool) = open_tool else {
            break;
        };
        compact.toggle(&conflict_settings, open_tool);
    }
    compact.toggle(&conflict_settings, target);
    assert_eq!(
        compact.project(&conflict_settings).panels,
        ToolRailPanelSlots {
            left: Some(target),
            ..ToolRailPanelSlots::default()
        }
    );

    let mut activated_previous = existing.clone();
    activated_previous.activate(previous);
    assert_eq!(
        activated_previous
            .project(&conflict_settings)
            .panels
            .attached,
        Some(previous)
    );
    assert!(!compact_tool_rail_panel_should_close(
        true,
        Some(other),
        previous
    ));
    let mut activated_other = existing.clone();
    activated_other.activate(other);
    assert_eq!(
        activated_other.project(&conflict_settings).panels.attached,
        Some(other)
    );
    assert!(compact_tool_rail_panel_should_close(
        true,
        Some(other),
        other
    ));
    assert_eq!(
        activated_other.project(&conflict_settings).panels.attached,
        Some(other)
    );
}

#[test]
fn compact_tool_escape_requires_current_rendered_owner_and_surface() {
    let tool = ToolRailToolId::System;
    let tools = [tool];
    let plan = resolve_workbench_layout(&WorkbenchLayoutInput {
        viewport_width: 602.0,
        viewport_height: 900.0,
        host_sidebar_collapsed: false,
        right_dock_collapsed: false,
        host_sidebar_preferred_width: 220.0,
        attached_dock_preferred_width: 420.0,
        left_tool_panel_preferred_width: 324.0,
        left_tool_open: false,
        attached_tool_open: true,
        top_tool_open: false,
        bottom_tool_open: false,
        right_rail_visible: true,
        focused_tools_height: 0.0,
        focused_tools_expanded_height: 0.0,
        status_bar_height: 26.0,
        reserved_vertical_height: 0.0,
        open_tool_order: &tools,
    });
    let projection = (plan.compact_panels, plan.compact_active_tool);
    assert!(compact_drawer_escape_is_current(
        "escape",
        Some(tool),
        projection,
        (false, true),
        true,
        false,
    ));
    for (key, projection, open, focused, blocked) in [
        ("enter", projection, (false, true), true, false),
        ("escape", (false, Some(tool)), (false, true), true, false),
        (
            "escape",
            (true, Some(ToolRailToolId::Sftp)),
            (false, true),
            true,
            false,
        ),
        ("escape", (true, None), (false, true), true, false),
        ("escape", projection, (false, false), true, false),
        ("escape", projection, (true, false), true, false),
        ("escape", projection, (true, true), true, false),
        ("escape", projection, (false, true), false, false),
        ("escape", projection, (false, true), true, true),
    ] {
        assert!(!compact_drawer_escape_is_current(
            key,
            Some(tool),
            projection,
            open,
            focused,
            blocked,
        ));
    }
    for context in ["Modal", "PopupMenu", "Popover"] {
        let contexts = [gpui_kit::KeyContext::parse(context).expect("valid context")];
        let blocked = classify_focus_scope(&contexts, false) == KeybindingFocusScope::Modal;
        assert!(blocked);
        assert!(!compact_drawer_escape_is_current(
            "escape",
            Some(tool),
            projection,
            (false, true),
            true,
            blocked,
        ));
    }
}

#[test]
fn compact_host_escape_does_not_retarget_tools_or_closed_drawer() {
    let projection = (true, Some(ToolRailToolId::System));
    assert!(compact_drawer_escape_is_current(
        "escape",
        None,
        projection,
        (true, false),
        true,
        false,
    ));
    for (projection, open, focused, blocked) in [
        (projection, (false, true), true, false),
        (projection, (false, false), true, false),
        (projection, (true, true), true, false),
        ((false, None), (true, false), true, false),
        (projection, (true, false), false, false),
        (projection, (true, false), true, true),
    ] {
        assert!(!compact_drawer_escape_is_current(
            "escape", None, projection, open, focused, blocked,
        ));
    }
}

#[test]
fn compact_pointer_close_requires_current_owner_and_unblocked_surface() {
    let tool = ToolRailToolId::Sftp;
    let projection = (true, Some(tool));
    assert!(compact_drawer_close_is_current(
        Some(tool),
        projection,
        (false, true),
        false,
    ));
    assert!(compact_drawer_close_is_current(
        None,
        projection,
        (true, false),
        false,
    ));
    for (owner, projection, open, blocked) in [
        (Some(tool), projection, (false, false), false),
        (Some(tool), projection, (true, false), false),
        (Some(tool), projection, (true, true), false),
        (Some(ToolRailToolId::Logs), projection, (false, true), false),
        (None, projection, (false, true), false),
        (Some(tool), (false, Some(tool)), (false, true), false),
        (Some(tool), projection, (false, true), true),
        (None, projection, (true, false), true),
    ] {
        assert!(!compact_drawer_close_is_current(
            owner, projection, open, blocked
        ));
    }
}

#[test]
fn explicit_compact_close_preserves_placement_width_and_other_runtime_tools() {
    let tool = ToolRailToolId::Snippets;
    let other = ToolRailToolId::Logs;
    for placement in [
        ToolRailPanelPlacement::Attached,
        ToolRailPanelPlacement::Left,
        ToolRailPanelPlacement::Bottom,
        ToolRailPanelPlacement::Center,
    ] {
        let mut settings = ToolRailSettings::default();
        settings.panel_placements.insert(tool, placement);
        settings.panel_placements.insert(
            other,
            if placement == ToolRailPanelPlacement::Left {
                ToolRailPanelPlacement::Bottom
            } else {
                ToolRailPanelPlacement::Left
            },
        );
        let saved_placements = settings.panel_placements.clone();
        let mut state = ToolRailPanelState::default();
        state.restore_attached_widths(&BTreeMap::from([(tool, 384)]));
        state.toggle(&settings, other);
        state.toggle(&settings, tool);
        let original_width = state.attached_width(tool);
        assert!(original_width.is_some());

        assert!(state.close(&settings, tool));
        assert!(!state.close(&settings, tool));
        let panels = state.project(&settings).panels;
        let remaining = [panels.attached, panels.left, panels.bottom, panels.center];
        assert!(!remaining.contains(&Some(tool)));
        assert!(remaining.contains(&Some(other)));
        assert_eq!(settings.panel_placements, saved_placements);
        assert_eq!(state.attached_width(tool), original_width);
        assert_eq!(expanded_center_tool_panel(panels, false), None);
    }
}

#[test]
fn responsive_projection_keeps_open_center_owner_until_explicit_close() {
    let tool = ToolRailToolId::Snippets;
    let tools = [tool];
    let mut settings = ToolRailSettings::default();
    settings
        .panel_placements
        .insert(tool, ToolRailPanelPlacement::Center);
    let mut state = ToolRailPanelState::default();
    state.toggle(&settings, tool);
    state.restore_attached_widths(&BTreeMap::from([(tool, 384)]));
    let original_width = state.attached_width(tool);
    for width in [602.0, 1920.0, 602.0, 1920.0] {
        let plan = resolve_workbench_layout(&WorkbenchLayoutInput {
            viewport_width: width,
            viewport_height: 900.0,
            host_sidebar_collapsed: false,
            right_dock_collapsed: false,
            host_sidebar_preferred_width: 220.0,
            attached_dock_preferred_width: 420.0,
            left_tool_panel_preferred_width: 324.0,
            left_tool_open: false,
            attached_tool_open: false,
            top_tool_open: false,
            bottom_tool_open: false,
            right_rail_visible: true,
            focused_tools_height: 0.0,
            focused_tools_expanded_height: 0.0,
            status_bar_height: 26.0,
            reserved_vertical_height: 0.0,
            open_tool_order: &tools,
        });
        assert_eq!(plan.compact_panels, width == 602.0);
        let panels = state.project(&settings).panels;
        assert_eq!(panels.center, Some(tool));
        assert_eq!(
            expanded_center_tool_panel(panels, plan.compact_panels),
            if plan.compact_panels {
                None
            } else {
                Some(tool)
            }
        );
        assert_eq!(state.attached_width(tool), original_width);
        assert_eq!(
            settings.panel_placements.get(&tool),
            Some(&ToolRailPanelPlacement::Center)
        );
    }
    assert!(state.close(&settings, tool));
    assert_eq!(
        expanded_center_tool_panel(state.project(&settings).panels, false),
        None
    );
}

#[test]
fn center_pointer_close_remains_available_without_bypassing_owner_or_modal_fences() {
    let tool = ToolRailToolId::Snippets;
    let panels = ToolRailPanelSlots {
        center: Some(tool),
        ..ToolRailPanelSlots::default()
    };
    assert!(center_tool_panel_close_is_current(
        tool, panels, false, false
    ));
    assert_eq!(
        center_tool_panel_escape_target("escape", tool, panels, false, false),
        None
    );
    assert!(!center_tool_panel_close_is_current(
        tool, panels, true, false
    ));
    assert!(!center_tool_panel_close_is_current(
        ToolRailToolId::Logs,
        panels,
        false,
        false
    ));
    assert!(!center_tool_panel_close_is_current(
        tool,
        ToolRailPanelSlots::default(),
        false,
        false
    ));
    for context in ["Modal", "PopupMenu", "Popover"] {
        let contexts = [gpui_kit::KeyContext::parse(context).expect("valid context")];
        let blocked = classify_focus_scope(&contexts, false) == KeybindingFocusScope::Modal;
        assert!(blocked);
        assert!(!center_tool_panel_close_is_current(
            tool, panels, false, blocked
        ));
    }
}

#[test]
fn center_tool_escape_revalidates_owner_focus_and_upper_surface() {
    let tool = ToolRailToolId::Snippets;
    let replacement = ToolRailToolId::Logs;
    let mut settings = ToolRailSettings::default();
    for candidate in [tool, replacement] {
        settings
            .panel_placements
            .insert(candidate, ToolRailPanelPlacement::Center);
    }
    let mut state = ToolRailPanelState::default();
    state.toggle(&settings, tool);
    let panels = state.project(&settings).panels;
    assert_eq!(
        center_tool_panel_escape_target("escape", tool, panels, true, false),
        Some(tool)
    );
    for (key, focus_in_surface, blocked) in [("enter", true, false), ("escape", false, false)] {
        assert_eq!(
            center_tool_panel_escape_target(key, tool, panels, focus_in_surface, blocked),
            None
        );
    }
    for context in ["Modal", "PopupMenu", "Popover"] {
        let contexts = [gpui_kit::KeyContext::parse(context).expect("valid context")];
        let blocked = classify_focus_scope(&contexts, false) == KeybindingFocusScope::Modal;
        assert!(blocked);
        assert_eq!(
            center_tool_panel_escape_target("escape", tool, panels, true, blocked),
            None
        );
    }
    let accepted = center_tool_panel_escape_target("escape", tool, panels, true, false)
        .expect("current center owns the unconsumed Escape");
    state.toggle(&settings, accepted);
    assert_eq!(
        center_tool_panel_escape_target(
            "escape",
            tool,
            state.project(&settings).panels,
            true,
            false,
        ),
        None,
        "a repeat/stale callback cannot reopen the hidden trap"
    );
    state.toggle(&settings, replacement);
    assert_eq!(
        center_tool_panel_escape_target(
            "escape",
            tool,
            state.project(&settings).panels,
            true,
            false,
        ),
        None,
        "the original callback cannot close a replacement tool"
    );
}

#[test]
fn docked_escape_revalidates_slot_owner_visibility_and_surface() {
    let tool = ToolRailToolId::Snippets;
    let replacement = ToolRailToolId::Logs;
    for (placement, panels) in [
        (
            ToolRailPanelPlacement::Attached,
            ToolRailPanelSlots {
                attached: Some(tool),
                ..ToolRailPanelSlots::default()
            },
        ),
        (
            ToolRailPanelPlacement::Left,
            ToolRailPanelSlots {
                left: Some(tool),
                ..ToolRailPanelSlots::default()
            },
        ),
        (
            ToolRailPanelPlacement::Bottom,
            ToolRailPanelSlots {
                bottom: Some(tool),
                ..ToolRailPanelSlots::default()
            },
        ),
    ] {
        assert_eq!(
            docked_tool_panel_escape_target("Escape", tool, placement, panels, false, false, false),
            Some(tool)
        );
        assert_eq!(
            docked_tool_panel_escape_target("enter", tool, placement, panels, false, false, false),
            None
        );
        assert_eq!(
            docked_tool_panel_escape_target(
                "Escape",
                replacement,
                placement,
                panels,
                false,
                false,
                false
            ),
            None
        );
        assert_eq!(
            docked_tool_panel_escape_target("Escape", tool, placement, panels, true, false, false),
            None
        );
        assert_eq!(
            docked_tool_panel_escape_target("Escape", tool, placement, panels, false, false, true),
            None
        );
    }

    let attached_panels = ToolRailPanelSlots {
        attached: Some(tool),
        ..ToolRailPanelSlots::default()
    };
    assert_eq!(
        docked_tool_panel_escape_target(
            "Escape",
            tool,
            ToolRailPanelPlacement::Attached,
            attached_panels,
            false,
            true,
            false,
        ),
        None,
        "a stale right-dock callback cannot expand a panel that is already collapsed"
    );
    assert_eq!(
        docked_tool_panel_escape_target(
            "Escape",
            tool,
            ToolRailPanelPlacement::Center,
            ToolRailPanelSlots {
                center: Some(tool),
                ..ToolRailPanelSlots::default()
            },
            false,
            false,
            false,
        ),
        None,
        "center keeps its separate focus-owner path"
    );
}

#[test]
fn center_and_compact_drawers_have_mutually_exclusive_focus_hosts() {
    let panels = ToolRailPanelSlots {
        center: Some(ToolRailToolId::Snippets),
        ..ToolRailPanelSlots::default()
    };
    let tools = [ToolRailToolId::Snippets];
    let mut saw_expanded = false;
    let mut saw_compact = false;
    for width in [300.0, 800.0, 1800.0] {
        for height in [220.0, 900.0] {
            let plan = resolve_workbench_layout(&WorkbenchLayoutInput {
                viewport_width: width,
                viewport_height: height,
                host_sidebar_collapsed: false,
                right_dock_collapsed: false,
                host_sidebar_preferred_width: 220.0,
                attached_dock_preferred_width: 420.0,
                left_tool_panel_preferred_width: 324.0,
                left_tool_open: true,
                attached_tool_open: true,
                top_tool_open: false,
                bottom_tool_open: true,
                right_rail_visible: true,
                focused_tools_height: 0.0,
                focused_tools_expanded_height: 0.0,
                status_bar_height: 26.0,
                reserved_vertical_height: 0.0,
                open_tool_order: &tools,
            });
            let expanded = expanded_center_tool_panel(panels, plan.compact_panels);
            assert!(!(plan.compact_width && expanded.is_some()));
            assert!(!(plan.compact_panels && expanded.is_some()));
            if plan.compact_panels {
                saw_compact = true;
                assert_eq!(expanded, None);
            } else {
                saw_expanded = true;
                assert_eq!(expanded, Some(ToolRailToolId::Snippets));
            }
        }
    }
    assert!(saw_expanded && saw_compact);
}

#[test]
fn editor_center_preserves_only_the_current_terminal_file_context() {
    assert!(center_preserves_terminal_file_context(
        CenterPanel::Terminal
    ));
    assert!(center_preserves_terminal_file_context(CenterPanel::Editor));
    assert!(!center_preserves_terminal_file_context(
        CenterPanel::Commands
    ));
    assert!(!center_preserves_terminal_file_context(CenterPanel::Files));
    assert!(!center_preserves_terminal_file_context(
        CenterPanel::Connections
    ));
}

#[test]
fn projection_ticket_rejects_stale_aba_and_deduplicates_lifecycle_attempts() {
    use crate::panels::tools::{ToolPanels, ToolContext, ToolProjection};

    let mut tools = ToolPanels::default();
    let projection_a = ToolProjection {
        context: ToolContext::default(),
        visible: vec![ToolRailToolId::System],
        window_active: true,
    };
    let ticket_a = tools.stage_projection(projection_a.clone());
    assert!(tools.projection_is_current(ticket_a));
    assert!(tools.projection_lifecycle_needs_attempt(ticket_a));

    let mut projection_b = projection_a.clone();
    projection_b.visible = vec![ToolRailToolId::Ports];
    let ticket_b = tools.stage_projection(projection_b);
    assert!(!tools.projection_is_current(ticket_a));
    assert!(tools.projection_is_current(ticket_b));
    assert_ne!(ticket_a.generation(), ticket_b.generation());

    let ticket_a_again = tools.stage_projection(projection_a.clone());
    assert!(!tools.projection_is_current(ticket_a));
    assert!(tools.projection_is_current(ticket_a_again));
    assert!(ticket_a_again.generation() > ticket_a.generation());

    tools.mark_projection_lifecycle_attempted(ticket_a_again);
    assert!(!tools.projection_lifecycle_needs_attempt(ticket_a_again));
    assert_eq!(
        tools.attempted_projection_generations_for_test(),
        vec![ticket_a_again.generation()]
    );
}

#[test]
fn active_ssh_files_target_uses_matching_workspace_target_and_current_directory() {
    let host_id = HostId::new();
    let target = SessionTarget::Ssh(SshSessionTarget {
        host_id: host_id.clone(),
        working_directory: Some(PathBuf::from("/configured")),
        command: None,
    });
    let persisted_target = WorkspaceTargetRef::Ssh {
        host_id: host_id.clone(),
    };

    let endpoint = ssh_files_endpoint(
        &target,
        Some(&persisted_target),
        Some(&host_id),
        Some("/current"),
        Some("/previous"),
    )
    .expect("matching active SSH should produce a files endpoint");
    assert_eq!(
        endpoint.remote_path().map(|path| path.as_str()),
        Some("/current")
    );

    let fallback_endpoint = ssh_files_endpoint(
        &target,
        Some(&persisted_target),
        None,
        None,
        Some("/previous"),
    )
    .expect("workspace cwd should be the next SSH directory fallback");
    assert_eq!(
        fallback_endpoint.remote_path().map(|path| path.as_str()),
        Some("/previous")
    );

    assert!(
        ssh_files_endpoint(
            &target,
            Some(&persisted_target),
            Some(&HostId::new()),
            Some("/current"),
            None,
        )
        .is_none()
    );
    assert!(
        ssh_files_endpoint(
            &target,
            Some(&WorkspaceTargetRef::Ssh {
                host_id: HostId::new(),
            }),
            None,
            Some("/current"),
            None,
        )
        .is_none()
    );
}

fn local_session_target(working_directory: Option<&str>) -> SessionTarget {
    SessionTarget::Local(LocalSessionTarget {
        program: OsString::from("pwsh.exe"),
        args: Vec::new(),
        working_directory: working_directory.map(PathBuf::from),
        environment: BTreeMap::new(),
    })
}

#[test]
fn local_files_endpoint_prefers_current_path_and_requires_matching_local_target() {
    let target = local_session_target(Some("C:\\profile-start"));
    let local_target = WorkspaceTargetRef::Local {
        profile_id: Some("profile-a".to_owned()),
    };
    let initial_local = FileEndpoint::Local {
        path: PathBuf::from("C:\\Users\\24052"),
    };

    assert_eq!(
        local_files_endpoint(
            &target,
            Some(&local_target),
            None,
            Some("profile-a"),
            Some("C:\\session-current"),
            Some("C:\\saved-cwd"),
            Some(&initial_local),
        ),
        Some(FileEndpoint::Local {
            path: PathBuf::from("C:\\session-current"),
        })
    );
    assert_eq!(
        local_files_endpoint(
            &target,
            Some(&local_target),
            None,
            Some("profile-a"),
            None,
            Some("C:\\saved-cwd"),
            Some(&initial_local),
        ),
        Some(FileEndpoint::Local {
            path: PathBuf::from("C:\\saved-cwd"),
        })
    );
    assert_eq!(
        local_files_endpoint(
            &target,
            Some(&local_target),
            None,
            Some("profile-a"),
            None,
            None,
            Some(&initial_local),
        ),
        Some(FileEndpoint::Local {
            path: PathBuf::from("C:\\profile-start"),
        })
    );

    let target_without_directory = local_session_target(None);
    assert_eq!(
        local_files_endpoint(
            &target_without_directory,
            Some(&WorkspaceTargetRef::Local { profile_id: None }),
            None,
            None,
            None,
            None,
            Some(&initial_local),
        ),
        Some(initial_local.clone())
    );
    assert!(
        local_files_endpoint(
            &target_without_directory,
            Some(&WorkspaceTargetRef::Local { profile_id: None }),
            None,
            None,
            None,
            None,
            None,
        )
        .is_none()
    );
    assert!(
        local_files_endpoint(
            &target_without_directory,
            Some(&WorkspaceTargetRef::Ssh {
                host_id: HostId::new(),
            }),
            None,
            None,
            None,
            None,
            Some(&initial_local),
        )
        .is_none()
    );
    assert!(
        local_files_endpoint(
            &target_without_directory,
            Some(&local_target),
            None,
            Some("different-profile"),
            None,
            None,
            Some(&initial_local),
        )
        .is_none()
    );
    assert!(
        local_files_endpoint(
            &target_without_directory,
            Some(&WorkspaceTargetRef::Local { profile_id: None }),
            Some(&HostId::new()),
            None,
            None,
            None,
            Some(&initial_local),
        )
        .is_none()
    );
}

#[test]
fn file_target_requires_the_exact_ui_session_binding() {
    let session_id = SessionId::new();
    let tab_id = TabId::new();
    let pane_id = PaneId::new();
    let binding = UiSessionBinding {
        session_id: session_id.clone(),
        owner: SessionOwner::Ui {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        },
        session_generation: 3,
    };

    assert!(ui_binding_matches_pane(
        &binding,
        &session_id,
        &tab_id,
        &pane_id,
    ));
    assert!(!ui_binding_matches_pane(
        &binding,
        &session_id,
        &TabId::new(),
        &pane_id,
    ));
}

#[test]
fn file_target_requires_persisted_ssh_host_identity() {
    let host_id = HostId::new();
    let target = SessionTarget::Ssh(SshSessionTarget {
        host_id: host_id.clone(),
        working_directory: None,
        command: None,
    });
    assert!(ssh_files_endpoint(&target, None, None, None, None).is_none());
    assert!(
        ssh_files_endpoint(
            &target,
            Some(&WorkspaceTargetRef::Local { profile_id: None }),
            None,
            None,
            None,
        )
        .is_none()
    );
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
#[gpui_kit::test]
fn standard_paste_gestures_dispatch_once_to_the_focused_terminal(app: &mut TestAppContext) {
    use std::{cell::RefCell, rc::Rc};

    use gpui_kit::{ClipboardItem, KeyDownEvent, KeyUpEvent, Keystroke, component::WindowExt as _};
    use dustterm_terminal::{
        TerminalEngine, TerminalLimits,
        input::{KeyPhase, TerminalInputEvent, TerminalKey},
        snapshot::RenderSnapshotRequest,
    };

    use crate::root::pane_input::PaneTerminalInputEvent;

    let (runtime, root, visual) =
        crate::root::workspace_ui_tests::host_file_workspace_fixture(app, |services| services);
    visual.simulate_resize(size(px(1020.), px(720.)));
    settle_split_fixture(&runtime, visual);

    let tab = TabId::new();
    let pane = PaneId::new();
    let session = SessionId::new();
    let binding = split_binding(session.clone(), tab.clone(), pane.clone(), 1);
    let events = Rc::new(RefCell::new(Vec::new()));
    let observed = events.clone();
    let payload = "clipboard\nsecond line";
    let _subscription = visual.update(|window, app| {
        window.activate_window();
        app.write_to_clipboard(ClipboardItem::new_string(payload.to_owned()));
        let input = root.update(app, |root, cx| {
            let mut controller = WorkspaceController::from_missing().unwrap();
            controller
                .synchronize_snapshot(WorkspaceSessionSnapshot {
                    text_zoom: Default::default(),
                    active_tab_id: Some(tab.clone()),
                    focused_pane_id: Some(pane.clone()),
                    selected_machine_id: Some("local".to_owned()),
                    terminal_tabs: vec![WorkspaceSessionTab::Terminal {
                        id: tab.clone(),
                        tab_group_id: None,
                        title: "shell".to_owned(),
                        machine_id: "local".to_owned(),
                        layout: TerminalLayoutNode::pane(pane.clone()),
                    }],
                    terminal_panes: vec![split_workspace_pane(pane.clone())],
                    pinned_containers: Vec::new(),
                    tab_groups: BTreeMap::new(),
                })
                .unwrap();
            root.workspace_runtime =
                WorkspaceRuntime::from_snapshot(controller.snapshot()).unwrap();
            root.workspace_controller = Some(controller);
            root.workspace_load_pending = false;
            root.center_panel = CenterPanel::Terminal;
            let size = TerminalSize::default();
            root.workspace_runtime
                .install_session(&pane, session.clone(), split_session_target(), size)
                .unwrap();
            let mut engine =
                TerminalEngine::new(session.clone(), size, TerminalLimits::default()).unwrap();
            let mut snapshot = engine.render_snapshot(RenderSnapshotRequest::default());
            snapshot.modes.kitty_keyboard_flags = 0b01011;
            snapshot.modes.bracketed_paste = true;
            assert!(
                root.workspace_runtime
                    .accept_initial_snapshot(&pane, &session, snapshot)
                    .unwrap()
            );
            root.install_pane_input_handler(
                binding.clone(),
                split_command_context(&binding),
                window,
                cx,
            );
            let input = root.pane_input_handlers[&session].entity.clone();
            window.focus(&input.read(cx).focus_handle(), cx);
            root.refresh_workspace_views(cx);
            input
        });
        window.draw(app).clear(app);
        app.subscribe(&input, move |_, event: &PaneTerminalInputEvent, _| {
            if !matches!(event.event, TerminalInputEvent::Focus(_)) {
                observed
                    .borrow_mut()
                    .push((event.binding.clone(), event.event.clone()));
            }
        })
    });

    let mut assert_paste_gesture = |gesture: &'static str, main_key: &'static str| {
        events.borrow_mut().clear();
        let released_modifiers = Keystroke::parse(main_key).unwrap();
        visual.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse(gesture).unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        visual.simulate_event(KeyDownEvent {
            keystroke: released_modifiers.clone(),
            is_held: true,
            prefer_character_input: false,
        });
        visual.simulate_event(KeyUpEvent {
            keystroke: released_modifiers,
        });
        assert_eq!(
            events.borrow().as_slice(),
            &[(
                binding.clone(),
                TerminalInputEvent::Paste(payload.to_owned())
            )],
            "{gesture}"
        );
        visual.update(|window, app| {
            assert!(
                window.has_active_dialog(app),
            );
        });
        visual.simulate_event(KeyDownEvent {
            keystroke: Keystroke::parse("escape").unwrap(),
            is_held: false,
            prefer_character_input: false,
        });
        visual.update(|window, app| {
            assert!(!window.has_active_dialog(app));
            let focused = root
                .read(app)
                .pane_input_handlers
                .get(&session)
                .is_some_and(|registration| {
                    registration
                        .entity
                        .read(app)
                        .focus_handle()
                        .is_focused(window)
                });
            assert!(focused);
        });
    };
    assert_paste_gesture("shift-insert", "insert");
    #[cfg(target_os = "windows")]
    assert_paste_gesture("ctrl-shift-v", "v");

    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("insert").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    assert!(matches!(
        events.borrow().as_slice(),
        [_, (target, TerminalInputEvent::Key(event))]
            if target == &binding && event.key == TerminalKey::Insert && event.phase == KeyPhase::Press
    ));

    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let copy = KeyDownEvent {
                keystroke: Keystroke::parse("ctrl-shift-c").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            assert!(root.handle_terminal_history_key_down(binding.clone(), &copy, window, cx));
            let copy_status = root.status.clone();
            let held = KeyDownEvent {
                keystroke: Keystroke::parse("c").unwrap(),
                is_held: true,
                prefer_character_input: false,
            };
            assert!(root.handle_terminal_history_key_down(binding.clone(), &held, window, cx));
            assert_eq!(root.status, copy_status);

            root.retire_pane_input_handler_for_history(
                &binding.session_id,
                Some(binding.clone()),
                window,
                cx,
            );
            window.focus(&root.focus_handle, cx);
            let anchor_context = root.workspace_key_context(window, cx);
            assert!(anchor_context.contains(crate::terminal_input_handler::TERMINAL_INPUT_CONTEXT));

            let held_tab = KeyDownEvent {
                keystroke: Keystroke::parse("tab").unwrap(),
                is_held: true,
                prefer_character_input: false,
            };
            assert!(root.handle_terminal_history_key_down(binding.clone(), &held_tab, window, cx));
            assert!(
                root.focus_handle.is_focused(window),
            );

            root.status = None;
            let plain_char = KeyDownEvent {
                keystroke: Keystroke::parse("a").unwrap(),
                is_held: false,
                prefer_character_input: true,
            };
            assert!(root.handle_terminal_history_key_down(
                binding.clone(),
                &plain_char,
                window,
                cx
            ));
            assert_eq!(root.status, None);

            root.status = Some("The terminal session cannot be written to right now".into());
            root.retire_pane_input_handler_for_history(
                &binding.session_id,
                Some(binding.clone()),
                window,
                cx,
            );
            assert_eq!(
                root.terminal_view_bindings.get(&binding.session_id),
                Some(&binding)
            );
            assert_eq!(root.status, Some("The terminal session cannot be written to right now".into()));

            if let dustterm_domain::sessions::SessionOwner::Ui { tab_id, pane_id } = &binding.owner
            {
                root.remember_reconnect_pane_focus_intent(
                    tab_id.clone(),
                    pane_id.clone(),
                    binding.session_id.clone(),
                    window,
                    cx,
                );
            }
            let single_tab = KeyDownEvent {
                keystroke: Keystroke::parse("tab").unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            assert!(root.handle_terminal_history_key_down(
                binding.clone(),
                &single_tab,
                window,
                cx
            ));
            assert!(
                root.pending_pane_focus_intent.is_none(),
            );
        });
    });
}

#[gpui_kit::test]
fn sftp_panel_activity_tracks_dock_and_window_visibility(app: &mut TestAppContext) {
    let (runtime, _file_runtime, root, visual) = sftp_activity_fixture(app);
    visual.update(|window, app| {
        window.activate_window();
        root.update(app, |root, cx| {
            root.toggle_tool_rail_panel(ToolRailToolId::Sftp, window, cx);
            cx.notify();
        });
        window.draw(app).clear(app);
    });
    settle_split_fixture(&runtime, visual);
    let pane = visual
        .update(|_, app| root.read_with(app, |root, _| root.sftp_panel.clone()))
        .expect("SFTP panel is created when its tool is visible");
    assert!(
        visual.update(|_, app| pane.read(app).is_active_for_test()),
        "visible SFTP panel must be active"
    );

    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.right_dock_collapsed = true;
            cx.notify();
        });
        window.draw(app).clear(app);
    });
    settle_split_fixture(&runtime, visual);
    assert!(
        !visual.update(|_, app| pane.read(app).is_active_for_test()),
        "collapsing the right dock must deactivate the cached SFTP panel"
    );

    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.right_dock_collapsed = false;
            cx.notify();
        });
        window.draw(app).clear(app);
    });
    settle_split_fixture(&runtime, visual);
    assert!(
        visual.update(|_, app| pane.read(app).is_active_for_test()),
        "restoring the dock must reactivate the same SFTP entity"
    );

    visual.deactivate_window();
    visual.update(|window, app| {
        window.draw(app).clear(app);
    });
    settle_split_fixture(&runtime, visual);
    assert!(
        !visual.update(|_, app| pane.read(app).is_active_for_test()),
        "an inactive window must stop driving the SFTP entrance"
    );

    visual.update(|window, app| {
        window.activate_window();
        window.draw(app).clear(app);
    });
    settle_split_fixture(&runtime, visual);
    assert!(
        visual.update(|_, app| pane.read(app).is_active_for_test()),
        "window activation must restore SFTP activity without a new entity"
    );
}

fn sftp_activity_fixture(
    app: &mut TestAppContext,
) -> (
    tokio::runtime::Runtime,
    tokio::runtime::Runtime,
    Entity<crate::root::RootView>,
    &mut gpui_kit::VisualTestContext,
) {
    let (file_runtime, files, transfers, _, _) =
        crate::features::files::action_test_support::services();
    let (runtime, root, visual) =
        crate::root::workspace_ui_tests::host_file_workspace_fixture(app, move |mut services| {
            services.files = Some(files);
            services.transfers = Some(transfers);
            services.initial_file_endpoint = Some(FileEndpoint::Local {
                path: "C:/sftp-activity-fixture".into(),
            });
            services
        });
    (runtime, file_runtime, root, visual)
}

fn settle_split_fixture(
    runtime: &tokio::runtime::Runtime,
    visual: &mut gpui_kit::VisualTestContext,
) {
    for _ in 0..5 {
        visual.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
    }
}

fn split_binding(
    session_id: SessionId,
    tab_id: TabId,
    pane_id: PaneId,
    session_generation: u64,
) -> UiSessionBinding {
    UiSessionBinding {
        session_id,
        owner: SessionOwner::Ui { tab_id, pane_id },
        session_generation,
    }
}

fn split_command_context(binding: &UiSessionBinding) -> TerminalCommandContext {
    TerminalCommandContext {
        session_id: binding.session_id.clone(),
        owner: binding.owner.clone(),
        session_generation: binding.session_generation,
        prompt_epoch: 0,
        input_generation: 0,
        shell_dialect: RemoteShellDialect::Posix,
        prompt_ready: false,
        prompt_line_empty: false,
        alternate_screen: false,
        screen_epoch: 0,
        availability: TerminalCommandAvailability::Unavailable(
            TerminalCommandUnavailableReason::PromptNotReady,
        ),
    }
}

fn split_workspace_pane(id: PaneId) -> WorkspaceSessionPane {
    WorkspaceSessionPane {
        id,
        title: "shell".to_owned(),
        machine_id: "local".to_owned(),
        mode: WorkspacePaneMode::Local,
        target: Some(WorkspaceTargetRef::Local { profile_id: None }),
        remote_host_id: None,
        container_id: None,
        profile_id: None,
        shell: None,
        args: None,
        cwd: None,
        current_cwd: None,
        env: None,
        remote_command: None,
        tmux_binding: None,
        prompt: String::new(),
        status: WorkspaceMachineStatus::Online,
        latency_ms: None,
        local_machine_scope: Some(WorkspaceLocalMachineScope::Workspace),
        output_history: None,
    }
}

fn split_session_target() -> SessionTarget {
    SessionTarget::Local(LocalSessionTarget {
        program: OsString::from("fixture-shell"),
        args: Vec::new(),
        working_directory: None,
        environment: BTreeMap::new(),
    })
}

#[gpui_kit::test]
fn terminal_search_opens_via_ctrl_f_and_toggle_event_and_works_after_history_retire(
    app: &mut TestAppContext,
) {
    use crate::features::terminal_tools::{TerminalSearchEvent, TerminalToolsEvent};
    use crate::keybindings::KeybindingAction;
    use gpui_kit::{KeyDownEvent, KeyUpEvent, Keystroke, Modifiers};
    use dustterm_application::preferences::SettingsSnapshot;
    use dustterm_terminal::{
        engine::{TerminalEngine, TerminalLimits},
        snapshot::RenderSnapshotRequest,
    };
    use std::{cell::RefCell, rc::Rc};

    app.update(crate::init);
    let (runtime, root, visual) =
        crate::root::workspace_ui_tests::host_file_workspace_fixture(app, |services| services);
    visual.simulate_resize(size(px(1020.), px(720.)));
    settle_split_fixture(&runtime, visual);

    let tab = TabId::new();
    let pane = PaneId::new();
    let session = SessionId::new();
    let binding = split_binding(session.clone(), tab.clone(), pane.clone(), 1);
    visual.update(|window, app| {
        window.activate_window();
        root.update(app, |root, cx| {
            root.keybinding_runtime
                .update(&SettingsSnapshot::default().keybindings);
            let mut controller = WorkspaceController::from_missing().unwrap();
            controller
                .synchronize_snapshot(WorkspaceSessionSnapshot {
                    text_zoom: Default::default(),
                    active_tab_id: Some(tab.clone()),
                    focused_pane_id: Some(pane.clone()),
                    selected_machine_id: Some("local".to_owned()),
                    terminal_tabs: vec![WorkspaceSessionTab::Terminal {
                        id: tab.clone(),
                        tab_group_id: None,
                        title: "shell".to_owned(),
                        machine_id: "local".to_owned(),
                        layout: TerminalLayoutNode::pane(pane.clone()),
                    }],
                    terminal_panes: vec![split_workspace_pane(pane.clone())],
                    pinned_containers: Vec::new(),
                    tab_groups: BTreeMap::new(),
                })
                .unwrap();
            root.workspace_runtime =
                WorkspaceRuntime::from_snapshot(controller.snapshot()).unwrap();
            root.workspace_controller = Some(controller);
            root.workspace_load_pending = false;
            root.center_panel = CenterPanel::Terminal;
            let size = TerminalSize::default();
            root.workspace_runtime
                .install_session(&pane, session.clone(), split_session_target(), size)
                .unwrap();
            let mut engine =
                TerminalEngine::new(session.clone(), size, TerminalLimits::default()).unwrap();
            let snapshot = engine.render_snapshot(RenderSnapshotRequest::default());
            assert!(
                root.workspace_runtime
                    .accept_initial_snapshot(&pane, &session, snapshot)
                    .unwrap()
            );
            root.install_pane_input_handler(
                binding.clone(),
                split_command_context(&binding),
                window,
                cx,
            );
            let input = root.pane_input_handlers[&session].entity.clone();
            window.focus(&input.read(cx).focus_handle(), cx);
            root.refresh_workspace_views(cx);
        });
        window.draw(app).clear(app);
        window.draw(app).clear(app);
    });

    let search_shortcut = if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    };
    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse(search_shortcut).unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    visual.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("f").unwrap(),
    });
    settle_split_fixture(&runtime, visual);
    visual.update(|window, app| window.draw(app).clear(app));
    assert!(
        visual
            .debug_bounds("terminal-search-overlay-card-bounds")
            .is_some(),
        "Ctrl+F must mount the floating search card immediately"
    );

    let search_events = Rc::new(RefCell::new(Vec::new()));
    let recorded_search_events = search_events.clone();
    let _search_sub = visual.update(|window, app| {
        let search = root
            .read(app)
            .workspace_tools
            .get(&session)
            .and_then(|tools| tools.read(app).search_overlay())
            .expect("search overlay mounted");
        assert!(
            search.read(app).query_focus_handle(app).is_focused(window),
            "Ctrl+F must focus the search query input"
        );
        app.subscribe(&search, move |_, event: &TerminalSearchEvent, _| {
            recorded_search_events.borrow_mut().push(event.clone());
        })
    });

    let keydown_result = visual.update(|window, app| {
        window.dispatch_event(
            gpui_kit::PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke {
                    modifiers: Modifiers::default(),
                    key: "a".to_owned(),
                    key_char: Some("a".to_owned()),
                },
                is_held: false,
                prefer_character_input: false,
            }),
            app,
        )
    });
    assert!(
        keydown_result.propagate,
        "plain character KeyDown in search input must propagate for TranslateMessage/WM_CHAR"
    );

    visual.simulate_input("abc");
    visual.simulate_keystrokes("enter");
    settle_split_fixture(&runtime, visual);
    assert!(
        search_events.borrow().iter().any(|event| matches!(
            event,
            TerminalSearchEvent::Search {
                request,
                navigate: true,
                ..
            } if request.query == "abc"
        )),
        "Enter in search input must emit navigating Search event, got {:?}",
        search_events.borrow()
    );

    visual.update(|window, app| {
        let tools = root.read(app).workspace_tools[&session].clone();
        root.update(app, |root, cx| {
            root.handle_terminal_tools_event_from(
                tools.clone(),
                &TerminalToolsEvent::ToggleSearch {
                    session_id: session.clone(),
                },
                window,
                cx,
            );
        });
        window.draw(app).clear(app);
    });
    assert!(
        visual
            .debug_bounds("terminal-search-overlay-card-bounds")
            .is_none(),
        "ToggleSearch must close an open search overlay via Root"
    );

    visual.update(|window, app| {
        let tools = root.read(app).workspace_tools[&session].clone();
        root.update(app, |root, cx| {
            root.handle_terminal_tools_event_from(
                tools,
                &TerminalToolsEvent::ToggleSearch {
                    session_id: session.clone(),
                },
                window,
                cx,
            );
        });
        window.draw(app).clear(app);
    });
    assert!(
        visual
            .debug_bounds("terminal-search-overlay-card-bounds")
            .is_some(),
        "ToggleSearch must reopen search overlay via Root"
    );

    visual.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("escape").unwrap(),
        is_held: false,
        prefer_character_input: false,
    });
    settle_split_fixture(&runtime, visual);

    search_events.borrow_mut().clear();
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.retire_pane_input_handler_for_history(&session, Some(binding.clone()), window, cx);
            assert!(
                root.dispatch_keybinding_action(KeybindingAction::TerminalSearch, window, cx),
                "TerminalSearch keybinding action must support retired read-only history terminals"
            );
        });
        window.draw(app).clear(app);
    });
    assert!(
        visual
            .debug_bounds("terminal-search-overlay-card-bounds")
            .is_some(),
        "retired history terminal search must open immediately after retirement"
    );
    visual.simulate_input("hist");
    visual.simulate_keystrokes("enter");
    settle_split_fixture(&runtime, visual);
    assert!(
        search_events.borrow().iter().any(|event| matches!(
            event,
            TerminalSearchEvent::Search {
                request,
                navigate: true,
                ..
            } if request.query == "hist"
        )),
        "retired history terminal search must not stay suspended and must submit on Enter, got {:?}",
        search_events.borrow()
    );
}

#[gpui_kit::test]
fn closing_unfocused_split_pane_search_does_not_steal_active_pane_focus(app: &mut TestAppContext) {
    use dustterm_domain::workspace::SplitDirection;
    use dustterm_terminal::{
        engine::{TerminalEngine, TerminalLimits},
        snapshot::RenderSnapshotRequest,
    };

    app.update(crate::init);
    let (runtime, root, visual) =
        crate::root::workspace_ui_tests::host_file_workspace_fixture(app, |services| services);
    visual.simulate_resize(size(px(1020.), px(720.)));
    settle_split_fixture(&runtime, visual);

    let tab = TabId::new();
    let pane_a = PaneId::new();
    let pane_b = PaneId::new();
    let session_a = SessionId::new();
    let session_b = SessionId::new();
    let binding_a = split_binding(session_a.clone(), tab.clone(), pane_a.clone(), 1);
    let binding_b = split_binding(session_b.clone(), tab.clone(), pane_b.clone(), 1);
    let layout = TerminalLayoutNode::pane(pane_a.clone())
        .split_pane(
            &pane_a,
            pane_b.clone(),
            SplitDirection::Horizontal,
            "split-search-focus",
            false,
        )
        .unwrap();

    let focus_a = visual.update(|window, app| {
        window.activate_window();
        root.update(app, |root, cx| {
            let mut controller = WorkspaceController::from_missing().unwrap();
            controller
                .synchronize_snapshot(WorkspaceSessionSnapshot {
                    text_zoom: Default::default(),
                    active_tab_id: Some(tab.clone()),
                    focused_pane_id: Some(pane_a.clone()),
                    selected_machine_id: Some("local".to_owned()),
                    terminal_tabs: vec![WorkspaceSessionTab::Terminal {
                        id: tab.clone(),
                        tab_group_id: None,
                        title: "split".to_owned(),
                        machine_id: "local".to_owned(),
                        layout,
                    }],
                    terminal_panes: vec![
                        split_workspace_pane(pane_a.clone()),
                        split_workspace_pane(pane_b.clone()),
                    ],
                    pinned_containers: Vec::new(),
                    tab_groups: BTreeMap::new(),
                })
                .unwrap();
            root.workspace_runtime =
                WorkspaceRuntime::from_snapshot(controller.snapshot()).unwrap();
            root.workspace_controller = Some(controller);
            root.workspace_load_pending = false;
            root.center_panel = CenterPanel::Terminal;
            let size = TerminalSize::default();
            for (pane, session, binding) in [
                (&pane_a, &session_a, &binding_a),
                (&pane_b, &session_b, &binding_b),
            ] {
                root.workspace_runtime
                    .install_session(pane, session.clone(), split_session_target(), size)
                    .unwrap();
                let mut engine =
                    TerminalEngine::new(session.clone(), size, TerminalLimits::default()).unwrap();
                let snapshot = engine.render_snapshot(RenderSnapshotRequest::default());
                assert!(
                    root.workspace_runtime
                        .accept_initial_snapshot(pane, session, snapshot)
                        .unwrap()
                );
                root.install_pane_input_handler(
                    binding.clone(),
                    split_command_context(binding),
                    window,
                    cx,
                );
            }
            root.refresh_workspace_views(cx);
        });
        window.draw(app).clear(app);
        let focus_a = root.update(app, |root, cx| {
            assert!(root.open_terminal_search_for_binding(&binding_b, window, cx));
            let input_a = root.pane_input_handlers[&session_a].entity.clone();
            let focus_a = input_a.read(cx).focus_handle();
            window.focus(&focus_a, cx);
            root.refresh_workspace_views(cx);
            focus_a
        });
        window.draw(app).clear(app);
        focus_a
    });

    let close_bounds = visual
        .debug_bounds("terminal-search-close")
        .expect("pane_b search close button bounds");
    let close_center = gpui_kit::point(
        close_bounds.origin.x + close_bounds.size.width / 2.0,
        close_bounds.origin.y + close_bounds.size.height / 2.0,
    );
    visual.update(|window, _| assert!(focus_a.is_focused(window)));
    visual.simulate_mouse_down(
        close_center,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::none(),
    );
    visual.simulate_mouse_up(
        close_center,
        gpui_kit::MouseButton::Left,
        gpui_kit::Modifiers::none(),
    );
    settle_split_fixture(&runtime, visual);
    visual.update(|window, app| {
        window.draw(app).clear(app);
        assert!(
            focus_a.is_focused(window),
            "clicking × on an unfocused split pane's search bar must not steal focus from the active pane"
        );
        assert!(
            root.read(app).workspace_tools[&session_b]
                .read(app)
                .search_overlay()
                .is_none(),
            "clicking × must still close pane_b's search overlay"
        );
    });
}

#[test]
fn top_panel_escape_and_visibility_match_docked_rules() {
    let top_panels = ToolRailPanelSlots {
        top: Some(ToolRailToolId::Logs),
        ..ToolRailPanelSlots::default()
    };
    assert_eq!(
        docked_tool_panel_escape_target(
            "escape",
            ToolRailToolId::Logs,
            ToolRailPanelPlacement::Top,
            top_panels,
            false,
            false,
            false,
        ),
        Some(ToolRailToolId::Logs)
    );
    assert_eq!(
        docked_tool_panel_escape_target(
            "escape",
            ToolRailToolId::Ports,
            ToolRailPanelPlacement::Top,
            top_panels,
            false,
            false,
            false,
        ),
        None
    );
}
