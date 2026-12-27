
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::{Bounds, bounds, point, px, size};
use dustterm_application::preferences::TerminalSettings;
use dustterm_domain::{identity::SessionId, sessions::TerminalSize};
use dustterm_terminal::{
    engine::{TerminalEngine, TerminalLimits},
    snapshot::{
        RenderSnapshot, RenderSnapshotRequest, TerminalAttributes, TerminalColor, TerminalPoint,
        TerminalRgb, TerminalRow, TerminalRun, TerminalSelection, TerminalSelectionKind,
        TerminalStyle, TerminalTextCellSpan,
    },
};

use super::overlay::{TerminalCellOverlay, TerminalOverlayKind, TerminalOverlayStyle};
use super::*;

const ICON_A: &str = "\u{f114}";
const ICON_B: &str = "\u{f017}";

fn snapshot_with_output(output: &str, columns: u16) -> RenderSnapshot {
    let size = TerminalSize::new(columns, 2, 0, 0).expect("valid terminal size");
    let mut engine = TerminalEngine::new(SessionId::new(), size, TerminalLimits::default())
        .expect("bounded terminal engine");
    engine.process_output(output.as_bytes());
    engine.render_snapshot(RenderSnapshotRequest::default())
}

fn cell_text(row: &TerminalRow, column: u16) -> Option<&str> {
    row.runs.iter().find_map(|run| {
        run.cell_spans.iter().find_map(|span| {
            (span.column_range.start <= column && column < span.column_range.end)
                .then(|| &run.text[span.byte_range.clone()])
        })
    })
}

fn test_grid(metrics: &TerminalMetrics, columns: u16) -> TerminalPaintGrid<'_> {
    TerminalPaintGrid {
        canvas_bounds: bounds(
            point(px(0.0), px(0.0)),
            size(
                px(8.0) * f32::from(columns) + px(24.0),
                px(18.0) * 2.0 + px(24.0),
            ),
        ),
        metrics,
        cell_width: px(8.0),
        line_height: px(18.0),
        inset: px(12.0),
    }
}

fn clip_for(row: &TerminalRow, glyph: &str, column: u16, columns: u16) -> Range<u16> {
    let range = column..column.saturating_add(1);
    glyph_clip_columns(row, glyph, range.clone(), range, columns)
}

#[test]
fn single_icon_borrows_one_blank_cell_without_covering_following_text() {
    let snapshot = snapshot_with_output(&format!("{ICON_A} x"), 8);
    let row = &snapshot.rows[0];
    assert_eq!(cell_text(row, 0), Some(ICON_A));
    assert_eq!(cell_text(row, 1), Some(" "));
    assert_eq!(cell_text(row, 2), Some("x"));

    let clip_columns = clip_for(row, ICON_A, 0, 8);
    assert_eq!(clip_columns, 0..2);
    assert_eq!(clip_for(row, "x", 2, 8), 2..3);

    let metrics = TerminalMetrics::from_settings(&TerminalSettings::default(), &[]);
    let grid = test_grid(&metrics, 8);
    let clip = cell_clip(&grid, 0, clip_columns).expect("visible clip");
    assert_eq!(
        clip.origin,
        metrics.cell_origin(grid.canvas_bounds.origin, 0, 0, grid.cell_width)
    );
    assert_eq!(
        clip.right(),
        metrics
            .cell_origin(grid.canvas_bounds.origin, 0, 2, grid.cell_width)
            .x
    );
    assert_eq!(clip.size.width, grid.cell_width * 2.0);
}

