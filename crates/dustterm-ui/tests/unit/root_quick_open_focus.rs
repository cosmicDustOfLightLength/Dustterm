
use gpui_kit::{MouseButton, TestAppContext, base::active_focus_trap, point, px};

use std::sync::Arc;

use super::{
    EmptyConfiguration, EmptyHosts, NoRemote, fixture, fixture_with_configuration_and_services,
    saved_sftp_host, settle,
};
use crate::features::quick_open::QuickOpenMode;
use dustterm_application::connections::management::HostManagementService;
use dustterm_domain::identity::HostId;

#[gpui_kit::test]
fn quick_open_tab_stays_modal_and_escape_restores_trigger(app: &mut TestAppContext) {
    let (runtime, root, _, visual) = fixture(app);
    settle(&runtime, visual);
    let origin = visual.update(|window, app| {
        window.draw(app).clear(app);
        window.focus_next(app);
        let origin = window.focused(app).unwrap();
        assert_ne!(origin, root.read(app).focus_handle);
        origin
    });
    for (mode, binding) in [
        (QuickOpenMode::QuickOpen, "ctrl-p"),
        (QuickOpenMode::CommandPalette, "ctrl-shift-p"),
    ] {
        let opening_key = gpui_kit::Keystroke::parse(binding).unwrap();
        visual.update(|window, app| {
            root.update(app, |root, cx| {
                root.keybinding_runtime
                    .remember_terminal_shortcut_key(&opening_key);
                root.open_quick_open(mode, window, cx);
            });
        });
        settle(&runtime, visual);
        visual.update(|window, app| window.draw(app).clear(app));
        for key in ["tab", "shift-tab", "tab", "shift-tab"] {
            visual.simulate_keystrokes(key);
            settle(&runtime, visual);
            visual.update(|window, app| {
                window.draw(app).clear(app);
                assert!(
                    active_focus_trap(window, app).is_some(),
                );
                assert!(
                    !origin.is_focused(window),
                );
            });
        }
        visual.simulate_keystrokes("escape");
        settle(&runtime, visual);
        visual.update(|window, app| {
            window.draw(app).clear(app);
            assert!(!root.read(app).quick_open_modal_open);
            assert!(origin.is_focused(window));
            assert!(
                !root
                    .read(app)
                    .keybinding_runtime
                    .is_terminal_shortcut_repeat(&opening_key),
            );
        });
    }
}

#[gpui_kit::test]
fn quick_open_host_selection_restores_trigger_without_connecting(app: &mut TestAppContext) {
    let host_id = HostId::new();
    let saved = saved_sftp_host(host_id.clone());
    let (runtime, root, sessions, visual) = fixture_with_configuration_and_services(
        app,
        Arc::new(EmptyConfiguration),
        move |services| {
            services.with_connections(
                HostManagementService::new(Arc::new(EmptyHosts { saved: vec![saved] })),
                Arc::new(NoRemote),
            )
        },
    );
    settle(&runtime, visual);
    let origin = visual.update(|window, app| {
        window.draw(app).clear(app);
        window.focus_next(app);
        let origin = window.focused(app).unwrap();
        root.update(app, |root, cx| {
            root.open_quick_open(QuickOpenMode::QuickOpen, window, cx)
        });
        origin
    });
    settle(&runtime, visual);
    visual.simulate_input(host_id.as_str());
    settle(&runtime, visual);
    visual.simulate_keystrokes("enter");
    settle(&runtime, visual);
    visual.update(|window, app| {
        window.draw(app).clear(app);
        assert!(!root.read(app).quick_open_modal_open);
        assert_eq!(root.read(app).selected_host_id.as_ref(), Some(&host_id));
        assert!(origin.is_focused(window));
    });
    assert!(
        sessions.creates.lock().unwrap().is_empty(),
    );
}

#[gpui_kit::test]
fn quick_open_outside_click_dismisses_and_restores_trigger_focus(app: &mut TestAppContext) {
    let (runtime, root, _, visual) = fixture(app);
    settle(&runtime, visual);
    let origin = visual.update(|window, app| {
        window.draw(app).clear(app);
        window.focus_next(app);
        let origin = window.focused(app).unwrap();
        assert_ne!(origin, root.read(app).focus_handle);
        origin
    });

    for mode in [QuickOpenMode::CommandPalette, QuickOpenMode::QuickOpen] {
        visual.update(|window, app| {
            root.update(app, |root, cx| root.open_quick_open(mode, window, cx));
        });
        settle(&runtime, visual);
        visual.update(|window, app| window.draw(app).clear(app));

        let modal_bounds = visual
            .debug_bounds("quick-open-modal")
            .unwrap();
        let inside_position = modal_bounds.origin + point(px(120.), px(18.));
        visual.simulate_mouse_move(inside_position, None, Default::default());
        visual.update(|window, app| window.draw(app).clear(app));
        visual.simulate_mouse_down(inside_position, MouseButton::Left, Default::default());
        visual.update(|window, app| window.draw(app).clear(app));
        visual.simulate_mouse_up(inside_position, MouseButton::Left, Default::default());
        settle(&runtime, visual);
        visual.update(|window, app| {
            window.draw(app).clear(app);
            assert!(
                root.read(app).quick_open_modal_open,
            );
            assert!(
                root.read(app)
                    .quick_open_view
                    .as_ref()
                    .is_some_and(|view| view.read(app).is_open()),
            );
        });

        let outside_position = point(px(8.), px(8.));
        assert!(
            !modal_bounds.contains(&outside_position),
        );
        visual.simulate_mouse_move(outside_position, None, Default::default());
        visual.update(|window, app| window.draw(app).clear(app));
        visual.simulate_mouse_down(outside_position, MouseButton::Left, Default::default());
        visual.update(|window, app| window.draw(app).clear(app));
        visual.simulate_mouse_up(outside_position, MouseButton::Left, Default::default());
        settle(&runtime, visual);
        visual.update(|window, app| {
            window.draw(app).clear(app);
            assert!(
                !root.read(app).quick_open_modal_open,
            );
            assert!(
                root.read(app)
                    .quick_open_view
                    .as_ref()
                    .is_some_and(|view| !view.read(app).is_open()),
            );
            assert!(
                active_focus_trap(window, app).is_none(),
            );
            assert!(
                origin.is_focused(window),
            );
        });
    }
}
