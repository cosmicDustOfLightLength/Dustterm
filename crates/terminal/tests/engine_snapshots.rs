
use dustterm_domain::identity::SessionId;
use dustterm_domain::sessions::TerminalSize;
use dustterm_terminal::engine::{TerminalEngine, TerminalLimits, TerminalResizePolicy};
use dustterm_terminal::snapshot::{
    MouseTrackingMode, PlainTextSnapshotRequest, RenderSnapshot, RenderSnapshotRequest,
    SelectionViewport, TerminalColor, TerminalPalette, TerminalPoint, TerminalRgb,
    TerminalRowWitness, TerminalSearchRequest, TerminalSelection, TerminalSelectionKind,
    TerminalSelectionSide,
};

fn engine(columns: u16, rows: u16) -> TerminalEngine {
    let size = TerminalSize::new(columns, rows, 0, 0).expect("positive terminal grid");
    TerminalEngine::new(SessionId::new(), size, TerminalLimits::default()).expect("bounded engine")
}

fn engine_with_resize_policy(
    columns: u16,
    rows: u16,
    policy: TerminalResizePolicy,
) -> TerminalEngine {
    let size = TerminalSize::new(columns, rows, 0, 0).expect("positive terminal grid");
    TerminalEngine::new_with_resize_policy(
        SessionId::new(),
        size,
        TerminalLimits::default(),
        policy,
    )
    .expect("bounded engine with transport resize policy")
}

/// Capture the exact source row alongside a point so async selection can reject content that moved into its old screen slot.
fn selection_viewport(snapshot: &RenderSnapshot, point: TerminalPoint) -> SelectionViewport {
    selection_viewport_with_side(snapshot, point, None)
}

fn selection_viewport_with_side(
    snapshot: &RenderSnapshot,
    point: TerminalPoint,
    endpoint_side: Option<TerminalSelectionSide>,
) -> SelectionViewport {
    let viewport_row = i128::from(point.line) + snapshot.scrollback_offset as i128;
    let endpoint_row_witness = usize::try_from(viewport_row)
        .ok()
        .and_then(|row| snapshot.rows.get(row))
        .map(|row| row.witness());
    SelectionViewport {
        size: snapshot.size,
        scrollback_offset: snapshot.scrollback_offset,
        scroll_origin: snapshot.scroll_origin,
        grid_epoch: snapshot.grid_epoch,
        endpoint_row_witness,
        endpoint_side,
    }
}

#[test]
fn diagnostic_cursor_position_is_read_only_and_matches_live_cursor() {
    let mut terminal = engine(8, 2);
    terminal.process_output(b"abc");
    let revision = terminal.revision();

    assert_eq!(terminal.diagnostic_cursor_position(), (0, 3));
    assert_eq!(terminal.revision(), revision);
}

#[test]
fn diagnostic_cursor_position_preserves_scrollback_view() {
    let mut terminal = engine(8, 2);
    terminal.process_output(b"one\r\ntwo\r\nthree");
    let visible = PlainTextSnapshotRequest {
        include_scrollback: false,
        max_lines: 2,
        max_bytes: Some(128),
    };
    let live_text = terminal.plaintext_snapshot(visible).text;
    terminal.scroll(1);
    let scrolled_text = terminal.plaintext_snapshot(visible).text;
    assert_ne!(
        scrolled_text, live_text,
        "fixture must create a scrollback viewport"
    );

    let revision = terminal.revision();
    let _ = terminal.diagnostic_cursor_position();

    assert_eq!(terminal.revision(), revision);
    assert_eq!(
        terminal.plaintext_snapshot(visible).text,
        scrolled_text,
        "diagnostic sampling must not alter the selected viewport"
    );
}

#[test]
fn output_chunks_preserve_utf8_and_ansi_state() {
    let mut engine = engine(20, 2);
    engine.process_output(b"caf\xc3");
    engine.process_output(b"\xa9\x1b[31mred\x1b[0m");

    let snapshot = engine.plaintext_snapshot(PlainTextSnapshotRequest {
        include_scrollback: false,
        max_lines: 2,
        max_bytes: Some(128),
    });

    assert!(
        snapshot.text.contains("caféred"),
        "actual text: {:?}",
        snapshot.text
    );
}

#[test]
fn directory_notifications_update_snapshot_metadata_without_visible_output() {
    let mut engine = engine(20, 2);
    let before = engine.render_snapshot(RenderSnapshotRequest::default());
    assert_eq!(before.current_working_directory, None);
    engine.process_output(b"\x1b]7;file:///srv/%E4%B8%AD%20%23%25\x07");
    let after = engine.render_snapshot(RenderSnapshotRequest::default());
    assert!(after.revision > before.revision);
    assert_eq!(
        after.current_working_directory.as_deref(),
        Some("/srv/\u{4e2d} #%")
    );
    assert_eq!(after.session_id, before.session_id);
    assert!(
        engine
            .plaintext_snapshot(PlainTextSnapshotRequest {
                include_scrollback: false,
                max_lines: 2,
                max_bytes: Some(128),
            })
            .text
            .trim()
            .is_empty()
    );

    engine.process_output(b"\x1b]7;file:///bad%00path\x07");
    assert_eq!(
        engine
            .render_snapshot(RenderSnapshotRequest::default())
            .current_working_directory
            .as_deref(),
        Some("/srv/\u{4e2d} #%"),
    );
}

#[test]
fn reconnect_clears_directory_and_partial_notifications() {
    let mut terminal = engine(20, 2);
    terminal.process_output(b"\x1b]7;file:///old\x07\x1b]7;file:///partial");
    let old_revision = terminal.revision();
    terminal.reset_for_reconnect().expect("reset engine");
    terminal.process_output(b"\x07");
    let snapshot = terminal.render_snapshot(RenderSnapshotRequest::default());
    assert!(snapshot.revision > old_revision);
    assert_eq!(snapshot.current_working_directory, None);

    let mut another = engine(20, 2);
    another.process_output(b"\x1b]7;file:///other\x07");
    assert_eq!(
        terminal
            .render_snapshot(RenderSnapshotRequest::default())
            .current_working_directory,
        None
    );
    assert_eq!(
        another
            .render_snapshot(RenderSnapshotRequest::default())
            .current_working_directory
            .as_deref(),
        Some("/other")
    );
}

#[test]
fn plaintext_budget_keeps_tail_and_reports_actual_line() {
    let mut engine = engine(12, 2);
    engine.process_output("one\r\ntwo\r\nthree\r\n\u{56db}\u{5c3e}".as_bytes());

    let snapshot = engine.plaintext_snapshot(PlainTextSnapshotRequest {
        include_scrollback: true,
        max_lines: 20,
        max_bytes: Some(4),
    });

    assert_eq!(snapshot.text, "\u{5c3e}");
    assert_eq!(snapshot.line_count, 1);
    assert!(snapshot.truncated);
    assert!(snapshot.first_line >= 0);
}

#[test]
fn dirty_rows_union_multiple_output_chunks() {
    let mut engine = engine(12, 3);
    let baseline = engine
        .render_snapshot(RenderSnapshotRequest::default())
        .revision;
    engine.process_output(b"first");
    engine.process_output(b"\x1b[2;1Hsecond");

    let snapshot = engine.render_snapshot(RenderSnapshotRequest {
        since_revision: Some(baseline),
    });

    assert!(
        snapshot.dirty_rows.contains(&0),
        "dirty rows: {:?}",
        snapshot.dirty_rows
    );
    assert!(
        snapshot.dirty_rows.contains(&1),
        "dirty rows: {:?}",
        snapshot.dirty_rows
    );
}

#[test]
fn alternate_scroll_mode_tracks_dec_private_mode_1007() {
    let mut terminal = engine(12, 2);
    terminal.process_output(b"\x1b[?1007h");
    assert!(
        terminal
            .render_snapshot(RenderSnapshotRequest::default())
            .modes
            .alternate_scroll
    );

    terminal.process_output(b"\x1b[?1007l");
    assert!(
        !terminal
            .render_snapshot(RenderSnapshotRequest::default())
            .modes
            .alternate_scroll
    );
}

