
use super::*;
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};
use dustterm_terminal::snapshot::TerminalRow;
use std::sync::Arc;

fn viewport_row(viewport_row: u16) -> TerminalRow {
    TerminalRow {
        viewport_row,
        absolute_line: 90 + i64::from(viewport_row),
        wrapped: false,
        runs: Arc::from([]),
    }
}

#[test]
fn canvas_bounds_produce_the_drawable_terminal_grid() {
    let size = terminal_size_for_canvas_dimensions(640.0, 360.0, 8.0, 18.0, 12.0, 1.0)
        .unwrap();

    assert_eq!(size.columns(), 77);
    assert_eq!(size.rows(), 18);
    assert_eq!(size.pixel_width(), 616);
    assert_eq!(size.pixel_height(), 336);
}

#[test]
fn partial_cells_are_excluded_from_the_grid() {
    let size = terminal_size_for_canvas_dimensions(644.0, 362.0, 8.5, 18.0, 12.0, 1.0)
        .unwrap();

    assert_eq!(size.columns(), 72);
    assert_eq!(size.rows(), 18);
    assert_eq!(size.pixel_width(), 620);
    assert_eq!(size.pixel_height(), 338);
}

#[test]
fn fractional_dpi_scales_drawable_pixels_without_changing_the_grid() {
    let size = terminal_size_for_canvas_dimensions(102.0, 62.0, 8.5, 18.0, 12.0, 1.25)
        .unwrap();

    assert_eq!(size.columns(), 9);
    assert_eq!(size.rows(), 2);
    assert_eq!(size.pixel_width(), 98);
    assert_eq!(size.pixel_height(), 48);
}

#[test]
fn hidden_or_too_small_canvas_does_not_request_resize() {
    assert_eq!(
        terminal_size_for_canvas_dimensions(23.0, 36.0, 8.0, 18.0, 12.0, 1.0),
        None
    );
    assert_eq!(
        terminal_size_for_canvas_dimensions(0.0, 360.0, 8.0, 18.0, 12.0, 1.0),
        None
    );
}

#[test]
fn invalid_layout_metrics_are_ignored() {
    for (width, height, cell, line, inset, scale_factor) in [
        (f32::NAN, 360.0, 8.0, 18.0, 12.0, 1.0),
        (640.0, f32::INFINITY, 8.0, 18.0, 12.0, 1.0),
        (640.0, 360.0, 0.0, 18.0, 12.0, 1.0),
        (640.0, 360.0, 8.0, 0.0, 12.0, 1.0),
        (640.0, 360.0, 8.0, 18.0, -1.0, 1.0),
        (640.0, 360.0, 8.0, 18.0, 12.0, f32::NAN),
        (640.0, 360.0, 8.0, 18.0, 12.0, f32::INFINITY),
        (640.0, 360.0, 8.0, 18.0, 12.0, 0.0),
        (640.0, 360.0, 8.0, 18.0, 12.0, -1.0),
    ] {
        assert_eq!(
            terminal_size_for_canvas_dimensions(width, height, cell, line, inset, scale_factor),
            None
        );
    }
}

#[test]
fn oversized_canvas_is_clamped_to_pty_limits() {
    let size = terminal_size_for_canvas_dimensions(100_000.0, 100_000.0, 1.0, 1.0, 0.0, 2.0)
        .unwrap();

    assert_eq!(size.columns(), u16::MAX);
    assert_eq!(size.rows(), u16::MAX);
    assert_eq!(size.pixel_width(), u16::MAX);
    assert_eq!(size.pixel_height(), u16::MAX);
}

#[test]
fn pointer_cell_inverse_matches_ime_cell_origin_and_clamps_at_grid_edges() {
    let settings = dustterm_application::preferences::TerminalSettings::default();
    let metrics = TerminalMetrics::from_settings(&settings, &[]);
    let origin = gpui_kit::point(gpui_kit::px(100.0), gpui_kit::px(50.0));
    let bounds = gpui_kit::bounds(
        origin,
        gpui_kit::size(gpui_kit::px(400.0), gpui_kit::px(200.0)),
    );
    let cell_width = gpui_kit::px(8.0);
    let rows = [viewport_row(0), viewport_row(1), viewport_row(2)];
    let ime_origin = metrics.cell_origin(origin, 1, 3, cell_width);

    assert_eq!(
        canvas_pointer_to_cell(&rows, 5, bounds, &metrics, ime_origin, cell_width,),
        Some(ViewportCell { row: 1, column: 3 })
    );
    assert_eq!(
        canvas_pointer_to_cell(
            &rows,
            5,
            bounds,
            &metrics,
            gpui_kit::point(gpui_kit::px(-100.0), gpui_kit::px(-100.0)),
            cell_width,
        ),
        Some(ViewportCell { row: 0, column: 0 })
    );
}

#[test]
fn pointer_cell_and_side_maps_margins_midpoints_and_last_column_right_edge() {
    let settings = dustterm_application::preferences::TerminalSettings::default();
    let metrics = TerminalMetrics::from_settings(&settings, &[]);
    let origin = gpui_kit::point(gpui_kit::px(100.0), gpui_kit::px(50.0));
    let bounds = gpui_kit::bounds(
        origin,
        gpui_kit::size(gpui_kit::px(400.0), gpui_kit::px(200.0)),
    );
    let cell_width = gpui_kit::px(8.0);
    let rows = [viewport_row(0), viewport_row(1)];
    let y = gpui_kit::px(66.0);
    let cases = [
        (40.0, 0, TerminalSelectionSide::Left),
        (106.0, 0, TerminalSelectionSide::Left),
        (112.0, 0, TerminalSelectionSide::Left),
        (115.9, 0, TerminalSelectionSide::Left),
        (116.0, 0, TerminalSelectionSide::Right),
        (119.9, 0, TerminalSelectionSide::Right),
        (120.0, 1, TerminalSelectionSide::Left),
        (144.0, 4, TerminalSelectionSide::Left),
        (147.9, 4, TerminalSelectionSide::Left),
        (148.0, 4, TerminalSelectionSide::Right),
        (152.0, 4, TerminalSelectionSide::Right),
        (300.0, 4, TerminalSelectionSide::Right),
    ];
    for (x, expected_col, expected_side) in cases {
        assert_eq!(
            canvas_pointer_to_cell_and_side(
                &rows,
                5,
                bounds,
                &metrics,
                gpui_kit::point(gpui_kit::px(x), y),
                cell_width,
            ),
            Some((
                ViewportCell {
                    row: 0,
                    column: expected_col,
                },
                expected_side,
            )),
            "x={x}"
        );
    }
}

