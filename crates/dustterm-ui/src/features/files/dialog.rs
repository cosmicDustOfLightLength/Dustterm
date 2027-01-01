//! Dialogs for names, permissions and deletion in the file panel.

use gpui_kit::{
    AnyElement, ClickEvent, Context, FocusHandle, IntoElement, StatefulInteractiveElement as _,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        diff::{Diff, DiffHunkSeparator},
        input::Input,
    },
    div,
    prelude::*,
    px, relative,
};
use dustterm_domain::files::{ConflictPolicy, FileEndpoint, FileEntry, FileEntryKind};

use crate::{locale, theme::ThemeTokens};

use super::{
    FileTargetNameState, FilesPane, NameAction, TransferConflictKind,
    conflict_diff::{ConflictDiff, ConflictDiffContent},
};

struct TransferConflictPreview {
    source: (String, String),
    destination: (String, String),
    kind: TransferConflictKind,
}

impl FilesPane {
    /// Comparing files needs all the room there is; the other questions are short.
    pub(crate) fn global_dialog_max_height(&self) -> f32 {
        let comparing = self
            .pending_transfer_conflict
            .as_ref()
            .is_some_and(|pending| pending.diff.is_some());
        if comparing { 1000.0 } else { 704.0 }
    }

    pub(crate) fn global_dialog_max_width(&self) -> f32 {
        if let Some(pending) = self.pending_transfer_conflict.as_ref() {
            if pending.diff.is_some() { 1200.0 } else { 672.0 }
        } else {
            576.0
        }
    }

    pub(crate) fn pending_global_dialog(&self) -> bool {
        self.pending_transfer_conflict_count().is_some()
            || self.delete_confirmation.is_some()
            || self.permission_dialog_target.is_some()
            || self.name_action.is_some()
    }

    pub(crate) fn global_dialog_focus_handle(&mut self, cx: &mut Context<Self>) -> FocusHandle {
        self.global_dialog_close_focus
            .get_or_insert_with(|| cx.focus_handle())
            .clone()
    }

    pub(crate) fn render_global_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.pending_global_dialog() {
            return None;
        }
        let close_focus = self.global_dialog_focus_handle(cx);
        let theme = ThemeTokens::current(window, cx).for_tool_panel();
        if let Some(pending) = self.pending_transfer_conflict.as_ref() {
            if let Some(diff) = pending.diff.as_ref() {
                // Lines of a file wrap and scroll, so the window keeps one size for every file.
                let height = (window.viewport_size().height - px(50.))
                    .clamp(px(0.), px(self.global_dialog_max_height() - 2.));
                return Some(render_conflict_diff(
                    diff,
                    &pending.comparable(),
                    theme,
                    &close_focus,
                    height,
                    cx,
                ));
            }
            let can_compare = !pending.comparable().is_empty();
            let conflict_count = pending.conflicts.len();
            let previews = pending
                .conflict_items()
                .take(3)
                .map(|(request, kind)| TransferConflictPreview {
                    source: conflict_endpoint_preview(&request.source, &self.target_names),
                    destination: conflict_endpoint_preview(
                        &request.destination,
                        &self.target_names,
                    ),
                    kind,
                })
                .collect();
            return Some(render_transfer_conflict_dialog(
                conflict_count,
                previews,
                can_compare,
                theme,
                &close_focus,
                cx,
            ));
        }
        if let Some(entries) = self.delete_confirmation.clone() {
            return Some(render_delete_dialog(entries, theme, &close_focus, cx));
        }
        if let Some(action) = self.name_action {
            return Some(render_name_dialog(self, action, theme, &close_focus, cx));
        }
        self.permission_dialog_target
            .clone()
            .map(|(side, endpoint)| {
                render_permission_dialog(self, side, &endpoint, theme, &close_focus, cx)
            })
    }

    pub(crate) fn cancel_global_dialog(&mut self, cx: &mut Context<Self>) {
        if self.close_conflict_diff(cx) {
            return;
        }
        if self.pending_transfer_conflict_count().is_some() {
            self.cancel_transfer_conflict(cx);
            return;
        }
        if self.name_action_busy || self.permissions.busy {
            return;
        }
        if self.delete_confirmation.is_some() {
            self.cancel_delete_confirmation(cx);
            return;
        }
        if self.name_action.take().is_some() {
            self.name_action_side = None;
            self.name_action_target = None;
            self.status = None;
            cx.notify();
            return;
        }
        if self.permission_dialog_target.take().is_some() {
            self.status = None;
            cx.notify();
        }
    }

    pub(crate) fn confirm_global_dialog(&mut self, cx: &mut Context<Self>) {
        if self.name_action_busy || self.permissions.busy {
            return;
        }
        if self.delete_confirmation.is_some() {
            self.confirm_delete_confirmation(cx);
        } else if self.name_action.is_some() {
            self.commit_name_action(cx);
        } else if let Some((side, endpoint)) = self.permission_dialog_target.clone() {
            let selected = self
                .panels
                .get(side)
                .and_then(|panel| panel.selected.as_ref());
            if selected.is_some_and(|entry| entry.endpoint == endpoint) {
                self.active_side = side;
                self.apply_permissions(cx);
            } else {
                self.permission_dialog_target = None;
                self.status = Some(
                    locale::text("The selected item changed. Reopen its permissions to continue.")
                        .to_string(),
                );
                cx.notify();
            }
        }
    }

    pub(super) fn prepare_permissions(
        &mut self,
        side: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.name_action_busy || self.permissions.busy {
            return;
        }
        let Some(entry) = self
            .panels
            .get(side)
            .and_then(|panel| panel.selected.clone())
        else {
            self.status = Some(locale::text("Select a file or folder first.").to_string());
            cx.notify();
            return;
        };
        if !self.permissions.can_show_editor(Some(&entry)) {
            self.status = Some(self.permissions.explanation(Some(&entry)));
            cx.notify();
            return;
        }
        self.permissions.ensure_input(window, cx);
        self.permissions.sync_selection(Some(&entry), window, cx);
        self.active_side = side;
        self.name_action = None;
        self.name_action_side = None;
        self.name_action_target = None;
        self.name_action_busy = false;
        self.delete_confirmation = None;
        self.permission_dialog_target = Some((side, entry.endpoint));
        self.status = None;
        cx.notify();
    }
}