#[test]
fn screen_epoch_distinguishes_reentry_without_tracking_ordinary_output() {
    let mut terminal = engine(12, 4);
    let initial = terminal.input_modes().screen_epoch;
    terminal.process_output(b"\x1b[?1049h");
    let first = terminal.input_modes();
    assert!(first.alternate_screen);
    assert_ne!(first.screen_epoch, initial);
    terminal.process_output(b"abc\x1b[?1049h\x1b[2;3r\x1b[2;1H\x1b[1S");
    assert_eq!(terminal.input_modes().screen_epoch, first.screen_epoch);
    terminal.process_output(b"\x1b[?1049l\x1b[?1049h");
    let second = terminal.input_modes();
    assert!(second.alternate_screen);
    assert_ne!(second.screen_epoch, first.screen_epoch);
    let old_wheel = dustterm_terminal::input::TerminalInputEvent::Wheel {
        event: dustterm_terminal::input::WheelInput::Alternate(
            dustterm_terminal::input::TerminalKey::Up,
        ),
        modes: first,
    };
    assert!(dustterm_terminal::input::encode_input(&old_wheel, first).is_some());
    assert_eq!(
        dustterm_terminal::input::encode_input(&old_wheel, second),
        None
    );
    assert_eq!(
        terminal
            .render_snapshot(RenderSnapshotRequest::default())
            .modes
            .screen_epoch,
        second.screen_epoch
    );
    terminal.process_output(b"\x1bc\x1b[?1049h");
    assert_ne!(terminal.input_modes().screen_epoch, second.screen_epoch);
}

#[test]
fn conpty_alternate_scroll_keeps_default_explicit_and_ris_behavior() {
    let mut conpty = engine_with_resize_policy(12, 2, TerminalResizePolicy::ConPty);
    let initial = conpty
        .render_snapshot(RenderSnapshotRequest::default())
        .modes;
    assert!(!initial.conpty_mouse_recovery);
    assert!(initial.alternate_scroll);
    assert_eq!(initial.mouse_tracking, MouseTrackingMode::None);

    conpty.process_output(b"\x1b[?1049h");
    let alt = conpty
        .render_snapshot(RenderSnapshotRequest::default())
        .modes;
    assert!(alt.alternate_screen);
    assert!(alt.alternate_scroll);
    assert!(!alt.conpty_mouse_recovery);

    conpty.process_output(b"\x1b[?1007l");
    assert!(
        !conpty
            .render_snapshot(RenderSnapshotRequest::default())
            .modes
            .alternate_scroll
    );
    conpty.process_output(b"\x1b[?1007h");
    assert!(
        conpty
            .render_snapshot(RenderSnapshotRequest::default())
            .modes
            .alternate_scroll
    );
    conpty.process_output(b"\x1bc\x1b[?1049h");
    let reset_modes = conpty
        .render_snapshot(RenderSnapshotRequest::default())
        .modes;
    assert!(reset_modes.alternate_screen);
    assert!(reset_modes.alternate_scroll);
    assert!(!reset_modes.conpty_mouse_recovery);
}

#[test]
fn conpty_mouse_recovery_requires_narrow_negotiation_signature() {
    let pi_prefix = b"\x1b[?1049h\x1b[?2004h\x1b[>7u\x1b[?u";
    let mut conpty = engine_with_resize_policy(12, 2, TerminalResizePolicy::ConPty);
    conpty.process_output(b"\x1b[?1049h\x1b[?1h\x1b[?2004h");
    assert!(!conpty.input_modes().conpty_mouse_recovery);

    conpty.process_output(b"\x1b[?1049l");
    conpty.process_output(pi_prefix);
    assert!(!conpty.input_modes().conpty_mouse_recovery);
    conpty.process_output(b"\x1b]4;0;?\x07");
    assert!(conpty.input_modes().conpty_mouse_recovery);

    let mut fragmented = engine_with_resize_policy(12, 2, TerminalResizePolicy::ConPty);
    fragmented.process_output(b"\x1b[?1049h\x1b[?2004h\x1b[>7");
    fragmented.process_output(b"u\x1b[?u\x1b]4;15;?");
    assert!(!fragmented.input_modes().conpty_mouse_recovery);
    fragmented.process_output(b"\x07");
    assert!(fragmented.input_modes().conpty_mouse_recovery);

    let mut generic = engine(12, 2);
    generic.process_output(pi_prefix);
    generic.process_output(b"\x1b]4;0;?\x07");
    assert!(!generic.input_modes().conpty_mouse_recovery);
}

#[test]
fn conpty_mouse_recovery_respects_explicit_disable_exit_and_renegotiation() {
    let mut conpty = engine_with_resize_policy(12, 2, TerminalResizePolicy::ConPty);
    let enable = b"\x1b[?1049h\x1b[?2004h\x1b[>7u\x1b[?u\x1b]4;0;?\x07";
    conpty.process_output(b"\x1b[?1007l");
    conpty.process_output(enable);
    assert!(!conpty.input_modes().conpty_mouse_recovery);
    assert!(!conpty.input_modes().alternate_scroll);

    conpty.process_output(b"\x1b[?1049l\x1b[?1049h\x1b[?2004h\x1b[>7u\x1b[?u\x1b]4;0;?\x07");
    assert!(conpty.input_modes().conpty_mouse_recovery);

    conpty.process_output(b"\x1b[?1007l");
    assert!(!conpty.input_modes().conpty_mouse_recovery);
    assert!(!conpty.input_modes().alternate_scroll);

    conpty.process_output(b"\x1b[?1049l");
    conpty.process_output(enable);
    assert!(conpty.input_modes().conpty_mouse_recovery);
    conpty.process_output(b"\x1b[?1007h");
    assert!(!conpty.input_modes().conpty_mouse_recovery);
    assert!(conpty.input_modes().alternate_scroll);

    conpty.process_output(b"\x1b[?1049l");
    conpty.process_output(enable);
    assert!(conpty.input_modes().conpty_mouse_recovery);
    conpty.process_output(b"\x1b[?1006l");
    assert!(!conpty.input_modes().conpty_mouse_recovery);

    conpty.process_output(b"\x1b[?1049l");
    conpty.process_output(b"\x1b[?1049h\x1b[?2004h");
    assert!(!conpty.input_modes().conpty_mouse_recovery);
    conpty.process_output(enable);
    assert!(conpty.input_modes().conpty_mouse_recovery);

    conpty.process_output(b"\x1bc");
    let reset = conpty.input_modes();
    assert!(!reset.conpty_mouse_recovery);
    assert!(!reset.alternate_screen);
    assert!(reset.alternate_scroll);
}

#[test]
fn generic_row_growth_keeps_alacritty_history_pull_behavior() {
    let mut terminal = engine(52, 15);
    let output = (1..=160)
        .map(|line| format!("R40-LINE-{line:03}\r\n"))
        .collect::<String>();
    terminal.process_output(output.as_bytes());
    let request = PlainTextSnapshotRequest {
        include_scrollback: true,
        max_lines: 512,
        max_bytes: Some(64 * 1024),
    };
    let before = terminal.plaintext_snapshot(request);
    assert_eq!(before.text.matches("R40-LINE-").count(), 160);
    let history_before = before.total_scrollback_lines;
    let cursor_before = terminal.diagnostic_cursor_position();

    terminal
        .resize(TerminalSize::new(52, 17, 0, 0).expect("valid generic row growth"))
        .expect("resize generic terminal");
    let after = terminal.plaintext_snapshot(request);

    assert_eq!(after.total_scrollback_lines, history_before - 2);
    assert_eq!(after.text, before.text);
    assert_eq!(
        terminal.diagnostic_cursor_position(),
        (cursor_before.0 + 2, cursor_before.1)
    );
}