#[test]
fn occupied_neighbors_and_run_boundaries_prevent_or_allow_overhang() {
    let icons = snapshot_with_output(&format!("{ICON_A}{ICON_B} "), 8);
    let row = &icons.rows[0];
    assert_eq!(cell_text(row, 0), Some(ICON_A));
    assert_eq!(cell_text(row, 1), Some(ICON_B));
    assert_eq!(clip_for(row, ICON_A, 0, 8), 0..1);
    assert_eq!(clip_for(row, ICON_B, 1, 8), 1..3);

    let ascii = snapshot_with_output(&format!("{ICON_A}x "), 8);
    assert_eq!(clip_for(&ascii.rows[0], ICON_A, 0, 8), 0..1);

    let wide = snapshot_with_output(&format!("{ICON_A}\u{754c} "), 8);
    let row = &wide.rows[0];
    assert_eq!(cell_text(row, 1), Some("\u{754c}"));
    assert_eq!(clip_for(row, ICON_A, 0, 8), 0..1);
    assert_eq!(
        glyph_clip_columns(row, "\u{754c}", 1..3, 1..3, 8),
        1..3,
    );

    let combining = snapshot_with_output(&format!("{ICON_A} \u{301} "), 8);
    let row = &combining.rows[0];
    assert_eq!(cell_text(row, 1), Some(" \u{301}"));
    assert_eq!(clip_for(row, ICON_A, 0, 8), 0..1);

    let colored_blank = snapshot_with_output(&format!("\x1b[31m{ICON_A}\x1b[0m "), 8);
    let row = &colored_blank.rows[0];
    assert!(row.runs.len() >= 2);
    assert_eq!(clip_for(row, ICON_A, 0, 8), 0..2);

    let colored_text = snapshot_with_output(&format!("\x1b[31m{ICON_A}\x1b[0mx "), 8);
    let row = &colored_text.rows[0];
    assert!(row.runs.len() >= 2);
    assert_eq!(clip_for(row, ICON_A, 0, 8), 0..1);
}

#[test]
fn viewport_edge_and_unproven_blank_cells_stay_strict() {
    let last_column = snapshot_with_output(&format!("       {ICON_A}"), 8);
    let row = &last_column.rows[0];
    assert_eq!(cell_text(row, 7), Some(ICON_A));
    assert_eq!(clip_for(row, ICON_A, 7, 8), 7..8);

    let penultimate = snapshot_with_output(&format!("      {ICON_A} "), 8);
    let row = &penultimate.rows[0];
    assert_eq!(cell_text(row, 7), Some(" "));
    assert_eq!(clip_for(row, ICON_A, 6, 8), 6..8);
    assert_eq!(clip_for(row, ICON_A, 6, 7), 6..7);

    let metrics = TerminalMetrics::from_settings(&TerminalSettings::default(), &[]);
    let grid = test_grid(&metrics, 8);
    let clip = cell_clip(&grid, 0, 6..8).expect("capped viewport clip");
    assert_eq!(
        clip.right(),
        metrics
            .cell_origin(grid.canvas_bounds.origin, 0, 8, grid.cell_width)
            .x
    );

    let base_run = TerminalRun {
        start_column: 0,
        end_column: 1,
        text: Arc::from(ICON_A),
        cell_spans: Arc::from([TerminalTextCellSpan {
            byte_range: 0..ICON_A.len(),
            column_range: 0..1,
        }]),
        style: TerminalStyle {
            foreground: TerminalColor::DefaultForeground,
            background: TerminalColor::DefaultBackground,
            underline_color: None,
            attributes: TerminalAttributes::default(),
        },
        hyperlink: None,
    };
    let missing_neighbor = TerminalRow {
        viewport_row: 0,
        absolute_line: 0,
        wrapped: false,
        runs: Arc::from([base_run.clone()]),
    };
    assert_eq!(clip_for(&missing_neighbor, ICON_A, 0, 8), 0..1);
    assert!(!terminal_cell_is_blank(&missing_neighbor, 1));

    let spacer_neighbor = TerminalRow {
        runs: Arc::from([
            base_run.clone(),
            TerminalRun {
                start_column: 1,
                end_column: 2,
                text: Arc::from(""),
                cell_spans: Arc::from([]),
                style: base_run.style,
                hyperlink: None,
            },
        ]),
        ..missing_neighbor
    };
    assert_eq!(clip_for(&spacer_neighbor, ICON_A, 0, 8), 0..1);
    assert!(!terminal_cell_is_blank(&spacer_neighbor, 1));
}

