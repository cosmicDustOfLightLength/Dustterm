//! Keyboard focus and buttons of confirmation dialogs.

use std::cell::Cell;

use gpui_kit::{
    Action, App, Div, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Window,
    assets::IconName,
    component::{
        button::{Button, ButtonVariants as _},
        dialog::{Cancel, Confirm, DialogFooter},
    },
    div,
};

/// Holds the focus on the text of a dialog instead of its first button.
///
/// The component library focuses the first control of a new dialog. That is the wrong place when
/// Enter has to run the dialog's own confirmation, or when the first control is the risky one.
pub(crate) struct DialogFocus {
    handle: FocusHandle,
    pending: Cell<bool>,
}

impl DialogFocus {
    /// Call once for each opening, outside the closure that builds the dialog.
    pub(crate) fn new(cx: &App) -> Self {
        Self {
            handle: cx.focus_handle(),
            pending: Cell::new(true),
        }
    }

    /// Wraps the dialog text; takes the focus only on the first build.
    pub(crate) fn hold(
        &self,
        content: impl IntoElement,
        window: &mut Window,
        cx: &mut App,
    ) -> Div {
        if self.pending.replace(false) {
            self.handle.focus(window, cx);
        }
        div().track_focus(&self.handle).child(content)
    }
}

/// "Cancel" and the action of a dialog with icons; the buttons of the library itself have none.
pub(crate) struct DialogButtons {
    cancel: FocusHandle,
    confirm: FocusHandle,
}

impl DialogButtons {
    /// Call once for each opening, outside the closure that builds the dialog.
    pub(crate) fn new(cx: &App) -> Self {
        Self {
            cancel: cx.focus_handle(),
            confirm: cx.focus_handle(),
        }
    }

    /// The action deletes or closes something.
    pub(crate) fn danger(&self, label: SharedString, icon: IconName) -> DialogFooter {
        self.footer(Button::new("ok").danger().icon(icon).label(label))
    }

    /// The action is the usual way to go on.
    pub(crate) fn primary(&self, label: SharedString, icon: IconName) -> DialogFooter {
        self.footer(Button::new("ok").primary().icon(icon).label(label))
    }

    /// They run `on_cancel` and `on_ok` of the dialog. "Cancel" comes first and so has the focus,
    /// unless a `DialogFocus` takes it.
    fn footer(&self, action: Button) -> DialogFooter {
        DialogFooter::new()
            .child(Self::button(
                Button::new("cancel")
                    .icon(IconName::X)
                    .label(crate::locale::text("Cancel")),
                &self.cancel,
                Cancel,
            ))
            .child(Self::button(
                action,
                &self.confirm,
                Confirm { secondary: false },
            ))
    }

    fn button(button: Button, focus: &FocusHandle, action: impl Action) -> impl IntoElement {
        let target = focus.clone();
        button
            .track_focus(focus)
            // The key that opened the dialog may still be held; its repeats must not press a button.
            .capture_key_down(|event, window, _| {
                if event.is_held && matches!(event.keystroke.key.as_str(), "enter" | "space") {
                    window.prevent_default();
                }
            })
            // From the button itself, so it also works when something else has the focus.
            .on_click(move |_, window, cx| target.dispatch_action(&action, window, cx))
    }
}
