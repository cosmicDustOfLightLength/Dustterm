//! Right-click menu of the terminal; it acts on the session it was opened for.

use gpui_kit::{
    App, Context, Entity, Window,
    assets::IconName,
    component::{
        WindowExt as _,
        menu::{PopupMenu, PopupMenuItem},
    },
};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{
    identity::{PaneId, TabId},
    sessions::SessionOwner,
    workspace::SplitDirection,
};
use dustterm_terminal::input::{
    InputModifiers, KeyPhase, TerminalInputEvent, TerminalKey, TerminalKeyEvent,
};

use crate::{
    features::terminal_filter::FILTER_SELECTED,
    features::terminal_tools::{TerminalToolsEvent, TerminalToolsView},
    features::workspace_panes::WorkspacePaneEvent,
    root::{
        RootView, RuntimePanePhase, pane_input::PaneTerminalInputHandler,
        workspace_render::WorkspaceRenderEvent,
    },
    terminal_interaction::TerminalRightClickAction,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TerminalContextMenuAction {
    CopySelection,
    ClearSelection,
    SelectAll,
    Paste,
    Search,
    Filter,
    FilterSelection,
    ClearScrollback,
    ClearScreen,
    Split {
        direction: SplitDirection,
        before: bool,
    },
    Disconnect,
    Close,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TerminalContextMenuOutcome {
    Completed,
    TargetChanged,
    SelectionChanged,
    InputRejected,
}

/// The action with its current shortcut, such as "Clear terminal and scrollback [Ctrl+Shift+X]".
pub(crate) fn clear_terminal_label(shortcut: Option<&str>) -> gpui_kit::SharedString {
    let label = crate::locale::text("Clear terminal and scrollback");
    match shortcut {
        Some(shortcut) => format!("{label} [{shortcut}]").into(),
        None => label,
    }
}

pub(crate) fn build_terminal_context_menu(
    mut menu: PopupMenu,
    root: Entity<RootView>,
    input_handler: Option<Entity<PaneTerminalInputHandler>>,
    tools: Entity<TerminalToolsView>,
    binding: UiSessionBinding,
    has_selection: bool,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let serial_port = match &binding.owner {
        SessionOwner::Ui { pane_id, .. } => root.read(cx).pane_is_serial_port(pane_id),
        SessionOwner::Service { .. } => false,
    };
    if has_selection {
        menu = menu.item(context_menu_item(
            crate::locale::text("Copy"),
            root.clone(),
            input_handler.clone(),
            tools.clone(),
            binding.clone(),
            TerminalContextMenuAction::CopySelection,
        ));
        if serial_port {
            menu = menu.item(context_menu_item(
                crate::locale::text(FILTER_SELECTED),
                root.clone(),
                input_handler.clone(),
                tools.clone(),
                binding.clone(),
                TerminalContextMenuAction::FilterSelection,
            ));
        }
        menu = menu
            .item(context_menu_item(
                crate::locale::text("Clear selection"),
                root.clone(),
                input_handler.clone(),
                tools.clone(),
                binding.clone(),
                TerminalContextMenuAction::ClearSelection,
            ))
            .separator();
    }

    menu = menu.item(context_menu_item(
        crate::locale::text("Select all"),
        root.clone(),
        input_handler.clone(),
        tools.clone(),
        binding.clone(),
        TerminalContextMenuAction::SelectAll,
    ));
    menu = menu.separator();
    if let Some(input_handler) = input_handler.as_ref() {
        menu = menu.item(context_menu_item(
            crate::locale::text("Paste"),
            root.clone(),
            Some(input_handler.clone()),
            tools.clone(),
            binding.clone(),
            TerminalContextMenuAction::Paste,
        ));
    }
    menu = menu.item(context_menu_item(
        crate::locale::text("Search terminal"),
        root.clone(),
        input_handler.clone(),
        tools.clone(),
        binding.clone(),
        TerminalContextMenuAction::Search,
    ));
    if let SessionOwner::Ui { pane_id, .. } = &binding.owner
        && serial_port
    {
        let label = if root.read(cx).terminal_filters.contains_key(pane_id) {
            "Close the filter"
        } else {
            "Filter lines"
        };
        menu = menu.item(context_menu_item(
            crate::locale::text(label),
            root.clone(),
            input_handler.clone(),
            tools.clone(),
            binding.clone(),
            TerminalContextMenuAction::Filter,
        ));
    }
    menu = menu.separator().item(context_menu_item(
        clear_terminal_label(root.read(cx).clear_terminal_shortcut.as_deref()),
        root.clone(),
        input_handler.clone(),
        tools.clone(),
        binding.clone(),
        TerminalContextMenuAction::ClearScrollback,
    ));
    if let Some(input_handler) = input_handler.as_ref() {
        menu = menu.item(context_menu_item(
            crate::locale::text("Send Ctrl+L"),
            root.clone(),
            Some(input_handler.clone()),
            tools.clone(),
            binding.clone(),
            TerminalContextMenuAction::ClearScreen,
        ));
    }
    let SessionOwner::Ui { tab_id, pane_id } = &binding.owner else {
        return menu;
    };
    let (connected, split) = {
        let root = root.read(cx);
        (
            root.pane_connected(pane_id),
            root.tab_pane_ids(tab_id).len() > 1,
        )
    };
    let item = |label, action| {
        context_menu_item(
            crate::locale::text(label),
            root.clone(),
            input_handler.clone(),
            tools.clone(),
            binding.clone(),
            action,
        )
    };
    if !serial_port {
        menu = menu.separator();
        for (action, en) in terminal_split_menu_actions() {
            menu = menu.item(item(en, action));
        }
    }
    menu = menu.separator();
    if let Some(connected) = connected {
        menu = menu.item(
            item("Disconnect", TerminalContextMenuAction::Disconnect).disabled(!connected),
        );
    }
    let close = if split { "Close pane" } else { "Close tab" };
    menu.item(item(close, TerminalContextMenuAction::Close).danger())
}

fn terminal_split_menu_actions() -> [(TerminalContextMenuAction, &'static str); 4] {
    use SplitDirection::{Horizontal, Vertical};
    [
        (
            TerminalContextMenuAction::Split {
                direction: Horizontal,
                before: false,
            },
            "Split right",
        ),
        (
            TerminalContextMenuAction::Split {
                direction: Horizontal,
                before: true,
            },
            "Split left",
        ),
        (
            TerminalContextMenuAction::Split {
                direction: Vertical,
                before: false,
            },
            "Split below",
        ),
        (
            TerminalContextMenuAction::Split {
                direction: Vertical,
                before: true,
            },
            "Split above",
        ),
    ]
}

fn icon(action: TerminalContextMenuAction) -> IconName {
    use TerminalContextMenuAction as Action;
    match action {
        Action::CopySelection => IconName::Copy,
        Action::ClearSelection => IconName::SquareX,
        Action::SelectAll => IconName::SquareDashed,
        Action::Paste => IconName::ClipboardPaste,
        Action::Search => IconName::Search,
        Action::Filter | Action::FilterSelection => IconName::ListFilter,
        Action::ClearScrollback => IconName::Eraser,
        Action::ClearScreen => IconName::Keyboard,
        Action::Split {
            direction: SplitDirection::Horizontal,
            before,
        } => {
            if before {
                IconName::PanelLeft
            } else {
                IconName::PanelRight
            }
        }
        Action::Split {
            direction: SplitDirection::Vertical,
            before,
        } => {
            if before {
                IconName::PanelTop
            } else {
                IconName::PanelBottom
            }
        }
        Action::Disconnect => IconName::Unplug,
        Action::Close => IconName::X,
    }
}

fn context_menu_item(
    label: impl Into<gpui_kit::SharedString>,
    root: Entity<RootView>,
    input_handler: Option<Entity<PaneTerminalInputHandler>>,
    tools: Entity<TerminalToolsView>,
    binding: UiSessionBinding,
    action: TerminalContextMenuAction,
) -> PopupMenuItem {
    PopupMenuItem::new(label).icon(icon(action)).on_click(move |_, window, cx| {
        let binding = binding.clone();
        let input_handler = input_handler.clone();
        let tools = tools.clone();
        root.update(cx, |root, cx| {
            let outcome = root.handle_terminal_context_menu_action(
                binding,
                input_handler,
                tools,
                action,
                window,
                cx,
            );
            let english = match outcome {
                TerminalContextMenuOutcome::Completed => return,
                TerminalContextMenuOutcome::TargetChanged => {
                    "The terminal target changed; reopen the context menu."
                }
                TerminalContextMenuOutcome::SelectionChanged => {
                    "The terminal selection changed; reopen the context menu."
                }
                TerminalContextMenuOutcome::InputRejected => {
                    "The terminal rejected this input; verify the target and retry."
                }
            };
            root.status = Some(crate::locale::text(english));
            cx.notify();
        });
    })
}

impl RootView {
    pub(crate) fn handle_terminal_canvas_right_click(
        &mut self,
        binding: UiSessionBinding,
        input_handler: Option<Entity<PaneTerminalInputHandler>>,
        tools: Entity<TerminalToolsView>,
        action: TerminalRightClickAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let target_is_registered = if action == TerminalRightClickAction::Menu {
            terminal_context_view_target_is_registered(self, &binding, &tools, cx)
        } else {
            input_handler.as_ref().is_some_and(|input_handler| {
                terminal_context_target_is_registered(self, &binding, input_handler, &tools, cx)
            })
        };
        if !target_is_registered {
            return false;
        }
        if terminal_right_click_requires_focus(action) {
            let Some(input_handler) = input_handler.as_ref() else {
                return false;
            };
            if !self.focus_terminal_canvas_target(
                &binding,
                input_handler.clone(),
                tools.clone(),
                window,
                cx,
            ) {
                return false;
            }
        }

        match action {
            TerminalRightClickAction::Menu | TerminalRightClickAction::FocusOnly => true,
            TerminalRightClickAction::Paste => {
                let Some(input_handler) = input_handler else {
                    return false;
                };
                if !terminal_context_target_is_current(self, &binding, &input_handler, &tools, cx) {
                    return false;
                }
                let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
                    return true;
                };
                if text.is_empty() {
                    return true;
                }
                if !terminal_context_target_is_current(self, &binding, &input_handler, &tools, cx) {
                    return false;
                }
                input_handler.update(cx, |handler, cx| {
                    handler.emit_input_event(TerminalInputEvent::Paste(text), cx)
                })
            }
        }
    }

    pub(crate) fn focus_terminal_canvas_target(
        &mut self,
        binding: &UiSessionBinding,
        input_handler: Entity<PaneTerminalInputHandler>,
        tools: Entity<TerminalToolsView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !terminal_context_target_is_registered(self, binding, &input_handler, &tools, cx) {
            return false;
        }
        let already_focused = self.focused_terminal_session_id().as_ref()
            == Some(&binding.session_id)
            && input_handler.read(cx).focus_handle().is_focused(window);
        if already_focused {
            return true;
        }
        self.focus_terminal_context_target(binding, window, cx)
            && terminal_context_target_is_current(self, binding, &input_handler, &tools, cx)
    }

    fn handle_terminal_context_menu_action(
        &mut self,
        binding: UiSessionBinding,
        input_handler: Option<Entity<PaneTerminalInputHandler>>,
        tools: Entity<TerminalToolsView>,
        action: TerminalContextMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TerminalContextMenuOutcome {
        if self.workspace_modal_active(window, cx)
            || self.quit_ready_intent.is_some()
            || window.has_active_dialog(cx)
            || window.has_active_prompt()
        {
            return TerminalContextMenuOutcome::TargetChanged;
        }

        let read_only_action = matches!(
            action,
            TerminalContextMenuAction::CopySelection
                | TerminalContextMenuAction::ClearSelection
                | TerminalContextMenuAction::SelectAll
                | TerminalContextMenuAction::Search
                | TerminalContextMenuAction::Filter
                | TerminalContextMenuAction::FilterSelection
                | TerminalContextMenuAction::ClearScrollback
                | TerminalContextMenuAction::Split { .. }
                | TerminalContextMenuAction::Disconnect
                | TerminalContextMenuAction::Close
        );
        let target_is_active = if read_only_action {
            terminal_context_view_target_is_active(self, &binding, &tools, cx)
        } else {
            input_handler.as_ref().is_some_and(|input_handler| {
                terminal_context_menu_target_is_active(self, &binding, input_handler, &tools, cx)
            })
        };
        if !target_is_active {
            return TerminalContextMenuOutcome::TargetChanged;
        }

        if action == TerminalContextMenuAction::ClearScreen
            && let Some(input_handler) = input_handler.as_ref()
            && (!self.focus_terminal_canvas_target(
                &binding,
                input_handler.clone(),
                tools.clone(),
                window,
                cx,
            ) || !terminal_context_target_is_current(self, &binding, input_handler, &tools, cx))
        {
            return TerminalContextMenuOutcome::TargetChanged;
        }

        if split_menu_action_requires_terminal_focus(action)
            && let Some(input_handler) = input_handler.as_ref()
            && (!self.focus_terminal_context_target(&binding, window, cx)
                || !terminal_context_target_is_current(self, &binding, input_handler, &tools, cx))
        {
            return TerminalContextMenuOutcome::TargetChanged;
        }

        if terminal_context_menu_requires_target_anchor(action)
            && !self.anchor_terminal_context_menu_target(&binding, &tools, window, cx)
        {
            return TerminalContextMenuOutcome::TargetChanged;
        }

        match action {
            TerminalContextMenuAction::ClearScreen => {
                let Some(input_handler) = input_handler else {
                    return TerminalContextMenuOutcome::InputRejected;
                };
                if input_handler.update(cx, |handler, cx| {
                    handler.emit_input_event(clear_screen_input_event(), cx)
                }) {
                    TerminalContextMenuOutcome::Completed
                } else {
                    TerminalContextMenuOutcome::InputRejected
                }
            }
            TerminalContextMenuAction::ClearScrollback => {
                self.clear_scrollback_for_binding(binding, cx);
                TerminalContextMenuOutcome::Completed
            }
            TerminalContextMenuAction::Search => {
                if self.open_terminal_search_for_binding(&binding, window, cx) {
                    TerminalContextMenuOutcome::Completed
                } else {
                    TerminalContextMenuOutcome::TargetChanged
                }
            }
            TerminalContextMenuAction::FilterSelection => {
                self.filter_selected_text(binding, window, cx);
                TerminalContextMenuOutcome::Completed
            }
            TerminalContextMenuAction::Filter => {
                if let SessionOwner::Ui { pane_id, .. } = binding.owner {
                    self.toggle_terminal_filter(pane_id, window, cx);
                }
                TerminalContextMenuOutcome::Completed
            }
            TerminalContextMenuAction::SelectAll => {
                self.start_select_all_for_binding(binding, tools, cx);
                TerminalContextMenuOutcome::Completed
            }
            TerminalContextMenuAction::Paste => {
                if self.handle_terminal_canvas_right_click(
                    binding,
                    input_handler,
                    tools,
                    TerminalRightClickAction::Paste,
                    window,
                    cx,
                ) {
                    TerminalContextMenuOutcome::Completed
                } else {
                    TerminalContextMenuOutcome::TargetChanged
                }
            }
            TerminalContextMenuAction::Disconnect => {
                if let SessionOwner::Ui { tab_id, pane_id } = binding.owner {
                    self.disconnect_workspace_pane(tab_id, pane_id, false, cx);
                }
                TerminalContextMenuOutcome::Completed
            }
            TerminalContextMenuAction::Close => {
                if let SessionOwner::Ui { tab_id, pane_id } = binding.owner {
                    self.close_pane_from_menu(tab_id, pane_id, window, cx);
                }
                TerminalContextMenuOutcome::Completed
            }
            TerminalContextMenuAction::Split { .. } => {
                let SessionOwner::Ui { tab_id, pane_id } = &binding.owner else {
                    return TerminalContextMenuOutcome::InputRejected;
                };
                let Some(event) = workspace_pane_event_for_menu_action(action, pane_id.clone())
                else {
                    return TerminalContextMenuOutcome::InputRejected;
                };
                self.handle_workspace_render_event(
                    WorkspaceRenderEvent::Pane {
                        tab_id: tab_id.clone(),
                        event,
                    },
                    window,
                    cx,
                );
                TerminalContextMenuOutcome::Completed
            }
            TerminalContextMenuAction::CopySelection
            | TerminalContextMenuAction::ClearSelection => {
                let has_selection = self.terminal_selection_may_be_present(&binding, &tools, cx);
                if !has_selection {
                    return TerminalContextMenuOutcome::SelectionChanged;
                }
                let event = match action {
                    TerminalContextMenuAction::CopySelection => TerminalToolsEvent::CopySelection {
                        session_id: binding.session_id,
                    },
                    TerminalContextMenuAction::ClearSelection => {
                        TerminalToolsEvent::ClearSelection {
                            session_id: binding.session_id,
                        }
                    }
                    TerminalContextMenuAction::Paste
                    | TerminalContextMenuAction::Search
                    | TerminalContextMenuAction::Filter
                    | TerminalContextMenuAction::FilterSelection
                    | TerminalContextMenuAction::ClearScrollback
                    | TerminalContextMenuAction::ClearScreen
                    | TerminalContextMenuAction::SelectAll
                    | TerminalContextMenuAction::Disconnect
                    | TerminalContextMenuAction::Close => {
                        return TerminalContextMenuOutcome::InputRejected;
                    }
                    TerminalContextMenuAction::Split { .. } => {
                        return TerminalContextMenuOutcome::InputRejected;
                    }
                };
                self.handle_terminal_tools_event_from(tools, &event, window, cx);
                TerminalContextMenuOutcome::Completed
            }
        }
    }

    /// Asks the same questions as the crosses of the tab and of the pane.
    fn close_pane_from_menu(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.tab_pane_ids(&tab_id).len() > 1 {
            self.handle_workspace_render_event(
                WorkspaceRenderEvent::Pane {
                    tab_id,
                    event: WorkspacePaneEvent::Close(pane_id),
                },
                window,
                cx,
            );
        } else {
            let tabs = self.workspace_tabs_view.clone();
            window.defer(cx, move |window, cx| {
                tabs.update(cx, |tabs, cx| tabs.request_close_tab(tab_id, window, cx));
            });
        }
    }

    fn anchor_terminal_context_menu_target(
        &mut self,
        binding: &UiSessionBinding,
        tools: &Entity<TerminalToolsView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modal_blocked = self.workspace_modal_active(window, cx)
            || self.quit_ready_intent.is_some()
            || window.has_active_dialog(cx)
            || window.has_active_prompt();
        let live_handler = (!modal_blocked)
            .then(|| {
                self.pane_input_handlers
                    .get(&binding.session_id)
                    .filter(|registration| registration.binding == *binding)
                    .map(|registration| registration.entity.clone())
            })
            .flatten()
            .filter(|handler| {
                terminal_context_menu_target_is_active(self, binding, handler, tools, cx)
            });
        let view_target_active =
            !modal_blocked && terminal_context_view_target_is_active(self, binding, tools, cx);

        match resolve_context_menu_anchor_mode(
            modal_blocked,
            live_handler.is_some(),
            view_target_active,
        ) {
            ContextMenuAnchorMode::LiveCanvas => {
                let Some(input_handler) = live_handler else {
                    return false;
                };
                self.focus_terminal_canvas_target(
                    binding,
                    input_handler.clone(),
                    tools.clone(),
                    window,
                    cx,
                ) && terminal_context_target_is_current(self, binding, &input_handler, tools, cx)
                    && self.logical_focused_terminal_view_binding(cx).as_ref() == Some(binding)
            }
            ContextMenuAnchorMode::ReadOnlyHistory => {
                self.focus_terminal_history_target(binding, window, cx)
                    && terminal_context_view_target_is_active(self, binding, tools, cx)
                    && self.logical_focused_terminal_view_binding(cx).as_ref() == Some(binding)
            }
            ContextMenuAnchorMode::Unavailable => false,
        }
    }

    pub(super) fn open_terminal_search_for_binding(
        &mut self,
        binding: &UiSessionBinding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tools = match &binding.owner {
            SessionOwner::Ui { .. } => self.workspace_tools.get(&binding.session_id).cloned(),
            SessionOwner::Service { .. } => None,
        };
        let Some(tools) = tools else {
            return false;
        };
        if !terminal_context_view_target_is_active(self, binding, &tools, cx) {
            return false;
        }
        if let Some(registration) = self.pane_input_handlers.get(&binding.session_id) {
            if registration.binding != *binding {
                return false;
            }
            let input_handler = registration.entity.clone();
            if !terminal_context_target_is_registered(self, binding, &input_handler, &tools, cx)
                || !self.focus_terminal_context_target(binding, window, cx)
                || !terminal_context_target_is_registered(self, binding, &input_handler, &tools, cx)
            {
                return false;
            }
        } else if !self.focus_terminal_history_target(binding, window, cx) {
            return false;
        }
        tools.update(cx, |view, cx| view.cancel_canvas_selection_gesture(cx));
        self.terminal_command_suggestions.clear();
        self.suggestion_menu_binding = None;
        self.sync_suggestion_menu(cx);
        let opened = tools.update(cx, |view, cx| {
            view.open_search_for(&binding.session_id, window, cx)
        });
        if opened {
            self.refresh_transient_terminal(cx);
        } else {
            cx.notify();
        }
        opened
    }

    pub(super) fn close_terminal_search_for_binding(
        &mut self,
        binding: &UiSessionBinding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tools = match &binding.owner {
            SessionOwner::Ui { .. } => self.workspace_tools.get(&binding.session_id).cloned(),
            SessionOwner::Service { .. } => None,
        };
        let Some(tools) = tools else {
            return false;
        };
        let is_registered =
            if let Some(registration) = self.pane_input_handlers.get(&binding.session_id) {
                registration.binding == *binding
                    && terminal_context_target_is_registered(
                        self,
                        binding,
                        &registration.entity,
                        &tools,
                        cx,
                    )
            } else {
                terminal_context_view_target_is_active(self, binding, &tools, cx)
            };
        if is_registered && tools.read(cx).search_overlay().is_some() {
            tools.update(cx, |view, cx| view.close_search(window, cx));
            self.refresh_transient_terminal(cx);
            return self.restore_terminal_focus_after_search_close(binding, window, cx);
        }
        false
    }

    pub(super) fn restore_terminal_focus_after_search_close(
        &mut self,
        binding: &UiSessionBinding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tools = match &binding.owner {
            SessionOwner::Ui { .. } => self.workspace_tools.get(&binding.session_id).cloned(),
            SessionOwner::Service { .. } => None,
        };
        let Some(tools) = tools else {
            return false;
        };
        let Some(registration) = self.pane_input_handlers.get(&binding.session_id) else {
            return terminal_context_view_target_is_active(self, binding, &tools, cx)
                && self.focus_terminal_history_target(binding, window, cx);
        };
        if registration.binding != *binding {
            return false;
        }
        let input_handler = registration.entity.clone();
        if !terminal_context_target_is_registered(self, binding, &input_handler, &tools, cx) {
            return false;
        }
        if !self.focus_terminal_context_target(binding, window, cx) {
            return false;
        }
        self.set_reported_focus_session(Some(binding.session_id.clone()), cx);
        true
    }

    fn start_select_all_for_binding(
        &mut self,
        binding: UiSessionBinding,
        source: Entity<TerminalToolsView>,
        cx: &mut Context<Self>,
    ) {
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let callback_binding = binding.clone();
        let selection_binding = binding.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    if cancellation.is_cancelled() {
                        return Err(dustterm_application::AppError::cancelled("Selecting the whole terminal was cancelled"));
                    }
                    sessions.select_all_ui(binding).await?;
                    sessions.selected_text_ui(selection_binding).await
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                let still_registered = root
                    .terminal_view_bindings
                    .get(&callback_binding.session_id)
                    .is_some_and(|binding| binding == &callback_binding)
                    && root
                        .terminal_snapshot_for_binding(&callback_binding)
                        .is_some();
                if !still_registered {
                    return;
                }
                let Some(owner) = super::terminal_tools_runtime::resolve_owner(
                    root,
                    &source,
                    &callback_binding.session_id,
                    cx,
                ) else {
                    return;
                };
                if !super::terminal_tools_runtime::owner_is_current(root, &owner, cx) {
                    return;
                }
                if let Err(error) = &result {
                    if error.public_code() != dustterm_application::PublicErrorCode::Cancelled {
                        root.status = Some(crate::locale::static_text(error.public_message()).into());
                        cx.notify();
                    }
                    return;
                }
                if let Ok(text) = &result {
                    root.terminal_tools_runtime.set_confirmed_selection_present(
                        &owner,
                        text.as_ref().is_some_and(|text| !text.is_empty()),
                    );
                }
                match &callback_binding.owner {
                    SessionOwner::Ui { tab_id, pane_id } => {
                        if root.workspace_runtime.pane(pane_id).is_some_and(|pane| {
                            pane.tab_id == *tab_id
                                && pane.session_id.as_ref() == Some(&callback_binding.session_id)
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
            });
        });
        task.detach();
    }

    fn focus_terminal_context_target(
        &mut self,
        binding: &UiSessionBinding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match &binding.owner {
            SessionOwner::Ui { tab_id, pane_id } => {
                self.focus_workspace_pane(tab_id.clone(), pane_id.clone(), window, cx);
            }
            SessionOwner::Service { .. } => return false,
        }
        self.focused_terminal_session_id().as_ref() == Some(&binding.session_id)
    }
}

pub(crate) const fn clear_screen_input_event() -> TerminalInputEvent {
    TerminalInputEvent::Key(TerminalKeyEvent {
        key: TerminalKey::Character('l'),
        phase: KeyPhase::Press,
        modifiers: InputModifiers {
            shift: false,
            alt: false,
            control: true,
            super_key: false,
        },
    })
}

fn terminal_context_target_is_current(
    root: &RootView,
    binding: &UiSessionBinding,
    input_handler: &Entity<PaneTerminalInputHandler>,
    tools: &Entity<TerminalToolsView>,
    cx: &App,
) -> bool {
    terminal_context_target_is_registered(root, binding, input_handler, tools, cx)
        && root.focused_terminal_session_id().as_ref() == Some(&binding.session_id)
}

fn terminal_right_click_requires_focus(action: TerminalRightClickAction) -> bool {
    action != TerminalRightClickAction::Menu
}

fn workspace_pane_event_for_menu_action(
    action: TerminalContextMenuAction,
    pane_id: dustterm_domain::identity::PaneId,
) -> Option<WorkspacePaneEvent> {
    match action {
        TerminalContextMenuAction::Split { direction, before } => Some(WorkspacePaneEvent::Split {
            pane_id,
            direction,
            before,
        }),
        _ => None,
    }
}

fn split_menu_action_requires_terminal_focus(action: TerminalContextMenuAction) -> bool {
    matches!(action, TerminalContextMenuAction::Split { .. })
}

fn terminal_context_menu_requires_target_anchor(action: TerminalContextMenuAction) -> bool {
    matches!(action, TerminalContextMenuAction::ClearScrollback)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ContextMenuAnchorMode {
    LiveCanvas,
    ReadOnlyHistory,
    Unavailable,
}

fn resolve_context_menu_anchor_mode(
    modal_blocked: bool,
    live_handler_matches: bool,
    view_target_active: bool,
) -> ContextMenuAnchorMode {
    if modal_blocked {
        ContextMenuAnchorMode::Unavailable
    } else if live_handler_matches {
        ContextMenuAnchorMode::LiveCanvas
    } else if view_target_active {
        ContextMenuAnchorMode::ReadOnlyHistory
    } else {
        ContextMenuAnchorMode::Unavailable
    }
}

fn terminal_context_modal_blocked(root: &RootView, cx: &App) -> bool {
    root.connections_modal_is_active()
        || root.connection_prompt_modal_open
        || root.snippet_editor_modal_open
        || root.root_confirmation_owner.is_some()
        || root.pending_quit_intent.is_some()
        || root.quit_ready_intent.is_some()
        || root.quick_open_modal_open
        || root.split_target_picker.read(cx).is_open()
        || root
            .workspace_tabs_view
            .read(cx)
            .is_create_target_picker_open()
}

fn terminal_context_menu_target_is_active(
    root: &RootView,
    binding: &UiSessionBinding,
    input_handler: &Entity<PaneTerminalInputHandler>,
    tools: &Entity<TerminalToolsView>,
    cx: &App,
) -> bool {
    if !terminal_context_target_is_registered(root, binding, input_handler, tools, cx)
        || terminal_context_modal_blocked(root, cx)
    {
        return false;
    }

    match &binding.owner {
        SessionOwner::Ui { tab_id, .. } => root
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| controller.snapshot().active_tab_id.as_ref() == Some(tab_id)),
        SessionOwner::Service { .. } => false,
    }
}

fn terminal_context_view_target_is_registered(
    root: &RootView,
    binding: &UiSessionBinding,
    tools: &Entity<TerminalToolsView>,
    cx: &App,
) -> bool {
    if root.terminal_view_bindings.get(&binding.session_id) != Some(binding)
        || root.terminal_snapshot_for_binding(binding).is_none()
        || tools.read(cx).session_id() != Some(&binding.session_id)
    {
        return false;
    }
    match &binding.owner {
        SessionOwner::Ui { .. } => root
            .workspace_tools
            .get(&binding.session_id)
            .is_some_and(|current| current.entity_id() == tools.entity_id()),
        SessionOwner::Service { .. } => false,
    }
}

fn terminal_context_view_target_is_active(
    root: &RootView,
    binding: &UiSessionBinding,
    tools: &Entity<TerminalToolsView>,
    cx: &App,
) -> bool {
    if !terminal_context_view_target_is_registered(root, binding, tools, cx)
        || terminal_context_modal_blocked(root, cx)
    {
        return false;
    }
    match &binding.owner {
        SessionOwner::Ui { tab_id, .. } => root
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| controller.snapshot().active_tab_id.as_ref() == Some(tab_id)),
        SessionOwner::Service { .. } => false,
    }
}

fn terminal_context_target_is_registered(
    root: &RootView,
    binding: &UiSessionBinding,
    input_handler: &Entity<PaneTerminalInputHandler>,
    tools: &Entity<TerminalToolsView>,
    cx: &App,
) -> bool {
    if !binding_matches_exactly(binding, input_handler.read(cx).binding())
        || tools.read(cx).session_id() != Some(&binding.session_id)
        || !root
            .pane_input_handlers
            .get(&binding.session_id)
            .is_some_and(|registration| {
                binding_matches_exactly(binding, &registration.binding)
                    && registration.entity.entity_id() == input_handler.entity_id()
            })
    {
        return false;
    }

    match &binding.owner {
        SessionOwner::Ui { tab_id, pane_id } => {
            root.center_panel == super::CenterPanel::Terminal
                && root.workspace_runtime.pane(pane_id).is_some_and(|pane| {
                    pane.tab_id == *tab_id
                        && pane.session_id.as_ref() == Some(&binding.session_id)
                        && pane.phase == RuntimePanePhase::Ready
                })
                && root.workspace_runtime.session_for_pane(pane_id) == Some(&binding.session_id)
                && root
                    .workspace_tools
                    .get(&binding.session_id)
                    .is_some_and(|current| current.entity_id() == tools.entity_id())
        }
        SessionOwner::Service { .. } => false,
    }
}

fn binding_matches_exactly(expected: &UiSessionBinding, actual: &UiSessionBinding) -> bool {
    expected == actual
}

#[cfg(test)]
#[path = "../../tests/unit/root_terminal_context_menu.rs"]
mod tests;
