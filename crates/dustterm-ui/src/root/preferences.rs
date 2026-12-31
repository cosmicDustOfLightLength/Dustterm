//! Applies settings to the running workbench.

use gpui_kit::{Context, Window};
use dustterm_application::{
    AppResult,
    platform::DesktopNotificationService,
    preferences::{
        InterfaceDensity, InterfaceLanguage, SettingsSnapshot, TerminalColorScheme, ThemeMode,
        settings::DesktopNotificationSettings,
    },
};
use dustterm_domain::preferences::ConfigurationMode;

use super::RootView;
use crate::{
    terminal_background::TerminalBackgroundSettings,
    terminal_interaction::TerminalInteractionPolicy,
    terminal_metrics::TerminalMetrics,
    theme::{
        ActiveInterfaceDensity, BackgroundMaterialSettings, ThemeTokens, apply_app_theme,
        sync_native_window_appearance,
    },
};

struct RuntimePreferences {
    theme_mode: ThemeMode,
    interface_language: InterfaceLanguage,
    terminal_color_scheme: TerminalColorScheme,
    terminal_metrics: TerminalMetrics,
    terminal_scrollback: usize,
    cursor_blink_enabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct InterfaceDensityMetrics {
    pub(crate) item_gap: f32,
    pub(crate) sidebar_padding: f32,
    pub(crate) item_padding_x: f32,
    pub(crate) item_padding_y: f32,
    pub(crate) tab_bar_height: f32,
    pub(crate) status_bar_height: f32,
    pub(crate) tool_rail_padding_y: f32,
    pub(crate) terminal_content_inset: f32,
}

impl InterfaceDensityMetrics {
    pub(crate) fn from_density(density: InterfaceDensity) -> Self {
        match density {
            InterfaceDensity::Compact => Self {
                item_gap: 8.0,
                sidebar_padding: 12.0,
                item_padding_x: 8.0,
                item_padding_y: 5.0,
                tab_bar_height: 34.0,
                status_bar_height: 24.0,
                tool_rail_padding_y: 8.0,
                terminal_content_inset: 4.0,
            },
            InterfaceDensity::Comfortable => Self {
                item_gap: 12.0,
                sidebar_padding: 16.0,
                item_padding_x: 12.0,
                item_padding_y: 8.0,
                tab_bar_height: 38.0,
                status_bar_height: 26.0,
                tool_rail_padding_y: 12.0,
                terminal_content_inset: 6.0,
            },
            InterfaceDensity::Spacious => Self {
                item_gap: 16.0,
                sidebar_padding: 20.0,
                item_padding_x: 16.0,
                item_padding_y: 10.0,
                tab_bar_height: 46.0,
                status_bar_height: 32.0,
                tool_rail_padding_y: 16.0,
                terminal_content_inset: 8.0,
            },
        }
    }
}

impl RuntimePreferences {
    fn from_snapshot(snapshot: &SettingsSnapshot, installed_font_families: &[String]) -> Self {
        Self {
            theme_mode: snapshot.theme_mode,
            interface_language: snapshot.interface_language,
            terminal_color_scheme: snapshot.terminal.color_scheme,
            terminal_metrics: TerminalMetrics::from_settings(
                &snapshot.terminal,
                installed_font_families,
            )
            .for_interface_scale(snapshot.interface_scale),
            terminal_scrollback: usize::try_from(snapshot.terminal.scrollback).unwrap_or(5_000),
            cursor_blink_enabled: snapshot.terminal.cursor_blink,
        }
    }
}

pub(super) fn workbench_layout_only_update(
    previous: Option<&SettingsSnapshot>,
    next: &SettingsSnapshot,
) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    let mut comparable = previous.clone();
    comparable.workbench_layout = next.workbench_layout.clone();
    comparable == *next
}

pub(super) fn appearance_only_update(
    previous: Option<&SettingsSnapshot>,
    next: &SettingsSnapshot,
) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    let mut comparable = previous.clone();
    comparable.app_color_scheme = next.app_color_scheme;
    comparable.custom_app_colors = next.custom_app_colors;
    comparable.interface_font = next.interface_font.clone();
    comparable.background_enabled = next.background_enabled;
    comparable.background_fit = next.background_fit;
    comparable.background_image_path = next.background_image_path.clone();
    comparable.background_opacity = next.background_opacity;
    comparable.window_opacity = next.window_opacity;
    comparable.window_backdrop = next.window_backdrop;
    comparable == *next
}

