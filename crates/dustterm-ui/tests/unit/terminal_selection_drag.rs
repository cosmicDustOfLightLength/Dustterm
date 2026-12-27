use super::*;
use crate::features::terminal_tools::TerminalToolsView;
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::identity::{PaneId, TabId};
use dustterm_domain::sessions::{SessionOwner, TerminalSize};
use dustterm_terminal::snapshot::{
    RenderSnapshot, SelectionViewport, TerminalAttributes, TerminalColor, TerminalCursor,
    TerminalCursorShape, TerminalModes, TerminalPalette, TerminalRowWitness, TerminalRun,
    TerminalStyle, TerminalTextCellSpan, UnderlineStyle,
};
use std::sync::Arc;

fn fixture_session() -> SessionId {
    SessionId::parse("selection-clear-test-session").expect("fixture session ID is valid")
}

fn fixture_binding(session_id: SessionId, session_generation: u64) -> UiSessionBinding {
    UiSessionBinding {
        session_id,
        owner: SessionOwner::Ui {
            tab_id: TabId::parse("selection-clear-test-tab").expect("fixture tab ID is valid"),
            pane_id: PaneId::parse("selection-clear-test-pane").expect("fixture pane ID is valid"),
        },
        session_generation,
    }
}

fn fixture_selection_viewport(
    scrollback_offset: usize,
    scroll_origin: u64,
    grid_epoch: u64,
    text: &str,
) -> SelectionViewport {
    let length = u16::try_from(text.chars().count()).expect("fixture row fits terminal columns");
    let run = TerminalRun {
        start_column: 0,
        end_column: length,
        text: Arc::from(text),
        cell_spans: Arc::from([TerminalTextCellSpan {
            byte_range: 0..text.len(),
            column_range: 0..length,
        }]),
        style: TerminalStyle {
            foreground: TerminalColor::DefaultForeground,
            background: TerminalColor::DefaultBackground,
            underline_color: None,
            attributes: TerminalAttributes {
                underline: UnderlineStyle::None,
                ..TerminalAttributes::default()
            },
        },
        hyperlink: None,
    };
    SelectionViewport {
        size: TerminalSize::new(10, 4, 100, 80).expect("fixture terminal size is valid"),
        scrollback_offset,
        scroll_origin,
        grid_epoch,
        endpoint_row_witness: Some(Arc::new(TerminalRowWitness::from_runs(false, &[run]))),
        endpoint_side: None,
    }
}

#[test]
fn terminal_point_projection_keeps_its_viewport_metadata() {
    let size = TerminalSize::new(10, 4, 100, 80).expect("fixture terminal size is valid");
    let snapshot = RenderSnapshot {
        session_id: fixture_session(),
        revision: 81,
        size,
        scrollback_offset: 37,
        history_size: 90,
        scroll_origin: 1200,
        grid_epoch: 4,
        title: None,
        current_working_directory: None,
        cursor: TerminalCursor {
            row: 0,
            column: 0,
            shape: TerminalCursorShape::Block,
            style_from_terminal: false,
            blink_from_terminal: false,
            blinking: false,
            visible: false,
        },
        cursor_cell: None,
        modes: TerminalModes::default(),
        palette: TerminalPalette::default(),
        rows: Arc::from([TerminalRow {
            viewport_row: 2,
            absolute_line: -35,
            wrapped: true,
            runs: Arc::from(Vec::new()),
        }]),
        dirty_rows: Arc::from([]),
        selection: None,
        search_matches: Arc::from([]),
        prompt_markers: Default::default(),
    };

    let (point, viewport) = terminal_point_and_viewport_from_cell(
        &snapshot,
        ViewportCell {
            row: 2,
            column: u16::MAX,
        },
    )
    .expect("the sparse snapshot contains the requested row");

    assert_eq!(
        point,
        TerminalPoint {
            line: -35,
            column: 9
        }
    );
    assert_eq!(viewport.size, size);
    assert_eq!(viewport.scrollback_offset, 37);
    assert_eq!(viewport.scroll_origin, 1200);
    assert_eq!(viewport.grid_epoch, 4);
    let witness = viewport
        .endpoint_row_witness
        .expect("the endpoint row in this snapshot has stable evidence");
    assert!(witness.wrapped);
    assert_eq!(&*witness.text, "");
}

