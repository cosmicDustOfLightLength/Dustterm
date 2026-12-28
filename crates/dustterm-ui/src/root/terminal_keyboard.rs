//! Keyboard input and shortcuts of the terminal.

use gpui_kit::{Context, Entity, KeyDownEvent, Modifiers, Window};
use dustterm_domain::{commands::SuggestionQueryMode, sessions::SessionOwner};
use dustterm_terminal::input::{
    InputModifiers, KeyPhase, TerminalInputEvent, TerminalKey, TerminalKeyAlternates,
    TerminalKeyEvent, encode_input,
};
use dustterm_terminal::snapshot::TerminalModes;

use crate::{features::terminal_tools::TerminalToolsEvent, keybindings::KeybindingAction};

use super::{
    RootView, SessionCommand, UiSessionBinding, command_suggestions, keybinding_focus, keybindings,
    pane_input::PaneTerminalInputHandler, terminal_input_modal_blocked, terminal_key,
};

pub(super) fn is_silent_write_disconnect_race(status: &str) -> bool {
    matches!(
        status,
        "The terminal session cannot be written to right now" | "The visible terminal input target or generation expired"
    )
}

pub(super) fn is_transient_disconnect_status(status: &str) -> bool {
    is_silent_write_disconnect_race(status)
        || crate::locale::is_text(
            status,
            &[
                "Writing the terminal input timed out",
                "Flushing the terminal input timed out",
                "The terminal has exited; its history is read-only and cannot receive Ctrl+C.",
                "The terminal has exited; its history is read-only and cannot receive paste input.",
            ],
        )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TerminalClipboardAction {
    CopySelection,
    Interrupt,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TerminalViewportScroll {
    Relative(i32),
    Absolute(usize),
}

fn viewport_scroll_action(
    key: TerminalKey,
    modifiers: InputModifiers,
    modes: TerminalModes,
    page_rows: usize,
) -> Option<TerminalViewportScroll> {
    if modes.alternate_screen || modes.kitty_keyboard_flags != 0 {
        return None;
    }

    viewport_scroll_action_for_keys(key, modifiers, page_rows)
}

fn viewport_scroll_action_for_keys(
    key: TerminalKey,
    modifiers: InputModifiers,
    page_rows: usize,
) -> Option<TerminalViewportScroll> {
    let plain_shift =
        modifiers.shift && !modifiers.control && !modifiers.alt && !modifiers.super_key;
    let control_shift =
        modifiers.control && modifiers.shift && !modifiers.alt && !modifiers.super_key;
    match (key, plain_shift, control_shift) {
        (TerminalKey::PageUp, true, _) => Some(TerminalViewportScroll::Relative(
            i32::try_from(page_rows.max(1)).unwrap_or(i32::MAX),
        )),
        (TerminalKey::PageDown, true, _) => Some(TerminalViewportScroll::Relative(
            -i32::try_from(page_rows.max(1)).unwrap_or(i32::MAX),
        )),
        (TerminalKey::Home, _, true) => Some(TerminalViewportScroll::Absolute(usize::MAX)),
        (TerminalKey::End, _, true) => Some(TerminalViewportScroll::Absolute(0)),
        _ => None,
    }
}

fn terminal_clipboard_action_for_platform(
    key: TerminalKey,
    modifiers: Modifiers,
    has_selection: bool,
    macos: bool,
) -> Option<TerminalClipboardAction> {
    if modifiers.alt || modifiers.function {
        return None;
    }
    match key {
        TerminalKey::Character(character) => {
            if !character.eq_ignore_ascii_case(&'c') {
                return None;
            }
            if macos && modifiers.platform && !modifiers.control && !modifiers.shift {
                return Some(TerminalClipboardAction::CopySelection);
            }
            if modifiers.control && !modifiers.platform {
                return Some(if modifiers.shift || has_selection {
                    TerminalClipboardAction::CopySelection
                } else {
                    TerminalClipboardAction::Interrupt
                });
            }
            None
        }
        TerminalKey::Insert
            if !macos && modifiers.control && !modifiers.shift && !modifiers.platform =>
        {
            Some(TerminalClipboardAction::CopySelection)
        }
        _ => None,
    }
}

fn terminal_clipboard_shortcut(
    key: TerminalKey,
    event: &KeyDownEvent,
    has_selection: bool,
    ime_composing: bool,
) -> Option<TerminalClipboardAction> {
    if ime_composing || event.prefer_character_input {
        return None;
    }
    terminal_clipboard_action_for_platform(
        key,
        event.keystroke.modifiers,
        has_selection,
        cfg!(target_os = "macos"),
    )
}

fn resolve_ctrl_insert_override(
    runtime: &mut keybindings::RootKeybindingRuntime,
    key: TerminalKey,
    event: &KeyDownEvent,
    ime_composing: bool,
) -> Option<keybindings::KeybindingDispatch> {
    if cfg!(target_os = "macos")
        || key != TerminalKey::Insert
        || ime_composing
        || event.prefer_character_input
    {
        return None;
    }
    let modifiers = event.keystroke.modifiers;
    if !modifiers.control
        || modifiers.shift
        || modifiers.alt
        || modifiers.platform
        || modifiers.function
    {
        return None;
    }
    Some(resolve_terminal_shortcut(runtime, event, ime_composing))
}

fn ctrl_insert_override_wins(dispatch: Option<&keybindings::KeybindingDispatch>) -> bool {
    dispatch.is_some_and(|dispatch| *dispatch != keybindings::KeybindingDispatch::Unhandled)
}

fn consumed_terminal_shortcut_repeat(
    runtime: &keybindings::RootKeybindingRuntime,
    event: &KeyDownEvent,
) -> bool {
    !event.prefer_character_input
        && event.is_held
        && runtime.is_terminal_shortcut_repeat(&event.keystroke)
}

fn platform_preferred_terminal_text(event: &KeyDownEvent) -> Option<&str> {
    event
        .prefer_character_input
        .then_some(event.keystroke.key_char.as_deref())
        .flatten()
        .filter(|text| !text.is_empty() && !text.chars().any(char::is_control))
}

fn terminal_key_down_event(
    event: &KeyDownEvent,
    modifiers: InputModifiers,
) -> Option<TerminalKeyEvent> {
    terminal_key(&event.keystroke.key).map(|key| TerminalKeyEvent {
        key,
        phase: if event.is_held {
            KeyPhase::Repeat
        } else {
            KeyPhase::Press
        },
        modifiers,
    })
}

fn resolve_terminal_shortcut(
    runtime: &mut keybindings::RootKeybindingRuntime,
    event: &KeyDownEvent,
    ime_composing: bool,
) -> keybindings::KeybindingDispatch {
    if ime_composing || event.prefer_character_input {
        runtime.clear_pending();
        runtime.clear_terminal_shortcut_keys();
        return keybindings::KeybindingDispatch::Unhandled;
    }
    if event.is_held && runtime.is_terminal_shortcut_repeat(&event.keystroke) {
        return keybindings::KeybindingDispatch::Pending;
    }
    let dispatch = runtime.dispatch(
        &event.keystroke,
        keybindings::KeybindingFocusScope::Terminal,
        ime_composing,
        false,
        event.is_held,
    );
    if dispatch == keybindings::KeybindingDispatch::Unhandled && is_standard_terminal_paste(event) {
        return keybindings::KeybindingDispatch::Action(KeybindingAction::TerminalPaste);
    }
    dispatch
}

/// Ctrl with a letter has a meaning in full-screen programs: Ctrl+X closes nano. There is no
/// history to clear there either, so the program gets the key.
fn belongs_to_program(dispatch: &keybindings::KeybindingDispatch, event: &KeyDownEvent) -> bool {
    let modifiers = event.keystroke.modifiers;
    *dispatch == keybindings::KeybindingDispatch::Action(KeybindingAction::TerminalClearScrollback)
        && modifiers.control
        && !modifiers.shift
        && !modifiers.alt
        && !modifiers.platform
        && event.keystroke.key.chars().count() == 1
}

fn is_standard_terminal_paste(event: &KeyDownEvent) -> bool {
    if event.is_held {
        return false;
    }
    let key = &event.keystroke.key;
    let modifiers = event.keystroke.modifiers;
    let shift_insert = cfg!(any(target_os = "windows", target_os = "linux"))
        && key.eq_ignore_ascii_case("insert")
        && modifiers
            == (Modifiers {
                shift: true,
                ..Modifiers::default()
            });
    let windows_ctrl_shift_v = cfg!(target_os = "windows")
        && key.eq_ignore_ascii_case("v")
        && modifiers
            == (Modifiers {
                control: true,
                shift: true,
                ..Modifiers::default()
            });
    shift_insert || windows_ctrl_shift_v
}

pub(super) fn paste_bound_terminal(
    root: &mut RootView,
    binding: &UiSessionBinding,
    input_handler: Entity<PaneTerminalInputHandler>,
    cx: &mut Context<RootView>,
) -> bool {
    let handler_matches = input_handler.read(cx).binding() == binding
        && root
            .pane_input_handlers
            .get(&binding.session_id)
            .is_some_and(|registration| {
                registration.binding == *binding
                    && registration.entity.entity_id() == input_handler.entity_id()
            });
    if !handler_matches || root.logical_focused_pane_binding(cx).as_ref() != Some(binding) {
        return false;
    }

    let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
        return true;
    };
    if text.is_empty() {
        return true;
    }

    let accepted = input_handler.update(cx, |handler, cx| {
        if handler.binding() != binding {
            return false;
        }
        handler.emit_input_event(TerminalInputEvent::Paste(text), cx)
    });
    if !accepted {
        root.status = Some(crate::locale::text(
            "The focused terminal is unavailable; clipboard text was not pasted.",
        ));
        cx.notify();
    }
    accepted
}

impl RootView {
    fn consume_local_terminal_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.keybinding_runtime.clear_pending();
        self.keybinding_runtime
            .remember_terminal_shortcut_key(&event.keystroke);
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn cancel_workbench_drag(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.host_navigation.as_ref().is_some_and(|navigation| {
            navigation.update(cx, |navigation, navigation_cx| {
                navigation.cancel_host_drag(window, navigation_cx)
            })
        }) {
            return true;
        }
        self.workspace_tabs_view.update(cx, |tabs, tabs_cx| {
            tabs.cancel_workspace_tab_drag(window, tabs_cx)
        })
    }

    pub(super) fn handle_pane_key_down(
        &mut self,
        input_handler: Entity<PaneTerminalInputHandler>,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ime_composing = input_handler.read(cx).is_composing();
        if terminal_input_modal_blocked(false, self.quick_open_modal_open) {
            cx.stop_propagation();
            return;
        }
        let binding = input_handler.read(cx).binding().clone();
        if self
            .pending_pane_focus_intent
            .as_ref()
            .is_some_and(|intent| {
                !matches!(
                    &binding.owner,
                    SessionOwner::Ui { pane_id, .. } if pane_id == &intent.pane_id
                )
            })
        {
            self.clear_pending_pane_focus();
        }
        self.observe_keybinding_focus(window, cx);
        if !self
            .pane_input_handlers
            .get(&binding.session_id)
            .is_some_and(|registered| registered.binding == binding)
        {
            cx.stop_propagation();
            return;
        }
        if !self.pane_input_binding_is_focused(&binding, window, cx) {
            cx.stop_propagation();
            return;
        }
        input_handler.update(cx, |handler, _| {
            handler.note_plain_keydown_after_focus_loss(None);
        });
        if keybinding_focus::pane_key_is_owned_by_ime(ime_composing) {
            self.suspend_suggestions_for_ime(&binding, cx);
            return;
        }
        let plain_escape_press = !event.is_held
            && !event.prefer_character_input
            && !event.keystroke.modifiers.modified()
            && event.keystroke.key.eq_ignore_ascii_case("escape");
        if plain_escape_press
            && self.ssh_drop_belongs_to(&binding)
            && self.cancel_ssh_drop(window, cx)
        {
            self.consume_local_terminal_key(event, window, cx);
            return;
        }
        if self.keyboard_copy_blocks_input(&binding)
            && event.keystroke.modifiers.modified()
            && matches!(
                resolve_terminal_shortcut(&mut self.keybinding_runtime, event, ime_composing),
                keybindings::KeybindingDispatch::Action(KeybindingAction::TerminalToggleCopyMode)
            )
        {
            self.toggle_keyboard_copy_mode(cx);
            self.consume_local_terminal_key(event, window, cx);
            return;
        }
        if self.handle_keyboard_copy_key(&binding, event, cx) {
            self.consume_local_terminal_key(event, window, cx);
            return;
        }
        if self.handle_quick_select_key(&binding, event, cx) {
            self.consume_local_terminal_key(event, window, cx);
            return;
        }
        if let Some(text) = platform_preferred_terminal_text(event) {
            self.keybinding_runtime.clear_pending();
            self.keybinding_runtime
                .remember_terminal_shortcut_key(&event.keystroke);
            input_handler.update(cx, |handler, _| {
                handler.note_plain_keydown_after_focus_loss(Some(text));
            });
            return;
        }
        if plain_escape_press && self.cancel_workbench_drag(window, cx) {
            self.consume_local_terminal_key(event, window, cx);
            return;
        }
        let modifiers = self.terminal_input_modifiers(event.keystroke.modifiers);
        let terminal_event = terminal_key_down_event(event, modifiers);

        let (modes, page_rows, snapshot_has_selection) = self
            .snapshot_for_session(&binding.session_id)
            .map(|snapshot| {
                (
                    snapshot.modes,
                    snapshot.rows.len().max(1),
                    snapshot.selection.is_some(),
                )
            })
            .unwrap_or((TerminalModes::default(), 1, false));
        if consumed_terminal_shortcut_repeat(&self.keybinding_runtime, event) {
            if self
                .keybinding_runtime
                .is_terminal_scroll_key(&event.keystroke)
                && let Some(scroll) = terminal_event.and_then(|terminal_event| {
                    viewport_scroll_action(terminal_event.key, modifiers, modes, page_rows)
                })
            {
                let _ = dispatch_viewport_scroll(self, &binding, scroll, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let selection_tools = match &binding.owner {
            SessionOwner::Ui { .. } => self.workspace_tools.get(&binding.session_id),
            SessionOwner::Service { .. } => None,
        };
        let selection_gesture_active = selection_tools
            .is_some_and(|tools| tools.read(cx).has_active_selection_gesture(&binding));
        let selection_update_pending = selection_tools
            .and_then(|tools| {
                super::terminal_tools_runtime::resolve_owner(self, tools, &binding.session_id, cx)
            })
            .is_some_and(|owner| self.terminal_tools_runtime.selection_may_be_present(&owner));
        let has_selection =
            snapshot_has_selection || selection_gesture_active || selection_update_pending;
        let suggestion_anchor_available = self
            .snapshot_for_session(&binding.session_id)
            .is_some_and(|snapshot| {
                super::suggestion_overlay::anchor_available(snapshot, has_selection)
            });
        let native_prediction_visible = self
            .snapshot_for_session(&binding.session_id)
            .is_some_and(super::suggestion_overlay::has_native_prediction);

        if !suggestion_anchor_available
            && self.suggestion_menu_binding.as_ref() == Some(&binding)
            && self.terminal_command_suggestions.menu_is_open()
        {
            self.terminal_command_suggestions.dismiss_menu();
            self.suggestion_menu_binding = None;
            self.sync_suggestion_menu(cx);
            if !event.prefer_character_input
                && !event.keystroke.modifiers.modified()
                && event.keystroke.key.eq_ignore_ascii_case("enter")
            {
                self.consume_local_terminal_key(event, window, cx);
                return;
            }
        }

        if suggestion_anchor_available
            && !event.prefer_character_input
            && self.suggestion_menu_binding.as_ref() == Some(&binding)
            && self.terminal_command_suggestions.menu_is_open()
            && let Some(menu) = self.suggestion_menu.as_ref()
        {
            if terminal_event.is_some_and(|key| {
                matches!(key.key, TerminalKey::Enter | TerminalKey::Escape)
                    && key.phase == KeyPhase::Repeat
                    && key.modifiers == InputModifiers::default()
            }) {
                cx.stop_propagation();
                return;
            }
            let menu_key = terminal_event.as_ref().and_then(|event| match event.key {
                _ if event.modifiers != InputModifiers::default() => None,
                TerminalKey::Up => Some(command_suggestions::TerminalCommandSuggestionMenuKey::Up),
                TerminalKey::Down => {
                    Some(command_suggestions::TerminalCommandSuggestionMenuKey::Down)
                }
                TerminalKey::Enter if event.phase == KeyPhase::Press => {
                    Some(command_suggestions::TerminalCommandSuggestionMenuKey::Enter)
                }
                TerminalKey::Escape if event.phase == KeyPhase::Press => {
                    Some(command_suggestions::TerminalCommandSuggestionMenuKey::Escape)
                }
                _ => None,
            });
            if let Some(menu_key) = menu_key {
                self.keybinding_runtime.clear_pending();
                if menu.update(cx, |menu, cx| menu.handle_key(menu_key, cx)) {
                    if matches!(
                        menu_key,
                        command_suggestions::TerminalCommandSuggestionMenuKey::Enter
                            | command_suggestions::TerminalCommandSuggestionMenuKey::Escape
                    ) {
                        self.consume_local_terminal_key(event, window, cx);
                    } else {
                        cx.stop_propagation();
                    }
                    return;
                }
                self.terminal_command_suggestions.dismiss_menu();
                self.suggestion_menu_binding = None;
                self.sync_suggestion_menu(cx);
                cx.notify();
            }
        }

        if suggestion_anchor_available
            && !event.prefer_character_input
            && let Some(terminal_event) = terminal_event.as_ref()
        {
            if !native_prediction_visible
                && terminal_event.key == TerminalKey::Escape
                && terminal_event.phase == KeyPhase::Press
                && terminal_event.modifiers == InputModifiers::default()
                && self
                    .terminal_command_suggestions
                    .inline_ghost()
                    .is_some_and(|ghost| ghost.binding == binding)
                && self.terminal_command_suggestions.dismiss_inline()
            {
                self.consume_local_terminal_key(event, window, cx);
                cx.notify();
                return;
            }
            if self
                .terminal_command_suggestions
                .is_menu_shortcut(*terminal_event)
                && self.request_suggestion_snapshot(
                    binding.clone(),
                    SuggestionQueryMode::Menu,
                    true,
                    cx,
                )
            {
                self.consume_local_terminal_key(event, window, cx);
                return;
            }
            let suggestion_context = self.suggestion_context_for_binding(&binding);
            if !native_prediction_visible
                && let Some(context) = suggestion_context.as_ref()
                && let Some(acceptance) = self
                    .terminal_command_suggestions
                    .accept_on_key(*terminal_event, context)
            {
                let mode = if self.terminal_command_suggestions.menu_is_open() {
                    SuggestionQueryMode::Menu
                } else {
                    SuggestionQueryMode::Inline
                };
                if self.enqueue_suggestion_acceptance(
                    binding.clone(),
                    context,
                    acceptance,
                    mode,
                    cx,
                ) {
                    self.consume_local_terminal_key(event, window, cx);
                    return;
                }
            }
        }

        if plain_escape_press
            && (self.close_terminal_search_for_binding(&binding, window, cx)
                || dispatch_selection_action(
                    self,
                    &binding,
                    TerminalToolsEvent::ClearSelection {
                        session_id: binding.session_id.clone(),
                    },
                    has_selection,
                    window,
                    cx,
                ))
        {
            self.consume_local_terminal_key(event, window, cx);
            return;
        }

        let ctrl_insert_dispatch = terminal_event.and_then(|terminal_event| {
            resolve_ctrl_insert_override(
                &mut self.keybinding_runtime,
                terminal_event.key,
                event,
                ime_composing,
            )
        });
        let ctrl_insert_override = ctrl_insert_override_wins(ctrl_insert_dispatch.as_ref());

        if !ctrl_insert_override
            && let Some(action) = terminal_event.and_then(|terminal_event| {
                terminal_clipboard_shortcut(terminal_event.key, event, has_selection, ime_composing)
            })
        {
            if event.is_held && action != TerminalClipboardAction::Interrupt {
                self.keybinding_runtime.clear_pending();
                cx.stop_propagation();
                return;
            }
            match action {
                TerminalClipboardAction::CopySelection => {
                    if !dispatch_selection_action(
                        self,
                        &binding,
                        TerminalToolsEvent::CopySelection {
                            session_id: binding.session_id.clone(),
                        },
                        true,
                        window,
                        cx,
                    ) {
                        self.status = Some(crate::locale::text(
                            "There is no terminal selection to copy.",
                        ));
                        cx.notify();
                    }
                    self.keybinding_runtime
                        .remember_terminal_shortcut_key(&event.keystroke);
                }
                TerminalClipboardAction::Interrupt => {
                    if let Some(key_event) = terminal_event
                        && let Some(input) = terminal_key_input(key_event, modes, None)
                    {
                        self.set_reported_focus_session(Some(binding.session_id.clone()), cx);
                        let _ = input_handler
                            .update(cx, |handler, cx| handler.emit_input_event(input, cx));
                    }
                }
            }
            self.keybinding_runtime.clear_pending();
            cx.stop_propagation();
            return;
        }

        let dispatch = ctrl_insert_dispatch.unwrap_or_else(|| {
            resolve_terminal_shortcut(&mut self.keybinding_runtime, event, ime_composing)
        });
        let dispatch = if modes.alternate_screen && belongs_to_program(&dispatch, event) {
            keybindings::KeybindingDispatch::Unhandled
        } else {
            dispatch
        };
        match dispatch {
            keybindings::KeybindingDispatch::Unhandled => {}
            keybindings::KeybindingDispatch::Pending => {
                self.keybinding_runtime
                    .remember_terminal_shortcut_key(&event.keystroke);
                cx.stop_propagation();
                return;
            }
            keybindings::KeybindingDispatch::Action(action) => {
                self.keybinding_runtime
                    .remember_terminal_shortcut_key(&event.keystroke);
                if action == KeybindingAction::TerminalPaste {
                    if !paste_bound_terminal(self, &binding, input_handler.clone(), cx) {
                        self.status = Some(crate::locale::text(
                            "The focused terminal is unavailable; clipboard text was not pasted.",
                        ));
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                if action == crate::keybindings::KeybindingAction::TerminalSearch {
                    self.keybinding_runtime.clear_pending();
                    if !self.open_terminal_search_for_binding(&binding, window, cx) {
                        self.status = Some(crate::locale::text(
                            "Terminal search is unavailable for this target.",
                        ));
                        cx.notify();
                    }
                    cx.stop_propagation();
                    return;
                }
                if action == KeybindingAction::TerminalClearScrollback {
                    self.keybinding_runtime.clear_pending();
                    self.clear_scrollback_for_binding(binding.clone(), cx);
                    cx.stop_propagation();
                    return;
                }
                if self.dispatch_keybinding_action(action, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                self.keybinding_runtime
                    .release_terminal_shortcut_key(&event.keystroke);
                if ctrl_insert_override {
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
            }
        }

        if let Some(scroll) = terminal_event.and_then(|terminal_event| {
            viewport_scroll_action(terminal_event.key, modifiers, modes, page_rows)
        }) {
            self.keybinding_runtime.clear_pending();
            let _ = dispatch_viewport_scroll(self, &binding, scroll, cx);
            self.keybinding_runtime
                .remember_terminal_scroll_key(&event.keystroke);
            cx.stop_propagation();
            return;
        }

        let session_id = binding.session_id.clone();
        let plain_text = (!modifiers.control && !modifiers.alt && !modifiers.super_key)
            .then_some(event.keystroke.key_char.as_ref())
            .flatten()
            .filter(|text| !text.is_empty())
            .map(|text| text.as_ref());
        input_handler.update(cx, |handler, _| {
            handler.note_plain_keydown_after_focus_loss(plain_text);
        });
        let Some(key_event) = terminal_event else {
            return;
        };
        let associated_text = input_handler
            .read(cx)
            .can_send_kitty_associated_text()
            .then_some(event.keystroke.key_char.as_ref())
            .flatten()
            .filter(|text| !text.is_empty())
            .cloned();
        let Some(input) = terminal_key_input(key_event, modes, associated_text.as_deref()) else {
            return;
        };
        if let TerminalInputEvent::KeyWithText { text, .. } = &input {
            self.remember_key_commit(session_id.clone(), text.clone(), cx);
        }
        self.set_reported_focus_session(Some(session_id), cx);
        let _ = input_handler.update(cx, |handler, cx| handler.emit_input_event(input, cx));
        cx.stop_propagation();
    }

    pub(super) fn handle_terminal_history_key_down(
        &mut self,
        binding: UiSessionBinding,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.terminal_view_bindings.get(&binding.session_id) != Some(&binding) {
            return false;
        }
        if self.handle_quick_select_key(&binding, event, cx) {
            return true;
        }
        if self.handle_keyboard_copy_key(&binding, event, cx) {
            return true;
        }
        if consumed_terminal_shortcut_repeat(&self.keybinding_runtime, event) {
            return true;
        }
        let Some(snapshot) = self.terminal_snapshot_for_binding(&binding).cloned() else {
            return false;
        };
        let tools = match &binding.owner {
            SessionOwner::Ui { .. } => self.workspace_tools.get(&binding.session_id).cloned(),
            SessionOwner::Service { .. } => None,
        };
        let active_gesture = tools
            .as_ref()
            .is_some_and(|tools| tools.read(cx).has_active_selection_gesture(&binding));
        let selection_update_pending = tools
            .as_ref()
            .and_then(|tools| {
                super::terminal_tools_runtime::resolve_owner(self, tools, &binding.session_id, cx)
            })
            .is_some_and(|owner| self.terminal_tools_runtime.selection_may_be_present(&owner));
        let has_selection =
            snapshot.selection.is_some() || active_gesture || selection_update_pending;
        let modifiers = self.terminal_input_modifiers(event.keystroke.modifiers);
        let terminal_event = terminal_key_down_event(event, modifiers);

        if terminal_event
            .is_some_and(|key| key.key == TerminalKey::Escape && key.phase == KeyPhase::Press)
        {
            if self.close_terminal_search_for_binding(&binding, window, cx) {
                self.keybinding_runtime.clear_pending();
                return true;
            }
            if has_selection && let Some(tools) = tools {
                tools.update(cx, |tools, _| tools.cancel_viewport_selection_drag());
                return dispatch_selection_action(
                    self,
                    &binding,
                    TerminalToolsEvent::ClearSelection {
                        session_id: binding.session_id.clone(),
                    },
                    true,
                    window,
                    cx,
                );
            }
            return false;
        }

        let ctrl_insert_dispatch = terminal_event.and_then(|terminal_event| {
            resolve_ctrl_insert_override(
                &mut self.keybinding_runtime,
                terminal_event.key,
                event,
                false,
            )
        });
        let ctrl_insert_override = ctrl_insert_override_wins(ctrl_insert_dispatch.as_ref());

        if !ctrl_insert_override
            && let Some(action) = terminal_event.and_then(|key| {
                terminal_clipboard_shortcut(key.key, event, has_selection, false)
            })
        {
            if event.is_held {
                self.keybinding_runtime.clear_pending();
                return true;
            }
            self.keybinding_runtime
                .remember_terminal_shortcut_key(&event.keystroke);
            match action {
                TerminalClipboardAction::CopySelection => {
                    if !dispatch_selection_action(
                        self,
                        &binding,
                        TerminalToolsEvent::CopySelection {
                            session_id: binding.session_id.clone(),
                        },
                        has_selection,
                        window,
                        cx,
                    ) {
                        self.status = Some(crate::locale::text(
                            "There is no terminal selection to copy.",
                        ));
                        cx.notify();
                    }
                }
                TerminalClipboardAction::Interrupt => {
                    self.status = Some(crate::locale::text(
                        "The terminal has exited; its history is read-only and cannot receive Ctrl+C.",
                    ));
                    cx.notify();
                }
            }
            self.keybinding_runtime.clear_pending();
            return true;
        }

        let reconnecting = matches!(&binding.owner, SessionOwner::Ui { pane_id, .. }
            if self.session_action_projection(pane_id).is_some_and(|action| action.busy));

        if matches!(
            terminal_event.map(|key| key.key),
            Some(TerminalKey::Tab | TerminalKey::BackTab)
        ) && !modifiers.control
            && !modifiers.alt
            && !modifiers.super_key
        {
            self.keybinding_runtime.clear_pending();
            if !event.is_held && !reconnecting {
                self.clear_pending_pane_focus();
                if modifiers.shift
                    || terminal_event.map(|key| key.key) == Some(TerminalKey::BackTab)
                {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                cx.notify();
            }
            return true;
        }

        if terminal_event.map(|key| key.key) == Some(TerminalKey::Enter)
            && !modifiers.control
            && !modifiers.alt
            && !modifiers.super_key
            && !modifiers.shift
        {
            self.keybinding_runtime.clear_pending();
            if !event.is_held
                && !reconnecting
                && let SessionOwner::Ui { tab_id, pane_id } = &binding.owner
                && let Some(action) = self.session_action_projection(pane_id)
                && !action.busy
                && action.binding == binding
            {
                self.reconnect_workspace_pane(
                    tab_id.clone(),
                    pane_id.clone(),
                    action.binding,
                    window,
                    cx,
                );
            }
            return true;
        }

        if matches!(
            terminal_event.map(|key| key.key),
            Some(TerminalKey::Character(_))
        ) && !modifiers.control
            && !modifiers.alt
            && !modifiers.super_key
        {
            self.keybinding_runtime.clear_pending();
            return true;
        }

        let dispatch = ctrl_insert_dispatch.unwrap_or_else(|| {
            resolve_terminal_shortcut(&mut self.keybinding_runtime, event, false)
        });
        match dispatch {
            keybindings::KeybindingDispatch::Unhandled => {}
            keybindings::KeybindingDispatch::Pending => {
                self.keybinding_runtime
                    .remember_terminal_shortcut_key(&event.keystroke);
                return true;
            }
            keybindings::KeybindingDispatch::Action(action) => {
                let consumed = match action {
                    KeybindingAction::TerminalSearch => {
                        self.open_terminal_search_for_binding(&binding, window, cx);
                        true
                    }
                    KeybindingAction::TerminalClearScrollback => {
                        self.clear_scrollback_for_binding(binding.clone(), cx);
                        true
                    }
                    crate::keybindings::KeybindingAction::TerminalPaste => {
                        self.status = Some(crate::locale::text(
                            "The terminal has exited; its history is read-only and cannot receive paste input.",
                        ));
                        cx.notify();
                        true
                    }
                    _ => self.dispatch_keybinding_action(action, window, cx),
                };
                if consumed {
                    self.keybinding_runtime
                        .remember_terminal_shortcut_key(&event.keystroke);
                    return true;
                }
                if ctrl_insert_override {
                    return true;
                }
            }
        }

        if let Some(key) = terminal_event
            && let Some(scroll) =
                viewport_scroll_action_for_keys(key.key, modifiers, snapshot.rows.len().max(1))
        {
            self.keybinding_runtime.clear_pending();
            let _ = dispatch_viewport_scroll(self, &binding, scroll, cx);
            return true;
        }
        false
    }
}

fn dispatch_viewport_scroll(
    root: &mut RootView,
    binding: &UiSessionBinding,
    scroll: TerminalViewportScroll,
    cx: &mut Context<RootView>,
) -> bool {
    match scroll {
        TerminalViewportScroll::Relative(lines) => root.enqueue_session_command(
            SessionCommand::Scroll {
                binding: binding.clone(),
                lines,
            },
            cx,
        ),
        TerminalViewportScroll::Absolute(offset) => {
            root.handle_terminal_viewport_scroll(binding.clone(), offset, cx)
        }
    }
}

fn dispatch_selection_action(
    root: &mut RootView,
    binding: &UiSessionBinding,
    event: TerminalToolsEvent,
    has_selection: bool,
    window: &mut Window,
    cx: &mut Context<RootView>,
) -> bool {
    if !has_selection
        || root.terminal_view_bindings.get(&binding.session_id) != Some(binding)
        || root.terminal_snapshot_for_binding(binding).is_none()
    {
        return false;
    }
    let tools = match &binding.owner {
        SessionOwner::Ui { .. } => root.workspace_tools.get(&binding.session_id).cloned(),
        SessionOwner::Service { .. } => None,
    };
    let Some(tools) = tools else {
        root.status = Some(crate::locale::text(
            "Selection tools for the focused terminal are not ready.",
        ));
        cx.notify();
        return true;
    };
    root.handle_terminal_tools_event_from(tools, &event, window, cx);
    true
}

fn terminal_key_input(
    key: TerminalKeyEvent,
    modes: TerminalModes,
    associated_text: Option<&str>,
) -> Option<TerminalInputEvent> {
    let input = match (
        modes.kitty_keyboard_flags & 0b1_1000 == 0b1_1000,
        associated_text,
    ) {
        (true, Some(text)) => TerminalInputEvent::KeyWithText {
            event: key,
            text: text.to_owned(),
            alternates: TerminalKeyAlternates::default(),
        },
        _ => TerminalInputEvent::Key(key),
    };
    encode_input(&input, modes).map(|_| input)
}

pub(super) fn terminal_key_release_input(
    key: TerminalKey,
    modifiers: InputModifiers,
    modes: TerminalModes,
) -> Option<TerminalInputEvent> {
    terminal_key_input(
        TerminalKeyEvent {
            key,
            phase: KeyPhase::Release,
            modifiers,
        },
        modes,
        None,
    )
}

#[cfg(test)]
#[path = "../../tests/unit/root_terminal_keyboard.rs"]
mod tests;
