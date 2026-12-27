//! Data folder and vault key page: everything stays on this computer, copies are up to the user.

use gpui_kit::{
    ClickEvent, Context, Hsla, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathBuilder, SharedString, WeakEntity,
    assets::IconName,
    canvas,
    component::{Disableable, Icon, button::Button, input::Textarea},
    div, point,
    prelude::*,
    px, rems,
};

use dustterm_application::configuration_directory::ConfigurationDirectoryKind;

use crate::theme::ThemeTokens;

use super::{
    layout::{
        settings_block, settings_group, settings_inline_notice, settings_page_header,
        settings_scroll_page,
    },
    panel::{PreferencesPanel, RecoveryDirectoryStatus},
};

impl PreferencesPanel {
    pub(super) fn render_data_and_key(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        settings_scroll_page("preferences-data-and-key", &self.content_scroll, theme)
            .child(settings_block().child(settings_page_header(
                crate::locale::text("Data & key"),
                Some(crate::locale::text(
                    "Settings, hosts and passwords are kept only on this computer. To make a backup, close Dustterm and copy the whole data folder.",
                )),
                None,
                theme,
            )))
            .child(settings_block().child(self.render_data_folder_and_key(theme, cx)))
            .child(settings_block().child(self.render_vault_protection(theme, cx)))
            .child(settings_block().child(self.render_save_notice(theme)))
    }

    /// Folder button and the editor of the local `vault-key.toml`.
    fn render_data_folder_and_key(
        &self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let key_is_plain = self.vault_protection.key_is_plain();
        let key_visible = self.connectivity.key_visible && key_is_plain;
        let key_service_missing = self.vault_keys.is_none();
        let directory_pending = matches!(
            self.recovery_directory_status.as_ref(),
            Some(RecoveryDirectoryStatus::Requesting)
        );
        let directory_error = match self.recovery_directory_status.as_ref() {
            Some(RecoveryDirectoryStatus::Failed(message)) => Some(message.clone()),
            _ => None,
        };
        let key_editor_disabled = key_service_missing || self.connectivity.key_loading;
        let key_editor_height = self.connectivity.key_document_height;
        let panel_entity = cx.entity().downgrade();

        let key_resize_handle = div()
            .id("data-folder-key-resize-handle")
            .absolute()
            .right(px(2.))
            .bottom(px(2.))
            .w(px(14.))
            .h(px(14.))
            .flex()
            .items_center()
            .justify_center()
            .when(!key_editor_disabled, |handle| {
                handle
                    .child(key_resize_input_events(panel_entity, theme.border))
                    .cursor_row_resize()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|panel, event: &MouseDownEvent, _, cx| {
                            panel
                                .connectivity
                                .begin_key_document_resize(event.position.y.as_f32());
                            cx.notify();
                        }),
                    )
            });

        settings_group(theme)
            .child(
                div()
                    .w_full()
                    .px(theme.metrics.panel_padding)
                    .py(theme.metrics.gap * 1.15)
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
                            .child(
                                Icon::new(IconName::FileKey)
                                    .size(theme.metrics.icon_size)
                                    .text_color(theme.muted)
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .text_size(theme.text_sm)
                                    .font_weight(theme.settings_medium_font_weight())
                                    .text_color(theme.foreground)
                                    .child(crate::locale::text(
                                        "Data folder & key",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                Button::new("data-folder-open-directory")
                                    .compact()
                                    .outline()
                                    .icon(Icon::new(IconName::FolderOpen).size(px(14.)))
                                    .label(crate::locale::text(
                                        "Open config folder",
                                    ))
                                    .disabled(
                                        self.configuration_directory.is_none() || directory_pending,
                                    )
                                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                        panel.open_recovery_configuration_directory(
                                            ConfigurationDirectoryKind::Root,
                                            cx,
                                        );
                                    })),
                            )
                            .child(
                                Button::new("data-folder-open-logs")
                                    .compact()
                                    .outline()
                                    .icon(Icon::new(IconName::FileText).size(px(14.)))
                                    .label(crate::locale::text("Open logs"))
                                    .disabled(
                                        self.configuration_directory.is_none() || directory_pending,
                                    )
                                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                        panel.open_recovery_configuration_directory(
                                            ConfigurationDirectoryKind::Logs,
                                            cx,
                                        );
                                    })),
                            )
                            .children(key_is_plain.then(|| {
                                Button::new("data-folder-toggle-key")
                                    .compact()
                                    .outline()
                                    .icon(
                                        Icon::new(if key_visible {
                                            IconName::EyeOff
                                        } else {
                                            IconName::Eye
                                        })
                                        .size(px(14.)),
                                    )
                                    .label(if key_visible {
                                        crate::locale::text("Hide key")
                                    } else {
                                        crate::locale::text("Show key")
                                    })
                                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                        panel.connectivity.key_visible =
                                            !panel.connectivity.key_visible;
                                        cx.notify();
                                    }))
                            })),
                    ),
            )
            .when_some(directory_error, |card, err| {
                card.child(
                    div()
                        .w_full()
                        .px(theme.metrics.panel_padding)
                        .pb(theme.metrics.panel_padding)
                        .child(key_note(err, theme.error, theme)),
                )
            })
            .when(key_visible, |card| {
                card.child(
                    div()
                        .w_full()
                        .border_t_1()
                        .border_color(theme.border)
                        .p(theme.metrics.panel_padding)
                        .flex()
                        .flex_col()
                        .gap(theme.metrics.gap * 1.25)
                        .child(
                            div()
                                .w_full()
                                .relative()
                                .child(
                                    Textarea::new(&self.connectivity.key_document)
                                        .bg(theme.code_surface())
                                        .border_color(theme.border)
                                        .rounded(theme.control_radius)
                                        .font_family("monospace")
                                        .text_size(theme.text_xs)
                                        .line_height(px(20.))
                                        .min_h(px(200.))
                                        .h(px(key_editor_height))
                                        .w_full()
                                        .disabled(key_editor_disabled)
                                        .aria_label(crate::locale::text(
                                            "Key file content",
                                        )),
                                )
                                .child(key_resize_handle),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(theme.metrics.gap)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(rems(12.))
                                        .text_size(theme.text_xs)
                                        .text_color(theme.muted)
                                        .child(crate::locale::text(
                                            "Emergency recovery only: validates TOML and vault decryption before writing.",
                                        )),
                                )
                                .child(
                                    Button::new("data-folder-key-save")
                                        .compact()
                                        .outline()
                                        .icon(Icon::new(IconName::Save).size(px(14.)))
                                        .label(if self.connectivity.key_saving {
                                            crate::locale::text("Saving…")
                                        } else {
                                            crate::locale::text("Save key file")
                                        })
                                        .disabled(
                                            key_service_missing
                                                || self.connectivity.key_loading
                                                || self.connectivity.key_saving,
                                        )
                                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                            panel
                                                .connectivity
                                                .save_key(panel.vault_keys.clone(), cx);
                                        })),
                                ),
                        )
                        .when_some(self.connectivity.key_error.clone(), |inner, err| {
                            inner.child(key_note(err, theme.error, theme))
                        })
                        .when_some(self.connectivity.key_status.clone(), |inner, msg| {
                            inner.child(key_note(msg, theme.success, theme))
                        })
                )
            })
    }
}