#[test]
fn blank_plain_single_click_completes_deferred_clear_intent() {
    let session = fixture_session();
    let start = TerminalPoint { line: 4, column: 7 };
    let drag = ViewportSelectionDrag::new_with_clear_selection_on_click(
        session.clone(),
        start,
        false,
        true,
    );

    let completed = drag
        .finish_after_release(&session, start, true)
        .expect("matching session completes the click");

    assert!(completed.selection.is_none());
    assert!(completed.clear_selection);
}

#[test]
fn dragging_from_blank_cell_keeps_selection_and_suppresses_clear() {
    let session = fixture_session();
    let start = TerminalPoint { line: 4, column: 7 };
    let end = TerminalPoint {
        line: 4,
        column: 11,
    };
    let drag = ViewportSelectionDrag::new_with_clear_selection_on_click(
        session.clone(),
        start,
        false,
        true,
    );

    let completed = drag
        .finish_after_release(&session, end, true)
        .expect("matching session completes the drag");

    assert!(completed.selection.is_some());
    assert!(!completed.clear_selection);
}

#[test]
fn modified_release_or_unqualified_press_suppresses_deferred_clear() {
    let session = fixture_session();
    let point = TerminalPoint { line: 2, column: 3 };

    let modified_release = ViewportSelectionDrag::new_with_clear_selection_on_click(
        session.clone(),
        point,
        false,
        true,
    )
    .finish_after_release(&session, point, false)
    .expect("matching session completes the click");
    let unqualified_press = ViewportSelectionDrag::new_with_clear_selection_on_click(
        session.clone(),
        point,
        false,
        false,
    )
    .finish_after_release(&session, point, true)
    .expect("matching session completes the click");

    assert!(!modified_release.clear_selection);
    assert!(!unqualified_press.clear_selection);
}

#[test]
fn selection_drag_rejects_a_different_session_at_release() {
    let session = fixture_session();
    let other =
        SessionId::parse("selection-clear-other-session").expect("fixture session ID is valid");
    let point = TerminalPoint { line: 2, column: 3 };
    let drag =
        ViewportSelectionDrag::new_with_clear_selection_on_click(session, point, false, true);

    assert!(drag.finish_after_release(&other, point, true).is_none());
}

#[test]
fn semantic_click_and_rectangular_gestures_keep_their_selection_kind() {
    let session = fixture_session();
    let binding = fixture_binding(session.clone(), 3);
    let cell = ViewportCell { row: 4, column: 7 };
    let point = TerminalPoint {
        line: 40,
        column: 7,
    };

    for kind in [
        TerminalSelectionKind::Word,
        TerminalSelectionKind::Line,
        TerminalSelectionKind::Block,
    ] {
        let mut drag = ViewportSelectionDrag::for_canvas_gesture(
            binding.clone(),
            1,
            101,
            point,
            cell,
            kind,
            false,
            false,
        );
        let viewport = fixture_selection_viewport(0, 1, 1, "semantic");
        assert!(drag.update(point, cell, 0, &viewport).is_some());
        assert!(drag.update(point, cell, 0, &viewport).is_none());
        let completed = drag
            .finish_after_release(&session, point, false)
            .expect("matching selection gesture completes");
        assert_eq!(
            completed.selection.map(|selection| selection.kind),
            Some(kind)
        );
    }
}

