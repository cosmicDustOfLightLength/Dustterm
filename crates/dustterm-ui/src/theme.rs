//! Colours of the workspace and the terminal.

use std::{borrow::BorrowMut, time::Duration};

use gpui_kit::component::{Theme as KitTheme, ThemeMode as KitThemeMode};
use gpui_kit::{App, Context, Global, Hsla, Pixels, SharedString, Window, WindowAppearance, px};
use dustterm_application::preferences::{
    AppColorScheme, ThemeMode,
    settings::{AppColorRole, CustomAppColors, CustomPalette, HexColor},
};

mod kit;
mod materials;
mod metrics;
mod palette;
mod terminal;

pub use materials::window_background_for_settings;
pub(crate) use materials::{BackgroundMaterialSettings, BackgroundMaterials};
pub(crate) use metrics::{ActiveInterfaceDensity, UiMetrics};
pub(crate) use terminal::{
    TerminalSelectionStyle, enforce_minimum_contrast, terminal_background_color,
    terminal_palette_for_mode, terminal_selection_style,
};

#[allow(unused_imports)]
pub(crate) use terminal::terminal_palette_for_settings;

pub(crate) const UI_TRANSITION_DURATION: Duration = Duration::from_millis(140);

#[derive(Clone, Copy, Default)]
struct ActiveAppColorScheme(AppColorScheme);

impl Global for ActiveAppColorScheme {}

/// Colours of the `custom` palette.
#[derive(Clone, Copy, Default)]
struct ActiveCustomColors(CustomAppColors);

impl Global for ActiveCustomColors {}

pub(crate) fn set_custom_app_colors(colors: CustomAppColors, cx: &mut App) {
    cx.set_global(ActiveCustomColors(colors));
}

/// The chosen font of the interface, and the one that the system gives.
#[derive(Clone, Default)]
struct ActiveInterfaceFont {
    chosen: String,
    installed: bool,
    system: SharedString,
}

impl Global for ActiveInterfaceFont {}

pub(crate) fn set_interface_font(name: &str, cx: &mut App) {
    let previous = cx.try_global::<ActiveInterfaceFont>();
    if previous.is_some_and(|font| font.chosen == name) {
        return;
    }
    let system = match previous {
        Some(font) => font.system.clone(),
        None if cfg!(target_os = "windows") => "Segoe UI".into(),
        None => cx.global::<KitTheme>().font_family.clone(),
    };
    let installed = !name.is_empty()
        && cx.text_system().all_font_names().iter().any(|installed| installed == name);
    cx.set_global(ActiveInterfaceFont { chosen: name.to_owned(), installed, system });
}

fn interface_font(cx: &App) -> Option<SharedString> {
    let font = cx.try_global::<ActiveInterfaceFont>()?;
    Some(if font.installed { font.chosen.clone().into() } else { font.system.clone() })
}

fn custom_app_colors(cx: &App) -> CustomAppColors {
    cx.try_global::<ActiveCustomColors>().copied().unwrap_or_default().0
}

pub(crate) fn custom_app_color(
    custom: &CustomPalette,
    dark: bool,
    role: AppColorRole,
) -> HexColor {
    palette::custom_color(custom, dark, role)
}

pub(crate) fn copied_app_palette(scheme: AppColorScheme, dark: bool) -> CustomPalette {
    palette::copied_palette(scheme, dark)
}

#[derive(Clone, Copy, Default)]
struct LastNativeWindowAppearance(Option<Option<WindowAppearance>>);

impl Global for LastNativeWindowAppearance {}

pub(crate) fn sync_native_window_appearance<T: 'static>(mode: ThemeMode, cx: &mut Context<T>) {
    let desired = match mode {
        ThemeMode::Dark => Some(WindowAppearance::Dark),
        ThemeMode::Light => Some(WindowAppearance::Light),
        ThemeMode::System => None,
    };
    let previous = cx
        .try_global::<LastNativeWindowAppearance>()
        .and_then(|entry| entry.0);
    if !cfg!(target_os = "windows") && previous == Some(desired) {
        return;
    }
    cx.set_global(LastNativeWindowAppearance(Some(desired)));
    cx.set_window_appearance(desired);
}

