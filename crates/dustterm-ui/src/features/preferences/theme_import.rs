//! Reads iTerm2 and Dustterm colour files, with limits.

use std::path::Path;

use dustterm_application::{
    AppError, AppResult,
    preferences::{MAX_THEME_IMPORT_BYTES, settings::CustomTerminalColorScheme},
};

#[path = "theme_import_toml.rs"]
mod toml;
#[path = "theme_import_xml.rs"]
mod xml;

const MAX_XML_DEPTH: usize = 32;
const MAX_XML_NODES: usize = 8192;
const INVALID_XML: &str = "The theme XML is invalid or contains unsupported content";
const INVALID_TOML: &str = "The theme TOML is invalid or contains unsupported fields";
const INVALID_COLORS: &str = "A theme needs foreground, background, cursor and all 16 valid colors";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ParsedTheme {
    name: String,
    foreground: String,
    background: String,
    cursor: String,
    ansi: [String; 16],
}

impl ParsedTheme {
    pub(super) fn into_scheme(self, id: String) -> CustomTerminalColorScheme {
        CustomTerminalColorScheme {
            id,
            name: self.name,
            foreground: self.foreground,
            background: self.background,
            cursor: self.cursor,
            ansi: self.ansi,
        }
    }
}

pub(super) fn validate_theme_path(path: &Path) -> AppResult<(&'static str, String)> {
    let suffix = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("");
    let extension = ["itermcolors", "toml"]
        .into_iter()
        .find(|format| suffix.eq_ignore_ascii_case(format))
        .ok_or_else(|| AppError::invalid("Choose an .itermcolors or .toml theme file"))?;
    let name = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("Imported theme");
    Ok((extension, name.to_owned()))
}

pub(super) fn parse_theme(
    extension: &str,
    bytes: &[u8],
    fallback_name: &str,
) -> AppResult<ParsedTheme> {
    if bytes.len() > MAX_THEME_IMPORT_BYTES {
        return Err(AppError::invalid("The theme file cannot exceed 256 KiB"));
    }
    let source = std::str::from_utf8(bytes)
        .map_err(|_| AppError::invalid("The theme file must be UTF-8 encoded"))?
        .trim_start_matches('\u{feff}');
    if extension.eq_ignore_ascii_case("itermcolors") {
        xml::parse_itermcolors(source, fallback_name)
    } else if extension.eq_ignore_ascii_case("toml") {
        toml::parse_toml(source, fallback_name)
    } else {
        Err(AppError::invalid("Choose an .itermcolors or .toml theme file"))
    }
}

fn theme_name(name: &str) -> AppResult<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err(AppError::invalid("The theme name must be 1 to 128 visible characters"));
    }
    Ok(name.to_owned())
}

fn color(value: &str) -> AppResult<String> {
    if value.len() != 7
        || !value.starts_with('#')
        || !value.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
    {
        return Err(AppError::invalid(INVALID_COLORS));
    }
    Ok(value.to_ascii_uppercase())
}

#[cfg(test)]
#[path = "../../../tests/unit/theme_import_tests.rs"]
mod tests;
