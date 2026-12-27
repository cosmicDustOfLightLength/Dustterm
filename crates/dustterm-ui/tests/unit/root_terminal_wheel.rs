
use gpui_kit::{ScrollDelta, TouchPhase, point, px};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};
use dustterm_terminal::{
    input::{
        KeyPhase, TerminalInputEvent, TerminalKeyEvent, WheelDispatch, encode_input, route_wheel,
    },
    snapshot::{MouseTrackingMode, TerminalModes},
};

use crate::root::terminal_wheel::{
    TerminalWheelRequest, TerminalWheelState, accumulate, dispatch_for_input_target,
};

fn binding(session_id: SessionId, generation: u64) -> UiSessionBinding {
    UiSessionBinding {
        session_id,
        owner: SessionOwner::Ui {
            tab_id: TabId::new(),
            pane_id: PaneId::new(),
        },
        session_generation: generation,
    }
}

fn request(binding: UiSessionBinding, delta: ScrollDelta) -> TerminalWheelRequest {
    TerminalWheelRequest {
        snapshot_session_id: binding.session_id.clone(),
        binding,
        snapshot_size: Default::default(),
        delta,
        phase: TouchPhase::Moved,
        line_height: px(20.0),
        shift: false,
        modifiers: Default::default(),
        mouse_tracking: MouseTrackingMode::None,
        alternate_screen: false,
        alternate_scroll: false,
        application_cursor: false,
        screen_epoch: 0,
        conpty_mouse_recovery: false,
        sgr_mouse: false,
        kitty_keyboard_flags: 0,
        cell: Some((0, 0)),
    }
}

fn modes(
    mouse_tracking: MouseTrackingMode,
    alternate_screen: bool,
    alternate_scroll: bool,
) -> TerminalModes {
    TerminalModes {
        mouse_tracking,
        alternate_screen,
        alternate_scroll,
        ..TerminalModes::default()
    }
}

fn route(vertical: i32, horizontal: i32, modes: TerminalModes, shift: bool) -> WheelDispatch {
    route_wheel(vertical, horizontal, modes, shift)
}

#[test]
fn fractional_delta_does_not_cross_conpty_recovery_behavior() {
    let session_id = SessionId::new();
    let mut state = TerminalWheelState::default();
    let first = binding(session_id, 1);
    assert_eq!(
        accumulate(
            &mut state,
            &request(first.clone(), ScrollDelta::Lines(point(0.0, 0.75))),
            false,
        )
        .vertical,
        0
    );
    assert_eq!(
        accumulate(
            &mut state,
            &request(first, ScrollDelta::Lines(point(0.0, 0.5))),
            true,
        )
        .vertical,
        0
    );
}

#[test]
fn fractional_delta_does_not_cross_binding_generations() {
    let session_id = SessionId::new();
    let mut state = TerminalWheelState::default();
    let first = binding(session_id.clone(), 7);
    let next = UiSessionBinding {
        session_id,
        owner: first.owner.clone(),
        session_generation: 8,
    };

    assert_eq!(
        accumulate(
            &mut state,
            &request(first, ScrollDelta::Lines(point(0.0, 0.75))),
            false,
        )
        .vertical,
        0
    );
    assert_eq!(
        accumulate(
            &mut state,
            &request(next, ScrollDelta::Lines(point(0.0, 0.5))),
            false,
        )
        .vertical,
        0
    );
}

#[test]
fn fractional_delta_does_not_cross_screen_epochs() {
    let mut state = TerminalWheelState::default();
    let binding = binding(SessionId::new(), 7);
    let first = request(binding.clone(), ScrollDelta::Lines(point(0.0, 0.75)));
    let mut second = request(binding, ScrollDelta::Lines(point(0.0, 0.5)));
    second.screen_epoch = first.screen_epoch.wrapping_add(1);
    assert_eq!(accumulate(&mut state, &first, false).vertical, 0);
    assert_eq!(accumulate(&mut state, &second, false).vertical, 0);
}