#[derive(Clone, Copy)]
pub(crate) struct ThemeTokens {
    pub background: Hsla,
    pub sidebar: Hsla,
    pub panel: Hsla,
    pub tool_panel_surface: Hsla,
    pub tool_panel_floating_surface: Hsla,
    pub tool_panel_border: Hsla,
    pub secondary: Hsla,
    pub foreground: Hsla,
    pub muted: Hsla,
    pub field_label: Hsla,
    pub subtle: Hsla,
    pub accent: Hsla,
    pub primary: Hsla,
    pub primary_hover: Hsla,
    pub primary_foreground: Hsla,
    pub monitor_live: Hsla,
    pub monitor_paused: Hsla,
    pub monitor_error: Hsla,
    pub selected: Hsla,
    pub selected_foreground: Hsla,
    pub hover: Hsla,
    pub border: Hsla,
    pub terminal_background: Hsla,
    pub error: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub scrim: Hsla,
    pub dialog_scrim: Hsla,
    pub floating_surface: Hsla,
    pub tool_drawer_scrim: Hsla,
    pub radius_sm: Pixels,
    pub radius: Pixels,
    pub control_radius: Pixels,
    pub radius_panel: Pixels,
    pub radius_dialog: Pixels,
    pub text_xs: Pixels,
    pub text_sm: Pixels,
    pub text_body: Pixels,
    pub text_heading: Pixels,
    pub text_title: Pixels,
    pub(crate) metrics: UiMetrics,
    pub(crate) materials: BackgroundMaterials,
    dark_foreground: Hsla,
    dark: bool,
}

impl ThemeTokens {
    pub(crate) fn for_workbench(self) -> Self {
        self
    }

    pub(crate) fn active_connection_indicator(self) -> Hsla {
        self.accent
    }

    pub(crate) fn ready_connection_indicator(self) -> Hsla {
        self.success
    }

    /// Blue for plain information; the accent may be green or red in some themes.
    pub(crate) fn information(self) -> Hsla {
        gpui_kit::rgb(if self.dark { 0x7cb7ff } else { 0x1d5fbf }).into()
    }

    pub(crate) fn monitor_usage_color(self, percent: f64) -> Hsla {
        if !percent.is_finite() || percent < 75.0 {
            self.accent
        } else if percent < 90.0 {
            self.warning
        } else {
            self.error
        }
    }

    pub(crate) fn for_tool_panel(mut self) -> Self {
        self.tool_panel_surface = self.sidebar.opacity(0.);
        self.materials.shell = self.materials.shell.opacity(0.);
        self.materials.chrome = self.materials.chrome.opacity(0.);
        self
    }

    pub(crate) fn for_settings(self) -> Self {
        self
    }

    pub(crate) fn settings_medium_font_weight(self) -> gpui_kit::FontWeight {
        if cfg!(target_os = "windows") {
            gpui_kit::FontWeight::NORMAL
        } else {
            gpui_kit::FontWeight::MEDIUM
        }
    }

    pub(crate) fn settings_saved_foreground(self) -> Hsla {
        self.success
    }

    pub(crate) fn settings_choice_foreground(self, selected: bool) -> Hsla {
        if selected {
            self.foreground
        } else {
            self.muted
        }
    }

    pub(crate) fn settings_native_color_picker_surface(self) -> Hsla {
        self.panel
    }

    pub(crate) fn muted_surface(self) -> Hsla {
        self.foreground
            .opacity(if self.dark { 0.06 } else { 0.035 })
    }

    pub(crate) fn content_surface(self) -> Hsla {
        if self.materials.image_visible || !self.materials.compositing_is_opaque {
            self.panel.opacity(if self.dark { 0.16 } else { 0.24 })
        } else {
            self.panel
        }
    }

    pub(crate) fn code_surface(self) -> Hsla {
        self.panel
    }

    pub(crate) fn field_surface(self) -> Hsla {
        self.background
    }

