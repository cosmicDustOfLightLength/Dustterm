
use super::{
    PreferencesSection, matches_navigation_query, matching_navigation_targets, navigation_targets,
    resolve_navigation_search_selection,
};

#[test]
fn navigation_search_matches_bilingual_and_multiword_queries() {
    let keywords = "terminal font size";

    assert!(matches_navigation_query(keywords, "size"));
    assert!(matches_navigation_query(keywords, "terminal"));
    assert!(matches_navigation_query(keywords, "font size"));
    assert!(!matches_navigation_query(keywords, "vault"));
}

#[test]
fn navigation_exposes_profile_and_existing_pages_in_order() {
    let pages = navigation_targets(None)
        .into_iter()
        .filter(|target| target.category)
        .map(|target| target.id)
        .collect::<Vec<_>>();

    assert_eq!(
        pages,
        [
            "appearance",
            "toolbar",
            "terminal",
            "profiles",
            "keywords",
            "suggestions",
            "sftp",
            "serial",
            "android",
            "data",
            "desktop",
            "shortcuts",
            "about",
        ]
    );
}

#[test]
fn main_search_targets_cover_each_settings_page() {
    let targets = navigation_targets(None);
    let entries = targets
        .iter()
        .filter(|target| !target.category)
        .collect::<Vec<_>>();

    assert_eq!(entries.len(), 19);
    for (id, section) in [
        (
            "settings-interface-appearance-panel",
            PreferencesSection::Appearance,
        ),
        (
            "settings-interface-basics-panel",
            PreferencesSection::Appearance,
        ),
        ("settings-background-panel", PreferencesSection::Appearance),
        ("settings-toolbar-panel", PreferencesSection::Toolbar),
        (
            "settings-terminal-theme-panel",
            PreferencesSection::Terminal,
        ),
        ("settings-terminal-font-panel", PreferencesSection::Terminal),
        (
            "settings-terminal-interaction-panel",
            PreferencesSection::Terminal,
        ),
        (
            "settings-terminal-cursor-panel",
            PreferencesSection::Terminal,
        ),
        ("settings-profiles-panel", PreferencesSection::Profiles),
        (
            "settings-keyword-highlights-panel",
            PreferencesSection::KeywordHighlights,
        ),
        (
            "settings-command-suggestions-policy-panel",
            PreferencesSection::CommandSuggestions,
        ),
        (
            "settings-command-suggestions-providers-panel",
            PreferencesSection::CommandSuggestions,
        ),
        ("settings-sftp-panel", PreferencesSection::Sftp),
        (
            "settings-serial-ports-panel",
            PreferencesSection::SerialPorts,
        ),
        ("settings-data-panel", PreferencesSection::DataAndKey),
        ("settings-desktop-panel", PreferencesSection::Desktop),
        ("settings-keybindings-panel", PreferencesSection::Shortcuts),
        ("settings-about-panel", PreferencesSection::About),
    ] {
        let target = entries
            .iter()
            .find(|target| target.id == id)
            .unwrap_or_else(|| panic!("missing main search target {id}"));
        assert_eq!(target.section, section, "{id}");
        assert!(!target.description.is_empty(), "{id}");
    }
}

#[test]
fn search_filters_pages_and_caps_results_at_eight() {
    let results = matching_navigation_targets(None, "a");

    assert!(results.len() <= 8);
    assert!(!results.is_empty());
    assert!(results.iter().all(|target| !target.category));

    let sftp = matching_navigation_targets(None, "SFTP");
    assert_eq!(sftp.len(), 1);
    assert_eq!(sftp[0].id, "settings-sftp-panel");
    assert_eq!(sftp[0].section, PreferencesSection::Sftp);
}

#[test]
fn app_palette_search_finds_the_application_appearance() {
    for query in [
        "App color scheme",
        "JetBrains",
        "Fleet",
        "VS Code",
        "vscode",
        "app color scheme",
    ] {
        let results = matching_navigation_targets(None, query);
        assert!(
            results.iter().any(|target| {
                target.id == "settings-interface-appearance-panel"
                    && target.section == PreferencesSection::Appearance
            }),
            "{query}"
        );
    }
}

#[test]
fn about_search_stays_inside_the_settings_pages() {
    for (query, expected_id, section) in [
        ("about", "settings-about-panel", PreferencesSection::About),
        ("version", "settings-about-panel", PreferencesSection::About),
    ] {
        let results = matching_navigation_targets(None, query);
        assert!(
            results.iter().any(|target| target.id == expected_id),
            "{query}"
        );

        let selection =
            resolve_navigation_search_selection(query, PreferencesSection::Appearance, None, None);
        assert!(selection.has_matches, "{query}");
        assert_eq!(selection.section, section, "{query}");
        assert_eq!(
            selection.selected_target.as_deref(),
            Some(expected_id),
            "{query}"
        );
    }
}

#[test]
fn terminal_close_confirmation_search_locates_interaction_panel() {
    for query in [
        "Close",
        "Close dialog",
        "Close dialog",
        "close",
        "confirm",
        "dialog",
    ] {
        let selection =
            resolve_navigation_search_selection(query, PreferencesSection::Appearance, None, None);
        assert!(selection.has_matches, "{query}");
        assert_eq!(selection.section, PreferencesSection::Terminal, "{query}");
        assert_eq!(
            selection.selected_target.as_deref(),
            Some("settings-terminal-interaction-panel"),
            "{query}"
        );
        assert_eq!(selection.scroll_index, Some(1), "{query}");
    }
}

#[test]
fn field_search_projects_the_selected_page_and_scroll_target() {
    let selection =
        resolve_navigation_search_selection("background", PreferencesSection::Terminal, None, None);

    assert!(selection.has_matches);
    assert_eq!(selection.section, PreferencesSection::Appearance);
    assert_eq!(
        selection.selected_target.as_deref(),
        Some("settings-background-panel")
    );
    assert_eq!(selection.scroll_index, Some(1));
}

#[test]
fn clearing_search_restores_page_navigation_with_profiles() {
    let categories = matching_navigation_targets(None, "")
        .into_iter()
        .filter(|target| target.category)
        .collect::<Vec<_>>();
    assert_eq!(categories.len(), 13);
    assert_eq!(
        categories
            .iter()
            .filter(|target| target.id == "profiles")
            .count(),
        1
    );
    assert_eq!(
        categories
            .iter()
            .filter(|target| target.id == "toolbar")
            .count(),
        1
    );

    let cleared = resolve_navigation_search_selection(
        "",
        PreferencesSection::Terminal,
        Some("settings-terminal-font-panel"),
        None,
    );
    assert!(cleared.has_matches);
    assert_eq!(cleared.section, PreferencesSection::Terminal);
    assert_eq!(cleared.selected_target, None);
}

#[test]
fn toolbar_search_locates_the_toolbar_settings_page() {
    for query in ["Toolbar", "toolbar", "Floating"] {
        let selection =
            resolve_navigation_search_selection(query, PreferencesSection::Appearance, None, None);
        assert!(selection.has_matches, "{query}");
        assert_eq!(selection.section, PreferencesSection::Toolbar, "{query}");
        assert_eq!(
            selection.selected_target.as_deref(),
            Some("settings-toolbar-panel"),
            "{query}"
        );
    }
}
