//! Hosts the snippet editor dialog.

use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::{
    AnyElement, ClickEvent, Context, Entity, IntoElement, StatefulInteractiveElement as _, Window,
    div, prelude::*, px,
};

use crate::features::commands::{CommandsView, SnippetTerminalFillCompleted};
use crate::theme::ThemeTokens;
use dustterm_application::preferences::ToolRailToolId;

use super::RootView;

pub(super) fn focus_terminal_after_fill(
    root: &mut RootView,
    commands: &Entity<CommandsView>,
    event: &SnippetTerminalFillCompleted,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    if root.center_panel != super::CenterPanel::Terminal
        || root.tool_panel_focus_is_blocked_except_snippet_editor(
            window,
            cx,
            event.snippet_editor_generation.is_some(),
        )
        || root.quick_open_modal_open
        || window.focused(cx) != event.expected_focus
        || root
            .commands_view
            .as_ref()
            .is_none_or(|current| current.entity_id() != commands.entity_id())
        || !commands
            .read(cx)
            .snippet_terminal_fill_completion_is_current(event)
        || root.current_commands_target(cx).0.as_ref() != Some(&event.binding)
        || (event.snippet_editor_generation.is_none()
            && root.logical_focused_terminal_view_binding(cx).as_ref() != Some(&event.binding))
    {
        return;
    }
    let panels = root
        .tool_rail_state
        .clone()
        .project(&root.current_tool_rail_settings())
        .panels;
    if ![panels.attached, panels.left, panels.bottom, panels.center]
        .contains(&Some(ToolRailToolId::Snippets))
    {
        return;
    }
    let Some(handler) = root
        .pane_input_handlers
        .get(&event.binding.session_id)
        .filter(|registration| registration.binding == event.binding)
        .map(|registration| registration.entity.clone())
    else {
        return;
    };
    let Some(tools) = root.workspace_tools.get(&event.binding.session_id).cloned() else {
        return;
    };
    if event.snippet_editor_generation.is_some() {
        commands.update(cx, |view, cx| view.close_snippet_editor(cx));
        if commands.read(cx).snippet_editor_open() {
            return;
        }
        sync_visibility(root, false, false, window, cx);
        root.snippet_editor_modal_generation = root.snippet_editor_modal_generation.wrapping_add(1);
    }
    root.focus_terminal_canvas_target(&event.binding, handler, tools, window, cx);
}

pub(super) fn is_open(root: &RootView) -> bool {
    root.snippet_editor_modal_open
}

pub(super) fn sync_visibility(
    root: &mut RootView,
    open: bool,
    focus_command_draft: bool,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    if root.snippet_editor_modal_open == open {
        if open {
            let generation = root.snippet_editor_modal_generation;
            cx.on_next_frame(window, move |root, window, cx| {
                if root.snippet_editor_modal_open
                    && root.snippet_editor_modal_generation == generation
                    && !root.connections_modal_is_active()
                    && !window.has_active_prompt()
                    && let Some(commands) = root.commands_view.clone()
                {
                    commands.update(cx, |commands, cx| {
                        commands.focus_snippet_overlay(window, cx)
                    });
                }
            });
        }
        return;
    }

    root.snippet_editor_modal_generation = root.snippet_editor_modal_generation.wrapping_add(1);
    let generation = root.snippet_editor_modal_generation;
    root.snippet_editor_modal_open = open;
    if open {
        root.clear_pending_pane_focus();
        root.snippet_editor_modal_return_focus = window.focused(cx);
        window.focus(&root.snippet_editor_modal_focus_handle, cx);
        cx.notify();
        let root_entity = cx.entity();
        window.on_next_frame(move |window, app| {
            root_entity.update(app, |root, cx| {
                if !root.snippet_editor_modal_open
                    || root.snippet_editor_modal_generation != generation
                    || root.connections_modal_is_active()
                {
                    return;
                }
                if let Some(commands) = root.commands_view.clone() {
                    commands.update(cx, |commands, cx| {
                        commands.focus_snippet_overlay(window, cx);
                    });
                }
            });
        });
    } else {
        let return_focus = root.snippet_editor_modal_return_focus.take();
        cx.notify();
        if focus_command_draft || return_focus.is_some() {
            let root_entity = cx.entity();
            window.on_next_frame(move |window, app| {
                root_entity.update(app, |root, cx| {
                    if root.snippet_editor_modal_open
                        || root.snippet_editor_modal_generation != generation
                        || root.connections_modal_is_active()
                        || window.has_active_prompt()
                    {
                        return;
                    }
                    if focus_command_draft {
                        let focused_command = root.commands_view.clone().is_some_and(|commands| {
                            commands
                                .update(cx, |commands, cx| commands.focus_command_draft(window, cx))
                        });
                        if focused_command {
                            return;
                        }
                    }
                    if let Some(return_focus) = return_focus {
                        if root.focus_handle.contains(&return_focus, window) {
                            window.focus(&return_focus, cx);
                        } else {
                            window.focus(&root.focus_handle, cx);
                        }
                    } else {
                        window.focus(&root.focus_handle, cx);
                    }
                });
            });
        }
    }
}

pub(super) fn handle_escape(root: &mut RootView, cx: &mut Context<RootView>) {
    if let Some(commands) = root.commands_view.clone() {
        commands.update(cx, |commands, cx| commands.handle_snippet_editor_escape(cx));
    }
}

pub(super) fn render_overlay(
    root: &mut RootView,
    theme: ThemeTokens,
    window: &mut Window,
    cx: &mut Context<RootView>,
) -> Option<AnyElement> {
    let commands = root.commands_view.clone()?;
    if !root.snippet_editor_modal_open || !commands.read(cx).snippet_overlay_open() {
        return None;
    }

    let dialog = commands.update(cx, |commands, cx| {
        commands
            .render_snippet_overlay_modal(theme, window, cx)
            .into_any_element()
    });
    let backdrop_commands = commands.clone();
    let focus_handle = root.snippet_editor_modal_focus_handle.clone();
    let editor_open = commands.read(cx).snippet_editor_open();
    let max_surface_height = px((window.viewport_size().height.as_f32() - 48.0)
        .clamp(0.0, if editor_open { 576.0 } else { 544.0 }));

    Some((div()
            .id("workbench-snippet-editor-modal-overlay")
            .absolute()
            .inset_0()
            .occlude()
            .p(px(16.))
            .flex()
            .items_center()
            .justify_center()
            .bg(theme.dialog_scrim)
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                backdrop_commands.update(cx, |commands, cx| {
                    commands.close_snippet_overlay(cx);
                });
            }))
            .child((div()
                    .id("workbench-snippet-editor-modal-surface")
                    .w_full()
                    .max_w(px(672.))
                    .max_h(max_surface_height)
                    .when(editor_open, |surface| surface.h(max_surface_height))
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .occlude()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(theme.radius_dialog)
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.floating_surface)
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(dialog)
                    .focus_trap("workbench-snippet-editor-focus-trap", &focus_handle)).into_any_element())
            .into_any_element()).into_any_element())
}

pub(super) fn suspended_renderer() -> AnyElement {
    div()
        .id("workbench-snippet-editor-suspended-slot")
        .size_full()
        .into_any_element()
}