    pub(crate) fn field_hover_surface(self) -> Hsla {
        self.secondary
    }

    pub(crate) fn strong_border(self) -> Hsla {
        self.muted.opacity(0.70)
    }

    pub(crate) fn surface_selected(self) -> Hsla {
        self.accent.opacity(if self.dark { 0.16 } else { 0.12 })
    }

    pub(crate) fn surface_hover(self) -> Hsla {
        self.foreground
            .opacity(if self.dark { 0.08 } else { 0.045 })
    }

    pub(crate) fn file_upload_menu_icon(self) -> Hsla {
        self.accent
    }

    pub(crate) fn for_inspector(self) -> Self {
        self
    }

    pub(crate) fn subtle_background(self) -> Hsla {
        self.foreground
            .opacity(if self.dark { 0.045 } else { 0.025 })
    }

    pub(crate) fn foreground_on(self, background: Hsla) -> Hsla {
        palette::contrasting_foreground(
            self.panel,
            background,
            self.dark_foreground,
            gpui_kit::rgb(0xffffff).into(),
        )
    }

    pub(crate) fn current(window: &Window, cx: &App) -> Self {
        let dark = cx.global::<KitTheme>().mode == KitThemeMode::Dark;
        let settings = cx
            .try_global::<BackgroundMaterialSettings>()
            .copied()
            .unwrap_or_default();

        let scheme = cx
            .try_global::<ActiveAppColorScheme>()
            .copied()
            .unwrap_or_default()
            .0;
        let mut theme =
            Self::for_colors_with_materials(dark, scheme, &custom_app_colors(cx), settings);
        let scale = window.rem_size().as_f32() / 16.;
        theme.text_xs = px(12. * scale);
        theme.text_sm = px(14. * scale);
        theme.text_body = px(14. * scale);
        theme.text_heading = px(16. * scale);
        theme.text_title = px(20. * scale);
        theme.metrics = UiMetrics::current(window.rem_size(), cx);
        theme
    }

    #[cfg(test)]
    pub(crate) fn for_scheme(
        appearance: WindowAppearance,
        mode: ThemeMode,
        scheme: AppColorScheme,
    ) -> Self {
        Self::for_colors(appearance, mode, scheme, &CustomAppColors::default())
    }

    pub(crate) fn for_colors(
        appearance: WindowAppearance,
        mode: ThemeMode,
        scheme: AppColorScheme,
        custom: &CustomAppColors,
    ) -> Self {
        let dark = is_dark_mode(mode, appearance);
        let settings = BackgroundMaterialSettings::default();
        Self::for_colors_with_materials(dark, scheme, custom, settings)
    }

    pub(crate) fn rail_button_variant(
        self,
        selected: bool,
        cx: &gpui_kit::App,
    ) -> gpui_kit::component::button::ButtonCustomVariant {
        let surface = self.surface_selected();
        let foreground = self.settings_choice_foreground(true);
        gpui_kit::component::button::ButtonCustomVariant::new(cx)
            .color(if selected {
                surface
            } else {
                self.panel.alpha(0.)
            })
            .foreground(if selected { foreground } else { self.muted })
            .hover(if selected { surface } else { self.hover })
            .active(surface)
    }

    #[cfg(test)]
    fn for_palette_with_materials(
        dark: bool,
        scheme: AppColorScheme,
        settings: BackgroundMaterialSettings,
    ) -> Self {
        Self::for_colors_with_materials(dark, scheme, &CustomAppColors::default(), settings)
    }

