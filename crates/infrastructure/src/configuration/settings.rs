//! Reading and careful writing of settings.toml.

use dustterm_application::preferences::{
    AppColorScheme, BackgroundFit, DesktopNotificationSettings,
    InterfaceDensity, InterfaceLanguage, KeybindingPreference,
    SettingsSnapshot, SftpPerformanceSettings, TerminalSettings, ThemeMode, ToolRailSettings, WindowBackdrop,
    WorkbenchLayoutSettings, settings::{AndroidSettings, CustomAppColors, HostListSettings, ProgramLogSettings, SerialPortSettings, StartupSettings, UpdateSettings, VaultSettings},
};
use serde::{Deserialize, Serialize};
use toml_edit::DocumentMut;

use dustterm_application::{AppError, AppResult};

mod patch;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
struct SettingsDocument {
    theme_mode: ThemeMode,
    interface_density: InterfaceDensity,
    appearance: AppearanceSettings,
    terminal: TerminalSettings,
    keybindings: Vec<KeybindingPreference>,
    /// Raised when a default shortcut changes, so that saved defaults change only once.
    keybinding_defaults: u32,
    desktop_notifications: DesktopNotificationSettings,
    sftp: SftpPerformanceSettings,
    serial_ports: SerialPortSettings,
    android: AndroidSettings,
    host_list: HostListSettings,
    startup: StartupSettings,
    vault: VaultSettings,
    updates: UpdateSettings,
    program_log: ProgramLogSettings,
    tool_rail: ToolRailSettings,
    workbench_layout: WorkbenchLayoutSettings,
}

