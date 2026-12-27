//! Carries out what was chosen in Quick Open and the command palette.


use gpui_kit::{Context, FocusHandle, Window, component::WindowExt as _};
use dustterm_application::{
    preferences::ToolRailToolId,
    sessions::{
        TerminalCommandAvailability, UiInputProjection, UiSessionBinding, UiTerminalInputRequest,
    },
    workspace::WorkspaceSessionTab,
};
use dustterm_domain::{
    identity::{PaneId, TabId},
    sessions::SessionOwner,
};
use dustterm_terminal::input::TerminalInputEvent;

use crate::features::quick_open::{
    QuickOpenEvent, QuickOpenMode, QuickOpenOpenContext,
    QuickOpenSelection, QuickOpenTerminalTarget,
};

use super::{CenterPanel, RootView, SessionCommand, terminal_keyboard};

impl RootView {
    fn quick_open_blocked_by_other_modal(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        window.has_active_dialog(cx)
            || window.has_active_prompt()
            || self.pending_quit_intent.is_some()
            || self.quit_ready_intent.is_some()
            || self.connections_modal_is_active()
            || self.connection_prompt_modal_open
            || self.root_confirmation_owner.is_some()
            || self.snippet_editor_modal_open
            || self.split_target_picker.read(cx).is_open()
            || self
                .workspace_tabs_view
                .read(cx)
                .is_create_target_picker_open()
    }

    pub(super) fn open_quick_open(
        &mut self,
        mode: QuickOpenMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quick_open_blocked_by_other_modal(window, cx) {
            return;
        }
        let Some(view) = self.quick_open_view.clone() else {
            self.set_quick_open_status("Quick Open is unavailable.", cx);
            return;
        };
        if !self.quick_open_modal_open {
            self.quick_open_return_focus = window.focused(cx).filter(|focus| {
                !self
                    .pane_input_handlers
                    .values()
                    .any(|registration| registration.entity.read(cx).focus_handle() == *focus)
            });
        }
        let context = self.quick_open_open_context();
        view.update(cx, |view, cx| view.open(mode, context, window, cx));
        self.quick_open_modal_open = true;
    }

    fn quick_open_terminal_binding_is_active(&self, binding: &UiSessionBinding) -> bool {
        if self
            .pane_input_handlers
            .get(&binding.session_id)
            .is_some_and(|registration| registration.binding == *binding)
        {
            return match &binding.owner {
                SessionOwner::Ui { .. } => self.is_active_suggestion_binding(binding),
                SessionOwner::Service { .. } => false,
            };
        }
        if self.terminal_snapshot_for_binding(binding).is_none() {
            return false;
        }
        match &binding.owner {
            SessionOwner::Ui { tab_id, pane_id } => {
                self.workspace_controller
                    .as_ref()
                    .is_some_and(|controller| {
                        let snapshot = controller.snapshot();
                        snapshot.active_tab_id.as_ref() == Some(tab_id)
                            && snapshot.focused_pane_id.as_ref() == Some(pane_id)
                    })
            }
            SessionOwner::Service { .. } => false,
        }
    }

    fn quick_open_open_context(&self) -> QuickOpenOpenContext {
        let workspace = self
            .workspace_controller
            .as_ref()
            .map(|controller| controller.snapshot().clone());
        let terminal_binding = self.focused_terminal_session_id().and_then(|session_id| {
            let binding = self
                .pane_input_handlers
                .get(&session_id)
                .map(|registration| registration.binding.clone())
                .or_else(|| self.terminal_view_bindings.get(&session_id).cloned())?;
            (binding.session_id == session_id
                && self.quick_open_terminal_binding_is_active(&binding))
            .then_some(binding)
        });
        let terminal = terminal_binding.as_ref().and_then(|binding| {
            let context = self.suggestion_context_for_binding(binding)?;
            (context.prompt_line_empty
                && context.session_id == binding.session_id
                && context.owner == binding.owner
                && context.session_generation == binding.session_generation)
                .then_some(QuickOpenTerminalTarget {
                    binding: binding.clone(),
                    context,
                })
        });
        let action_shortcuts = crate::keybindings::effective_runtime_shortcuts(
            self.settings_snapshot
                .as_ref()
                .map(|settings| settings.keybindings.as_slice())
                .unwrap_or(&[]),
            crate::keybindings::KeybindingPlatform::current(),
        );
        QuickOpenOpenContext {
            workspace,
            terminal,
            terminal_binding,
            action_shortcuts,
        }
    }

