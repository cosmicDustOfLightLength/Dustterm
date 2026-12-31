
use gpui_kit::{Hsla, Rgba, WindowAppearance};
use dustterm_application::preferences::{AppColorScheme, TerminalColorScheme, ThemeMode};
use dustterm_terminal::snapshot::{TerminalPalette, TerminalRgb};

use super::terminal::{contrast_ratio, relative_luminance, terminal_selection_style};
use super::{ThemeTokens, terminal_palette_for_mode};

fn contrast(foreground: Hsla, background: Hsla, surface: Hsla) -> f32 {
    let surface = Rgba::from(surface);
    let background = surface.blend(Rgba::from(background));
    let foreground = background.blend(Rgba::from(foreground));
    let luminance = |color: Rgba| {
        let linear = |value: f32| {
            if value <= 0.04045 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    };
    let a = luminance(foreground);
    let b = luminance(background);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn palettes_keep_text_and_control_contrast() {
    for scheme in AppColorScheme::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let theme = ThemeTokens::for_scheme(WindowAppearance::Dark, mode, scheme);
            for background in [
                theme.background,
                theme.sidebar,
                theme.panel,
                theme.secondary,
                theme.hover,
            ] {
                for foreground in [theme.foreground, theme.muted, theme.accent] {
                    let ratio = contrast(foreground, background, theme.panel);
                    assert!(ratio >= 4.5, "{scheme:?} {mode:?}: text contrast {ratio}");
                }
            }
            for background in [theme.primary, theme.primary_hover, theme.selected] {
                let foreground = if background == theme.selected {
                    theme.selected_foreground
                } else {
                    theme.primary_foreground
                };
                let ratio = contrast(foreground, background, theme.panel);
                assert!(
                    ratio >= 4.5,
                    "{scheme:?} {mode:?}: selection contrast {ratio}"
                );
            }
            let ratio = contrast(theme.strong_border(), theme.panel, theme.panel);
            assert!(
                ratio >= 3.0,
                "{scheme:?} {mode:?}: input border contrast {ratio}"
            );
            for background in [theme.accent, theme.surface_selected(), theme.panel] {
                let ratio = contrast(theme.foreground_on(background), background, theme.panel);
                assert!(
                    ratio >= 4.5,
                    "{scheme:?} {mode:?}: highlight contrast {ratio}"
                );
            }
        }
    }
}

#[test]
fn system_appearance_preserves_the_selected_palette() {
    for scheme in AppColorScheme::ALL {
        let dark = ThemeTokens::for_scheme(WindowAppearance::Light, ThemeMode::Dark, scheme);
        let light = ThemeTokens::for_scheme(WindowAppearance::Dark, ThemeMode::Light, scheme);
        assert_ne!(dark.background, light.background);
        assert_eq!(
            dark.background,
            ThemeTokens::for_scheme(WindowAppearance::Dark, ThemeMode::System, scheme).background
        );
        assert_eq!(
            dark.background,
            ThemeTokens::for_scheme(WindowAppearance::VibrantDark, ThemeMode::System, scheme)
                .background
        );
        assert_eq!(
            light.background,
            ThemeTokens::for_scheme(WindowAppearance::Light, ThemeMode::System, scheme).background
        );
        assert_eq!(
            light.background,
            ThemeTokens::for_scheme(WindowAppearance::VibrantLight, ThemeMode::System, scheme)
                .background
        );
        let workbench = dark.for_workbench();
        let tool = dark.for_tool_panel();
        let settings = dark.for_settings();
        assert_eq!(workbench.background, tool.background);
        assert_eq!(tool.accent, settings.accent);
        assert_eq!(tool.foreground, settings.foreground);
    }
}