pub(super) fn terminal_interaction_only_update(
    previous: Option<&SettingsSnapshot>,
    next: &SettingsSnapshot,
) -> bool {
    let Some(previous) = previous else {
        return false;
    };
    let mut comparable = previous.clone();
    comparable.terminal.confirm_close_tab = next.terminal.confirm_close_tab;
    comparable.terminal.reuse_host_tab = next.terminal.reuse_host_tab;
    comparable.terminal.open_tab_icon = next.terminal.open_tab_icon.clone();
    comparable.terminal.close_tab_on_logout = next.terminal.close_tab_on_logout;
    comparable.terminal.show_tab_numbers = next.terminal.show_tab_numbers;
    comparable.terminal.selection_copy = next.terminal.selection_copy;
    comparable.terminal.confirm_multiline_paste = next.terminal.confirm_multiline_paste;
    comparable == *next
}

pub(super) fn refresh_profile_directory(root: &mut RootView, cx: &mut Context<RootView>) {
    if let Some(navigation) = root.host_navigation.clone() {
        navigation.update(cx, |navigation, cx| navigation.reload(cx));
    }
    if let Some(connections) = root.connections_panel.clone() {
        connections.update(cx, |connections, cx| connections.reload_local_hosts(cx));
    }
}

fn apply_notification_settings(
    notifications: &DesktopNotificationService,
    snapshot: &SettingsSnapshot,
    mode: ConfigurationMode,
) -> AppResult<()> {
    let terminal_result = match mode {
        ConfigurationMode::ReadWrite => notifications.update_terminal_settings(&snapshot.terminal),
        ConfigurationMode::ReadOnlyRecovery => notifications.clear_terminal_settings(),
    };
    let desktop_settings = if mode == ConfigurationMode::ReadWrite && terminal_result.is_ok() {
        snapshot.desktop_notifications
    } else {
        DesktopNotificationSettings::default()
    };
    let desktop_result = notifications.update_settings(desktop_settings);
    terminal_result.and(desktop_result)
}

pub(super) fn apply_snapshot(
    root: &mut RootView,
    mut snapshot: SettingsSnapshot,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let resolved_appearance = if snapshot.theme_mode == ThemeMode::System {
        sync_native_window_appearance(ThemeMode::System, cx);
        cx.window_appearance()
    } else {
        window.appearance()
    };
    crate::features::preferences::legacy_terminal_theme::resolve_legacy_terminal_theme(
        &mut snapshot,
        resolved_appearance,
        cx,
    );
    let appearance_only = appearance_only_update(root.settings_snapshot.as_ref(), &snapshot);
    let runtime = if appearance_only {
        None
    } else {
        let installed_font_families = window.text_system().all_font_names();
        Some(RuntimePreferences::from_snapshot(
            &snapshot,
            &installed_font_families,
        ))
    };
    if let Some(runtime) = runtime.as_ref() {
        root.theme_mode = runtime.theme_mode;
        root.terminal_color_scheme = runtime.terminal_color_scheme;
        root.terminal_metrics = runtime.terminal_metrics.clone();
        root.zoomed_metrics.borrow_mut().clear();
        root.terminal_scrollback = runtime.terminal_scrollback;
        root.cursor_blink_enabled = runtime.cursor_blink_enabled;
        if let Some(notifications) = &root.services.notifications
            && let Err(error) = apply_notification_settings(
                notifications,
                &snapshot,
                root.services.preferences.recovery_state().mode,
            )
        {
            root.status = Some(crate::locale::static_text(error.public_message()).into());
        }
        if let Some(navigation) = root.host_navigation.as_ref() {
            navigation.update(cx, |navigation, cx| {
                navigation.set_interface_density(snapshot.interface_density, cx);
            });
        }
        for files in root.files_pane.iter().chain(root.sftp_panel.iter()) {
            files.update(cx, |files, cx| {
                files.set_interface_density(snapshot.interface_density, cx);
            });
        }
        for files in root.workspace_files.files_panes() {
            files.update(cx, |files, cx| {
                files.set_interface_density(snapshot.interface_density, cx);
            });
        }
    }
    root.settings_snapshot = Some(snapshot.clone());
    root.window_appearance = resolved_appearance;
    cx.set_global(BackgroundMaterialSettings::from_snapshot(&snapshot));
    cx.set_global(ActiveInterfaceDensity(snapshot.interface_density));
    cx.set_interface_zoom(f32::from(snapshot.interface_scale) / 100.);
    crate::theme::set_custom_app_colors(snapshot.custom_app_colors, cx);
    crate::theme::set_interface_font(&snapshot.interface_font, cx);
    apply_app_theme(
        root.theme_mode,
        snapshot.app_color_scheme,
        root.window_appearance,
        cx,
    );
    apply_window_background_appearance(window, ThemeTokens::current(window, cx).materials);
    if let Some(runtime) = runtime {
        let previous_locale = crate::locale::current_language();
        let applied_locale = crate::locale::apply_interface_language(
            runtime.interface_language,
            root.services.system_locale.as_deref().unwrap_or("en-US"),
        );
        if previous_locale != applied_locale {
            refresh_cached_locales(root, window, cx);
        }
        refresh_keyword_rules(root, window, cx);
        root.resize_active_terminal(window, cx);
        root.queue_terminal_palette_update(cx);
    }
    cx.refresh_windows();
    cx.notify();
}

