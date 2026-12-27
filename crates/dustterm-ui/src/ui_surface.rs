//! Shared shapes and layers.

use gpui_kit::{Div, SharedString, assets::IconName, component::Icon, div, prelude::*, px};

use crate::theme::ThemeTokens;

pub(crate) fn panel_header(theme: ThemeTokens) -> Div {
    div()
        .flex()
        .items_center()
        .min_w_0()
        .flex_shrink_0()
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap / 2.)
        .gap(theme.metrics.gap)
        .border_b_1()
        .border_color(theme.border)
        .text_size(theme.text_sm)
        .text_color(theme.foreground)
}

pub(crate) fn segmented_tab_bar(theme: ThemeTokens) -> Div {
    div()
        .flex()
        .items_center()
        .min_w_0()
        .flex_shrink_0()
        .p(px(2.))
        .gap(px(2.))
        .rounded(theme.control_radius)
        .bg(theme.secondary)
}

pub(crate) fn panel_empty_state(
    theme: ThemeTokens,
    icon: IconName,
    title: SharedString,
    detail: Option<SharedString>,
) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme.metrics.gap)
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.section_gap)
        .text_center()
        .child(
            Icon::new(icon)
                .size(theme.metrics.icon_size)
                .text_color(theme.muted),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(theme.text_sm)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .child(title),
        )
        .when_some(detail, |this, detail| {
            this.child(
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(detail),
            )
        })
}

pub(crate) fn dialog_actions(theme: ThemeTokens) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .min_w_0()
        .flex_shrink_0()
        .gap(theme.metrics.gap)
}

#[cfg(test)]
#[path = "../tests/unit/ui_surface.rs"]
mod tests;
