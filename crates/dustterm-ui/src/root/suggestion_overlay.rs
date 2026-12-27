//! Where a suggestion is drawn and when it makes room.

use gpui_kit::{
    AnyElement, AvailableSpace, Bounds, ContentMask, Entity, Hsla, IntoElement, Pixels, Point,
    ShapedLine, SharedString, Size, TextAlign, Window, canvas, div, point, prelude::*, px, size,
};
use dustterm_terminal::snapshot::{RenderSnapshot, TerminalCursor};

use super::command_suggestions::TerminalCommandSuggestionMenu;
use crate::terminal_metrics::TerminalMetrics;

pub(super) fn anchor_available(snapshot: &RenderSnapshot, has_selection: bool) -> bool {
    !has_selection
        && snapshot.selection.is_none()
        && snapshot.scrollback_offset == 0
        && !snapshot.modes.alternate_screen
        && snapshot.cursor.visible
        && usize::from(snapshot.cursor.row) < snapshot.rows.len()
        && snapshot.cursor.column < snapshot.size.columns()
}

pub(super) fn has_native_prediction(snapshot: &RenderSnapshot) -> bool {
    snapshot
        .rows
        .iter()
        .find(|row| row.viewport_row == snapshot.cursor.row)
        .is_some_and(|row| {
            row.runs
                .iter()
                .filter(|run| !run.style.attributes.hidden)
                .any(|run| {
                    run.cell_spans.iter().any(|span| {
                        span.column_range.end > snapshot.cursor.column
                            && run.text.get(span.byte_range.clone()).is_none_or(|text| {
                                text.chars().any(|character| !character.is_whitespace())
                            })
                    })
                })
        })
}

struct InlineGhostLine {
    origin: Point<Pixels>,
    clip: Bounds<Pixels>,
    line_height: Pixels,
    line: ShapedLine,
}

impl InlineGhostLine {
    fn new(
        pane: Bounds<Pixels>,
        cursor: TerminalCursor,
        metrics: &TerminalMetrics,
        text: SharedString,
        color: Hsla,
        window: &mut Window,
    ) -> Self {
        let cell_width = metrics.cell_width(window);
        let (origin, clip) = inline_ghost_geometry(pane, cursor, metrics, cell_width);
        let mut style = metrics.text_style(window);
        style.color = color;
        let force_width = text.is_ascii().then_some(cell_width);
        let run = style.to_run(text.len());
        let line =
            window
                .text_system()
                .shape_line(text, px(metrics.font_size), &[run], force_width);
        Self {
            origin,
            clip,
            line_height: px(metrics.line_height),
            line,
        }
    }
}

pub(super) fn inline_ghost(
    selector: SharedString,
    text: SharedString,
    cursor: TerminalCursor,
    metrics: TerminalMetrics,
    color: Hsla,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let ghost = InlineGhostLine::new(bounds, cursor, &metrics, text, color, window);
            let clip = ghost.clip;
            let mut marker = div()
                .id(selector.clone())
                .debug_selector(move || selector.to_string())
                .w(clip.size.width)
                .h(clip.size.height)
                .into_any_element();
            marker.layout_as_root(
                Size {
                    width: AvailableSpace::Definite(clip.size.width),
                    height: AvailableSpace::Definite(clip.size.height),
                },
                window,
                cx,
            );
            marker.prepaint_at(clip.origin, window, cx);
            (marker, ghost)
        },
        |_, (mut marker, ghost), window, cx| {
            marker.paint(window, cx);
            window.with_content_mask(Some(ContentMask { bounds: ghost.clip }), |window| {
                if let Err(error) = ghost.line.paint(
                    ghost.origin,
                    ghost.line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                ) {
                    tracing::warn!(%error, "failed to paint terminal inline suggestion");
                }
            });
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

fn inline_ghost_geometry(
    pane: Bounds<Pixels>,
    cursor: TerminalCursor,
    metrics: &TerminalMetrics,
    cell_width: Pixels,
) -> (Point<Pixels>, Bounds<Pixels>) {
    let origin = metrics.cell_origin(pane.origin, cursor.row, cursor.column, cell_width);
    let clip = Bounds::new(
        origin,
        size(
            (pane.right() - origin.x).max(px(0.)),
            px(metrics.line_height),
        ),
    )
    .intersect(&pane);
    (origin, clip)
}

pub(super) fn anchored_menu(
    menu: Entity<TerminalCommandSuggestionMenu>,
    cursor: TerminalCursor,
    metrics: TerminalMetrics,
) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let mut content: AnyElement = div()
                .w(bounds.size.width.min(px(440.)))
                .max_h(bounds.size.height)
                .overflow_hidden()
                .child(menu)
                .into_any_element();
            let content_size = content.layout_as_root(
                Size {
                    width: AvailableSpace::Definite(bounds.size.width),
                    height: AvailableSpace::Definite(bounds.size.height),
                },
                window,
                cx,
            );
            let cell_width = metrics.cell_width(window);
            let cursor_origin =
                metrics.cell_origin(bounds.origin, cursor.row, cursor.column, cell_width);
            let position =
                menu_position(bounds, cursor_origin, px(metrics.line_height), content_size);
            content.prepaint_at(position, window, cx);
            content
        },
        |_, mut content, window, cx| content.paint(window, cx),
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

fn menu_position(
    pane: Bounds<Pixels>,
    cursor: Point<Pixels>,
    line_height: Pixels,
    menu: Size<Pixels>,
) -> Point<Pixels> {
    let left = pane.origin.x.as_f32();
    let top = pane.origin.y.as_f32();
    let right = left + pane.size.width.as_f32();
    let bottom = top + pane.size.height.as_f32();
    let width = menu.width.as_f32().min(pane.size.width.as_f32()).max(0.);
    let height = menu.height.as_f32().min(pane.size.height.as_f32()).max(0.);
    let x = cursor.x.as_f32().clamp(left, (right - width).max(left));
    let below = cursor.y.as_f32() + line_height.as_f32();
    let y = if below + height <= bottom {
        below
    } else {
        cursor.y.as_f32() - height
    }
    .clamp(top, (bottom - height).max(top));
    point(px(x), px(y))
}

#[cfg(test)]
#[path = "../../tests/unit/root_suggestion_overlay.rs"]
mod tests;