#[test]
fn tracking_and_shift_choose_distinct_routes() {
    assert_eq!(
        route(
            2,
            1,
            modes(MouseTrackingMode::ButtonMotion, false, false),
            false
        ),
        WheelDispatch::Mouse {
            vertical: 2,
            horizontal: 1,
        }
    );
    assert_eq!(
        route(
            2,
            1,
            modes(MouseTrackingMode::ButtonMotion, false, false),
            true
        ),
        WheelDispatch::Scrollback { lines: 2 }
    );
}

#[test]
fn shifted_platform_axis_remapping_still_scrolls_terminal_history() {
    assert_eq!(
        route(
            0,
            3,
            modes(MouseTrackingMode::ButtonMotion, false, false),
            true
        ),
        WheelDispatch::Scrollback { lines: 3 }
    );
    assert_eq!(
        route(
            0,
            3,
            modes(MouseTrackingMode::ButtonMotion, true, false),
            true
        ),
        WheelDispatch::Scrollback { lines: 3 }
    );
}

#[test]
fn exited_history_uses_local_scrollback_despite_stale_tui_modes() {
    let steps = crate::root::terminal_wheel::accumulator::TerminalWheelSteps {
        vertical: 2,
        horizontal: 1,
    };
    let tracked = modes(MouseTrackingMode::AnyMotion, true, true);
    assert_eq!(
        dispatch_for_input_target(steps, tracked, false, false),
        WheelDispatch::Scrollback { lines: 2 }
    );
    assert_eq!(
        dispatch_for_input_target(steps, tracked, true, false),
        WheelDispatch::Scrollback { lines: 2 }
    );
    assert_eq!(
        dispatch_for_input_target(steps, tracked, false, true),
        WheelDispatch::Mouse {
            vertical: 2,
            horizontal: 1,
        }
    );
    let recovered = TerminalModes {
        alternate_screen: true,
        alternate_scroll: true,
        conpty_mouse_recovery: true,
        ..TerminalModes::default()
    };
    assert_eq!(
        dispatch_for_input_target(steps, recovered, false, false),
        WheelDispatch::Scrollback { lines: 2 }
    );
}

#[test]
fn alternate_screen_never_fakes_scrollback() {
    assert_eq!(
        route(1, 0, modes(MouseTrackingMode::None, true, false), false),
        WheelDispatch::Ignore
    );
    assert_eq!(
        route(
            1,
            0,
            modes(MouseTrackingMode::AnyMotion, true, false),
            false
        ),
        WheelDispatch::Mouse {
            vertical: 1,
            horizontal: 0,
        }
    );
    assert_eq!(
        route(1, 0, modes(MouseTrackingMode::AnyMotion, true, false), true),
        WheelDispatch::Scrollback { lines: 1 }
    );
}

#[test]
fn mouse_reports_are_capped_per_axis() {
    assert_eq!(
        route(
            i32::MAX,
            i32::MIN,
            modes(MouseTrackingMode::AnyMotion, false, false),
            false
        ),
        WheelDispatch::Mouse {
            vertical: 32,
            horizontal: -32,
        }
    );
}

#[test]
fn horizontal_only_input_is_not_rewritten_as_vertical_scrollback() {
    assert_eq!(
        route(0, 3, modes(MouseTrackingMode::None, false, false), false),
        WheelDispatch::Ignore
    );
}

#[test]
fn non_mouse_alternate_screen_keeps_1007_arrow_fallback() {
    assert_eq!(
        route(1, 0, modes(MouseTrackingMode::None, true, true), false),
        WheelDispatch::AlternateScroll {
            key: dustterm_terminal::input::TerminalKey::Up,
            count: 1,
        }
    );
    assert_eq!(
        route(1, 0, modes(MouseTrackingMode::None, true, false), false),
        WheelDispatch::Ignore
    );
    assert_eq!(
        route(
            2,
            0,
            modes(MouseTrackingMode::ButtonMotion, true, true),
            false
        ),
        WheelDispatch::Mouse {
            vertical: 2,
            horizontal: 0,
        }
    );
}

#[test]
fn alternate_scroll_preserves_signed_multi_step_counts() {
    use dustterm_terminal::input::TerminalKey;

    for (vertical, key, count) in [(4, TerminalKey::Up, 4), (-3, TerminalKey::Down, 3)] {
        assert_eq!(
            route(
                vertical,
                2,
                modes(MouseTrackingMode::None, true, true),
                false
            ),
            WheelDispatch::AlternateScroll { key, count },
        );
    }
}

