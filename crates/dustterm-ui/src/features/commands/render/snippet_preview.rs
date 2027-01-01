//! Preview and actions of an opened snippet row.

use gpui_kit::{
    ClickEvent, Context, InteractiveElement as _, IntoElement, StatefulInteractiveElement as _,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable as _,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    px,
};
use dustterm_domain::commands::{SnippetDefaultAction, SnippetPreferenceKey};
use zeroize::Zeroize;

use crate::theme::ThemeTokens;

use super::super::super::{
    CommandsView,
    snippet_browser::{SnippetInlinePreview, snippet_preview_copy_is_allowed},
    snippet_fill::{
        TerminalFillAction, render_selected_snippet_direct, render_selected_snippet_preview,
    },
};

impl CommandsView {
    pub(super) fn render_snippet_inline_preview(
        &mut self,
        key: &SnippetPreferenceKey,
        stale: bool,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        if stale {
            return None;
        }

        let state = self.snippet_inline_preview.clone();
        match state {
            SnippetInlinePreview::Collapsed => None,
            SnippetInlinePreview::Failed {
                key: failed_key,
                message,
            } if failed_key == *key => Some(
                div()
                    .id(format!(
                        "snippet-preview-failed-{}-{}",
                        preview_origin(key),
                        key.snippet_id
                    ))
                    .w_full()
                    .px_3()
                    .pb_2()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(theme.text_xs)
                            .text_color(theme.error)
                            .child(crate::locale::text(message)),
                    )
                    .child(
                        Button::new(format!(
                            "snippet-preview-retry-{}-{}",
                            preview_origin(key),
                            key.snippet_id
                        ))
                        .compact()
                        .secondary()
                        .icon(IconName::RefreshCw)
                        .label(crate::locale::text("Retry"))
                        .on_click(cx.listener({
                            let key = key.clone();
                            move |view, _: &ClickEvent, window, cx| {
                                view.retry_snippet_preview(key.clone(), window, cx);
                            }
                        })),
                    )
                    .into_any_element(),
            ),
            SnippetInlinePreview::Ready(ready_key) if ready_key == *key => {
                if !self.selected_snippet_matches_key(key) {
                    return Some(
                        div()
                            .id("snippet-preview-selection-mismatch")
                            .w_full()
                            .px_3()
                            .pb_2()
                            .text_size(theme.text_xs)
                            .text_color(theme.warning)
                            .child(crate::locale::text(
                                "The detail source changed. Collapse and reopen this entry.",
                            ))
                            .into_any_element(),
                    );
                }

                let (preview_command, preview_sensitive) =
                    render_selected_snippet_preview(self, cx).unwrap_or_else(|| {
                        (
                            self.snippet_command.read(cx).text().to_string(),
                            self.selected_snippet_sensitive,
                        )
                    });
                let rendered_for_fill = render_selected_snippet_direct(self, cx);
                let terminal_fill_multiline = rendered_for_fill
                    .as_ref()
                    .is_some_and(|rendered| terminal_fill_command_is_multiline(&rendered.command));
                let terminal_fill_command_valid = rendered_for_fill
                    .as_ref()
                    .is_some_and(|rendered| terminal_fill_command_is_valid(&rendered.command));
                if let Some(mut rendered) = rendered_for_fill {
                    rendered.command.zeroize();
                }
                let has_variables = !self.snippet_variables.is_empty();
                let copy_allowed = snippet_preview_copy_is_allowed(preview_sensitive);
                let copy_label = if !copy_allowed {
                    crate::locale::text("Commands with sensitive values cannot be copied")
                } else if has_variables {
                    crate::locale::text("Copy rendered command")
                } else {
                    crate::locale::text("Copy command")
                };
                let mono_font = cx.theme().mono_font_family.clone();
                let variables = self.render_snippet_runtime_variables(theme, cx);
                let fill_primary = self.snippet_default_action == SnippetDefaultAction::Insert;
                let run_primary = self.snippet_default_action == SnippetDefaultAction::Run;
                let fill_blocked = self.snippet_terminal_fill_blocked();
                let fill_loading =
                    self.snippet_terminal_fill_action_in_flight(TerminalFillAction::Fill);
                let run_loading =
                    self.snippet_terminal_fill_action_in_flight(TerminalFillAction::Run);
                let builtin_reconciling = self.builtin_copy_requires_reconciliation();
                let has_target = self.ui_session_binding.is_some() && self.session_id.is_some();
                let can_edit = !self.snippet_saving
                    && !self.confirm_snippet_delete
                    && self.pending_snippet_transition.is_none()
                    && !self.snippet_terminal_fill_in_flight();
                let can_fill = !self.snippet_saving
                    && !self.confirm_snippet_delete
                    && self.pending_snippet_transition.is_none()
                    && !fill_blocked;
                let can_fill_terminal = can_fill
                    && has_target
                    && self.snippet_execution.is_some()
                    && self.selected_snippet.is_some()
                    && terminal_fill_command_valid;
                let can_send = has_target
                    && self.snippet_execution.is_some()
                    && !fill_blocked
                    && self.pending_snippet_run.is_none()
                    && !self.snippet_saving
                    && !self.confirm_snippet_delete
                    && self.pending_snippet_transition.is_none();
                let variable_body = (!variables.is_empty()).then(|| {
                    div()
                        .id("snippet-preview-runtime-variables")
                        .w_full()
                        .max_h(px(180.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(theme.metrics.gap)
                        .children(variables)
                });

                Some(
                    div()
                        .id(format!(
                            "snippet-preview-ready-{}-{}",
                            preview_origin(key),
                            key.snippet_id
                        ))
                        .w_full()
                        .min_w(px(0.))
                        .px(theme.metrics.panel_padding)
                        .pb(theme.metrics.panel_padding)
                        .flex()
                        .flex_col()
                        .gap(theme.metrics.gap)
                        .child(
                            div()
                                .id("snippet-preview-command-template")
                                .w_full()
                                .max_h(px(96.))
                                .overflow_x_scroll()
                                .overflow_y_scroll()
                                .px(theme.metrics.gap)
                                .py(theme.metrics.gap)
                                .rounded(theme.control_radius)
                                .bg(theme.code_surface())
                                .font_family(mono_font)
                                .text_size(theme.text_xs)
                                .text_color(theme.foreground)
                                .child(preview_command),
                        )
                        .when_some(variable_body, |panel, variables| panel.child(variables))
                        .when(terminal_fill_multiline, |panel| {
                            panel.child(
                                div()
                                    .w_full()
                                    .text_size(theme.text_xs)
                                    .text_color(theme.warning)
                                    .child(crate::locale::text(
                                        "Multiline snippets cannot be filled into the input line; review the full command before running.",
                                    )),
                            )
                        })
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .gap(theme.metrics.gap / 2.)
                                .pt(theme.metrics.gap / 2.)
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(theme.metrics.gap / 2.)
                                        .child(
                                            crate::ui_button::icon_button(
                                                format!(
                                                    "snippet-preview-copy-{}-{}",
                                                    preview_origin(key),
                                                    key.snippet_id
                                                ),
                                                IconName::Copy,
                                                copy_label.clone(),
                                            )
                                            .compact()
                                            .tooltip(copy_label)
                                            .disabled(!copy_allowed)
                                            .on_click(cx.listener({
                                                let key = key.clone();
                                                move |view, _: &ClickEvent, _, cx| {
                                                    if has_variables {
                                                        view.copy_snippet_preview(key.clone(), cx);
                                                    } else {
                                                        view.copy_snippet_inline_preview(
                                                            key.clone(),
                                                            cx,
                                                        );
                                                    }
                                                }
                                            })),
                                        )
                                        .when(
                                            key.origin
                                                == dustterm_domain::commands::SnippetCatalogOrigin::Builtin,
                                            |actions| {
                                                let save_label = if builtin_reconciling {
                                                    crate::locale::text(
                                                        "Check save result",
                                                    )
                                                } else {
                                                    crate::locale::text(
                                                        "Save to my snippets",
                                                    )
                                                };
                                                if builtin_reconciling {
                                                    actions.child(
                                                        Button::new(format!(
                                                            "snippet-preview-save-to-mine-{}",
                                                            key.snippet_id
                                                        ))
                                                        .compact()
                                                        .secondary()
                                                        .icon(IconName::RefreshCw)
                                                        .label(save_label.clone())
                                                        .tooltip(save_label)
                                                        .loading(self.snippet_saving)
                                                        .disabled(!can_edit)
                                                        .on_click(cx.listener(
                                                            |view, _: &ClickEvent, window, cx| {
                                                                view.save_builtin_snippet_as_user(
                                                                    window, cx,
                                                                );
                                                            },
                                                        )),
                                                    )
                                                } else {
                                                    actions.child(
                                                        crate::ui_button::icon_button(
                                                            format!(
                                                                "snippet-preview-save-to-mine-{}",
                                                                key.snippet_id
                                                            ),
                                                            IconName::Plus,
                                                            save_label.clone(),
                                                        )
                                                        .compact()
                                                        .tooltip(save_label)
                                                        .loading(self.snippet_saving)
                                                        .disabled(!can_edit)
                                                        .on_click(cx.listener(
                                                            |view, _: &ClickEvent, window, cx| {
                                                                view.save_builtin_snippet_as_user(
                                                                    window, cx,
                                                                );
                                                            },
                                                        )),
                                                    )
                                                }
                                            },
                                        )
                                        .when(
                                            key.origin
                                                == dustterm_domain::commands::SnippetCatalogOrigin::User,
                                            |actions| {
                                                actions
                                                    .child(
                                                        Button::new(format!(
                                                            "snippet-preview-edit-{}-{}",
                                                            preview_origin(key),
                                                            key.snippet_id
                                                        ))
                                                        .compact()
                                                        .ghost()
                                                        .icon(IconName::Pencil)
                                                        .label(crate::locale::text("Edit"))
                                                        .disabled(!can_edit)
                                                        .on_click(cx.listener({
                                                            let key = key.clone();
                                                            move |view, _: &ClickEvent, window, cx| {
                                                                view.open_snippet_key(
                                                                    key.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                            }
                                                        })),
                                                    )
                                                    .child(
                                                        crate::ui_button::icon_button(
                                                            format!(
                                                                "snippet-preview-delete-{}-{}",
                                                                preview_origin(key),
                                                                key.snippet_id
                                                            ),
                                                            IconName::Trash,
                                                            crate::locale::text(
                                                                "Delete my snippet",
                                                            ),
                                                        )
                                                        .compact()
                                                        .text_color(theme.error)
                                                        .tooltip(crate::locale::text(
                                                            "Delete my snippet",
                                                        ))
                                                        .disabled(!can_edit)
                                                        .on_click(cx.listener({
                                                            let key = key.clone();
                                                            move |view, _: &ClickEvent, window, cx| {
                                                                view.open_snippet_key(
                                                                    key.clone(),
                                                                    window,
                                                                    cx,
                                                                );
                                                                if view.snippet_editor_open() {
                                                                    view.delete_snippet(window, cx);
                                                                }
                                                            }
                                                        })),
                                                    )
                                            },
                                        ),
                                )
                                .child(
                                    div()
                                        .ml_auto()
                                        .flex()
                                        .items_center()
                                        .gap(theme.metrics.gap / 2.)
                                        .when(!self.compact_layout, |actions| {
                                            actions.child(
                                                Button::new(format!(
                                                    "snippet-preview-fill-{}-{}",
                                                    preview_origin(key),
                                                    key.snippet_id
                                                ))
                                                .compact()
                                                .when(fill_primary, Button::primary)
                                                .when(!fill_primary, Button::secondary)
                                                .icon(IconName::ClipboardPaste)
                                                .label(crate::locale::text("Fill draft"))
                                                .tooltip(crate::locale::text(
                                                    "Put the rendered command in the workbench draft",
                                                ))
                                                .disabled(!can_fill)
                                                .on_click(
                                                    cx.listener(|view, _: &ClickEvent, window, cx| {
                                                        view.fill_snippet(window, cx);
                                                    }),
                                                ),
                                            )
                                        })
                                        .when(self.compact_layout, |actions| {
                                            actions.child(
                                                Button::new(format!(
                                                    "snippet-preview-terminal-fill-{}-{}",
                                                    preview_origin(key),
                                                    key.snippet_id
                                                ))
                                                .compact()
                                                .when(fill_primary, Button::primary)
                                                .when(!fill_primary, Button::secondary)
                                                .loading(fill_loading)
                                                .icon(IconName::ClipboardPaste)
                                                .label(crate::locale::text("Fill"))
                                                .tooltip(crate::locale::text(
                                                    "Fill the terminal input without submitting the command",
                                                ))
                                                .disabled(!can_fill_terminal)
                                                .on_click(cx.listener(
                                                    |view, _: &ClickEvent, window, cx| {
                                                        view.fill_snippet(window, cx);
                                                    },
                                                )),
                                            )
                                        })
                                        .child(
                                            Button::new(format!(
                                                "snippet-preview-send-{}-{}",
                                                preview_origin(key),
                                                key.snippet_id
                                            ))
                                            .compact()
                                            .when(run_primary, Button::primary)
                                            .when(!run_primary, Button::secondary)
                                            .loading(run_loading)
                                            .icon(IconName::Play)
                                            .label(if self.compact_layout {
                                                crate::locale::text("Run")
                                            } else {
                                                crate::locale::text("Send")
                                            })
                                            .tooltip(crate::locale::text(
                                                "Run the snippet in the current terminal",
                                            ))
                                            .disabled(!can_send)
                                            .on_click(cx.listener(
                                                |view, _: &ClickEvent, window, cx| {
                                                    if view.compact_layout {
                                                        view.request_snippet_run_terminal(window, cx);
                                                    } else {
                                                        view.send_snippet_terminal(window, cx);
                                                    }
                                                },
                                            )),
                                        ),
                                ),
                        )
                        .into_any_element(),
                )
            }
            SnippetInlinePreview::Loading(_)
            | SnippetInlinePreview::Ready(_)
            | SnippetInlinePreview::Failed { .. } => None,
        }
    }
}

fn preview_origin(key: &SnippetPreferenceKey) -> &'static str {
    match key.origin {
        dustterm_domain::commands::SnippetCatalogOrigin::Builtin => "builtin",
        dustterm_domain::commands::SnippetCatalogOrigin::User => "user",
    }
}

fn terminal_fill_command_is_valid(command: &str) -> bool {
    let command = command.trim();
    !command.is_empty() && !command.contains(['\r', '\n'])
}

fn terminal_fill_command_is_multiline(command: &str) -> bool {
    command.trim().contains(['\r', '\n'])
}

#[cfg(test)]
#[path = "../../../../tests/unit/commands_snippet_preview_gate.rs"]
mod terminal_fill_gate_tests;