#[test]
fn conpty_row_growth_preserves_history_and_cursor() {
    let mut terminal = engine_with_resize_policy(52, 15, TerminalResizePolicy::ConPty);
    let output = (1..=160)
        .map(|line| format!("R40-LINE-{line:03}\r\n"))
        .collect::<String>();
    terminal.process_output(output.as_bytes());
    let request = PlainTextSnapshotRequest {
        include_scrollback: true,
        max_lines: 512,
        max_bytes: Some(64 * 1024),
    };
    let before = terminal.plaintext_snapshot(request);
    let cursor_before = terminal.diagnostic_cursor_position();
    assert_eq!(before.text.matches("R40-LINE-").count(), 160);

    terminal
        .resize(TerminalSize::new(52, 17, 0, 0).expect("valid ConPTY row growth"))
        .expect("resize ConPTY terminal");
    let after = terminal.plaintext_snapshot(request);

    assert_eq!(after.total_scrollback_lines, before.total_scrollback_lines);
    assert_eq!(after.text.matches("R40-LINE-").count(), 160);
    assert!(!after.truncated);
    assert_eq!(terminal.diagnostic_cursor_position(), cursor_before);

    terminal
        .reset_for_reconnect()
        .expect("reset keeps transport resize policy");
    terminal.process_output(output.as_bytes());
    let before_reconnect_resize = terminal.plaintext_snapshot(request);
    terminal
        .resize(TerminalSize::new(52, 19, 0, 0).expect("valid post-reconnect growth"))
        .expect("resize after reconnect");
    let after_reconnect_resize = terminal.plaintext_snapshot(request);
    assert_eq!(
        after_reconnect_resize.total_scrollback_lines,
        before_reconnect_resize.total_scrollback_lines
    );
    assert_eq!(
        after_reconnect_resize.text.matches("R40-LINE-").count(),
        160
    );
}

#[test]
fn conpty_row_growth_preserves_scrolled_reading_anchor() {
    let mut terminal = engine_with_resize_policy(52, 15, TerminalResizePolicy::ConPty);
    let output = (1..=160)
        .map(|line| format!("R40-ANCHOR-{line:03}\r\n"))
        .collect::<String>();
    terminal.process_output(output.as_bytes());
    terminal.scroll(25);
    let before = terminal.render_snapshot(RenderSnapshotRequest::default());
    assert_eq!(before.scrollback_offset, 25);

    terminal
        .resize(TerminalSize::new(52, 17, 0, 0).expect("row-only growth while reading"))
        .expect("resize scrolled ConPTY grid");
    let after = terminal.render_snapshot(RenderSnapshotRequest::default());
    assert_eq!(after.scrollback_offset, before.scrollback_offset);
    assert_eq!(after.rows[0].absolute_line, before.rows[0].absolute_line);
    assert_eq!(after.rows[0].runs, before.rows[0].runs);
}

#[test]
fn conpty_row_growth_keeps_column_reflow_searchable() {
    let mut terminal = engine_with_resize_policy(6, 2, TerminalResizePolicy::ConPty);
    terminal.process_output(b"abcdefgh");
    terminal
        .resize(TerminalSize::new(4, 4, 0, 0).expect("valid reflow and row-growth size"))
        .expect("reflow under ConPTY policy");

    let result = terminal
        .search(&TerminalSearchRequest {
            query: "efgh".to_owned(),
            case_sensitive: true,
            regex: false,
            backwards: false,
            max_matches: 10,
        })
        .expect("search reflowed ConPTY grid");
    assert_eq!(result.matches.len(), 1);
    assert_eq!(result.matches[0].range.start.column, 0);
    assert_eq!(result.matches[0].range.end.column, 4);
}

#[test]
fn conpty_row_growth_preserves_inactive_primary() {
    let mut terminal = engine_with_resize_policy(16, 2, TerminalResizePolicy::ConPty);
    terminal.process_output(b"primary-01\r\nprimary-02\r\nprimary-03\r\nprimary-04");

    terminal.process_output(b"\x1b[?1049halt-screen");
    terminal
        .resize(TerminalSize::new(16, 4, 0, 0).expect("valid alternate-screen growth"))
        .expect("resize while alternate screen is active");
    assert!(
        terminal
            .render_snapshot(RenderSnapshotRequest::default())
            .modes
            .alternate_screen
    );
    terminal.process_output(b"\x1b[?1049l");

    let snapshot = terminal.plaintext_snapshot(PlainTextSnapshotRequest {
        include_scrollback: true,
        max_lines: 32,
        max_bytes: Some(4096),
    });
    assert!(snapshot.text.contains("primary-01"));
    assert!(snapshot.text.contains("primary-04"));
}

#[test]
fn conpty_row_growth_preserves_selection_text() {
    let mut terminal = engine_with_resize_policy(16, 2, TerminalResizePolicy::ConPty);
    terminal.process_output(b"alpha beta");
    terminal.set_selection(Some(TerminalSelection {
        start: TerminalPoint { line: 0, column: 7 },
        end: TerminalPoint { line: 0, column: 7 },
        kind: TerminalSelectionKind::Word,
    }));
    assert_eq!(terminal.selected_text().as_deref(), Some("beta"));

    terminal
        .resize(TerminalSize::new(16, 4, 0, 0).expect("valid selection-preserving growth"))
        .expect("resize selected ConPTY grid");

    assert_eq!(terminal.selected_text().as_deref(), Some("beta"));
    assert_eq!(
        terminal
            .render_snapshot(RenderSnapshotRequest::default())
            .selection
            .map(|selection| selection.kind),
        Some(TerminalSelectionKind::Word)
    );
}

#[test]
fn word_selection_snapshot_tracks_alacritty_effective_selection_after_resize() {
    let mut terminal = engine(16, 2);
    terminal.process_output(b"alpha beta gamma");
    terminal.set_selection(Some(TerminalSelection {
        start: TerminalPoint { line: 0, column: 7 },
        end: TerminalPoint { line: 0, column: 7 },
        kind: TerminalSelectionKind::Word,
    }));
    let selected = terminal.render_snapshot(RenderSnapshotRequest::default());
    assert_eq!(
        selected.selection.map(|selection| selection.kind),
        Some(TerminalSelectionKind::Word)
    );
    assert_eq!(terminal.selected_text().as_deref(), Some("beta"));

    let resized = TerminalSize::new(8, 2, 0, 0).expect("valid resized grid");
    terminal.resize(resized).expect("resize terminal grid");
    let after_resize = terminal.render_snapshot(RenderSnapshotRequest::default());

    assert_eq!(after_resize.selection, None);
    assert_eq!(terminal.selected_text(), None);
}

#[test]
fn selection_snapshot_projects_effective_range_after_scrollback_trim() {
    let mut terminal = engine(12, 2);
    let output = (0..8)
        .map(|line| format!("trim-{line:02}\r\n"))
        .collect::<String>();
    terminal.process_output(output.as_bytes());
    terminal.select_all();
    let before = terminal.render_snapshot(RenderSnapshotRequest::default());
    let original_selection = before.selection.expect("all visible history is selected");

    assert_eq!(terminal.set_scrollback_limit(1), 1);
    let after = terminal.render_snapshot(RenderSnapshotRequest::default());

    let effective_selection = after
        .selection
        .expect("remaining visible grid still has an effective selection");
    assert_eq!(after.history_size, 1);
    assert_ne!(effective_selection.start, original_selection.start);
    assert!(terminal.selected_text().is_some());
}

#[test]
fn selection_gesture_preserves_anchor_and_rejects_trimmed_revival() {
    let mut terminal = engine(12, 2);
    terminal.set_scrollback_limit(4);
    terminal.process_output(b"anchor");
    let gesture_id = 41;
    let original = TerminalSelection {
        start: TerminalPoint { line: 0, column: 0 },
        end: TerminalPoint { line: 0, column: 5 },
        kind: TerminalSelectionKind::Character,
    };

    assert!(terminal.update_selection_gesture(gesture_id, original));
    assert_eq!(terminal.selected_text().as_deref(), Some("anchor"));
    let anchor_revision = terminal.revision();

    terminal.process_output(b"\r\nline-1\r\nline-2");
    assert!(terminal.update_selection_gesture_at_revision(
        gesture_id,
        TerminalSelection {
            start: original.start,
            end: TerminalPoint { line: 0, column: 5 },
            kind: original.kind,
        },
        Some(anchor_revision),
    ));
    assert!(
        terminal
            .selected_text()
            .as_deref()
            .is_some_and(|text| text.contains("anchor")),
        "same gesture must retain its original Alacritty anchor while output advances"
    );

    let trim_output = (0..16)
        .map(|line| format!("\r\ntrim-{line:02}"))
        .collect::<String>();
    terminal.process_output(trim_output.as_bytes());
    assert_eq!(
        terminal
            .render_snapshot(RenderSnapshotRequest::default())
            .selection,
        None,
        "trimmed anchor must no longer be an effective selection"
    );
    assert!(
        !terminal.update_selection_gesture(
            gesture_id,
            TerminalSelection {
                start: TerminalPoint { line: 0, column: 0 },
                end: TerminalPoint { line: 0, column: 5 },
                kind: TerminalSelectionKind::Character,
            },
        ),
        "the same gesture token must not resurrect its trimmed selection"
    );
    assert_eq!(terminal.selected_text(), None);
    assert_eq!(
        terminal
            .render_snapshot(RenderSnapshotRequest::default())
            .selection,
        None
    );
}

