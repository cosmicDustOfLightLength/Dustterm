//! Edits, checks and saves the settings draft.

use dustterm_application::preferences::settings::SERIAL_LAMP_BLINK;
use std::time::Duration;

use super::forms::set_input;
use super::{
    PreferencesEvent, PreferencesPanel, SettingsTextField, ShortcutBindingField,
    ShortcutBindingUpdate, keyboard_platform,
};
use crate::features::preferences::{
    ConfigDraft, DraftSnapshot, DraftStatus, DraftTransitionError, validate_settings, validation,
};
use gpui_kit::{Context, PathPromptOptions, Window};
use dustterm_application::{
    AppError, PublicErrorCode,
    preferences::{SettingsSnapshot, ToolRailSettings, VersionedSettings},
};
use dustterm_domain::preferences::ConfigurationMode;

impl PreferencesPanel {
    pub(in crate::features::preferences) fn choose_background_image(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() {
            return;
        }
        let selected_paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(crate::locale::text("Choose a background image")),
        });
        cx.spawn(async move |this, cx| {
            let selection = selected_paths.await;
            let _ = this.update_in(cx, |panel, window, cx| match selection {
                Ok(Ok(Some(paths))) => {
                    let Some(path) = paths.into_iter().next() else {
                        return;
                    };
                    let Some(path) = path.to_str().map(str::to_owned) else {
                        panel.status = Some(crate::locale::text(
                            "The selected path cannot be represented by this configuration format.",
                        ).to_string());
                        panel.status_is_error = true;
                        cx.notify();
                        return;
                    };
                    panel.status_is_error = false;
                    set_input(
                        &panel.settings_inputs.background_path,
                        path.clone(),
                        window,
                        cx,
                    );
                    panel.edit_settings(
                        |settings| {
                            settings.background_image_path = path;
                            settings.background_enabled = true;
                        },
                        cx,
                    );
                }
                Ok(Ok(None)) => {}
                Ok(Err(_)) => {
                    panel.status = Some(crate::locale::text(
                        "The system file picker is unavailable. Check the desktop file picker service.",
                    ).to_string());
                    panel.status_is_error = true;
                    cx.notify();
                }
                Err(_) => {
                    panel.status = Some(crate::locale::text(
                        "The image picker returned no result. Try again.",
                    ).to_string());
                    panel.status_is_error = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(in crate::features::preferences) fn update_settings_text(
        &mut self,
        field: SettingsTextField,
        text: String,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() {
            return;
        }
        let Some(mut value) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return;
        };
        let (key, parse_error) = match field {
            SettingsTextField::FontFamily => {
                value.terminal.font_family = text;
                ("font_family", None)
            }
            SettingsTextField::FontFallbacks => {
                let families: Vec<String> = if text.trim().is_empty() {
                    Vec::new()
                } else {
                    text.split(',').map(|name| name.trim().to_owned()).collect()
                };
                if families.len() > 8
                    || families.iter().any(|name| {
                        name.is_empty()
                            || name.chars().count() > 128
                            || name.chars().any(char::is_control)
                    })
                {
                    (
                        "font_fallbacks",
                        Some(
                            crate::locale::text(
                                "Use up to 8 fallback fonts, each 1–128 characters.",
                            )
                            .to_string(),
                        ),
                    )
                } else {
                    value.terminal.font_fallbacks = families;
                    ("font_fallbacks", None)
                }
            }
            SettingsTextField::MinimumContrast => match text.trim().parse::<f32>() {
                Ok(contrast) if contrast.is_finite() && (1.0..=21.0).contains(&contrast) => {
                    value.terminal.minimum_contrast = contrast;
                    ("minimum_contrast", None)
                }
                _ => (
                    "minimum_contrast",
                    Some(
                        crate::locale::text("Minimum contrast must be between 1.0 and 21.0.")
                            .to_string(),
                    ),
                ),
            },
            SettingsTextField::BackgroundCommandNotifySeconds => match text.trim().parse::<u32>() {
                Ok(seconds) if seconds <= 3600 => {
                    value.terminal.background_command_notify_seconds = seconds;
                    ("background_command_notify_seconds", None)
                }
                _ => (
                    "background_command_notify_seconds",
                    Some(
                        crate::locale::text(
                            "Notification threshold must be between 0 and 3,600 seconds.",
                        )
                        .to_string(),
                    ),
                ),
            },
            SettingsTextField::FontSize => parse_update(&text, "font_size", |parsed| {
                value.terminal.font_size = parsed
            }),
            SettingsTextField::LineHeight => parse_update(&text, "line_height", |parsed| {
                value.terminal.line_height = parsed
            }),
            SettingsTextField::Scrollback => parse_update(&text, "scrollback", |parsed| {
                value.terminal.scrollback = parsed
            }),
            SettingsTextField::BackgroundPath => {
                value.background_image_path = text;
                ("background_path", None)
            }
            SettingsTextField::AdbPath => {
                value.android.adb_path = text;
                ("adb_path", None)
            }
            SettingsTextField::SerialGroupName => {
                value.serial_ports.group_name = text;
                ("serial_group_name", None)
            }
            SettingsTextField::AndroidGroupName => {
                value.android.group_name = text;
                ("android_group_name", None)
            }
            SettingsTextField::BackgroundOpacity => {
                parse_update(&text, "background_opacity", |parsed| {
                    value.background_opacity = parsed
                })
            }
            SettingsTextField::WindowOpacity => parse_update(&text, "window_opacity", |parsed| {
                value.window_opacity = parsed
            }),
            SettingsTextField::SftpGlobalTransfers => {
                parse_update(&text, "sftp_global_transfers", |parsed| {
                    value.sftp.global_transfers = parsed
                })
            }
            SettingsTextField::SftpHostTransfers => {
                parse_update(&text, "sftp_host_transfers", |parsed| {
                    value.sftp.host_transfers = parsed
                })
            }
            SettingsTextField::SftpPipelineDepth => {
                parse_update(&text, "sftp_pipeline_depth", |parsed| {
                    value.sftp.pipeline_depth = parsed
                })
            }
            SettingsTextField::SftpPacketBytes => parse_scaled_update(
                &text,
                "sftp_packet_bytes",
                1_048_576.,
                32_768,
                262_144,
                |parsed| value.sftp.packet_bytes = parsed,
            ),
            SettingsTextField::SftpIdleTimeout => {
                parse_update(&text, "sftp_idle_timeout", |parsed| {
                    value.sftp.idle_timeout_seconds = parsed
                })
            }
            SettingsTextField::SerialLampBlink => parse_scaled_update(
                &text,
                "serial_lamp_blink",
                1.,
                *SERIAL_LAMP_BLINK.start(),
                *SERIAL_LAMP_BLINK.end(),
                |parsed| value.serial_ports.lamp_blink = parsed,
            ),
            SettingsTextField::AndroidLampBlink => parse_scaled_update(
                &text,
                "android_lamp_blink",
                1.,
                *SERIAL_LAMP_BLINK.start(),
                *SERIAL_LAMP_BLINK.end(),
                |parsed| value.android.lamp_blink = parsed,
            ),
            SettingsTextField::NotificationMinDuration => parse_scaled_update(
                &text,
                "notification_min_duration",
                1_000.,
                1_000,
                120_000,
                |parsed| value.desktop_notifications.min_duration_ms = parsed,
            ),
            SettingsTextField::NotificationThrottle => parse_scaled_update(
                &text,
                "notification_throttle",
                1_000.,
                0,
                600_000,
                |parsed| value.desktop_notifications.throttle_ms = parsed,
            ),
        };
        if let Some(message) = parse_error {
            self.settings_input_errors.insert(key, message);
        } else {
            self.settings_input_errors.remove(key);
            if self.replace_settings_draft_value(value) {
                self.publish_settings_preview(cx);
            }
        }
        self.status = None;
        self.settings_success_status = None;
        self.refresh_settings_issues();
        cx.notify();
    }

    pub(in crate::features::preferences) fn edit_settings(
        &mut self,
        edit: impl FnOnce(&mut SettingsSnapshot),
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() {
            return;
        }
        let Some(mut value) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return;
        };
        edit(&mut value);
        if self.replace_settings_draft_value(value) {
            self.status = None;
            self.settings_success_status = None;
            self.refresh_settings_issues();
            self.publish_settings_preview(cx);
            cx.notify();
        }
    }

    pub(crate) fn can_edit_settings(&self) -> bool {
        self.settings.is_some() && !self.settings_controls_locked()
    }

    pub(crate) fn set_serial_port_speed(
        &mut self,
        port: String,
        speed: u32,
        cx: &mut Context<Self>,
    ) {
        self.edit_settings(
            |settings| {
                settings.serial_ports.speeds.insert(port, speed);
            },
            cx,
        );
    }

    pub(crate) fn set_device_group_pinned(
        &mut self,
        serial_ports: bool,
        pinned: bool,
        cx: &mut Context<Self>,
    ) {
        self.edit_settings(
            |settings| {
                if serial_ports {
                    settings.serial_ports.group_pinned = pinned;
                } else {
                    settings.android.group_pinned = pinned;
                }
            },
            cx,
        );
    }

    pub(crate) fn place_in_host_list(&mut self, ids: Vec<String>, cx: &mut Context<Self>) {
        self.edit_settings(|settings| settings.host_list.place(ids), cx);
    }

    pub(crate) fn set_confirm_close_tab(&mut self, enabled: bool, cx: &mut Context<Self>) -> bool {
        if self.settings_controls_locked() {
            return false;
        }
        let Some(current) = self
            .settings
            .as_ref()
            .map(|draft| draft.value().terminal.confirm_close_tab)
        else {
            return false;
        };
        if current == enabled {
            return true;
        }
        self.edit_settings(
            |settings| {
                settings.terminal.confirm_close_tab = enabled;
            },
            cx,
        );
        if self.settings_input_errors.is_empty()
            && self.settings.as_ref().is_some_and(|draft| {
                matches!(draft.status(), DraftStatus::Ready | DraftStatus::Failed)
            })
        {
            self.save_settings(cx);
        }
        true
    }

    pub(crate) fn toolbar_controls_locked(&self) -> bool {
        self.settings_controls_locked()
    }

    pub(crate) fn edit_toolbar_settings(
        &mut self,
        mutate: impl FnOnce(&mut ToolRailSettings) -> bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.settings_controls_locked() {
            return false;
        }
        let Some(mut candidate) = self
            .settings
            .as_ref()
            .map(|draft| draft.value().tool_rail.clone())
        else {
            return false;
        };
        if !mutate(&mut candidate) {
            return false;
        }
        self.edit_settings(
            |settings| {
                settings.tool_rail = candidate;
            },
            cx,
        );
        true
    }

    fn replace_settings_draft_value(&mut self, value: SettingsSnapshot) -> bool {
        let Some(draft) = self.settings.as_mut() else {
            return false;
        };
        if draft.status() == DraftStatus::Saving {
            draft.replace_value_during_save(value).is_ok()
        } else {
            draft.replace_value(value).is_ok()
        }
    }

    fn publish_settings_preview(&mut self, cx: &mut Context<Self>) {
        let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return;
        };
        self.set_theme_mode(settings.theme_mode, cx);
        let generation = self.settings_autosave.edited();
        cx.emit(PreferencesEvent::SettingsPreview(settings));
        self.schedule_settings_autosave(generation, cx);
    }

    fn schedule_settings_autosave(&self, generation: u64, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let _ = this.update(cx, |panel, cx| {
                if panel.settings_autosave.is_current(generation) {
                    panel.save_settings(cx);
                }
            });
        })
        .detach();
    }

    pub(in crate::features::preferences) fn commit_shortcut_binding(
        &mut self,
        action: &str,
        field: ShortcutBindingField,
        update: ShortcutBindingUpdate,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if self.settings_controls_locked() {
            return Err(crate::locale::text(
                "Shortcuts are read-only until the settings are editable again.",
            )
            .to_string());
        }
        let Some(mut candidate) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return Err(
                crate::locale::text("Settings are not loaded yet. Try again shortly.").to_string(),
            );
        };
        let Some(item) = candidate
            .keybindings
            .iter_mut()
            .find(|item| item.action == action)
        else {
            return Err(crate::locale::text(
                "The shortcut action no longer exists. Reload the settings.",
            )
            .to_string());
        };
        set_shortcut_binding(item, field, update.clone());
        let effective = validation::binding_for_platform(item, field.editor_platform());
        if let Some(message) =
            shortcut_binding_error(&candidate.keybindings, action, field, &effective)
        {
            return Err(message);
        }
        self.shortcut_field_errors
            .remove(&shortcut_error_key(action, field));
        let committed = update.clone();
        self.edit_settings(
            |settings| {
                if let Some(item) = settings
                    .keybindings
                    .iter_mut()
                    .find(|item| item.action == action)
                {
                    set_shortcut_binding(item, field, update);
                }
            },
            cx,
        );
        if self.settings.as_ref().is_none_or(|draft| {
            !draft.value().keybindings.iter().any(|item| {
                item.action == action && shortcut_binding_matches(item, field, &committed)
            })
        }) {
            return Err(crate::locale::text(
                "The shortcut could not be written to the current draft. Reload the settings and try again.",
            )
            .to_string());
        }
        Ok(())
    }

    pub(in crate::features::preferences) fn reset_shortcut(
        &mut self,
        action: &str,
        platform: crate::features::preferences::KeyboardPlatform,
        cx: &mut Context<Self>,
    ) {
        let Some(default) = SettingsSnapshot::default()
            .keybindings
            .into_iter()
            .find(|binding| binding.action == action)
        else {
            return;
        };
        let field = ShortcutBindingField::from_editor_platform(platform);
        let update = match field {
            ShortcutBindingField::Windows => ShortcutBindingUpdate::Set(
                validation::effective_binding(&default.windows_binding, &default.binding),
            ),
            ShortcutBindingField::Mac => ShortcutBindingUpdate::Set(validation::effective_binding(
                &default.mac_binding,
                &default.binding,
            )),
            ShortcutBindingField::Linux => default
                .linux_binding
                .map_or(ShortcutBindingUpdate::Inherit, ShortcutBindingUpdate::Set),
        };
        if let Err(message) = self.commit_shortcut_binding(action, field, update, cx) {
            self.shortcut_field_errors
                .insert(shortcut_error_key(action, field), message);
            cx.notify();
        }
    }

    pub(in crate::features::preferences) fn restore_missing_shortcuts(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        if self.settings_controls_locked() {
            return;
        }
        let Some(missing) = self
            .settings
            .as_ref()
            .map(|draft| validation::missing_default_keybindings(&draft.value().keybindings))
        else {
            return;
        };
        if missing.is_empty() {
            return;
        }
        self.edit_settings(|settings| settings.keybindings.extend(missing), cx);
    }

    pub(in crate::features::preferences) fn save_settings(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(settings_value) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return false;
        };
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.status = Some(
                crate::locale::text(
                    "Configuration is in read-only recovery mode and cannot be saved yet.",
                )
                .to_string(),
            );
            cx.notify();
            return false;
        }
        if !self.settings_input_errors.is_empty() {
            self.status =
                Some(crate::locale::text("Fix the input format errors before saving.").to_string());
            cx.notify();
            return false;
        }
        let platform = keyboard_platform();
        self.settings_issues = validate_settings(&settings_value, platform);
        if self.settings_issues.iter().any(|issue| issue.blocks_save()) {
            self.status = Some(
                crate::locale::text("Settings validation failed. Review the messages below.")
                    .to_string(),
            );
            cx.notify();
            return false;
        }

        let generation = self.settings_autosave.current_generation();
        let ticket = match self.settings_autosave.request_save(generation) {
            super::autosave::SettingsSaveRequest::Started(ticket) => ticket,
            super::autosave::SettingsSaveRequest::Queued => return true,
            super::autosave::SettingsSaveRequest::Stale => return false,
        };
        let begin_result = self
            .settings
            .as_mut()
            .map(ConfigDraft::begin_save)
            .unwrap_or(Err(DraftTransitionError::SaveNotRunning));
        if let Err(error) = begin_result {
            self.settings_autosave.cancel_save(ticket);
            if error == DraftTransitionError::NoChanges {
                return false;
            }
            self.status = Some(match error {
                DraftTransitionError::ReloadRequired => crate::locale::text(
                    "Configuration changed externally. Reload it before saving.",
                ).to_string(),
                DraftTransitionError::ReadBackRequired => crate::locale::text(
                    "The previous write result is unknown. Read the configuration back and verify it first.",
                ).to_string(),
                _ => crate::locale::text("Settings are being saved. Please wait.").to_string(),
            });
            cx.notify();
            return false;
        }
        self.settings_success_status = None;
        let Some((settings, revision)) = self.settings.as_ref().map(|draft| {
            (
                draft
                    .pending_save_value()
                    .cloned()
                    .unwrap_or_else(|| draft.value().clone()),
                draft.revision().clone(),
            )
        }) else {
            self.settings_autosave.cancel_save(ticket);
            return false;
        };
        let save_generation = self.settings_load_generation;
        let service = self.preferences.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move { service.save_settings(settings, revision).await })
                .await;
            let _ = this.update_in(cx, |panel, window, cx| {
                panel.finish_settings_save(result, save_generation, ticket, window, cx)
            });
        })
        .detach();
        self.status = Some(crate::locale::text("Saving settings…").to_string());
        self.status_is_error = false;
        cx.notify();
        true
    }

    fn finish_settings_save(
        &mut self,
        result: Result<VersionedSettings, AppError>,
        save_generation: u64,
        ticket: super::autosave::SettingsSaveTicket,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings_autosave.is_active(ticket) {
            return;
        }
        let (saved_successfully, allow_follow_up) = match &result {
            Ok(_) => (true, true),
            Err(error) => (
                false,
                !matches!(
                    error.public_code(),
                    PublicErrorCode::Conflict | PublicErrorCode::OutcomeUnknown
                ),
            ),
        };
        let mut verify_after_write = false;
        let reconcile_watcher_change = match result {
            Ok(saved) => {
                if let Some(draft) = self.settings.as_mut() {
                    let snapshot = DraftSnapshot {
                        value: saved.settings.clone(),
                        revision: saved.revision,
                    };
                    let _ = draft.save_succeeded(snapshot);
                }
                self.refresh_settings_issues();
                self.settings_error = None;
                self.status = None;
                let current_settings = self.settings.as_ref().map(|draft| draft.value().clone());
                let has_follow_up_edits = self.settings.as_ref().is_some_and(ConfigDraft::is_dirty);
                self.settings_success_status =
                    (!has_follow_up_edits).then_some(super::SettingsSuccessStatus::Saved);
                if let Some(settings) = current_settings.as_ref() {
                    self.set_theme_mode(settings.theme_mode, cx);
                }
                self.confirm_keyword_rule_saved(&saved.settings, window, cx);
                if !self.finish_workbench_layout_saved(saved.settings.workbench_layout.clone(), cx)
                {
                    cx.emit(PreferencesEvent::SettingsSaved(saved.settings.clone()));
                }
                if has_follow_up_edits && let Some(settings) = current_settings {
                    cx.emit(PreferencesEvent::SettingsPreview(settings));
                }
                save_generation != self.settings_load_generation
            }
            Err(error) => {
                verify_after_write = matches!(
                    error.public_code(),
                    PublicErrorCode::Conflict | PublicErrorCode::OutcomeUnknown
                );
                if error.public_code() != PublicErrorCode::OutcomeUnknown {
                    self.fail_keyword_rule_save(cx);
                }
                if let Some(draft) = self.settings.as_mut() {
                    if error.public_code() == PublicErrorCode::Conflict {
                        let _ = draft.save_conflicted();
                    } else if error.public_code() == PublicErrorCode::OutcomeUnknown {
                        let _ = draft.save_outcome_unknown();
                    } else {
                        let _ = draft.save_failed();
                    }
                }
                let message = super::localized_error(&error);
                self.fail_workbench_layout_save(error.public_code(), message.clone(), cx);
                self.status = Some(message.clone());
                self.settings_success_status = None;
                save_generation != self.settings_load_generation
                    && error.public_code() != PublicErrorCode::OutcomeUnknown
            }
        };
        let has_dirty_settings = self.settings.as_ref().is_some_and(ConfigDraft::is_dirty);
        let queued_generation = self.settings_autosave.finish_save(
            ticket,
            allow_follow_up && has_dirty_settings && !reconcile_watcher_change,
        );
        if reconcile_watcher_change || verify_after_write {
            self.spawn_settings_revision_check(cx);
        }
        if saved_successfully && !reconcile_watcher_change {
            self.flush_pending_workbench_layout(cx);
        }
        let follow_up_expected = queued_generation.is_some() && has_dirty_settings;
        if follow_up_expected {
            self.save_settings(cx);
        }
        cx.notify();
    }
}

