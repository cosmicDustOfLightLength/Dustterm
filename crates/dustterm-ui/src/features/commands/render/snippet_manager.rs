//! Snippet library dialog; it neither parses nor writes configuration.

use crate::theme::ThemeTokens;
use gpui_kit::{
    AnyElement, ClickEvent, ClipboardItem, Context, IntoElement, StatefulInteractiveElement as _,
    Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable, Icon,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    px,
};

use super::super::CommandsView;

impl CommandsView {
    pub(crate) fn render_snippet_overlay_modal(
        &mut self,
        theme: ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = if self.compact_layout {
            theme.for_tool_panel()
        } else {
            theme
        };
        if self.snippet_library_manager_open {
            self.render_snippet_library_manager(theme, cx)
                .into_any_element()
        } else if self.snippet_import_review.is_some() {
            self.render_snippet_import_review(theme, cx)
                .into_any_element()
        } else {
            self.render_snippet_editor_modal(theme, window, cx)
                .into_any_element()
        }
    }

    pub(super) fn render_snippet_library_manager(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let validation_busy = self.snippet_validation_running;
        let directory_busy = self.snippet_directory_request_pending;
        let usage_clear_busy = self.snippet_usage_clear_running;
        let history_loading = self.snippet_history_loading;
        let manager_busy = self.snippet_library_manager_busy();
        let configuration_directory = self.configuration_actions.directory.clone();
        let validator_command = self.configuration_actions.validator_command.clone();
        let history_target = self.snippet_history_target.clone();
        let history_loaded = self.snippet_history_loaded;
        let history_is_empty = self.snippet_history_entries.is_empty();
        let clear_confirm = self.snippet_usage_clear_confirm;
        let manager_status = self.snippet_manager_status.clone();
        let mono_font = cx.theme().mono_font_family.clone();
        let history_rows = self
            .snippet_history_entries
            .iter()
            .map(|entry| {
                let entry_id = entry.id.clone();
                let command = entry.command.clone();
                let target = history_target.clone();
                Button::new(format!("snippet-manager-history-{}", entry.id))
                    .compact()
                    .ghost()
                    .w_full()
                    .h(theme.metrics.row_height)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(mono_font.clone())
                    .tooltip(command.clone())
                    .label(command)
                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                        view.select_snippet_history_entry(&entry_id, target.as_ref(), window, cx);
                    }))
            })
            .collect::<Vec<_>>();
        div()
            .id("snippet-library-manager")
            .size_full()
            .flex()
            .flex_col()
            .min_h(px(0.))
            .overflow_hidden()
            .text_color(theme.foreground)
            .track_focus(&self.snippet_manager_focus)
            .child(
                div()
                    .id("snippet-library-manager-header")
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(theme.metrics.gap)
                    .px(theme.metrics.dialog_padding)
                    .py(theme.metrics.panel_padding)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(theme.text_heading)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(crate::locale::text("Snippet library")),
                    )
                    .child(
                        crate::ui_button::icon_button(
                            "snippet-manager-close",
                            IconName::X,
                            crate::locale::text(
                                "Close snippet library manager",
                            ),
                        )
                        .compact()
                        .w(theme.metrics.control_height)
                        .h(theme.metrics.control_height)
                        .rounded(theme.control_radius)
                        .disabled(manager_busy)
                        .tooltip(crate::locale::text("Close"))
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            if view.snippet_validation_running
                                || view.snippet_directory_request_pending
                            {
                                view.snippet_manager_status = None;
                            }
                            view.close_snippet_library_manager(cx);
                        })),
                    ),
            )
            .child(
                div()
                    .id("snippet-library-manager-content")
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .overflow_y_scroll()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .px(theme.metrics.dialog_padding)
                            .py(theme.metrics.panel_padding)
                            .child(
                                snippet_manager_action_row(
                                    "snippet-manager-config-row",
                                    IconName::FolderOpen,
                                    crate::locale::text("File-based configuration"),
                                    configuration_directory.clone().unwrap_or_else(|| {
                                        crate::locale::text(
                                            "Configuration path is unavailable.",
                                        )
                                        .to_string()
                                    }),
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(theme.metrics.gap)
                                        .child(
                                            crate::ui_button::icon_button(
                                                "snippet-manager-copy-directory",
                                                IconName::Copy,
                                                crate::locale::text(
                                                    "Copy snippet configuration path",
                                                ),
                                            )
                                            .compact()
                                            .tooltip(crate::locale::text(
                                                "Copy path",
                                            ))
                                            .disabled(configuration_directory.is_none())
                                            .on_click(cx.listener(
                                                |view, _: &ClickEvent, _, cx| {
                                                    let Some(directory) = view
                                                        .configuration_actions
                                                        .directory
                                                        .clone()
                                                    else {
                                                        return;
                                                    };
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(directory),
                                                    );
                                                    cx.notify();
                                                },
                                            )),
                                        )
                                        .child(
                                            Button::new("snippet-manager-open-directory")
                                                .compact()
                                                .secondary()
                                                .icon(IconName::FolderOpen)
                                                .label(if directory_busy {
                                                    crate::locale::text("Requesting")
                                                } else {
                                                    crate::locale::text(
                                                        "Open folder",
                                                    )
                                                })
                                                .loading(directory_busy)
                                                .disabled(
                                                    manager_busy
                                                        || configuration_directory.is_none(),
                                                )
                                                .on_click(cx.listener(
                                                    |view, _: &ClickEvent, _, cx| {
                                                        view.open_snippet_configuration_directory(cx);
                                                    },
                                                )),
                                        ),
                                    theme,
                                ),
                            )
                            .child(
                                snippet_manager_action_row(
                                    "snippet-manager-validator-row",
                                    IconName::ShieldCheck,
                                    crate::locale::text("Configuration validation"),
                                    validator_command.clone().unwrap_or_else(|| {
                                        crate::locale::text(
                                            "Use the Dustterm configuration loader to validate the current snippet directory.",
                                        )
                                        .to_string()
                                    }),
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(theme.metrics.gap)
                                        .when(validator_command.is_some(), |actions| {
                                            actions.child(
                                                crate::ui_button::icon_button(
                                                    "snippet-manager-copy-validator",
                                                    IconName::Copy,
                                                    crate::locale::text(
                                                        "Copy configuration validator command",
                                                    ),
                                                )
                                                .compact()
                                                .tooltip(crate::locale::text(
                                                    "Copy validator command",
                                                ))
                                                .on_click(cx.listener(
                                                    |view, _: &ClickEvent, _, cx| {
                                                        let Some(command) = view
                                                            .configuration_actions
                                                            .validator_command
                                                            .clone()
                                                        else {
                                                            return;
                                                        };
                                                        cx.write_to_clipboard(
                                                            ClipboardItem::new_string(command),
                                                        );
                                                        cx.notify();
                                                    },
                                                )),
                                            )
                                        })
                                        .child(
                                            Button::new("snippet-manager-validate")
                                                .compact()
                                                .secondary()
                                                .icon(IconName::ShieldCheck)
                                                .label(if validation_busy {
                                                    crate::locale::text("Validating")
                                                } else {
                                                    crate::locale::text(
                                                        "Validate configuration",
                                                    )
                                                })
                                                .loading(validation_busy)
                                                .disabled(manager_busy)
                                                .on_click(cx.listener(
                                                    |view, _: &ClickEvent, _, cx| {
                                                        view.validate_snippet_configuration(cx);
                                                    },
                                                )),
                                        ),
                                    theme,
                                ),
                            )
                            .child(
                                div()
                                    .id("snippet-manager-history-picker")
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .child(snippet_manager_action_row(
                                        "snippet-manager-history-row",
                                        IconName::RotateCcwClock,
                                        crate::locale::text("Command history"),
                                        crate::locale::text(
                                            "Create an editable copy from a recent command in the focused pane.",
                                        ),
                                        Button::new("snippet-manager-load-history")
                                            .compact()
                                            .secondary()
                                            .icon(IconName::ListClock)
                                            .label(if history_loading {
                                                crate::locale::text("Loading")
                                            } else {
                                                crate::locale::text(
                                                    "Choose a history command",
                                                )
                                            })
                                            .loading(history_loading)
                                            .disabled(manager_busy)
                                            .on_click(cx.listener(
                                                |view, _: &ClickEvent, _, cx| {
                                                    view.load_snippet_history(cx);
                                                },
                                            )),
                                        theme,
                                    ))
                                    .when(history_loaded && history_is_empty, |section| {
                                        section.child(
                                            div()
                                                .id("snippet-manager-history-empty")
                                                .w_full()
                                                .py_2()
                                                .text_size(theme.text_xs)
                                                .text_color(theme.muted)
                                                .child(crate::locale::text(
                                                    "There are no commands to save.",
                                                )),
                                        )
                                    })
                                    .children(history_rows),
                            )
                            .child(
                                div()
                                    .id("snippet-manager-usage-clear")
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .child(snippet_manager_action_row(
                                        "snippet-manager-usage-row",
                                        IconName::ListRestart,
                                        crate::locale::text("Recent usage"),
                                        crate::locale::text(
                                            "Favorites will be kept.",
                                        ),
                                        if clear_confirm {
                                            div()
                                                .id("snippet-manager-usage-clear-confirm")
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .child(
                                                    Button::new("snippet-manager-usage-clear-cancel")
                                                        .compact()
                                                        .ghost()
                                                        .disabled(usage_clear_busy)
                                                        .icon(IconName::X)
                                                        .label(crate::locale::text("Cancel"))
                                                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                                            view.cancel_clear_snippet_usage(cx);
                                                        })),
                                                )
                                                .child(
                                                    Button::new("snippet-manager-usage-clear-confirm")
                                                        .compact()
                                                        .danger()
                                                        .loading(usage_clear_busy)
                                                        .disabled(usage_clear_busy)
                                                        .icon(IconName::ListRestart)
                                                        .label(if usage_clear_busy {
                                                            crate::locale::text("Clearing")
                                                        } else {
                                                            crate::locale::text("Clear")
                                                        })
                                                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                                            view.clear_snippet_usage(cx);
                                                        })),
                                                )
                                                .into_any_element()
                                        } else {
                                            Button::new("snippet-manager-usage-clear-request")
                                                .compact()
                                                .ghost()
                                                .icon(IconName::ListRestart)
                                                .disabled(manager_busy)
                                                .label(crate::locale::text(
                                                    "Clear recent",
                                                ))
                                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                                    view.request_clear_snippet_usage_confirmation(cx);
                                                }))
                                                .into_any_element()
                                        },
                                        theme,
                                    )),
                            )
                            .when_some(manager_status, |content, status| {
                                content.child(
                                    div()
                                        .id("snippet-manager-status")
                                        .w_full()
                                        .py_2()
                                        .text_size(theme.text_xs)
                                        .text_color(theme.foreground)
                                        .child(crate::locale::text(status)),
                                )
                            })
                            ,
                    ),
            )
            .child(
                crate::ui_surface::dialog_actions(theme)
                    .id("snippet-library-manager-footer")
                    .w_full()
                    .px(theme.metrics.dialog_padding)
                    .py(theme.metrics.panel_padding)
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.materials.chrome)
                    .rounded_b(theme.radius_dialog)
                    .child(
                        Button::new("snippet-manager-done")
                            .compact()
                            .secondary()
                            .icon(IconName::Check)
                            .label(crate::locale::text("Done"))
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                if view.snippet_validation_running
                                    || view.snippet_directory_request_pending
                                {
                                    view.snippet_manager_status = None;
                                }
                                view.finish_snippet_library_manager(cx);
                            })),
                    ),
            )
    }
}

fn snippet_manager_action_row(
    id: &'static str,
    icon: IconName,
    title: impl IntoElement,
    detail: impl IntoElement,
    action: impl IntoElement,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .id(id)
        .w_full()
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(theme.metrics.gap)
        .py(theme.metrics.panel_padding)
        .border_b_1()
        .border_color(theme.border)
        .child(
            Icon::new(icon)
                .size(theme.metrics.icon_size)
                .text_color(theme.muted),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(theme.text_sm)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(title),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(detail),
                ),
        )
        .child(div().flex_shrink_0().child(action))
}
