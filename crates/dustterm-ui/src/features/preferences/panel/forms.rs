//! Creates the input fields and fills them from the settings.

use gpui_kit::{
    AppContext as _, Context, Entity, SharedString, Subscription, Window,
    component::{
        input::{InputEvent, InputState, TextareaState},
        select::SelectEvent,
    },
};

use dustterm_application::preferences::SettingsSnapshot;

use crate::features::connections::host_icon_select::{HostIconSelectEvent, icon_select};

use super::{PreferencesPanel, ProfileInputs, ProfileTextField, SettingsInputs, SettingsTextField};

fn create_settings_input(
    placeholder: SharedString,
    field: SettingsTextField,
    window: &mut Window,
    cx: &mut Context<PreferencesPanel>,
) -> (Entity<InputState>, Subscription) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    let subscription = cx.subscribe(&input, move |panel, input, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) {
            let value = input.read(cx).value().to_string();
            panel.update_settings_text(field, value, cx);
        }
    });
    (input, subscription)
}

fn create_profile_input(
    placeholder: SharedString,
    field: ProfileTextField,
    window: &mut Window,
    cx: &mut Context<PreferencesPanel>,
) -> (Entity<InputState>, Subscription) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    let subscription = cx.subscribe(&input, move |panel, input, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) {
            let value = input.read(cx).value().to_string();
            panel.update_profile_text(field, value, cx);
        }
    });
    (input, subscription)
}

fn create_profile_textarea(
    placeholder: SharedString,
    field: ProfileTextField,
    window: &mut Window,
    cx: &mut Context<PreferencesPanel>,
) -> (Entity<TextareaState>, Subscription) {
    let input = cx.new(|cx| {
        TextareaState::new(window, cx)
            .placeholder(placeholder)
            .auto_grow(2, 6)
    });
    let subscription = cx.subscribe(&input, move |panel, input, event: &InputEvent, cx| {
        if matches!(event, InputEvent::Change) {
            let value = input.read(cx).value().to_string();
            panel.update_profile_text(field, value, cx);
        }
    });
    (input, subscription)
}

fn refresh_input_placeholder(
    input: &Entity<InputState>,
    placeholder: SharedString,
    window: &mut Window,
    cx: &mut Context<PreferencesPanel>,
) {
    input.update(cx, |input, cx| {
        input.set_placeholder(placeholder, window, cx)
    });
}

fn refresh_textarea_placeholder(
    input: &Entity<TextareaState>,
    placeholder: SharedString,
    window: &mut Window,
    cx: &mut Context<PreferencesPanel>,
) {
    input.update(cx, |input, cx| {
        input.set_placeholder(placeholder, window, cx)
    });
}

impl PreferencesPanel {
    pub(super) fn refresh_locale_placeholders(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings_inputs = [
            (
                &self.settings_inputs.font_family,
                crate::locale::text("Terminal font"),
            ),
            (
                &self.settings_inputs.font_fallbacks,
                crate::locale::text("Fallback fonts, comma separated"),
            ),
            (
                &self.settings_inputs.minimum_contrast,
                crate::locale::text("Minimum contrast 1.0–21.0"),
            ),
            (
                &self.settings_inputs.background_command_notify_seconds,
                crate::locale::text("Notification threshold (seconds)"),
            ),
            (
                &self.settings_inputs.font_size,
                crate::locale::text("Font size 10–24"),
            ),
            (
                &self.settings_inputs.line_height,
                crate::locale::text("Line height 1.0–1.8"),
            ),
            (
                &self.settings_inputs.scrollback,
                crate::locale::text("Scrollback lines 1,000–50,000"),
            ),
            (
                &self.settings_inputs.background_path,
                background_path_placeholder(),
            ),
            (
                &self.settings_inputs.background_opacity,
                crate::locale::text("Image opacity 0–100"),
            ),
            (
                &self.settings_inputs.window_opacity,
                crate::locale::text("Window opacity 35–100"),
            ),
            (
                &self.settings_inputs.sftp_global_transfers,
                crate::locale::text("SFTP global concurrency"),
            ),
            (
                &self.settings_inputs.sftp_host_transfers,
                crate::locale::text("SFTP per-host concurrency"),
            ),
            (
                &self.settings_inputs.sftp_pipeline_depth,
                crate::locale::text("SFTP pipeline depth"),
            ),
            (
                &self.settings_inputs.sftp_packet_bytes,
                crate::locale::text("SFTP packet size"),
            ),
            (
                &self.settings_inputs.sftp_idle_timeout,
                crate::locale::text("SFTP idle timeout"),
            ),
            (
                &self.settings_inputs.serial_lamp_blink,
                crate::locale::text("Blink of LED RX and LED TX"),
            ),
            (
                &self.settings_inputs.android_lamp_blink,
                crate::locale::text("Blink of LED RX and LED TX"),
            ),
            (
                &self.settings_inputs.adb_path,
                crate::locale::text("Found automatically"),
            ),
            (
                &self.settings_inputs.serial_group_name,
                crate::locale::text("Connected serial ports"),
            ),
            (
                &self.settings_inputs.android_group_name,
                crate::locale::text("Android phones"),
            ),
            (
                &self.settings_inputs.notification_min_duration,
                crate::locale::text("Notification minimum duration"),
            ),
            (
                &self.settings_inputs.notification_throttle,
                crate::locale::text("Notification throttle interval"),
            ),
        ];
        for (input, placeholder) in settings_inputs {
            refresh_input_placeholder(input, placeholder, window, cx);
        }

        let profile_inputs = [
            (
                &self.profile_inputs.name,
                crate::locale::text("Profile name"),
            ),
            (
                &self.profile_inputs.shell,
                crate::locale::text("Shell executable"),
            ),
            (
                &self.profile_inputs.working_directory,
                crate::locale::text("Working directory (optional)"),
            ),
        ];
        for (input, placeholder) in profile_inputs {
            refresh_input_placeholder(input, placeholder, window, cx);
        }
        refresh_textarea_placeholder(
            &self.profile_inputs.arguments,
            crate::locale::text("Arguments: one per line"),
            window,
            cx,
        );
        refresh_textarea_placeholder(
            &self.profile_inputs.environment,
            crate::locale::text("Environment: one KEY=VALUE per line"),
            window,
            cx,
        );

    }
}

