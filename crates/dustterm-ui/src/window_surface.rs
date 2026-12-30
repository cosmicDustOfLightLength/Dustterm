//! Lets the desktop show through the window when the user lowers its opacity.
//!
//! GPUI Kit paints the whole window with a solid colour under everything else, which hides the
//! transparency of the panels above it.

use gpui_kit::{
    App, Context, Div, Empty, IntoElement, Refineable as _, Render, Stateful, StyleRefinement,
    Styled as _, Window, WindowBackgroundAppearance,
    base::{Root, RootPlugin},
    transparent_black,
};

struct WindowSurface;

/// Has to follow the start of GPUI Kit: later plugins win.
pub(crate) fn init(cx: &mut App) {
    Root::register_plugin(cx, |_, _| WindowSurface);
}

impl RootPlugin for WindowSurface {
    fn style(&self, surface: &mut Stateful<Div>, window: &mut Window, _: &mut App) {
        if window.background_appearance() != WindowBackgroundAppearance::Opaque {
            surface
                .style()
                .refine(&StyleRefinement::default().bg(transparent_black()));
        }
    }

    fn has_open_layers(&self, _: &App) -> bool {
        false
    }
}

impl Render for WindowSurface {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{InteractiveElement as _, TestAppContext, div};

    use super::*;

    #[gpui_kit::test]
    fn only_an_opaque_window_keeps_its_solid_background(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|window, cx| {
            let mut background = |appearance| {
                window.set_background_appearance(appearance);
                let mut surface = div().id("surface").bg(gpui_kit::black());
                WindowSurface.style(&mut surface, window, cx);
                surface.style().background.clone()
            };
            assert_eq!(
                background(WindowBackgroundAppearance::Opaque),
                Some(gpui_kit::black().into())
            );
            for appearance in [
                WindowBackgroundAppearance::Transparent,
                WindowBackgroundAppearance::Blurred,
            ] {
                assert_eq!(background(appearance), Some(transparent_black().into()));
            }
        });
    }
}