fn render_transfer_conflict_dialog(
    conflict_count: usize,
    previews: Vec<TransferConflictPreview>,
    can_compare: bool,
    theme: ThemeTokens,
    close_focus: &FocusHandle,
    cx: &mut Context<FilesPane>,
) -> AnyElement {
    let options = [
        (
            "files-transfer-conflict-overwrite",
            ConflictPolicy::Overwrite,
            locale::text("Overwrite target"),
            locale::text("Replace the destination item."),
        ),
        (
            "files-transfer-conflict-rename",
            ConflictPolicy::Rename,
            locale::text("Rename automatically"),
            locale::text("Generate a new name."),
        ),
        (
            "files-transfer-conflict-skip",
            ConflictPolicy::Skip,
            locale::text("Skip conflicts"),
            locale::text("Skip conflicting items."),
        ),
    ];
    dialog_surface(theme)
        .id("files-transfer-conflict-dialog")
        .child(dialog_header(
            locale::text("Resolve transfer conflicts"),
            locale::text("Choose how to handle the conflicts."),
            dialog_close_button(false, close_focus, theme, cx),
            theme,
        ))
        .child(
            dialog_body(theme)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .text_size(theme.text_sm)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(theme.warning)
                                .child(gpui_kit::assets::IconName::CircleAlert)
                                .child(locale::text(format!(
                                    "Detected {conflict_count} target conflicts"
                                ))),
                        )
                        .child(
                            div()
                                .pl_6()
                                .text_size(theme.text_xs)
                                .text_color(theme.muted)
                                .child(locale::text(
                                    "The selected policy applies to every conflict in this batch.",
                                )),
                        ),
                )
                .child(render_transfer_conflict_previews(
                    conflict_count,
                    previews,
                    theme,
                ))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .children(options.into_iter().map(|(id, policy, label, description)| {
                            Button::new(id)
                                .small()
                                .outline()
                                .when(policy == ConflictPolicy::Overwrite, Button::danger)
                                .rounded(theme.radius_sm)
                                .w_full()
                                .h(theme.metrics.control_height * 1.5)
                                .justify_start()
                                .child(conflict_option_text(
                                    label,
                                    description,
                                    if policy == ConflictPolicy::Overwrite {
                                        theme.error
                                    } else {
                                        theme.foreground
                                    },
                                    theme,
                                ))
                                .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                                    pane.resolve_transfer_conflict(policy, cx);
                                }))
                        }))
                        .when(can_compare, |options| {
                            options.child(
                                Button::new("files-transfer-conflict-compare")
                                    .small()
                                    .outline()
                                    .rounded(theme.radius_sm)
                                    .w_full()
                                    .h(theme.metrics.control_height * 1.5)
                                    .justify_start()
                                    .child(conflict_option_text(
                                        locale::text("Show differences"),
                                        locale::text(
                                            "Compare the files first. Nothing is transferred yet.",
                                        ),
                                        theme.foreground,
                                        theme,
                                    ))
                                    .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                                        pane.show_conflict_diff(0, cx);
                                    })),
                            )
                        }),
                ),
        )
        .child(
            crate::ui_surface::dialog_actions(theme)
                .w_full()
                .border_t_1()
                .border_color(theme.border)
                .px(theme.metrics.dialog_padding)
                .py(theme.metrics.section_gap)
                .child(
                    dialog_button_label(
                        Button::new("files-transfer-conflict-cancel")
                            .compact()
                            .ghost()
                            .icon(gpui_kit::assets::IconName::X),
                        locale::text("Cancel"),
                    )
                    .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                        pane.cancel_transfer_conflict(cx);
                    })),
                ),
        )
        .into_any_element()
}

