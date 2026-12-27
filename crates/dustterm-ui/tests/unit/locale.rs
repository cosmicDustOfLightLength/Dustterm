
use dustterm_application::preferences::InterfaceLanguage;

use super::{UiLanguage, has_text, is_text, resolve_language};

#[test]
fn explicit_language_overrides_system_locale() {
    assert_eq!(
        resolve_language(InterfaceLanguage::EnUs, "pl-PL"),
        UiLanguage::EnUs
    );
}

/// Every system language other than Polish gets English.
#[test]
fn system_language_uses_platform_locale_prefix() {
    assert_eq!(
        resolve_language(InterfaceLanguage::System, "zh-Hans-CN"),
        UiLanguage::EnUs
    );
    assert_eq!(
        resolve_language(InterfaceLanguage::System, "en-GB"),
        UiLanguage::EnUs
    );
}

/// Polish systems get the Polish interface without any setting.
#[test]
fn polish_is_detected_from_the_system_locale() {
    for locale in ["pl", "pl-PL", "pl_PL.UTF-8", "PL-pl"] {
        assert_eq!(
            resolve_language(InterfaceLanguage::System, locale),
            UiLanguage::PlPl
        );
    }
    assert_eq!(
        resolve_language(InterfaceLanguage::PlPl, "en-US"),
        UiLanguage::PlPl
    );
}

/// A status is recognised by its English text, whatever language it is shown in.
#[test]
fn fixed_texts_match_their_english_source() {
    assert!(is_text("Cancelled", &["Cancelled"]));
    assert!(!is_text("Cancelled later", &["Cancelled"]));
    assert!(has_text("3 items · Not queued", &["Not queued"]));
    assert!(!has_text("Done", &["Not queued"]));
}

fn polish_rows() -> Vec<(&'static str, &'static str)> {
    include_str!("../../locales/pl.tsv")
        .lines()
        .filter(|line| !line.starts_with("# "))
        .filter_map(|line| line.split_once('\t'))
        .collect()
}

/// A lost placeholder would hide a host name or a number from the user.
#[test]
fn polish_texts_keep_all_placeholders() {
    for (english, polish) in polish_rows() {
        if !polish.is_empty() {
            assert_eq!(
                english.matches('{').count(),
                polish.matches('{').count(),
                "{english}"
            );
        }
    }
}

/// Finds texts that were added to the interface and forgotten in the Polish file.
#[test]
fn every_interface_text_is_listed_in_the_polish_file() {
    let listed: std::collections::HashSet<_> =
        polish_rows().into_iter().map(|(english, _)| english).collect();
    let literal = regex::Regex::new(r#"\btext\(\s*"([^"\\]* [^"\\]*)""#).unwrap();
    let mut folders = vec![std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"))];
    let mut missing = Vec::new();
    while let Some(folder) = folders.pop() {
        for item in std::fs::read_dir(folder).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                for found in literal.captures_iter(&source) {
                    let text = found.get(1).unwrap().as_str();
                    if !text.trim().is_empty() && !listed.contains(text) && text != "; " {
                        missing.push(text.to_owned());
                    }
                }
            }
        }
    }
    assert!(missing.is_empty(), "{missing:#?}");
}

/// Copy and Paste in text fields come from the component library, which has no Polish of its own.
#[test]
fn the_component_library_speaks_polish() {
    let texts = gpui_kit::component::_rust_i18n_backend();
    assert_eq!(texts.translate("pl", "Input.Copy").as_deref(), Some("Kopiuj"));
}
