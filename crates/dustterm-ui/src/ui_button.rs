//! Small button for tools.

use gpui_kit::{
    ElementId, SharedString,
    component::{
        Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
    },
    prelude::*,
};

pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon: impl Into<Icon>,
    label: impl Into<SharedString>,
) -> Button {
    let icon: Icon = icon.into();
    Button::new(id)
        .small()
        .ghost()
        .icon(icon)
        .flex_shrink_0()
        .accessibility_label(label)
        .tab_stop(true)
}