#[test]
fn an_own_palette_can_copy_the_others_and_stays_readable() {
    use dustterm_application::preferences::settings::{AppColorRole, CustomAppColors, HexColor};
    for scheme in AppColorScheme::ALL {
        for (mode, dark) in [(ThemeMode::Dark, true), (ThemeMode::Light, false)] {
            let mut custom = CustomAppColors::default();
            *custom.mode_mut(dark) = super::copied_app_palette(scheme, dark);
            let own = |custom: &CustomAppColors| {
                ThemeTokens::for_colors(WindowAppearance::Dark, mode, AppColorScheme::Custom, custom)
            };
            let copy = own(&custom);
            let ready = ThemeTokens::for_scheme(WindowAppearance::Dark, mode, scheme);
            assert_eq!(copy.background, ready.background, "{scheme:?}");
            assert_eq!(copy.accent, ready.accent, "{scheme:?}");
            assert!(contrast(copy.foreground, copy.hover, copy.panel) >= 4.5);

            // White text on a white window would leave nothing to click.
            for role in [AppColorRole::Panel, AppColorRole::Text, AppColorRole::Button] {
                custom.mode_mut(dark).set(role, Some(HexColor(0xffffff)));
            }
            let white = own(&custom);
            assert!(contrast(white.foreground, white.panel, white.panel) >= 4.4);
            assert!(contrast(white.primary_foreground, white.primary, white.panel) >= 4.5);
        }
    }
}

#[test]
fn palette_families_have_distinct_visible_colors() {
    // The own palette begins with the colours of another one.
    let schemes = &AppColorScheme::ALL[..AppColorScheme::ALL.len() - 1];
    for mode in [ThemeMode::Light, ThemeMode::Dark] {
        for (index, scheme) in schemes.iter().enumerate() {
            let left = ThemeTokens::for_scheme(WindowAppearance::Dark, mode, *scheme);
            for other in schemes.iter().skip(index + 1) {
                let right = ThemeTokens::for_scheme(WindowAppearance::Dark, mode, *other);
                assert!(
                    left.background != right.background || left.accent != right.accent,
                    "{scheme:?} and {other:?} have identical visible colors"
                );
            }
        }
    }
}

