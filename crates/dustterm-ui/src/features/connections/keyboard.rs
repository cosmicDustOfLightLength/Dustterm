//! Save shortcut in the host form; it checks for input composition first.

use gpui_kit::{
    Context, KeyDownEvent, Window,
    component::{WindowExt as _, input::AnyInputState},
};

use super::panel::{ConnectionsEditorKind, ConnectionsPanel};

impl ConnectionsPanel {
    pub(super) fn handle_confirmation_escape(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !event.keystroke.key.eq_ignore_ascii_case("escape")
            || event.keystroke.modifiers.modified()
            || event.is_held
        {
            return;
        }
        if !self.has_pending_deletion_confirmation() {
            return;
        }
        window.prevent_default();
        cx.stop_propagation();
        self.cancel_pending_deletion_confirmation(cx);
    }

    pub(super) fn handle_editor_save_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.editor_open()
            || !event.keystroke.key.eq_ignore_ascii_case("s")
            || !event.keystroke.modifiers.secondary(cx)
            || event.keystroke.modifiers.alt
            || event.keystroke.modifiers.shift
        {
            return;
        }
        let (multiline, composing) = match window.focused_input(cx) {
            Some(AnyInputState::Input(input)) => (false, input.read(cx).is_composing()),
            Some(AnyInputState::Textarea(_)) | Some(AnyInputState::Editor(_)) => (true, false),
            Some(AnyInputState::Otp(_)) => (false, true),
            None => (false, false),
        };
        window.prevent_default();
        cx.stop_propagation();
        if !shortcut_may_save(
            event.is_held,
            multiline,
            composing,
            self.presentation.shows_group_editor() || self.pending_editor_discard,
        ) {
            return;
        }
        match self.active_editor_kind {
            Some(ConnectionsEditorKind::Local) => self.save_local_host(window, cx),
            Some(ConnectionsEditorKind::Remote) => self.save_editor(window, cx),
            None => {}
        }
    }
}

fn shortcut_may_save(held: bool, multiline: bool, composing: bool, nested: bool) -> bool {
    !held && !multiline && !composing && !nested
}

#[cfg(test)]
#[path = "../../../tests/unit/connections_keyboard.rs"]
mod tests;
