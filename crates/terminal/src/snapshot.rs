//! What the terminal shows at one moment: text, colors, cursor and links, without the engine.

use std::ops::Range;
use std::sync::Arc;

use dustterm_domain::identity::SessionId;
use dustterm_domain::sessions::TerminalSize;

pub type OutputRevision = u64;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum TerminalColor {
    DefaultForeground,
    DefaultBackground,
    Cursor,
    Ansi(u8),
    DimAnsi(u8),
    BrightForeground,
    DimForeground,
    Indexed(u8),
    Rgb { red: u8, green: u8, blue: u8 },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct TerminalRgb {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalPalette {
    pub foreground: TerminalRgb,
    pub background: TerminalRgb,
    pub cursor: TerminalRgb,
    pub ansi: [TerminalRgb; 16],
    pub dim_ansi: [TerminalRgb; 8],
    pub bright_foreground: TerminalRgb,
    pub dim_foreground: TerminalRgb,
    indexed_overrides: [Option<TerminalRgb>; 256],
}

impl Default for TerminalPalette {
    fn default() -> Self {
        Self::with_defaults(
            TerminalRgb::new(0xd0, 0xd0, 0xd0),
            TerminalRgb::new(0x1c, 0x1c, 0x1c),
            TerminalRgb::new(0xd0, 0xd0, 0xd0),
        )
    }
}

impl TerminalRgb {
    pub const fn new(red: u8, green: u8, blue: u8) -> Self {
        Self { red, green, blue }
    }
}

impl TerminalPalette {
    pub fn with_defaults(
        foreground: TerminalRgb,
        background: TerminalRgb,
        cursor: TerminalRgb,
    ) -> Self {
        let ansi = [
            TerminalRgb::new(0x00, 0x00, 0x00),
            TerminalRgb::new(0xcd, 0x00, 0x00),
            TerminalRgb::new(0x00, 0xcd, 0x00),
            TerminalRgb::new(0xcd, 0xcd, 0x00),
            TerminalRgb::new(0x00, 0x00, 0xee),
            TerminalRgb::new(0xcd, 0x00, 0xcd),
            TerminalRgb::new(0x00, 0xcd, 0xcd),
            TerminalRgb::new(0xe5, 0xe5, 0xe5),
            TerminalRgb::new(0x7f, 0x7f, 0x7f),
            TerminalRgb::new(0xff, 0x00, 0x00),
            TerminalRgb::new(0x00, 0xff, 0x00),
            TerminalRgb::new(0xff, 0xff, 0x00),
            TerminalRgb::new(0x5c, 0x5c, 0xff),
            TerminalRgb::new(0xff, 0x00, 0xff),
            TerminalRgb::new(0x00, 0xff, 0xff),
            TerminalRgb::new(0xff, 0xff, 0xff),
        ];
        Self::from_ansi(foreground, background, cursor, ansi)
    }

    pub fn from_ansi(
        foreground: TerminalRgb,
        background: TerminalRgb,
        cursor: TerminalRgb,
        ansi: [TerminalRgb; 16],
    ) -> Self {
        let dim_ansi = std::array::from_fn(|index| dim_rgb(ansi[index]));
        let bright_foreground = ansi[15];
        let dim_foreground = blend_rgb(foreground, background, 2, 3);
        Self {
            foreground,
            background,
            cursor,
            ansi,
            dim_ansi,
            bright_foreground,
            dim_foreground,
            indexed_overrides: [None; 256],
        }
    }

    pub fn resolve(&self, color: TerminalColor) -> TerminalRgb {
        match color {
            TerminalColor::DefaultForeground => self.foreground,
            TerminalColor::DefaultBackground => self.background,
            TerminalColor::Cursor => self.cursor,
            TerminalColor::Ansi(index) => self.ansi[usize::from(index.min(15))],
            TerminalColor::DimAnsi(index) => self.dim_ansi[usize::from(index.min(7))],
            TerminalColor::BrightForeground => self.bright_foreground,
            TerminalColor::DimForeground => self.dim_foreground,
            TerminalColor::Indexed(index) => self.indexed(index),
            TerminalColor::Rgb { red, green, blue } => TerminalRgb::new(red, green, blue),
        }
    }

    pub(crate) fn apply_named_override(&mut self, index: usize, color: TerminalRgb) -> bool {
        match index {
            0..=15 => self.ansi[index] = color,
            16..=255 => self.indexed_overrides[index] = Some(color),
            256 => self.foreground = color,
            257 => self.background = color,
            258 => self.cursor = color,
            259..=266 => self.dim_ansi[index - 259] = color,
            267 => self.bright_foreground = color,
            268 => self.dim_foreground = color,
            _ => return false,
        }
        true
    }

    pub fn named_index(&self, index: usize) -> Option<TerminalRgb> {
        match index {
            0..=15 => Some(self.ansi[index]),
            16..=255 => Some(self.indexed(index as u8)),
            256 => Some(self.foreground),
            257 => Some(self.background),
            258 => Some(self.cursor),
            259..=266 => Some(self.dim_ansi[index - 259]),
            267 => Some(self.bright_foreground),
            268 => Some(self.dim_foreground),
            _ => None,
        }
    }

    fn indexed(&self, index: u8) -> TerminalRgb {
        let value = usize::from(index);
        if let Some(color) = self.indexed_overrides[value] {
            return color;
        }
        match value {
            0..=15 => self.ansi[value],
            16..=231 => {
                let value = value - 16;
                let channel = |component: usize| {
                    if component == 0 {
                        0
                    } else {
                        (component * 40 + 55) as u8
                    }
                };
                TerminalRgb::new(
                    channel(value / 36),
                    channel((value / 6) % 6),
                    channel(value % 6),
                )
            }
            _ => {
                let gray = 8 + ((value - 232) * 10) as u8;
                TerminalRgb::new(gray, gray, gray)
            }
        }
    }
}

fn dim_rgb(color: TerminalRgb) -> TerminalRgb {
    TerminalRgb::new(
        ((u16::from(color.red) * 2) / 3) as u8,
        ((u16::from(color.green) * 2) / 3) as u8,
        ((u16::from(color.blue) * 2) / 3) as u8,
    )
}

fn blend_rgb(
    foreground: TerminalRgb,
    background: TerminalRgb,
    numerator: u16,
    denominator: u16,
) -> TerminalRgb {
    let blend = |front: u8, back: u8| {
        ((u16::from(front) * numerator + u16::from(back) * (denominator - numerator)) / denominator)
            as u8
    };
    TerminalRgb::new(
        blend(foreground.red, background.red),
        blend(foreground.green, background.green),
        blend(foreground.blue, background.blue),
    )
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct TerminalAttributes {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: UnderlineStyle,
    pub inverse: bool,
    pub hidden: bool,
    pub strikethrough: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum UnderlineStyle {
    #[default]
    None,
    Single,
    Double,
    Curly,
    Dotted,
    Dashed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TerminalStyle {
    pub foreground: TerminalColor,
    pub background: TerminalColor,
    pub underline_color: Option<TerminalColor>,
    pub attributes: TerminalAttributes,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub struct TerminalHyperlink {
    pub id: Arc<str>,
    pub uri: Arc<str>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalRun {
    pub start_column: u16,
    pub end_column: u16,
    pub text: Arc<str>,
    pub cell_spans: Arc<[TerminalTextCellSpan]>,
    pub style: TerminalStyle,
    pub hyperlink: Option<TerminalHyperlink>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalTextCellSpan {
    pub byte_range: Range<usize>,
    pub column_range: Range<u16>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalRow {
    pub viewport_row: u16,
    pub absolute_line: i64,
    pub wrapped: bool,
    pub runs: Arc<[TerminalRun]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalRowWitness {
    pub wrapped: bool,
    pub text: Arc<str>,
    pub cell_spans: Arc<[TerminalTextCellSpan]>,
}

impl TerminalRow {
    pub fn witness(&self) -> Arc<TerminalRowWitness> {
        Arc::new(TerminalRowWitness::from_runs(self.wrapped, &self.runs))
    }
}

impl TerminalRowWitness {
    pub fn from_runs(wrapped: bool, runs: &[TerminalRun]) -> Self {
        let text_len = runs.iter().map(|run| run.text.len()).sum();
        let span_len = runs.iter().map(|run| run.cell_spans.len()).sum();
        let mut text = String::with_capacity(text_len);
        let mut cell_spans = Vec::with_capacity(span_len);
        for run in runs {
            let byte_offset = text.len();
            text.push_str(&run.text);
            cell_spans.extend(run.cell_spans.iter().map(|span| TerminalTextCellSpan {
                byte_range: span.byte_range.start + byte_offset..span.byte_range.end + byte_offset,
                column_range: span.column_range.clone(),
            }));
        }
        Self {
            wrapped,
            text: Arc::from(text),
            cell_spans: cell_spans.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalCursorShape {
    Block,
    Underline,
    Beam,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalCursor {
    pub row: u16,
    pub column: u16,
    pub shape: TerminalCursorShape,
    pub style_from_terminal: bool,
    pub blink_from_terminal: bool,
    pub blinking: bool,
    pub visible: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalCursorCell {
    pub text: Arc<str>,
    pub columns: u8,
    pub start_column: u16,
    pub style: TerminalStyle,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TerminalModes {
    pub screen_epoch: u64,
    pub alternate_screen: bool,
    pub application_cursor: bool,
    pub alternate_scroll: bool,
    pub bracketed_paste: bool,
    pub mouse_tracking: MouseTrackingMode,
    pub sgr_mouse: bool,
    pub focus_reporting: bool,
    pub kitty_keyboard_flags: u8,
    pub conpty_mouse_recovery: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MouseTrackingMode {
    #[default]
    None,
    Click,
    ButtonMotion,
    AnyMotion,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct TerminalPoint {
    pub line: i64,
    pub column: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalSelectionKind {
    Character,
    Line,
    Block,
    Word,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum TerminalSelectionSide {
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalSelection {
    pub start: TerminalPoint,
    pub end: TerminalPoint,
    pub kind: TerminalSelectionKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SelectionViewport {
    pub size: TerminalSize,
    pub scrollback_offset: usize,
    pub scroll_origin: u64,
    pub grid_epoch: u64,
    pub endpoint_row_witness: Option<Arc<TerminalRowWitness>>,
    pub endpoint_side: Option<TerminalSelectionSide>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalSearchMatch {
    pub range: Range<TerminalPoint>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RenderSnapshotRequest {
    pub since_revision: Option<OutputRevision>,
}

impl Default for RenderSnapshotRequest {
    fn default() -> Self {
        Self {
            since_revision: None,
        }
    }
}

/// The lines of the history and the screen that contain a phrase, the oldest first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FilteredLines {
    pub query: Arc<str>,
    pub revision: OutputRevision,
    /// Found lines; a line wrapped to more rows counts once.
    pub total: usize,
    /// How many of them, the newest ones, are in `rows`.
    pub shown: usize,
    pub rows: Arc<[FilteredRow]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FilteredRow {
    /// Number of the row since the start of the session; it stays the same while text scrolls.
    pub line: i64,
    /// The next row continues this line.
    pub wrapped: bool,
    pub runs: Arc<[TerminalRun]>,
    /// Byte ranges of the phrase in the joined text of `runs`.
    pub matches: Vec<Range<usize>>,
}

impl FilteredLines {
    pub fn text(&self) -> String {
        let mut text = String::new();
        for row in self.rows.iter() {
            for run in row.runs.iter() {
                text.push_str(&run.text);
            }
            if !row.wrapped {
                text.push('\n');
            }
        }
        text
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalPromptMarker {
    pub absolute_line: i64,
    pub exit_code: Option<i32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RenderSnapshot {
    pub session_id: SessionId,
    pub revision: OutputRevision,
    pub size: TerminalSize,
    pub scrollback_offset: usize,
    pub history_size: usize,
    pub scroll_origin: u64,
    pub grid_epoch: u64,
    pub title: Option<Arc<str>>,
    pub current_working_directory: Option<Arc<str>>,
    pub cursor: TerminalCursor,
    pub cursor_cell: Option<TerminalCursorCell>,
    pub modes: TerminalModes,
    pub palette: TerminalPalette,
    pub rows: Arc<[TerminalRow]>,
    pub prompt_markers: Arc<[TerminalPromptMarker]>,
    pub dirty_rows: Arc<[u16]>,
    pub selection: Option<TerminalSelection>,
    pub search_matches: Arc<[TerminalSearchMatch]>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlainTextSnapshotRequest {
    pub include_scrollback: bool,
    pub max_lines: usize,
    pub max_bytes: Option<usize>,
}

impl Default for PlainTextSnapshotRequest {
    fn default() -> Self {
        Self {
            include_scrollback: false,
            max_lines: 2000,
            max_bytes: Some(1_048_576),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlainTextSnapshot {
    pub session_id: SessionId,
    pub text: String,
    pub first_line: i64,
    pub line_count: usize,
    pub total_scrollback_lines: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalSearchRequest {
    pub query: String,
    pub case_sensitive: bool,
    pub regex: bool,
    pub backwards: bool,
    pub max_matches: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalSearchResult {
    pub matches: Arc<[TerminalSearchMatch]>,
    pub selected_match: Option<usize>,
    pub truncated: bool,
    #[doc(hidden)]
    pub projection: Option<Arc<TerminalSearchProjection>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalSearchProjection {
    pub(crate) session_id: SessionId,
    pub(crate) revision: OutputRevision,
    pub(crate) size: TerminalSize,
    pub(crate) grid_epoch: u64,
    pub(crate) scroll_origin: u64,
    pub(crate) history_size: usize,
    pub(crate) logical_lines: Arc<[TerminalSearchLogicalLineWitness]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TerminalSearchLogicalLineWitness {
    pub(crate) rows: Arc<[TerminalSearchRowWitness]>,
    pub(crate) matches: Arc<[(usize, TerminalSearchMatch)]>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TerminalSearchRowWitness {
    pub(crate) absolute_line: i64,
    pub(crate) witness: Arc<TerminalRowWitness>,
}

impl TerminalSearchResult {
    pub fn projection_revision(&self) -> Option<OutputRevision> {
        self.projection
            .as_deref()
            .map(|projection| projection.revision)
    }

    pub(crate) fn advance_projection_revision_for_viewport_scroll(
        &mut self,
        expected_session_id: &SessionId,
        expected_revision: OutputRevision,
        new_revision: OutputRevision,
    ) {
        if let Some(projection) = self.projection.as_mut()
            && &projection.session_id == expected_session_id
            && projection.revision == expected_revision
            && new_revision > projection.revision
        {
            Arc::make_mut(projection).revision = new_revision;
        }
    }

    pub fn project_visible_matches(
        &self,
        snapshot: &RenderSnapshot,
    ) -> Option<Arc<[(usize, TerminalSearchMatch)]>> {
        let projection = self.projection.as_deref()?;
        if snapshot.session_id != projection.session_id
            || snapshot.size != projection.size
            || snapshot.grid_epoch != projection.grid_epoch
        {
            return None;
        }

        if snapshot.revision == projection.revision {
            if snapshot.scroll_origin != projection.scroll_origin
                || snapshot.history_size != projection.history_size
            {
                return None;
            }
            let visible = self
                .matches
                .iter()
                .enumerate()
                .filter(|(_, matched)| search_range_intersects_snapshot(matched, snapshot))
                .map(|(index, matched)| (index, matched.clone()))
                .collect::<Vec<_>>();
            return Some(visible.into());
        }
        if snapshot.revision <= projection.revision {
            return None;
        }

        let mut projected = Vec::new();
        for logical_line in projection.logical_lines.iter() {
            if !search_logical_line_is_closed(logical_line)
                || !search_logical_line_matches_snapshot(logical_line, projection, snapshot)
            {
                continue;
            }
            for (match_index, matched) in logical_line.matches.iter() {
                if self.matches.get(*match_index) != Some(matched) {
                    continue;
                }
                let Some((first, last)) = logical_line.rows.first().zip(logical_line.rows.last())
                else {
                    continue;
                };
                if matched.range.start.line < first.absolute_line
                    || matched.range.end.line > last.absolute_line
                    || matched.range.start.column >= projection.size.columns()
                    || matched.range.end.column > projection.size.columns()
                {
                    continue;
                }
                let Some(range) = map_search_range(matched, projection.scroll_origin, snapshot)
                else {
                    continue;
                };
                projected.push((*match_index, TerminalSearchMatch { range }));
            }
        }
        projected.sort_by_key(|(match_index, _)| *match_index);
        Some(projected.into())
    }
}

fn search_logical_line_is_closed(line: &TerminalSearchLogicalLineWitness) -> bool {
    let Some((last, preceding)) = line.rows.split_last() else {
        return false;
    };
    !last.witness.wrapped && preceding.iter().all(|row| row.witness.wrapped)
}

fn search_range_intersects_snapshot(
    matched: &TerminalSearchMatch,
    snapshot: &RenderSnapshot,
) -> bool {
    snapshot
        .rows
        .first()
        .zip(snapshot.rows.last())
        .is_some_and(|(first, last)| {
            matched.range.end.line >= first.absolute_line
                && matched.range.start.line <= last.absolute_line
        })
}

fn search_logical_line_matches_snapshot(
    line: &TerminalSearchLogicalLineWitness,
    projection: &TerminalSearchProjection,
    snapshot: &RenderSnapshot,
) -> bool {
    let mut previous_line = None;
    for source in line.rows.iter() {
        let source_history_start = -(projection.history_size as i128);
        if i128::from(source.absolute_line) < source_history_start
            || i128::from(source.absolute_line) >= i128::from(projection.size.rows())
        {
            return false;
        }
        let Some(mapped_line) = map_search_line(
            source.absolute_line,
            projection.scroll_origin,
            snapshot.scroll_origin,
        ) else {
            return false;
        };
        let history_start = -(snapshot.history_size as i128);
        if i128::from(mapped_line) < history_start
            || i128::from(mapped_line) >= i128::from(snapshot.size.rows())
            || previous_line.is_some_and(|previous: i64| mapped_line != previous.saturating_add(1))
        {
            return false;
        }
        let Some(current) = snapshot_row_for_absolute_line(snapshot, mapped_line) else {
            return false;
        };
        if current.witness().as_ref() != source.witness.as_ref() {
            return false;
        }
        previous_line = Some(mapped_line);
    }
    true
}

fn snapshot_row_for_absolute_line(
    snapshot: &RenderSnapshot,
    absolute_line: i64,
) -> Option<&TerminalRow> {
    let viewport_row = i128::from(absolute_line) + snapshot.scrollback_offset as i128;
    let viewport_row = usize::try_from(viewport_row).ok()?;
    snapshot
        .rows
        .get(viewport_row)
        .filter(|row| row.absolute_line == absolute_line)
}

fn map_search_range(
    matched: &TerminalSearchMatch,
    source_scroll_origin: u64,
    snapshot: &RenderSnapshot,
) -> Option<std::ops::Range<TerminalPoint>> {
    let map_point = |point: TerminalPoint| {
        let line = i128::from(point.line) + i128::from(source_scroll_origin)
            - i128::from(snapshot.scroll_origin);
        i64::try_from(line).ok().map(|line| TerminalPoint {
            line,
            column: point.column,
        })
    };
    let start = map_point(matched.range.start)?;
    let end = map_point(matched.range.end)?;
    let history_start = -(snapshot.history_size as i128);
    let (first_visible, last_visible) = snapshot.rows.first().zip(snapshot.rows.last())?;
    if i128::from(start.line) < history_start
        || i128::from(start.line) >= i128::from(snapshot.size.rows())
        || i128::from(end.line) < history_start
        || i128::from(end.line) >= i128::from(snapshot.size.rows())
        || end.line < first_visible.absolute_line
        || start.line > last_visible.absolute_line
    {
        return None;
    }
    Some(start..end)
}

fn map_search_line(line: i64, source_scroll_origin: u64, target_scroll_origin: u64) -> Option<i64> {
    let mapped =
        i128::from(line) + i128::from(source_scroll_origin) - i128::from(target_scroll_origin);
    i64::try_from(mapped).ok()
}
