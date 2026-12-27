
use crate::theme::{BackgroundMaterialSettings, BackgroundMaterials, ThemeTokens};
use gpui_kit::{WindowAppearance, WindowBackgroundAppearance};
use dustterm_application::preferences::{AppColorScheme, ThemeMode, WindowBackdrop};

impl ThemeTokens {
    pub(crate) fn for_appearance(appearance: WindowAppearance) -> Self {
        Self::for_scheme(appearance, ThemeMode::System, AppColorScheme::Dustterm)
    }

    pub(crate) fn for_mode(appearance: WindowAppearance, mode: ThemeMode) -> Self {
        Self::for_scheme(appearance, mode, AppColorScheme::Dustterm)
    }

    fn for_dark_with_materials(dark: bool, settings: BackgroundMaterialSettings) -> Self {
        Self::for_palette_with_materials(dark, AppColorScheme::Dustterm, settings)
    }
}

#[test]
fn opaque_window_without_wallpaper_preserves_exact_solid_palette() {
    let theme = ThemeTokens::for_dark_with_materials(
        true,
        BackgroundMaterialSettings {
            background_enabled: false,
            image_path_configured: false,
            background_opacity: 100,
            window_opacity: 100,
            window_backdrop: WindowBackdrop::Blurred,
        },
    );
    let materials = theme.materials;

    assert!(materials.compositing_is_opaque);
    assert_eq!(
        materials.window_background,
        WindowBackgroundAppearance::Opaque
    );
    assert_eq!(materials.root_base.a, 1.0);
    assert_eq!(materials.shell.a, 1.0);
    assert_eq!(materials.chrome.a, 1.0);
    assert_eq!(materials.workspace.a, 1.0);
    assert_eq!(materials.panel.a, 1.0);
    assert_eq!(materials.terminal_body_opacity, 1.0);
    assert_eq!(materials.terminal_header.a, 1.0);
    assert!(!materials.image_visible);
}

#[test]
fn wallpaper_materials_keep_only_the_root_base_opaque() {
    let theme = ThemeTokens::for_dark_with_materials(
        true,
        BackgroundMaterialSettings {
            background_enabled: true,
            image_path_configured: true,
            background_opacity: 100,
            window_opacity: 100,
            window_backdrop: WindowBackdrop::Blurred,
        },
    );
    let materials = theme.materials;

    assert!(materials.compositing_is_opaque);
    assert_eq!(
        materials.window_background,
        WindowBackgroundAppearance::Opaque
    );
    assert_eq!(materials.root_base.a, 1.0);
    assert_eq!(materials.shell.a, 0.0);
    assert!(materials.chrome.a < 1.0);
    assert!(materials.workspace.a < 1.0);
    assert!(materials.terminal_body_opacity < 1.0);
    assert!(materials.image_visible);
    assert_eq!(materials.image_opacity, 1.0);
}

#[test]
fn reduced_window_opacity_marks_compositing_as_translucent() {
    for (backdrop, expected_appearance) in [
        (WindowBackdrop::Blurred, WindowBackgroundAppearance::Blurred),
        (
            WindowBackdrop::Transparent,
            WindowBackgroundAppearance::Transparent,
        ),
    ] {
        let theme = ThemeTokens::for_dark_with_materials(
            false,
            BackgroundMaterialSettings {
                background_enabled: false,
                image_path_configured: false,
                background_opacity: 100,
                window_opacity: 74,
                window_backdrop: backdrop,
            },
        );
        let materials = theme.materials;

        assert!(!materials.compositing_is_opaque);
        assert_eq!(materials.window_background, expected_appearance);
        assert_eq!(materials.root_base.a, 0.0);
        assert_eq!(materials.shell.a, 0.0);
        assert!((materials.chrome.a - 0.74).abs() < 1e-4);
        assert!((materials.workspace.a - 0.74).abs() < 1e-4);
        assert!((materials.panel.a - 0.74).abs() < 1e-4);
        assert!((materials.terminal_body_opacity - 0.74).abs() < 1e-4);
        assert_eq!(materials.image_opacity, 0.0);
    }
}

#[test]
fn wallpaper_with_reduced_window_opacity_scales_image_and_veil() {
    let theme = ThemeTokens::for_dark_with_materials(
        true,
        BackgroundMaterialSettings {
            background_enabled: true,
            image_path_configured: true,
            background_opacity: 80,
            window_opacity: 60,
            window_backdrop: WindowBackdrop::Transparent,
        },
    );
    let materials = theme.materials;

    assert!(!materials.compositing_is_opaque);
    assert_eq!(
        materials.window_background,
        WindowBackgroundAppearance::Transparent
    );
    assert!(materials.image_visible);
    assert!((materials.image_opacity - 0.60).abs() < 1e-4);
    assert!((materials.root_base.a - 0.60).abs() < 1e-4);
    assert!(materials.image_veil > 0.0 && materials.image_veil < 0.60);
}

