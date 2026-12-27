
use gpui_kit::{KeyDownEvent, Keystroke};
use dustterm_terminal::copy_mode::CopyModeKey;

use super::{KeyboardCopyMode, copy_key, copy_witness_expired};
use crate::root::{copy_test_frames::frame, terminal_viewport::copy_frame_matches};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{identity::SessionId, sessions::SessionOwner};
use dustterm_terminal::{
    copy_mode::{CopyModeAction, CopyModeExitReason, CopyModeState},
    snapshot::{
        RenderSnapshot, TerminalAttributes, TerminalColor, TerminalRow, TerminalRun, TerminalStyle,
    },
};

fn visible_copy_frame() -> RenderSnapshot {
    let mut captured = frame(SessionId::new(), Default::default());
    captured.rows = vec![TerminalRow {
        viewport_row: 0,
        absolute_line: 0,
        wrapped: false,
        runs: vec![TerminalRun {
            start_column: 0,
            end_column: 6,
            text: "before".into(),
            cell_spans: Default::default(),
            hyperlink: None,
            style: TerminalStyle {
                foreground: TerminalColor::DefaultForeground,
                background: TerminalColor::DefaultBackground,
                underline_color: None,
                attributes: TerminalAttributes::default(),
            },
        }]
        .into(),
    }]
    .into();
    captured
}

#[test]
fn changed_visible_row_exits_copy_mode_with_reason() {
    let captured = visible_copy_frame();
    let mut state = CopyModeState::new(&captured);
    assert!(!copy_witness_expired(&state));
    let mut changed = captured.clone();
    changed.revision += 1;
    let row = &mut std::sync::Arc::make_mut(&mut changed.rows)[0];
    std::sync::Arc::make_mut(&mut row.runs)[0].text = "replacement".into();
    assert_eq!(state.resume(&changed), CopyModeAction::Exit);
    assert!(copy_witness_expired(&state));
    assert!(!copy_frame_matches(&captured, &changed));
}

#[test]
fn ordinary_escape_and_late_scroll_have_distinct_copy_outcomes() {
    let captured = visible_copy_frame();
    let mut state = CopyModeState::new(&captured);
    assert_eq!(
        state.handle_key(CopyModeKey::Escape, &captured),
        CopyModeAction::Exit
    );
    assert_eq!(state.exit_reason(), Some(CopyModeExitReason::User));
    assert!(!copy_witness_expired(&state));
    let mut moved = captured.clone();
    moved.scrollback_offset += 1;
    assert!(!copy_frame_matches(&captured, &moved));
}

#[test]
fn copy_mode_resolves_control_and_shift_independently() {
    let mut control = KeyDownEvent {
        keystroke: Keystroke::parse("ctrl-v").unwrap(),
        is_held: false,
        prefer_character_input: false,
    };
    control.keystroke.key_char = Some("\u{16}".into());
    assert_eq!(copy_key(&control), Some(CopyModeKey::Control('v')));

    let shifted = KeyDownEvent {
        keystroke: Keystroke::parse("shift-v").unwrap(),
        is_held: false,
        prefer_character_input: true,
    };
    assert_eq!(copy_key(&shifted), Some(CopyModeKey::Character('V')));
    let escape = KeyDownEvent {
        keystroke: Keystroke::parse("escape").unwrap(),
        is_held: false,
        prefer_character_input: false,
    };
    assert_eq!(copy_key(&escape), Some(CopyModeKey::Escape));
}

#[test]
fn overlay_label_follows_selection_only_for_its_binding() {
    let binding = UiSessionBinding {
        session_id: SessionId::new(),
        owner: SessionOwner::Service {
            name: "test".to_owned(),
        },
        session_generation: 1,
    };
    let frame = dustterm_terminal::TerminalEngine::new(
        binding.session_id.clone(),
        Default::default(),
        Default::default(),
    )
    .unwrap()
    .render_snapshot(Default::default());
    let mut mode = KeyboardCopyMode {
        binding: binding.clone(),
        state: CopyModeState::new(&frame),
        pending_offset: None,
    };
    assert_eq!(
        mode.overlay_label(&binding),
        Some(crate::locale::text("COPY"))
    );
    for (key, en) in [
        (CopyModeKey::Character('v'), "CHAR"),
        (CopyModeKey::Character('V'), "LINE"),
        (CopyModeKey::Control('v'), "BLOCK"),
        (CopyModeKey::Control('v'), "COPY"),
    ] {
        mode.state.handle_key(key, &frame);
        assert_eq!(mode.overlay_label(&binding), Some(crate::locale::text(en)));
    }
    let reconnected = UiSessionBinding {
        session_generation: 2,
        ..binding
    };
    assert_eq!(mode.overlay_label(&reconnected), None);
}
