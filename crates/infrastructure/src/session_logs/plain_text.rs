//! Turns raw terminal output into readable lines with the date and time in front.
//!
//! A terminal receives more than text: colours, cursor moves, corrections of a typed command.
//! Written to a file as they are, they show up as `[?25l` or `[12;1H`. Here they act on the line
//! the way a terminal would, and only the finished line is written.

use std::time::Duration;

use chrono::{DateTime, Local, TimeDelta};
use dustterm_application::sessions::logging::redact_terminal_text;
use vte::{Params, Parser, Perform};
use zeroize::Zeroizing;

const MAX_LINE_CHARS: usize = 16 * 1024;
const TAB_WIDTH: usize = 8;

pub(super) fn header_time() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S %:z").to_string()
}

pub(super) struct PlainTextLog {
    parser: Parser,
    lines: LineBuilder,
}

impl PlainTextLog {
    pub(super) fn new() -> Self {
        Self {
            parser: Parser::new(),
            lines: LineBuilder {
                started_at: Local::now(),
                now: Duration::ZERO,
                line: Vec::new(),
                column: 0,
                row: None,
                full_screen: false,
                output: Zeroizing::new(String::new()),
            },
        }
    }

    /// Takes output that arrived `elapsed` after the start; returns the lines finished by it.
    pub(super) fn push(&mut self, elapsed: Duration, text: &str) -> Zeroizing<String> {
        self.lines.now = elapsed;
        self.parser.advance(&mut self.lines, text.as_bytes());
        std::mem::take(&mut self.lines.output)
    }

    /// The last line, which has no line break yet.
    pub(super) fn finish(&mut self) -> Zeroizing<String> {
        if !self.lines.line.is_empty() {
            self.lines.end_line();
        }
        std::mem::take(&mut self.lines.output)
    }
}

struct LineBuilder {
    started_at: DateTime<Local>,
    now: Duration,
    line: Vec<char>,
    column: usize,
    /// Known only right after the cursor was placed, until the next line break.
    row: Option<u16>,
    /// Programs such as vim or htop redraw the whole screen; that is not a log.
    full_screen: bool,
    output: Zeroizing<String>,
}

impl LineBuilder {
    fn end_line(&mut self) {
        let text = Zeroizing::new(self.line.iter().collect::<String>());
        let text = text.trim_end();
        if !text.is_empty() {
            let time = TimeDelta::from_std(self.now)
                .map_or(self.started_at, |elapsed| self.started_at + elapsed);
            self.output
                .push_str(&time.format("[%Y-%m-%d %H:%M:%S%.3f] ").to_string());
            // Colours in the middle of a password can hide it from the check of the raw output.
            self.output.push_str(&redact_terminal_text(text).0);
        }
        self.output.push('\n');
        self.line.fill('\0');
        self.line.clear();
        self.column = 0;
    }

    fn put(&mut self, character: char) {
        if self.column >= MAX_LINE_CHARS {
            self.end_line();
        }
        if self.column >= self.line.len() {
            self.line.resize(self.column + 1, ' ');
        }
        self.line[self.column] = character;
        self.column += 1;
    }

    fn move_to_column(&mut self, column: usize) {
        self.column = column.min(MAX_LINE_CHARS);
    }

    /// The cursor goes to another line: what is on this one is finished.
    fn move_to_row(&mut self, row: Option<u16>) {
        if (row.is_none() || row != self.row) && !self.line.is_empty() {
            self.end_line();
        }
        self.row = row;
    }

    fn notice(&mut self, text: &str) {
        if !self.line.is_empty() {
            self.end_line();
        }
        self.line.extend(text.chars());
        self.end_line();
    }
}

impl Perform for LineBuilder {
    fn print(&mut self, character: char) {
        if !self.full_screen {
            self.put(character);
        }
    }

    fn execute(&mut self, byte: u8) {
        if self.full_screen {
            return;
        }
        match byte {
            b'\n' | 0x0b | 0x0c => {
                self.end_line();
                self.row = None;
            }
            b'\r' => self.column = 0,
            0x08 => self.column = self.column.saturating_sub(1),
            b'\t' => self.move_to_column((self.column / TAB_WIDTH + 1) * TAB_WIDTH),
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        let value = |index: usize| params.iter().nth(index).and_then(|item| item.first()).copied();
        let count = usize::from(value(0).unwrap_or(1).max(1));
        if intermediates == b"?" {
            let alternate = params
                .iter()
                .any(|item| matches!(item.first(), Some(47 | 1047 | 1049)));
            if alternate && action == 'h' && !self.full_screen {
                self.notice("--- full-screen program opened, its screen is not recorded ---");
                self.full_screen = true;
            } else if alternate && action == 'l' && self.full_screen {
                self.full_screen = false;
                self.row = None;
                self.notice("--- full-screen program closed ---");
            }
            return;
        }
        if self.full_screen || !intermediates.is_empty() {
            return;
        }
        match action {
            'H' | 'f' => {
                self.move_to_row(Some(value(0).unwrap_or(1).max(1)));
                self.move_to_column(usize::from(value(1).unwrap_or(1).max(1)) - 1);
            }
            'd' => {
                let column = self.column;
                self.move_to_row(Some(value(0).unwrap_or(1).max(1)));
                self.move_to_column(column);
            }
            'A' | 'B' => {
                let column = self.column;
                self.move_to_row(None);
                self.move_to_column(column);
            }
            'E' | 'F' => {
                self.move_to_row(None);
                self.column = 0;
            }
            'C' => self.move_to_column(self.column.saturating_add(count)),
            'D' => self.column = self.column.saturating_sub(count),
            'G' | '`' => self.move_to_column(count - 1),
            'K' => match value(0).unwrap_or(0) {
                0 => self.line.truncate(self.column),
                1 => {
                    let end = (self.column + 1).min(self.line.len());
                    self.line[..end].fill(' ');
                }
                _ => self.line.clear(),
            },
            'J' => match value(0).unwrap_or(0) {
                0 => self.line.truncate(self.column),
                2 | 3 if !self.line.is_empty() => {
                    let column = self.column;
                    self.end_line();
                    self.column = column;
                }
                _ => {}
            },
            'P' if self.column < self.line.len() => {
                let end = (self.column + count).min(self.line.len());
                self.line.drain(self.column..end);
            }
            'X' if self.column < self.line.len() => {
                let end = (self.column + count).min(self.line.len());
                self.line[self.column..end].fill(' ');
            }
            '@' if self.column < self.line.len() => {
                let count = count.min(MAX_LINE_CHARS);
                self.line
                    .splice(self.column..self.column, std::iter::repeat_n(' ', count));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[path = "../../tests/support/session_logs_plain_text_unit.rs"]
mod tests;
