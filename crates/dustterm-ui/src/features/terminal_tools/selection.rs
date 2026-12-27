//! Maps a selection to cells and copies it.

use gpui_kit::component::Sizable as _;
use gpui_kit::{
    ClickEvent, Context, EventEmitter, IntoElement, Render, Window, component::button::Button, div,
    prelude::*, px,
};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::identity::SessionId;
use dustterm_terminal::snapshot::{
    RenderSnapshot, SelectionViewport, TerminalPoint, TerminalRow, TerminalSelection,
    TerminalSelectionKind, TerminalSelectionSide,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use crate::theme::ThemeTokens;
use crate::ui_button::icon_button;

static NEXT_TERMINAL_SELECTION_GESTURE_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ViewportCell {
    pub row: u16,
    pub column: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ViewportSelectionDrag {
    session_id: SessionId,
    binding: Option<UiSessionBinding>,
    generation: u64,
    gesture_id: u64,
    next_scroll_request_id: u64,
    start: TerminalPoint,
    start_side: Option<TerminalSelectionSide>,
    start_scroll_origin: Option<u64>,
    start_grid_epoch: Option<u64>,
    last_end: TerminalPoint,
    last_viewport: Option<SelectionViewport>,
    selection_kind: TerminalSelectionKind,
    last_cell: Option<ViewportCell>,
    last_side: Option<TerminalSelectionSide>,
    edge_direction: i8,
    pending_scroll: Option<PendingSelectionScroll>,
    pending_release: Option<PendingSelectionRelease>,
    open_link_on_click: bool,
    clear_selection_on_click: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalSelectionGestureToken {
    binding: UiSessionBinding,
    generation: u64,
    gesture_id: u64,
}

impl TerminalSelectionGestureToken {
    pub(crate) fn binding(&self) -> &UiSessionBinding {
        &self.binding
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn for_canvas_gesture(binding: UiSessionBinding, generation: u64) -> Self {
        let gesture_id = NEXT_TERMINAL_SELECTION_GESTURE_ID
            .fetch_add(1, Ordering::Relaxed)
            .max(1);
        Self {
            binding,
            generation,
            gesture_id,
        }
    }

    pub(crate) fn gesture_id(&self) -> u64 {
        self.gesture_id
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TerminalSelectionGestureFrame {
    pub start: TerminalPoint,
    pub cell: ViewportCell,
    pub side: Option<TerminalSelectionSide>,
    pub selection_kind: TerminalSelectionKind,
    pub edge_direction: i8,
    pub gesture_id: u64,
    pub pending_scroll: Option<PendingSelectionScroll>,
    pub pending_release: Option<PendingSelectionRelease>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PendingSelectionScroll {
    pub offset: usize,
    pub requested_at: Instant,
    pub request_id: u64,
    pub min_snapshot_revision: Option<u64>,
}

impl PendingSelectionScroll {
    pub(crate) fn is_acknowledged_by(&self, snapshot_revision: u64) -> bool {
        self.min_snapshot_revision
            .is_some_and(|minimum| snapshot_revision >= minimum)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PendingSelectionRelease {
    pub cell: ViewportCell,
    pub side: Option<TerminalSelectionSide>,
    pub plain_unmodified_release: bool,
    pub modifier_is_held: bool,
    pub click_count: usize,
}

impl ViewportSelectionDrag {
    pub fn new(session_id: SessionId, start: TerminalPoint, open_link_on_click: bool) -> Self {
        Self::new_with_clear_selection_on_click(session_id, start, open_link_on_click, false)
    }

    pub fn new_with_clear_selection_on_click(
        session_id: SessionId,
        start: TerminalPoint,
        open_link_on_click: bool,
        clear_selection_on_click: bool,
    ) -> Self {
        Self {
            session_id,
            binding: None,
            generation: 0,
            gesture_id: 0,
            next_scroll_request_id: 1,
            start,
            start_side: None,
            start_scroll_origin: None,
            start_grid_epoch: None,
            last_end: start,
            last_viewport: None,
            selection_kind: TerminalSelectionKind::Character,
            last_cell: None,
            last_side: None,
            edge_direction: 0,
            pending_scroll: None,
            pending_release: None,
            open_link_on_click,
            clear_selection_on_click,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_canvas_gesture(
        binding: UiSessionBinding,
        generation: u64,
        gesture_id: u64,
        start: TerminalPoint,
        cell: ViewportCell,
        selection_kind: TerminalSelectionKind,
        open_link_on_click: bool,
        clear_selection_on_click: bool,
    ) -> Self {
        Self {
            session_id: binding.session_id.clone(),
            binding: Some(binding),
            generation,
            gesture_id,
            next_scroll_request_id: 1,
            start,
            start_side: None,
            start_scroll_origin: None,
            start_grid_epoch: None,
            last_end: start,
            last_viewport: None,
            selection_kind,
            last_cell: Some(cell),
            last_side: None,
            edge_direction: 0,
            pending_scroll: None,
            pending_release: None,
            open_link_on_click,
            clear_selection_on_click,
        }
    }

    pub(crate) fn with_start_viewport(mut self, viewport: &SelectionViewport) -> Self {
        self.start_side = viewport.endpoint_side;
        self.start_scroll_origin = Some(viewport.scroll_origin);
        self.start_grid_epoch = Some(viewport.grid_epoch);
        self.last_side = viewport.endpoint_side;
        self.last_viewport = Some(viewport.clone());
        self
    }

    pub(crate) fn update(
        &mut self,
        end: TerminalPoint,
        cell: ViewportCell,
        edge_direction: i8,
        viewport: &SelectionViewport,
    ) -> Option<TerminalSelection> {
        self.last_cell = Some(cell);
        self.last_side = viewport.endpoint_side;
        self.edge_direction = edge_direction.signum();
        let viewport_changed = self.last_viewport.as_ref() != Some(viewport);
        self.last_viewport = Some(viewport.clone());
        let changed = self.last_end != end || viewport_changed;
        self.last_end = end;
        if !changed {
            return None;
        }
        Some(TerminalSelection {
            start: self.start,
            end,
            kind: self.selection_kind,
        })
    }

    pub(crate) fn frame_state(
        &self,
        binding: &UiSessionBinding,
        generation: u64,
    ) -> Option<TerminalSelectionGestureFrame> {
        if self.binding.as_ref() != Some(binding) || self.generation != generation {
            return None;
        }
        Some(TerminalSelectionGestureFrame {
            start: self.start,
            cell: self.last_cell?,
            side: self.last_side,
            selection_kind: self.selection_kind,
            edge_direction: self.edge_direction,
            gesture_id: self.gesture_id,
            pending_scroll: self.pending_scroll,
            pending_release: self.pending_release,
        })
    }

    pub(crate) fn update_pointer(
        &mut self,
        cell: ViewportCell,
        side: Option<TerminalSelectionSide>,
        edge_direction: i8,
    ) {
        self.last_cell = Some(cell);
        self.last_side = side;
        self.edge_direction = edge_direction.signum();
    }

    pub(crate) fn defer_release_until_scroll_ack(
        &mut self,
        cell: ViewportCell,
        side: Option<TerminalSelectionSide>,
        plain_unmodified_release: bool,
        modifier_is_held: bool,
        click_count: usize,
    ) {
        self.update_pointer(cell, side, 0);
        self.pending_release = Some(PendingSelectionRelease {
            cell,
            side,
            plain_unmodified_release,
            modifier_is_held,
            click_count,
        });
    }

    pub(crate) fn register_pending_scroll(
        &mut self,
        binding: &UiSessionBinding,
        gesture_id: u64,
        offset: usize,
        requested_at: Instant,
    ) -> Option<u64> {
        if self.binding.as_ref() != Some(binding)
            || self.gesture_id != gesture_id
            || self.pending_scroll.is_some()
        {
            return None;
        }
        let request_id = self.next_scroll_request_id;
        self.next_scroll_request_id = request_id.checked_add(1)?;
        self.pending_scroll = Some(PendingSelectionScroll {
            offset,
            requested_at,
            request_id,
            min_snapshot_revision: None,
        });
        Some(request_id)
    }

    pub(crate) fn acknowledge_pending_scroll(
        &mut self,
        binding: &UiSessionBinding,
        gesture_id: u64,
        request_id: u64,
        min_snapshot_revision: u64,
    ) -> bool {
        if self.binding.as_ref() != Some(binding) || self.gesture_id != gesture_id {
            return false;
        }
        let Some(pending) = self.pending_scroll.as_mut() else {
            return false;
        };
        if pending.request_id != request_id {
            return false;
        }
        pending.min_snapshot_revision = Some(min_snapshot_revision);
        true
    }

    pub(crate) fn clear_pending_scroll(&mut self) {
        self.pending_scroll = None;
    }

    pub(crate) fn token_for_binding(
        &self,
        binding: &UiSessionBinding,
    ) -> Option<TerminalSelectionGestureToken> {
        (self.binding.as_ref() == Some(binding)).then(|| TerminalSelectionGestureToken {
            binding: binding.clone(),
            generation: self.generation,
            gesture_id: self.gesture_id,
        })
    }

    pub(crate) fn belongs_to_binding(&self, binding: Option<&UiSessionBinding>) -> bool {
        self.binding.as_ref() == binding
    }

    pub(crate) fn canvas_cancellation_identity(&self) -> Option<(SessionId, u64)> {
        self.binding
            .as_ref()
            .map(|binding| (binding.session_id.clone(), self.gesture_id))
    }

    fn selection_for_in_viewport(
        &self,
        end: TerminalPoint,
        viewport: Option<&SelectionViewport>,
    ) -> Option<TerminalSelection> {
        let effective_start = match (self.start_scroll_origin, viewport) {
            (Some(start_origin), Some(viewport))
                if self.start_grid_epoch.is_none()
                    || self.start_grid_epoch == Some(viewport.grid_epoch) =>
            {
                let shifted_line = i128::from(self.start.line) + i128::from(start_origin)
                    - i128::from(viewport.scroll_origin);
                TerminalPoint {
                    line: shifted_line.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
                    column: self.start.column,
                }
            }
            _ => self.start,
        };
        let end_side = viewport.and_then(|viewport| viewport.endpoint_side);
        let empty = selection_endpoints_are_empty(
            effective_start,
            self.start_side,
            end,
            end_side,
            self.selection_kind,
        );
        (!empty).then_some(TerminalSelection {
            start: self.start,
            end,
            kind: self.selection_kind,
        })
    }

    pub fn finish(
        self,
        session_id: &SessionId,
        end: TerminalPoint,
    ) -> Option<CompletedViewportSelectionDrag> {
        self.finish_after_release(session_id, end, false)
    }

    pub fn finish_after_release(
        self,
        session_id: &SessionId,
        end: TerminalPoint,
        plain_unmodified_release: bool,
    ) -> Option<CompletedViewportSelectionDrag> {
        self.finish_after_release_with_viewport(session_id, end, None, plain_unmodified_release)
    }

    pub(crate) fn finish_after_release_in_viewport(
        self,
        session_id: &SessionId,
        end: TerminalPoint,
        viewport: &SelectionViewport,
        plain_unmodified_release: bool,
    ) -> Option<CompletedViewportSelectionDrag> {
        self.finish_after_release_with_viewport(
            session_id,
            end,
            Some(viewport),
            plain_unmodified_release,
        )
    }

    fn finish_after_release_with_viewport(
        self,
        session_id: &SessionId,
        end: TerminalPoint,
        viewport: Option<&SelectionViewport>,
        plain_unmodified_release: bool,
    ) -> Option<CompletedViewportSelectionDrag> {
        if &self.session_id != session_id {
            return None;
        }

        let selection = self.selection_for_in_viewport(end, viewport);
        let clear_selection =
            self.clear_selection_on_click && plain_unmodified_release && selection.is_none();
        Some(CompletedViewportSelectionDrag {
            start: self.start,
            open_link_on_click: self.open_link_on_click,
            selection,
            clear_selection,
        })
    }
}

fn selection_endpoints_are_empty(
    start: TerminalPoint,
    start_side: Option<TerminalSelectionSide>,
    end: TerminalPoint,
    end_side: Option<TerminalSelectionSide>,
    kind: TerminalSelectionKind,
) -> bool {
    match kind {
        TerminalSelectionKind::Word | TerminalSelectionKind::Line => false,
        TerminalSelectionKind::Character => match (start_side, end_side) {
            (Some(start_side), Some(end_side)) => {
                let ((first, first_side), (second, second_side)) =
                    if (start.line, start.column) > (end.line, end.column) {
                        ((end, end_side), (start, start_side))
                    } else {
                        ((start, start_side), (end, end_side))
                    };
                (first == second && first_side == second_side)
                    || (first.line == second.line
                        && first.column.checked_add(1) == Some(second.column)
                        && first_side == TerminalSelectionSide::Right
                        && second_side == TerminalSelectionSide::Left)
            }
            _ => start == end,
        },
        TerminalSelectionKind::Block => match (start_side, end_side) {
            (Some(start_side), Some(end_side)) => {
                (start.column == end.column && start_side == end_side)
                    || (start.column.checked_add(1) == Some(end.column)
                        && start_side == TerminalSelectionSide::Right
                        && end_side == TerminalSelectionSide::Left)
                    || (end.column.checked_add(1) == Some(start.column)
                        && start_side == TerminalSelectionSide::Left
                        && end_side == TerminalSelectionSide::Right)
            }
            _ => false,
        },
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompletedViewportSelectionDrag {
    pub start: TerminalPoint,
    pub open_link_on_click: bool,
    pub selection: Option<TerminalSelection>,
    pub clear_selection: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalSelectionEvent {
    Copy { session_id: SessionId },
    Clear { session_id: SessionId },
}

pub struct SelectionControls {
    session_id: Option<SessionId>,
    selected_chars: Option<usize>,
}

impl EventEmitter<TerminalSelectionEvent> for SelectionControls {}

impl SelectionControls {
    pub fn new(session_id: Option<SessionId>) -> Self {
        Self {
            session_id,
            selected_chars: None,
        }
    }

    pub fn set_session(&mut self, session_id: Option<SessionId>, cx: &mut Context<Self>) {
        if self.session_id != session_id {
            self.session_id = session_id;
            self.selected_chars = None;
            cx.notify();
        }
    }

    pub fn set_selected_chars(
        &mut self,
        session_id: &SessionId,
        selected_chars: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id) {
            return;
        }
        self.selected_chars = selected_chars.filter(|count| *count > 0);
        cx.notify();
    }
}

impl Render for SelectionControls {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        let selected_chars = self.selected_chars;
        let copy_session = self.session_id.clone();
        let clear_session = self.session_id.clone();
        div()
            .id("terminal-selection-controls")
            .flex()
            .items_center()
            .gap_1()
            .text_color(theme.muted)
            .when_some(
                selected_chars.filter(|_| self.session_id.is_some()),
                |bar, count| {
                    bar.child(
                        div()
                            .text_size(px(11.))
                            .child(crate::locale::text(format!("{count} characters selected"))),
                    )
                    .child(
                        icon_button(
                            "terminal-selection-copy",
                            gpui_kit::assets::IconName::Copy,
                            crate::locale::text("Copy selected terminal text"),
                        )
                        .with_size(gpui_kit::component::Size::Medium)
                        .on_click(cx.listener(
                            move |_, _: &ClickEvent, _, cx| {
                                if let Some(session_id) = copy_session.clone() {
                                    cx.emit(TerminalSelectionEvent::Copy { session_id });
                                }
                            },
                        )),
                    )
                    .child(
                        Button::new("terminal-selection-clear")
                            .compact()
                            .label(crate::locale::text("Clear selection"))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                if let Some(session_id) = clear_session.clone() {
                                    cx.emit(TerminalSelectionEvent::Clear { session_id });
                                }
                            })),
                    )
                },
            )
    }
}

pub fn selection_from_viewport_drag(
    rows: &[TerminalRow],
    columns: u16,
    start: ViewportCell,
    end: ViewportCell,
    kind: TerminalSelectionKind,
) -> Option<TerminalSelection> {
    let start = terminal_point_from_cell(rows, columns, start)?;
    let end = terminal_point_from_cell(rows, columns, end)?;
    Some(TerminalSelection { start, end, kind })
}

pub fn terminal_point_from_cell(
    rows: &[TerminalRow],
    columns: u16,
    cell: ViewportCell,
) -> Option<TerminalPoint> {
    if columns == 0 {
        return None;
    }
    let row = rows.iter().find(|row| row.viewport_row == cell.row)?;
    Some(TerminalPoint {
        line: row.absolute_line,
        column: cell.column.min(columns.saturating_sub(1)),
    })
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn terminal_point_and_viewport_from_cell(
    snapshot: &RenderSnapshot,
    cell: ViewportCell,
) -> Option<(TerminalPoint, SelectionViewport)> {
    terminal_point_and_viewport_from_cell_with_side(snapshot, cell, None)
}

pub(crate) fn terminal_point_and_viewport_from_cell_with_side(
    snapshot: &RenderSnapshot,
    cell: ViewportCell,
    endpoint_side: Option<TerminalSelectionSide>,
) -> Option<(TerminalPoint, SelectionViewport)> {
    let point = terminal_point_from_cell(&snapshot.rows, snapshot.size.columns(), cell)?;
    let endpoint_row_witness = i64::try_from(snapshot.scrollback_offset)
        .ok()
        .and_then(|offset| point.line.checked_add(offset))
        .and_then(|row| u16::try_from(row).ok())
        .and_then(|viewport_row| {
            snapshot
                .rows
                .iter()
                .find(|row| row.viewport_row == viewport_row && row.absolute_line == point.line)
        })
        .map(TerminalRow::witness);
    Some((
        point,
        SelectionViewport {
            size: snapshot.size,
            scrollback_offset: snapshot.scrollback_offset,
            scroll_origin: snapshot.scroll_origin,
            grid_epoch: snapshot.grid_epoch,
            endpoint_row_witness,
            endpoint_side,
        },
    ))
}

#[cfg(test)]
#[path = "../../../tests/unit/terminal_selection_drag.rs"]
mod tests;
