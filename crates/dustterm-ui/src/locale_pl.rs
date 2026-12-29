//! Polish interface texts, looked up by their English source text.
//!
//! The table lives in `locales/pl.tsv`; texts without a translation stay in English.

#[cfg(not(feature = "hot-reload"))]
use std::cell::RefCell;
use std::{collections::HashMap, sync::LazyLock};

use gpui_kit::SharedString;

const SOURCE: &str = include_str!("../locales/pl.tsv");
/// Formatted texts change constantly (counters, times), so the cache is bounded.
#[cfg(not(feature = "hot-reload"))]
const MAX_CACHED: usize = 2048;

struct Table {
    exact: HashMap<&'static str, &'static str>,
    patterns: Vec<Pattern>,
}

/// A formatted text: literal parts with one free value between each pair.
struct Pattern {
    source: Vec<&'static str>,
    target: Vec<&'static str>,
    /// Values that are English words of the program itself, such as "expanded". The Polish text
    /// marks them with a placeholder name ending in `_en`; names from the user are never touched.
    words: Vec<bool>,
}

/// The translations built into the program.
#[cfg(not(feature = "hot-reload"))]
fn table() -> &'static Table {
    static TABLE: LazyLock<Table> = LazyLock::new(|| parse(SOURCE));
    &TABLE
}

/// During development the file is read again whenever it is saved.
#[cfg(feature = "hot-reload")]
fn table() -> &'static Table {
    use std::{sync::Mutex, time::SystemTime};

    static CURRENT: LazyLock<Mutex<(Option<SystemTime>, &'static Table)>> =
        LazyLock::new(|| Mutex::new((None, Box::leak(Box::new(parse(SOURCE))))));
    const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/locales/pl.tsv");

    let mut current = CURRENT.lock().unwrap_or_else(|error| error.into_inner());
    let saved = std::fs::metadata(FILE).and_then(|data| data.modified()).ok();
    if saved != current.0
        && let Ok(source) = std::fs::read_to_string(FILE)
    {
        // Texts already on screen may point into the old table, so it is never freed.
        *current = (saved, Box::leak(Box::new(parse(Box::leak(source.into_boxed_str())))));
    }
    current.1
}

#[cfg(not(feature = "hot-reload"))]
thread_local! {
    static CACHE: RefCell<HashMap<SharedString, SharedString>> = RefCell::new(HashMap::new());
}

/// Translates a finished English text, or returns it unchanged.
pub(super) fn translate(english: SharedString) -> SharedString {
    if let Some(polish) = table().exact.get(english.as_ref()) {
        return if polish.is_empty() {
            english
        } else {
            SharedString::from(*polish)
        };
    }
    #[cfg(feature = "hot-reload")]
    return translate_formatted(&english).map_or(english, SharedString::from);
    #[cfg(not(feature = "hot-reload"))]
    CACHE.with_borrow_mut(|cache| {
        if let Some(found) = cache.get(&english) {
            return found.clone();
        }
        let translated = translate_formatted(&english)
            .map(SharedString::from)
            .unwrap_or_else(|| english.clone());
        if cache.len() >= MAX_CACHED {
            cache.clear();
        }
        cache.insert(english, translated.clone());
        translated
    })
}

/// Translates a fixed text for callers that need a `'static` result.
pub(super) fn translate_static(english: &'static str) -> &'static str {
    match table().exact.get(english) {
        Some(polish) if !polish.is_empty() => polish,
        _ => english,
    }
}

fn translate_formatted(english: &str) -> Option<String> {
    let (pattern, values) = table()
        .patterns
        .iter()
        .find_map(|pattern| capture(&pattern.source, english).map(|values| (pattern, values)))?;
    if pattern.target.len() != pattern.source.len() {
        return None;
    }
    let mut result = String::from(pattern.target[0]);
    for ((value, literal), word) in values.iter().zip(&pattern.target[1..]).zip(&pattern.words) {
        if *word {
            result.push_str(&translate_word(value));
        } else {
            result.push_str(value);
        }
        result.push_str(literal);
    }
    Some(result)
}

/// Finds the English source of a shown Polish text; `None` when it is not in the table.
pub(super) fn english(polish: &str) -> Option<String> {
    let table = table();
    // Several sources may share one translation; always pick the same one.
    let exact = table
        .exact
        .iter()
        .filter(|(_, shown)| **shown == polish)
        .map(|(english, _)| *english)
        .min();
    if let Some(english) = exact {
        return Some(english.to_owned());
    }
    let (pattern, values) = table
        .patterns
        .iter()
        .filter(|pattern| pattern.target.len() == pattern.source.len())
        .filter_map(|pattern| Some((pattern, capture(&pattern.target, polish)?)))
        .max_by_key(|(pattern, _)| pattern.target.iter().map(|part| part.len()).sum::<usize>())?;
    let mut result = String::from(pattern.source[0]);
    for (value, literal) in values.iter().zip(&pattern.source[1..]) {
        result.push_str(value);
        result.push_str(literal);
    }
    Some(result)
}

fn translate_word(english: &str) -> String {
    match table().exact.get(english) {
        Some(polish) if !polish.is_empty() => (*polish).to_owned(),
        _ => translate_formatted(english).unwrap_or_else(|| english.to_owned()),
    }
}

/// Splits `text` along the literal parts and returns the values between them.
fn capture<'a>(literals: &[&str], text: &'a str) -> Option<Vec<&'a str>> {
    let (first, rest) = literals.split_first()?;
    let (last, middle) = rest.split_last()?;
    let mut remaining = text.strip_prefix(first)?.strip_suffix(last)?;
    let mut values = Vec::with_capacity(rest.len());
    for literal in middle {
        // Two adjacent values cannot be told apart; leave such a text in English.
        if literal.is_empty() {
            return None;
        }
        let (value, after) = remaining.split_once(literal)?;
        values.push(value);
        remaining = after;
    }
    values.push(remaining);
    Some(values)
}

