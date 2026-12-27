//! Shortcuts of the workspace.

use gpui_kit::{Context, KeyDownEvent, Window};

use super::{
    RootView,
    keybindings::{KeybindingDispatch, KeybindingFocusScope, RootKeybindingRuntime},
};

pub(super) fn handle_app_key_down(
    root: &mut RootView,
    event: &KeyDownEvent,
    focus_scope: KeybindingFocusScope,
    ime_composing: bool,
    text_input_focused: bool,
    window: &mut Window,
    cx: &mut Context<RootView>,
) -> bool {
    match resolve_app_key(
        &mut root.keybinding_runtime,
        event,
        focus_scope,
        ime_composing,
        text_input_focused,
    ) {
        KeybindingDispatch::Unhandled => false,
        KeybindingDispatch::Pending => {
            cx.stop_propagation();
            true
        }
        KeybindingDispatch::Action(action) => {
            if root.dispatch_keybinding_action(action, window, cx) {
                cx.stop_propagation();
                true
            } else {
                false
            }
        }
    }
}

fn resolve_app_key(
    runtime: &mut RootKeybindingRuntime,
    event: &KeyDownEvent,
    focus_scope: KeybindingFocusScope,
    ime_composing: bool,
    text_input_focused: bool,
) -> KeybindingDispatch {
    if focus_scope == KeybindingFocusScope::Editor {
        return runtime.dispatch_editor_shortcut(
            &event.keystroke,
            ime_composing,
            event.prefer_character_input,
            event.is_held,
        );
    }

    if !matches!(
        focus_scope,
        KeybindingFocusScope::App | KeybindingFocusScope::Workspace
    ) || event.prefer_character_input
    {
        runtime.clear_pending();
        return KeybindingDispatch::Unhandled;
    }

    runtime.dispatch(
        &event.keystroke,
        focus_scope,
        ime_composing,
        text_input_focused,
        event.is_held,
    )
}

#[cfg(test)]
#[path = "../../tests/unit/root_app_keybindings.rs"]
mod tests;
