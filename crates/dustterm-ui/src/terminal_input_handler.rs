//! Keys and text input of the terminal; the rest goes to GPUI.

use std::ops::Range;

use gpui_kit::{
    App, Bounds, ClipboardItem, InputHandler, KeyBinding, NoAction, Pixels, Point,
    TextInputConfiguration, UTF16Selection, Window,
};

pub(crate) const TERMINAL_INPUT_CONTEXT: &str = "DusttermTerminalInput";

pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", NoAction, Some(TERMINAL_INPUT_CONTEXT)),
        KeyBinding::new("shift-tab", NoAction, Some(TERMINAL_INPUT_CONTEXT)),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", NoAction, Some(TERMINAL_INPUT_CONTEXT)),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-c", NoAction, Some(TERMINAL_INPUT_CONTEXT)),
    ]);
}

fn should_bypass_ime_for_option_as_meta(
    is_macos: bool,
    meta_enabled: bool,
    option_pressed: bool,
) -> bool {
    is_macos && meta_enabled && option_pressed
}

pub(crate) struct TerminalImePreferenceHandler<H> {
    inner: H,
    mac_option_is_meta: bool,
}

impl<H> TerminalImePreferenceHandler<H> {
    pub(crate) const fn new(inner: H, mac_option_is_meta: bool) -> Self {
        Self {
            inner,
            mac_option_is_meta,
        }
    }

    fn ime_override_for_option(&self, is_macos: bool, option_pressed: bool) -> Option<bool> {
        should_bypass_ime_for_option_as_meta(is_macos, self.mac_option_is_meta, option_pressed)
            .then_some(false)
    }
}

impl<H: InputHandler> InputHandler for TerminalImePreferenceHandler<H> {
    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<UTF16Selection> {
        self.inner
            .selected_text_range(ignore_disabled_input, window, cx)
    }

    fn marked_text_range(&mut self, window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        self.inner.marked_text_range(window, cx)
    }

    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<String> {
        self.inner
            .text_for_range(range_utf16, adjusted_range, window, cx)
    }

    fn replace_text_in_range(
        &mut self,
        replacement_range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner
            .replace_text_in_range(replacement_range, text, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner.replace_and_mark_text_in_range(
            range_utf16,
            new_text,
            new_selected_range,
            window,
            cx,
        );
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut App) {
        self.inner.unmark_text(window, cx);
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut App) {
        self.inner.paste(item, window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Bounds<Pixels>> {
        self.inner.bounds_for_range(range_utf16, window, cx)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<usize> {
        self.inner.character_index_for_point(point, window, cx)
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner.set_selected_text_range(range_utf16, window, cx);
    }

    fn element_bounds(&mut self, window: &mut Window, cx: &mut App) -> Option<Bounds<Pixels>> {
        self.inner.element_bounds(window, cx)
    }

    fn text_length_utf16(&mut self, window: &mut Window, cx: &mut App) -> Option<usize> {
        self.inner.text_length_utf16(window, cx)
    }

    fn apple_press_and_hold_enabled(&mut self) -> bool {
        false
    }

    fn accepts_text_input(&mut self, window: &mut Window, cx: &mut App) -> bool {
        self.inner.accepts_text_input(window, cx)
    }

    fn text_input_editable_range(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Range<usize>> {
        self.inner.text_input_editable_range(window, cx)
    }

    fn prefers_ime_for_printable_keys(&mut self, window: &mut Window, cx: &mut App) -> bool {
        if let Some(prefers_ime) =
            self.ime_override_for_option(cfg!(target_os = "macos"), window.modifiers().alt)
        {
            prefers_ime
        } else {
            self.inner.prefers_ime_for_printable_keys(window, cx)
        }
    }

    fn text_input_configuration(
        &mut self,
        window: &mut Window,
        cx: &mut App,
    ) -> TextInputConfiguration {
        self.inner.text_input_configuration(window, cx)
    }
}

#[cfg(test)]
#[path = "../tests/unit/terminal_input_handler.rs"]
mod tests;