#[test]
fn viewport_selection_start_rebases_after_continuous_output() {
    let mut terminal = engine(16, 2);
    terminal.set_scrollback_limit(8);
    terminal.process_output(b"old-top\r\nold-bottom");
    let painted = terminal.render_snapshot(RenderSnapshotRequest::default());
    let old_row = painted.rows[0].absolute_line;
    assert_eq!(painted.scrollback_offset, 0);

    terminal.process_output(b"\r\nnew-bottom");
    let selection = TerminalSelection {
        start: TerminalPoint {
            line: old_row,
            column: 0,
        },
        end: TerminalPoint {
            line: old_row,
            column: 9,
        },
        kind: TerminalSelectionKind::Character,
    };

    let viewport = selection_viewport(&painted, selection.end);
    assert!(terminal.update_selection_gesture_in_viewport(601, selection, viewport));
    assert_eq!(terminal.selected_text().as_deref(), Some("old-top"));
}

#[test]
fn viewport_selection_start_tracks_read_anchor_during_output() {
    let mut terminal = engine(16, 2);
    terminal.set_scrollback_limit(8);
    terminal.process_output(b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
    terminal.scroll(2);
    let painted = terminal.render_snapshot(RenderSnapshotRequest::default());
    let old_row = painted.rows[0].absolute_line;
    assert_eq!(painted.scrollback_offset, 2);

    terminal.process_output(b"\r\nsix");
    let current = terminal.render_snapshot(RenderSnapshotRequest::default());
    assert_eq!(current.scrollback_offset, painted.scrollback_offset + 1);

    let selection = TerminalSelection {
        start: TerminalPoint {
            line: old_row,
            column: 0,
        },
        end: TerminalPoint {
            line: old_row,
            column: 2,
        },
        kind: TerminalSelectionKind::Character,
    };
    assert!(terminal.update_selection_gesture_in_viewport(
        602,
        selection,
        selection_viewport(&painted, selection.end),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("two"));
}

#[test]
fn viewport_selection_rejects_resized_snapshot_and_keeps_confirmed_selection() {
    let mut terminal = engine(16, 2);
    let painted = terminal.render_snapshot(RenderSnapshotRequest::default());
    let stale = TerminalSelection {
        start: TerminalPoint { line: 0, column: 0 },
        end: TerminalPoint { line: 0, column: 4 },
        kind: TerminalSelectionKind::Character,
    };
    let old_viewport = selection_viewport(&painted, stale.end);

    terminal
        .resize(TerminalSize::new(16, 3, 0, 0).expect("valid resized grid"))
        .expect("resize terminal grid");
    terminal.process_output(b"\x1b[1;1Hconfirmed\x1b[K");
    terminal.set_selection(Some(TerminalSelection {
        start: TerminalPoint { line: 0, column: 0 },
        end: TerminalPoint { line: 0, column: 8 },
        kind: TerminalSelectionKind::Character,
    }));
    assert_eq!(terminal.selected_text().as_deref(), Some("confirmed"));

    assert!(!terminal.update_selection_gesture_in_viewport(603, stale, old_viewport));
    assert_eq!(terminal.selected_text().as_deref(), Some("confirmed"));

    let current = terminal.render_snapshot(RenderSnapshotRequest::default());
    assert!(!terminal.update_selection_gesture_in_viewport(
        603,
        stale,
        selection_viewport(&current, stale.end),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("confirmed"));
}

#[test]
fn viewport_selection_move_after_output_keeps_original_anchor() {
    let mut terminal = engine(16, 2);
    terminal.set_scrollback_limit(8);
    terminal.process_output(b"anchor\r\nbottom");
    let painted = terminal.render_snapshot(RenderSnapshotRequest::default());
    let anchor = TerminalPoint {
        line: painted.rows[0].absolute_line,
        column: 0,
    };
    let start = TerminalSelection {
        start: anchor,
        end: TerminalPoint {
            line: anchor.line,
            column: 5,
        },
        kind: TerminalSelectionKind::Character,
    };
    assert!(terminal.update_selection_gesture_in_viewport(
        604,
        start,
        selection_viewport(&painted, start.end),
    ));

    terminal.process_output(b"\r\nnew-one\r\nnew-two");
    let current = terminal.render_snapshot(RenderSnapshotRequest::default());
    assert!(terminal.update_selection_gesture_in_viewport(
        604,
        TerminalSelection {
            start: anchor,
            end: TerminalPoint {
                line: current.rows[1].absolute_line,
                column: 6,
            },
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport(
            &current,
            TerminalPoint {
                line: current.rows[1].absolute_line,
                column: 6,
            },
        ),
    ));
    let selected = terminal
        .selected_text()
        .expect("active range remains selected");
    assert!(selected.contains("anchor"));
    assert!(selected.contains("new-two"));
}

#[test]
fn viewport_selection_maps_original_row_after_multiple_full_screen_scrolls() {
    let mut terminal = engine(16, 2);
    terminal.set_scrollback_limit(32);
    terminal.process_output(b"original\r\nbottom");
    let painted = terminal.render_snapshot(RenderSnapshotRequest::default());
    let original = TerminalSelection {
        start: TerminalPoint {
            line: painted.rows[0].absolute_line,
            column: 0,
        },
        end: TerminalPoint {
            line: painted.rows[0].absolute_line,
            column: 7,
        },
        kind: TerminalSelectionKind::Character,
    };

    let output = (0..7)
        .map(|line| format!("\r\nnew-{line:02}"))
        .collect::<String>();
    terminal.process_output(output.as_bytes());
    let current = terminal.render_snapshot(RenderSnapshotRequest::default());
    assert_eq!(current.scroll_origin, painted.scroll_origin + 7);

    assert!(terminal.update_selection_gesture_in_viewport(
        605,
        original,
        selection_viewport(&painted, original.end),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("original"));
}

#[test]
fn viewport_selection_rejects_trimmed_row_without_clamping_to_new_content() {
    let mut terminal = engine(16, 2);
    terminal.set_scrollback_limit(2);
    terminal.process_output(b"expired\r\nbottom");
    let painted = terminal.render_snapshot(RenderSnapshotRequest::default());
    let stale = TerminalSelection {
        start: TerminalPoint {
            line: painted.rows[0].absolute_line,
            column: 0,
        },
        end: TerminalPoint {
            line: painted.rows[0].absolute_line,
            column: 6,
        },
        kind: TerminalSelectionKind::Character,
    };
    let old_viewport = selection_viewport(&painted, stale.end);

    let output = (0..7)
        .map(|line| format!("\r\nlatest-{line:02}"))
        .collect::<String>();
    terminal.process_output(output.as_bytes());
    let current = terminal.render_snapshot(RenderSnapshotRequest::default());
    let confirmed = TerminalSelection {
        start: TerminalPoint {
            line: current.rows[1].absolute_line,
            column: 0,
        },
        end: TerminalPoint {
            line: current.rows[1].absolute_line,
            column: 8,
        },
        kind: TerminalSelectionKind::Character,
    };
    terminal.set_selection(Some(confirmed));
    let confirmed_text = terminal.selected_text();

    assert!(!terminal.update_selection_gesture_in_viewport(606, stale, old_viewport));
    assert_eq!(terminal.selected_text(), confirmed_text);
}

#[test]
fn row_witness_ignores_visual_style_changes() {
    let mut terminal = engine(8, 1);
    terminal.process_output(b"\x1b[31mred");
    let snapshot = terminal.render_snapshot(RenderSnapshotRequest::default());
    let row = &snapshot.rows[0];
    let original = row.witness();
    let mut recolored = row.runs.to_vec();
    recolored[0].style.foreground = TerminalColor::Ansi(2);

    assert_eq!(
        *original,
        TerminalRowWitness::from_runs(row.wrapped, &recolored),
    );
}

#[test]
fn stale_selection_gesture_start_preserves_confirmed_selection() {
    let mut terminal = engine(16, 2);
    terminal.set_scrollback_limit(8);
    terminal.process_output(b"confirmed");
    let confirmed = TerminalSelection {
        start: TerminalPoint { line: 0, column: 0 },
        end: TerminalPoint { line: 0, column: 9 },
        kind: TerminalSelectionKind::Character,
    };
    terminal.set_selection(Some(confirmed));
    let stale_revision = terminal
        .render_snapshot(RenderSnapshotRequest::default())
        .revision;

    terminal.process_output(b"\r\nother\r\nmore");
    let before_rejected_start = terminal.revision();
    let stale_press = TerminalSelection {
        start: TerminalPoint { line: 0, column: 0 },
        end: TerminalPoint { line: 0, column: 0 },
        kind: TerminalSelectionKind::Character,
    };
    assert!(
        !terminal.update_selection_gesture_at_revision(301, stale_press, Some(stale_revision),)
    );
    assert_eq!(terminal.revision(), before_rejected_start);
    assert_eq!(terminal.selected_text().as_deref(), Some("confirmed"));

    assert!(
        !terminal.update_selection_gesture_at_revision(301, stale_press, None),
        "a delayed move from a rejected start must remain tombstoned"
    );
    assert_eq!(terminal.selected_text().as_deref(), Some("confirmed"));

    let fresh_revision = terminal
        .render_snapshot(RenderSnapshotRequest::default())
        .revision;
    assert!(terminal.update_selection_gesture_at_revision(
        302,
        TerminalSelection {
            start: TerminalPoint { line: 1, column: 0 },
            end: TerminalPoint { line: 1, column: 4 },
            kind: TerminalSelectionKind::Character,
        },
        Some(fresh_revision),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("more"));
}

#[test]
fn semantic_gesture_accepts_snapshot_after_selection_only_change() {
    let mut terminal = engine(16, 2);
    terminal.process_output(b"alpha beta");
    let mouse_down_revision = terminal
        .render_snapshot(RenderSnapshotRequest::default())
        .revision;
    terminal.set_selection(Some(TerminalSelection {
        start: TerminalPoint { line: 0, column: 0 },
        end: TerminalPoint { line: 0, column: 5 },
        kind: TerminalSelectionKind::Character,
    }));
    assert!(terminal.revision() > mouse_down_revision);

    let word_click = TerminalSelection {
        start: TerminalPoint { line: 0, column: 7 },
        end: TerminalPoint { line: 0, column: 7 },
        kind: TerminalSelectionKind::Word,
    };
    assert!(terminal.update_selection_gesture_at_revision(
        401,
        word_click,
        Some(mouse_down_revision),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("beta"));
}

#[test]
fn viewport_scroll_does_not_invalidate_grid_coordinate_revision() {
    let mut terminal = engine(12, 2);
    terminal.set_scrollback_limit(8);
    terminal.process_output(b"one\r\ntwo\r\nthree\r\nfour");
    let before_scroll = terminal.render_snapshot(RenderSnapshotRequest::default());
    assert!(before_scroll.history_size > 0);
    assert_eq!(before_scroll.scrollback_offset, 0);

    terminal.scroll(1);
    let after_scroll = terminal.render_snapshot(RenderSnapshotRequest::default());
    assert!(after_scroll.scrollback_offset > before_scroll.scrollback_offset);
    assert!(terminal.revision() > before_scroll.revision);

    assert!(terminal.update_selection_gesture_at_revision(
        501,
        TerminalSelection {
            start: TerminalPoint { line: 0, column: 0 },
            end: TerminalPoint { line: 0, column: 1 },
            kind: TerminalSelectionKind::Character,
        },
        Some(before_scroll.revision),
    ));
}

#[test]
fn resize_ends_gesture_token_without_losing_confirmed_selection() {
    let mut terminal = engine(16, 2);
    terminal.process_output(b"alpha beta");
    let alpha = TerminalSelection {
        start: TerminalPoint { line: 0, column: 0 },
        end: TerminalPoint { line: 0, column: 4 },
        kind: TerminalSelectionKind::Character,
    };
    let beta = TerminalSelection {
        start: TerminalPoint { line: 0, column: 6 },
        end: TerminalPoint { line: 0, column: 9 },
        kind: TerminalSelectionKind::Character,
    };
    let old_gesture = 100;

    assert!(terminal.update_selection_gesture(old_gesture, alpha));
    assert_eq!(terminal.selected_text().as_deref(), Some("alpha"));
    let pre_resize_grid_revision = terminal.revision();

    terminal
        .resize(TerminalSize::new(16, 2, 0, 0).expect("valid grid"))
        .expect("resize keeps bounded grid");

    assert_eq!(terminal.selected_text().as_deref(), Some("alpha"));
    assert!(
        !terminal.update_selection_gesture(old_gesture, beta),
        "a delayed move from the gesture ended by resize must be rejected"
    );
    assert_eq!(terminal.selected_text().as_deref(), Some("alpha"));

    assert!(
        !terminal.update_selection_gesture_at_revision(
            old_gesture + 1,
            beta,
            Some(pre_resize_grid_revision),
        ),
        "a new gesture may not reuse row coordinates from before resize"
    );
    assert_eq!(terminal.selected_text().as_deref(), Some("alpha"));

    let resized_revision = terminal.revision();
    assert!(terminal.update_selection_gesture_at_revision(
        old_gesture + 2,
        beta,
        Some(resized_revision),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("beta"));
}

#[test]
fn delayed_older_gesture_cannot_overwrite_newer_gesture() {
    let mut terminal = engine(16, 2);
    terminal.process_output(b"alpha beta");
    let alpha = TerminalSelection {
        start: TerminalPoint { line: 0, column: 0 },
        end: TerminalPoint { line: 0, column: 5 },
        kind: TerminalSelectionKind::Character,
    };
    let beta = TerminalSelection {
        start: TerminalPoint { line: 0, column: 6 },
        end: TerminalPoint {
            line: 0,
            column: 10,
        },
        kind: TerminalSelectionKind::Character,
    };

    assert!(terminal.update_selection_gesture(200, alpha));
    assert!(terminal.update_selection_gesture(201, beta));
    assert_eq!(terminal.selected_text().as_deref(), Some("beta"));

    assert!(
        !terminal.update_selection_gesture(200, alpha),
        "an older gesture cannot replace the active selection after a newer id began"
    );
    assert_eq!(terminal.selected_text().as_deref(), Some("beta"));
}

#[test]
fn empty_selection_gesture_anchor_survives_output_before_first_move() {
    let mut terminal = engine(12, 2);
    terminal.set_scrollback_limit(8);
    terminal.process_output(b"anchor");
    let gesture_id = 73;
    let press = TerminalSelection {
        start: TerminalPoint { line: 0, column: 0 },
        end: TerminalPoint { line: 0, column: 0 },
        kind: TerminalSelectionKind::Character,
    };

    assert!(terminal.update_selection_gesture(gesture_id, press));
    assert_eq!(
        terminal.selected_text(),
        None,
        "press must keep an empty anchor"
    );

    let output = (0..6)
        .map(|line| format!("\r\nrow-{line:02}"))
        .collect::<String>();
    terminal.process_output(output.as_bytes());
    assert!(terminal.update_selection_gesture(
        gesture_id,
        TerminalSelection {
            start: press.start,
            end: TerminalPoint { line: 0, column: 5 },
            kind: TerminalSelectionKind::Character,
        },
    ));

    assert!(
        terminal
            .selected_text()
            .as_deref()
            .is_some_and(|text| text.contains("anchor")),
        "first move must extend the Alacritty anchor created at MouseDown"
    );
}

#[test]
fn trimmed_empty_selection_anchor_rejects_first_move_without_selecting_new_history() {
    let mut terminal = engine(12, 2);
    terminal.set_scrollback_limit(1);
    terminal.process_output(b"expired\r\nbottom");
    let pressed_snapshot = terminal.render_snapshot(RenderSnapshotRequest::default());
    let press = TerminalSelection {
        start: TerminalPoint {
            line: pressed_snapshot.rows[0].absolute_line,
            column: 0,
        },
        end: TerminalPoint {
            line: pressed_snapshot.rows[0].absolute_line,
            column: 0,
        },
        kind: TerminalSelectionKind::Character,
    };

    assert!(terminal.update_selection_gesture_in_viewport(
        707,
        press,
        selection_viewport(&pressed_snapshot, press.end),
    ));
    assert_eq!(terminal.selected_text(), None);

    let output = (0..8)
        .map(|line| format!("\r\nnew-{line:02}"))
        .collect::<String>();
    terminal.process_output(output.as_bytes());
    let current = terminal.render_snapshot(RenderSnapshotRequest::default());
    let mapped_anchor_line = i128::from(press.start.line)
        + i128::from(pressed_snapshot.scroll_origin)
        - i128::from(current.scroll_origin);
    assert!(mapped_anchor_line < -i128::try_from(current.history_size).expect("bounded history"));
    let end = TerminalPoint {
        line: current.rows[1].absolute_line,
        column: 4,
    };

    assert!(
        !terminal.update_selection_gesture_in_viewport(
            707,
            TerminalSelection { end, ..press },
            selection_viewport(&current, end),
        ),
        "the first Move must be rejected after its empty anchor was trimmed"
    );
    assert_eq!(terminal.selected_text(), None);
    assert_eq!(
        terminal
            .render_snapshot(RenderSnapshotRequest::default())
            .selection,
        None,
        "an expired press must not clamp into the new oldest history row"
    );
    assert!(
        !terminal.update_selection_gesture(707, TerminalSelection { end, ..press }),
        "the ended token must not revive through the compatibility entry point"
    );
}

#[test]
fn search_cancellation_aborts_in_progress_scan_without_partial_matches() {
    let mut terminal = engine(12, 2);
    let output = (0..64)
        .map(|line| format!("search-row-{line:02}\r\n"))
        .collect::<String>();
    terminal.process_output(output.as_bytes());
    let request = TerminalSearchRequest {
        query: "search-row".to_owned(),
        case_sensitive: true,
        regex: false,
        backwards: false,
        max_matches: 128,
    };
    let mut checkpoints = 0;

    let result = terminal.search_cancellable(&request, || {
        checkpoints += 1;
        checkpoints >= 5
    });

    assert!(matches!(
        result,
        Err(dustterm_terminal::engine::TerminalEngineError::SearchCancelled)
    ));
    assert!(checkpoints >= 5);
}

#[test]
fn palette_resolution_and_osc_color_query_share_defaults() {
    let palette = TerminalPalette::default();
    assert_eq!(
        palette.resolve(TerminalColor::DefaultForeground),
        TerminalRgb::new(0xd0, 0xd0, 0xd0)
    );
    assert_eq!(
        palette.named_index(0),
        Some(palette.resolve(TerminalColor::Ansi(0)))
    );
    for index in [16_u8, 231, 232, 255] {
        assert_eq!(
            palette.named_index(usize::from(index)),
            Some(palette.resolve(TerminalColor::Indexed(index)))
        );
    }

    let mut engine = engine(12, 2);
    let response = engine.process_output(b"\x1b]10;?\x1b\\");
    let response_text =
        String::from_utf8(response.pty_writes.concat()).expect("OSC reply is UTF-8/ASCII");
    assert!(
        response_text.contains("rgb:"),
        "OSC response: {response_text:?}"
    );
    assert!(
        response_text.contains("d0d0"),
        "OSC response: {response_text:?}"
    );
}

#[test]
fn osc4_indices_match_snapshot_indexed_colors() {
    let palette = TerminalPalette::default();
    let mut engine = engine(12, 2);

    for index in [16_u8, 231, 232, 255] {
        let query = format!("\x1b]4;{index};?\x1b\\");
        let reply = engine.process_output(query.as_bytes()).pty_writes.concat();
        let reply = String::from_utf8(reply).expect("OSC 4 reply is ASCII");
        let expected = palette.resolve(TerminalColor::Indexed(index));
        let red = format!("{:02x}{:02x}", expected.red, expected.red);
        let green = format!("{:02x}{:02x}", expected.green, expected.green);
        let blue = format!("{:02x}{:02x}", expected.blue, expected.blue);
        let expected_rgb = format!("rgb:{red}/{green}/{blue}");
        assert!(
            reply.contains(&expected_rgb),
            "OSC {index} reply {reply:?}, expected {expected_rgb}"
        );
    }
}

#[test]
fn osc_palette_override_is_shared_by_render_and_query_then_reset() {
    let mut engine = engine(12, 2);
    let base = TerminalPalette::default();
    engine.process_output(b"\x1b]4;16;rgb:12/34/56\x07\x1b[38;5;16mX");

    let snapshot = engine.render_snapshot(RenderSnapshotRequest::default());
    let run = snapshot.rows[0]
        .runs
        .iter()
        .find(|run| run.text.contains('X'))
        .expect("colored glyph run");
    assert_eq!(
        snapshot.palette.resolve(run.style.foreground),
        TerminalRgb::new(0x12, 0x34, 0x56)
    );

    let reply = engine
        .process_output(b"\x1b]4;16;?\x07")
        .pty_writes
        .concat();
    let reply = String::from_utf8(reply).expect("OSC color response is ASCII");
    assert!(
        reply.contains("rgb:1212/3434/5656"),
        "OSC 4 reply: {reply:?}"
    );

    engine.process_output(b"\x1b]104;16\x07");
    let reset = engine.render_snapshot(RenderSnapshotRequest::default());
    let run = reset.rows[0]
        .runs
        .iter()
        .find(|run| run.text.contains('X'))
        .expect("glyph remains in grid");
    assert_eq!(
        reset.palette.resolve(run.style.foreground),
        base.resolve(TerminalColor::Indexed(16))
    );
}

#[test]
fn cursor_snapshot_exposes_blank_and_wide_glyph_cells() {
    let mut engine = engine(12, 2);
    let blank = engine.render_snapshot(RenderSnapshotRequest::default());
    let blank_cell = blank.cursor_cell.expect("visible cursor has a cell");
    assert_eq!(blank_cell.text.as_ref(), " ");
    assert_eq!(blank_cell.columns, 1);
    assert_eq!(blank_cell.start_column, blank.cursor.column);

    engine.process_output("\x1b[1;1H\u{754c}\x1b[1;1H".as_bytes());
    let wide = engine.render_snapshot(RenderSnapshotRequest::default());
    let wide_cell = wide.cursor_cell.expect("wide glyph cursor cell");
    assert_eq!(wide_cell.text.as_ref(), "\u{754c}");
    assert_eq!(wide_cell.columns, 2);
    assert_eq!(wide_cell.start_column, 0);
}

#[test]
fn cursor_snapshot_preserves_decscusr_blink_flag() {
    let mut engine = engine(12, 2);
    for (sequence, expected_shape, expected_blinking) in [
        (
            b"\x1b[1 q".as_slice(),
            dustterm_terminal::snapshot::TerminalCursorShape::Block,
            true,
        ),
        (
            b"\x1b[2 q".as_slice(),
            dustterm_terminal::snapshot::TerminalCursorShape::Block,
            false,
        ),
        (
            b"\x1b[3 q".as_slice(),
            dustterm_terminal::snapshot::TerminalCursorShape::Underline,
            true,
        ),
        (
            b"\x1b[4 q".as_slice(),
            dustterm_terminal::snapshot::TerminalCursorShape::Underline,
            false,
        ),
        (
            b"\x1b[5 q".as_slice(),
            dustterm_terminal::snapshot::TerminalCursorShape::Beam,
            true,
        ),
        (
            b"\x1b[6 q".as_slice(),
            dustterm_terminal::snapshot::TerminalCursorShape::Beam,
            false,
        ),
    ] {
        engine.process_output(sequence);
        let cursor = engine
            .render_snapshot(RenderSnapshotRequest::default())
            .cursor;
        assert_eq!(cursor.shape, expected_shape);
        assert_eq!(cursor.blinking, expected_blinking);
    }
}

#[test]
fn render_runs_map_utf8_graphemes_to_terminal_columns() {
    let mut engine = engine(12, 2);
    engine.process_output("A\u{754c}e\u{301}".as_bytes());

    let snapshot = engine.render_snapshot(RenderSnapshotRequest::default());
    let run = snapshot.rows[0]
        .runs
        .iter()
        .find(|run| run.text.starts_with("A\u{754c}e\u{301}"))
        .expect("glyphs share the default style run");
    assert_eq!(run.cell_spans[0].byte_range, 0..1);
    assert_eq!(run.cell_spans[0].column_range, 0..1);
    assert_eq!(run.cell_spans[1].byte_range, 1..4);
    assert_eq!(run.cell_spans[1].column_range, 1..3);
    assert_eq!(run.cell_spans[2].byte_range, 4..7);
    assert_eq!(run.cell_spans[2].column_range, 3..4);
}

#[test]
fn search_ranges_cover_wide_and_combining_cells() {
    let mut engine = engine(12, 2);
    engine.process_output("\u{754c} e\u{301}".as_bytes());
    let search = |query: &str| TerminalSearchRequest {
        query: query.to_owned(),
        case_sensitive: true,
        regex: false,
        backwards: false,
        max_matches: 10,
    };

    let wide = engine.search(&search("\u{754c}")).expect("search wide character");
    assert_eq!(wide.matches[0].range.start.column, 0);
    assert_eq!(wide.matches[0].range.end.column, 2);
    let combining = engine
        .search(&search("e\u{301}"))
        .expect("search composed grapheme");
    assert_eq!(combining.matches[0].range.start.column, 3);
    assert_eq!(combining.matches[0].range.end.column, 4);
}

#[test]
fn search_matches_across_soft_wrap_and_projects_physical_cell_range() {
    let mut engine = engine(4, 2);
    engine.process_output(b"abcdef");
    let result = engine
        .search(&TerminalSearchRequest {
            query: "cdef".to_owned(),
            case_sensitive: true,
            regex: false,
            backwards: false,
            max_matches: 10,
        })
        .expect("search across soft wrap");

    assert_eq!(result.matches.len(), 1);
    assert_eq!(
        result.matches[0].range,
        TerminalPoint { line: 0, column: 2 }..TerminalPoint { line: 1, column: 2 }
    );
}

#[test]
fn search_does_not_join_across_hard_newline() {
    let mut engine = engine(8, 2);
    engine.process_output(b"ab\r\ncd");
    let result = engine
        .search(&TerminalSearchRequest {
            query: "bcd".to_owned(),
            case_sensitive: true,
            regex: false,
            backwards: false,
            max_matches: 10,
        })
        .expect("search hard line boundary");

    assert!(result.matches.is_empty());
}

#[test]
fn search_projects_wide_and_combining_graphemes_across_soft_wrap() {
    let mut engine = engine(5, 2);
    engine.process_output("ab\u{754c}e\u{301}x".as_bytes());
    let result = engine
        .search(&TerminalSearchRequest {
            query: "\u{754c}e\u{301}x".to_owned(),
            case_sensitive: true,
            regex: false,
            backwards: false,
            max_matches: 10,
        })
        .expect("search unicode across soft wrap");

    assert_eq!(result.matches.len(), 1);
    assert_eq!(
        result.matches[0].range,
        TerminalPoint { line: 0, column: 2 }..TerminalPoint { line: 1, column: 1 }
    );
}

#[test]
fn search_skips_leading_wide_spacer_at_soft_wrap_boundary() {
    let mut engine = engine(4, 2);
    engine.process_output("abc\u{754c}Z".as_bytes());
    let result = engine
        .search(&TerminalSearchRequest {
            query: "c\u{754c}Z".to_owned(),
            case_sensitive: true,
            regex: false,
            backwards: false,
            max_matches: 10,
        })
        .expect("search wide glyph moved to next row");

    assert_eq!(result.matches.len(), 1);
    assert_eq!(
        result.matches[0].range,
        TerminalPoint { line: 0, column: 2 }..TerminalPoint { line: 1, column: 3 }
    );
}

#[test]
fn search_matches_soft_wrap_inside_scrollback() {
    let mut engine = engine(4, 2);
    engine.process_output(b"abcdefghijkl");
    let result = engine
        .search(&TerminalSearchRequest {
            query: "cdef".to_owned(),
            case_sensitive: true,
            regex: false,
            backwards: false,
            max_matches: 10,
        })
        .expect("search scrollback wrap");

    assert_eq!(result.matches.len(), 1);
    let range = &result.matches[0].range;
    assert!(range.start.line < 0, "match starts in scrollback");
    assert_eq!(range.end.line, range.start.line + 1);
    assert_eq!(range.start.column, 2);
    assert_eq!(range.end.column, 2);
}

#[test]
fn search_uses_reflowed_physical_coordinates_after_resize() {
    let mut engine = engine(6, 2);
    engine.process_output(b"abcdefgh");
    engine
        .resize(TerminalSize::new(4, 2, 0, 0).expect("valid resized grid"))
        .expect("reflow terminal grid");

    let result = engine
        .search(&TerminalSearchRequest {
            query: "efgh".to_owned(),
            case_sensitive: true,
            regex: false,
            backwards: false,
            max_matches: 10,
        })
        .expect("search reflowed grid");

    assert_eq!(result.matches.len(), 1);
    assert_eq!(
        result.matches[0].range,
        TerminalPoint { line: 1, column: 0 }..TerminalPoint { line: 1, column: 4 }
    );
}

#[test]
fn search_skips_empty_matches_and_rejects_invalid_regex() {
    let mut engine = engine(8, 2);
    engine.process_output(b"alpha");
    let request = |query: &str| TerminalSearchRequest {
        query: query.to_owned(),
        case_sensitive: true,
        regex: true,
        backwards: false,
        max_matches: 10,
    };

    let empty = engine.search(&request("^")).expect("zero-width regex");
    assert!(empty.matches.is_empty());
    assert!(engine.search(&request("[")).is_err());
}

#[test]
fn shell_integration_events_follow_real_fragmented_pty_bytes() {
    use dustterm_terminal::ShellIntegrationMarker;

    let mut engine = engine(12, 2);
    assert_eq!(
        engine
            .process_output(b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C")
            .shell_integration,
        vec![
            ShellIntegrationMarker::PromptStart,
            ShellIntegrationMarker::PromptEnd
        ],
    );
    assert_eq!(
        engine
            .process_output(b"\x07\x1b]133;D;0\x1b\\")
            .shell_integration,
        vec![
            ShellIntegrationMarker::CommandStart,
            ShellIntegrationMarker::CommandFinished { exit_code: Some(0) },
        ],
    );
}

#[test]
fn reconnect_discards_incomplete_shell_integration_marker() {
    use dustterm_terminal::ShellIntegrationMarker;

    let mut engine = engine(12, 2);
    assert!(
        engine
            .process_output(b"\x1b]133;D;")
            .shell_integration
            .is_empty()
    );
    engine
        .reset_for_reconnect()
        .expect("same-size engine reset");
    assert!(engine.process_output(b"0\x07").shell_integration.is_empty());
    assert_eq!(
        engine.process_output(b"\x1b]133;A\x07").shell_integration,
        vec![ShellIntegrationMarker::PromptStart],
    );
}

#[test]
fn reverse_character_selection_includes_first_column_and_anchor() {
    let mut terminal = engine(32, 3);
    terminal.process_output(b"root@pkuai01:~# sudo ufw status\r\nStatus: inactive");
    let painted = terminal.render_snapshot(RenderSnapshotRequest::default());

    let press_point = TerminalPoint {
        line: 1,
        column: 15,
    };
    let press = TerminalSelection {
        start: press_point,
        end: press_point,
        kind: TerminalSelectionKind::Character,
    };
    assert!(terminal.update_selection_gesture_in_viewport(
        901,
        press,
        selection_viewport(&painted, press_point),
    ));

    let end_point = TerminalPoint { line: 0, column: 0 };
    assert!(terminal.update_selection_gesture_in_viewport(
        901,
        TerminalSelection {
            start: press_point,
            end: end_point,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport(&painted, end_point),
    ));

    assert_eq!(
        terminal.selected_text().as_deref(),
        Some("root@pkuai01:~# sudo ufw status\nStatus: inactive")
    );
    let snapshot = terminal.render_snapshot(RenderSnapshotRequest::default());
    let range = snapshot
        .selection
        .expect("reverse drag must produce a range");
    assert_eq!(range.start, TerminalPoint { line: 0, column: 0 });
    assert_eq!(
        range.end,
        TerminalPoint {
            line: 1,
            column: 15
        }
    );

    let mut single_line = engine(16, 2);
    single_line.process_output(b"root@host");
    let single_view = single_line.render_snapshot(RenderSnapshotRequest::default());
    let start_col1 = TerminalPoint { line: 0, column: 1 };
    assert!(single_line.update_selection_gesture_in_viewport(
        902,
        TerminalSelection {
            start: start_col1,
            end: start_col1,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport(&single_view, start_col1),
    ));
    let end_col0 = TerminalPoint { line: 0, column: 0 };
    assert!(single_line.update_selection_gesture_in_viewport(
        902,
        TerminalSelection {
            start: start_col1,
            end: end_col0,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport(&single_view, end_col0),
    ));
    assert_eq!(single_line.selected_text().as_deref(), Some("ro"));
}

#[test]
fn inclusive_set_selection_supports_reverse_character_and_all_block_diagonals() {
    let mut terminal = engine(12, 3);
    terminal.process_output(b"abcd\r\nefgh\r\nijkl");

    terminal.set_selection(Some(TerminalSelection {
        start: TerminalPoint { line: 0, column: 3 },
        end: TerminalPoint { line: 0, column: 0 },
        kind: TerminalSelectionKind::Character,
    }));
    assert_eq!(terminal.selected_text().as_deref(), Some("abcd"));

    let diagonals = [
        (
            TerminalPoint { line: 0, column: 0 },
            TerminalPoint { line: 2, column: 2 },
        ),
        (
            TerminalPoint { line: 0, column: 2 },
            TerminalPoint { line: 2, column: 0 },
        ),
        (
            TerminalPoint { line: 2, column: 0 },
            TerminalPoint { line: 0, column: 2 },
        ),
        (
            TerminalPoint { line: 2, column: 2 },
            TerminalPoint { line: 0, column: 0 },
        ),
    ];
    for (start, end) in diagonals {
        terminal.set_selection(Some(TerminalSelection {
            start,
            end,
            kind: TerminalSelectionKind::Block,
        }));
        assert_eq!(
            terminal.selected_text().as_deref(),
            Some("abc\nefg\nijk"),
            "block selection {start:?} -> {end:?}"
        );
    }
}

#[test]
fn subcell_side_selection_handles_single_char_reverse_crossing_and_wide_chars() {
    let mut terminal = engine(32, 3);
    terminal.process_output("root@pkuai01:~#\r\n\u{4e2d}\u{6587}ab".as_bytes());
    let view = terminal.render_snapshot(RenderSnapshotRequest::default());

    let col0 = TerminalPoint { line: 0, column: 0 };
    assert!(terminal.update_selection_gesture_in_viewport(
        911,
        TerminalSelection {
            start: col0,
            end: col0,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport_with_side(&view, col0, Some(TerminalSelectionSide::Left)),
    ));
    assert_eq!(
        terminal.selected_text(),
        None,
        "MouseDown alone must stay empty"
    );
    assert!(terminal.update_selection_gesture_in_viewport(
        911,
        TerminalSelection {
            start: col0,
            end: col0,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport_with_side(&view, col0, Some(TerminalSelectionSide::Right)),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("r"));

    let anchor = TerminalPoint { line: 0, column: 4 }; // '@'
    assert!(terminal.update_selection_gesture_in_viewport(
        912,
        TerminalSelection {
            start: anchor,
            end: anchor,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport_with_side(&view, anchor, Some(TerminalSelectionSide::Left)),
    ));
    let right_end = TerminalPoint { line: 0, column: 8 }; // 'i'
    assert!(terminal.update_selection_gesture_in_viewport(
        912,
        TerminalSelection {
            start: anchor,
            end: right_end,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport_with_side(&view, right_end, Some(TerminalSelectionSide::Right)),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("@pkua"));

    assert!(terminal.update_selection_gesture_in_viewport(
        912,
        TerminalSelection {
            start: anchor,
            end: anchor,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport_with_side(&view, anchor, Some(TerminalSelectionSide::Left)),
    ));
    assert_eq!(terminal.selected_text(), None);

    assert!(terminal.update_selection_gesture_in_viewport(
        912,
        TerminalSelection {
            start: anchor,
            end: col0,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport_with_side(&view, col0, Some(TerminalSelectionSide::Left)),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("root"));

    let col3 = TerminalPoint { line: 0, column: 3 };
    assert!(terminal.update_selection_gesture_in_viewport(
        913,
        TerminalSelection {
            start: col3,
            end: col3,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport_with_side(&view, col3, Some(TerminalSelectionSide::Right)),
    ));
    assert!(terminal.update_selection_gesture_in_viewport(
        913,
        TerminalSelection {
            start: col3,
            end: anchor,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport_with_side(&view, anchor, Some(TerminalSelectionSide::Left)),
    ));
    assert_eq!(terminal.selected_text(), None);

    let wide_end = TerminalPoint { line: 1, column: 4 }; // 'a'
    let wide_start = TerminalPoint { line: 1, column: 0 };
    assert!(terminal.update_selection_gesture_in_viewport(
        914,
        TerminalSelection {
            start: wide_end,
            end: wide_end,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport_with_side(&view, wide_end, Some(TerminalSelectionSide::Right)),
    ));
    assert!(terminal.update_selection_gesture_in_viewport(
        914,
        TerminalSelection {
            start: wide_end,
            end: wide_start,
            kind: TerminalSelectionKind::Character,
        },
        selection_viewport_with_side(&view, wide_start, Some(TerminalSelectionSide::Left)),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("\u{4e2d}\u{6587}a"));
}

#[test]
fn block_selection_same_column_right_to_left_on_last_column_does_not_panic() {
    let mut terminal = engine(5, 3);
    terminal.process_output(b"abcde\r\n12345\r\nvwxyz");
    let view = terminal.render_snapshot(RenderSnapshotRequest::default());

    let last_top = TerminalPoint { line: 0, column: 4 };
    let last_bottom = TerminalPoint { line: 2, column: 4 };
    assert!(terminal.update_selection_gesture_in_viewport(
        920,
        TerminalSelection {
            start: last_top,
            end: last_top,
            kind: TerminalSelectionKind::Block,
        },
        selection_viewport_with_side(&view, last_top, Some(TerminalSelectionSide::Right)),
    ));
    assert!(terminal.update_selection_gesture_in_viewport(
        920,
        TerminalSelection {
            start: last_top,
            end: last_bottom,
            kind: TerminalSelectionKind::Block,
        },
        selection_viewport_with_side(&view, last_bottom, Some(TerminalSelectionSide::Left)),
    ));
    assert_eq!(terminal.selected_text().as_deref(), Some("e\n5\nz"));
}

#[test]
fn a_restarted_serial_device_writes_on_under_the_old_text() {
    let mut terminal = engine(20, 6);
    terminal.process_output(b"boot 1\r\nlast li\x1b[31m\x1b[?25l\x1b[?2004h\x1b[2;4r\x1b[3;1H\x1b[12");
    terminal.continue_after_reconnect();
    terminal.process_output(b"boot 2");
    let text = terminal
        .plaintext_snapshot(PlainTextSnapshotRequest {
            include_scrollback: true,
            max_lines: 20,
            max_bytes: Some(1024),
        })
        .text;
    let lines = text.lines().map(str::trim_end).filter(|line| !line.is_empty());
    assert_eq!(lines.collect::<Vec<_>>(), ["boot 1", "last li", "boot 2"]);
    assert!(!terminal.input_modes().bracketed_paste);
}