    pub(super) fn handle_quick_open_event(
        &mut self,
        event: &QuickOpenEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .quick_open_view
            .as_ref()
            .is_some_and(|view| view.read(cx).is_open())
        {
            return;
        }
        self.quick_open_modal_open = false;
        self.clear_keybinding_chord();
        let return_focus = self.quick_open_return_focus.take();
        let binding = match event {
            QuickOpenEvent::Dismissed { origin_binding } => origin_binding.as_ref(),
            QuickOpenEvent::Selected {
                terminal_binding, ..
            } => terminal_binding.as_ref(),
        };
        self.restore_quick_open_focus_or_root(return_focus.as_ref(), binding, window, cx);
        match event {
            QuickOpenEvent::Dismissed { .. } => {}
            QuickOpenEvent::Selected {
                selection,
                origin,
                terminal_binding,
            } => match selection {
                QuickOpenSelection::Action(action) => {
                    if *action == crate::keybindings::KeybindingAction::TerminalSearch {
                        let Some(binding) = terminal_binding.as_ref() else {
                            self.set_quick_open_status(
                                "No terminal target was captured when the palette opened.",
                                cx,
                            );
                            return;
                        };
                        if !self.open_terminal_search_for_binding(binding, window, cx) {
                            self.set_quick_open_status(
                                "The captured terminal closed or reconnected; no other terminal was selected.",
                                cx,
                            );
                        }
                    } else if *action == crate::keybindings::KeybindingAction::TerminalPaste {
                        let Some(binding) = terminal_binding.as_ref() else {
                            self.set_quick_open_status(
                                "No terminal target was captured when the palette opened.",
                                cx,
                            );
                            return;
                        };
                        if !self.restore_quick_open_focus(binding, window, cx) {
                            self.set_quick_open_status(
                                "The captured terminal closed or reconnected; no other terminal was selected.",
                                cx,
                            );
                            return;
                        }
                        let Some(input_handler) = self
                            .pane_input_handlers
                            .get(&binding.session_id)
                            .filter(|registration| registration.binding == *binding)
                            .map(|registration| registration.entity.clone())
                        else {
                            self.set_quick_open_status(
                                "The captured terminal input target is unavailable; no other terminal was selected.",
                                cx,
                            );
                            return;
                        };
                        if !terminal_keyboard::paste_bound_terminal(
                            self,
                            binding,
                            input_handler,
                            cx,
                        ) {
                            self.set_quick_open_status(
                                "The captured terminal input target is unavailable; clipboard text was not pasted.",
                                cx,
                            );
                        }
                    } else if *action
                        == crate::keybindings::KeybindingAction::TerminalClearScrollback
                    {
                        let Some(binding) = terminal_binding.as_ref() else {
                            self.set_quick_open_status(
                                "No terminal target was captured when the palette opened.",
                                cx,
                            );
                            return;
                        };
                        let restored = self.restore_quick_open_focus(binding, window, cx)
                            || self.focus_terminal_history_target(binding, window, cx);
                        if !restored {
                            self.set_quick_open_status(
                                "The captured terminal closed or reconnected; no other terminal was selected.",
                                cx,
                            );
                            return;
                        }
                        self.clear_scrollback_for_binding(binding.clone(), cx);
                    } else if action.requires_terminal_binding() {
                        let Some(binding) = terminal_binding.as_ref() else {
                            self.set_quick_open_status(
                                "No terminal target was captured when the palette opened.",
                                cx,
                            );
                            return;
                        };
                        let restored = self.restore_quick_open_focus(binding, window, cx)
                            || (!matches!(
                                action,
                                crate::keybindings::KeybindingAction::TerminalDetachTabToNewWindow
                                    | crate::keybindings::KeybindingAction::TerminalDuplicateTab
                            ) && self.focus_terminal_history_target(binding, window, cx));
                        if !restored {
                            self.set_quick_open_status("The captured terminal is unavailable or does not support this workspace action.", cx);
                            return;
                        }
                        self.dispatch_keybinding_action(*action, window, cx);
                    } else {
                        self.dispatch_keybinding_action(*action, window, cx);
                    }
                }
                QuickOpenSelection::Host(host_id) => {
                    self.select_quick_open_host(host_id, cx);
                }
                QuickOpenSelection::Tab(tab_id) => {
                    self.activate_quick_open_tab(tab_id, window, cx);
                }
                QuickOpenSelection::Pane { tab_id, pane_id } => {
                    self.focus_quick_open_pane(tab_id, pane_id, window, cx);
                }
                QuickOpenSelection::CurrentDirectory {
                    tab_id,
                    pane_id,
                    path,
                } => self.focus_quick_open_directory(tab_id, pane_id, path, window, cx),
                QuickOpenSelection::WorkspaceFile(tab_id) => {
                    self.activate_quick_open_file(tab_id, window, cx);
                }
                QuickOpenSelection::HistoryCommand(command) => {
                    self.insert_quick_open_history(command, origin.as_deref(), window, cx);
                }
                QuickOpenSelection::Snippet(id) => {
                    self.open_quick_open_snippet(id, window, cx);
                }
                QuickOpenSelection::Workflow(id) => {
                    self.open_quick_open_workflow(id, window, cx);
                }
            },
        }
    }

