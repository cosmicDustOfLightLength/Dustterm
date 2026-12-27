
use gpui_kit::WindowAppearance;
use dustterm_application::preferences::{AppColorScheme, ThemeMode};

use super::PaneSurfaceStyle;
use crate::theme::ThemeTokens;

#[test]
fn active_pane_adds_subtle_border_without_overlay_surface() {
    for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
        let theme =
            ThemeTokens::for_scheme(appearance, ThemeMode::System, AppColorScheme::Dustterm);
        let active = PaneSurfaceStyle::resolve(theme, true);
        let inactive = PaneSurfaceStyle::resolve(theme, false);

        assert_eq!(active.border, theme.accent.opacity(0.55));
        assert_eq!(inactive.border, theme.border);
        assert_ne!(active.border, inactive.border);
    }
}

#[test]
fn translucent_workspace_keeps_distinct_active_pane_border() {
    let mut theme = ThemeTokens::for_scheme(
        WindowAppearance::Dark,
        ThemeMode::Dark,
        AppColorScheme::Dustterm,
    );
    theme.materials.workspace = theme.materials.workspace.opacity(0.42);
    theme.materials.panel = theme.materials.panel.opacity(0.9);

    let active = PaneSurfaceStyle::resolve(theme, true);
    let inactive = PaneSurfaceStyle::resolve(theme, false);

    assert_eq!(active.border, theme.accent.opacity(0.55));
    assert_eq!(inactive.border, theme.border);
    assert_ne!(active.border, inactive.border);
}