fn default_interface_scale() -> u16 {
    100
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
struct AppearanceSettings {
    color_scheme: AppColorScheme,
    interface_language: InterfaceLanguage,
    #[serde(default = "default_interface_scale")]
    interface_scale: u16,
    font_family: String,
    background_enabled: bool,
    background_fit: BackgroundFit,
    background_image_path: String,
    background_opacity: u8,
    window_opacity: u8,
    window_backdrop: WindowBackdrop,
    custom_colors: CustomAppColors,
}

impl Default for SettingsDocument {
    fn default() -> Self {
        Self::from_snapshot(SettingsSnapshot::default())
    }
}

impl SettingsDocument {
    fn from_snapshot(settings: SettingsSnapshot) -> Self {
        Self {
            theme_mode: settings.theme_mode,
            interface_density: settings.interface_density,
            appearance: AppearanceSettings {
                color_scheme: settings.app_color_scheme,
                interface_language: settings.interface_language,
                interface_scale: settings.interface_scale,
                font_family: settings.interface_font,
                background_enabled: settings.background_enabled,
                background_fit: settings.background_fit,
                background_image_path: settings.background_image_path,
                background_opacity: settings.background_opacity,
                window_opacity: settings.window_opacity,
                window_backdrop: settings.window_backdrop,
                custom_colors: settings.custom_app_colors,
            },
            terminal: settings.terminal,
            keybindings: settings.keybindings,
            keybinding_defaults: 2,
            desktop_notifications: settings.desktop_notifications,
            sftp: settings.sftp,
            serial_ports: settings.serial_ports,
            android: settings.android,
            host_list: settings.host_list,
            startup: settings.startup,
            vault: settings.vault,
            updates: settings.updates,
            program_log: settings.program_log,
            tool_rail: settings.tool_rail,
            workbench_layout: settings.workbench_layout,
        }
    }

    fn into_snapshot(self) -> SettingsSnapshot {
        SettingsSnapshot {
            theme_mode: self.theme_mode,
            app_color_scheme: self.appearance.color_scheme,
            custom_app_colors: self.appearance.custom_colors,
            interface_language: self.appearance.interface_language,
            interface_density: self.interface_density,
            interface_scale: self.appearance.interface_scale,
            interface_font: self.appearance.font_family,
            background_enabled: self.appearance.background_enabled,
            background_fit: self.appearance.background_fit,
            background_image_path: self.appearance.background_image_path,
            background_opacity: self.appearance.background_opacity,
            window_opacity: self.appearance.window_opacity,
            window_backdrop: self.appearance.window_backdrop,
            terminal: self.terminal,
            keybindings: self.keybindings,
            desktop_notifications: self.desktop_notifications,
            sftp: self.sftp,
            serial_ports: self.serial_ports,
            android: self.android,
            host_list: self.host_list,
            startup: self.startup,
            vault: self.vault,
            updates: self.updates,
            program_log: self.program_log,
            tool_rail: self.tool_rail,
            workbench_layout: self.workbench_layout,
        }
    }
}

pub(super) fn decode_settings(source: &str) -> Result<SettingsSnapshot, toml::de::Error> {
    let document = toml::from_str::<toml::Value>(source)?;
    let legacy_color_scheme_missing = document
        .get("terminal")
        .and_then(toml::Value::as_table)
        .is_some_and(|terminal| {
            !terminal.contains_key("colorScheme")
                && (terminal.contains_key("lightColorScheme")
                    || terminal.contains_key("darkColorScheme"))
        });
    let keybinding_defaults = document
        .get("keybindingDefaults")
        .and_then(toml::Value::as_integer)
        .unwrap_or(0);
    let mut settings = document.try_into::<SettingsDocument>()?.into_snapshot();
    match keybinding_defaults {
        0 => replace_old_clear_shortcut(&mut settings.keybindings, "Ctrl+Shift+K"),
        1 => replace_old_clear_shortcut(&mut settings.keybindings, "Ctrl+X"),
        _ => {}
    }
    settings.terminal.legacy_color_scheme_missing = legacy_color_scheme_missing;
    Ok(settings)
}

/// Every settings file lists all shortcuts, so a new default has to replace the old one there. A
/// shortcut that the user chose stays, and so does the old one when the new one is already taken.
fn replace_old_clear_shortcut(keybindings: &mut [KeybindingPreference], old: &str) {
    const ACTION: &str = "terminal.clearScrollback";
    const NEW: &str = "Ctrl+Shift+X";
    let taken = keybindings.iter().any(|preference| {
        [Some(&preference.binding), Some(&preference.windows_binding), preference.linux_binding.as_ref()]
            .into_iter()
            .flatten()
            .any(|binding| binding.eq_ignore_ascii_case(NEW))
    });
    if taken {
        return;
    }
    if let Some(preference) = keybindings.iter_mut().find(|preference| {
        preference.action == ACTION
            && preference.binding == old
            && preference.windows_binding == old
            && preference.linux_binding.is_none()
    }) {
        preference.binding = NEW.to_owned();
        preference.windows_binding = NEW.to_owned();
    }
}

#[cfg(test)]
mod keybinding_tests {
    use super::*;

    fn clear_shortcut(source: &str) -> String {
        let settings = decode_settings(source).unwrap();
        let mut all = settings.keybindings.into_iter();
        let found = all.find(|preference| preference.action == "terminal.clearScrollback");
        found.unwrap().windows_binding
    }

    fn saved(edit: impl Fn(&mut KeybindingPreference)) -> String {
        let mut settings = SettingsSnapshot::default();
        settings.keybindings.iter_mut().for_each(edit);
        patch_settings_document(None, &settings).unwrap()
    }

    fn set(preference: &mut KeybindingPreference, action: &str, binding: &str) {
        if preference.action == action {
            preference.binding = binding.to_owned();
            preference.windows_binding = binding.to_owned();
        }
    }

    #[test]
    fn the_old_default_changes_once_and_own_choices_stay() {
        let old = saved(|row| set(row, "terminal.clearScrollback", "Ctrl+Shift+K"));
        // Chosen again after the change: it stays.
        assert_eq!(clear_shortcut(&old), "Ctrl+Shift+K");
        let unmarked = |source: &str| source.replace("keybindingDefaults = 2", "");
        assert_ne!(unmarked(&old), old);
        assert_eq!(clear_shortcut(&unmarked(&old)), "Ctrl+Shift+X");

        let second = saved(|row| set(row, "terminal.clearScrollback", "Ctrl+X"));
        let second = second.replace("keybindingDefaults = 2", "keybindingDefaults = 1");
        assert_eq!(clear_shortcut(&second), "Ctrl+Shift+X");

        let own = saved(|row| set(row, "terminal.clearScrollback", "Ctrl+Alt+K"));
        assert_eq!(clear_shortcut(&unmarked(&own)), "Ctrl+Alt+K");

        let taken = saved(|row| {
            set(row, "terminal.clearScrollback", "Ctrl+Shift+K");
            set(row, "terminal.search", "Ctrl+Shift+X");
        });
        assert_eq!(clear_shortcut(&unmarked(&taken)), "Ctrl+Shift+K");
    }
}

pub(super) fn patch_settings_document(
    source: Option<&str>,
    settings: &SettingsSnapshot,
) -> AppResult<String> {
    let mut document = match source {
        Some(source) => source
            .parse::<DocumentMut>()
            .map_err(|error| AppError::configuration_corrupt("Settings").with_source(error))?,
        None => DocumentMut::new(),
    };
    if source.is_none() {
        document["schema_version"] = toml_edit::value(1);
    }
    let original_schemes = document
        .get("terminal")
        .and_then(toml_edit::Item::as_table_like)
        .and_then(|terminal| terminal.get("customColorSchemes"))
        .cloned();
    if settings.terminal.custom_color_scheme_id.is_none()
        && let Some(terminal) = document
            .get_mut("terminal")
            .and_then(toml_edit::Item::as_table_like_mut)
    {
        terminal.remove("customColorSchemeId");
    }
    if settings.tool_rail.bottom.is_empty()
        && let Some(tool_rail) = document
            .get_mut("toolRail")
            .and_then(toml_edit::Item::as_table_like_mut)
    {
        tool_rail.remove("bottom");
    }
    patch::apply_settings_snapshot(&mut document, settings)?;
    if let Some(original) = original_schemes
        && let Some(current) = document
            .get_mut("terminal")
            .and_then(toml_edit::Item::as_table_like_mut)
            .and_then(|terminal| terminal.get_mut("customColorSchemes"))
    {
        preserve_custom_scheme_extensions(&original, current);
    }
    Ok(document.to_string())
}

fn preserve_custom_scheme_extensions(original: &toml_edit::Item, current: &mut toml_edit::Item) {
    use toml_edit::{ArrayOfTables, Item, Value};

    if let (Some(old_rows), Some(new_rows)) = (
        original.as_array_of_tables(),
        current.as_value().and_then(Value::as_array),
    ) {
        if new_rows.is_empty() {
            return;
        }
        let mut merged = ArrayOfTables::new();
        for (index, value) in new_rows.iter().enumerate() {
            let Some(inline) = value.as_inline_table() else {
                return;
            };
            let incoming = inline.clone().into_table();
            let id = incoming.get("id").and_then(Item::as_str);
            let previous = old_rows
                .iter()
                .find(|row| row.get("id").and_then(Item::as_str).map(str::trim) == id);
            let mut row = previous.cloned().unwrap_or_else(|| incoming.clone());
            if previous.is_some() {
                for (key, item) in incoming.iter() {
                    let mut item = item.clone();
                    if let (Some(existing), Some(next)) =
                        (row.get(key).and_then(Item::as_value), item.as_value_mut())
                    {
                        preserve_palette_value(existing, next);
                    }
                    row.insert(key, item);
                }
            }
            let position = old_rows.get(index).and_then(toml_edit::Table::position);
            set_palette_table_position(&mut row, position);
            merged.push(row);
        }
        *current = Item::ArrayOfTables(merged);
        return;
    }

    let (Some(old_rows), Some(new_rows)) = (
        original.as_value().and_then(Value::as_array),
        current.as_value_mut().and_then(Value::as_array_mut),
    ) else {
        return;
    };
    for value in new_rows.iter_mut() {
        let Some(incoming) = value.as_inline_table() else {
            continue;
        };
        let id = incoming.get("id").and_then(Value::as_str);
        let previous = old_rows
            .iter()
            .filter_map(Value::as_inline_table)
            .find(|row| row.get("id").and_then(Value::as_str).map(str::trim) == id);
        let Some(previous) = previous else { continue };
        let mut merged = previous.clone();
        for (key, incoming) in incoming.iter() {
            let mut incoming = incoming.clone();
            if let Some(existing) = merged.get(key) {
                preserve_palette_value(existing, &mut incoming);
            }
            merged.insert(key, incoming);
        }
        *value = Value::InlineTable(merged);
    }
}

fn set_palette_table_position(table: &mut toml_edit::Table, position: Option<isize>) {
    table.set_position(position);
    for (_, item) in table.iter_mut() {
        if let Some(nested) = item.as_table_mut() {
            set_palette_table_position(nested, position);
        } else if let Some(rows) = item.as_array_of_tables_mut() {
            for nested in rows.iter_mut() {
                set_palette_table_position(nested, position);
            }
        }
    }
}

fn preserve_palette_value(existing: &toml_edit::Value, incoming: &mut toml_edit::Value) {
    *incoming.decor_mut() = existing.decor().clone();
    if let (Some(old), Some(new)) = (existing.as_array(), incoming.as_array_mut()) {
        for value in new.iter_mut() {
            if let Some(previous) = old
                .iter()
                .find(|item| item.to_string() == value.to_string())
            {
                *value.decor_mut() = previous.decor().clone();
            }
        }
    }
}

fn serialize_settings_document(settings: &SettingsSnapshot) -> AppResult<DocumentMut> {
    toml_edit::ser::to_document(&SettingsDocument::from_snapshot(settings.clone()))
        .map_err(|error| AppError::configuration_corrupt("Settings").with_source(error))
}

#[cfg(test)]
#[path = "../../tests/unit/configuration_settings_wp1b.rs"]
mod tests;
