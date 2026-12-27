//! Applies the palette and background settings.

use gpui_kit::{Global, Hsla, WindowBackgroundAppearance};
use dustterm_application::preferences::{SettingsSnapshot, WindowBackdrop};

use super::ThemeTokens;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BackgroundMaterialSettings {
    pub(super) background_enabled: bool,
    pub(super) image_path_configured: bool,
    pub(super) background_opacity: u8,
    pub(super) window_opacity: u8,
    pub(super) window_backdrop: WindowBackdrop,
}

impl Global for BackgroundMaterialSettings {}

impl BackgroundMaterialSettings {
    pub(crate) fn from_snapshot(snapshot: &SettingsSnapshot) -> Self {
        Self {
            background_enabled: snapshot.background_enabled,
            image_path_configured: !snapshot.background_image_path.trim().is_empty(),
            background_opacity: snapshot.background_opacity.min(100),
            window_opacity: snapshot.window_opacity.clamp(35, 100),
            window_backdrop: snapshot.window_backdrop,
        }
    }
}

impl Default for BackgroundMaterialSettings {
    fn default() -> Self {
        Self {
            background_enabled: false,
            image_path_configured: false,
            background_opacity: 100,
            window_opacity: 100,
            window_backdrop: WindowBackdrop::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BackgroundMaterials {
    pub(crate) root_base: Hsla,
    pub(crate) shell: Hsla,
    pub(crate) chrome: Hsla,
    pub(crate) workspace: Hsla,
    pub(crate) panel: Hsla,
    pub(crate) terminal_body_opacity: f32,
    pub(crate) terminal_header: Hsla,
    pub(crate) image_visible: bool,
    pub(crate) image_opacity: f32,
    pub(crate) image_veil: f32,
    pub(crate) compositing_is_opaque: bool,
    pub(crate) window_background: WindowBackgroundAppearance,
}

pub(crate) fn project_window_background(
    window_opacity: u8,
    window_backdrop: WindowBackdrop,
) -> WindowBackgroundAppearance {
    if window_opacity.clamp(35, 100) >= 100 {
        WindowBackgroundAppearance::Opaque
    } else {
        match window_backdrop {
            WindowBackdrop::Blurred => WindowBackgroundAppearance::Blurred,
            WindowBackdrop::Transparent => WindowBackgroundAppearance::Transparent,
        }
    }
}

pub fn window_background_for_settings(
    settings: Option<&SettingsSnapshot>,
) -> WindowBackgroundAppearance {
    let Some(settings) = settings else {
        return WindowBackgroundAppearance::Opaque;
    };
    project_window_background(settings.window_opacity, settings.window_backdrop)
}

impl BackgroundMaterials {
    pub(super) fn project(theme: &ThemeTokens, settings: BackgroundMaterialSettings) -> Self {
        let clamped_window_opacity = settings.window_opacity.clamp(35, 100);
        let window_opacity = f32::from(clamped_window_opacity) / 100.0;
        let compositing_is_opaque = clamped_window_opacity >= 100;
        let window_background =
            project_window_background(clamped_window_opacity, settings.window_backdrop);
        let image_strength = if settings.background_enabled && settings.image_path_configured {
            f32::from(settings.background_opacity.min(100)) / 100.0
        } else {
            0.0
        };
        let image_visible = image_strength > 0.0;

        if !image_visible {
            if compositing_is_opaque {
                return Self {
                    root_base: theme.background,
                    shell: theme.background,
                    chrome: theme.sidebar,
                    workspace: theme.background,
                    panel: theme.panel,
                    terminal_body_opacity: 1.0,
                    terminal_header: theme.terminal_background,
                    image_visible: false,
                    image_opacity: 0.0,
                    image_veil: 0.0,
                    compositing_is_opaque: true,
                    window_background,
                };
            }

            let header_opacity = (window_opacity + 0.04).min(1.0);
            return Self {
                root_base: theme.background.opacity(0.0),
                shell: theme.background.opacity(0.0),
                chrome: theme.sidebar.opacity(window_opacity),
                workspace: theme.background.opacity(window_opacity),
                panel: theme.panel.opacity(window_opacity),
                terminal_body_opacity: window_opacity,
                terminal_header: theme.terminal_background.opacity(header_opacity),
                image_visible: false,
                image_opacity: 0.0,
                image_veil: 0.0,
                compositing_is_opaque: false,
                window_background,
            };
        }

        let transparency_depth = 1.0 - window_opacity;
        let (min_chrome, base_veil) = if theme.dark {
            (0.36, 0.30)
        } else {
            (0.40, 0.42)
        };
        let chrome_opacity = clamp_alpha(
            (if theme.dark { 0.62 } else { 0.66 })
                - transparency_depth * 0.06
                - image_strength * 0.26,
            min_chrome,
            0.82,
        );
        let workspace_opacity = clamp_alpha(0.12 - image_strength * 0.10, 0.035, 0.12);
        let terminal_surface_opacity = clamp_alpha(0.14 - image_strength * 0.12, 0.04, 0.84);
        let terminal_header_opacity = clamp_alpha(0.28 - image_strength * 0.08, 0.20, 0.28);
        let image_veil =
            clamp_alpha(1.0 - image_strength * (1.0 - base_veil), base_veil, 1.0) * window_opacity;
        let root_base = theme.background.opacity(window_opacity);
        let workspace = theme.background.opacity(window_opacity * workspace_opacity);

        Self {
            root_base,
            shell: theme.background.opacity(0.0),
            chrome: theme.sidebar.opacity(window_opacity * chrome_opacity),
            workspace,
            panel: theme.panel.opacity(window_opacity * chrome_opacity),
            terminal_body_opacity: window_opacity * terminal_surface_opacity,
            terminal_header: theme
                .terminal_background
                .opacity(window_opacity * terminal_header_opacity),
            image_visible: true,
            image_opacity: window_opacity,
            image_veil,
            compositing_is_opaque,
            window_background,
        }
    }
}

fn clamp_alpha(value: f32, min: f32, max: f32) -> f32 {
    value.clamp(min, max)
}