    fn restore_quick_open_focus_or_root(
        &mut self,
        return_focus: Option<&FocusHandle>,
        binding: Option<&UiSessionBinding>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(focus) = return_focus.filter(|focus| self.focus_handle.contains(focus, window))
        {
            window.focus(focus, cx);
            return;
        }
        if !binding.is_some_and(|binding| self.restore_quick_open_focus(binding, window, cx)) {
            window.focus(&self.focus_handle, cx);
        }
    }

    fn restore_quick_open_focus(
        &mut self,
        binding: &UiSessionBinding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let target_is_current = match &binding.owner {
            SessionOwner::Ui { .. } => self.is_active_suggestion_binding(binding),
            SessionOwner::Service { .. } => false,
        };
        if !target_is_current {
            return false;
        }
        let Some(registration) = self.pane_input_handlers.get(&binding.session_id) else {
            return false;
        };
        if registration.binding != *binding {
            return false;
        }
        window.focus(&registration.entity.read(cx).focus_handle(), cx);
        self.set_reported_focus_session(Some(binding.session_id.clone()), cx);
        true
    }

    fn select_quick_open_host(
        &mut self,
        host_id: &dustterm_domain::identity::HostId,
        cx: &mut Context<Self>,
    ) {
        if !self.reveal_host_in_navigation(host_id, cx) {
            self.set_quick_open_status("This host no longer exists. Refresh and try again.", cx);
        }
    }

