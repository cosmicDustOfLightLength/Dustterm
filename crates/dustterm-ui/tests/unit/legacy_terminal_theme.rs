
use super::*;

#[test]
fn legacy_resolution_is_stable_until_source_changes() {
    let mut cache = LegacyTerminalThemeCache::default();
    let source = LegacyThemeSource {
        light: TerminalColorScheme::Github,
        dark: TerminalColorScheme::TokyoNight,
    };
    assert_eq!(cache.resolve(source, false), TerminalColorScheme::Github);
    assert_eq!(cache.resolve(source, true), TerminalColorScheme::Github);

    let externally_edited = LegacyThemeSource {
        dark: TerminalColorScheme::Solarized,
        ..source
    };
    assert_eq!(
        cache.resolve(externally_edited, true),
        TerminalColorScheme::Solarized
    );
    assert_eq!(
        cache.resolve(externally_edited, false),
        TerminalColorScheme::Solarized
    );
}