#[gpui_kit::test]
fn runtime_theme_switch_keeps_kit_and_views_in_sync(app: &mut gpui_kit::TestAppContext) {
    use gpui_kit::component::Theme as KitTheme;
    use gpui_kit::{Context, IntoElement, Render, Window, div};

    struct ThemeHarness;
    impl Render for ThemeHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    app.update(crate::init);
    let (view, visual) = app.add_window_view(|_, _| ThemeHarness);
    visual.update(|window, app| {
        view.update(app, |_, cx| {
            let terminal = terminal_palette_for_mode(
                WindowAppearance::Dark,
                ThemeMode::System,
                TerminalColorScheme::TokyoNight,
            );
            for scheme in AppColorScheme::ALL {
                super::apply_app_theme(ThemeMode::System, scheme, WindowAppearance::Dark, cx);
                let expected =
                    ThemeTokens::for_scheme(WindowAppearance::Dark, ThemeMode::System, scheme);
                let current = ThemeTokens::current(window, cx);
                assert_eq!(current.panel, expected.panel);
                assert_eq!(KitTheme::global(cx).colors.primary, expected.primary);
                assert_eq!(KitTheme::global(cx).colors.popover, expected.panel);
                assert_eq!(KitTheme::global(cx).colors.slider_bar, expected.primary);
                assert_eq!(KitTheme::global(cx).colors.switch, expected.border);
                assert!(
                    contrast(
                        KitTheme::global(cx).colors.slider_thumb,
                        KitTheme::global(cx).colors.slider_bar,
                        expected.panel,
                    ) >= 4.5,
                    "{scheme:?} dark: slider thumb must stay distinct on slider bar"
                );
                assert!(
                    contrast(
                        KitTheme::global(cx).colors.switch_thumb,
                        KitTheme::global(cx).colors.switch,
                        expected.panel,
                    ) >= 1.4,
                    "{scheme:?} dark: unchecked switch track must stay distinct from thumb"
                );
                assert!(
                    contrast(
                        KitTheme::global(cx).colors.switch,
                        expected.panel,
                        expected.panel,
                    ) >= 1.25,
                    "{scheme:?} dark: unchecked switch track must stay distinct from panel"
                );
                for surface in [expected.background, expected.panel] {
                    let selection_contrast =
                        contrast(KitTheme::global(cx).colors.selection, surface, surface);
                    assert!(
                        (1.35..=2.0).contains(&selection_contrast),
                        "{scheme:?} dark: text selection contrast {selection_contrast}"
                    );
                    assert!(
                        contrast(
                            expected.foreground,
                            KitTheme::global(cx).colors.selection,
                            surface,
                        ) >= 4.5,
                        "{scheme:?} dark: selected text must stay readable"
                    );
                }
                assert!(
                    KitTheme::global(cx).colors.scrollbar_thumb_hover.a
                        > KitTheme::global(cx).colors.scrollbar_thumb.a,
                    "{scheme:?} dark: scrollbar thumb hover must be stronger than resting thumb"
                );
                assert_eq!(KitTheme::global(cx).colors.caret, expected.accent);
                assert_eq!(KitTheme::global(cx).colors.button_danger, expected.error);
                let editor = &KitTheme::global(cx).highlight_theme.style;
                assert_eq!(editor.editor_background, Some(expected.code_surface()));
                assert_eq!(editor.editor_gutter_background, editor.editor_background);
                assert_eq!(editor.editor_active_line, Some(expected.surface_hover()));
                assert_eq!(editor.editor_line_number, Some(expected.muted));
                assert_eq!(editor.editor_active_line_number, Some(expected.foreground));
                assert_eq!(
                    terminal,
                    terminal_palette_for_mode(
                        WindowAppearance::Dark,
                        ThemeMode::System,
                        TerminalColorScheme::TokyoNight
                    )
                );

                super::apply_theme_mode(ThemeMode::System, WindowAppearance::Light, cx);
                let expected =
                    ThemeTokens::for_scheme(WindowAppearance::Light, ThemeMode::System, scheme);
                assert_eq!(ThemeTokens::current(window, cx).panel, expected.panel);
                assert_eq!(KitTheme::global(cx).colors.primary, expected.primary);
                let colors = KitTheme::global(cx).colors;
                assert_eq!(colors.switch, expected.border);
                assert!(
                    contrast(colors.slider_thumb, colors.slider_bar, expected.panel) >= 4.5,
                    "{scheme:?} light: slider thumb must stay distinct on slider bar"
                );
                assert!(
                    contrast(colors.switch_thumb, colors.switch, expected.panel) >= 1.4,
                    "{scheme:?} light: unchecked switch track must stay distinct from thumb"
                );
                assert!(
                    contrast(colors.switch, expected.panel, expected.panel) >= 1.4,
                    "{scheme:?} light: unchecked switch track must stay visible on white panel"
                );
                for surface in [expected.background, expected.panel] {
                    let selection_contrast = contrast(colors.selection, surface, surface);
                    assert!(
                        (1.35..=2.0).contains(&selection_contrast),
                        "{scheme:?} light: text selection contrast {selection_contrast}"
                    );
                    assert!(
                        contrast(expected.foreground, colors.selection, surface) >= 4.5,
                        "{scheme:?} light: selected text must stay readable"
                    );
                }
                assert!(
                    colors.scrollbar_thumb_hover.a > colors.scrollbar_thumb.a,
                    "{scheme:?} light: scrollbar thumb hover must be stronger than resting thumb"
                );
                let editor = &KitTheme::global(cx).highlight_theme.style;
                assert_eq!(editor.editor_background, Some(expected.code_surface()));
                assert_eq!(editor.editor_gutter_background, editor.editor_background);
                assert_eq!(editor.editor_active_line, Some(expected.surface_hover()));
                assert_eq!(editor.editor_line_number, Some(expected.muted));
                for (foreground, backgrounds) in [
                    (
                        colors.danger_foreground,
                        [colors.danger, colors.danger_hover, colors.danger_active],
                    ),
                    (
                        colors.success_foreground,
                        [colors.success, colors.success_hover, colors.success_active],
                    ),
                    (
                        colors.warning_foreground,
                        [colors.warning, colors.warning_hover, colors.warning_active],
                    ),
                ] {
                    for background in backgrounds {
                        assert!(contrast(foreground, background, expected.panel) >= 4.5);
                    }
                }
            }
        });
    });
}

#[test]
fn dustterm_brand_uses_logo_green_in_both_appearances() {
    for mode in [ThemeMode::Dark, ThemeMode::Light] {
        let theme = ThemeTokens::for_scheme(WindowAppearance::Dark, mode, AppColorScheme::Dustterm);
        for color in [
            theme.accent,
            theme.primary,
            theme.primary_hover,
            theme.selected,
        ] {
            let rgb = Rgba::from(color);
            assert!(
                rgb.g > rgb.r && rgb.g > rgb.b,
                "Dustterm brand roles must remain green"
            );
        }
        if mode == ThemeMode::Dark {
            assert!(theme.accent.s < 0.5, "Dark emphasis should remain subdued");
        }
    }
}