#[test]
fn material_projection_is_idempotent_from_base_palette() {
    let settings = BackgroundMaterialSettings {
        background_enabled: true,
        image_path_configured: true,
        background_opacity: 65,
        window_opacity: 88,
        window_backdrop: WindowBackdrop::Blurred,
    };
    let theme = ThemeTokens::for_mode(WindowAppearance::Dark, ThemeMode::Dark);
    let first = BackgroundMaterials::project(&theme, settings);
    let second = BackgroundMaterials::project(&theme, settings);

    assert_eq!(first, second);
    assert_eq!(first.shell.a, 0.0);
    assert!(first.image_veil > 0.0);
}

#[test]
fn tool_content_leaves_surface_compositing_to_its_host() {
    for scheme in AppColorScheme::ALL {
        for dark in [false, true] {
            for (image, opacity) in [(false, 100), (false, 35), (true, 100), (true, 74)] {
                let base = ThemeTokens::for_palette_with_materials(
                    dark,
                    scheme,
                    BackgroundMaterialSettings {
                        background_enabled: image,
                        image_path_configured: image,
                        background_opacity: 100,
                        window_opacity: opacity,
                        window_backdrop: WindowBackdrop::Blurred,
                    },
                );
                let content = base.for_tool_panel();
                let repeated = content.for_tool_panel();
                assert!(base.materials.chrome.a > 0.);
                if image || opacity < 100 {
                    assert!(base.materials.chrome.a < 1.);
                } else {
                    assert_eq!(base.materials.chrome.a, 1.);
                }
                assert_eq!(content.tool_panel_surface.a, 0.);
                assert_eq!(content.materials.shell.a, 0.);
                assert_eq!(content.materials.chrome.a, 0.);
                assert_eq!(content.materials, repeated.materials);
                assert_eq!(content.panel, base.panel);
                assert_eq!(content.code_surface(), base.panel);
                assert_eq!(content.content_surface(), repeated.content_surface());
                if image || opacity < 100 {
                    assert!(content.content_surface().a < 0.3);
                } else {
                    assert_eq!(content.content_surface(), base.panel);
                }
                assert_eq!(content.foreground, base.foreground);
                assert_eq!(content.field_surface(), base.field_surface());
                assert_eq!(content.floating_surface, base.floating_surface);
            }
        }
    }
}

#[test]
fn workbench_palette_preserves_material_alpha_in_all_theme_modes() {
    for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
        for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::System] {
            let base = ThemeTokens::for_mode(appearance, mode);
            let first = base.for_workbench();
            let repeated = first.for_workbench();
            assert_eq!(first.materials, repeated.materials);
            assert_eq!(first.sidebar, repeated.sidebar);
            assert_eq!(first.materials.chrome.a, base.materials.chrome.a);
            assert_eq!(first.materials.workspace.a, base.materials.workspace.a);
            assert_eq!(first.materials.panel.a, base.materials.panel.a);
            assert_eq!(first.dark, base.dark);
            assert_ne!(first.foreground, first.sidebar);
        }
    }
}

#[test]
fn floating_surfaces_keep_content_readable_without_a_backdrop_filter() {
    for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
        for mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::System] {
            let theme = ThemeTokens::for_mode(appearance, mode);
            assert_eq!(theme.floating_surface, theme.tool_panel_floating_surface);
            #[cfg(target_os = "windows")]
            assert!((0.9..1.0).contains(&theme.floating_surface.a));
            #[cfg(not(target_os = "windows"))]
            assert_eq!(theme.floating_surface.a, 1.0);
        }
    }
}

#[test]
fn window_background_for_settings_matches_material_projection() {
    use crate::window_background_for_settings;
    use dustterm_application::preferences::SettingsSnapshot;

    assert_eq!(
        window_background_for_settings(None),
        WindowBackgroundAppearance::Opaque
    );
    let mut snapshot = SettingsSnapshot::default();
    assert_eq!(
        window_background_for_settings(Some(&snapshot)),
        WindowBackgroundAppearance::Opaque
    );
    snapshot.window_opacity = 82;
    snapshot.window_backdrop = WindowBackdrop::Blurred;
    assert_eq!(
        window_background_for_settings(Some(&snapshot)),
        WindowBackgroundAppearance::Blurred
    );
    snapshot.window_backdrop = WindowBackdrop::Transparent;
    assert_eq!(
        window_background_for_settings(Some(&snapshot)),
        WindowBackgroundAppearance::Transparent
    );
}
