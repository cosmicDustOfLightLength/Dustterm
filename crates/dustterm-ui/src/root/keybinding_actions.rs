//! Runs the actions of keyboard shortcuts.

use gpui_kit::{Context, SharedString, Window};
use dustterm_application::{
    AppError, PublicErrorCode, preferences::ToolRailToolId, sessions::UiSessionBinding,
    workspace::WorkspaceSessionTab,
};
use dustterm_domain::{
    identity::{PaneId, TabId},
    sessions::SessionOwner,
    workspace::{PaneNavigationDirection, SplitDirection, SplitLayoutSizes, TerminalLayoutNode},
};

use crate::{
    features::{
        workspace_panes::WorkspacePaneEvent,
        workspace_tabs::{
            WorkspaceTabEvent, WorkspaceTabProjection, append_preferences_tab_projection,
            append_shared_sftp_workbench_projection,
        },
    },
    keybindings::KeybindingAction,
    terminal_metrics::TerminalMetrics,
};

use super::{
    CenterPanel, QuitIntent, RootView, TerminalTargetRequest, terminal_input_modal_blocked,
    terminal_keyboard, workspace_render::WorkspaceRenderEvent,
};

const TEXT_ZOOM_SAVE_DELAY: std::time::Duration = std::time::Duration::from_millis(500);

impl RootView {
    pub(super) fn refresh_transient_terminal(&mut self, cx: &mut Context<Self>) {
        if let Some((tab_id, _)) = self.active_terminal_pane()
            && let Some(render) = self.workspace_renders.get(&tab_id).cloned()
        {
            render.update(cx, |render, cx| render.invalidate_pane_contents(cx));
        }
        cx.notify();
    }

    pub(super) fn adjust_terminal_zoom(&mut self, delta: i8, cx: &mut Context<Self>) {
        let Some((tab_id, _)) = self.active_terminal_pane() else {
            return;
        };
        let size = self.tab_metrics(&tab_id).with_zoom_delta(delta).font_size;
        let zoom = (size - self.terminal_metrics.font_size).round() as i8;
        self.set_text_zoom(&tab_id, zoom, cx);
    }

