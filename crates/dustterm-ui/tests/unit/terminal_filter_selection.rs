use dustterm_domain::{identity::SessionId, sessions::TerminalSize};
use dustterm_terminal::engine::{TerminalEngine, TerminalLimits};

use super::*;

fn engine() -> TerminalEngine {
    let size = TerminalSize::new(12, 4, 0, 0).unwrap();
    TerminalEngine::new(SessionId::new(), size, TerminalLimits::default()).unwrap()
}

fn at(rows: &[FilteredRow], row: usize, byte: usize) -> TextPoint {
    TextPoint {
        line: rows[row].line,
        byte,
    }
}

#[test]
fn selected_text_skips_hidden_lines_and_joins_wrapped_ones() {
    let mut engine = engine();
    engine.process_output("err zażółć\r\nok\r\nerr long line here\r\nerr 3\r\n".as_bytes());
    let rows = engine.filtered_lines("err", 100).rows;

    let mut selection = Selection::new(at(&rows, 0, 4), Unit::Character, &rows);
    assert!(selection.is_empty());
    selection.extend(at(&rows, 3, 3), &rows);
    assert_eq!(selection.text(&rows), "zażółć\nerr long line here\nerr");
    // Dragged the other way.
    selection.extend(at(&rows, 0, 0), &rows);
    assert_eq!(selection.text(&rows), "err ");

    assert_eq!(
        Selection::all(&rows).unwrap().text(&rows),
        "err zażółć\nerr long line here\nerr 3"
    );
}

#[test]
fn double_click_takes_the_word_and_triple_click_the_whole_line() {
    let mut engine = engine();
    engine.process_output("err zażółć\r\nerr long line here\r\n".as_bytes());
    let rows = engine.filtered_lines("err", 100).rows;
    let word = Selection::new(at(&rows, 0, 6), Unit::Word, &rows);
    assert_eq!(word.text(&rows), "zażółć");
    let line = Selection::new(at(&rows, 2, 1), Unit::Line, &rows);
    assert_eq!(line.text(&rows), "err long line here");
}

#[test]
fn new_lines_do_not_move_the_selection() {
    let mut engine = engine();
    engine.process_output(b"err 1\r\nerr 2\r\n");
    let rows = engine.filtered_lines("err", 100).rows;
    let selection = Selection::new(at(&rows, 1, 0), Unit::Line, &rows);
    for number in 3..40 {
        engine.process_output(format!("err {number}\r\nok\r\n").as_bytes());
    }
    let rows = engine.filtered_lines("err", 100).rows;
    assert_eq!(selection.text(&rows), "err 2");
}
