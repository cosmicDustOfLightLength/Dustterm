//! tmux quick reference; templates cannot be run with one Enter.

use gpui_kit::{
    App, ClickEvent, Context, IntoElement, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable, Icon,
        button::{Button, ButtonVariants},
        tooltip::Tooltip,
    },
    div,
    prelude::*,
};

use super::super::super::{
    OperationsView, TmuxQuickrefKind,
    quickref::{TmuxQuickrefItem, commands as tmux_commands, shortcuts as tmux_shortcuts},
};
use crate::theme::ThemeTokens;

impl OperationsView {
    pub(super) fn render_tmux_tool_rail_quickref(
        &self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let expanded = self.tmux_panel.quickref_open;
        let entity = cx.entity().clone();
        let mut panel = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(theme.metrics.gap)
            .pt(theme.metrics.gap)
            .border_t_1()
            .border_color(theme.border)
            .child(tmux_tool_rail_quickref_toggle(
                expanded,
                theme,
                move |_, _, app| {
                    entity.update(app, |view, cx| {
                        view.tmux_panel.toggle_quickref();
                        cx.notify();
                    });
                },
            ));
        if expanded {
            let command_send_available = self.tmux_quickref_binding.is_some() && !self.busy;
            let command_unavailable_reason = if self.tmux_quickref_binding.is_none() {
                crate::locale::text("Focus a terminal first")
            } else {
                crate::locale::text("An operation is in progress")
            };
            let shortcut_send_available = command_send_available && self.tmux_detach_ready();
            let shortcut_unavailable_reason = if !command_send_available {
                command_unavailable_reason.clone()
            } else {
                crate::locale::text("Current terminal is not attached to a tmux session")
            };
            panel = panel
                .child(quickref_group_heading(
                    crate::locale::text("Commands"),
                    theme,
                ))
                .child(self.render_tmux_quickref_list(
                    "tmux-panel-command",
                    tmux_commands(),
                    command_send_available,
                    command_unavailable_reason,
                    theme,
                    cx,
                ))
                .child(quickref_group_heading(
                    crate::locale::text("Shortcuts"),
                    theme,
                ))
                .child(self.render_tmux_quickref_list(
                    "tmux-panel-shortcut",
                    tmux_shortcuts(),
                    shortcut_send_available,
                    shortcut_unavailable_reason,
                    theme,
                    cx,
                ));
        }
        panel
    }

    pub(super) fn render_tmux_quickref(
        &self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = self.tmux_quickref_open;
        let entity = cx.entity().clone();
        let mut panel = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(theme.metrics.gap)
            .pt(theme.metrics.gap)
            .border_t_1()
            .border_color(theme.border)
            .child(tmux_quickref_toggle_button(
                "tmux-quickref-toggle",
                None,
                open,
                theme,
                move |_, _, app| {
                    entity.update(app, |view, cx| {
                        view.tmux_quickref_open = !view.tmux_quickref_open;
                        cx.notify();
                    });
                },
            ));
        if open {
            let command_send_available = self.tmux_details.session_id.is_some()
                && self.tmux_quickref_binding.is_some()
                && !self.busy;
            let command_unavailable_reason = if self.tmux_quickref_binding.is_none() {
                crate::locale::text("Focus a matching terminal first")
            } else if self.tmux_details.session_id.is_none() {
                crate::locale::text("Expand a session first")
            } else {
                crate::locale::text("An operation is in progress")
            };
            let shortcut_send_available = command_send_available && self.tmux_detach_ready();
            let shortcut_unavailable_reason = if !command_send_available {
                command_unavailable_reason.clone()
            } else {
                crate::locale::text("Current terminal is not attached to a tmux session")
            };
            panel = panel
                .child(quickref_group_heading(
                    crate::locale::text("Commands"),
                    theme,
                ))
                .child(self.render_tmux_quickref_list(
                    "tmux-quickref-command",
                    tmux_commands(),
                    command_send_available,
                    command_unavailable_reason,
                    theme,
                    cx,
                ))
                .child(quickref_group_heading(
                    crate::locale::text("Shortcuts"),
                    theme,
                ))
                .child(self.render_tmux_quickref_list(
                    "tmux-quickref-shortcut",
                    tmux_shortcuts(),
                    shortcut_send_available,
                    shortcut_unavailable_reason,
                    theme,
                    cx,
                ));
        }
        panel
    }