    /// Every tab keeps its own text size, also after the program is started again.
    fn set_text_zoom(&mut self, tab_id: &TabId, zoom: i8, cx: &mut Context<Self>) {
        let Some(controller) = self.workspace_controller.as_mut() else {
            return;
        };
        if controller.text_zoom(tab_id) == zoom {
            return;
        }
        controller.set_text_zoom(tab_id, zoom);
        self.refresh_transient_terminal(cx);
        // The wheel turns many times in a row; one save after the last turn is enough.
        self.text_zoom_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TEXT_ZOOM_SAVE_DELAY).await;
            let _ = this.update(cx, |root, cx| root.persist_workspace_snapshot(cx));
        }));
    }

    pub(super) fn tab_metrics(&self, tab_id: &TabId) -> TerminalMetrics {
        let zoom = self
            .workspace_controller
            .as_ref()
            .map_or(0, |controller| controller.text_zoom(tab_id));
        if zoom == 0 {
            return self.terminal_metrics.clone();
        }
        self.zoomed_metrics
            .borrow_mut()
            .entry(zoom)
            .or_insert_with(|| self.terminal_metrics.with_zoom_delta(zoom))
            .clone()
    }

    pub(super) fn clear_scrollback_for_binding(
        &mut self,
        binding: UiSessionBinding,
        cx: &mut Context<Self>,
    ) {
        if self.terminal_view_bindings.get(&binding.session_id) != Some(&binding) {
            self.set_action_status(
                "The terminal target is stale; scrollback was not cleared.",
                cx,
            );
            return;
        }
        self.cancel_quick_select_for_session(&binding.session_id, cx);
        self.cancel_keyboard_copy_for_session(&binding.session_id, cx);
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let callback_binding = binding.clone();
        cx.spawn(async move |root, cx| {
            let result = executor
                .run(move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled("clear_scrollback_cancelled"));
                    }
                    sessions.clear_scrollback_ui(binding).await
                })
                .await;
            let _ = root.update(cx, |root, cx| {
                let binding_still_current = root
                    .terminal_view_bindings
                    .get(&callback_binding.session_id)
                    == Some(&callback_binding);
                match result {
                    Ok(()) => {
                        if binding_still_current {
                            match &callback_binding.owner {
                                SessionOwner::Ui { tab_id, pane_id } => {
                                    if root.workspace_runtime.pane(pane_id).is_some_and(|pane| {
                                        pane.tab_id == *tab_id
                                            && pane.session_id.as_ref()
                                                == Some(&callback_binding.session_id)
                                    }) {
                                        root.request_workspace_pane_snapshot(
                                            tab_id.clone(),
                                            pane_id.clone(),
                                            cx,
                                        );
                                    }
                                }
                                SessionOwner::Service { .. } => {}
                            }
                            root.refresh_transient_terminal(cx);
                        }
                    }
                    Err(error) => {
                        let code = error.public_code();
                        if binding_still_current
                            || matches!(
                                code,
                                PublicErrorCode::Cancelled | PublicErrorCode::Conflict
                            )
                        {
                            root.status = Some(clear_scrollback_error_status(code));
                            cx.notify();
                        }
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn dispatch_keybinding_action(
        &mut self,
        action: KeybindingAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        tracing::info!(name = action.id(), "action");
        match action {
            KeybindingAction::ApplicationQuit => {
                self.request_quit(QuitIntent::Exit, cx);
            }
            KeybindingAction::WorkspaceNewWindow => {
                if self.window_coordinator.is_some() && !self.host_shutdown_requested {
                    cx.emit(super::RootViewEvent::OpenNewWindow);
                } else {
                    self.set_action_status("A new window is currently unavailable.", cx);
                }
            }
            KeybindingAction::WorkspaceQuickOpen => {
                self.open_quick_open(
                    crate::features::quick_open::QuickOpenMode::QuickOpen,
                    window,
                    cx,
                );
            }
            KeybindingAction::WorkspaceCommandPalette => {
                self.open_quick_open(
                    crate::features::quick_open::QuickOpenMode::CommandPalette,
                    window,
                    cx,
                );
            }
            KeybindingAction::SettingsOpen => {
                self.open_preferences_tab(window, cx);
            }
            KeybindingAction::SettingsKeybindings => {
                self.open_preferences_tab(window, cx);
                if self.preferences_tab_is_selected() {
                    self.preferences_panel
                        .update(cx, |panel, cx| panel.select_keybindings(cx));
                }
            }
            KeybindingAction::TerminalFocus => {
                self.set_center_panel(CenterPanel::Terminal, window, cx);
            }
            KeybindingAction::TerminalSearch => {
                let Some(session_id) = self.focused_terminal_session_id() else {
                    self.status = Some(crate::locale::text(
                        "There is no focused terminal to search.",
                    ));
                    cx.notify();
                    return true;
                };
                let Some(binding) = self
                    .pane_input_handlers
                    .get(&session_id)
                    .map(|registration| registration.binding.clone())
                    .or_else(|| self.terminal_view_bindings.get(&session_id).cloned())
                else {
                    self.status = Some(crate::locale::text(
                        "The focused terminal input target is not ready.",
                    ));
                    cx.notify();
                    return true;
                };
                if !self.open_terminal_search_for_binding(&binding, window, cx) {
                    self.set_action_status(
                        "The terminal search target is stale or unavailable.",
                        cx,
                    );
                }
            }
            KeybindingAction::TerminalClearScrollback => {
                let Some(binding) = self.logical_focused_terminal_view_binding(cx) else {
                    self.set_action_status("There is no focused terminal to clear.", cx);
                    return true;
                };
                self.clear_scrollback_for_binding(binding, cx);
            }
            KeybindingAction::TerminalPaste => {
                if terminal_input_modal_blocked(false, self.quick_open_modal_open) {
                    return true;
                }
                let Some(binding) = self.logical_focused_pane_binding(cx) else {
                    self.set_action_status(
                        "There is no focused terminal input target for pasting.",
                        cx,
                    );
                    return true;
                };
                let Some(input_handler) = self
                    .pane_input_handlers
                    .get(&binding.session_id)
                    .filter(|registration| registration.binding == binding)
                    .map(|registration| registration.entity.clone())
                else {
                    self.set_action_status("The focused terminal input target is not ready.", cx);
                    return true;
                };
                if !terminal_keyboard::paste_bound_terminal(self, &binding, input_handler, cx) {
                    self.set_action_status(
                        "The focused terminal input target is stale; clipboard text was not pasted.",
                        cx,
                    );
                }
            }
            KeybindingAction::TerminalNewTab => {
                self.create_terminal_for_target(
                    TerminalTargetRequest::ProfileDefaultLocal,
                    window,
                    cx,
                );
            }
            KeybindingAction::TerminalDetachTabToNewWindow => {
                let Some(tab_id) = self.active_terminal_tab_id() else {
                    self.set_action_status("There is no terminal tab to move.", cx);
                    return true;
                };
                self.request_window_transfer(tab_id, cx);
            }
            KeybindingAction::TerminalCloseTab => {
                if self.preferences_tab_is_selected() {
                    self.request_close_preferences_tab(window, cx);
                    return true;
                }
                if self.shared_sftp_workbench_is_selected() {
                    let tab_id = self.sftp_workbench_tab_id.clone();
                    self.request_workspace_tab_close_with_confirmation(tab_id, window, cx);
                    return true;
                }
                let Some(tab_id) = self.active_terminal_tab_id() else {
                    self.set_action_status("There is no active terminal tab to close.", cx);
                    return true;
                };
                self.request_workspace_tab_close_with_confirmation(tab_id, window, cx);
            }
            KeybindingAction::TerminalClosePane => {
                let Some((tab_id, pane_id)) = self.active_terminal_pane() else {
                    self.set_action_status("There is no active terminal pane to close.", cx);
                    return true;
                };
                self.handle_workspace_render_event(
                    WorkspaceRenderEvent::Pane {
                        tab_id,
                        event: WorkspacePaneEvent::Close(pane_id),
                    },
                    window,
                    cx,
                );
            }
            KeybindingAction::TerminalSplitHorizontal | KeybindingAction::TerminalSplitVertical => {
                let Some((tab_id, pane_id)) = self.active_terminal_pane() else {
                    self.set_action_status("There is no active terminal pane to split.", cx);
                    return true;
                };
                let direction = if action == KeybindingAction::TerminalSplitHorizontal {
                    SplitDirection::Horizontal
                } else {
                    SplitDirection::Vertical
                };
                self.handle_workspace_render_event(
                    WorkspaceRenderEvent::Pane {
                        tab_id,
                        event: WorkspacePaneEvent::Split {
                            pane_id,
                            direction,
                            before: false,
                        },
                    },
                    window,
                    cx,
                );
            }
            KeybindingAction::TerminalPreviousTab => {
                self.activate_adjacent_workspace_tab(true, window, cx);
            }
            KeybindingAction::TerminalNextTab => {
                self.activate_adjacent_workspace_tab(false, window, cx);
            }
            KeybindingAction::TerminalJumpPreviousPrompt
            | KeybindingAction::TerminalJumpNextPrompt => {
                self.jump_to_adjacent_prompt(
                    action == KeybindingAction::TerminalJumpPreviousPrompt,
                    cx,
                );
            }
            KeybindingAction::TerminalDuplicateTab => {
                self.duplicate_current_terminal(window, cx);
            }
            KeybindingAction::TerminalCopyLastCommandOutput => {
                self.copy_last_command_output(cx);
            }
            KeybindingAction::TerminalToggleCopyMode => {
                self.toggle_keyboard_copy_mode(cx);
            }
            KeybindingAction::TerminalQuickSelect => {
                self.start_quick_select(cx);
            }
            KeybindingAction::TerminalToggleSessionLog => {
                self.toggle_keyboard_session_log(window, cx);
            }
            KeybindingAction::TerminalToggleBroadcast => {
                let Some((tab_id, _)) = self.active_terminal_pane() else {
                    self.set_action_status("There is no terminal pane to synchronize.", cx);
                    return true;
                };
                self.handle_workspace_broadcast_bar_event(
                    crate::features::workspace_broadcast::WorkspaceBroadcastBarEvent::ToggleSync {
                        tab_id,
                    },
                    window,
                    cx,
                );
            }
            KeybindingAction::TerminalZoomIn | KeybindingAction::TerminalZoomOut => {
                let delta = if action == KeybindingAction::TerminalZoomIn {
                    1
                } else {
                    -1
                };
                self.adjust_terminal_zoom(delta, cx);
            }
            KeybindingAction::TerminalZoomReset => {
                if let Some((tab_id, _)) = self.active_terminal_pane() {
                    self.set_text_zoom(&tab_id, 0, cx);
                }
            }
            KeybindingAction::TerminalFocusPaneUp
            | KeybindingAction::TerminalFocusPaneDown
            | KeybindingAction::TerminalFocusPaneLeft
            | KeybindingAction::TerminalFocusPaneRight => {
                let direction = match action {
                    KeybindingAction::TerminalFocusPaneUp => PaneNavigationDirection::Up,
                    KeybindingAction::TerminalFocusPaneDown => PaneNavigationDirection::Down,
                    KeybindingAction::TerminalFocusPaneLeft => PaneNavigationDirection::Left,
                    _ => PaneNavigationDirection::Right,
                };
                self.focus_adjacent_terminal_pane(direction, window, cx);
            }
            KeybindingAction::TerminalResizePaneUp
            | KeybindingAction::TerminalResizePaneDown
            | KeybindingAction::TerminalResizePaneLeft
            | KeybindingAction::TerminalResizePaneRight => {
                let direction = match action {
                    KeybindingAction::TerminalResizePaneUp => PaneNavigationDirection::Up,
                    KeybindingAction::TerminalResizePaneDown => PaneNavigationDirection::Down,
                    KeybindingAction::TerminalResizePaneLeft => PaneNavigationDirection::Left,
                    _ => PaneNavigationDirection::Right,
                };
                self.resize_adjacent_terminal_pane(direction, window, cx);
            }
            KeybindingAction::TerminalTogglePaneZoom => {
                let Some((tab_id, pane_id)) = self.active_terminal_pane() else {
                    self.set_action_status("There is no terminal pane to zoom.", cx);
                    return true;
                };
                let changed = self
                    .workspace_renders
                    .get(&tab_id)
                    .cloned()
                    .is_some_and(|render| {
                        render.update(cx, |render, cx| render.toggle_pane_zoom(&pane_id, cx))
                    });
                if !changed {
                    self.set_action_status("This pane cannot be zoomed or restored.", cx);
                }
            }
            KeybindingAction::TerminalSelectTab1
            | KeybindingAction::TerminalSelectTab2
            | KeybindingAction::TerminalSelectTab3
            | KeybindingAction::TerminalSelectTab4
            | KeybindingAction::TerminalSelectTab5
            | KeybindingAction::TerminalSelectTab6
            | KeybindingAction::TerminalSelectTab7
            | KeybindingAction::TerminalSelectTab8
            | KeybindingAction::TerminalSelectTab9 => {
                let index = match action {
                    KeybindingAction::TerminalSelectTab1 => 0,
                    KeybindingAction::TerminalSelectTab2 => 1,
                    KeybindingAction::TerminalSelectTab3 => 2,
                    KeybindingAction::TerminalSelectTab4 => 3,
                    KeybindingAction::TerminalSelectTab5 => 4,
                    KeybindingAction::TerminalSelectTab6 => 5,
                    KeybindingAction::TerminalSelectTab7 => 6,
                    KeybindingAction::TerminalSelectTab8 => 7,
                    _ => 8,
                };
                self.activate_workspace_tab_at(index, window, cx);
            }
            KeybindingAction::ToolTmux => {
                self.activate_tool_rail_panel_from_shortcut(ToolRailToolId::Tmux, window, cx);
            }
            KeybindingAction::ToolContainers => {
                self.activate_tool_rail_panel_from_shortcut(ToolRailToolId::Containers, window, cx);
            }
            KeybindingAction::ToolSystem => {
                self.activate_tool_rail_panel_from_shortcut(ToolRailToolId::System, window, cx);
            }
            KeybindingAction::ToolSftp => {
                self.activate_tool_rail_panel_from_shortcut(ToolRailToolId::Sftp, window, cx);
            }
            KeybindingAction::ToolPorts => {
                self.activate_tool_rail_panel_from_shortcut(ToolRailToolId::Ports, window, cx);
            }
            KeybindingAction::ToolSnippets => {
                self.activate_tool_rail_panel_from_shortcut(ToolRailToolId::Snippets, window, cx);
            }
            KeybindingAction::ToolLogs => {
                self.activate_tool_rail_panel_from_shortcut(ToolRailToolId::Logs, window, cx);
            }
        }
        true
    }

    fn duplicate_current_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab_id) = self.visible_workspace_tab_id() {
            self.duplicate_terminal_tab(&tab_id, window, cx);
        }
    }

    /// Opens another tab with the same host. In a split tab the focused pane counts.
    pub(super) fn duplicate_terminal_tab(
        &mut self,
        tab_id: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(pane_id) = self.main_pane_of_tab(tab_id) else {
            return;
        };
        let Some(pane) = self.workspace_runtime.pane(&pane_id) else {
            return;
        };
        if pane.phase != super::RuntimePanePhase::Ready {
            self.set_action_status("This terminal is not ready to duplicate.", cx);
            return;
        }
        if pane.transient || pane.external_lease.is_some() {
            self.set_action_status("A temporary connection cannot be duplicated.", cx);
            return;
        }
        let Some(target) = pane.target.clone() else {
            return;
        };
        let request = match target {
            dustterm_domain::sessions::SessionTarget::Local(target) => {
                TerminalTargetRequest::DirectLocal { target }
            }
            dustterm_domain::sessions::SessionTarget::Serial(_) => {
                self.set_action_status("A serial port can be open in one tab only.", cx);
                return;
            }
            other => {
                let Some(host_id) = pane.persisted.remote_host_id.clone() else {
                    self.set_action_status(
                        "This terminal has no host target that can be duplicated.",
                        cx,
                    );
                    return;
                };
                TerminalTargetRequest::ExplicitHost {
                    host_id,
                    target: other,
                }
            }
        };
        self.create_terminal_for_target(request, window, cx);
    }

    fn active_terminal_tab_id(&self) -> Option<TabId> {
        let snapshot = self.workspace_controller.as_ref()?.snapshot();
        let tab_id = self.visible_workspace_tab_id()?;
        snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == &tab_id && matches!(tab, WorkspaceSessionTab::Terminal { .. }))
            .map(|tab| tab.id().clone())
    }

    fn active_terminal_pane(&self) -> Option<(TabId, PaneId)> {
        let tab_id = self.visible_workspace_tab_id()?;
        let pane_id = self.main_pane_of_tab(&tab_id)?;
        Some((tab_id, pane_id))
    }

    fn main_pane_of_tab(&self, tab_id: &TabId) -> Option<PaneId> {
        let snapshot = self.workspace_controller.as_ref()?.snapshot();
        let tab = snapshot.terminal_tabs.iter().find(|tab| {
            tab.id() == tab_id && matches!(tab, WorkspaceSessionTab::Terminal { .. })
        })?;
        let layout = tab.terminal_layout()?;
        snapshot
            .focused_pane_id
            .as_ref()
            .filter(|pane_id| layout.contains_pane(pane_id))
            .cloned()
            .or_else(|| layout.pane_ids().into_iter().next())
    }

    fn focus_adjacent_terminal_pane(
        &mut self,
        direction: PaneNavigationDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((tab_id, pane_id)) = self.active_terminal_pane() else {
            self.set_action_status("There is no terminal pane to focus.", cx);
            return;
        };
        let adjacent = self.workspace_controller.as_ref().and_then(|controller| {
            controller
                .snapshot()
                .terminal_tabs
                .iter()
                .find(|tab| tab.id() == &tab_id)
                .and_then(WorkspaceSessionTab::terminal_layout)
                .and_then(|layout| layout.adjacent_pane(&pane_id, direction))
        });
        if let Some(adjacent) = adjacent {
            self.focus_workspace_pane(tab_id, adjacent, window, cx);
        }
    }

    fn resize_adjacent_terminal_pane(
        &mut self,
        direction: PaneNavigationDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const RESIZE_STEP_PERCENT: f64 = 5.0;
        let Some((tab_id, pane_id)) = self.active_terminal_pane() else {
            return;
        };
        let layout = self.workspace_controller.as_ref().and_then(|controller| {
            controller
                .snapshot()
                .terminal_tabs
                .iter()
                .find(|tab| tab.id() == &tab_id)
                .and_then(WorkspaceSessionTab::terminal_layout)
                .cloned()
        });
        let Some(layout) = layout else {
            return;
        };
        match layout.adjust_pane_split_ratio(&pane_id, direction, RESIZE_STEP_PERCENT) {
            Ok(Some(adjusted)) => {
                if let Some((split_id, sizes)) = changed_split_sizes(&layout, &adjusted) {
                    self.handle_workspace_render_event(
                        WorkspaceRenderEvent::Pane {
                            tab_id: tab_id.clone(),
                            event: WorkspacePaneEvent::Resize { split_id, sizes },
                        },
                        window,
                        cx,
                    );
                    let accepted = self.workspace_controller.as_ref().and_then(|controller| {
                        controller
                            .snapshot()
                            .terminal_tabs
                            .iter()
                            .find(|tab| tab.id() == &tab_id)
                            .and_then(WorkspaceSessionTab::terminal_layout)
                    }) == Some(&adjusted);
                    if accepted && let Some(render) = self.workspace_renders.get(&tab_id).cloned() {
                        render.update(cx, |render, cx| render.reset_resizable_after_keyboard(cx));
                    }
                }
            }
            Ok(None) => {}
            Err(error) => {
                self.status = Some(error.to_string().into());
                cx.notify();
            }
        }
    }

    fn activate_workspace_tab_at(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut projections = self
            .workspace_controller
            .as_ref()
            .map(|controller| controller.tab_projections())
            .unwrap_or_default();
        if self.sftp_workbench_tab_open {
            append_shared_sftp_workbench_projection(
                &mut projections,
                &self.sftp_workbench_tab_id,
                self.shared_sftp_workbench_is_selected(),
            );
        }
        if self.preferences_tab_open {
            append_preferences_tab_projection(
                &mut projections,
                &self.preferences_tab_id,
                self.preferences_tab_is_selected(),
            );
        }
        let Some(projection) = projections.get(index) else {
            return;
        };
        let tab_id = projection.id.clone();
        if self.visible_workspace_tab_id().as_ref() == Some(&tab_id) {
            return;
        }
        let temporary = projection.kind.is_transient();
        if self.handle_workspace_tab_event(&WorkspaceTabEvent::Activate(tab_id.clone()), window, cx)
            && !temporary
        {
            self.activate_workspace_tab(&tab_id, window, cx);
        }
    }

    fn activate_adjacent_workspace_tab(
        &mut self,
        previous: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_controller.is_none()
            && !self.sftp_workbench_tab_open
            && !self.preferences_tab_open
        {
            self.set_action_status("The workspace has not loaded yet.", cx);
            return;
        }
        let mut projections = self
            .workspace_controller
            .as_ref()
            .map(|controller| controller.tab_projections())
            .unwrap_or_default();
        if self.sftp_workbench_tab_open {
            append_shared_sftp_workbench_projection(
                &mut projections,
                &self.sftp_workbench_tab_id,
                self.shared_sftp_workbench_is_selected(),
            );
        }
        if self.preferences_tab_open {
            append_preferences_tab_projection(
                &mut projections,
                &self.preferences_tab_id,
                self.preferences_tab_is_selected(),
            );
        }
        let active_tab_id = self.visible_workspace_tab_id();
        let Some(tab_id) =
            adjacent_workspace_tab_id(&projections, active_tab_id.as_ref(), previous)
        else {
            self.set_action_status("There are no workspace tabs to switch to.", cx);
            return;
        };
        if active_tab_id.as_ref() == Some(&tab_id) {
            return;
        }

        let is_transient = projections
            .iter()
            .any(|projection| projection.id == tab_id && projection.kind.is_transient());
        let activation_accepted = self.handle_workspace_tab_event(
            &WorkspaceTabEvent::Activate(tab_id.clone()),
            window,
            cx,
        );
        if activation_accepted && !is_transient {
            self.activate_workspace_tab(&tab_id, window, cx);
        }
    }

    pub(super) fn set_action_status(&mut self, en_us: &'static str, cx: &mut Context<Self>) {
        self.status = Some(crate::locale::text(en_us));
        cx.notify();
    }
}