fn refresh_cached_locales(root: &mut RootView, window: &mut Window, cx: &mut Context<RootView>) {
    root.preferences_panel
        .update(cx, |panel, cx| panel.refresh_locale(window, cx));

    for files in root.files_pane.iter().chain(root.sftp_panel.iter()) {
        files.update(cx, |panel, cx| panel.refresh_locale(window, cx));
    }
    for files in root.workspace_files.files_panes() {
        files.update(cx, |panel, cx| panel.refresh_locale(window, cx));
    }
    if let Some(editor) = root.file_editor_workspace.clone() {
        editor.update(cx, |workspace, cx| workspace.refresh_locale(window, cx));
    }
    if let Some(commands) = root.commands_view.clone() {
        commands.update(cx, |view, cx| view.refresh_locale(window, cx));
    }
    if let Some(logs) = root.logs_view.clone() {
        logs.update(cx, |view, cx| view.refresh_locale(window, cx));
    }
    if let Some(connections) = root.connections_panel.clone() {
        connections.update(cx, |panel, cx| panel.refresh_locale(window, cx));
    }
    if let Some(navigation) = root.host_navigation.clone() {
        navigation.update(cx, |panel, cx| panel.refresh_locale(window, cx));
    }

    let operations = root
        .tool_rail_operations_views
        .values()
        .cloned()
        .chain(root.operations_view.clone())
        .collect::<Vec<_>>();
    for view in operations {
        view.update(cx, |panel, cx| panel.refresh_locale(window, cx));
    }

    let terminal_tools = root.workspace_tools.values().cloned().collect::<Vec<_>>();
    for view in terminal_tools {
        view.update(cx, |panel, cx| panel.refresh_locale(window, cx));
    }
}

pub(super) fn apply_window_background_appearance(
    window: &mut Window,
    materials: crate::theme::BackgroundMaterials,
) {
    if window.background_appearance() != materials.window_background {
        window.set_background_appearance(materials.window_background);
    }
}

pub(super) fn sync_window_background_appearance_deferred(
    window: &mut Window,
    materials: crate::theme::BackgroundMaterials,
    cx: &mut Context<RootView>,
) {
    let target = materials.window_background;
    if window.background_appearance() != target {
        window.defer(cx, move |window, _| {
            if window.background_appearance() != target {
                window.set_background_appearance(target);
                window.refresh();
            }
        });
    }
}

pub(crate) fn interface_density_metrics(root: &RootView) -> InterfaceDensityMetrics {
    interface_density_metrics_from_snapshot(root.settings_snapshot.as_ref())
}

pub(super) fn current_interface_density(root: &RootView) -> InterfaceDensity {
    root.settings_snapshot
        .as_ref()
        .map(|snapshot| snapshot.interface_density)
        .unwrap_or(InterfaceDensity::Compact)
}

fn interface_density_metrics_from_snapshot(
    snapshot: Option<&SettingsSnapshot>,
) -> InterfaceDensityMetrics {
    InterfaceDensityMetrics::from_density(
        snapshot
            .map(|settings| settings.interface_density)
            .unwrap_or_default(),
    )
}

pub(super) fn background_settings(root: &RootView) -> Option<TerminalBackgroundSettings> {
    background_settings_from_snapshot(root.settings_snapshot.as_ref())
}

pub(super) fn interaction_policy(root: &RootView) -> Option<TerminalInteractionPolicy> {
    interaction_policy_from_snapshot(root.settings_snapshot.as_ref())
}

pub(super) fn refresh_keyword_rules(
    root: &mut RootView,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let Some(rules) = root
        .settings_snapshot
        .as_ref()
        .map(|snapshot| snapshot.terminal.keyword_highlights.clone())
    else {
        return;
    };
    let theme_mode = root.theme_mode;
    let appearance = window.appearance();
    let tools = root.workspace_tools.values().cloned().collect::<Vec<_>>();
    for tools in tools {
        tools.update(cx, |tools, cx| {
            // The view presents a deduplicated safe error and retains its last valid matcher.
            let _ = tools.update_keyword_rules(rules.clone(), theme_mode, appearance, cx);
        });
    }
}

fn background_settings_from_snapshot(
    snapshot: Option<&SettingsSnapshot>,
) -> Option<TerminalBackgroundSettings> {
    snapshot.map(TerminalBackgroundSettings::from_snapshot)
}

fn interaction_policy_from_snapshot(
    snapshot: Option<&SettingsSnapshot>,
) -> Option<TerminalInteractionPolicy> {
    snapshot.map(TerminalInteractionPolicy::from_snapshot)
}

#[cfg(test)]
#[path = "../../tests/unit/root_preferences.rs"]
mod tests;