fn parse_update<T: std::str::FromStr>(
    text: &str,
    key: &'static str,
    update: impl FnOnce(T),
) -> (&'static str, Option<String>) {
    match text.trim().parse::<T>() {
        Ok(value) => {
            update(value);
            (key, None)
        }
        Err(_) => (
            key,
            Some(crate::locale::text("Enter a valid number.").to_string()),
        ),
    }
}

fn set_shortcut_binding(
    preference: &mut dustterm_application::preferences::KeybindingPreference,
    field: ShortcutBindingField,
    update: ShortcutBindingUpdate,
) {
    match (field, update) {
        (ShortcutBindingField::Windows, ShortcutBindingUpdate::Set(binding)) => {
            preference.windows_binding = binding;
        }
        (ShortcutBindingField::Mac, ShortcutBindingUpdate::Set(binding)) => {
            preference.mac_binding = binding;
        }
        (ShortcutBindingField::Linux, update) => {
            preference.linux_binding = match update {
                ShortcutBindingUpdate::Set(binding) => Some(binding),
                ShortcutBindingUpdate::Inherit => None,
            };
        }
        (_, ShortcutBindingUpdate::Inherit) => {}
    }
}

fn shortcut_binding_matches(
    preference: &dustterm_application::preferences::KeybindingPreference,
    field: ShortcutBindingField,
    update: &ShortcutBindingUpdate,
) -> bool {
    match (field, update) {
        (ShortcutBindingField::Windows, ShortcutBindingUpdate::Set(binding)) => {
            preference.windows_binding == *binding
        }
        (ShortcutBindingField::Mac, ShortcutBindingUpdate::Set(binding)) => {
            preference.mac_binding == *binding
        }
        (ShortcutBindingField::Linux, ShortcutBindingUpdate::Set(binding)) => {
            preference.linux_binding.as_deref() == Some(binding.as_str())
        }
        (ShortcutBindingField::Linux, ShortcutBindingUpdate::Inherit) => {
            preference.linux_binding.is_none()
        }
        (_, ShortcutBindingUpdate::Inherit) => false,
    }
}