#[test]
fn pointer_cell_and_side_survives_non_dyadic_metrics_and_fractional_origin() {
    let settings = dustterm_application::preferences::TerminalSettings::default();
    let metrics = TerminalMetrics::from_settings(&settings, &[]);
    let origin = gpui_kit::point(gpui_kit::px(250.3), gpui_kit::px(36.3));
    let bounds = gpui_kit::bounds(
        origin,
        gpui_kit::size(gpui_kit::px(900.0), gpui_kit::px(600.0)),
    );
    let rows: Vec<_> = (0..24).map(viewport_row).collect();
    let cell_width = gpui_kit::px(6.6);

    assert_eq!(
        canvas_pointer_to_cell_and_side(
            &rows,
            100,
            bounds,
            &metrics,
            gpui_kit::point(gpui_kit::px(0.0), gpui_kit::px(0.0)),
            cell_width,
        ),
        Some((
            ViewportCell { row: 0, column: 0 },
            TerminalSelectionSide::Left,
        ))
    );

    let last_col_right_x = origin.x.as_f32() + metrics.inset + 6.6 * 99.7;
    let last_row_y = origin.y.as_f32() + metrics.inset + metrics.line_height * 23.5;
    assert_eq!(
        canvas_pointer_to_cell_and_side(
            &rows,
            100,
            bounds,
            &metrics,
            gpui_kit::point(gpui_kit::px(last_col_right_x), gpui_kit::px(last_row_y)),
            cell_width,
        ),
        Some((
            ViewportCell {
                row: 23,
                column: 99,
            },
            TerminalSelectionSide::Right,
        ))
    );

    assert_eq!(
        canvas_pointer_to_cell_and_side(
            &rows,
            100,
            bounds,
            &metrics,
            gpui_kit::point(gpui_kit::px(2000.0), gpui_kit::px(2000.0)),
            cell_width,
        ),
        Some((
            ViewportCell {
                row: 23,
                column: 99,
            },
            TerminalSelectionSide::Right,
        ))
    );
}

#[test]
fn scrollbar_geometry_maps_bottom_top_and_drag_offsets() {
    let bottom =
        terminal_scrollbar_geometry(10.0, 100.0, 25, 75, 0).unwrap();
    let top =
        terminal_scrollbar_geometry(10.0, 100.0, 25, 75, 75).unwrap();

    assert_eq!(bottom.thumb_height, 25.0);
    assert_eq!(bottom.thumb_top, 85.0);
    assert_eq!(top.thumb_top, 10.0);
    assert_eq!(scrollbar_drag_offset(0, -75.0, 75, 75.0), Some(75));
    assert_eq!(scrollbar_drag_offset(75, 75.0, 75, 75.0), Some(0));
    assert!(terminal_scrollbar_geometry(0.0, 100.0, 25, 0, 0).is_none());
    assert_eq!(scrollbar_drag_offset(0, f32::NAN, 75, 75.0), None);
}

fn resize_request(binding: UiSessionBinding) -> CanvasResizeRequest {
    CanvasResizeRequest {
        binding,
        size: TerminalSize::new(100, 30, 800, 540).unwrap(),
    }
}

#[test]
fn resize_request_rejects_replaced_session_owner_or_generation() {
    let original = UiSessionBinding {
        session_id: SessionId::parse("session-a").unwrap(),
        owner: SessionOwner::Ui {
            tab_id: TabId::parse("tab-a").unwrap(),
            pane_id: PaneId::parse("pane-a").unwrap(),
        },
        session_generation: 4,
    };
    let request = resize_request(original.clone());

    assert!(binding_matches_current(&request, &original));
    assert!(!binding_matches_current(
        &request,
        &UiSessionBinding {
            session_generation: 5,
            ..original.clone()
        }
    ));
    assert!(!binding_matches_current(
        &request,
        &UiSessionBinding {
            owner: SessionOwner::Ui {
                tab_id: TabId::parse("tab-a").unwrap(),
                pane_id: PaneId::parse("pane-b").unwrap(),
            },
            ..original.clone()
        }
    ));
    assert!(!binding_matches_current(
        &request,
        &UiSessionBinding {
            session_id: SessionId::parse("session-b").unwrap(),
            ..original.clone()
        }
    ));
}

#[test]
fn resize_request_preserves_service_owner_identity() {
    let first = UiSessionBinding {
        session_id: SessionId::parse("session-service-a").unwrap(),
        owner: SessionOwner::Service {
            name: "service-a".to_owned(),
        },
        session_generation: 8,
    };
    let second = UiSessionBinding {
        session_id: SessionId::parse("session-service-b").unwrap(),
        owner: SessionOwner::Service {
            name: "service-b".to_owned(),
        },
        session_generation: 8,
    };
    let request = resize_request(first.clone());

    assert!(binding_matches_current(&request, &first));
    assert!(!binding_matches_current(&request, &second));
}