fn conflict_option_text(
    label: gpui_kit::SharedString,
    description: gpui_kit::SharedString,
    color: gpui_kit::Hsla,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .items_start()
        .gap_1()
        .child(
            div()
                .text_size(theme.text_sm)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(color)
                .child(label),
        )
        .child(
            div()
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child(description),
        )
}

fn render_conflict_diff(
    diff: &ConflictDiff,
    files: &[(FileEndpoint, FileEndpoint)],
    theme: ThemeTokens,
    close_focus: &FocusHandle,
    height: gpui_kit::Pixels,
    cx: &mut Context<FilesPane>,
) -> AnyElement {
    let position = diff.position;
    let name = files
        .get(position)
        .and_then(|(target, _)| super::endpoint_name(target))
        .unwrap_or_default();
    let message = |text: String| {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .px(theme.metrics.dialog_padding)
            .text_size(theme.text_sm)
            .text_color(theme.muted)
            .child(text)
            .into_any_element()
    };
    let mut notes = Vec::new();
    let content = match &diff.content {
        ConflictDiffContent::Loading => message(locale::text("Reading both files…").to_string()),
        ConflictDiffContent::Message(text) => message(text.clone()),
        ConflictDiffContent::Changes {
            state,
            added,
            removed,
            line_endings_differ,
        } => {
            notes.push(locale::text(format!(
                "Added lines: {added} · removed lines: {removed}"
            )));
            if *line_endings_differ {
                notes.push(locale::text(
                    "The line endings differ too (Windows CRLF and Linux LF).",
                ));
            }
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .flex()
                        .bg(theme.secondary)
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .children(
                            [
                                locale::text("Now in the target"),
                                locale::text("After overwriting"),
                            ]
                            .map(|label| div().w(relative(0.5)).px_3().py_1().child(label)),
                        ),
                )
                .child(
                    div().w_full().flex_1().min_h(px(0.)).child(
                        Diff::new(state)
                            .header_visible(false)
                            .hunk_separator(DiffHunkSeparator::Simple)
                            .soft_wrap(true)
                            .size_full(),
                    ),
                )
                .into_any_element()
        }
    };
    let step = |id: &'static str, label, icon, target: Option<usize>| {
        dialog_button_label(
            Button::new(id)
                .compact()
                .ghost()
                .icon(icon)
                .disabled(target.is_none()),
            label,
        )
        .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
            if let Some(target) = target {
                pane.show_conflict_diff(target, cx);
            }
        }))
    };
    let steps = (files.len() > 1).then(|| {
        [
            step(
                "files-transfer-diff-previous",
                locale::text("Previous file"),
                gpui_kit::assets::IconName::ChevronLeft,
                position.checked_sub(1),
            ),
            step(
                "files-transfer-diff-next",
                locale::text("Next file"),
                gpui_kit::assets::IconName::ChevronRight,
                Some(position + 1).filter(|next| *next < files.len()),
            ),
        ]
    });
    let title = if files.len() > 1 {
        format!("{name} ({}/{})", position + 1, files.len())
    } else {
        name
    };
    dialog_surface(theme)
        .id("files-transfer-diff-dialog")
        .h(height)
        .child(dialog_header(
            locale::text("Differences"),
            title,
            dialog_close_button(false, close_focus, theme, cx),
            theme,
        ))
        .child(
            dialog_body(theme)
                .flex_1()
                .child(
                    div()
                        .w_full()
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_hidden()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .child(content),
                )
                .children(notes.into_iter().map(|note| {
                    div()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(note)
                })),
        )
        .child(
            crate::ui_surface::dialog_actions(theme)
                .w_full()
                .border_t_1()
                .border_color(theme.border)
                .px(theme.metrics.dialog_padding)
                .py(theme.metrics.section_gap)
                .children(steps.into_iter().flatten())
                .child(
                    dialog_button_label(
                        Button::new("files-transfer-diff-back")
                            .compact()
                            .outline()
                            .icon(gpui_kit::assets::IconName::ArrowLeft),
                        locale::text("Back to the choice"),
                    )
                    .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                        pane.close_conflict_diff(cx);
                    })),
                ),
        )
        .into_any_element()
}