#[test]
fn live_gesture_tracks_absolute_endpoint_and_edge_direction() {
    let session = fixture_session();
    let binding = fixture_binding(session, 8);
    let start = TerminalPoint {
        line: 100,
        column: 2,
    };
    let cell = ViewportCell { row: 0, column: 3 };
    let mut drag = ViewportSelectionDrag::for_canvas_gesture(
        binding.clone(),
        11,
        211,
        start,
        cell,
        TerminalSelectionKind::Character,
        false,
        false,
    );
    let end = TerminalPoint {
        line: 99,
        column: 3,
    };
    let viewport = fixture_selection_viewport(0, 1, 1, "prompt");

    let live = drag
        .update(end, cell, -4, &viewport)
        .expect("a changed endpoint yields a live selection");
    let frame = drag
        .frame_state(&binding, 11)
        .expect("current owner and generation remain active");

    assert_eq!(live.start, start);
    assert_eq!(live.end, end);
    assert_eq!(frame.start, start);
    assert_eq!(frame.cell, cell);
    assert_eq!(frame.edge_direction, -1);
    assert!(drag.frame_state(&binding, 10).is_none());
    assert!(
        drag.frame_state(&fixture_binding(binding.session_id.clone(), 9), 11)
            .is_none()
    );
}

#[test]
fn same_cell_continuous_output_refreshes_projection_without_repeating_stable_frames() {
    let session = fixture_session();
    let binding = fixture_binding(session, 9);
    let point = TerminalPoint {
        line: 80,
        column: 4,
    };
    let cell = ViewportCell { row: 2, column: 4 };
    let mut drag = ViewportSelectionDrag::for_canvas_gesture(
        binding,
        9,
        901,
        point,
        cell,
        TerminalSelectionKind::Character,
        false,
        false,
    );
    let initial = fixture_selection_viewport(3, 30, 5, "prompt$");
    assert!(drag.update(point, cell, 0, &initial).is_some());
    assert!(drag.update(point, cell, 0, &initial).is_none());

    let advanced_origin = fixture_selection_viewport(3, 31, 5, "prompt$");
    assert!(drag.update(point, cell, 0, &advanced_origin).is_some());
    assert!(drag.update(point, cell, 0, &advanced_origin).is_none());

    let overwritten_row = fixture_selection_viewport(3, 31, 5, "output$");
    assert!(drag.update(point, cell, 0, &overwritten_row).is_some());
    assert!(drag.update(point, cell, 0, &overwritten_row).is_none());

    let reflowed = fixture_selection_viewport(3, 31, 6, "output$");
    assert!(drag.update(point, cell, 0, &reflowed).is_some());
    assert!(drag.update(point, cell, 0, &reflowed).is_none());
}

#[gpui_kit::test]
fn selection_autoscroll_keeps_one_callback_until_it_finishes(cx: &mut gpui_kit::TestAppContext) {
    cx.update(gpui_kit::init);
    let binding = fixture_binding(fixture_session(), 21);
    let session = binding.session_id.clone();
    let (tools, visual) =
        cx.add_window_view(move |window, cx| TerminalToolsView::new(Some(session), window, cx));
    visual.update(|_, app| {
        tools.update(app, |tools, cx| {
            let point = TerminalPoint {
                line: 120,
                column: 4,
            };
            let cell = ViewportCell { row: 0, column: 4 };
            let viewport = fixture_selection_viewport(0, 120, 1, "hello");
            let token = tools
                .begin_canvas_selection_gesture(
                    binding,
                    point,
                    cell,
                    TerminalSelectionKind::Character,
                    1,
                    viewport.clone(),
                    false,
                    false,
                    cx,
                )
                .unwrap();
            assert!(tools.update_canvas_selection_gesture(
                &token,
                point,
                cell,
                -1,
                viewport.clone(),
                cx
            ));
            assert!(tools.begin_canvas_autoscroll_schedule(&token));
            assert!(tools.update_canvas_selection_gesture(
                &token,
                point,
                cell,
                0,
                viewport.clone(),
                cx
            ));
            assert!(tools.update_canvas_selection_gesture(&token, point, cell, -1, viewport, cx));
            assert!(!tools.begin_canvas_autoscroll_schedule(&token));
            tools.finish_canvas_autoscroll_schedule(&token);
            assert!(tools.begin_canvas_autoscroll_schedule(&token));
            assert!(tools.cancel_canvas_selection_gesture_if(token.gesture_id(), cx));
            assert!(!tools.begin_canvas_autoscroll_schedule(&token));
        });
    });
}

