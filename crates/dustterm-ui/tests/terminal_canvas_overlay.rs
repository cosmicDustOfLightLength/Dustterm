
#[path = "../src/terminal_canvas/overlay.rs"]
mod overlay;

use std::ops::Range;
use std::sync::Arc;

use dustterm_terminal::snapshot::{
    TerminalAttributes, TerminalColor, TerminalPoint, TerminalRgb, TerminalRow, TerminalRun,
    TerminalSelection, TerminalSelectionKind, TerminalStyle, TerminalTextCellSpan,
};
use overlay::{
    CellOverlayPaint, CellOverlaySpan, CellTextSegment, TerminalCellOverlay, TerminalOverlayKind,
    TerminalOverlayStyle, search_result_revision_matches, spans_for_row, text_overlay_segments,
};

#[test]
fn search_highlight_requires_matching_snapshot_revision() {
    assert!(search_result_revision_matches(Some(52), 52));
    assert!(!search_result_revision_matches(Some(52), 53));
    assert!(!search_result_revision_matches(None, 52));
}

fn row(absolute_line: i64, viewport_row: u16) -> TerminalRow {
    TerminalRow {
        viewport_row,
        absolute_line,
        wrapped: false,
        runs: Arc::from([]),
    }
}

fn row_with_wide_grapheme(absolute_line: i64, viewport_row: u16) -> TerminalRow {
    TerminalRow {
        viewport_row,
        absolute_line,
        wrapped: false,
        runs: Arc::from([TerminalRun {
            start_column: 1,
            end_column: 3,
            text: Arc::from("\u{4e2d}"),
            cell_spans: Arc::from([TerminalTextCellSpan {
                byte_range: 0.."\u{4e2d}".len(),
                column_range: 1..3,
            }]),
            style: TerminalStyle {
                foreground: TerminalColor::DefaultForeground,
                background: TerminalColor::DefaultBackground,
                underline_color: None,
                attributes: TerminalAttributes::default(),
            },
            hyperlink: None,
        }]),
    }
}

#[test]
fn overlay_segments_expand_to_full_wide_and_combining_graphemes() {
    let spans = [
        CellOverlaySpan {
            start_column: 2,
            end_column: 3,
            kind: TerminalOverlayKind::Search,
            style: None,
        },
        CellOverlaySpan {
            start_column: 5,
            end_column: 6,
            kind: TerminalOverlayKind::Keyword,
            style: None,
        },
    ];

    let segments = text_overlay_segments("A\u{4e2d}e\u{301}🙂", &[], 0, 6, &spans);

    assert_eq!(
        segments,
        vec![
            CellTextSegment {
                byte_range: 0..1,
                column_range: 0..1,
                visible_columns: 0..1,
                paint: None,
            },
            CellTextSegment {
                byte_range: 1..4,
                column_range: 1..3,
                visible_columns: 1..3,
                paint: Some(CellOverlayPaint {
                    kind: TerminalOverlayKind::Search,
                    style: None,
                }),
            },
            CellTextSegment {
                byte_range: 4..7,
                column_range: 3..4,
                visible_columns: 3..4,
                paint: None,
            },
            CellTextSegment {
                byte_range: 7..11,
                column_range: 4..6,
                visible_columns: 4..6,
                paint: Some(CellOverlayPaint {
                    kind: TerminalOverlayKind::Keyword,
                    style: None,
                }),
            },
        ]
    );
}

#[test]
fn overlay_segments_choose_highest_priority_for_overlapping_ranges() {
    let spans = [
        CellOverlaySpan {
            start_column: 0,
            end_column: 2,
            kind: TerminalOverlayKind::Keyword,
            style: None,
        },
        CellOverlaySpan {
            start_column: 1,
            end_column: 2,
            kind: TerminalOverlayKind::ActiveSearch,
            style: None,
        },
    ];

    assert_eq!(
        text_overlay_segments("xy", &[], 0, 2, &spans),
        vec![
            CellTextSegment {
                byte_range: 0..1,
                column_range: 0..1,
                visible_columns: 0..1,
                paint: Some(CellOverlayPaint {
                    kind: TerminalOverlayKind::Keyword,
                    style: None,
                }),
            },
            CellTextSegment {
                byte_range: 1..2,
                column_range: 1..2,
                visible_columns: 1..2,
                paint: Some(CellOverlayPaint {
                    kind: TerminalOverlayKind::ActiveSearch,
                    style: None,
                }),
            },
        ]
    );
}