fn conflict_endpoint_preview(
    endpoint: &FileEndpoint,
    target_names: &FileTargetNameState,
) -> (String, String) {
    (
        format!(
            "{} · {}",
            super::endpoint_name(endpoint).unwrap_or_else(|| endpoint_path_label(endpoint)),
            target_names.display(endpoint).compact
        ),
        target_names.endpoint_detail(endpoint),
    )
}

fn render_transfer_conflict_previews(
    conflict_count: usize,
    previews: Vec<TransferConflictPreview>,
    theme: ThemeTokens,
) -> impl IntoElement {
    let hidden_count = conflict_count.saturating_sub(previews.len());
    div()
        .id("files-transfer-conflict-previews")
        .w_full()
        .max_h(theme.metrics.control_height * 2.)
        .min_h(px(0.))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_1()
        .children(previews.into_iter().enumerate().map(|(index, preview)| {
            let paths = [
                ("source", locale::text("From"), preview.source),
                ("destination", locale::text("To"), preview.destination),
            ];
            div()
                .w_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(theme.secondary)
                .text_size(theme.text_xs)
                .line_height(relative(1.5))
                .children(paths.into_iter().map(|(part, label, (value, full))| {
                    div()
                        .w_full()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(div().flex_shrink_0().text_color(theme.muted).child(label))
                        .child(
                            div()
                                .id(format!("files-transfer-conflict-{index}-{part}"))
                                .min_w_0()
                                .flex_1()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .tooltip(move |window, cx| {
                                    let width = px((window.viewport_size().width.as_f32() - 64.)
                                        .clamp(160., 520.));
                                    let detail = full.clone();
                                    gpui_kit::component::tooltip::Tooltip::element(move |_, _| {
                                        div().w(width).whitespace_normal().child(detail.clone())
                                    })
                                    .max_w(width + px(16.))
                                    .build(window, cx)
                                })
                                .child(value),
                        )
                }))
                .when(preview.kind == TransferConflictKind::Repeated, |item| {
                    item.child(
                        div()
                            .text_color(theme.warning)
                            .child(locale::text("Duplicate destination in this batch")),
                    )
                })
        }))
        .when(hidden_count > 0, |list| {
            list.child(
                div()
                    .px_3()
                    .py_1()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(locale::text(format!(
                        "{hidden_count} more conflicts are not shown."
                    ))),
            )
        })
}