impl PreferencesPanel {
    pub(super) fn create_settings_inputs(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (SettingsInputs, Vec<Subscription>) {
        let fields = [
            (
                crate::locale::text("Terminal font"),
                SettingsTextField::FontFamily,
            ),
            (
                crate::locale::text("Fallback fonts, comma separated"),
                SettingsTextField::FontFallbacks,
            ),
            (
                crate::locale::text("Minimum contrast 1.0–21.0"),
                SettingsTextField::MinimumContrast,
            ),
            (
                crate::locale::text("Notification threshold (seconds)"),
                SettingsTextField::BackgroundCommandNotifySeconds,
            ),
            (
                crate::locale::text("Font size 10–24"),
                SettingsTextField::FontSize,
            ),
            (
                crate::locale::text("Line height 1.0–1.8"),
                SettingsTextField::LineHeight,
            ),
            (
                crate::locale::text("Scrollback lines 1,000–50,000"),
                SettingsTextField::Scrollback,
            ),
            (
                background_path_placeholder(),
                SettingsTextField::BackgroundPath,
            ),
            (
                crate::locale::text("Image opacity 0–100"),
                SettingsTextField::BackgroundOpacity,
            ),
            (
                crate::locale::text("Window opacity 35–100"),
                SettingsTextField::WindowOpacity,
            ),
            (
                crate::locale::text("SFTP global concurrency"),
                SettingsTextField::SftpGlobalTransfers,
            ),
            (
                crate::locale::text("SFTP per-host concurrency"),
                SettingsTextField::SftpHostTransfers,
            ),
            (
                crate::locale::text("SFTP pipeline depth"),
                SettingsTextField::SftpPipelineDepth,
            ),
            (
                crate::locale::text("SFTP packet size"),
                SettingsTextField::SftpPacketBytes,
            ),
            (
                crate::locale::text("SFTP idle timeout"),
                SettingsTextField::SftpIdleTimeout,
            ),
            (
                crate::locale::text("Blink of LED RX and LED TX"),
                SettingsTextField::SerialLampBlink,
            ),
            (
                crate::locale::text("Blink of LED RX and LED TX"),
                SettingsTextField::AndroidLampBlink,
            ),
            (
                crate::locale::text("Found automatically"),
                SettingsTextField::AdbPath,
            ),
            (
                crate::locale::text("Connected serial ports"),
                SettingsTextField::SerialGroupName,
            ),
            (
                crate::locale::text("Android phones"),
                SettingsTextField::AndroidGroupName,
            ),
            (
                crate::locale::text("Notification minimum duration"),
                SettingsTextField::NotificationMinDuration,
            ),
            (
                crate::locale::text("Notification throttle interval"),
                SettingsTextField::NotificationThrottle,
            ),
        ];
        let [
            (font_family, font_family_subscription),
            (font_fallbacks, font_fallbacks_subscription),
            (minimum_contrast, minimum_contrast_subscription),
            (background_command_notify_seconds, background_command_notify_seconds_subscription),
            (font_size, font_size_subscription),
            (line_height, line_height_subscription),
            (scrollback, scrollback_subscription),
            (background_path, background_path_subscription),
            (background_opacity, background_opacity_subscription),
            (window_opacity, window_opacity_subscription),
            (sftp_global_transfers, sftp_global_transfers_subscription),
            (sftp_host_transfers, sftp_host_transfers_subscription),
            (sftp_pipeline_depth, sftp_pipeline_depth_subscription),
            (sftp_packet_bytes, sftp_packet_bytes_subscription),
            (sftp_idle_timeout, sftp_idle_timeout_subscription),
            (serial_lamp_blink, serial_lamp_blink_subscription),
            (android_lamp_blink, android_lamp_blink_subscription),
            (adb_path, adb_path_subscription),
            (serial_group_name, serial_group_name_subscription),
            (android_group_name, android_group_name_subscription),
            (notification_min_duration, notification_min_duration_subscription),
            (notification_throttle, notification_throttle_subscription),
        ] = fields
            .map(|(placeholder, field)| create_settings_input(placeholder, field, window, cx));
        let mut icon_choice = |save: fn(&mut SettingsSnapshot, String)| {
            let select = icon_select(None, crate::locale::text("No icon"), window, cx);
            let subscription = cx.subscribe(&select, move |panel, _, event: &HostIconSelectEvent, cx| {
                if let SelectEvent::Confirm(Some(icon)) = event {
                    let icon = icon.clone().unwrap_or_default();
                    panel.edit_settings(|settings| save(settings, icon), cx);
                }
            });
            (select, subscription)
        };
        let (serial_group_icon, serial_group_icon_subscription) =
            icon_choice(|settings, icon| settings.serial_ports.group_icon = icon);
        let (android_group_icon, android_group_icon_subscription) =
            icon_choice(|settings, icon| settings.android.group_icon = icon);
        let (open_tab_icon, open_tab_icon_subscription) =
            icon_choice(|settings, icon| settings.terminal.open_tab_icon = icon);
        let values = SettingsInputs {
            font_family,
            font_fallbacks,
            minimum_contrast,
            background_command_notify_seconds,
            font_size,
            line_height,
            scrollback,
            background_path,
            background_opacity,
            window_opacity,
            sftp_global_transfers,
            sftp_host_transfers,
            sftp_pipeline_depth,
            sftp_packet_bytes,
            sftp_idle_timeout,
            serial_lamp_blink,
            android_lamp_blink,
            adb_path,
            serial_group_name,
            android_group_name,
            serial_group_icon,
            android_group_icon,
            open_tab_icon,
            notification_min_duration,
            notification_throttle,
        };
        let subscriptions = vec![
            font_family_subscription,
            font_fallbacks_subscription,
            minimum_contrast_subscription,
            background_command_notify_seconds_subscription,
            font_size_subscription,
            line_height_subscription,
            scrollback_subscription,
            background_path_subscription,
            background_opacity_subscription,
            window_opacity_subscription,
            sftp_global_transfers_subscription,
            sftp_host_transfers_subscription,
            sftp_pipeline_depth_subscription,
            sftp_packet_bytes_subscription,
            sftp_idle_timeout_subscription,
            serial_lamp_blink_subscription,
            android_lamp_blink_subscription,
            adb_path_subscription,
            serial_group_name_subscription,
            android_group_name_subscription,
            serial_group_icon_subscription,
            android_group_icon_subscription,
            open_tab_icon_subscription,
            notification_min_duration_subscription,
            notification_throttle_subscription,
        ];
        (values, subscriptions)
    }

    pub(super) fn create_profile_inputs(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (ProfileInputs, Vec<Subscription>) {
        let fields = [
            (crate::locale::text("Profile name"), ProfileTextField::Name),
            (
                crate::locale::text("Shell executable"),
                ProfileTextField::Shell,
            ),
            (
                crate::locale::text("Working directory (optional)"),
                ProfileTextField::WorkingDirectory,
            ),
        ];
        let [
            (name, name_subscription),
            (shell, shell_subscription),
            (working_directory, working_directory_subscription),
        ] = fields.map(|(placeholder, field)| create_profile_input(placeholder, field, window, cx));
        let (arguments, arguments_subscription) = create_profile_textarea(
            crate::locale::text("Arguments: one per line"),
            ProfileTextField::Arguments,
            window,
            cx,
        );
        let (environment, environment_subscription) = create_profile_textarea(
            crate::locale::text("Environment: one KEY=VALUE per line"),
            ProfileTextField::Environment,
            window,
            cx,
        );
        let values = ProfileInputs {
            name,
            shell,
            working_directory,
            arguments,
            environment,
        };
        let subscriptions = vec![
            name_subscription,
            shell_subscription,
            working_directory_subscription,
            arguments_subscription,
            environment_subscription,
        ];
        (values, subscriptions)
    }
}

pub(super) fn set_input(
    input: &Entity<InputState>,
    value: String,
    window: &mut Window,
    cx: &mut Context<PreferencesPanel>,
) {
    input.update(cx, |state, cx| state.set_value(value, window, cx));
}

pub(super) fn set_textarea(
    input: &Entity<TextareaState>,
    value: String,
    window: &mut Window,
    cx: &mut Context<PreferencesPanel>,
) {
    input.update(cx, |state, cx| state.set_value(value, window, cx));
}

fn background_path_placeholder() -> SharedString {
    #[cfg(windows)]
    {
        crate::locale::text(r"For example C:\Users\name\Pictures\bg.png")
    }
    #[cfg(not(windows))]
    {
        crate::locale::text("For example ~/Pictures/bg.png")
    }
}
