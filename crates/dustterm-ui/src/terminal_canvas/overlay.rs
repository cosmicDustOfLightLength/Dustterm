//! Turns terminal positions into areas that match whole characters.

use std::ops::Range;

use dustterm_terminal::snapshot::{
    TerminalPoint, TerminalRgb, TerminalRow, TerminalSelection, TerminalSelectionKind,
    TerminalTextCellSpan,
};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TerminalCellOverlay {
    pub range: Range<TerminalPoint>,
    pub kind: TerminalOverlayKind,
    pub style: Option<TerminalOverlayStyle>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TerminalOverlayStyle {
    pub foreground: Option<TerminalRgb>,
    pub background: Option<TerminalRgb>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum TerminalOverlayKind {
    Keyword,
    Search,
    ActiveSearch,
    Selection,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CellOverlaySpan {
    pub start_column: u16,
    pub end_column: u16,
    pub kind: TerminalOverlayKind,
    pub style: Option<TerminalOverlayStyle>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CellOverlayPaint {
    pub kind: TerminalOverlayKind,
    pub style: Option<TerminalOverlayStyle>,
}

type OverlayColorSortKey = Option<(u8, u8, u8)>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CellTextSegment {
    pub byte_range: Range<usize>,
    pub column_range: Range<u16>,
    pub visible_columns: Range<u16>,
    pub paint: Option<CellOverlayPaint>,
}

pub(crate) fn search_result_revision_matches(
    result_revision: Option<u64>,
    snapshot_revision: u64,
) -> bool {
    result_revision == Some(snapshot_revision)
}

pub(crate) fn spans_for_row(
    row: &TerminalRow,
    columns: u16,
    selection: Option<TerminalSelection>,
    overlays: &[TerminalCellOverlay],
) -> Vec<CellOverlaySpan> {
    if columns == 0 {
        return Vec::new();
    }

    let mut spans = Vec::new();
    if let Some(selection) = selection
        && let Some((start_column, end_column)) =
            selection_span(selection, row.absolute_line, columns)
    {
        spans.push(CellOverlaySpan {
            start_column,
            end_column,
            kind: TerminalOverlayKind::Selection,
            style: None,
        });
    }

    spans.extend(overlays.iter().filter_map(|overlay| {
        range_span(&overlay.range, row.absolute_line, columns).map(|(start_column, end_column)| {
            CellOverlaySpan {
                start_column,
                end_column,
                kind: overlay.kind,
                style: overlay.style,
            }
        })
    }));
    expand_spans_to_cell_boundaries(&mut spans, row);
    for span in &mut spans {
        span.start_column = span.start_column.min(columns);
        span.end_column = span.end_column.min(columns);
    }
    spans.retain(|span| span.start_column < span.end_column);
    spans.sort_unstable_by_key(|span| {
        (
            span.start_column,
            span.end_column,
            span.kind,
            style_sort_key(span.style),
        )
    });
    spans
}

fn expand_spans_to_cell_boundaries(spans: &mut [CellOverlaySpan], row: &TerminalRow) {
    for span in spans {
        for run in row.runs.iter() {
            for cell in run.cell_spans.iter() {
                if cell.column_range.start < span.end_column
                    && span.start_column < cell.column_range.end
                {
                    span.start_column = span.start_column.min(cell.column_range.start);
                    span.end_column = span.end_column.max(cell.column_range.end);
                }
            }
        }
    }
}

pub(crate) fn text_overlay_segments(
    text: &str,
    cell_spans: &[TerminalTextCellSpan],
    start_column: u16,
    end_column: u16,
    spans: &[CellOverlaySpan],
) -> Vec<CellTextSegment> {
    if text.is_empty() || end_column <= start_column {
        return Vec::new();
    }

    let mut segments = Vec::new();
    let mut next_span = 0;
    let mut next_cell_span = 0;
    let mut next_column = start_column;
    let mut active_spans = Vec::new();
    for (byte_start, grapheme) in text.grapheme_indices(true) {
        let byte_end = byte_start + grapheme.len();
        let (column_start, column_end) = grapheme_columns(
            byte_start..byte_end,
            grapheme,
            cell_spans,
            &mut next_cell_span,
            next_column,
        );
        next_column = next_column.max(column_end);
        let visible_start = column_start.max(start_column);
        let visible_end = column_end.min(end_column);
        if visible_end <= visible_start {
            continue;
        }

        active_spans.retain(|span: &CellOverlaySpan| span.end_column > visible_start);
        while let Some(span) = spans
            .get(next_span)
            .filter(|span| span.start_column < visible_end)
        {
            if span.end_column > visible_start {
                active_spans.push(*span);
            }
            next_span += 1;
        }
        let paint = active_spans
            .iter()
            .filter(|span| span.start_column < visible_end && visible_start < span.end_column)
            .max_by_key(|span| (span.kind, style_sort_key(span.style)))
            .map(|span| CellOverlayPaint {
                kind: span.kind,
                style: span.style,
            });
        segments.push(CellTextSegment {
            byte_range: byte_start..byte_end,
            column_range: column_start..column_end,
            visible_columns: visible_start..visible_end,
            paint,
        });
    }
    segments
}

fn grapheme_columns(
    byte_range: Range<usize>,
    grapheme: &str,
    cell_spans: &[TerminalTextCellSpan],
    next_cell_span: &mut usize,
    start_column: u16,
) -> (u16, u16) {
    while cell_spans
        .get(*next_cell_span)
        .is_some_and(|span| span.byte_range.end <= byte_range.start)
    {
        *next_cell_span += 1;
    }
    let mut mapped: Option<(u16, u16)> = None;
    while let Some(span) = cell_spans
        .get(*next_cell_span)
        .filter(|span| span.byte_range.start < byte_range.end)
    {
        mapped = Some(match mapped {
            Some((start, end)) => (
                start.min(span.column_range.start),
                end.max(span.column_range.end),
            ),
            None => (span.column_range.start, span.column_range.end),
        });
        *next_cell_span += 1;
    }
    mapped.unwrap_or_else(|| {
        let width = UnicodeWidthStr::width(grapheme)
            .max(1)
            .min(usize::from(u16::MAX)) as u16;
        (start_column, start_column.saturating_add(width))
    })
}

pub(super) fn style_sort_key(
    style: Option<TerminalOverlayStyle>,
) -> (OverlayColorSortKey, OverlayColorSortKey) {
    let color_key = |color: Option<TerminalRgb>| color.map(|rgb| (rgb.red, rgb.green, rgb.blue));
    style.map_or((None, None), |style| {
        (color_key(style.foreground), color_key(style.background))
    })
}

fn range_span(range: &Range<TerminalPoint>, line: i64, columns: u16) -> Option<(u16, u16)> {
    if line < range.start.line || line > range.end.line || range.start.line > range.end.line {
        return None;
    }
    let start = if line == range.start.line {
        range.start.column.min(columns)
    } else {
        0
    };
    let end = if line == range.end.line {
        range.end.column.min(columns)
    } else {
        columns
    };
    (start < end).then_some((start, end))
}

fn selection_span(selection: TerminalSelection, line: i64, columns: u16) -> Option<(u16, u16)> {
    let (start, end) = if point_order(selection.start, selection.end).is_gt() {
        (selection.end, selection.start)
    } else {
        (selection.start, selection.end)
    };
    if line < start.line || line > end.line {
        return None;
    }

    match selection.kind {
        TerminalSelectionKind::Line => Some((0, columns)),
        TerminalSelectionKind::Block => inclusive_columns(start.column, end.column, columns),
        TerminalSelectionKind::Character | TerminalSelectionKind::Word => {
            let first = if line == start.line { start.column } else { 0 };
            let last_inclusive = if line == end.line {
                end.column
            } else {
                columns.saturating_sub(1)
            };
            inclusive_columns(first, last_inclusive, columns)
        }
    }
}

fn inclusive_columns(start: u16, end: u16, columns: u16) -> Option<(u16, u16)> {
    if columns == 0 {
        return None;
    }
    let start = start.min(columns.saturating_sub(1));
    let end = end.min(columns.saturating_sub(1));
    let (start, end) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    Some((start, end.saturating_add(1).min(columns)))
}

fn point_order(left: TerminalPoint, right: TerminalPoint) -> std::cmp::Ordering {
    (left.line, left.column).cmp(&(right.line, right.column))
}
