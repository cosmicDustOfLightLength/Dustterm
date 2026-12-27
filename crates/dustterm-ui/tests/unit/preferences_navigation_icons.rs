
use std::collections::BTreeSet;

use gpui_kit::{
    AssetSource as _,
    assets::{AllAssets, IconName},
};

use super::{PreferencesSection, navigation_targets, preferences_section_icon};

#[test]
fn settings_navigation_categories_have_distinct_semantic_icons_and_bundled_svg_assets() {
    let categories: Vec<_> = navigation_targets(None)
        .into_iter()
        .filter(|target| target.category)
        .collect();
    assert!(!categories.is_empty());

    let mut seen = BTreeSet::new();
    for target in &categories {
        assert_eq!(
            target.icon,
            preferences_section_icon(target.section),
            "navigation target icon drifted for {:?}",
            target.section
        );
        assert!(
            seen.insert(target.icon.path().to_string()),
            "duplicate settings category icon for {:?}: {}",
            target.section,
            target.icon.path()
        );
        let loaded = AllAssets
            .load(&target.icon.path())
            .expect("asset source should load bundled lucide icon");
        assert!(
            loaded.is_some_and(|bytes| !bytes.is_empty()),
            "bundled SVG missing for {:?}: {}",
            target.section,
            target.icon.path()
        );
    }

    assert_eq!(
        preferences_section_icon(PreferencesSection::Profiles),
        crate::features::connections::host_icons::local_host_icon_name()
    );
    assert_eq!(
        preferences_section_icon(PreferencesSection::Appearance),
        IconName::Palette
    );
    assert_eq!(
        preferences_section_icon(PreferencesSection::CommandSuggestions),
        IconName::Sparkles
    );
    assert_eq!(
        preferences_section_icon(PreferencesSection::Sftp),
        IconName::FolderSync
    );
    assert_eq!(
        preferences_section_icon(PreferencesSection::DataAndKey),
        IconName::FileKey
    );
}