    fn render_tmux_quickref_list(
        &self,
        id_prefix: &'static str,
        items: &[TmuxQuickrefItem],
        send_available: bool,
        unavailable_reason: gpui_kit::SharedString,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let mono_font_family = cx.theme().mono_font_family.clone();
        let count = items.len();
        let mut rows = div().w_full().min_w_0().flex().flex_col();
        for (index, item) in items.iter().copied().enumerate() {
            let copy_text = tmux_quickref_copy_text(item).to_owned();
            let direct_send_allowed = tmux_quickref_can_direct_send(item);
            let copy_label = if item.kind == TmuxQuickrefKind::Shortcut {
                crate::locale::text("Copy shortcut")
            } else if item.template_only {
                crate::locale::text("Copy template command (edit placeholder)")
            } else {
                crate::locale::text("Copy command")
            };
            let send_tooltip = if !direct_send_allowed {
                crate::locale::text(
                    "Contains placeholder name; copy and edit instead of executing directly",
                )
            } else if !send_available {
                unavailable_reason.clone()
            } else {
                crate::locale::text("Send to current terminal")
            };
            let display_tooltip = gpui_kit::SharedString::from(item.display);
            let row = div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .gap(theme.metrics.gap)
                .px(theme.metrics.gap / 2.)
                .py(theme.metrics.gap * 0.625)
                .rounded(theme.control_radius)
                .hover(move |style| style.bg(theme.surface_hover()))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(theme.metrics.gap / 4.)
                        .child(
                            div()
                                .id(format!("{id_prefix}-{index}-display"))
                                .min_w_0()
                                .truncate()
                                .text_size(theme.text_xs)
                                .font_family(mono_font_family.clone())
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .tooltip(move |window, cx| {
                                    Tooltip::new(display_tooltip.clone()).build(window, cx)
                                })
                                .child(item.display),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(theme.text_xs)
                                .text_color(theme.muted)
                                .child(crate::locale::text(item.label_en)),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(theme.metrics.gap / 2.)
                        .child(
                            crate::ui_button::icon_button(
                                format!("{id_prefix}-{index}-copy"),
                                IconName::Copy,
                                copy_label.clone(),
                            )
                            .rounded(theme.control_radius)
                            .tooltip(copy_label)
                            .on_click(cx.listener(
                                move |_, _: &ClickEvent, _, cx| {
                                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(
                                        copy_text.clone(),
                                    ));
                                },
                            )),
                        )
                        .child(
                            crate::ui_button::icon_button(
                                format!("{id_prefix}-{index}-send"),
                                IconName::Send,
                                send_tooltip.clone(),
                            )
                            .rounded(theme.control_radius)
                            .tooltip(send_tooltip)
                            .disabled(!direct_send_allowed || !send_available)
                            .on_click(cx.listener(
                                move |view, _: &ClickEvent, _, cx| {
                                    if tmux_quickref_can_direct_send(item) {
                                        view.send_tmux_quickref(item, cx);
                                    }
                                },
                            )),
                        ),
                );
            rows = rows.child(
                div()
                    .w_full()
                    .min_w_0()
                    .when(index + 1 < count, |slot| {
                        slot.border_b_1().border_color(theme.border)
                    })
                    .child(row),
            );
        }
        rows
    }
}

fn quickref_group_heading(label: gpui_kit::SharedString, theme: ThemeTokens) -> impl IntoElement {
    div()
        .pt(theme.metrics.gap / 2.)
        .px(theme.metrics.gap / 2.)
        .text_size(theme.text_xs)
        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
        .text_color(theme.muted)
        .child(label)
}

pub(in crate::features::operations::render) fn tmux_tool_rail_quickref_toggle(
    expanded: bool,
    theme: ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    tmux_quickref_toggle_button(
        "tmux-panel-quickref-toggle",
        Some("rr-tmux-quickref-toggle"),
        expanded,
        theme,
        on_click,
    )
}

fn tmux_quickref_toggle_button(
    id: &'static str,
    debug_selector: Option<&'static str>,
    expanded: bool,
    theme: ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Button {
    let button = Button::new(id)
        .compact()
        .w_full()
        .h(theme.metrics.control_height)
        .rounded(theme.control_radius)
        .ghost()
        .toggled(expanded)
        .tab_stop(true)
        .accessibility_label(if expanded {
            crate::locale::text("Collapse quick commands")
        } else {
            crate::locale::text("Expand quick commands")
        })
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .gap(theme.metrics.gap)
                .child(Icon::new(IconName::Keyboard).text_color(theme.accent))
                .child(
                    div()
                        .text_size(theme.text_sm)
                        .child(crate::locale::text("Quick commands")),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(crate::locale::text("20 items")),
                )
                .child(
                    Icon::new(if expanded {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .text_color(theme.muted),
                ),
        )
        .on_click(on_click);
    if let Some(selector) = debug_selector {
        button.debug_selector(move || selector.into())
    } else {
        button
    }
}

pub(in crate::features::operations::render) fn tmux_quickref_copy_text(
    item: TmuxQuickrefItem,
) -> &'static str {
    item.display
}

pub(in crate::features::operations::render) const fn tmux_quickref_can_direct_send(
    item: TmuxQuickrefItem,
) -> bool {
    !item.template_only
}
