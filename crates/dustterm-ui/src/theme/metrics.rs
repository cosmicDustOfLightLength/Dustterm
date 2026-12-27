//! Density changes sizes only.

use gpui_kit::{App, Global, Pixels, px};
use dustterm_application::preferences::InterfaceDensity;

#[derive(Clone, Copy)]
pub(crate) struct ActiveInterfaceDensity(pub(crate) InterfaceDensity);

impl Global for ActiveInterfaceDensity {}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct UiMetrics {
    pub(crate) panel_padding: Pixels,
    pub(crate) control_height: Pixels,
    pub(crate) toolbar_height: Pixels,
    pub(crate) row_height: Pixels,
    pub(crate) icon_size: Pixels,
    pub(crate) gap: Pixels,
    pub(crate) section_gap: Pixels,
    pub(crate) dialog_padding: Pixels,
}

impl UiMetrics {
    pub(crate) fn resolve(density: InterfaceDensity, rem_size: Pixels) -> Self {
        let scale = rem_size.as_f32() / 16.;
        let (padding, control, toolbar, row, gap, section) = match density {
            InterfaceDensity::Compact => (12., 32., 40., 32., 8., 16.),
            InterfaceDensity::Comfortable => (16., 36., 44., 36., 12., 20.),
            InterfaceDensity::Spacious => (20., 40., 48., 40., 16., 24.),
        };
        Self {
            panel_padding: px(padding * scale),
            control_height: px(control * scale),
            toolbar_height: px(toolbar * scale),
            row_height: px(row * scale),
            icon_size: px(16. * scale),
            gap: px(gap * scale),
            section_gap: px(section * scale),
            dialog_padding: px(24. * scale),
        }
    }

    pub(super) fn current(rem_size: Pixels, cx: &App) -> Self {
        let density = cx
            .try_global::<ActiveInterfaceDensity>()
            .map(|density| density.0)
            .unwrap_or(InterfaceDensity::Compact);
        Self::resolve(density, rem_size)
    }
}