fn parse(source: &'static str) -> Table {
    let mut exact = HashMap::new();
    let mut patterns = Vec::new();
    for line in source.lines() {
        if line.starts_with('#') {
            continue;
        }
        let Some((english, polish)) = line.split_once('\t') else {
            continue;
        };
        let (english, polish) = (unescape(english), unescape(polish));
        let literals = split_placeholders(english);
        if literals.len() == 1 {
            exact.insert(english, polish);
            continue;
        }
        // A pattern with almost no fixed text would match unrelated messages.
        let letters = literals
            .iter()
            .flat_map(|literal| literal.chars())
            .filter(|character| character.is_alphabetic())
            .count();
        if letters >= 3 {
            let target = if polish.is_empty() {
                Vec::new()
            } else {
                split_placeholders(polish)
            };
            patterns.push(Pattern {
                source: literals,
                target,
                words: placeholder_names(polish)
                    .map(|name| name.ends_with("_en"))
                    .collect(),
            });
        }
    }
    // The most specific pattern wins.
    patterns.sort_by_key(|pattern| {
        std::cmp::Reverse(pattern.source.iter().map(|part| part.len()).sum::<usize>())
    });
    Table { exact, patterns }
}

fn unescape(value: &'static str) -> &'static str {
    if !value.contains('\\') {
        return value;
    }
    let mut result = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        match (character, character == '\\') {
            (_, true) => match characters.next() {
                Some('n') => result.push('\n'),
                Some('t') => result.push('\t'),
                Some(other) => result.push(other),
                None => result.push('\\'),
            },
            (other, false) => result.push(other),
        }
    }
    // Parsed once for the lifetime of the process.
    Box::leak(result.into_boxed_str())
}

fn placeholder_names(value: &str) -> impl Iterator<Item = &str> {
    value
        .split('{')
        .skip(1)
        .filter_map(|part| part.split_once('}').map(|(name, _)| name))
}

/// Returns the literal parts around every `{placeholder}`.
fn split_placeholders(value: &'static str) -> Vec<&'static str> {
    let mut parts = Vec::new();
    let mut rest = value;
    while let Some(open) = rest.find('{') {
        let Some(length) = rest[open..].find('}') else {
            break;
        };
        parts.push(&rest[..open]);
        rest = &rest[open + length + 1..];
    }
    parts.push(rest);
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pl(text: &str) -> String {
        translate(SharedString::from(text.to_owned())).to_string()
    }

    #[test]
    fn translates_fixed_and_formatted_texts() {
        assert_eq!(pl("Settings"), "Ustawienia");
        assert_eq!(pl("Delete host “nas”?"), "Usunąć host „nas”?");
        assert_eq!(pl("Deleted 2/5 items."), "Usunięto elementy: 2/5.");
        assert_eq!(translate_static("Save"), "Zapisz");
    }

    /// Program words inside a sentence are translated, names given by the user are not.
    #[test]
    fn only_program_words_are_translated_inside_a_sentence() {
        assert_eq!(
            pl("Group: Settings, 3 items, expanded. Press Enter or Space to collapse."),
            "Grupa: Settings, elementy: 3, rozwinięta. Naciśnij Enter lub spację, aby zwinąć."
        );
    }

    #[test]
    fn the_source_of_a_shown_text_is_found() {
        for source in ["Resolving the credential failed", "Deleted 2/5 items."] {
            let shown = pl(source);
            assert_ne!(shown, source);
            assert_eq!(english(&shown).as_deref(), Some(source));
        }
        assert_eq!(english("Zupełnie nieznane zdanie"), None);
    }

    #[test]
    fn unknown_text_stays_english() {
        assert_eq!(
            pl("Completely unknown sentence"),
            "Completely unknown sentence"
        );
        assert_eq!(pl(""), "");
    }

    /// A translation that drops or adds a value would show wrong data.
    #[test]
    fn placeholders_match_between_languages() {
        for line in SOURCE.lines().filter(|line| !line.starts_with('#')) {
            let (english, polish) = line.split_once('\t').expect("tab-separated line");
            if !polish.is_empty() {
                assert_eq!(
                    split_placeholders(english).len(),
                    split_placeholders(polish).len(),
                    "{english}"
                );
            }
        }
    }
}
