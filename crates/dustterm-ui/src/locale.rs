//! English and Polish interface texts; every window uses the GPUI Kit locale.

#[path = "locale_pl.rs"]
mod pl;

use gpui_kit::SharedString;
use dustterm_application::preferences::InterfaceLanguage;

/// Language of the interface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UiLanguage {
    EnUs,
    PlPl,
}

/// Applies the setting, or the system language when it is set to follow the system.
pub fn apply_interface_language(preference: InterfaceLanguage, system_locale: &str) -> UiLanguage {
    let language = resolve_language(preference, system_locale);
    let locale = match language {
        UiLanguage::EnUs => "en-US",
        UiLanguage::PlPl => "pl",
    };
    gpui_kit::component::set_locale(locale);
    language
}

/// Reads the current language from the Kit.
pub fn current_language() -> UiLanguage {
    let locale = gpui_kit::component::locale();
    language_from_locale(&locale)
}

/// Returns an English text in the current language.
pub fn text(en_us: impl Into<SharedString>) -> SharedString {
    match current_language() {
        UiLanguage::EnUs => en_us.into(),
        UiLanguage::PlPl => pl::translate(en_us.into()),
    }
}

/// Same choice for callers that must return a `'static` text.
pub fn static_text(en_us: &'static str) -> &'static str {
    match current_language() {
        UiLanguage::EnUs => en_us,
        UiLanguage::PlPl => pl::translate_static(en_us),
    }
}

/// The English source of a text that may be shown in the current language already.
pub fn english(shown: &str) -> String {
    match current_language() {
        UiLanguage::EnUs => shown.to_owned(),
        UiLanguage::PlPl => pl::english(shown).unwrap_or_else(|| shown.to_owned()),
    }
}

/// Whether `shown` is one of these fixed texts, in English or as shown in the current language.
pub fn is_text(shown: &str, en_us: &[&'static str]) -> bool {
    en_us
        .iter()
        .any(|text| shown == *text || shown == static_text(text))
}

/// Whether `shown` contains one of these fixed texts, in English or in the current language.
pub fn has_text(shown: &str, en_us: &[&'static str]) -> bool {
    en_us
        .iter()
        .any(|text| shown.contains(text) || shown.contains(static_text(text)))
}

/// Picks the interface language for a system locale such as `pl-PL` or `pl_PL.UTF-8`.
pub fn language_from_locale(locale: &str) -> UiLanguage {
    let locale = locale.trim().to_ascii_lowercase();
    match locale.split(['-', '_', '.', '@']).next() {
        Some("pl") => UiLanguage::PlPl,
        _ => UiLanguage::EnUs,
    }
}

/// Polish text for an English source text, for screens shown before the UI language is set.
pub fn polish(en_us: &str) -> String {
    pl::translate(en_us.to_owned().into()).to_string()
}

/// English source of a Polish text, whatever the current language is.
#[cfg(test)]
pub fn source_of_polish(shown: &str) -> Option<String> {
    pl::english(shown)
}

/// Resolves the setting and the system language to English or Polish.
fn resolve_language(preference: InterfaceLanguage, system_locale: &str) -> UiLanguage {
    match preference {
        InterfaceLanguage::EnUs => UiLanguage::EnUs,
        InterfaceLanguage::PlPl => UiLanguage::PlPl,
        InterfaceLanguage::System => language_from_locale(system_locale),
    }
}

#[cfg(test)]
#[path = "../tests/unit/locale.rs"]
mod tests;