fn clear_scrollback_error_status(code: PublicErrorCode) -> SharedString {
    match code {
        PublicErrorCode::Cancelled => {
            crate::locale::text("Clearing terminal scrollback was cancelled.")
        }
        PublicErrorCode::Conflict => crate::locale::text(
            "The terminal reconnected or became stale; scrollback was not cleared.",
        ),
        PublicErrorCode::NotFound => {
            crate::locale::text("The terminal session is closed; scrollback could not be cleared.")
        }
        PublicErrorCode::Unsupported => {
            crate::locale::text("Clearing scrollback is not supported for this terminal session.")
        }
        _ => crate::locale::text("Failed to clear terminal scrollback."),
    }
}

fn changed_split_sizes(
    before: &TerminalLayoutNode,
    after: &TerminalLayoutNode,
) -> Option<(String, SplitLayoutSizes)> {
    match (before, after) {
        (
            TerminalLayoutNode::Split {
                id,
                children,
                sizes,
                ..
            },
            TerminalLayoutNode::Split {
                id: next_id,
                children: next_children,
                sizes: next_sizes,
                ..
            },
        ) if id == next_id => {
            if sizes != next_sizes {
                return next_sizes.clone().map(|sizes| (id.clone(), sizes));
            }
            children
                .iter()
                .zip(next_children)
                .find_map(|(left, right)| changed_split_sizes(left, right))
        }
        _ => None,
    }
}

fn adjacent_workspace_tab_id(
    projections: &[WorkspaceTabProjection],
    active_tab_id: Option<&TabId>,
    previous: bool,
) -> Option<TabId> {
    let count = projections.len();
    if count == 0 {
        return None;
    }

    let current_index = active_tab_id.and_then(|active| {
        projections
            .iter()
            .position(|projection| &projection.id == active)
    });
    let next_index = match (current_index, previous) {
        (Some(0), true) => count - 1,
        (Some(index), true) => index - 1,
        (Some(index), false) if index == count - 1 => 0,
        (Some(index), false) => index + 1,
        (None, true) => count - 1,
        (None, false) => 0,
    };

    Some(projections[next_index].id.clone())
}

#[cfg(test)]
#[path = "../../tests/unit/root_keybinding_actions.rs"]
mod tests;
