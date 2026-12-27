//! Merges the old light and dark terminal themes once per run.

use gpui_kit::{App, Global, WindowAppearance};
use dustterm_application::preferences::{SettingsSnapshot, TerminalColorScheme, ThemeMode};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LegacyThemeSource {
    light: TerminalColorScheme,
    dark: TerminalColorScheme,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct LegacyThemeResolution {
    source: LegacyThemeSource,
    selected: TerminalColorScheme,
}

#[derive(Clone, Copy, Default)]
struct LegacyTerminalThemeCache {
    resolution: Option<LegacyThemeResolution>,
}

impl Global for LegacyTerminalThemeCache {}

impl LegacyTerminalThemeCache {
    fn resolve(&mut self, source: LegacyThemeSource, dark: bool) -> TerminalColorScheme {
        if let Some(resolution) = self.resolution
            && resolution.source == source
        {
            return resolution.selected;
        }
        let selected = if dark { source.dark } else { source.light };
        self.resolution = Some(LegacyThemeResolution { source, selected });
        selected
    }
}

pub(super) fn preview_legacy_terminal_theme(
    snapshot: &mut SettingsSnapshot,
    appearance: WindowAppearance,
    cx: &App,
) -> Option<LegacyThemeResolution> {
    if !snapshot.terminal.legacy_color_scheme_missing {
        return None;
    }
    let dark = match snapshot.theme_mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
    };
    let source = LegacyThemeSource {
        light: snapshot.terminal.light_color_scheme,
        dark: snapshot.terminal.dark_color_scheme,
    };
    let mut cache = cx
        .try_global::<LegacyTerminalThemeCache>()
        .copied()
        .unwrap_or_default();
    let selected = cache.resolve(source, dark);
    snapshot
        .terminal
        .resolve_legacy_terminal_scheme(selected == source.dark);
    cache.resolution
}

pub(super) fn commit_legacy_terminal_theme(
    resolution: Option<LegacyThemeResolution>,
    cx: &mut App,
) {
    if let Some(resolution) = resolution
        && cx
            .try_global::<LegacyTerminalThemeCache>()
            .and_then(|cache| cache.resolution)
            != Some(resolution)
    {
        cx.set_global(LegacyTerminalThemeCache {
            resolution: Some(resolution),
        });
    }
}

pub(crate) fn resolve_legacy_terminal_theme(
    snapshot: &mut SettingsSnapshot,
    appearance: WindowAppearance,
    cx: &mut App,
) {
    let resolution = preview_legacy_terminal_theme(snapshot, appearance, cx);
    commit_legacy_terminal_theme(resolution, cx);
}

#[cfg(test)]
#[path = "../../../tests/unit/legacy_terminal_theme.rs"]
mod tests;
