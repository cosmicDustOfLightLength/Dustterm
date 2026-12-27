//! Shared sizes and responsive fields of the host editor.

use gpui_kit::{
    AnyElement, App, Bounds, Context, FocusHandle, IntoElement, Pixels, RenderOnce, ScrollHandle,
    SharedString, Size, Subscription, Window, div, point, prelude::*, px, rems, size,
};

use crate::theme::ThemeTokens;

const EDITOR_WIDTH_REM: f32 = 54.0;
const EDITOR_HEIGHT_REM: f32 = 38.0;
const COMPACT_WINDOW_WIDTH_REM: f32 = 54.0;
const STACKED_FIELD_WINDOW_WIDTH_REM: f32 = 36.0;

pub(super) const FORM_FIELD_LABEL_WIDTH_REM: f32 = 8.0;
pub(super) const FORM_FIELD_CONTROL_MAX_WIDTH_REM: f32 = 30.0;
pub(super) const FORM_FIELD_GAP_REM: f32 = 0.75;

pub(super) fn form_field_row_max_width_rems() -> f32 {
    FORM_FIELD_LABEL_WIDTH_REM + FORM_FIELD_GAP_REM + FORM_FIELD_CONTROL_MAX_WIDTH_REM
}

pub(crate) fn host_editor_size(window: &Window) -> Size<Pixels> {
    host_editor_dimensions(window.viewport_size(), window.rem_size())
}

