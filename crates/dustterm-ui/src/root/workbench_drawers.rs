//! Drawers for narrow windows.

use gpui_kit::{
    AnyElement, ClickEvent, Context, Entity, FocusHandle, IntoElement,
    assets::IconName,
    component::{
        FocusTrapElement as _,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    px,
};

use dustterm_application::preferences::ToolRailToolId;

use crate::{features::connections::HostNavigation, theme::ThemeTokens};

use super::{RootView, workbench::tool_rail_label};

pub(super) struct ToolDrawerLayout {
    pub left: f32,
    pub right: f32,
    pub width: f32,
}

pub(super) struct HostDrawerLayout {
    pub width: f32,
    pub right_inset: f32,
}

pub(super) fn render_compact_host_drawer(
    host_navigation: Option<Entity<HostNavigation>>,
    footer: Option<AnyElement>,
    layout: HostDrawerLayout,
    theme: ThemeTokens,
    panel_background: gpui_kit::Hsla,
    focus_handle: &FocusHandle,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let close_label = crate::locale::text("Close host list");
    let navigation = host_navigation.map_or_else(
        || {
            div()
                .flex_1()
                .text_color(theme.muted)
                .child(crate::locale::text("Host navigation is not configured."))
                .into_any_element()
        },
        |navigation| {
            div()
                .id("workbench-host-drawer-navigation")
                .flex_1()
                .min_h(px(0.))
                .overflow_hidden()
                .child(navigation)
                .into_any_element()
        },
    );

    div()
        .id("workbench-compact-host-drawer-overlay")
        .absolute()
        .top_0()
        .bottom_0()
        .left_0()
        .right(px(layout.right_inset))
        .occlude()
        .flex()
        .bg(theme.scrim)
        .on_click(cx.listener(|root, _: &ClickEvent, window, cx| {
            root.dismiss_compact_drawer(None, window, cx);
        }))
        .child(
            div()
                .id("workbench-compact-host-drawer-surface")
                .on_key_down(cx.listener(|root, event, window, cx| {
                    root.handle_compact_drawer_key_down(None, event, window, cx);
                }))
                .w(px(layout.width))
                .h_full()
                .occlude()
                .flex()
                .flex_col()
                .overflow_hidden()
                .border_1()
                .border_color(theme.border)
                .bg(panel_background)
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    crate::ui_surface::panel_header(theme)
                        .id("workbench-compact-host-drawer-header")
                        .w_full()
                        .min_h(theme.metrics.toolbar_height)
                        .justify_between()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .child(crate::locale::text("Hosts")),
                        )
                        .child(
                            Button::new("workbench-close-compact-host-drawer")
                                .compact()
                                .ghost()
                                .w(theme.metrics.control_height)
                                .h(theme.metrics.control_height)
                                .flex_shrink_0()
                                .icon(IconName::PanelLeft)
                                .accessibility_label(close_label.clone())
                                .tooltip(close_label)
                                .tab_stop(true)
                                .on_click(cx.listener(|root, _: &ClickEvent, window, cx| {
                                    root.dismiss_compact_drawer(None, window, cx);
                                })),
                        ),
                )
                .child(navigation)
                .children(footer)
                .focus_trap("workbench-compact-host-drawer-focus-trap", focus_handle),
        )
        .into_any_element()
}

pub(super) fn render_compact_tool_drawer(
    content: AnyElement,
    tool: ToolRailToolId,
    layout: ToolDrawerLayout,
    theme: ThemeTokens,
    _panel_background: gpui_kit::Hsla,
    focus_handle: &FocusHandle,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let close_label = crate::locale::text("Close tool panel");
    (div()
            .id("workbench-compact-tool-drawer-overlay")
            .absolute()
            .top(px(0.))
            .bottom(px(0.))
            .left(px(layout.left))
            .right(px(layout.right))
            .occlude()
            .flex()
            .justify_end()
            .pr(theme.metrics.gap)
            .py(theme.metrics.gap)
            .bg(theme.tool_drawer_scrim)
            .on_click(cx.listener(move |root, _: &ClickEvent, window, cx| {
                root.dismiss_compact_drawer(Some(tool), window, cx);
            }))
            .child((div()
                    .id("workbench-compact-tool-drawer-surface")
                    .on_key_down(cx.listener(move |root, event, window, cx| {
                        root.handle_compact_drawer_key_down(Some(tool), event, window, cx);
                    }))
                    .w(px(layout.width))
                    .h_full()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .occlude()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(theme.radius_panel)
                    .shadow_lg()
                    .border_1()
                    .border_color(theme.tool_panel_border)
                    .bg(theme.floating_surface)
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(
                        crate::ui_surface::panel_header(theme)
                            .id("workbench-compact-tool-drawer-header")
                            .w_full()
                            .min_h(theme.metrics.toolbar_height)
                            .justify_between()
                            .border_color(theme.tool_panel_border)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(tool_rail_label(tool)),
                            )
                            .child(
                                Button::new("workbench-close-compact-tool-drawer")
                                    .compact()
                                    .ghost()
                                    .w(theme.metrics.control_height)
                                    .h(theme.metrics.control_height)
                                    .flex_shrink_0()
                                    .icon(IconName::X)
                                    .accessibility_label(close_label.clone())
                                    .tooltip(crate::locale::text("Close"))
                                    .tab_stop(true)
                                    .on_click(cx.listener(
                                        move |root, _: &ClickEvent, window, cx| {
                                            root.dismiss_compact_drawer(Some(tool), window, cx);
                                        },
                                    )),
                            ),
                    )
                    .child(content)
                    .focus_trap("workbench-compact-tool-drawer-focus-trap", focus_handle)).into_any_element())).into_any_element()
}

pub(super) fn tool_drawer_width(
    viewport_width: f32,
    left_inset: f32,
    right_inset: f32,
    preferred_width: f32,
) -> f32 {
    let available = (viewport_width - left_inset - right_inset).max(0.0);
    let preferred = if preferred_width.is_finite() {
        preferred_width.clamp(134.0, 440.0)
    } else {
        364.0
    };
    if available.is_finite() {
        preferred.min(available)
    } else {
        0.0
    }
}
