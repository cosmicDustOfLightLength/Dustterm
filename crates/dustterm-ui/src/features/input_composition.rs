//! Shared key handling, so typing never triggers actions of a parent popup.

use gpui_kit::{
    App, Entity, EntityInputHandler as _, KeyBinding, NoAction, Window,
    component::input::InputState,
};

pub(crate) const PICKER_INPUT_CONTEXT: &str = "DusttermPickerInput";

pub(crate) fn init(cx: &mut App) {
    cx.bind_keys(picker_input_bindings());
}

fn picker_input_bindings() -> [KeyBinding; 2] {
    [
        KeyBinding::new("enter", NoAction, Some(PICKER_INPUT_CONTEXT)),
        KeyBinding::new("space", NoAction, Some(PICKER_INPUT_CONTEXT)),
    ]
}

pub(crate) fn cancel_input_composition(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut App,
) {
    if input.read(cx).is_composing() {
        input.update(cx, |input, cx| input.unmark_text(window, cx));
        window.prevent_default();
        cx.stop_propagation();
    }
}

#[cfg(test)]
#[path = "../../tests/unit/input_composition.rs"]
mod tests;