    fn activate_quick_open_tab(
        &mut self,
        tab_id: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let exists = self
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| {
                controller
                    .snapshot()
                    .terminal_tabs
                    .iter()
                    .any(|tab| tab.id() == tab_id)
            });
        if !exists {
            self.set_quick_open_status("That workspace tab has closed; search again.", cx);
            return;
        }
        let event = crate::features::workspace_tabs::WorkspaceTabEvent::Activate(tab_id.clone());
        if self.handle_workspace_tab_event(&event, window, cx) {
            self.activate_workspace_tab(tab_id, window, cx);
        }
    }

    fn focus_quick_open_pane(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let exists = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| {
                controller
                    .snapshot()
                    .terminal_tabs
                    .iter()
                    .find(|tab| tab.id() == tab_id)
                    .and_then(WorkspaceSessionTab::terminal_layout)
            })
            .is_some_and(|layout| layout.contains_pane(pane_id));
        if !exists {
            self.set_quick_open_status("That terminal pane no longer exists; search again.", cx);
            return;
        }
        self.focus_workspace_pane(tab_id.clone(), pane_id.clone(), window, cx);
    }

    fn focus_quick_open_directory(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        path: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let matches_current = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| {
                controller
                    .snapshot()
                    .terminal_panes
                    .iter()
                    .find(|pane| &pane.id == pane_id)
            })
            .is_some_and(|pane| {
                pane.current_cwd.as_deref().or(pane.cwd.as_deref()) == Some(path)
                    && self
                        .workspace_controller
                        .as_ref()
                        .and_then(|controller| {
                            controller
                                .snapshot()
                                .terminal_tabs
                                .iter()
                                .find(|tab| tab.id() == tab_id)
                                .and_then(WorkspaceSessionTab::terminal_layout)
                        })
                        .is_some_and(|layout| layout.contains_pane(pane_id))
            });
        if !matches_current {
            self.set_quick_open_status("The terminal directory changed; search again.", cx);
            return;
        }
        self.focus_workspace_pane(tab_id.clone(), pane_id.clone(), window, cx);
    }

    fn activate_quick_open_file(
        &mut self,
        tab_id: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_file = self
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| {
                controller.snapshot().terminal_tabs.iter().any(|tab| {
                    tab.id() == tab_id
                        && matches!(
                            tab,
                            WorkspaceSessionTab::FileWorkspace { .. }
                                | WorkspaceSessionTab::WorkspaceFile { .. }
                        )
                })
            });
        if !is_file {
            self.set_quick_open_status("That workspace file is no longer open; search again.", cx);
            return;
        }
        self.activate_quick_open_tab(tab_id, window, cx);
    }

    fn insert_quick_open_history(
        &mut self,
        command: &str,
        origin: Option<&QuickOpenTerminalTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(origin) = origin.filter(|origin| {
            origin.context.prompt_line_empty
                && origin.context.availability == TerminalCommandAvailability::Available
                && origin.binding.session_id == origin.context.session_id
                && origin.binding.owner == origin.context.owner
                && origin.binding.session_generation == origin.context.session_generation
        }) else {
            self.set_quick_open_status(
                "The original terminal must still have the same clean, trusted prompt.",
                cx,
            );
            return;
        };
        let is_current = self
            .suggestion_context_for_binding(&origin.binding)
            .is_some_and(|context| {
                context.version() == origin.context.version() && context.prompt_line_empty
            })
            && self
                .pane_input_handlers
                .get(&origin.binding.session_id)
                .is_some_and(|registration| registration.binding == origin.binding);
        if !is_current || !history_command_is_safe(command) {
            self.set_quick_open_status(
                "The command or terminal target changed; no text was inserted.",
                cx,
            );
            return;
        }

        if let Some(registration) = self.pane_input_handlers.get(&origin.binding.session_id) {
            window.focus(&registration.entity.read(cx).focus_handle(), cx);
        }
        self.set_reported_focus_session(Some(origin.binding.session_id.clone()), cx);
        let request = UiTerminalInputRequest {
            binding: origin.binding.clone(),
            expected_context: Some(origin.context.version()),
            projection: UiInputProjection::Tracked,
            event: TerminalInputEvent::Text(command.to_owned()),
        };
        if !self.enqueue_session_command(
            SessionCommand::UiInput(Box::new(super::session_queue::UiInputWork::new(
                request, None,
            ))),
            cx,
        ) {
            self.set_quick_open_status("The terminal input queue rejected the command text.", cx);
        }
    }

    fn open_quick_open_snippet(
        &mut self,
        id: &str,
        cx_window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_tool_panel_visible(ToolRailToolId::Snippets, cx_window, cx);
        let Some(commands) = self.commands_view.clone() else {
            self.set_quick_open_status("The snippet editor is unavailable.", cx);
            return;
        };
        let id = id.to_owned();
        commands.update(cx, |view, cx| view.open_snippet_by_id(id, cx_window, cx));
    }

    fn open_quick_open_workflow(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_tool_panel_visible(ToolRailToolId::Snippets, window, cx);
        let Some(commands) = self.commands_view.clone() else {
            self.set_quick_open_status("The workflow editor is unavailable.", cx);
            return;
        };
        let id = id.to_owned();
        commands.update(cx, |view, cx| view.open_workflow_by_id(id, window, cx));
    }

    pub(super) fn ensure_tool_panel_visible(
        &mut self,
        tool: ToolRailToolId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_tool_rail_active_tab();
        if tool == ToolRailToolId::Snippets && self.center_panel == CenterPanel::Commands {
            self.open_snippets_content(window, cx);
            return;
        }
        let settings = self.current_tool_rail_settings();
        let slots = self.tool_rail_state.project(&settings).panels;
        if super::workbench::tool_rail_panel_mounted(self, slots, tool, window, cx) {
            return;
        }
        let has_slot = slots.attached == Some(tool)
            || slots.left == Some(tool)
            || slots.bottom == Some(tool)
            || slots.center == Some(tool);
        if has_slot && !(slots.attached == Some(tool) && self.right_dock_collapsed) {
            self.show_compact_tool_panel(tool, window, cx);
        } else {
            self.toggle_tool_rail_panel(tool, window, cx);
            let slots = self.tool_rail_state.project(&settings).panels;
            let has_slot = slots.attached == Some(tool)
                || slots.left == Some(tool)
                || slots.bottom == Some(tool)
                || slots.center == Some(tool);
            if has_slot && !super::workbench::tool_rail_panel_mounted(self, slots, tool, window, cx)
            {
                self.show_compact_tool_panel(tool, window, cx);
            }
        }
    }

    fn set_quick_open_status(&mut self, english: &'static str, cx: &mut Context<Self>) {
        self.status = Some(crate::locale::text(english));
        cx.notify();
    }
}

fn history_command_is_safe(command: &str) -> bool {
    !command.trim().is_empty()
        && command.chars().count() <= 8_000
        && command.len() <= 32_000
        && !command.chars().any(char::is_control)
}