#[test]
fn alternate_scroll_caps_extreme_counts_and_ignores_zero() {
    use dustterm_terminal::input::TerminalKey;

    for (vertical, key) in [(i32::MAX, TerminalKey::Up), (i32::MIN, TerminalKey::Down)] {
        assert_eq!(
            route(
                vertical,
                0,
                modes(MouseTrackingMode::None, true, true),
                false
            ),
            WheelDispatch::AlternateScroll { key, count: 32 },
        );
    }
    assert_eq!(
        route(0, 0, modes(MouseTrackingMode::None, true, true), false),
        WheelDispatch::Ignore,
    );
}

#[test]
fn alternate_scroll_key_obeys_application_cursor_mode() {
    let WheelDispatch::AlternateScroll { key, count } =
        route(1, 0, modes(MouseTrackingMode::None, true, true), false)
    else {
        panic!("alternate scroll should be a terminal cursor key");
    };
    assert_eq!(count, 1);
    for (application_cursor, expected) in [(false, b"\x1b[A".as_slice()), (true, b"\x1bOA")] {
        let modes = TerminalModes {
            alternate_screen: true,
            alternate_scroll: true,
            application_cursor,
            ..TerminalModes::default()
        };
        let event = TerminalInputEvent::Key(TerminalKeyEvent {
            key,
            phase: KeyPhase::Press,
            modifiers: Default::default(),
        });
        assert_eq!(encode_input(&event, modes).as_deref(), Some(expected));
    }
}

#[test]
fn alternate_scroll_ignores_horizontal_while_shift_forces_local_scrollback() {
    assert_eq!(
        route(0, 2, modes(MouseTrackingMode::None, true, true), false),
        WheelDispatch::Ignore
    );
    assert_eq!(
        route(
            1,
            0,
            modes(MouseTrackingMode::ButtonMotion, true, true),
            true
        ),
        WheelDispatch::Scrollback { lines: 1 }
    );
}

#[test]
fn conpty_narrow_capability_recovers_only_alt_screen_vertical_wheel() {
    let recovered = TerminalModes {
        alternate_screen: true,
        alternate_scroll: true,
        conpty_mouse_recovery: true,
        ..TerminalModes::default()
    };
    assert_eq!(
        route(3, 2, recovered, false),
        WheelDispatch::Mouse {
            vertical: 3,
            horizontal: 0,
        }
    );
    assert_eq!(
        route(-40, 0, recovered, false),
        WheelDispatch::Mouse {
            vertical: -32,
            horizontal: 0,
        }
    );
    assert_eq!(route(0, 2, recovered, false), WheelDispatch::Ignore);
    assert_eq!(
        route(1, 0, recovered, true),
        WheelDispatch::Scrollback { lines: 1 }
    );
    assert_eq!(
        route(
            3,
            2,
            TerminalModes {
                mouse_tracking: MouseTrackingMode::ButtonMotion,
                ..recovered
            },
            false
        ),
        WheelDispatch::Mouse {
            vertical: 3,
            horizontal: 2,
        }
    );
    let explicit_1007_disabled = TerminalModes {
        conpty_mouse_recovery: false,
        ..recovered
    };
    assert_eq!(
        route(3, 0, explicit_1007_disabled, false),
        WheelDispatch::AlternateScroll {
            key: dustterm_terminal::input::TerminalKey::Up,
            count: 3,
        }
    );
    assert_eq!(
        route(
            3,
            0,
            TerminalModes {
                alternate_screen: true,
                alternate_scroll: false,
                conpty_mouse_recovery: false,
                ..TerminalModes::default()
            },
            false
        ),
        WheelDispatch::Ignore
    );
    assert_eq!(
        route(
            3,
            0,
            TerminalModes {
                alternate_scroll: false,
                ..recovered
            },
            false
        ),
        WheelDispatch::Ignore
    );
    assert_eq!(
        route(
            3,
            0,
            TerminalModes {
                alternate_screen: false,
                conpty_mouse_recovery: true,
                ..TerminalModes::default()
            },
            false
        ),
        WheelDispatch::Scrollback { lines: 3 }
    );
}
