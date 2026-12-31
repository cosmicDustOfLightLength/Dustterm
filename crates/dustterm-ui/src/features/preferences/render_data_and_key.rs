//! Key vault page: how the vault is protected, its key and the backup. Also the card with the
//! files of the program, shown on the About page.

use gpui_kit::{
    AnyElement, ClickEvent, Context, Hsla, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathBuilder, SharedString, WeakEntity,
    assets::IconName,
    canvas,
    component::{Disableable, Icon, button::Button, input::Textarea},
    div, point,
    prelude::*,
    px, rems,
};

use dustterm_application::configuration_directory::ConfigurationDirectoryKind;
use dustterm_application::preferences::settings::PROGRAM_LOG_DAYS;

use crate::theme::ThemeTokens;

use super::{
    layout::{
        settings_block, settings_group, settings_inline_notice, settings_page_header,
        settings_row, settings_scroll_page,
    },
    panel::{PreferencesPanel, RecoveryDirectoryStatus},
    render_terminal::{PolicySwitchSpec, SettingsDropdownSpec, policy_switch, settings_dropdown},
};

impl PreferencesPanel {
    pub(super) fn render_data_and_key(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        settings_scroll_page("preferences-data-and-key", &self.content_scroll, theme)
            .child(settings_block().child(settings_page_header(
                crate::locale::text("Key vault"),
                Some(crate::locale::text(
                    "Saved passwords and private keys, encrypted on this computer.",
                )),
                None,
                theme,
            )))
            .child(settings_block().child(self.render_vault_protection(theme, cx)))
            .children(
                self.vault_protection
                    .key_is_plain()
                    .then(|| settings_block().child(self.render_vault_key(theme, cx))),
            )
            .child(settings_block().child(settings_group(theme).child(settings_row(
                Some(IconName::Copy),
                crate::locale::text("Backup"),
                Some(
                    crate::locale::text(
                        "Close Dustterm and copy the whole data folder. The button that opens it is in About.",
                    )
                    .into(),
                ),
                div(),
                false,
                theme,
            ))))
            .child(settings_block().child(self.render_save_notice(theme)))
    }

    /// Where the settings and logs are.
    pub(super) fn render_program_files(
        &self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let disabled = self.configuration_directory.is_none()
            || matches!(
                self.recovery_directory_status.as_ref(),
                Some(RecoveryDirectoryStatus::Requesting)
            );
        let error = match self.recovery_directory_status.as_ref() {
            Some(RecoveryDirectoryStatus::Failed(message)) => Some(message.clone()),
            _ => None,
        };
        let button = |id: &'static str,
                      icon: IconName,
                      label: SharedString,
                      directory: ConfigurationDirectoryKind,
                      cx: &mut Context<Self>| {
            Button::new(id)
                .compact()
                .outline()
                .icon(Icon::new(icon).size(px(14.)))
                .label(label)
                .disabled(disabled)
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel.open_recovery_configuration_directory(directory, cx);
                }))
        };
        settings_group(theme)
            .child(settings_row(
                Some(IconName::Folder),
                crate::locale::text("Program files"),
                Some(
                    crate::locale::text(
                        "Settings, hosts, the key vault and logs are kept only on this computer.",
                    )
                    .into(),
                ),
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(button(
                        "data-folder-open-directory",
                        IconName::FolderOpen,
                        crate::locale::text("Open settings folder"),
                        ConfigurationDirectoryKind::Root,
                        cx,
                    ))
                    .child(button(
                        "data-folder-open-logs",
                        IconName::FileText,
                        crate::locale::text("Open logs"),
                        ConfigurationDirectoryKind::Logs,
                        cx,
                    )),
                false,
                theme,
            ))
            .children(self.render_program_log(theme, cx))
            .when_some(error, |card, error| {
                card.child(
                    div()
                        .w_full()
                        .px(theme.metrics.panel_padding)
                        .pb(theme.metrics.panel_padding)
                        .child(key_note(error, theme.error, theme)),
                )
            })
    }

    /// The log of the program: off until the user needs it, and never kept for long.
    fn render_program_log(&self, theme: ThemeTokens, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let Some(settings) = self.settings.as_ref().map(|settings| settings.value().program_log)
        else {
            return Vec::new();
        };
        let disabled = self.settings_controls_locked();
        let mut days = PROGRAM_LOG_DAYS.to_vec();
        if !days.contains(&settings.keep_days) {
            // Written by hand in the settings file.
            days.push(settings.keep_days);
            days.sort_unstable();
        }
        vec![
            policy_switch(
                PolicySwitchSpec {
                    id: "program-log-enabled",
                    label: crate::locale::text("Collect program logs"),
                    description: Some(crate::locale::text(
                        "Turn it on when something does not work, repeat the problem and open the logs. When off, only a crash of the program is written.",
                    )),
                    checked: settings.enabled,
                    disabled,
                    divider: true,
                },
                theme,
                cx.listener(|panel, enabled: &bool, _, cx| {
                    let enabled = *enabled;
                    panel.edit_settings(|settings| settings.program_log.enabled = enabled, cx);
                }),
            )
            .into_any_element(),
            settings_row(
                None,
                crate::locale::text("Delete program logs older than"),
                Some(crate::locale::text(
                    "The program deletes them by itself. Recordings of terminals are not touched.",
                )),
                div().w(px(120.)).child(settings_dropdown(
                    SettingsDropdownSpec {
                        id: "program-log-days",
                        label: None,
                        accessibility_label: crate::locale::text("Delete program logs older than"),
                        current_label: days_label(settings.keep_days),
                        current: settings.keep_days,
                        options: days.into_iter().map(|days| (days, days_label(days))).collect(),
                        update: |settings, days| settings.program_log.keep_days = days,
                    },
                    disabled,
                    theme,
                    cx,
                )),
                true,
                theme,
            )
            .into_any_element(),
        ]
    }

    /// Shows and edits the local `vault-key.toml`; only while nothing protects the vault.
    fn render_vault_key(&self, theme: ThemeTokens, cx: &mut Context<Self>) -> impl IntoElement {
        let key_visible = self.connectivity.key_visible;
        let key_service_missing = self.vault_keys.is_none();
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
            .child(settings_row(
                Some(IconName::FileKey),
                crate::locale::text("Vault key"),
                Some(
                    crate::locale::text(
                        "It opens the key vault. Without a master password or a security key it lies on the disk next to the vault.",
                    )
                    .into(),
                ),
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
                        panel.connectivity.key_visible = !panel.connectivity.key_visible;
                        cx.notify();
                    })),
                false,
                theme,
            ))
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

fn days_label(days: u16) -> SharedString {
    if days == 1 {
        crate::locale::text("1 day")
    } else {
        crate::locale::text(format!("{days} days"))
    }
}