#[test]
fn row_spans_resolve_reverse_selection_and_absolute_overlay_ranges() {
    let selected = TerminalSelection {
        start: TerminalPoint {
            line: 42,
            column: 5,
        },
        end: TerminalPoint {
            line: 42,
            column: 3,
        },
        kind: TerminalSelectionKind::Character,
    };
    let overlay = TerminalCellOverlay {
        range: TerminalPoint {
            line: 42,
            column: 1,
        }..TerminalPoint {
            line: 42,
            column: 3,
        },
        kind: TerminalOverlayKind::Search,
        style: None,
    };

    let spans = spans_for_row(&row(42, 7), 8, Some(selected), &[overlay]);

    assert_eq!(
        spans,
        vec![
            CellOverlaySpan {
                start_column: 1,
                end_column: 3,
                kind: TerminalOverlayKind::Search,
                style: None,
            },
            CellOverlaySpan {
                start_column: 3,
                end_column: 6,
                kind: TerminalOverlayKind::Selection,
                style: None,
            },
        ]
    );
    assert!(spans_for_row(&row(43, 8), 8, Some(selected), &[]).is_empty());
}

#[test]
fn semantic_word_selection_uses_engine_expanded_range() {
    let selected = TerminalSelection {
        start: TerminalPoint {
            line: 42,
            column: 2,
        },
        end: TerminalPoint {
            line: 42,
            column: 5,
        },
        kind: TerminalSelectionKind::Word,
    };

    assert_eq!(
        spans_for_row(&row(42, 0), 8, Some(selected), &[]),
        vec![CellOverlaySpan {
            start_column: 2,
            end_column: 6,
            kind: TerminalOverlayKind::Selection,
            style: None,
        }]
    );
}

#[test]
fn row_spans_clip_to_columns_and_ignore_empty_ranges() {
    let overlays = [
        TerminalCellOverlay {
            range: TerminalPoint { line: 4, column: 6 }..TerminalPoint {
                line: 4,
                column: 20,
            },
            kind: TerminalOverlayKind::Search,
            style: None,
        },
        TerminalCellOverlay {
            range: TerminalPoint { line: 5, column: 0 }..TerminalPoint { line: 5, column: 4 },
            kind: TerminalOverlayKind::Search,
            style: None,
        },
    ];
    assert_eq!(
        spans_for_row(&row(4, 0), 8, None, &overlays),
        vec![CellOverlaySpan {
            start_column: 6,
            end_column: 8,
            kind: TerminalOverlayKind::Search,
            style: None,
        }]
    );
    assert!(spans_for_row(&row(4, 0), 0, None, &overlays).is_empty());
}

#[test]
fn overlay_ranges_are_end_exclusive() {
    let range: Range<TerminalPoint> = TerminalPoint {
        line: -2,
        column: 1,
    }..TerminalPoint {
        line: -2,
        column: 2,
    };
    let overlay = TerminalCellOverlay {
        range,
        kind: TerminalOverlayKind::Keyword,
        style: None,
    };

    assert_eq!(
        spans_for_row(&row(-2, 0), 10, None, &[overlay])[0].end_column,
        2
    );
}

#[test]
fn overlay_uses_engine_cell_mapping_and_resolved_keyword_colors() {
    let style = TerminalOverlayStyle {
        foreground: Some(TerminalRgb::new(0x11, 0x22, 0x33)),
        background: Some(TerminalRgb::new(0x44, 0x55, 0x66)),
    };
    let overlay = TerminalCellOverlay {
        range: TerminalPoint { line: 9, column: 3 }..TerminalPoint { line: 9, column: 4 },
        kind: TerminalOverlayKind::Keyword,
        style: Some(style),
    };
    let spans = spans_for_row(&row(9, 0), 8, None, &[overlay]);
    let cell_spans = [TerminalTextCellSpan {
        byte_range: 0.."\u{4e2d}".len(),
        column_range: 2..4,
    }];

    assert_eq!(
        text_overlay_segments("\u{4e2d}", &cell_spans, 0, 8, &spans),
        vec![CellTextSegment {
            byte_range: 0.."\u{4e2d}".len(),
            column_range: 2..4,
            visible_columns: 2..4,
            paint: Some(CellOverlayPaint {
                kind: TerminalOverlayKind::Keyword,
                style: Some(style),
            }),
        }]
    );
}

#[test]
fn overlay_on_wide_grapheme_trailing_cell_expands_to_full_cell_span() {
    let overlay = TerminalCellOverlay {
        range: TerminalPoint { line: 9, column: 2 }..TerminalPoint { line: 9, column: 3 },
        kind: TerminalOverlayKind::Search,
        style: None,
    };

    assert_eq!(
        spans_for_row(&row_with_wide_grapheme(9, 0), 8, None, &[overlay]),
        vec![CellOverlaySpan {
            start_column: 1,
            end_column: 3,
            kind: TerminalOverlayKind::Search,
            style: None,
        }]
    );
}

#[test]
fn wide_grapheme_keeps_original_cell_origin_when_partially_clipped() {
    let segment = text_overlay_segments(
        "\u{4e2d}",
        &[TerminalTextCellSpan {
            byte_range: 0.."\u{4e2d}".len(),
            column_range: 1..3,
        }],
        0,
        2,
        &[],
    );

    assert_eq!(
        segment,
        vec![CellTextSegment {
            byte_range: 0.."\u{4e2d}".len(),
            column_range: 1..3,
            visible_columns: 1..2,
            paint: None,
        }]
    );
}