fn render_name_dialog(
    pane: &mut FilesPane,
    action: NameAction,
    theme: ThemeTokens,
    close_focus: &FocusHandle,
    cx: &mut Context<FilesPane>,
) -> AnyElement {
    let target = pane.name_action_target.as_ref();
    let busy = pane.name_action_busy;
    let (title, detail, field_label, confirm_label) = match action {
        NameAction::CreateDirectory => (
            locale::text("New folder"),
            target.map(endpoint_path_label).unwrap_or_default(),
            locale::text("Folder name"),
            locale::text("Create"),
        ),
        NameAction::Rename => (
            locale::text("Rename"),
            target.map(endpoint_path_label).unwrap_or_default(),
            locale::text("New name"),
            locale::text("Rename"),
        ),
    };
    let input = pane
        .name_input
        .as_ref()
        .map(|input| dialog_text_input(input, theme, cx.theme().font_family.clone()));
    let has_input = input.is_some();
    let error = (!busy).then(|| pane.status.clone()).flatten();
    dialog_surface(theme)
        .id("files-global-name-dialog")
        .child(dialog_header(
            title,
            detail,
            dialog_close_button(busy, close_focus, theme, cx),
            theme,
        ))
        .child(
            dialog_body(theme)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(dialog_field_label(field_label, theme))
                        .when_some(input, |field, input| field.child(input)),
                )
                .children(error.map(|error| dialog_error(error, theme))),
        )
        .child(dialog_footer(
            dialog_button_label(
                Button::new("files-global-dialog-cancel")
                    .compact()
                    .ghost()
                    .icon(gpui_kit::assets::IconName::X),
                locale::text("Cancel"),
            )
            .disabled(busy)
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                pane.cancel_global_dialog(cx);
            })),
            dialog_button_label(
                Button::new("files-global-dialog-confirm")
                    .compact()
                    .primary()
                    .icon(gpui_kit::assets::IconName::Check),
                if busy {
                    locale::text("Working…")
                } else {
                    confirm_label
                },
            )
            .disabled(busy || !has_input)
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                pane.confirm_global_dialog(cx);
            })),
            theme,
        ))
        .into_any_element()
}

fn render_permission_dialog(
    pane: &mut FilesPane,
    side: usize,
    endpoint: &FileEndpoint,
    theme: ThemeTokens,
    close_focus: &FocusHandle,
    cx: &mut Context<FilesPane>,
) -> AnyElement {
    let selected = pane
        .panels
        .get(side)
        .and_then(|panel| panel.selected.as_ref());
    let mode = selected
        .filter(|entry| entry.endpoint == *endpoint)
        .and_then(|entry| entry.permissions)
        .map(super::permissions::format_octal_mode)
        .unwrap_or_default();
    let busy = pane.permissions.busy;
    let mono_font_family = cx.theme().mono_font_family.clone();
    let input = pane
        .permissions
        .input
        .as_ref()
        .map(|input| dialog_text_input(input, theme, cx.theme().font_family.clone()));
    let has_input = input.is_some();
    let error = (!busy).then(|| pane.status.clone()).flatten();
    dialog_surface(theme)
        .id("files-global-permissions-dialog")
        .child(dialog_header(
            locale::text("Change permissions"),
            endpoint_path_label(endpoint),
            dialog_close_button(busy, close_focus, theme, cx),
            theme,
        ))
        .child(
            dialog_body(theme)
                .child(dialog_readonly_field(
                    "files-global-dialog-mode",
                    locale::text("Current mode"),
                    if mode.is_empty() {
                        locale::text("Unavailable").to_string()
                    } else {
                        mode
                    },
                    theme,
                    mono_font_family,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(dialog_field_label(locale::text("Permission mode"), theme))
                        .when_some(input, |field, input| field.child(input)),
                )
                .children(error.map(|error| dialog_error(error, theme))),
        )
        .child(dialog_footer(
            dialog_button_label(
                Button::new("files-global-dialog-cancel")
                    .compact()
                    .ghost()
                    .icon(gpui_kit::assets::IconName::X),
                locale::text("Cancel"),
            )
            .disabled(busy)
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                pane.cancel_global_dialog(cx);
            })),
            dialog_button_label(
                Button::new("files-global-dialog-confirm")
                    .compact()
                    .primary()
                    .icon(gpui_kit::assets::IconName::Check),
                if busy {
                    locale::text("Working…")
                } else {
                    locale::text("Save permissions")
                },
            )
            .disabled(busy || !has_input)
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                pane.confirm_global_dialog(cx);
            })),
            theme,
        ))
        .into_any_element()
}