#[test]
fn backgrounds_selection_and_highlights_keep_logical_cell_width() {
    let snapshot = snapshot_with_output(&format!("\x1b[41m{ICON_A}\x1b[0m  "), 8);
    let row = &snapshot.rows[0];
    let metrics = TerminalMetrics::from_settings(&TerminalSettings::default(), &[]);
    let grid = test_grid(&metrics, 8);
    let origin = metrics.cell_origin(grid.canvas_bounds.origin, 0, 0, grid.cell_width);
    let mut terminal_backgrounds = Vec::new();
    collect_terminal_background(
        &row.runs[0],
        0,
        8,
        &grid,
        &snapshot.palette,
        &mut terminal_backgrounds,
    );
    assert_eq!(terminal_backgrounds.len(), 1);
    assert_eq!(terminal_backgrounds[0].0.origin, origin);
    assert_eq!(terminal_backgrounds[0].0.size.width, grid.cell_width);
    assert_eq!(
        terminal_backgrounds[0].0.right(),
        origin.x + grid.cell_width
    );

    let selection = TerminalSelection {
        start: TerminalPoint {
            line: row.absolute_line,
            column: 0,
        },
        end: TerminalPoint {
            line: row.absolute_line,
            column: 0,
        },
        kind: TerminalSelectionKind::Character,
    };
    let overlay = TerminalCellOverlay {
        range: TerminalPoint {
            line: row.absolute_line,
            column: 0,
        }..TerminalPoint {
            line: row.absolute_line,
            column: 1,
        },
        kind: TerminalOverlayKind::Keyword,
        style: Some(TerminalOverlayStyle {
            foreground: None,
            background: Some(TerminalRgb::new(200, 200, 0)),
        }),
    };
    let spans = spans_for_row(row, 8, Some(selection), &[overlay]);
    assert!(spans.iter().all(|span| span.end_column <= 1));
    assert!(
        spans
            .iter()
            .any(|span| span.kind == TerminalOverlayKind::Selection)
    );
    assert!(
        spans
            .iter()
            .any(|span| span.kind == TerminalOverlayKind::Keyword)
    );
    let mut overlay_backgrounds = Vec::new();
    collect_overlay_backgrounds(
        &spans,
        origin,
        &grid,
        &snapshot.palette,
        &mut overlay_backgrounds,
    );
    assert_eq!(overlay_backgrounds.len(), 1);
    assert_eq!(overlay_backgrounds[0].0.size.width, grid.cell_width);
    assert_eq!(overlay_backgrounds[0].0.right(), origin.x + grid.cell_width);
    assert_eq!(clip_for(row, ICON_A, 0, 8), 0..2);
}

#[test]
fn private_use_gate_covers_supplementary_planes_and_excludes_powerline() {
    for glyph in ["\u{e000}", "\u{f114}", "\u{f0001}", "\u{10fffd}"] {
        assert!(is_private_use_icon(glyph), "expected PUA icon: {glyph:?}");
    }
    for glyph in [
        "",
        "A",
        "\u{754c}",
        "\u{f114}\u{fe0f}",
        "\u{e0b0}",
        "\u{e0b2}",
        "\u{e0d7}",
        "\u{2500}",
    ] {
        assert!(!is_private_use_icon(glyph), "unexpected fit: {glyph:?}");
    }
}

