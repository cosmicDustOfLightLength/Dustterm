//! Finds paths, links and similar text on the screen.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::OnceLock;

use regex::Regex;

use crate::snapshot::{RenderSnapshot, TerminalPoint};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum QuickSelectKind {
    Url,
    Path,
    Ipv4,
    GitCommitHash,
    Uuid,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuickSelectMatch {
    pub hint: String,
    pub text: String,
    pub kind: QuickSelectKind,
    pub range: Range<TerminalPoint>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuickSelectFilter {
    Exact(QuickSelectMatch),
    Candidates(Vec<QuickSelectMatch>),
}

struct LogicalLine {
    text: String,
    cells: Vec<(TerminalPoint, TerminalPoint)>,
}

struct Candidate {
    line: usize,
    bytes: Range<usize>,
    text: String,
    kind: QuickSelectKind,
    range: Range<TerminalPoint>,
}

pub fn find_quick_select(snapshot: &RenderSnapshot) -> Result<Vec<QuickSelectMatch>, regex::Error> {
    let patterns = patterns()?;
    let lines = logical_lines(snapshot);
    let mut accepted: Vec<Candidate> = Vec::new();
    let mut occupied: Vec<Vec<Range<usize>>> = (0..lines.len()).map(|_| Vec::new()).collect();
    let mut seen = HashSet::new();
    for (kind, regex) in patterns {
        for (line_index, line) in lines.iter().enumerate() {
            for found in regex.find_iter(&line.text) {
                let start = found.start();
                let mut end = found.end();
                if *kind == QuickSelectKind::Url || *kind == QuickSelectKind::Path {
                    while end > start
                        && line
                            .text
                            .as_bytes()
                            .get(end - 1)
                            .is_some_and(|byte| b".,;:!?)]}".contains(byte))
                    {
                        end -= 1;
                    }
                }
                let Some(value) = line.text.get(start..end) else {
                    continue;
                };
                if value.is_empty() || !valid_match(*kind, &line.text, start, end, value) {
                    continue;
                }
                if occupied[line_index]
                    .iter()
                    .any(|range| start < range.end && range.start < end)
                {
                    continue;
                }
                occupied[line_index].push(start..end);
                if !seen.insert(value.to_owned()) {
                    continue;
                }
                let Some((first, _)) = line.cells.get(start).copied() else {
                    continue;
                };
                let Some((_, last)) = end
                    .checked_sub(1)
                    .and_then(|index| line.cells.get(index))
                    .copied()
                else {
                    continue;
                };
                accepted.push(Candidate {
                    line: line_index,
                    bytes: start..end,
                    text: value.to_owned(),
                    kind: *kind,
                    range: first..last,
                });
                if accepted.len() == 128 {
                    break;
                }
            }
            if accepted.len() == 128 {
                break;
            }
        }
        if accepted.len() == 128 {
            break;
        }
    }
    accepted.sort_by_key(|item| (item.line, item.bytes.start));
    let two_letters = accepted.len() > 26;
    Ok(accepted
        .into_iter()
        .enumerate()
        .map(|(index, item)| {
            let hint = if two_letters {
                format!(
                    "{}{}",
                    char::from(b'a' + (index / 26) as u8),
                    char::from(b'a' + (index % 26) as u8)
                )
            } else {
                char::from(b'a' + index as u8).to_string()
            };
            QuickSelectMatch {
                hint,
                text: item.text,
                kind: item.kind,
                range: item.range,
            }
        })
        .collect())
}

pub fn filter_quick_select(matches: &[QuickSelectMatch], typed_prefix: &str) -> QuickSelectFilter {
    if let Some(found) = matches.iter().find(|item| item.hint == typed_prefix) {
        return QuickSelectFilter::Exact(found.clone());
    }
    QuickSelectFilter::Candidates(
        matches
            .iter()
            .filter(|item| item.hint.starts_with(typed_prefix))
            .cloned()
            .collect(),
    )
}

fn patterns() -> Result<&'static [(QuickSelectKind, Regex)], regex::Error> {
    static PATTERNS: OnceLock<Result<Vec<(QuickSelectKind, Regex)>, regex::Error>> =
        OnceLock::new();
    PATTERNS.get_or_init(|| [
        (QuickSelectKind::Url, r#"(?i)https?://[^\s<>"']+"#),
        (QuickSelectKind::Uuid, r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"),
        (QuickSelectKind::Ipv4, r"[0-9]{1,3}(?:\.[0-9]{1,3}){3}"),
        (QuickSelectKind::Path, r#"(?i)(?:[a-z]:[\\/]|\\\\|/|\.{1,2}[\\/]|(?:[a-z0-9_~.-]+[\\/])+)[^\s<>"'|]+|[a-z0-9_-]+\.(?:rs|toml|json|yaml|yml|md|txt|py|js|ts|tsx|jsx|java|go|c|cpp|h|sh|ps1)\b"#),
        (QuickSelectKind::GitCommitHash, r"(?i)[0-9a-f]{7,40}"),
    ].into_iter().map(|(kind, pattern)| Regex::new(pattern).map(|regex| (kind, regex))).collect()).as_deref().map_err(Clone::clone)
}

fn logical_lines(snapshot: &RenderSnapshot) -> Vec<LogicalLine> {
    let mut lines = Vec::new();
    let mut current = LogicalLine {
        text: String::new(),
        cells: Vec::new(),
    };
    for row in snapshot.rows.iter() {
        let mut column = 0u16;
        for run in row.runs.iter() {
            for span in run.cell_spans.iter() {
                let Some(text) = run.text.get(span.byte_range.clone()) else {
                    continue;
                };
                if span.column_range.start >= snapshot.size.columns()
                    || span.column_range.end <= span.column_range.start
                {
                    continue;
                }
                while column < span.column_range.start {
                    let point = TerminalPoint {
                        line: row.absolute_line,
                        column,
                    };
                    let end = TerminalPoint {
                        line: row.absolute_line,
                        column: column.saturating_add(1),
                    };
                    current.text.push(' ');
                    current.cells.push((point, end));
                    column = column.saturating_add(1);
                }
                let start = TerminalPoint {
                    line: row.absolute_line,
                    column: span.column_range.start,
                };
                let end = TerminalPoint {
                    line: row.absolute_line,
                    column: span.column_range.end.min(snapshot.size.columns()),
                };
                current.text.push_str(text);
                current
                    .cells
                    .extend(std::iter::repeat_n((start, end), text.len()));
                column = column.max(span.column_range.end);
            }
        }
        if !row.wrapped {
            lines.push(current);
            current = LogicalLine {
                text: String::new(),
                cells: Vec::new(),
            };
        }
    }
    if !current.text.is_empty() {
        lines.push(current);
    }
    lines
}

fn valid_match(kind: QuickSelectKind, line: &str, start: usize, end: usize, value: &str) -> bool {
    let before = line.get(..start).and_then(|text| text.chars().next_back());
    let after = line.get(end..).and_then(|text| text.chars().next());
    let identifier = |character: char| character.is_ascii_alphanumeric() || character == '_';
    let adjacent_ip_digit = |prefix: bool| {
        if prefix {
            line.get(..start)
                .and_then(|text| text.strip_suffix('.'))
                .and_then(|text| text.chars().next_back())
                .is_some_and(|character| character.is_ascii_digit())
        } else {
            line.get(end..)
                .and_then(|text| text.strip_prefix('.'))
                .and_then(|text| text.chars().next())
                .is_some_and(|character| character.is_ascii_digit())
        }
    };
    match kind {
        QuickSelectKind::Ipv4 => {
            value.parse::<std::net::Ipv4Addr>().is_ok()
                && !before.is_some_and(identifier)
                && !after.is_some_and(identifier)
                && !adjacent_ip_digit(true)
                && !adjacent_ip_digit(false)
        }
        QuickSelectKind::GitCommitHash => {
            value.bytes().any(|byte| byte.is_ascii_alphabetic())
                && !before.is_some_and(identifier)
                && !after.is_some_and(identifier)
        }
        QuickSelectKind::Uuid => !before.is_some_and(identifier) && !after.is_some_and(identifier),
        QuickSelectKind::Url | QuickSelectKind::Path => true,
    }
}
