//! Settings, profiles and keyboard shortcuts pages.

pub(crate) mod color_picker;
mod draft;
pub(crate) mod layout;
pub(crate) mod legacy_terminal_theme;
mod panel;
mod render;
mod render_app_palette;
mod render_command_suggestions;
mod render_data_and_key;
mod render_desktop_about;
mod render_interface_font;
mod render_keyword_highlights;
mod render_profiles;
mod render_save_recovery;
mod render_settings;
mod render_android;
mod render_serial_ports;
mod render_sftp;
mod render_terminal;
mod validation;

#[cfg(test)]
#[path = "../../../tests/unit/preferences_settings_ui.rs"]
mod settings_ui_tests;

pub use draft::{CloseRequest, ConfigDraft, DraftSnapshot, DraftStatus, DraftTransitionError};
pub use dustterm_application::preferences::{
    BackgroundFit, InterfaceDensity, InterfaceLanguage, KeybindingScope, ProfileDraft,
    ProfileRevision, TerminalColorScheme, TerminalCursorStyle, TerminalSettings, ThemeMode,
    WindowBackdrop,
};
pub(crate) use panel::PreferencesPanelServices;
pub use panel::{PreferencesEvent, PreferencesPanel};
pub use validation::{
    KeybindingDraft, KeyboardPlatform, ProfileIssue, ProfileIssueKind, SettingsDraft,
    SettingsIssue, SettingsIssueKind, validate_profile, validate_settings,
};

#[cfg(test)]
#[path = "../../../tests/unit/preferences_draft.rs"]
mod tests;
