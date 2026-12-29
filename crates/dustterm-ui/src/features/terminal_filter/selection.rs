//! Text selected with the mouse in the filtered lines.

use std::ops::Range;

use dustterm_terminal::snapshot::FilteredRow;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct TextPoint {
    pub(super) line: i64,
    pub(super) byte: usize,
}

impl TextPoint {
    pub(super) fn end_of(row: &FilteredRow) -> Self {
        Self {
            line: row.line,
            byte: row_text(row).len(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Unit {
    Character,
    Word,
    Line,
}

impl Unit {
    pub(super) fn for_clicks(clicks: usize) -> Self {
        match clicks {
            0 | 1 => Self::Character,
            2 => Self::Word,
            _ => Self::Line,
        }
    }
}

/// Points keep the numbers of the lines, so new lines do not move the selection.
#[derive(Clone, Debug)]
pub(super) struct Selection {
    unit: Unit,
    origin: (TextPoint, TextPoint),
    start: TextPoint,
    end: TextPoint,
}

impl Selection {
    pub(super) fn new(place: TextPoint, unit: Unit, rows: &[FilteredRow]) -> Self {
        let origin = around(place, unit, rows);
        Self {
            unit,
            origin,
            start: origin.0,
            end: origin.1,
        }
    }

    pub(super) fn all(rows: &[FilteredRow]) -> Option<Self> {
        let start = TextPoint {
            line: rows.first()?.line,
            byte: 0,
        };
        let end = TextPoint::end_of(rows.last()?);
        Some(Self {
            unit: Unit::Character,
            origin: (start, start),
            start,
            end,
        })
    }

    pub(super) fn extend(&mut self, place: TextPoint, rows: &[FilteredRow]) {
        let (start, end) = around(place, self.unit, rows);
        self.start = self.origin.0.min(start);
        self.end = self.origin.1.max(end);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.start == self.end
    }

    /// The selected bytes of a row; empty when it is outside.
    pub(super) fn range_in(&self, row: &FilteredRow) -> Range<usize> {
        if row.line < self.start.line || row.line > self.end.line {
            return 0..0;
        }
        let text = row_text(row);
        let from = if row.line == self.start.line {
            floor_boundary(&text, self.start.byte)
        } else {
            0
        };
        let to = if row.line == self.end.line {
            floor_boundary(&text, self.end.byte)
        } else {
            text.len()
        };
        from..to.max(from)
    }

    pub(super) fn text(&self, rows: &[FilteredRow]) -> String {
        let mut selected = String::new();
        let mut inside = rows
            .iter()
            .filter(|row| row.line >= self.start.line && row.line <= self.end.line)
            .peekable();
        while let Some(row) = inside.next() {
            selected.push_str(&row_text(row)[self.range_in(row)]);
            if inside.peek().is_some() && !row.wrapped {
                selected.push('\n');
            }
        }
        selected
    }
}

/// The text of a row as it is drawn. A tab fills its cells with spaces already.
pub(super) fn row_text(row: &FilteredRow) -> String {
    row.runs
        .iter()
        .map(|run| run.text.replace('\t', " "))
        .collect()
}

fn around(place: TextPoint, unit: Unit, rows: &[FilteredRow]) -> (TextPoint, TextPoint) {
    if unit == Unit::Character {
        return (place, place);
    }
    let Some(index) = rows.iter().position(|row| row.line == place.line) else {
        return (place, place);
    };
    if unit == Unit::Line {
        // A long line is wrapped to several rows.
        let first = rows[..index]
            .iter()
            .rposition(|row| !row.wrapped)
            .map_or(0, |before| before + 1);
        let last = rows[index..]
            .iter()
            .position(|row| !row.wrapped)
            .map_or(rows.len() - 1, |after| index + after);
        let start = TextPoint {
            line: rows[first].line,
            byte: 0,
        };
        return (start, TextPoint::end_of(&rows[last]));
    }
    let text = row_text(&rows[index]);
    let byte = floor_boundary(&text, place.byte);
    let is_word = |character: char| !character.is_whitespace() && !"\"'`(){}[]<>,;|=".contains(character);
    let start = text[..byte]
        .char_indices()
        .rev()
        .take_while(|(_, character)| is_word(*character))
        .last()
        .map_or(byte, |(at, _)| at);
    let end = text[byte..]
        .char_indices()
        .find(|(_, character)| !is_word(*character))
        .map_or(text.len(), |(at, _)| byte + at);
    let at = |byte| TextPoint {
        line: place.line,
        byte,
    };
    (at(start), at(end))
}

fn floor_boundary(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

#[cfg(test)]
#[path = "../../../tests/unit/terminal_filter_selection.rs"]
mod tests;
