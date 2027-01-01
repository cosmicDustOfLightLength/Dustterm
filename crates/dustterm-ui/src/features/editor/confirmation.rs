//! Questions for closing changed files, overwriting conflicts and reloading.

use gpui_kit::{
    AnyElement, ClickEvent, Context, IntoElement,
    assets::IconName,
    component::button::{Button, ButtonVariants as _},
    div,
    prelude::*,
};

use crate::theme::ThemeTokens;

use super::workspace::{EditorConfirmation, FileEditorWorkspace, endpoint_title};

impl FileEditorWorkspace {
    pub(crate) fn render_root_confirmation(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirmation = self.confirmation().cloned()?;
        Some(
            self.render_confirmation(confirmation, theme, cx)
                .into_any_element(),
        )
    }

    pub(super) fn render_confirmation(
        &mut self,
        confirmation: EditorConfirmation,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        match confirmation {
            EditorConfirmation::Close(endpoint) => {
                let save_endpoint = endpoint.clone();
                let discard_endpoint = endpoint.clone();
                div()
                    .id("file-editor-confirm-close")
                    .w_full()
                    .p(theme.metrics.dialog_padding)
                    .min_w(gpui_kit::px(0.))
                    .flex()
                    .flex_col()
                    .gap(theme.metrics.section_gap)
                    .bg(theme.panel)
                    .child(
                        div()
                            .w_full()
                            .min_w(gpui_kit::px(0.))
                            .child(crate::locale::text(format!(
                                "“{}” has unsaved changes.",
                                endpoint_title(&endpoint)
                            ))),
                    )
                    .child(
                        crate::ui_surface::dialog_actions(theme)
                            .w_full()
                            .child(cancel_button(cx))
                            .child(
                                Button::new("file-editor-discard-close")
                                    .debug_selector(|| "file-editor-discard-close".to_owned())
                                    .compact()
                                    .flex_shrink_0()
                                    .danger()
                                    .icon(IconName::Undo2)
                                    .label(crate::locale::text("Discard changes"))
                                    .on_click(cx.listener(
                                        move |workspace, _: &ClickEvent, _, cx| {
                                            workspace.confirm_discard_and_close(
                                                discard_endpoint.clone(),
                                                false,
                                                cx,
                                            );
                                        },
                                    )),
                            )
                            .child(
                                Button::new("file-editor-save-close")
                                    .debug_selector(|| "file-editor-save-close".to_owned())
                                    .compact()
                                    .flex_shrink_0()
                                    .primary()
                                    .icon(IconName::Save)
                                    .label(crate::locale::text("Save and close"))
                                    .on_click(cx.listener(
                                        move |workspace, _: &ClickEvent, _, cx| {
                                            workspace.confirm_save_and_close(
                                                save_endpoint.clone(),
                                                false,
                                                cx,
                                            );
                                        },
                                    )),
                            ),
                    )
            }
            EditorConfirmation::Quit(endpoint) => {
                let save_endpoint = endpoint.clone();
                let discard_endpoint = endpoint.clone();
                div()
                    .id("file-editor-confirm-quit")
                    .w_full()
                    .p(theme.metrics.dialog_padding)
                    .min_w(gpui_kit::px(0.))
                    .flex()
                    .flex_col()
                    .gap(theme.metrics.section_gap)
                    .bg(theme.panel)
                    .child(
                        div()
                            .w_full()
                            .min_w(gpui_kit::px(0.))
                            .child(crate::locale::text(format!(
                                "“{}” has unsaved changes.",
                                endpoint_title(&endpoint)
                            ))),
                    )
                    .child(
                        crate::ui_surface::dialog_actions(theme)
                            .w_full()
                            .child(cancel_button(cx))
                            .child(
                                Button::new("file-editor-discard-continue-quit")
                                    .debug_selector(|| {
                                        "file-editor-discard-continue-quit".to_owned()
                                    })
                                    .compact()
                                    .flex_shrink_0()
                                    .danger()
                                    .icon(IconName::LogOut)
                                    .label(crate::locale::text("Discard and quit"))
                                    .on_click(cx.listener(
                                        move |workspace, _: &ClickEvent, _, cx| {
                                            workspace.confirm_discard_and_close(
                                                discard_endpoint.clone(),
                                                true,
                                                cx,
                                            );
                                        },
                                    )),
                            )
                            .child(
                                Button::new("file-editor-save-continue-quit")
                                    .debug_selector(|| "file-editor-save-continue-quit".to_owned())
                                    .compact()
                                    .flex_shrink_0()
                                    .primary()
                                    .icon(IconName::Save)
                                    .label(crate::locale::text("Save and quit"))
                                    .on_click(cx.listener(
                                        move |workspace, _: &ClickEvent, _, cx| {
                                            workspace.confirm_save_and_close(
                                                save_endpoint.clone(),
                                                true,
                                                cx,
                                            );
                                        },
                                    )),
                            ),
                    )
            }
            EditorConfirmation::Overwrite {
                endpoint,
                close_after_success,
                quit_after_success,
            } => div()
                .id("file-editor-confirm-overwrite")
                .w_full()
                .p(theme.metrics.dialog_padding)
                .min_w(gpui_kit::px(0.))
                .flex()
                .flex_col()
                .gap(theme.metrics.section_gap)
                .bg(theme.panel)
                .child(
                    div()
                        .w_full()
                        .min_w(gpui_kit::px(0.))
                        .child(crate::locale::text(format!(
                            "Overwriting “{}” replaces its current contents.",
                            endpoint_title(&endpoint)
                        ))),
                )
                .child(
                    crate::ui_surface::dialog_actions(theme)
                        .w_full()
                        .child(cancel_button(cx))
                        .child(
                            Button::new("file-editor-overwrite-confirm")
                                .debug_selector(|| "file-editor-overwrite-confirm".to_owned())
                                .compact()
                                .flex_shrink_0()
                                .danger()
                                .icon(IconName::Save)
                                .label(crate::locale::text("Overwrite file"))
                                .on_click(cx.listener(move |workspace, _: &ClickEvent, _, cx| {
                                    workspace.confirm_overwrite(
                                        endpoint.clone(),
                                        close_after_success,
                                        quit_after_success,
                                        cx,
                                    );
                                })),
                        ),
                ),
            EditorConfirmation::Reload {
                endpoint,
                continue_quit,
                close_after_readback,
            } => {
                let title = endpoint_title(&endpoint);
                let description = if continue_quit {
                    crate::locale::text(format!(
                        "The save result for “{title}” is unknown. Read it back before quitting; the save will not be retried."
                    ))
                } else if close_after_readback {
                    crate::locale::text(format!(
                        "Read “{title}” back first. This tab closes only after a successful read; a failed read keeps the current contents."
                    ))
                } else {
                    crate::locale::text(format!(
                        "Reloading “{title}” discards local unsaved changes and reads the latest version."
                    ))
                };
                let label = if continue_quit {
                    crate::locale::text("Read back and quit")
                } else if close_after_readback {
                    crate::locale::text("Read back and close file")
                } else {
                    crate::locale::text("Discard local changes and reload")
                };
                div()
                    .id("file-editor-confirm-reload")
                    .w_full()
                    .p(theme.metrics.dialog_padding)
                    .min_w(gpui_kit::px(0.))
                    .flex()
                    .flex_col()
                    .gap(theme.metrics.section_gap)
                    .bg(theme.panel)
                    .child(div().w_full().min_w(gpui_kit::px(0.)).child(description))
                    .child(
                        crate::ui_surface::dialog_actions(theme)
                            .w_full()
                            .child(cancel_button(cx))
                            .child(
                                Button::new("file-editor-reload-confirm")
                                    .debug_selector(|| "rr-file-editor-reload-confirm".to_owned())
                                    .compact()
                                    .flex_shrink_0()
                                    .when(continue_quit || close_after_readback, Button::primary)
                                    .when(!continue_quit && !close_after_readback, Button::danger)
                                    .icon(IconName::RefreshCw)
                                    .label(label)
                                    .on_click(cx.listener(
                                        move |workspace, _: &ClickEvent, _, cx| {
                                            workspace.confirm_reload(
                                                endpoint.clone(),
                                                continue_quit,
                                                close_after_readback,
                                                cx,
                                            );
                                        },
                                    )),
                            ),
                    )
            }
        }
    }
}

fn cancel_button(cx: &mut Context<FileEditorWorkspace>) -> Button {
    Button::new("file-editor-confirm-cancel")
        .debug_selector(|| "file-editor-confirm-cancel".to_owned())
        .compact()
        .flex_shrink_0()
        .icon(IconName::X)
        .label(crate::locale::text("Cancel"))
        .on_click(cx.listener(|workspace, _: &ClickEvent, _, cx| {
            workspace.cancel_confirmation(cx);
        }))
}