#[test]
fn pending_scroll_keeps_latest_pointer_without_rewriting_absolute_anchor() {
    let binding = fixture_binding(fixture_session(), 21);
    let start = TerminalPoint {
        line: 120,
        column: 4,
    };
    let initial_cell = ViewportCell { row: 7, column: 4 };
    let mut drag = ViewportSelectionDrag::for_canvas_gesture(
        binding.clone(),
        21,
        501,
        start,
        initial_cell,
        TerminalSelectionKind::Character,
        false,
        false,
    );
    let requested_at = Instant::now();
    let stale_generation_binding = fixture_binding(binding.session_id.clone(), 20);
    assert_ne!(stale_generation_binding, binding);
    assert!(
        drag.register_pending_scroll(&stale_generation_binding, 501, 18, requested_at)
            .is_none()
    );
    assert!(
        drag.register_pending_scroll(&binding, 999, 18, requested_at)
            .is_none()
    );
    let request_id = drag
        .register_pending_scroll(&binding, 501, 18, requested_at)
        .expect("current gesture registers one scroll request");
    assert_eq!(request_id, 1);
    assert!(
        drag.frame_state(&binding, 21)
            .and_then(|frame| frame.pending_scroll)
            .is_some_and(|pending| !pending.is_acknowledged_by(u64::MAX))
    );
    assert!(
        drag.register_pending_scroll(&binding, 501, 19, requested_at)
            .is_none()
    );
    assert!(!drag.acknowledge_pending_scroll(&binding, 501, 2, 42));
    assert!(!drag.acknowledge_pending_scroll(&binding, 999, request_id, 42));
    assert!(!drag.acknowledge_pending_scroll(&stale_generation_binding, 501, request_id, 42));
    assert!(drag.acknowledge_pending_scroll(&binding, 501, request_id, 42));
    let moved_cell = ViewportCell { row: 0, column: 9 };
    drag.update_pointer(moved_cell, Some(TerminalSelectionSide::Right), -1);

    let frame = drag
        .frame_state(&binding, 21)
        .expect("same owner and generation retain the gesture");

    assert_eq!(frame.start, start);
    assert_eq!(frame.cell, moved_cell);
    assert_eq!(frame.side, Some(TerminalSelectionSide::Right));
    assert_eq!(frame.pending_scroll.unwrap().offset, 18);
    assert_eq!(frame.pending_scroll.unwrap().requested_at, requested_at);
    let pending = frame.pending_scroll.unwrap();
    assert_eq!(pending.request_id, request_id);
    assert!(!pending.is_acknowledged_by(41));
    assert!(pending.is_acknowledged_by(42));
    assert!(pending.is_acknowledged_by(43));

    drag.clear_pending_scroll();
    assert_eq!(
        drag.register_pending_scroll(&binding, 501, 19, requested_at),
        Some(2),
        "request ids increase within one gesture after the prior ACK is consumed"
    );

    drag.defer_release_until_scroll_ack(
        moved_cell,
        Some(TerminalSelectionSide::Left),
        true,
        false,
        1,
    );
    let released_frame = drag
        .frame_state(&binding, 21)
        .expect("release remains attached to the same gesture");
    let release = released_frame.pending_release.unwrap();
    assert_eq!(release.cell, moved_cell);
    assert_eq!(release.side, Some(TerminalSelectionSide::Left));
    assert!(release.plain_unmodified_release);
    assert!(!release.modifier_is_held);
    assert_eq!(release.click_count, 1);
    assert_eq!(released_frame.edge_direction, 0);
}

