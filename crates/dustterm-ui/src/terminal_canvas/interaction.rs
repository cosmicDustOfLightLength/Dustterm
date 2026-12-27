//! Finds the cell under the pointer; it never guesses the column from the width of the text.

use crate::features::terminal_tools::selection::ViewportCell;
use dustterm_terminal::snapshot::TerminalRow;

pub(crate) fn clamp_viewport_cell(
    rows: &[TerminalRow],
    columns: u16,
    cell: ViewportCell,
) -> Option<ViewportCell> {
    if columns == 0 {
        return None;
    }

    let row = rows.iter().find(|row| row.viewport_row == cell.row)?;
    Some(ViewportCell {
        row: row.viewport_row,
        column: cell.column.min(columns.saturating_sub(1)),
    })
}

pub(crate) fn should_defer_selection_clear_on_mouse_down(
    plain_single_left_click: bool,
    has_selection: bool,
) -> bool {
    plain_single_left_click && has_selection
}

pub(crate) fn allows_osc8_click(
    modifier_was_held_on_press: bool,
    modifier_is_held_on_release: bool,
    click_count: usize,
) -> bool {
    modifier_was_held_on_press && modifier_is_held_on_release && click_count == 1
}
