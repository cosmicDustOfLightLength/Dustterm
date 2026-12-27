//! Thin separators shared by the title bar navigation.

use gpui_kit::{AnyElement, Hsla, IntoElement, Styled, div, px, rems};

pub(crate) fn navigation_separator(color: Hsla) -> AnyElement {
    div()
        .w(px(1.))
        .h(rems(1.125))
        .flex_none()
        .bg(color)
        .into_any_element()
}
