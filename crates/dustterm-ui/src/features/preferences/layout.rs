//! Shared layout of the settings pages. The scroll area needs its rows as direct children,
//! otherwise `ScrollHandle::scroll_to_top_of_item` stops working.

use gpui_kit::{
    AnyElement, ClickEvent, Div, FontWeight, Hsla, IntoElement, ScrollHandle, SharedString,
    Stateful, Window,
    assets::IconName,
    base::Selectable,
    component::{
        Disableable as _, FocusableExt as _, Icon,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
    },
    div,
    prelude::*,
    px, rems,
};

use crate::theme::ThemeTokens;

use super::render_settings::{settings_choice_variant_fill, settings_ghost_variant};

pub(super) const SETTINGS_SIDEBAR_WIDTH_REMS: f32 = 13.75;
pub(crate) const SETTINGS_CONTENT_MAX_WIDTH_REMS: f32 = 56.0;
pub(crate) const SETTINGS_PAGE_PAD_X_REMS: f32 = 2.0;
pub(crate) const SETTINGS_PAGE_PAD_Y_REMS: f32 = 1.5;

pub(super) fn settings_content_width(scroll: &ScrollHandle, window: &Window) -> f32 {
    let measured = scroll.bounds().size.width.as_f32();
    if measured > 0.0 {
        return measured;
    }
    let rem = window.rem_size().as_f32().max(12.0);
    let viewport = window.viewport_size().width.as_f32();
    (viewport - rem * SETTINGS_SIDEBAR_WIDTH_REMS).max(rem * 20.0)
}

pub(super) fn settings_readable_width(scroll: &ScrollHandle, window: &Window) -> f32 {
    let rem = window.rem_size().as_f32().max(12.0);
    let inner = (settings_content_width(scroll, window) - rem * SETTINGS_PAGE_PAD_X_REMS * 2.0)
        .max(rem * 16.0);
    inner.min(rem * SETTINGS_CONTENT_MAX_WIDTH_REMS)
}

pub(super) fn settings_sidebar_surface(theme: ThemeTokens) -> Hsla {
    if theme.materials.image_visible || !theme.materials.compositing_is_opaque {
        theme.content_surface()
    } else {
        theme.sidebar
    }
}

pub(super) fn settings_scroll_page(
    id: impl Into<gpui_kit::ElementId>,
    scroll: &ScrollHandle,
    theme: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .w_full()
        .min_w(px(0.))
        .min_h(px(0.))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .px(rems(SETTINGS_PAGE_PAD_X_REMS))
        .py(rems(SETTINGS_PAGE_PAD_Y_REMS))
        .flex()
        .flex_col()
        .items_center()
        .gap(theme.metrics.section_gap)
}

pub(crate) fn settings_block() -> Div {
    div()
        .w_full()
        .max_w(rems(SETTINGS_CONTENT_MAX_WIDTH_REMS))
        .min_w(px(0.))
        .flex()
        .flex_col()
}

pub(crate) fn settings_page_header(
    title: impl Into<SharedString>,
    description: Option<SharedString>,
    actions: Option<AnyElement>,
    theme: ThemeTokens,
) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .flex_wrap()
        .items_start()
        .justify_between()
        .gap(theme.metrics.gap)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(theme.text_heading)
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(title.into()),
                )
                .when_some(description, |col, description| {
                    col.child(
                        div()
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(description),
                    )
                }),
        )
        .when_some(actions, |row, actions| {
            row.child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme.metrics.gap / 2.)
                    .child(actions),
            )
        })
}

pub(super) fn settings_section_heading(
    title: impl Into<SharedString>,
    trailing: Option<AnyElement>,
    theme: ThemeTokens,
) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .items_center()
        .justify_between()
        .gap(theme.metrics.gap)
        .child(
            div()
                .min_w(px(0.))
                .flex_1()
                .text_size(theme.text_sm)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(title.into()),
        )
        .when_some(trailing, |row, trailing| {
            row.child(div().flex_shrink_0().child(trailing))
        })
}

