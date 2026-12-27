//! Read-only settings and texts of the recovery window.

use std::path::Path;

use dustterm_application::{
    AppError,
    preferences::{InterfaceLanguage, ThemeMode},
};

use crate::recovery_support::{
    MAX_RECOVERY_READ_BYTES, is_plain_directory, read_bounded_regular_file,
};

#[derive(Clone, Copy, Default)]
pub(crate) struct RecoveryPreferences {
    pub(crate) theme_mode: Option<ThemeMode>,
    pub(crate) language: Option<InterfaceLanguage>,
}

pub(crate) fn read_recovery_preferences(root: &Path) -> RecoveryPreferences {
    if !is_plain_directory(root) || std::fs::read_dir(root).is_err() {
        return RecoveryPreferences::default();
    }
    let Some(bytes) =
        read_bounded_regular_file(&root.join("settings.toml"), MAX_RECOVERY_READ_BYTES)
    else {
        return RecoveryPreferences::default();
    };
    let Ok(source) = String::from_utf8(bytes) else {
        return RecoveryPreferences::default();
    };
    parse_recovery_preferences(&source)
}

fn parse_recovery_preferences(source: &str) -> RecoveryPreferences {
    let mut preferences = RecoveryPreferences::default();
    let mut theme_conflict = false;
    let mut language_conflict = false;
    let mut section = String::new();
    for raw_line in source.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = normalize_preference_key(&line[1..line.len() - 1]);
            continue;
        }
        let Some((key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let key = normalize_preference_key(key);
        let value = parse_preference_string(raw_value);
        match (section.as_str(), key.as_str()) {
            ("", "thememode" | "preferredthememode") => merge_preference(
                &mut preferences.theme_mode,
                &mut theme_conflict,
                value.as_deref().and_then(parse_theme_mode),
            ),
            ("", "interfacelanguage" | "preferredlanguage")
            | ("appearance", "interfacelanguage" | "preferredlanguage") => merge_preference(
                &mut preferences.language,
                &mut language_conflict,
                value.as_deref().and_then(parse_interface_language),
            ),
            _ => {}
        }
    }
    preferences
}

fn normalize_preference_key(key: &str) -> String {
    key.trim()
        .trim_matches('"')
        .trim_matches('\'')
        .to_ascii_lowercase()
        .replace(['_', '-'], "")
}

fn parse_preference_string(raw: &str) -> Option<String> {
    let raw = raw.split('#').next().unwrap_or(raw).trim();
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        Some(raw[1..raw.len() - 1].to_owned())
    } else {
        None
    }
}

fn parse_theme_mode(value: &str) -> Option<ThemeMode> {
    match value.to_ascii_lowercase().as_str() {
        "dark" => Some(ThemeMode::Dark),
        "light" => Some(ThemeMode::Light),
        "system" => Some(ThemeMode::System),
        _ => None,
    }
}

fn parse_interface_language(value: &str) -> Option<InterfaceLanguage> {
    match normalize_preference_key(value).as_str() {
        "system" => Some(InterfaceLanguage::System),
        "zh" | "zhcn" => Some(InterfaceLanguage::System),
        "en" | "enus" => Some(InterfaceLanguage::EnUs),
        "pl" | "plpl" => Some(InterfaceLanguage::PlPl),
        _ => None,
    }
}

fn merge_preference<T: PartialEq>(slot: &mut Option<T>, conflict: &mut bool, candidate: Option<T>) {
    if *conflict {
        return;
    }
    let Some(candidate) = candidate else {
        return;
    };
    match slot.as_ref() {
        None => *slot = Some(candidate),
        Some(current) if *current == candidate => {}
        _ => {
            *slot = None;
            *conflict = true;
        }
    }
}

pub(crate) fn localized_recovery_text(en_us: &str, language: Option<InterfaceLanguage>) -> String {
    match language {
        Some(InterfaceLanguage::EnUs) => en_us.to_owned(),
        Some(InterfaceLanguage::PlPl) => dustterm_ui::locale::polish(en_us),
        Some(InterfaceLanguage::System) => system_recovery_text(en_us),
        None => {
            let current_locale = gpui_kit::component::locale();
            if &*current_locale == "en" {
                system_recovery_text(en_us)
            } else {
                dustterm_ui::locale::text(en_us).to_string()
            }
        }
    }
}

fn system_recovery_text(en_us: &str) -> String {
    let locale = sys_locale::get_locale().unwrap_or_default();
    match dustterm_ui::locale::language_from_locale(&locale) {
        dustterm_ui::locale::UiLanguage::EnUs => en_us.to_owned(),
        dustterm_ui::locale::UiLanguage::PlPl => dustterm_ui::locale::polish(en_us),
    }
}

/// Known errors get a clearer text for the recovery screen; others are described by their code.
pub(crate) fn localized_app_error(error: &AppError, language: Option<InterfaceLanguage>) -> String {
    let english = match error.public_message() {
        "Data folder needs confirmation" => "The data folder needs confirmation.",
        "Another Dustterm instance is using this data folder; switch to that instance first" => {
            "Another Dustterm instance is using this data folder. Switch to that instance first."
        }
        "Could not restore the single-instance listener" => "Could not restore the single-instance listener.",
        "The single-instance identity of the isolated workspace could not be calculated" => {
            "Could not calculate the isolated workspace's single-instance identity."
        }
        "This recovery action does not need a background migration" => {
            "This recovery action does not require a background migration."
        }
        "The old workbench log still holds the data root; finish the cleanup and try again" => {
            "The old Workbench log still holds this data folder. Finish cleanup before retrying."
        }
        "The recovery background task ended unexpectedly" => "The recovery background task stopped unexpectedly.",
        "Could not open the workbench window" => "Could not open the Dustterm Workbench window.",
        "Could not initialize the workbench log" => "Could not initialize Workbench logging.",
        "The desktop log state is unavailable" => "The desktop logging state is unavailable.",
        "The data migration precheck found blockers" => {
            "The data folder has a migration blocker that needs recovery."
        }
        "Another process is using the data root; a full backup cannot run" => {
            "Another process is using the data folder, so the full-folder backup was not started."
        }
        _ => match error.public_code() {
            dustterm_application::PublicErrorCode::Conflict => {
                "The data folder is locked or needs recovery. Retry after closing other Dustterm instances, or choose a new folder."
            }
            dustterm_application::PublicErrorCode::Timeout => {
                "The recovery operation timed out. Retry or choose a new folder."
            }
            dustterm_application::PublicErrorCode::Cancelled => {
                "The recovery operation was cancelled. No further action was taken."
            }
            _ => {
                "Dustterm could not complete the recovery operation. Retry or choose a new folder."
            }
        },
    };
    localized_recovery_text(english, language)
}