fn render_delete_dialog(
    entries: Vec<FileEntry>,
    theme: ThemeTokens,
    close_focus: &FocusHandle,
    cx: &mut Context<FilesPane>,
) -> AnyElement {
    let total = entries.len();
    let directory_count = entries
        .iter()
        .filter(|entry| entry.kind == FileEntryKind::Directory)
        .count();
    let summary = if total == 1 {
        let entry = &entries[0];
        let kind = if entry.kind == FileEntryKind::Directory {
            locale::text("folder")
        } else {
            locale::text("file")
        };
        format!(
            "{} {}: {}",
            locale::text("Delete"),
            kind,
            endpoint_path_label(&entry.endpoint)
        )
    } else {
        locale::text(format!(
            "Delete {total} items, including {directory_count} folders."
        ))
        .to_string()
    };
    let title = if let [entry] = entries.as_slice() {
        if entry.kind == FileEntryKind::Directory {
            locale::text("Delete folder?")
        } else {
            locale::text("Delete file?")
        }
    } else {
        locale::text(format!("Delete {total} items?"))
    };
    let description = delete_dialog_description(&entries);
    let labels = entries
        .iter()
        .take(8)
        .map(|entry| entry.name.clone())
        .collect::<Vec<_>>();
    let hidden_count = total.saturating_sub(labels.len());
    dialog_surface(theme)
        .id("files-global-delete-dialog")
        .child(dialog_header(
            title,
            description,
            dialog_close_button(false, close_focus, theme, cx),
            theme,
        ))
        .child(
            dialog_body(theme)
                .child(
                    div()
                        .text_size(theme.text_sm)
                        .text_color(theme.muted)
                        .child(summary),
                )
                .when(total > 1, |body| {
                    body.child(
                        div()
                            .id("files-global-delete-targets")
                            .max_h(px(160.))
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(labels.into_iter().map(|label| {
                                div()
                                    .w_full()
                                    .min_w(px(0.))
                                    .px_3()
                                    .py_2()
                                    .rounded_md()
                                    .bg(theme.secondary)
                                    .text_size(theme.text_xs)
                                    .child(label)
                            }))
                            .when(hidden_count > 0, |list| {
                                list.child(
                                    div()
                                        .px_3()
                                        .py_1()
                                        .text_size(theme.text_xs)
                                        .text_color(theme.muted)
                                        .child(locale::text(format!(
                                            "{} more items are not shown.",
                                            hidden_count
                                        ))),
                                )
                            }),
                    )
                })
                .when(directory_count > 0, |body| {
                    body.child(
                div()
                    .text_size(theme.text_xs)
                    .text_color(theme.error)
                    .child(locale::text(
                        "Folders are deleted recursively, including all files and subfolders.",
                    )),
                    )
                }),
        )
        .child(dialog_footer(
            dialog_button_label(
                Button::new("files-global-dialog-cancel")
                    .compact()
                    .ghost()
                    .icon(gpui_kit::assets::IconName::X),
                locale::text("Cancel"),
            )
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                pane.cancel_global_dialog(cx);
            })),
            dialog_button_label(
                Button::new("files-global-dialog-confirm")
                    .compact()
                    .danger()
                    .icon(gpui_kit::assets::IconName::Trash),
                if total > 1 {
                    locale::text(format!("Delete {total} items"))
                } else {
                    locale::text("Delete")
                },
            )
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
                pane.confirm_global_dialog(cx);
            })),
            theme,
        ))
        .into_any_element()
}

fn dialog_surface(theme: ThemeTokens) -> gpui_kit::Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .text_color(theme.foreground)
}

fn dialog_header(
    title: impl IntoElement,
    description: impl IntoElement,
    close: Button,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .items_start()
        .justify_between()
        .gap(theme.metrics.section_gap)
        .border_b_1()
        .border_color(theme.border)
        .px(theme.metrics.dialog_padding)
        .py(theme.metrics.section_gap)
        .child(
            div()
                .min_w(px(0.))
                .flex_1()
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_size(theme.text_heading)
                        .line_height(relative(1.25))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .mt_1()
                        .text_size(theme.text_xs)
                        .line_height(relative(1.5))
                        .text_color(theme.muted)
                        .child(description),
                ),
        )
        .child(close)
}