pub(super) fn settings_group_inner_radius(theme: ThemeTokens) -> gpui_kit::Pixels {
    (theme.radius_panel - px(1.)).max(px(0.))
}

pub(crate) fn settings_group(theme: ThemeTokens) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .bg(theme.content_surface())
        .border_1()
        .border_color(theme.border)
        .rounded(theme.radius_panel)
}

pub(super) fn settings_group_body(theme: ThemeTokens) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .p(theme.metrics.panel_padding)
        .flex()
        .flex_col()
        .gap(theme.metrics.gap * 1.5)
}

pub(crate) fn settings_row(
    icon: Option<IconName>,
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    control: impl IntoElement,
    divider: bool,
    theme: ThemeTokens,
) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .when(divider, |row| row.border_t_1().border_color(theme.border))
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap * 1.25)
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(theme.metrics.gap)
        .child(
            div()
                .flex_1()
                .min_w(rems(12.))
                .flex()
                .items_center()
                .gap(theme.metrics.gap)
                .when_some(icon, |row, icon| {
                    row.child(
                        Icon::new(icon)
                            .size(theme.metrics.icon_size)
                            .text_color(theme.muted)
                            .flex_shrink_0(),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_size(theme.text_sm)
                                .font_weight(theme.settings_medium_font_weight())
                                .text_color(theme.foreground)
                                .child(label.into()),
                        )
                        .when_some(description, |col, description| {
                            col.child(
                                div()
                                    .text_size(theme.text_xs)
                                    .text_color(theme.muted)
                                    .child(description),
                            )
                        }),
                ),
        )
        .child(
            div()
                .flex_shrink_0()
                .max_w_full()
                .min_w(px(0.))
                .child(control),
        )
}

pub(super) fn settings_field(
    label: impl Into<SharedString>,
    control: impl IntoElement,
    help: Option<SharedString>,
    theme: ThemeTokens,
) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .w_full()
                .min_w(px(0.))
                .text_size(theme.text_xs)
                .font_weight(theme.settings_medium_font_weight())
                .text_color(theme.field_label)
                .child(label.into()),
        )
        .child(div().w_full().min_w(px(0.)).child(control))
        .when_some(help, |col, help| {
            col.child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(help),
            )
        })
}

pub(super) struct SettingsDisclosureSpec {
    pub(super) button_id: gpui_kit::ElementId,
    pub(super) title: SharedString,
    pub(super) summary: Option<SharedString>,
    pub(super) expanded: bool,
    pub(super) disabled: bool,
}

pub(super) fn settings_disclosure(
    spec: SettingsDisclosureSpec,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    body: Option<AnyElement>,
    theme: ThemeTokens,
    cx: &gpui_kit::App,
) -> Div {
    let SettingsDisclosureSpec {
        button_id,
        title,
        summary,
        expanded,
        disabled,
    } = spec;
    let inner_radius = settings_group_inner_radius(theme);
    let trigger = Button::new(button_id)
        .compact()
        .custom(settings_ghost_variant(theme, cx))
        .w_full()
        .min_h(theme.metrics.toolbar_height)
        .h_auto()
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap)
        .when(expanded, |button| {
            button.rounded_t(inner_radius).rounded_b(px(0.))
        })
        .when(!expanded, |button| button.rounded(inner_radius))
        .accessibility_label(title.clone())
        .disabled(disabled)
        .child(
            div()
                .w_full()
                .min_w(px(0.))
                .flex()
                .items_center()
                .justify_between()
                .gap(theme.metrics.gap)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme.metrics.gap)
                        .child(
                            Icon::new(if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(theme.metrics.icon_size)
                            .text_color(theme.muted)
                            .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .text_size(theme.text_sm)
                                .font_weight(theme.settings_medium_font_weight())
                                .text_color(theme.foreground)
                                .child(title),
                        ),
                )
                .when_some(summary, |row, summary| {
                    row.child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .truncate()
                            .text_right()
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(summary),
                    )
                }),
        )
        .on_click(on_toggle);

    settings_group(theme)
        .child(trigger)
        .when(expanded, |container| {
            container.when_some(body, |container, body| {
                container.child(
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .border_t_1()
                        .border_color(theme.border)
                        .p(theme.metrics.panel_padding)
                        .child(body),
                )
            })
        })
}

