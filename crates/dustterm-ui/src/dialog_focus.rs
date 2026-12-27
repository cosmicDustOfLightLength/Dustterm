//! Keyboard focus of a freshly opened confirmation dialog.

use std::cell::Cell;

use gpui_kit::{
    App, Div, FocusHandle, InteractiveElement as _, IntoElement, ParentElement as _, Window, div,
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