fn shortcut_binding_error(
    keybindings: &[dustterm_application::preferences::KeybindingPreference],
    action: &str,
    field: ShortcutBindingField,
    effective: &str,
) -> Option<String> {
    if let Some(message) =
        super::shortcut_capture::shortcut_sequence_issue(effective, field.platform())
    {
        return Some(message);
    }
    let compiled = crate::keybindings::CompiledKeybindings::compile(keybindings, field.platform());
    compiled
        .diagnostics()
        .iter()
        .find(|diagnostic| {
            diagnostic.kind != crate::keybindings::KeybindingDiagnosticKind::UnknownAction
                && (diagnostic.action == action
                    || diagnostic.conflicts_with.as_deref() == Some(action))
        })
        .map(|diagnostic| diagnostic.message.clone())
}

fn shortcut_error_key(action: &str, field: ShortcutBindingField) -> String {
    let field = match field {
        ShortcutBindingField::Windows => "windows",
        ShortcutBindingField::Linux => "linux",
        ShortcutBindingField::Mac => "macos",
    };
    format!("{action}:{field}")
}

fn parse_scaled_update(
    text: &str,
    key: &'static str,
    scale: f64,
    minimum: u32,
    maximum: u32,
    update: impl FnOnce(u32),
) -> (&'static str, Option<String>) {
    match parse_scaled_u32(text, scale).and_then(|value| {
        (minimum..=maximum)
            .contains(&value)
            .then_some(value)
            .ok_or(())
    }) {
        Ok(value) => {
            update(value);
            (key, None)
        }
        Err(()) => (
            key,
            Some(crate::locale::text("Enter a valid number.").to_string()),
        ),
    }
}

fn parse_scaled_u32(text: &str, scale: f64) -> Result<u32, ()> {
    let value = text.trim().parse::<f64>().map_err(|_| ())?;
    let scaled = value * scale;
    if !value.is_finite() || value < 0.0 || !scaled.is_finite() {
        return Err(());
    }
    let rounded = scaled.round();
    if rounded > f64::from(u32::MAX) {
        return Err(());
    }
    Ok(rounded as u32)
}

#[cfg(test)]
#[path = "../../../../tests/unit/preferences_settings_inputs.rs"]
mod tests;
