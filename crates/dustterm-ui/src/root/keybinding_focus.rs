//! Works out which part of the window has the focus for shortcuts.

use gpui_kit::{KeyContext, KeyDownEvent};

use super::keybindings::KeybindingFocusScope;

const TEXT_INPUT_CONTEXTS: [&str; 3] = ["Input", "TextInput", "DusttermTextInput"];

pub(super) fn classify_focus_scope(
    contexts: &[KeyContext],
    modal_active: bool,
) -> KeybindingFocusScope {
    if modal_active || context_present(contexts, &["Modal", "Menu", "Popover", "PopupMenu"]) {
        return KeybindingFocusScope::Modal;
    }
    if is_text_input_context(contexts) {
        return KeybindingFocusScope::Editor;
    }
    if context_present(contexts, &["DusttermTerminal"]) {
        return KeybindingFocusScope::Terminal;
    }
    if context_present(contexts, &["DusttermWorkspace"]) {
        return KeybindingFocusScope::Workspace;
    }
    KeybindingFocusScope::App
}

pub(super) fn is_text_input_context(contexts: &[KeyContext]) -> bool {
    context_present(contexts, &TEXT_INPUT_CONTEXTS)
}

pub(super) fn modal_key_uses_platform_text(contexts: &[KeyContext], event: &KeyDownEvent) -> bool {
    if !is_text_input_context(contexts) {
        return false;
    }
    if event.prefer_character_input {
        return true;
    }
    let modifiers = event.keystroke.modifiers;
    !modifiers.control
        && !modifiers.platform
        && !modifiers.alt
        && !modifiers.function
        && event
            .keystroke
            .key_char
            .as_ref()
            .is_some_and(|text| !text.is_empty() && !text.chars().any(char::is_control))
}

pub(super) fn pane_key_is_owned_by_ime(ime_composing: bool) -> bool {
    ime_composing
}

pub(super) fn suggestion_overlays_visible(
    ime_composing: bool,
    menu_matches_binding: bool,
    has_inline_ghost: bool,
) -> bool {
    !ime_composing && (menu_matches_binding || has_inline_ghost)
}

fn context_present(contexts: &[KeyContext], names: &[&str]) -> bool {
    contexts
        .iter()
        .any(|context| names.iter().any(|name| context.contains(name)))
}

pub(super) struct KeybindingFocusTracker<T> {
    focused: Option<T>,
    initialized: bool,
}

impl<T> Default for KeybindingFocusTracker<T> {
    fn default() -> Self {
        Self {
            focused: None,
            initialized: false,
        }
    }
}

impl<T: PartialEq> KeybindingFocusTracker<T> {
    pub(super) fn observe(&mut self, focused: Option<T>) -> bool {
        let changed = !self.initialized || self.focused != focused;
        self.focused = focused;
        self.initialized = true;
        changed
    }

    pub(super) fn reset(&mut self) {
        self.focused = None;
        self.initialized = false;
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_keybinding_focus.rs"]
mod tests;