pub(super) struct SettingsChoiceTileSpec {
    pub(super) id: &'static str,
    pub(super) icon: Option<IconName>,
    pub(super) label: SharedString,
    pub(super) description: Option<SharedString>,
    pub(super) accessibility_label: SharedString,
    pub(super) selected: bool,
    pub(super) disabled: bool,
}

pub(super) fn settings_choice_tile(
    spec: SettingsChoiceTileSpec,
    theme: ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    cx: &gpui_kit::App,
) -> Button {
    let SettingsChoiceTileSpec {
        id,
        icon,
        label,
        description,
        accessibility_label,
        selected,
        disabled,
    } = spec;
    let fill = if selected {
        theme.surface_selected()
    } else {
        theme.muted_surface()
    };
    let border = if selected {
        theme.accent.opacity(0.45)
    } else {
        theme.border
    };
    let hover = if selected {
        theme.surface_selected()
    } else {
        theme.surface_hover()
    };
    let active = if selected {
        theme.surface_selected()
    } else {
        theme.muted_surface()
    };
    let fg = theme.settings_choice_foreground(selected);

    Button::new(id)
        .flex_1()
        .flex_basis(px(0.))
        .min_w(px(0.))
        .h_auto()
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap * 1.1)
        .rounded(theme.control_radius)
        .outline()
        .border_1()
        .border_color(border)
        .selected(selected)
        .toggled(selected)
        .accessibility_label(accessibility_label)
        .tab_stop(true)
        .tab_index(0)
        .focus_ring(true)
        .disabled(disabled)
        .on_click(on_click)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(settings_choice_variant_fill(fill))
                .foreground(fg)
                .hover(hover)
                .active(active),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(2.))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(theme.metrics.gap)
                        .child(
                            div()
                                .min_w(px(0.))
                                .flex_1()
                                .flex()
                                .items_center()
                                .gap(theme.metrics.gap / 1.5)
                                .when_some(icon, |row, icon| {
                                    row.child(
                                        Icon::new(icon)
                                            .size(theme.metrics.icon_size)
                                            .text_color(if selected { theme.accent } else { fg })
                                            .flex_shrink_0(),
                                    )
                                })
                                .child(
                                    div()
                                        .min_w(px(0.))
                                        .text_left()
                                        .text_size(theme.text_sm)
                                        .font_weight(if selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            theme.settings_medium_font_weight()
                                        })
                                        .text_color(fg)
                                        .child(label),
                                ),
                        )
                        .when(selected, |row| {
                            row.child(
                                Icon::new(IconName::Check)
                                    .size(px(14.))
                                    .text_color(theme.accent)
                                    .flex_shrink_0(),
                            )
                        }),
                )
                .when_some(description, |col, description| {
                    col.child(
                        div()
                            .w_full()
                            .text_left()
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(description),
                    )
                }),
        )
}

pub(super) fn settings_inline_notice(
    icon: IconName,
    message: impl Into<SharedString>,
    tone: Hsla,
    theme: ThemeTokens,
) -> Div {
    div()
        .w_full()
        .min_w(px(0.))
        .rounded(theme.control_radius)
        .border_1()
        .border_color(tone.opacity(0.24))
        .bg(tone.opacity(0.08))
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap)
        .flex()
        .items_start()
        .gap(theme.metrics.gap)
        .child(
            Icon::new(icon)
                .size(theme.metrics.icon_size)
                .text_color(tone)
                .flex_shrink_0(),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(theme.text_xs)
                .text_color(tone)
                .child(message.into()),
        )
}