#[test]
fn subcell_side_release_supports_single_char_filters_jitter_and_tracks_scroll_origin() {
    let session = fixture_session();
    let binding = fixture_binding(session.clone(), 42);
    let cell = ViewportCell { row: 0, column: 0 };
    let col0 = TerminalPoint { line: 0, column: 0 };
    let col1 = TerminalPoint { line: 0, column: 1 };

    let viewport_with_side = |scroll_origin: u64, side: TerminalSelectionSide| SelectionViewport {
        endpoint_side: Some(side),
        ..fixture_selection_viewport(0, scroll_origin, 1, "root")
    };

    let single_char_drag = ViewportSelectionDrag::for_canvas_gesture(
        binding.clone(),
        1,
        1001,
        col0,
        cell,
        TerminalSelectionKind::Character,
        false,
        true,
    )
    .with_start_viewport(&viewport_with_side(10, TerminalSelectionSide::Left));
    let completed = single_char_drag
        .finish_after_release_in_viewport(
            &session,
            col0,
            &viewport_with_side(10, TerminalSelectionSide::Right),
            true,
        )
        .expect("single-char drag completes");
    assert!(completed.selection.is_some());
    assert!(!completed.clear_selection);

    let jitter_click = ViewportSelectionDrag::for_canvas_gesture(
        binding.clone(),
        2,
        1002,
        col0,
        cell,
        TerminalSelectionKind::Character,
        false,
        true,
    )
    .with_start_viewport(&viewport_with_side(10, TerminalSelectionSide::Right));
    let jitter_completed = jitter_click
        .finish_after_release_in_viewport(
            &session,
            col1,
            &viewport_with_side(10, TerminalSelectionSide::Left),
            true,
        )
        .expect("adjacent-edge jitter completes as click");
    assert!(jitter_completed.selection.is_none());
    assert!(jitter_completed.clear_selection);

    let output_scrolled = ViewportSelectionDrag::for_canvas_gesture(
        binding.clone(),
        3,
        1003,
        col0,
        cell,
        TerminalSelectionKind::Character,
        false,
        true,
    )
    .with_start_viewport(&viewport_with_side(10, TerminalSelectionSide::Left));
    let scrolled_completed = output_scrolled
        .finish_after_release_in_viewport(
            &session,
            col0,
            &viewport_with_side(12, TerminalSelectionSide::Left),
            true,
        )
        .expect("scrolled same-cell release completes as selection");
    assert!(scrolled_completed.selection.is_some());
    assert!(!scrolled_completed.clear_selection);

    let empty_block = ViewportSelectionDrag::for_canvas_gesture(
        binding.clone(),
        4,
        1004,
        col0,
        cell,
        TerminalSelectionKind::Block,
        false,
        true,
    )
    .with_start_viewport(&viewport_with_side(10, TerminalSelectionSide::Left));
    assert!(
        empty_block
            .finish_after_release_in_viewport(
                &session,
                TerminalPoint { line: 2, column: 0 },
                &viewport_with_side(10, TerminalSelectionSide::Left),
                false,
            )
            .expect("empty block completes")
            .selection
            .is_none()
    );

    let single_col_block = ViewportSelectionDrag::for_canvas_gesture(
        binding,
        5,
        1005,
        col0,
        cell,
        TerminalSelectionKind::Block,
        false,
        true,
    )
    .with_start_viewport(&viewport_with_side(10, TerminalSelectionSide::Left));
    assert!(
        single_col_block
            .finish_after_release_in_viewport(
                &session,
                TerminalPoint { line: 2, column: 0 },
                &viewport_with_side(10, TerminalSelectionSide::Right),
                false,
            )
            .expect("single-column block completes")
            .selection
            .is_some()
    );
}