#[test]
fn icon_fit_scale_uses_actual_ink_bounds_and_minimal_scale() {
    let ink = Bounds {
        origin: point(px(0.0), px(6.92)),
        size: size(px(18.48), px(16.16)),
    };
    let scale = fit_icon_scale(ink, px(12.0), px(30.0)).expect("overflowing icon scales");
    assert!((scale - 12.0 / 18.48).abs() < 0.0001);
    let scaled_size = size(ink.size.width * scale, ink.size.height * scale);
    let target = fitted_icon_target(ink, scaled_size, px(12.0), px(30.0));
    assert_eq!(target.x, px(0.0));
    assert!((target.y.as_f32() - 9.7532).abs() < 0.001);

    let fits = Bounds {
        origin: point(px(3.8), px(7.52)),
        size: size(px(4.4), px(14.96)),
    };
    assert_eq!(fit_icon_scale(fits, px(12.0), px(30.0)), None);

    let tall = Bounds {
        origin: point(px(1.0), px(-2.0)),
        size: size(px(8.0), px(34.0)),
    };
    let tall_scale = fit_icon_scale(tall, px(12.0), px(30.0)).expect("tall icon scales");
    assert!((tall_scale - 30.0 / 34.0).abs() < 0.0001);
    let tall_target = fitted_icon_target(
        tall,
        size(tall.size.width * tall_scale, tall.size.height * tall_scale),
        px(12.0),
        px(30.0),
    );
    assert_eq!(tall_target.y, px(0.0));
    assert!(tall_target.x >= px(0.0) && tall_target.x + px(8.0) * tall_scale <= px(12.0));

    let shifted = Bounds {
        origin: point(px(-1.0), px(5.0)),
        size: size(px(8.0), px(10.0)),
    };
    let shifted_scale = fit_icon_scale(shifted, px(12.0), px(30.0)).expect("shifted icon aligns");
    assert_eq!(shifted_scale, 1.0);
    assert_eq!(
        fitted_icon_target(shifted, shifted.size, px(12.0), px(30.0)),
        point(px(0.0), px(5.0))
    );

    for invalid in [
        Bounds::default(),
        Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(f32::NAN), px(10.0)),
        },
    ] {
        assert_eq!(fit_icon_scale(invalid, px(12.0), px(30.0)), None);
    }
}

#[test]
fn linux_ink_placement_quantizes_to_device_pixels_with_margin() {
    let center = point(px(6.0), px(15.0));
    let too_wide = Bounds {
        origin: point(px(0.0), px(-1.0)),
        size: size(px(19.0), px(17.0)),
    };
    let ratio = place_linux_scaled_ink(
        too_wide,
        px(1.0).as_f32(),
        point(px(12.0), px(12.0)),
        px(12.0),
        px(30.0),
        center,
    )
    .expect_err("19px ink cannot fit a 12px cell");
    assert!((ratio - 12.0 / 19.0).abs() < 0.0001);

    let fitted = Bounds {
        origin: point(px(0.0), px(-1.0)),
        size: size(px(12.0), px(11.0)),
    };
    let (baseline_x, baseline_y, width_dev, height_dev) = place_linux_scaled_ink(
        fitted,
        1.0,
        point(px(12.0), px(12.0)),
        px(12.0),
        px(30.0),
        center,
    )
    .expect("12px ink fits 1x cell");
    assert_eq!(
        (baseline_x, baseline_y, width_dev, height_dev),
        (12, 32, 12, 11)
    );

    let (baseline_x, _, width_dev, _) = place_linux_scaled_ink(
        fitted,
        1.5,
        point(px(12.0), px(12.0)),
        px(12.0),
        px(30.0),
        center,
    )
    .expect("18 device px ink fits 1.5x cell");
    assert_eq!((baseline_x, width_dev), (18, 18));

    let fraction_ratio = place_linux_scaled_ink(
        fitted,
        1.5,
        point(px(12.2), px(12.0)),
        px(12.0),
        px(30.0),
        center,
    )
    .expect_err("fractional left edge leaves 17 safe device pixels");
    assert!((fraction_ratio - 17.0 / 18.0).abs() < 0.0001);
    let quantized = Bounds {
        origin: point(px(0.0), px(-1.0)),
        size: size(px(17.0 / 1.5), px(11.0)),
    };
    let (baseline_x, _, width_dev, _) = place_linux_scaled_ink(
        quantized,
        1.5,
        point(px(12.2), px(12.0)),
        px(12.0),
        px(30.0),
        center,
    )
    .expect("17 safe device pixels fit fractional cell");
    assert_eq!((baseline_x, width_dev), (19, 17));
}