#[test]
fn auxiliary_surfaces_remain_distinct_after_material_compositing() {
    for scheme in AppColorScheme::ALL {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let theme = ThemeTokens::for_scheme(WindowAppearance::Dark, mode, scheme);
            let center = Rgba::from(theme.background);
            assert_eq!(theme.tool_panel_surface, theme.sidebar);
            for surface in [theme.materials.chrome, theme.tool_panel_surface] {
                let actual = center.blend(Rgba::from(surface));
                let difference = (actual.r - center.r)
                    .abs()
                    .max((actual.g - center.g).abs())
                    .max((actual.b - center.b).abs());
                assert!(
                    difference >= 8.0 / 255.0,
                    "{scheme:?} {mode:?}: auxiliary surface merges into workspace ({difference})"
                );
            }
        }
    }
}

#[test]
fn terminal_selection_style_adapts_to_terminal_palette_without_cursor_or_ui_mode() {
    for scheme in [
        TerminalColorScheme::Dustterm,
        TerminalColorScheme::TokyoNight,
        TerminalColorScheme::Solarized,
        TerminalColorScheme::Github,
    ] {
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let palette = terminal_palette_for_mode(WindowAppearance::Dark, mode, scheme);
            let style = terminal_selection_style(&palette);

            let selection_contrast = contrast_ratio(style.background, palette.background);
            assert!(
                (1.35..=2.0).contains(&selection_contrast),
                "{scheme:?} {mode:?}: selection contrast {selection_contrast}"
            );

            let background_luminance = relative_luminance(palette.background);
            let selection_luminance = relative_luminance(style.background);
            if mode == ThemeMode::Dark {
                assert!(
                    selection_luminance > background_luminance,
                    "{scheme:?}: dark selection should be lighter than terminal background"
                );
            } else {
                assert!(
                    selection_luminance < background_luminance,
                    "{scheme:?}: light selection should be darker than terminal background"
                );
            }

            let resolved = style.foreground_for(palette.foreground);
            if resolved == palette.foreground {
                assert!(
                    contrast_ratio(resolved, style.background) >= 3.0,
                    "{scheme:?} {mode:?}: kept foreground lost contrast"
                );
            } else {
                assert!(
                    contrast_ratio(resolved, style.background) >= 4.5,
                    "{scheme:?} {mode:?}: fallback foreground lost contrast"
                );
            }

            let mut kept_high_contrast = 0;
            for color in std::iter::once(palette.foreground).chain(palette.ansi) {
                if contrast_ratio(color, style.background) >= 3.0 {
                    assert_eq!(style.foreground_for(color), color);
                    kept_high_contrast += 1;
                }
            }
            assert!(
                kept_high_contrast > 0,
                "{scheme:?} {mode:?}: no high-contrast color remained unchanged"
            );

            let near_background = TerminalRgb::new(
                style.background.red.saturating_add(2),
                style.background.green.saturating_add(2),
                style.background.blue.saturating_add(2),
            );
            assert!(contrast_ratio(near_background, style.background) < 3.0);
            let fallback = style.foreground_for(near_background);
            assert_eq!(fallback, style.foreground_fallback);
            assert!(
                contrast_ratio(fallback, style.background) >= 4.5,
                "{scheme:?} {mode:?}: fallback is still unreadable"
            );

            let mut cursor_changed = palette;
            cursor_changed.cursor = if background_luminance < 0.5 {
                TerminalRgb::new(0xff, 0xff, 0xff)
            } else {
                TerminalRgb::new(0x00, 0x00, 0x00)
            };
            assert_eq!(
                terminal_selection_style(&cursor_changed).background,
                style.background,
                "{scheme:?} {mode:?}: selection background must not depend on cursor"
            );
        }
    }
}

fn palette_with(
    foreground: TerminalRgb,
    background: TerminalRgb,
    cursor: TerminalRgb,
) -> TerminalPalette {
    TerminalPalette::from_ansi(
        foreground,
        background,
        cursor,
        TerminalPalette::default().ansi,
    )
}

fn gray(value: u8) -> TerminalRgb {
    TerminalRgb::new(value, value, value)
}

