
use gpui_kit::{
    Context, Entity, IntoElement, Render, TestAppContext, Window,
    component::{
        Theme,
        button::{Button, ButtonVariants as _},
        input::{Input, InputState},
    },
    div,
    prelude::*,
    px, size,
};
use dustterm_application::preferences::{AppColorScheme, InterfaceDensity, ThemeMode};

use crate::theme::{ActiveInterfaceDensity, ThemeTokens, apply_app_theme};

struct SurfaceHarness {
    input: Entity<InputState>,
}

impl Render for SurfaceHarness {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(super::panel_header(theme).child("File settings"))
            .child(
                div().child(Input::new(&self.input)).child(
                    super::dialog_actions(theme)
                        .id("surface-actions")
                        .child(
                            Button::new("surface-cancel")
                                .debug_selector(|| "surface-cancel".to_owned())
                                .label("Test text")
                                .min_w(px(152.))
                                .flex_shrink_0(),
                        )
                        .child(
                            Button::new("surface-save")
                                .debug_selector(|| "surface-save".to_owned())
                                .label("Save and continue")
                                .primary()
                                .min_w(px(152.))
                                .flex_shrink_0(),
                        ),
                ),
            )
    }
}

#[gpui_kit::test]
fn narrow_scaled_actions_wrap_without_losing_input(app: &mut TestAppContext) {
    app.update(crate::init);
    let (view, visual) = app.add_window_view(|window, cx| SurfaceHarness {
        input: cx.new(|cx| InputState::new(window, cx).default_value("Test text 2")),
    });
    visual.simulate_resize(size(px(300.), px(600.)));
    visual.update(|window, cx| {
        window.set_rem_size(px(24.));
        cx.set_global(ActiveInterfaceDensity(InterfaceDensity::Spacious));
    });
    visual.run_until_parked();
    visual.update(|window, cx| {
        window.draw(cx).clear(cx);
        let cancel = window
            .debug_selector_bounds("surface-cancel")
            .expect("cancel is laid out");
        let save = window
            .debug_selector_bounds("surface-save")
            .expect("save is laid out");
        assert!(
            save.top() >= cancel.bottom(),
            "narrow actions wrap rather than overlap"
        );
        for bounds in [cancel, save] {
            let viewport = window.visual_viewport_bounds();
            assert!(bounds.left() >= viewport.left() && bounds.right() <= viewport.right());
            assert!(bounds.bottom() <= viewport.bottom());
        }
        let input = view.read(cx).input.clone();
        view.update(cx, |_, cx| {
            apply_app_theme(
                ThemeMode::Dark,
                AppColorScheme::Dustterm,
                window.appearance(),
                cx,
            );
        });
        cx.set_global(ActiveInterfaceDensity(InterfaceDensity::Compact));
        assert_eq!(view.read(cx).input, input);
        assert_eq!(input.read(cx).value().as_str(), "Test text 2");
        assert_eq!(ThemeTokens::current(window, cx).text_body, px(21.));
    });
}

#[gpui_kit::test]
fn switching_palette_preserves_interface_zoom(app: &mut TestAppContext) {
    app.update(crate::init);
    let (view, visual) = app.add_window_view(|window, cx| SurfaceHarness {
        input: cx.new(|cx| InputState::new(window, cx)),
    });
    visual.update(|window, cx| {
        Theme::update(cx, |theme| theme.font_size = px(24.));
        window.set_rem_size(px(24.));
        for mode in [ThemeMode::Dark, ThemeMode::Light, ThemeMode::System] {
            view.update(cx, |_, cx| {
                apply_app_theme(mode, AppColorScheme::Dustterm, window.appearance(), cx);
            });
            assert_eq!(Theme::global(cx).font_size, px(24.));
            let theme = ThemeTokens::current(window, cx);
            assert!(theme.metrics.control_height >= theme.text_body + theme.metrics.gap);
            assert!(theme.metrics.row_height >= theme.metrics.icon_size + theme.metrics.gap);
        }
    });
}

#[gpui_kit::test]
fn monitor_usage_color_and_shared_surface_helpers_follow_semantic_tokens(app: &mut TestAppContext) {
    app.update(crate::init);
    let (_, visual) = app.add_window_view(|window, cx| SurfaceHarness {
        input: cx.new(|cx| InputState::new(window, cx)),
    });
    visual.update(|window, cx| {
        let theme = ThemeTokens::current(window, cx);
        assert_eq!(theme.monitor_usage_color(0.0), theme.accent);
        assert_eq!(theme.monitor_usage_color(74.9), theme.accent);
        assert_eq!(theme.monitor_usage_color(75.0), theme.warning);
        assert_eq!(theme.monitor_usage_color(89.9), theme.warning);
        assert_eq!(theme.monitor_usage_color(90.0), theme.error);
        assert_eq!(theme.monitor_usage_color(f64::NAN), theme.accent);
        let _tabs = super::segmented_tab_bar(theme);
        let _empty = super::panel_empty_state(
            theme,
            gpui_kit::assets::IconName::Inbox,
            "No items".into(),
            Some("Test text 3".into()),
        );
    });
}