    fn for_colors_with_materials(
        dark: bool,
        scheme: AppColorScheme,
        custom: &CustomAppColors,
        settings: BackgroundMaterialSettings,
    ) -> Self {
        let colors = palette::palette(scheme, dark, custom);
        let floating_surface = colors.panel.opacity(if cfg!(target_os = "windows") {
            0.96
        } else {
            1.0
        });
        let mut theme = Self {
            background: colors.background,
            sidebar: colors.sidebar,
            panel: colors.panel,
            tool_panel_surface: colors.sidebar,
            tool_panel_floating_surface: floating_surface,
            tool_panel_border: colors.border,
            secondary: colors.secondary,
            foreground: colors.foreground,
            muted: colors.muted,
            field_label: colors.muted,
            subtle: colors.muted,
            accent: colors.accent,
            primary: colors.primary,
            primary_hover: colors.primary_hover,
            primary_foreground: colors.primary_foreground,
            monitor_live: colors.success,
            monitor_paused: colors.warning,
            monitor_error: colors.error,
            selected: colors.selected,
            selected_foreground: colors.foreground,
            hover: colors.hover,
            border: colors.border,
            terminal_background: colors.panel,
            error: colors.error,
            success: colors.success,
            warning: colors.warning,
            scrim: colors.scrim.opacity(if dark { 0.40 } else { 0.18 }),
            dialog_scrim: colors.scrim.opacity(if dark { 0.48 } else { 0.30 }),
            floating_surface,
            tool_drawer_scrim: colors.scrim.opacity(if dark { 0.40 } else { 0.18 }),
            radius_sm: px(4.),
            radius: px(8.),
            control_radius: px(6.),
            radius_panel: px(8.),
            radius_dialog: px(8.),
            text_xs: px(12.),
            text_sm: px(14.),
            text_body: px(14.),
            text_heading: px(16.),
            text_title: px(20.),
            metrics: UiMetrics::resolve(
                dustterm_application::preferences::InterfaceDensity::Compact,
                px(16.),
            ),
            materials: BackgroundMaterials {
                root_base: colors.background,
                shell: colors.background,
                chrome: colors.sidebar,
                workspace: colors.background,
                panel: colors.panel,
                terminal_body_opacity: 1.0,
                terminal_header: colors.panel,
                image_visible: false,
                image_opacity: 0.0,
                image_veil: 0.0,
                compositing_is_opaque: true,
                window_background: gpui_kit::WindowBackgroundAppearance::Opaque,
            },
            dark_foreground: colors.dark_foreground,
            dark,
        };
        theme.materials = BackgroundMaterials::project(&theme, settings);
        theme
    }
}

pub(crate) fn apply_app_theme<T: 'static>(
    mode: ThemeMode,
    scheme: AppColorScheme,
    appearance: WindowAppearance,
    cx: &mut Context<T>,
) {
    cx.set_global(ActiveAppColorScheme(scheme));
    apply_theme_mode(mode, appearance, cx);
}

pub(crate) fn apply_theme_mode<T: 'static>(
    mode: ThemeMode,
    appearance: WindowAppearance,
    cx: &mut Context<T>,
) {
    let font_size = cx
        .try_global::<KitTheme>()
        .map(|theme| theme.font_size)
        .unwrap_or(px(16.));
    let kit_mode = match mode {
        ThemeMode::Light => KitThemeMode::Light,
        ThemeMode::Dark => KitThemeMode::Dark,
        ThemeMode::System => {
            if is_dark_appearance(appearance) {
                KitThemeMode::Dark
            } else {
                KitThemeMode::Light
            }
        }
    };
    KitTheme::change(kit_mode, None, cx.borrow_mut());
    let scheme = cx
        .try_global::<ActiveAppColorScheme>()
        .copied()
        .unwrap_or_default()
        .0;
    let custom = custom_app_colors(cx);
    let tokens = ThemeTokens::for_colors(appearance, mode, scheme, &custom);
    let font_family = interface_font(cx);
    KitTheme::update(cx.borrow_mut(), |theme| {
        kit::apply_kit_palette(theme, tokens);
        theme.font_size = font_size;
        if let Some(family) = font_family {
            theme.font_family = family;
        }
    });
    sync_native_window_appearance(mode, cx);
}

pub(crate) fn is_dark_mode(mode: ThemeMode, appearance: WindowAppearance) -> bool {
    match mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => is_dark_appearance(appearance),
    }
}

fn is_dark_appearance(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

#[cfg(test)]
#[path = "../tests/unit/background_materials.rs"]
mod background_materials_tests;

#[cfg(test)]
#[path = "../tests/unit/theme_palette.rs"]
mod palette_tests;
