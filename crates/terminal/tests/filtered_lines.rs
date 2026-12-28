//! The line filter: found lines, wrapped lines and the newest ones when there are too many.

use dustterm_domain::{identity::SessionId, sessions::TerminalSize};
use dustterm_terminal::{engine::{TerminalEngine, TerminalLimits}, snapshot::FilteredLines};

fn engine(columns: u16, output: &str) -> TerminalEngine {
    let size = TerminalSize::new(columns, 4, 0, 0).unwrap();
    let mut engine = TerminalEngine::new(SessionId::new(), size, TerminalLimits::default()).unwrap();
    engine.process_output(output.as_bytes());
    engine
}

/// The text of every row with the found phrase in brackets.
fn marked(lines: &FilteredLines) -> Vec<String> {
    lines
        .rows
        .iter()
        .map(|row| {
            let mut text: String = row.runs.iter().map(|run| &*run.text).collect();
            for found in row.matches.iter().rev() {
                text.insert(found.end, ']');
                text.insert(found.start, '[');
            }
            text
        })
        .collect()
}

#[test]
fn only_lines_with_the_phrase_from_the_whole_history() {
    let engine = engine(
        40,
        "ok 1\r\n\x1b[31mERROR\x1b[0m: no power\r\nok 2\r\nok 3\r\nok 4\r\nok 5\r\nżółty błąd, error error\r\n$ ",
    );
    let lines = engine.filtered_lines("err", 100);
    assert_eq!((lines.total, lines.shown), (2, 2));
    assert_eq!(marked(&lines), ["[ERR]OR: no power", "żółty błąd, [err]or [err]or"]);
    assert_eq!(lines.text(), "ERROR: no power\nżółty błąd, error error\n");
    // The colour of the word is kept.
    assert_eq!(&*lines.rows[0].runs[0].text, "ERROR");
    assert_ne!(lines.rows[0].runs[0].style, lines.rows[0].runs[1].style);
    // Signs with a meaning in regular expressions are ordinary text.
    assert_eq!(engine.filtered_lines(".*", 100).total, 0);
    assert_eq!(engine.filtered_lines("", 100).total, 0);
}

#[test]
fn a_wrapped_line_is_shown_whole() {
    let engine = engine(10, "0123456error89\r\nother\r\n");
    let lines = engine.filtered_lines("ERROR", 100);
    assert_eq!(lines.total, 1);
    assert_eq!(marked(&lines), ["0123456[err]", "[or]89"]);
    assert_eq!(lines.text(), "0123456error89\n");
}

#[test]
fn too_many_lines_leave_the_newest_ones() {
    let output: String = (0..50).map(|line| format!("err {line}\r\n")).collect();
    let lines = engine(20, &output).filtered_lines("err", 3);
    assert_eq!((lines.total, lines.shown), (50, 3));
    assert_eq!(marked(&lines), ["[err] 47", "[err] 48", "[err] 49"]);
}