#[test]
fn selection_style_handles_osc_overridden_mid_gray_background() {
    let palette = palette_with(gray(0xe4), gray(0x80), gray(0x80));
    let style = terminal_selection_style(&palette);

    let selection_contrast = contrast_ratio(style.background, palette.background);
    assert!(
        (1.35..=2.0).contains(&selection_contrast),
        "mid-gray selection contrast {selection_contrast}"
    );

    let resolved = style.foreground_for(palette.foreground);
    assert_eq!(resolved, style.foreground_fallback);
    assert!(
        contrast_ratio(resolved, style.background) >= 4.5,
        "mid-gray fallback contrast {}",
        contrast_ratio(resolved, style.background)
    );
    assert!(
        contrast_ratio(resolved, style.background)
            >= contrast_ratio(palette.foreground, palette.background),
        "fallback must not be less readable than the unselected default foreground"
    );
}

#[test]
fn selection_style_decouples_from_cursor_for_degenerate_palette() {
    let background = gray(0x66);
    let foreground = gray(0x6e);
    let white = terminal_selection_style(&palette_with(foreground, background, gray(0xff)));
    let black = terminal_selection_style(&palette_with(foreground, background, gray(0x00)));

    assert_eq!(white.background, black.background);
    let selection_contrast = contrast_ratio(white.background, background);
    assert!(
        (1.35..=2.0).contains(&selection_contrast),
        "degenerate selection contrast {selection_contrast}"
    );
    assert!(contrast_ratio(white.foreground_fallback, white.background) >= 4.5);
}

#[test]
fn selection_style_uses_endpoint_when_foreground_candidate_below_minimum() {
    let background = gray(0x80);
    let foreground = gray(0x95);
    let foreground_contrast = contrast_ratio(foreground, background);
    assert!(
        (1.30..1.35).contains(&foreground_contrast),
        "fixture should sit below the 1.35 foreground candidate minimum: {foreground_contrast}"
    );

    let white_cursor = terminal_selection_style(&palette_with(foreground, background, gray(0xff)));
    let black_cursor = terminal_selection_style(&palette_with(foreground, background, gray(0x00)));
    assert_eq!(white_cursor.background, black_cursor.background);

    let selection_contrast = contrast_ratio(white_cursor.background, background);
    assert!(
        (1.35..=2.0).contains(&selection_contrast),
        "near-reference selection contrast {selection_contrast}"
    );
    let resolved = white_cursor.foreground_for(foreground);
    assert_eq!(resolved, white_cursor.foreground_fallback);
    assert!(contrast_ratio(resolved, white_cursor.background) >= 4.5);
}

#[test]
fn selection_style_holds_contrast_across_all_gray_backgrounds() {
    for value in 0..=255_u16 {
        let background = gray(value as u8);
        let palette = palette_with(gray(0xe4), background, gray(0x80));
        let style = terminal_selection_style(&palette);

        let selection_contrast = contrast_ratio(style.background, background);
        assert!(
            (1.35..=2.0).contains(&selection_contrast),
            "gray {value}: selection contrast {selection_contrast}"
        );
        assert!(
            contrast_ratio(style.foreground_fallback, style.background) >= 4.5,
            "gray {value}: fallback contrast {}",
            contrast_ratio(style.foreground_fallback, style.background)
        );

        let white_cursor =
            terminal_selection_style(&palette_with(gray(0xe4), background, gray(0xff)));
        let black_cursor =
            terminal_selection_style(&palette_with(gray(0xe4), background, gray(0x00)));
        assert_eq!(style.background, white_cursor.background, "gray {value}");
        assert_eq!(style.background, black_cursor.background, "gray {value}");
    }
}

#[test]
fn selection_style_keeps_reachable_foreground_hue_below_endpoint_target() {
    let background = gray(0x80);
    let foreground = gray(0x68);
    let foreground_contrast = contrast_ratio(foreground, background);
    assert!(
        (1.38..=1.42).contains(&foreground_contrast),
        "fixture should be close to 1.40: {foreground_contrast}"
    );

    let style = terminal_selection_style(&palette_with(foreground, background, gray(0x80)));
    let selection_contrast = contrast_ratio(style.background, background);
    assert!(
        (1.35..=2.0).contains(&selection_contrast),
        "near-1.40 selection contrast {selection_contrast}"
    );
    assert!(
        relative_luminance(style.background) < relative_luminance(background),
        "candidate path should keep the darker foreground direction"
    );
}