fn dialog_close_button(
    busy: bool,
    close_focus: &FocusHandle,
    theme: ThemeTokens,
    cx: &mut Context<FilesPane>,
) -> Button {
    let label = locale::text("Close dialog");
    Button::new("files-global-dialog-close")
        .track_focus(close_focus)
        .size(theme.metrics.control_height)
        .flex_shrink_0()
        .ghost()
        .icon(gpui_kit::assets::IconName::X)
        .accessibility_label(label.clone())
        .tooltip(label)
        .disabled(busy)
        .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| {
            pane.cancel_global_dialog(cx);
        }))
}

fn dialog_button_label(button: Button, label: impl Into<gpui_kit::SharedString>) -> Button {
    let label = label.into();
    button.accessibility_label(label.clone()).label(label)
}

fn dialog_body(theme: ThemeTokens) -> gpui_kit::Div {
    div()
        .w_full()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .gap(theme.metrics.panel_padding)
        .px(theme.metrics.dialog_padding)
        .py(theme.metrics.section_gap)
}

fn dialog_text_input(
    input: &gpui_kit::Entity<gpui_kit::component::input::InputState>,
    theme: ThemeTokens,
    system_font_family: gpui_kit::SharedString,
) -> impl IntoElement {
    let input = gpui_kit::Styled::h(Input::new(input).w_full(), theme.metrics.control_height);
    let input = gpui_kit::Styled::px(input, theme.metrics.panel_padding);
    let input = gpui_kit::Styled::text_size(input, theme.text_sm);
    let input = gpui_kit::Styled::line_height(input, relative(1.5));
    let input = gpui_kit::Styled::font_weight(input, gpui_kit::FontWeight::NORMAL);
    let input = gpui_kit::Styled::font_family(input, system_font_family);
    let input = gpui_kit::Styled::bg(input, theme.field_surface());
    let input = gpui_kit::Styled::border_color(input, theme.strong_border());
    gpui_kit::Styled::text_color(input, theme.foreground)
}

fn dialog_field_label(label: impl IntoElement, theme: ThemeTokens) -> impl IntoElement {
    div()
        .text_size(theme.text_xs)
        .line_height(relative(4. / 3.))
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .text_color(theme.muted)
        .child(label)
}

fn dialog_readonly_field(
    id: &'static str,
    label: impl IntoElement,
    value: String,
    theme: ThemeTokens,
    mono_font_family: gpui_kit::SharedString,
) -> impl IntoElement {
    let tooltip_value = value.clone();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(dialog_field_label(label, theme))
        .child(
            div()
                .id(id)
                .w_full()
                .min_w(px(0.))
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .text_size(theme.text_xs)
                .line_height(relative(4. / 3.))
                .font_family(mono_font_family)
                .overflow_hidden()
                .text_ellipsis()
                .tooltip(move |window, cx| {
                    gpui_kit::component::tooltip::Tooltip::new(tooltip_value.clone())
                        .build(window, cx)
                })
                .child(value),
        )
}

fn dialog_error(error: String, theme: ThemeTokens) -> impl IntoElement {
    div()
        .w_full()
        .rounded_md()
        .border_1()
        .border_color(theme.error.opacity(0.2))
        .bg(theme.error.opacity(0.1))
        .px_3()
        .py_2()
        .text_size(theme.text_sm)
        .text_color(theme.error)
        .child(crate::locale::text(error))
}

fn delete_dialog_description(entries: &[FileEntry]) -> String {
    let en_scope = entries
        .first()
        .map(|entry| match &entry.endpoint {
            FileEndpoint::Local { .. } => "the local file system",
            FileEndpoint::Remote { .. } => "the remote file system",
            FileEndpoint::Container { .. } => "the container file system",
        })
        .unwrap_or("the file system");
    if entries.len() > 1 {
        locale::text(format!(
            "This action directly modifies {en_scope}: {} items.",
            entries.len()
        ))
        .to_string()
    } else {
        locale::text(format!("This action directly modifies {en_scope}.")).to_string()
    }
}

fn dialog_footer(cancel: Button, confirm: Button, theme: ThemeTokens) -> impl IntoElement {
    crate::ui_surface::dialog_actions(theme)
        .w_full()
        .border_t_1()
        .border_color(theme.border)
        .px(theme.metrics.dialog_padding)
        .py(theme.metrics.section_gap)
        .child(cancel)
        .child(confirm)
}

fn endpoint_path_label(endpoint: &FileEndpoint) -> String {
    super::render::browser::endpoint_path(endpoint)
}