fn host_editor_dimensions(viewport: Size<Pixels>, base: Pixels) -> Size<Pixels> {
    size(
        (viewport.width - base * 2.0)
            .max(px(0.0))
            .min(base * EDITOR_WIDTH_REM),
        (viewport.height - base * 2.0)
            .max(px(0.0))
            .min(base * EDITOR_HEIGHT_REM),
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/connections_layout.rs"]
mod tests;

pub(super) fn compact_editor(window: &Window) -> bool {
    window.viewport_size().width < window.rem_size() * COMPACT_WINDOW_WIDTH_REM
}

#[derive(IntoElement)]
pub(super) struct EditorField {
    label: SharedString,
    input: AnyElement,
    theme: ThemeTokens,
    multiline: bool,
    reveal: Option<(ScrollHandle, SharedString)>,
}

impl EditorField {
    pub(super) fn new(
        label: impl Into<SharedString>,
        input: impl IntoElement,
        theme: ThemeTokens,
        multiline: bool,
    ) -> Self {
        Self {
            label: label.into(),
            input: input.into_any_element(),
            theme,
            multiline,
            reveal: None,
        }
    }

    pub(super) fn reveal_in(
        mut self,
        scroll: ScrollHandle,
        identity: impl Into<SharedString>,
    ) -> Self {
        self.reveal = Some((scroll, identity.into()));
        self
    }
}

impl RenderOnce for EditorField {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let compact = compact_editor(window);
        let stacked =
            window.viewport_size().width < window.rem_size() * STACKED_FIELD_WINDOW_WIDTH_REM;
        let label = div()
            .text_sm()
            .text_color(self.theme.muted)
            .when(!stacked, |label| {
                label.w(rems(FORM_FIELD_LABEL_WIDTH_REM)).flex_shrink_0()
            })
            .when(!stacked && self.multiline, |label| label.pt_2())
            .child(self.label);
        let content = div()
            .flex_1()
            .min_w_0()
            .when(!compact, |content| {
                content.max_w(rems(FORM_FIELD_CONTROL_MAX_WIDTH_REM))
            })
            .child(self.input);
        let row = div()
            .w_full()
            .min_w_0()
            .flex()
            .when(stacked, |row| row.flex_col().items_stretch().gap_1())
            .when(!stacked, |row| {
                row.gap(rems(FORM_FIELD_GAP_REM)).min_h(rems(2.25))
            })
            .when(!stacked && self.multiline, |row| row.items_start())
            .when(!stacked && !self.multiline, |row| row.items_center())
            .child(label)
            .child(content);
        match self.reveal {
            Some((scroll, identity)) => {
                EditorFocusReveal::new(row, scroll, identity).into_any_element()
            }
            None => row.into_any_element(),
        }
    }
}

#[derive(IntoElement)]
pub(super) struct EditorFocusReveal {
    content: AnyElement,
    scroll: ScrollHandle,
    identity: SharedString,
    debug_selector: Option<SharedString>,
}

impl EditorFocusReveal {
    pub(super) fn new(
        content: impl IntoElement,
        scroll: ScrollHandle,
        identity: impl Into<SharedString>,
    ) -> Self {
        Self {
            content: content.into_any_element(),
            scroll,
            identity: identity.into(),
            debug_selector: None,
        }
    }

    pub(super) fn debug_selector(mut self, selector: impl Into<SharedString>) -> Self {
        self.debug_selector = Some(selector.into());
        self
    }
}

#[derive(Clone)]
pub(super) struct EditorFieldScope {
    scroll: ScrollHandle,
    prefix: SharedString,
}

impl EditorFieldScope {
    pub(super) fn new(scroll: ScrollHandle, prefix: impl Into<SharedString>) -> Self {
        Self {
            scroll,
            prefix: prefix.into(),
        }
    }

    pub(super) fn identity(&self, field: impl AsRef<str>) -> SharedString {
        format!("{}:{}", self.prefix, field.as_ref()).into()
    }

    pub(super) fn wrap(
        &self,
        identity: impl AsRef<str>,
        content: impl IntoElement,
    ) -> EditorFocusReveal {
        EditorFocusReveal::new(content, self.scroll.clone(), self.identity(identity))
    }

    pub(super) fn scroll(&self) -> ScrollHandle {
        self.scroll.clone()
    }
}

impl RenderOnce for EditorFocusReveal {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.identity, cx, |window, cx| {
            FieldRevealState::new(self.scroll, window, cx)
        });
        let focus_handle = state.read(cx).focus_handle.clone();
        let measured = state.clone();
        div()
            .track_focus(&focus_handle)
            .when_some(self.debug_selector, |row, selector| {
                row.debug_selector(move || selector.to_string())
            })
            .on_children_prepainted(move |children, _, cx| {
                if let Some(bounds) = children.first().copied() {
                    measured.update(cx, |state, _| state.bounds = Some(bounds));
                }
            })
            .child(self.content)
    }
}

struct FieldRevealState {
    focus_handle: FocusHandle,
    scroll: ScrollHandle,
    bounds: Option<Bounds<Pixels>>,
    _focus_subscription: Subscription,
}

impl FieldRevealState {
    fn new(scroll: ScrollHandle, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle().tab_stop(false);
        let subscription = cx.on_focus_in(&focus_handle, window, |state, window, _| {
            state.reveal_focused_row(window);
        });
        Self {
            focus_handle,
            scroll,
            bounds: None,
            _focus_subscription: subscription,
        }
    }

    fn reveal_focused_row(&mut self, window: &mut Window) {
        let Some(row) = self.bounds else { return };
        let viewport = self.scroll.bounds();
        if viewport.size.width <= px(0.) || viewport.size.height <= px(0.) {
            return;
        }
        let too_tall = row.size.height > viewport.size.height;
        let delta = if too_tall || row.top() < viewport.top() {
            viewport.top() - row.top()
        } else if row.bottom() > viewport.bottom() {
            viewport.bottom() - row.bottom()
        } else {
            return;
        };
        let offset = self.scroll.offset();
        let next_y = (offset.y + delta)
            .max(-self.scroll.max_offset().y)
            .min(px(0.));
        if next_y != offset.y {
            self.scroll.set_offset(point(offset.x, next_y));
            window.on_next_frame(|window, _| window.refresh());
        }
    }
}