fn key_note(text: impl Into<SharedString>, color: Hsla, theme: ThemeTokens) -> impl IntoElement {
    let icon = if color == theme.error {
        IconName::CircleAlert
    } else {
        IconName::Check
    };
    settings_inline_notice(icon, text, color, theme)
}

fn key_resize_input_events(
    panel: WeakEntity<PreferencesPanel>,
    grip_color: Hsla,
) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            for offset in [2.0_f32, 5.0, 8.0] {
                let mut grip = PathBuilder::stroke(px(1.));
                grip.move_to(point(bounds.left() + px(offset), bounds.bottom() - px(1.)));
                grip.line_to(point(bounds.right() - px(1.), bounds.bottom() - px(offset)));
                if let Ok(path) = grip.build() {
                    window.paint_path(path, grip_color);
                }
            }

            let move_panel = panel.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, app| {
                if !phase.bubble() {
                    return;
                }
                let _ = move_panel.update(app, |panel, cx| {
                    let changed = if event.dragging() {
                        panel
                            .connectivity
                            .resize_key_document(event.position.y.as_f32())
                    } else {
                        panel.connectivity.finish_key_document_resize()
                    };
                    if changed {
                        cx.notify();
                    }
                });
            });

            let up_panel = panel.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, app| {
                if !phase.bubble() || event.button != MouseButton::Left {
                    return;
                }
                let _ = up_panel.update(app, |panel, cx| {
                    if panel.connectivity.finish_key_document_resize() {
                        cx.notify();
                    }
                });
            });
        },
    )
    .absolute()
    .inset_0()
}
