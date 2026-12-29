//! Wraps the Alacritty terminal engine and gives stable snapshots.

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::{Flags, LineLength};
use alacritty_terminal::term::{
    ClipboardType, Config, ResizeStrategy as TermResizeStrategy, Term, TermDamage, TermMode,
};
use alacritty_terminal::vte::ansi::{Color, CursorShape, NamedColor, Processor, Rgb};
use dustterm_domain::identity::SessionId;
use dustterm_domain::sessions::TerminalSize;
use regex::RegexBuilder;

use crate::cursor_style::CursorStyleTracker;
use crate::osc_filter::OscInputFilter;
use crate::output_capture::{
    OutputCapture, TerminalOutputEvent, TerminalTranscriptSnapshot, TranscriptCaptureId,
    TranscriptIncompleteReason, TranscriptUnavailableReason,
};
use crate::prompt_index::PromptHistory;
use crate::shell_integration::{Osc133Scanner, ShellIntegrationMarker};
use crate::snapshot::{
    FilteredLines, FilteredRow,
    OutputRevision, PlainTextSnapshot, PlainTextSnapshotRequest, RenderSnapshot,
    RenderSnapshotRequest, SelectionViewport, TerminalAttributes, TerminalColor, TerminalCursor,
    TerminalCursorCell, TerminalCursorShape, TerminalHyperlink, TerminalModes, TerminalPalette,
    TerminalPoint, TerminalPromptMarker, TerminalRgb, TerminalRow, TerminalRowWitness, TerminalRun,
    TerminalSearchLogicalLineWitness, TerminalSearchMatch, TerminalSearchProjection,
    TerminalSearchRequest, TerminalSearchResult, TerminalSearchRowWitness, TerminalSelection,
    TerminalSelectionKind, TerminalSelectionSide, TerminalStyle, TerminalTextCellSpan,
    UnderlineStyle,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TerminalResizePolicy {
    #[default]
    Generic,
    ConPty,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalLimits {
    pub max_columns: u16,
    pub max_rows: u16,
    pub max_cells: usize,
    pub max_scrollback_lines: usize,
}

impl Default for TerminalLimits {
    fn default() -> Self {
        Self {
            max_columns: 1000,
            max_rows: 500,
            max_cells: 2_000_000,
            max_scrollback_lines: 10_000,
        }
    }
}

#[derive(Debug)]
pub enum TerminalEngineError {
    Capacity {
        max_columns: u16,
        max_rows: u16,
        max_cells: usize,
    },
    InvalidSearch(regex::Error),
    SearchCancelled,
}

impl std::fmt::Display for TerminalEngineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Capacity {
                max_columns,
                max_rows,
                max_cells,
            } => write!(
                formatter,
                "The terminal size exceeds the allowed capacity (at most {max_columns} columns, {max_rows} rows, {max_cells} cells)"
            ),
            Self::InvalidSearch(_) => formatter.write_str("The terminal search expression is invalid"),
            Self::SearchCancelled => formatter.write_str("The terminal search was cancelled"),
        }
    }
}

impl std::error::Error for TerminalEngineError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidSearch(error) => Some(error),
            Self::Capacity { .. } | Self::SearchCancelled => None,
        }
    }
}

#[derive(Clone, Default)]
struct EventProxy(Arc<Mutex<Vec<Event>>>);

impl EventListener for EventProxy {
    fn send_event(&self, event: Event) {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(event);
    }
}

const SEARCH_PROJECTION_MAX_LOGICAL_LINES: usize = 512;
const SEARCH_PROJECTION_MAX_ROWS: usize = 1024;
const SEARCH_PROJECTION_MAX_TEXT_BYTES: usize = 512 * 1024;
const SEARCH_PROJECTION_MAX_CELL_SPANS: usize = 128 * 1024;
const SEARCH_PROJECTION_MAX_MATCHES: usize = 1024;
const SEARCH_PROJECTION_MAX_LINE_ROWS: usize = 64;
const SEARCH_PROJECTION_MAX_LINE_TEXT_BYTES: usize = 32 * 1024;
const SEARCH_PROJECTION_MAX_LINE_CELL_SPANS: usize = 8192;

#[derive(Default)]
struct SearchLogicalLine {
    text: String,
    byte_cells: Vec<(TerminalPoint, u16)>,
}

impl SearchLogicalLine {
    fn push_char(&mut self, character: char, point: TerminalPoint, width: u16) {
        let previous_len = self.text.len();
        self.text.push(character);
        self.byte_cells.resize(
            self.byte_cells.len() + self.text.len() - previous_len,
            (point, width),
        );
    }

    fn project_range(&self, range: Range<usize>, columns: u16) -> Option<Range<TerminalPoint>> {
        let start = self.byte_cells.get(range.start)?.0;
        let (last, width) = *self.byte_cells.get(range.end.checked_sub(1)?)?;
        Some(
            start..TerminalPoint {
                line: last.line,
                column: last.column.saturating_add(width).min(columns),
            },
        )
    }
}

#[derive(Default)]
struct SearchProjectionBudget {
    rows: usize,
    text_bytes: usize,
    cell_spans: usize,
    matches: usize,
}

impl SearchProjectionBudget {
    fn has_capacity(&self) -> bool {
        self.rows < SEARCH_PROJECTION_MAX_ROWS
            && self.text_bytes < SEARCH_PROJECTION_MAX_TEXT_BYTES
            && self.cell_spans < SEARCH_PROJECTION_MAX_CELL_SPANS
            && self.matches < SEARCH_PROJECTION_MAX_MATCHES
    }
}

fn append_search_projection_line(
    rows: Vec<TerminalSearchRowWitness>,
    first_match_index: usize,
    matches: &[TerminalSearchMatch],
    budget: &mut SearchProjectionBudget,
) -> Option<TerminalSearchLogicalLineWitness> {
    let hit_count = matches.len().saturating_sub(first_match_index);
    let (last, preceding) = rows.split_last()?;
    let text_bytes = rows.iter().fold(0usize, |total, row| {
        total.saturating_add(row.witness.text.len())
    });
    let cell_spans = rows.iter().fold(0usize, |total, row| {
        total.saturating_add(row.witness.cell_spans.len())
    });
    if hit_count == 0
        || last.witness.wrapped
        || preceding.iter().any(|row| !row.witness.wrapped)
        || rows.len() > SEARCH_PROJECTION_MAX_LINE_ROWS
        || text_bytes > SEARCH_PROJECTION_MAX_LINE_TEXT_BYTES
        || cell_spans > SEARCH_PROJECTION_MAX_LINE_CELL_SPANS
        || budget.rows.saturating_add(rows.len()) > SEARCH_PROJECTION_MAX_ROWS
        || budget.text_bytes.saturating_add(text_bytes) > SEARCH_PROJECTION_MAX_TEXT_BYTES
        || budget.cell_spans.saturating_add(cell_spans) > SEARCH_PROJECTION_MAX_CELL_SPANS
        || budget.matches >= SEARCH_PROJECTION_MAX_MATCHES
    {
        return None;
    }

    let retained_matches = hit_count.min(SEARCH_PROJECTION_MAX_MATCHES - budget.matches);
    let line_matches = matches[first_match_index..first_match_index + retained_matches]
        .iter()
        .cloned()
        .enumerate()
        .map(|(offset, matched)| (first_match_index + offset, matched))
        .collect::<Vec<_>>();
    budget.rows += rows.len();
    budget.text_bytes += text_bytes;
    budget.cell_spans += cell_spans;
    budget.matches += retained_matches;
    Some(TerminalSearchLogicalLineWitness {
        rows: rows.into(),
        matches: line_matches.into(),
    })
}

fn collect_logical_line_matches(
    logical_line: &SearchLogicalLine,
    regex: &regex::Regex,
    max_matches: usize,
    columns: u16,
    matches: &mut Vec<TerminalSearchMatch>,
    truncated: &mut bool,
) {
    for found in regex.find_iter(&logical_line.text) {
        if found.start() == found.end() {
            continue;
        }
        if matches.len() == max_matches {
            *truncated = true;
            break;
        }
        if let Some(range) = logical_line.project_range(found.start()..found.end(), columns) {
            matches.push(TerminalSearchMatch { range });
        }
    }
}

#[derive(Clone, Copy)]
struct GridDimensions {
    columns: usize,
    rows: usize,
}

impl Dimensions for GridDimensions {
    fn total_lines(&self) -> usize {
        self.rows
    }

    fn screen_lines(&self) -> usize {
        self.rows
    }

    fn columns(&self) -> usize {
        self.columns
    }
}

pub struct TerminalEngine {
    session_id: SessionId,
    term: Term<EventProxy>,
    parser: Processor,
    event_proxy: EventProxy,
    limits: TerminalLimits,
    size: TerminalSize,
    scrollback_limit: usize,
    resize_policy: TerminalResizePolicy,
    revision: u64,
    last_grid_revision: OutputRevision,
    grid_epoch: u64,
    observed_term_grid_epoch: u64,
    damage_history: VecDeque<(u64, Vec<u16>)>,
    render_row_cache: Vec<Option<CachedRenderRow>>,
    alternate_screen: bool,
    palette: TerminalPalette,
    title: Option<Arc<str>>,
    current_working_directory: Option<Arc<str>>,
    selection: Option<TerminalSelection>,
    selection_gesture_id: Option<u64>,
    selection_gesture_ended: bool,
    selection_gesture_anchor: Option<SelectionGestureAnchor>,
    osc_filter: OscInputFilter,
    shell_integration_scanner: Osc133Scanner,
    prompt_history: PromptHistory,
    output_capture: OutputCapture,
    last_completed_capture: Option<TranscriptCaptureId>,
    cursor_style_tracker: CursorStyleTracker,
}

#[derive(Clone, Copy)]
struct SelectionGestureAnchor {
    line: i64,
    column: u16,
    scroll_origin: u64,
    grid_epoch: u64,
}

#[derive(Default)]
pub struct TerminalOutput {
    pub pty_writes: Vec<Vec<u8>>,
    pub title_changed: Option<Option<Arc<str>>>,
    pub bell_count: usize,
    pub close_requested: bool,
    pub host_events: Vec<TerminalHostEvent>,
    pub shell_integration: Vec<ShellIntegrationMarker>,
    pub events: Vec<TerminalOutputEvent>,
}

pub enum TerminalHostEvent {
    DesktopNotification {
        title: Option<String>,
        body: String,
    },
    ClipboardStore {
        kind: ClipboardType,
        text: String,
    },
    ClipboardLoad {
        kind: ClipboardType,
        format: Arc<dyn Fn(&str) -> String + Send + Sync>,
    },
    ColorRequest {
        index: usize,
        format: Arc<dyn Fn(Rgb) -> String + Send + Sync>,
    },
    TextAreaSizeRequest {
        format: Arc<dyn Fn(WindowSize) -> String + Send + Sync>,
    },
}

struct RowBuilder {
    absolute_line: i64,
    wrapped: bool,
    runs: Vec<RunBuilder>,
}

#[derive(Clone)]
struct CachedRenderRow {
    absolute_line: i64,
    wrapped: bool,
    runs: Arc<[TerminalRun]>,
}

struct RunBuilder {
    start_column: u16,
    end_column: u16,
    text: String,
    cell_spans: Vec<crate::snapshot::TerminalTextCellSpan>,
    style: TerminalStyle,
    hyperlink: Option<TerminalHyperlink>,
}

impl TerminalEngine {
    pub fn validate_size(
        size: TerminalSize,
        limits: TerminalLimits,
    ) -> Result<(), TerminalEngineError> {
        checked_scrollback(size, limits).map(|_| ())
    }

    pub fn new(
        session_id: SessionId,
        size: TerminalSize,
        limits: TerminalLimits,
    ) -> Result<Self, TerminalEngineError> {
        Self::new_with_resize_policy(session_id, size, limits, TerminalResizePolicy::Generic)
    }

    pub fn new_with_resize_policy(
        session_id: SessionId,
        size: TerminalSize,
        limits: TerminalLimits,
        resize_policy: TerminalResizePolicy,
    ) -> Result<Self, TerminalEngineError> {
        let scrollback = checked_scrollback(size, limits)?;
        let event_proxy = EventProxy::default();
        let dimensions = GridDimensions {
            columns: usize::from(size.columns()),
            rows: usize::from(size.rows()),
        };
        let config = Config {
            scrolling_history: scrollback,
            ..Config::default()
        };
        let mut term = Term::new(config, &dimensions, event_proxy.clone());
        term.reset_damage();
        let observed_term_grid_epoch = term.grid_epoch();
        Ok(Self {
            session_id,
            term,
            parser: Processor::new(),
            event_proxy,
            limits,
            size,
            scrollback_limit: scrollback,
            resize_policy,
            revision: 0,
            last_grid_revision: 0,
            grid_epoch: 0,
            observed_term_grid_epoch,
            damage_history: VecDeque::from([(0, (0..size.rows()).collect())]),
            render_row_cache: (0..size.rows()).map(|_| None).collect(),
            alternate_screen: false,
            palette: TerminalPalette::default(),
            title: None,
            current_working_directory: None,
            selection: None,
            selection_gesture_id: None,
            selection_gesture_ended: false,
            selection_gesture_anchor: None,
            osc_filter: OscInputFilter::default(),
            shell_integration_scanner: Osc133Scanner::default(),
            prompt_history: PromptHistory::default(),
            output_capture: OutputCapture::default(),
            last_completed_capture: None,
            cursor_style_tracker: CursorStyleTracker::default(),
        })
    }

    pub fn process_output(&mut self, bytes: &[u8]) -> TerminalOutput {
        let has_input = !bytes.is_empty();
        let filtered = self.osc_filter.advance(bytes);
        let bytes = filtered.as_slice();
        let scanned_markers = self.shell_integration_scanner.advance_with_offsets(bytes);
        self.cursor_style_tracker.advance(bytes);
        let notifications = self.shell_integration_scanner.take_notifications();
        let mut output = TerminalOutput::default();
        let mut offset = 0;
        let mut markers = scanned_markers.iter().peekable();
        let mut notifications = notifications.into_iter().peekable();
        while markers.peek().is_some() || notifications.peek().is_some() {
            let marker_offset = markers
                .peek()
                .map_or(usize::MAX, |marker| marker.end_offset);
            let notification_offset = notifications
                .peek()
                .map_or(usize::MAX, |event| event.end_offset);
            let end = marker_offset
                .min(notification_offset)
                .min(bytes.len())
                .max(offset);
            self.parser.advance(&mut self.term, &bytes[offset..end]);
            self.sync_term_grid_epoch();
            self.drain_host_events(&mut output);
            if marker_offset <= notification_offset {
                if let Some(marker) = markers.next() {
                    self.record_prompt_marker(marker.marker);
                }
            } else if let Some(notification) = notifications.next() {
                output
                    .host_events
                    .push(TerminalHostEvent::DesktopNotification {
                        title: notification.title,
                        body: notification.body,
                    });
            }
            offset = end;
        }
        self.parser.advance(&mut self.term, &bytes[offset..]);
        self.sync_term_grid_epoch();
        self.prune_prompt_history();
        self.drain_host_events(&mut output);
        let alternate_screen = self
            .term
            .renderable_content()
            .mode
            .contains(TermMode::ALT_SCREEN);
        if alternate_screen != self.alternate_screen {
            self.invalidate_all_render_rows();
            self.alternate_screen = alternate_screen;
        }
        if let Some(directory) = self
            .shell_integration_scanner
            .take_current_working_directory()
        {
            self.current_working_directory = Some(directory.into());
        }
        self.revision = self.revision.wrapping_add(1);
        if has_input {
            self.last_grid_revision = self.revision;
        }
        self.collect_damage();
        self.capture_output_segments(bytes, &scanned_markers, &mut output);
        output
    }

    fn drain_host_events(&mut self, output: &mut TerminalOutput) {
        let events = std::mem::take(
            &mut *self
                .event_proxy
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
        for event in events {
            match event {
                Event::PtyWrite(text) => output.pty_writes.push(text.into_bytes()),
                Event::Title(title) => {
                    let title: Arc<str> = title.into();
                    self.title = Some(title.clone());
                    output.title_changed = Some(Some(title));
                }
                Event::ResetTitle => {
                    self.title = None;
                    output.title_changed = Some(None);
                }
                Event::Bell => output.bell_count += 1,
                Event::Exit => output.close_requested = true,
                Event::ChildExit(_)
                | Event::Wakeup
                | Event::MouseCursorDirty
                | Event::CursorBlinkingChange => {}
                Event::ClipboardStore(kind, text) => output
                    .host_events
                    .push(TerminalHostEvent::ClipboardStore { kind, text }),
                Event::ClipboardLoad(kind, format) => {
                    output.pty_writes.push(format("").into_bytes());
                    output
                        .host_events
                        .push(TerminalHostEvent::ClipboardLoad { kind, format });
                }
                Event::ColorRequest(index, format) => {
                    let color = self.effective_palette().named_index(index);
                    if let Some(color) = color {
                        output.pty_writes.push(
                            format(Rgb {
                                r: color.red,
                                g: color.green,
                                b: color.blue,
                            })
                            .into_bytes(),
                        );
                    }
                    output
                        .host_events
                        .push(TerminalHostEvent::ColorRequest { index, format });
                }
                Event::TextAreaSizeRequest(format) => {
                    output.pty_writes.push(
                        format(WindowSize {
                            num_lines: self.size.rows(),
                            num_cols: self.size.columns(),
                            cell_width: 0,
                            cell_height: 0,
                        })
                        .into_bytes(),
                    );
                    output
                        .host_events
                        .push(TerminalHostEvent::TextAreaSizeRequest { format });
                }
            }
        }
    }

    fn capture_output_segments(
        &mut self,
        bytes: &[u8],
        markers: &[crate::shell_integration::ScannedShellMarker],
        output: &mut TerminalOutput,
    ) {
        let mut offset = 0usize;
        for scanned in markers {
            let end_offset = scanned.end_offset.min(bytes.len()).max(offset);
            if end_offset > offset {
                output
                    .events
                    .extend(self.output_capture.advance(&bytes[offset..end_offset]));
            }

            let marker = scanned.marker;
            output.shell_integration.push(marker);
            let capture_id = match marker {
                ShellIntegrationMarker::CommandStart => {
                    let (id, events) = self.output_capture.start();
                    output.events.extend(events);
                    Some(id)
                }
                ShellIntegrationMarker::CommandFinished { exit_code } => {
                    let id = self.output_capture.active_id();
                    output.events.extend(self.output_capture.finish(exit_code));
                    if id.is_some() {
                        self.last_completed_capture = id;
                    }
                    id
                }
                ShellIntegrationMarker::PromptStart | ShellIntegrationMarker::PromptEnd => None,
            };
            output
                .events
                .push(TerminalOutputEvent::ShellMarker { marker, capture_id });
            offset = end_offset;
        }

        if offset < bytes.len() {
            output
                .events
                .extend(self.output_capture.advance(&bytes[offset..]));
        }
    }

    fn record_prompt_marker(&mut self, marker: ShellIntegrationMarker) {
        if self
            .term
            .renderable_content()
            .mode
            .contains(TermMode::ALT_SCREEN)
        {
            return;
        }
        let grid = self.term.grid();
        self.prompt_history.record(
            marker,
            i64::from(grid.cursor.point.line.0),
            grid.scroll_origin(),
        );
    }

    fn prune_prompt_history(&mut self) {
        let grid = self.term.grid();
        self.prompt_history.prune(
            grid.scroll_origin(),
            i64::from(grid.topmost_line().0),
            i64::from(grid.bottommost_line().0),
        );
    }

    fn prompt_markers(&self) -> Vec<TerminalPromptMarker> {
        let grid = self.term.grid();
        self.prompt_history.markers(
            grid.scroll_origin(),
            i64::from(grid.topmost_line().0),
            i64::from(grid.bottommost_line().0),
        )
    }

    pub fn previous_prompt_scroll_offset(&self) -> Option<usize> {
        let current = self.term.grid().display_offset();
        self.prompt_markers()
            .into_iter()
            .filter_map(|marker| usize::try_from(-i128::from(marker.absolute_line)).ok())
            .filter(|offset| *offset > current)
            .min()
    }

    pub fn next_prompt_scroll_offset(&self) -> Option<usize> {
        let current = self.term.grid().display_offset();
        if current == 0 {
            return None;
        }
        self.prompt_markers()
            .into_iter()
            .filter_map(|marker| usize::try_from((-i128::from(marker.absolute_line)).max(0)).ok())
            .filter(|offset| *offset < current)
            .max()
            .or(Some(0))
    }

    pub fn last_command_output(&self, max_bytes: usize) -> Option<String> {
        let id = self.last_completed_capture?;
        self.output_capture
            .snapshot(id, max_bytes)
            .ok()
            .map(|snapshot| snapshot.text.to_string())
    }

    pub fn clear_history(&mut self) {
        if self.term.mode().contains(TermMode::ALT_SCREEN) {
            let pending = std::mem::take(
                &mut *self
                    .event_proxy
                    .0
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            self.term.set_options(Config {
                scrolling_history: 0,
                ..Config::default()
            });
            self.term.set_options(Config {
                scrolling_history: self.scrollback_limit,
                ..Config::default()
            });
            *self
                .event_proxy
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = pending;
            self.sync_term_grid_epoch();
        }
        self.term.grid_mut().reset_region(..);
        self.term.grid_mut().clear_history();
        self.term.selection = None;
        self.selection = None;
        self.selection_gesture_ended = self.selection_gesture_id.is_some();
        self.selection_gesture_anchor = None;
        self.prompt_history.clear();
        self.last_completed_capture = None;
        self.grid_epoch = self.grid_epoch.wrapping_add(1);
        self.invalidate_all_render_rows();
        self.revision = self.revision.wrapping_add(1);
        self.last_grid_revision = self.revision;
        self.record_damage((0..self.size.rows()).collect());
        self.term.reset_damage();
    }

    pub fn transcript_snapshot(
        &self,
        capture_id: TranscriptCaptureId,
        max_bytes: usize,
    ) -> Result<TerminalTranscriptSnapshot, TranscriptUnavailableReason> {
        self.output_capture.snapshot(capture_id, max_bytes)
    }

    pub fn invalidate_active_transcript(
        &mut self,
        reason: TranscriptIncompleteReason,
    ) -> Vec<TerminalOutputEvent> {
        self.output_capture.invalidate_active(reason)
    }

    pub fn resize(&mut self, size: TerminalSize) -> Result<(), TerminalEngineError> {
        let maximum_scrollback = checked_scrollback(size, self.limits)?;
        let scrollback = self.scrollback_limit.min(maximum_scrollback);
        let dimensions = GridDimensions {
            columns: usize::from(size.columns()),
            rows: usize::from(size.rows()),
        };
        let config = Config {
            scrolling_history: scrollback,
            ..Config::default()
        };
        self.term.set_options(config);
        let strategy = match self.resize_policy {
            TerminalResizePolicy::Generic => TermResizeStrategy::Generic,
            TerminalResizePolicy::ConPty => TermResizeStrategy::ConPty,
        };
        self.term.resize_with_strategy(dimensions, strategy);
        self.sync_term_grid_epoch();
        self.selection_gesture_ended = self.selection_gesture_id.is_some();
        self.selection_gesture_anchor = None;
        self.size = size;
        self.scrollback_limit = scrollback;
        self.render_row_cache = (0..size.rows()).map(|_| None).collect();
        self.revision = self.revision.wrapping_add(1);
        self.last_grid_revision = self.revision;
        self.record_damage((0..size.rows()).collect());
        self.term.reset_damage();
        Ok(())
    }

    /// Keeps the text: a serial device that restarts writes on in the same terminal. Only the
    /// modes that the device may have left on are switched off.
    pub fn continue_after_reconnect(&mut self) {
        self.process_output(
            b"\x18\x1b[0m\x1b[?1049l\x1b[?6l\x1b7\x1b[r\x1b8\x1b(B\x0f\x1b[4l\x1b[?7h\x1b[?25h\x1b[?1l\x1b>\
\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l\x1b[?2004l\r\n",
        );
    }

    pub fn reset_for_reconnect(&mut self) -> Result<(), TerminalEngineError> {
        let next_revision = self.revision.wrapping_add(1);
        let next_grid_epoch = self.grid_epoch.wrapping_add(1);
        let next_screen_epoch = self.cursor_style_tracker.screen_epoch().wrapping_add(1);
        let palette = self.palette;
        let mut output_capture = std::mem::take(&mut self.output_capture);
        output_capture.invalidate_active(TranscriptIncompleteReason::Reconnected);
        let mut fresh = Self::new_with_resize_policy(
            self.session_id.clone(),
            self.size,
            self.limits,
            self.resize_policy,
        )?;
        fresh.set_scrollback_limit(self.scrollback_limit);
        fresh.palette = palette;
        fresh.output_capture = output_capture;
        fresh.revision = next_revision;
        fresh.last_grid_revision = next_revision;
        fresh.grid_epoch = next_grid_epoch;
        fresh
            .cursor_style_tracker
            .restore_screen_epoch_after_reconnect(next_screen_epoch);
        fresh.observed_term_grid_epoch = fresh.term.grid_epoch();
        fresh.damage_history = VecDeque::from([(next_revision, (0..self.size.rows()).collect())]);
        *self = fresh;
        Ok(())
    }

    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
        self.invalidate_all_render_rows();
        self.revision = self.revision.wrapping_add(1);
        self.record_damage((0..self.size.rows()).collect());
        self.collect_damage();
    }

    pub fn scroll_to_offset(&mut self, offset: usize) {
        let current_offset = self.term.grid().display_offset();
        let target_offset = offset.min(self.term.grid().history_size());
        if target_offset == current_offset {
            return;
        }

        let distance = target_offset
            .abs_diff(current_offset)
            .min(i32::MAX as usize) as i32;
        self.term
            .scroll_display(Scroll::Delta(if target_offset > current_offset {
                distance
            } else {
                -distance
            }));
        self.invalidate_all_render_rows();
        self.revision = self.revision.wrapping_add(1);
        self.record_damage((0..self.size.rows()).collect());
        self.collect_damage();
    }

    pub fn scroll_to_offset_preserving_search_projection(
        &mut self,
        offset: usize,
        result: &mut TerminalSearchResult,
    ) {
        let revision_before = self.revision;
        self.scroll_to_offset(offset);
        if self.revision != revision_before {
            result.advance_projection_revision_for_viewport_scroll(
                &self.session_id,
                revision_before,
                self.revision,
            );
        }
    }

    pub fn set_selection(&mut self, selection: Option<TerminalSelection>) {
        if self.selection_gesture_id.is_some() {
            self.selection_gesture_ended = true;
        }
        self.selection_gesture_anchor = None;
        self.selection = selection;
        self.term.selection = self.selection.map(|selection| {
            let kind = alacritty_selection_type(selection.kind);
            let start = point(selection.start);
            let end = point(selection.end);
            let mut result = Selection::new(kind, start, Side::Left);
            result.update(end, Side::Right);
            result.include_all();
            result
        });
        self.revision = self.revision.wrapping_add(1);
        self.record_damage((0..self.size.rows()).collect());
    }

    pub fn update_selection_gesture(
        &mut self,
        gesture_id: u64,
        selection: TerminalSelection,
    ) -> bool {
        self.update_selection_gesture_at_revision(gesture_id, selection, None)
    }

    pub fn update_selection_gesture_in_viewport(
        &mut self,
        gesture_id: u64,
        selection: TerminalSelection,
        viewport: SelectionViewport,
    ) -> bool {
        let Some(starts_new_gesture) = self.selection_gesture_start_state(gesture_id) else {
            return false;
        };
        if viewport.size != self.size || viewport.grid_epoch != self.grid_epoch {
            if starts_new_gesture {
                self.tombstone_selection_gesture(gesture_id);
            }
            return false;
        }

        let Some(end) = self.current_point_for_viewport(selection.end, &viewport) else {
            if starts_new_gesture {
                self.tombstone_selection_gesture(gesture_id);
            }
            return false;
        };
        let start = if starts_new_gesture {
            if selection.start.line != selection.end.line {
                self.tombstone_selection_gesture(gesture_id);
                return false;
            }
            let Some(start) = self.current_point_for_viewport(selection.start, &viewport) else {
                self.tombstone_selection_gesture(gesture_id);
                return false;
            };
            start
        } else {
            selection.start
        };
        let mapped = TerminalSelection {
            start,
            end,
            kind: selection.kind,
        };
        self.update_selection_gesture_with_side(gesture_id, mapped, None, viewport.endpoint_side)
    }

    pub fn update_selection_gesture_at_revision(
        &mut self,
        gesture_id: u64,
        selection: TerminalSelection,
        expected_revision: Option<OutputRevision>,
    ) -> bool {
        self.update_selection_gesture_with_side(gesture_id, selection, expected_revision, None)
    }

    fn update_selection_gesture_with_side(
        &mut self,
        gesture_id: u64,
        selection: TerminalSelection,
        expected_revision: Option<OutputRevision>,
        endpoint_side: Option<TerminalSelectionSide>,
    ) -> bool {
        let Some(starts_new_gesture) = self.selection_gesture_start_state(gesture_id) else {
            return false;
        };
        if starts_new_gesture {
            if expected_revision
                .is_some_and(|expected| !self.is_grid_coordinate_revision_valid(expected))
            {
                self.tombstone_selection_gesture(gesture_id);
                return false;
            }

            self.set_selection(Some(selection));
            if selection.start == selection.end {
                if let Some(side) = endpoint_side {
                    self.term.selection = Some(Selection::new(
                        alacritty_selection_type(selection.kind),
                        point(selection.start),
                        alacritty_side(side),
                    ));
                } else if selection.kind == TerminalSelectionKind::Character {
                    self.term.selection = Some(Selection::new(
                        SelectionType::Simple,
                        point(selection.start),
                        Side::Left,
                    ));
                }
            }
            let grid = self.term.grid();
            self.selection_gesture_anchor = Some(SelectionGestureAnchor {
                line: selection.start.line,
                column: selection.start.column,
                scroll_origin: grid.scroll_origin(),
                grid_epoch: self.grid_epoch,
            });
            self.selection_gesture_id = Some(gesture_id);
            self.selection_gesture_ended = false;
            return true;
        }

        let Some(active_ref) = self.term.selection.as_ref() else {
            self.selection = None;
            self.tombstone_selection_gesture(gesture_id);
            return false;
        };
        let active_is_empty = active_ref.is_empty();
        let effective_range_exists = active_ref.to_range(&self.term).is_some();
        let anchor_epoch_stale = self
            .selection_gesture_anchor
            .is_some_and(|anchor| anchor.grid_epoch != self.grid_epoch);
        if anchor_epoch_stale
            || (active_is_empty
                && self
                    .selection_gesture_anchor
                    .is_some_and(|anchor| !self.selection_anchor_is_valid(anchor)))
        {
            self.term.selection = None;
            self.selection = None;
            self.tombstone_selection_gesture(gesture_id);
            return false;
        }
        if !active_is_empty && !effective_range_exists {
            self.term.selection = None;
            self.selection = None;
            self.tombstone_selection_gesture(gesture_id);
            return false;
        }

        let Some(current) = self.selection else {
            self.term.selection = None;
            self.tombstone_selection_gesture(gesture_id);
            return false;
        };
        let end_point = point(selection.end);
        let anchor_matches_end = self
            .selection_gesture_anchor
            .and_then(|anchor| self.current_anchor_point(anchor))
            .is_some_and(|anchor_point| anchor_point == selection.end);
        let Some(active) = self.term.selection.as_mut() else {
            return false;
        };

        match endpoint_side {
            Some(side) => {
                active.update(end_point, alacritty_side(side));
            }
            None => {
                if current.kind == TerminalSelectionKind::Character
                    && active_is_empty
                    && anchor_matches_end
                {
                    active.update(end_point, Side::Left);
                } else {
                    active.update(end_point, Side::Right);
                    active.include_all();
                }
            }
        }
        self.selection = Some(TerminalSelection {
            start: current.start,
            end: selection.end,
            kind: current.kind,
        });
        self.revision = self.revision.wrapping_add(1);
        self.record_damage((0..self.size.rows()).collect());
        true
    }

    fn current_point_for_viewport(
        &self,
        point: TerminalPoint,
        viewport: &SelectionViewport,
    ) -> Option<TerminalPoint> {
        let snapshot_row = i128::from(point.line) + viewport.scrollback_offset as i128;
        if snapshot_row < 0 || snapshot_row >= i128::from(viewport.size.rows()) {
            return None;
        }
        if point.column >= viewport.size.columns() {
            return None;
        }
        let witness = viewport.endpoint_row_witness.as_deref()?;
        let current_line = i128::from(point.line) + i128::from(viewport.scroll_origin)
            - i128::from(self.term.grid().scroll_origin());
        if current_line < i128::from(i32::MIN) || current_line > i128::from(i32::MAX) {
            return None;
        }
        let line = Line(current_line as i32);
        let grid = self.term.grid();
        if line < grid.topmost_line() || line > grid.bottommost_line() {
            return None;
        }
        if self.witness_for_grid_row(line).as_deref() != Some(witness) {
            return None;
        }
        Some(TerminalPoint {
            line: i64::from(line.0),
            column: point.column,
        })
    }

    fn witness_for_grid_row(&self, line: Line) -> Option<Arc<TerminalRowWitness>> {
        let grid = self.term.grid();
        if line < grid.topmost_line() || line > grid.bottommost_line() {
            return None;
        }

        let row = &grid[line];
        let mut wrapped = false;
        let mut runs = Vec::new();
        let columns = usize::from(self.size.columns());
        for column in 0..columns {
            let column_u16 = column.min(usize::from(u16::MAX)) as u16;
            let cell = &row[Column(column)];
            if column + 1 == columns && cell.flags.contains(Flags::WRAPLINE) {
                wrapped = true;
            }
            let hyperlink = cell.hyperlink().map(|link| TerminalHyperlink {
                id: Arc::from(link.id()),
                uri: Arc::from(link.uri()),
            });
            push_cell_run(&mut runs, column_u16, cell, cell_style(cell), hyperlink);
        }
        let runs = freeze_runs(runs);
        Some(Arc::new(TerminalRowWitness::from_runs(wrapped, &runs)))
    }

    fn witnesses_for_search_logical_line(
        &self,
        logical_line: &SearchLogicalLine,
    ) -> Option<Vec<TerminalSearchRowWitness>> {
        let (first, _) = logical_line.byte_cells.first()?;
        let (last, _) = logical_line.byte_cells.last()?;
        let row_count = usize::try_from(last.line.checked_sub(first.line)?.checked_add(1)?).ok()?;
        if row_count == 0 || row_count > SEARCH_PROJECTION_MAX_LINE_ROWS {
            return None;
        }

        let mut rows = Vec::with_capacity(row_count);
        let mut text_bytes = 0usize;
        let mut cell_spans = 0usize;
        for absolute_line in first.line..=last.line {
            let line = Line(i32::try_from(absolute_line).ok()?);
            let witness = self.witness_for_grid_row(line)?;
            text_bytes = text_bytes.saturating_add(witness.text.len());
            cell_spans = cell_spans.saturating_add(witness.cell_spans.len());
            if text_bytes > SEARCH_PROJECTION_MAX_LINE_TEXT_BYTES
                || cell_spans > SEARCH_PROJECTION_MAX_LINE_CELL_SPANS
            {
                return None;
            }
            rows.push(TerminalSearchRowWitness {
                absolute_line,
                witness,
            });
        }
        Some(rows)
    }

    fn sync_term_grid_epoch(&mut self) {
        let term_epoch = self.term.grid_epoch();
        if term_epoch != self.observed_term_grid_epoch {
            self.grid_epoch = self.grid_epoch.wrapping_add(1);
            self.observed_term_grid_epoch = term_epoch;
            self.prompt_history.clear();
        }
    }

    fn selection_gesture_start_state(&self, gesture_id: u64) -> Option<bool> {
        match self.selection_gesture_id {
            Some(last_id) if gesture_id < last_id => None,
            Some(last_id) if gesture_id == last_id => {
                (!self.selection_gesture_ended).then_some(false)
            }
            Some(_) | None => Some(true),
        }
    }

    fn tombstone_selection_gesture(&mut self, gesture_id: u64) {
        self.selection_gesture_id = Some(gesture_id);
        self.selection_gesture_ended = true;
        self.selection_gesture_anchor = None;
    }

    fn current_anchor_point(&self, anchor: SelectionGestureAnchor) -> Option<TerminalPoint> {
        if anchor.grid_epoch != self.grid_epoch {
            return None;
        }
        let grid = self.term.grid();
        let line = i128::from(anchor.line) + i128::from(anchor.scroll_origin)
            - i128::from(grid.scroll_origin());
        if line < i128::from(grid.topmost_line().0) || line > i128::from(grid.bottommost_line().0) {
            return None;
        }
        Some(TerminalPoint {
            line: line as i64,
            column: anchor.column,
        })
    }

    fn selection_anchor_is_valid(&self, anchor: SelectionGestureAnchor) -> bool {
        self.current_anchor_point(anchor).is_some()
    }

    fn is_grid_coordinate_revision_valid(&self, revision: OutputRevision) -> bool {
        let interval = self.revision.wrapping_sub(self.last_grid_revision);
        let offset = revision.wrapping_sub(self.last_grid_revision);
        offset <= interval
    }

    pub fn select_all(&mut self) {
        let grid = self.term.grid();
        let top = grid.topmost_line();
        let bottom = grid.bottommost_line();
        let has_scrollback = grid.history_size() > 0;
        let has_visible_content =
            (0..self.size.rows()).any(|line| grid[Line(i32::from(line))].line_length().0 > 0);

        if !has_scrollback && !has_visible_content {
            self.set_selection(None);
            return;
        }

        self.set_selection(Some(TerminalSelection {
            start: TerminalPoint {
                line: i64::from(top.0),
                column: 0,
            },
            end: TerminalPoint {
                line: i64::from(bottom.0),
                column: self.size.columns().saturating_sub(1),
            },
            kind: TerminalSelectionKind::Character,
        }));
    }

    pub fn selected_text(&self) -> Option<String> {
        self.term.selection_to_string()
    }

    pub fn export_text(&self, max_bytes: usize) -> String {
        if max_bytes == 0 {
            return String::new();
        }
        let grid = self.term.grid();
        let top = grid.topmost_line();
        let bottom = grid.bottommost_line();
        let has_scrollback = grid.history_size() > 0;
        let has_visible_content =
            (0..self.size.rows()).any(|line| grid[Line(i32::from(line))].line_length().0 > 0);
        if !has_scrollback && !has_visible_content {
            return String::new();
        }
        let raw = self.term.bounds_to_string(
            alacritty_terminal::index::Point::new(top, Column(0)),
            alacritty_terminal::index::Point::new(bottom, self.term.last_column()),
        );
        let trimmed = raw
            .lines()
            .rev()
            .skip_while(|line| line.trim().is_empty())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        if trimmed.len() <= max_bytes {
            return trimmed;
        }
        let mut start = trimmed.len().saturating_sub(max_bytes);
        while start < trimmed.len() && !trimmed.is_char_boundary(start) {
            start += 1;
        }
        if let Some(newline_offset) = trimmed[start..].find('\n') {
            let line_start = start + newline_offset + 1;
            if line_start < trimmed.len() {
                return trimmed[line_start..].to_owned();
            }
        }
        trimmed[start..].to_owned()
    }

    pub fn render_snapshot(&mut self, request: RenderSnapshotRequest) -> RenderSnapshot {
        let row_count = usize::from(self.size.rows());
        let mut builders: Vec<Option<RowBuilder>> =
            std::iter::repeat_with(|| None).take(row_count).collect();
        let renderable = self.term.renderable_content();
        let cursor_point = renderable.cursor.point;
        let mut cursor_cell = None;
        let mut previous_cell: Option<(i32, usize, &alacritty_terminal::term::cell::Cell)> = None;
        let grid = self.term.grid();
        let offset = grid.display_offset() as i64;
        for indexed in grid.display_iter() {
            let row_index = indexed.point.line.0 as i64 + offset;
            if row_index < 0 || row_index >= row_count as i64 {
                continue;
            }
            let row_index = row_index as usize;
            let cell = indexed.cell;
            let grid_line = indexed.point.line.0;
            let grid_column = indexed.point.column.0;
            let column = grid_column as u16;
            let absolute_line = row_index as i64 - offset;
            let cached = self
                .render_row_cache
                .get(row_index)
                .and_then(Option::as_ref)
                .filter(|row| row.absolute_line == absolute_line);
            if cached.is_none() {
                let row = builders[row_index].get_or_insert_with(|| RowBuilder {
                    absolute_line,
                    wrapped: false,
                    runs: Vec::new(),
                });
                if cell.flags.contains(Flags::WRAPLINE) && column + 1 == self.size.columns() {
                    row.wrapped = true;
                }
                let style = cell_style(cell);
                let hyperlink = cell.hyperlink().map(|link| TerminalHyperlink {
                    id: Arc::from(link.id()),
                    uri: Arc::from(link.uri()),
                });
                push_cell_run(&mut row.runs, column, cell, style, hyperlink);
            }
            if indexed.point == cursor_point {
                cursor_cell = if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    previous_cell
                        .filter(|(line, previous_column, previous)| {
                            *line == grid_line
                                && previous_column.saturating_add(1) == grid_column
                                && previous.flags.contains(Flags::WIDE_CHAR)
                        })
                        .map(|(_, previous_column, previous)| {
                            cursor_cell_from_cell(previous, previous_column as u16)
                        })
                        .or_else(|| Some(cursor_cell_from_cell(cell, column)))
                } else {
                    Some(cursor_cell_from_cell(cell, column))
                };
            }
            previous_cell = Some((grid_line, grid_column, cell));
        }
        let mut rows = Vec::with_capacity(row_count);
        for (index, builder_slot) in builders.iter_mut().enumerate() {
            if let Some(builder) = builder_slot.take() {
                let absolute_line = builder.absolute_line;
                let wrapped = builder.wrapped;
                let runs = freeze_runs(builder.runs);
                self.render_row_cache[index] = Some(CachedRenderRow {
                    absolute_line,
                    wrapped,
                    runs,
                });
            }
            let cached = self.render_row_cache[index]
                .as_ref()
                .cloned()
                .unwrap_or_else(|| CachedRenderRow {
                    absolute_line: index as i64 - offset,
                    wrapped: false,
                    runs: Arc::from([]),
                });
            rows.push(TerminalRow {
                viewport_row: index as u16,
                absolute_line: cached.absolute_line,
                wrapped: cached.wrapped,
                runs: cached.runs,
            });
        }
        let cursor_row = renderable.cursor.point.line.0 as i64 + renderable.display_offset as i64;
        let cursor_row_visible = cursor_row >= 0 && cursor_row < i64::from(self.size.rows());
        let cursor = TerminalCursor {
            row: cursor_row.clamp(0, i64::from(self.size.rows().saturating_sub(1))) as u16,
            column: renderable
                .cursor
                .point
                .column
                .0
                .min(usize::from(self.size.columns().saturating_sub(1))) as u16,
            shape: match renderable.cursor.shape {
                CursorShape::Block | CursorShape::HollowBlock => TerminalCursorShape::Block,
                CursorShape::Underline => TerminalCursorShape::Underline,
                CursorShape::Beam => TerminalCursorShape::Beam,
                CursorShape::Hidden => TerminalCursorShape::Block,
            },
            style_from_terminal: self.cursor_style_tracker.is_terminal_styled(),
            blink_from_terminal: self.cursor_style_tracker.is_terminal_blink_styled(),
            blinking: self.term.cursor_style().blinking,
            visible: renderable.cursor.shape != CursorShape::Hidden && cursor_row_visible,
        };
        let cursor_cell = (renderable.cursor.shape != CursorShape::Hidden && cursor_row_visible)
            .then_some(cursor_cell)
            .flatten();
        let modes = snapshot_modes(
            renderable.mode,
            matches!(self.resize_policy, TerminalResizePolicy::ConPty)
                && self.cursor_style_tracker.conpty_mouse_recovery(),
            self.cursor_style_tracker.screen_epoch(),
        );
        let selection = self.selection.and_then(|stored| {
            renderable.selection.map(|range| TerminalSelection {
                start: TerminalPoint {
                    line: i64::from(range.start.line.0),
                    column: range.start.column.0.min(usize::from(u16::MAX)) as u16,
                },
                end: TerminalPoint {
                    line: i64::from(range.end.line.0),
                    column: range.end.column.0.min(usize::from(u16::MAX)) as u16,
                },
                kind: if range.is_block {
                    TerminalSelectionKind::Block
                } else {
                    stored.kind
                },
            })
        });
        let history_size = grid.history_size();
        RenderSnapshot {
            session_id: self.session_id.clone(),
            revision: self.revision,
            size: self.size,
            scrollback_offset: grid.display_offset(),
            history_size,
            scroll_origin: grid.scroll_origin(),
            grid_epoch: self.grid_epoch,
            title: self.title.clone(),
            current_working_directory: self.current_working_directory.clone(),
            cursor,
            cursor_cell,
            modes,
            palette: self.effective_palette(),
            rows: rows.into(),
            prompt_markers: self.prompt_markers().into(),
            dirty_rows: self.dirty_since(request.since_revision).into(),
            selection,
            search_matches: Arc::from([]),
        }
    }

    pub fn plaintext_snapshot(&self, request: PlainTextSnapshotRequest) -> PlainTextSnapshot {
        let grid = self.term.grid();
        let total_lines = grid.total_lines();
        let visible_rows = usize::from(self.size.rows());
        let available = if request.include_scrollback {
            total_lines
        } else {
            visible_rows
        };
        let line_limit = request.max_lines.min(available);
        let start = available.saturating_sub(line_limit);
        let first_line = if request.include_scrollback {
            i64::from(grid.topmost_line().0) + start as i64
        } else {
            -(grid.display_offset() as i64) + start as i64
        };
        let byte_limit = request.max_bytes.unwrap_or(usize::MAX);
        let mut lines = Vec::with_capacity(line_limit);
        for line_offset in start..available {
            let absolute = if request.include_scrollback {
                grid.topmost_line() + (line_offset as i32)
            } else {
                Line(-(grid.display_offset() as i32) + line_offset as i32)
            };
            let mut line = String::new();
            for column in 0..self.size.columns() {
                let cell = &grid[absolute][Column(column as usize)];
                if !cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    line.push(cell.c);
                    if let Some(extra) = cell.zerowidth() {
                        line.extend(extra);
                    }
                }
            }
            trim_line(&mut line);
            lines.push((line_offset, line));
        }
        let mut tail = Vec::new();
        let mut used_bytes = 0usize;
        let mut byte_truncated = false;
        for (line_offset, line) in lines.into_iter().rev() {
            let separator = usize::from(!tail.is_empty());
            let remaining = byte_limit.saturating_sub(used_bytes.saturating_add(separator));
            if line.len() > remaining {
                byte_truncated = true;
                if tail.is_empty() && remaining > 0 {
                    tail.push((line_offset, utf8_suffix(&line, remaining).to_owned()));
                }
                break;
            }
            used_bytes = used_bytes
                .saturating_add(separator)
                .saturating_add(line.len());
            tail.push((line_offset, line));
        }
        let returned_lines = tail.len();
        tail.reverse();
        let actual_first_line = tail
            .first()
            .map(|(line_offset, _)| {
                first_line.saturating_add(line_offset.saturating_sub(start) as i64)
            })
            .unwrap_or(first_line);
        let text = tail
            .into_iter()
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
            .join("\n");
        PlainTextSnapshot {
            session_id: self.session_id.clone(),
            first_line: actual_first_line,
            line_count: returned_lines,
            total_scrollback_lines: grid.history_size(),
            truncated: byte_truncated
                || returned_lines < line_limit
                || (request.include_scrollback && line_limit < available),
            text,
        }
    }

    /// Lines that contain the phrase, in any letter case; at most the `limit` newest ones.
    pub fn filtered_lines(&self, query: &str, limit: usize) -> FilteredLines {
        let mut found: VecDeque<(i32, i32, Vec<std::ops::Range<usize>>)> = VecDeque::new();
        let mut total = 0;
        let regex = RegexBuilder::new(&regex::escape(query))
            .case_insensitive(true)
            .build();
        let grid = self.term.grid();
        if let Some(regex) = regex.ok().filter(|_| !query.is_empty()) {
            let mut text = String::new();
            let mut first = grid.topmost_line().0;
            for line in grid.topmost_line().0..=grid.bottommost_line().0 {
                self.push_row_text(line, &mut text);
                if self.row_is_wrapped(line) && line < grid.bottommost_line().0 {
                    continue;
                }
                if regex.is_match(&text) {
                    total += 1;
                    if found.len() == limit {
                        found.pop_front();
                    }
                    let matches = regex.find_iter(&text).map(|found| found.range()).collect();
                    found.push_back((first, line, matches));
                }
                text.clear();
                first = line + 1;
            }
        }
        let shown = found.len();
        let mut rows = Vec::with_capacity(shown);
        for (first, last, matches) in found {
            let mut start = 0;
            for line in first..=last {
                let (runs, length) = self.filtered_row_runs(line, line == last);
                let end = start + length;
                let inside = matches
                    .iter()
                    .filter(|found| found.start < end && found.end > start)
                    .map(|found| found.start.max(start) - start..found.end.min(end) - start)
                    .collect();
                rows.push(FilteredRow {
                    line: grid.scroll_origin() as i64 + i64::from(line),
                    wrapped: line < last,
                    runs,
                    matches: inside,
                });
                start = end;
            }
        }
        FilteredLines {
            query: query.into(),
            revision: self.revision,
            total,
            shown,
            rows: rows.into(),
        }
    }

    fn push_row_text(&self, line: i32, text: &mut String) {
        let row = &self.term.grid()[Line(line)];
        for column in 0..usize::from(self.size.columns()) {
            let cell = &row[Column(column)];
            if !is_spacer(cell) {
                text.push(cell.c);
            }
            text.extend(cell.zerowidth().unwrap_or_default());
        }
    }

    fn row_is_wrapped(&self, line: i32) -> bool {
        let last = usize::from(self.size.columns().saturating_sub(1));
        self.term.grid()[Line(line)][Column(last)]
            .flags
            .contains(Flags::WRAPLINE)
    }

    /// The styled row and the length of its text; blank cells at the end of a line are left out.
    fn filtered_row_runs(&self, line: i32, trim: bool) -> (Arc<[TerminalRun]>, usize) {
        let row = &self.term.grid()[Line(line)];
        let mut columns = self.size.columns();
        while trim && columns > 0 {
            let cell = &row[Column(usize::from(columns - 1))];
            let blank = cell.c == ' '
                && cell.zerowidth().is_none()
                && terminal_color(cell.bg) == TerminalColor::DefaultBackground;
            if !blank {
                break;
            }
            columns -= 1;
        }
        let mut runs = Vec::new();
        for column in 0..columns {
            let cell = &row[Column(usize::from(column))];
            push_cell_run(&mut runs, column, cell, cell_style(cell), None);
        }
        let length = runs.iter().map(|run| run.text.len()).sum();
        (freeze_runs(runs), length)
    }

    pub fn search(
        &self,
        request: &TerminalSearchRequest,
    ) -> Result<TerminalSearchResult, TerminalEngineError> {
        self.search_cancellable(request, || false)
    }

    pub fn search_cancellable(
        &self,
        request: &TerminalSearchRequest,
        mut is_cancelled: impl FnMut() -> bool,
    ) -> Result<TerminalSearchResult, TerminalEngineError> {
        if is_cancelled() {
            return Err(TerminalEngineError::SearchCancelled);
        }
        let regex = if request.regex {
            RegexBuilder::new(&request.query)
                .case_insensitive(!request.case_sensitive)
                .build()
        } else {
            RegexBuilder::new(&regex::escape(&request.query))
                .case_insensitive(!request.case_sensitive)
                .build()
        }
        .map_err(TerminalEngineError::InvalidSearch)?;
        let grid = self.term.grid();
        let search_scroll_origin = grid.scroll_origin();
        let search_history_size = grid.history_size();
        if request.max_matches == 0 {
            return Ok(TerminalSearchResult {
                matches: Arc::from([]),
                selected_match: None,
                truncated: false,
                projection: Some(Arc::new(TerminalSearchProjection {
                    session_id: self.session_id.clone(),
                    revision: self.revision,
                    size: self.size,
                    grid_epoch: self.grid_epoch,
                    scroll_origin: search_scroll_origin,
                    history_size: search_history_size,
                    logical_lines: Arc::from([]),
                })),
            });
        }
        let mut matches = Vec::new();
        let mut projection_lines = Vec::new();
        let mut projection_budget = SearchProjectionBudget::default();
        let total = grid.total_lines();
        let top = grid.topmost_line();
        let mut truncated = false;
        let columns = self.size.columns();
        let mut logical_line = SearchLogicalLine::default();
        for line_index in 0..total {
            if is_cancelled() {
                return Err(TerminalEngineError::SearchCancelled);
            }
            let line = top + line_index as i32;
            for column in 0..columns {
                if usize::from(column) % 256 == 0 && is_cancelled() {
                    return Err(TerminalEngineError::SearchCancelled);
                }
                let cell = &grid[line][Column(column as usize)];
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                    || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                let width = if cell.flags.contains(Flags::WIDE_CHAR) {
                    2
                } else {
                    1
                };
                let point = TerminalPoint {
                    line: i64::from(line.0),
                    column,
                };
                logical_line.push_char(cell.c, point, width);
                for zero in cell.zerowidth().unwrap_or(&[]) {
                    logical_line.push_char(*zero, point, width);
                }
            }
            let wrapped = grid[line][Column(usize::from(columns.saturating_sub(1)))]
                .flags
                .contains(Flags::WRAPLINE);
            if !wrapped {
                if is_cancelled() {
                    return Err(TerminalEngineError::SearchCancelled);
                }
                let first_match_index = matches.len();
                collect_logical_line_matches(
                    &logical_line,
                    &regex,
                    request.max_matches,
                    columns,
                    &mut matches,
                    &mut truncated,
                );
                if matches.len() > first_match_index
                    && projection_lines.len() < SEARCH_PROJECTION_MAX_LOGICAL_LINES
                    && projection_budget.has_capacity()
                    && let Some(rows) = self.witnesses_for_search_logical_line(&logical_line)
                    && let Some(witness) = append_search_projection_line(
                        rows,
                        first_match_index,
                        &matches,
                        &mut projection_budget,
                    )
                {
                    projection_lines.push(witness);
                }
                if is_cancelled() {
                    return Err(TerminalEngineError::SearchCancelled);
                }
                logical_line = SearchLogicalLine::default();
            }
            if truncated {
                break;
            }
        }
        if !truncated && !logical_line.text.is_empty() {
            if is_cancelled() {
                return Err(TerminalEngineError::SearchCancelled);
            }
            let first_match_index = matches.len();
            collect_logical_line_matches(
                &logical_line,
                &regex,
                request.max_matches,
                columns,
                &mut matches,
                &mut truncated,
            );
            if matches.len() > first_match_index
                && projection_lines.len() < SEARCH_PROJECTION_MAX_LOGICAL_LINES
                && projection_budget.has_capacity()
                && let Some(rows) = self.witnesses_for_search_logical_line(&logical_line)
                && let Some(witness) = append_search_projection_line(
                    rows,
                    first_match_index,
                    &matches,
                    &mut projection_budget,
                )
            {
                projection_lines.push(witness);
            }
            if is_cancelled() {
                return Err(TerminalEngineError::SearchCancelled);
            }
        }
        if request.backwards {
            matches.reverse();
            let match_count = matches.len();
            for line in &mut projection_lines {
                line.matches = line
                    .matches
                    .iter()
                    .map(|(match_index, matched)| (match_count - 1 - match_index, matched.clone()))
                    .collect::<Vec<_>>()
                    .into();
            }
        }
        let selected_match = (!matches.is_empty()).then_some(0);
        Ok(TerminalSearchResult {
            matches: matches.into(),
            selected_match,
            truncated,
            projection: Some(Arc::new(TerminalSearchProjection {
                session_id: self.session_id.clone(),
                revision: self.revision,
                size: self.size,
                grid_epoch: self.grid_epoch,
                scroll_origin: search_scroll_origin,
                history_size: search_history_size,
                logical_lines: projection_lines.into(),
            })),
        })
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }

    pub const fn size(&self) -> TerminalSize {
        self.size
    }

    pub fn diagnostic_cursor_position(&self) -> (u16, u16) {
        let renderable = self.term.renderable_content();
        let cursor_point = renderable.cursor.point;
        let row = (cursor_point.line.0 as i64 + renderable.display_offset as i64)
            .clamp(0, i64::from(self.size.rows().saturating_sub(1))) as u16;
        let column = cursor_point
            .column
            .0
            .min(usize::from(self.size.columns().saturating_sub(1))) as u16;
        (row, column)
    }

    pub fn input_modes(&self) -> TerminalModes {
        snapshot_modes(
            self.term.renderable_content().mode,
            matches!(self.resize_policy, TerminalResizePolicy::ConPty)
                && self.cursor_style_tracker.conpty_mouse_recovery(),
            self.cursor_style_tracker.screen_epoch(),
        )
    }

    pub fn set_palette(&mut self, palette: TerminalPalette) {
        if self.palette == palette {
            return;
        }

        self.palette = palette;
        self.revision = self.revision.wrapping_add(1);
        self.record_damage((0..self.size.rows()).collect());
    }

    pub fn set_scrollback_limit(&mut self, requested: usize) -> usize {
        let maximum = checked_scrollback(self.size, self.limits).unwrap_or_default();
        let actual = requested.min(maximum);
        if actual == self.scrollback_limit {
            return actual;
        }
        let config = Config {
            scrolling_history: actual,
            ..Config::default()
        };
        self.term.set_options(config);
        self.sync_term_grid_epoch();
        self.scrollback_limit = actual;
        self.invalidate_all_render_rows();
        self.revision = self.revision.wrapping_add(1);
        self.last_grid_revision = self.revision;
        self.record_damage((0..self.size.rows()).collect());
        self.term.reset_damage();
        actual
    }

    fn effective_palette(&self) -> TerminalPalette {
        let mut palette = self.palette;
        for index in 0..alacritty_terminal::term::color::COUNT {
            if let Some(color) = self.term.colors()[index] {
                palette.apply_named_override(index, TerminalRgb::new(color.r, color.g, color.b));
            }
        }
        palette
    }

    fn collect_damage(&mut self) {
        let rows = usize::from(self.size.rows());
        let (full_damage, dirty_rows): (bool, Vec<u16>) = match self.term.damage() {
            TermDamage::Full => (true, (0..self.size.rows()).collect()),
            TermDamage::Partial(damage) => (
                false,
                damage
                    .filter_map(|line| (line.line < rows).then_some(line.line as u16))
                    .collect(),
            ),
        };
        if full_damage {
            self.invalidate_all_render_rows();
        } else {
            self.invalidate_render_rows(&dirty_rows);
        }
        self.record_damage(dirty_rows);
        self.term.reset_damage();
    }

    fn invalidate_render_rows(&mut self, rows: &[u16]) {
        for row in rows {
            if let Some(cached) = self.render_row_cache.get_mut(usize::from(*row)) {
                *cached = None;
            }
        }
    }

    fn invalidate_all_render_rows(&mut self) {
        self.render_row_cache.fill(None);
    }

    fn record_damage(&mut self, mut rows: Vec<u16>) {
        rows.sort_unstable();
        rows.dedup();
        if rows.is_empty() {
            return;
        }
        self.damage_history.push_back((self.revision, rows));
        while self.damage_history.len() > 256 {
            self.damage_history.pop_front();
        }
    }

    fn dirty_since(&self, since_revision: Option<u64>) -> Vec<u16> {
        let Some(since_revision) = since_revision else {
            return (0..self.size.rows()).collect();
        };
        if since_revision >= self.revision {
            return Vec::new();
        }
        let Some((oldest_revision, _)) = self.damage_history.front() else {
            return (0..self.size.rows()).collect();
        };
        if since_revision.saturating_add(1) < *oldest_revision {
            return (0..self.size.rows()).collect();
        }
        let mut rows = Vec::new();
        for (revision, changed) in &self.damage_history {
            if *revision > since_revision {
                rows.extend_from_slice(changed);
            }
        }
        rows.sort_unstable();
        rows.dedup();
        rows
    }
}

fn checked_scrollback(
    size: TerminalSize,
    limits: TerminalLimits,
) -> Result<usize, TerminalEngineError> {
    let columns = usize::from(size.columns());
    let rows = usize::from(size.rows());
    if size.columns() > limits.max_columns
        || size.rows() > limits.max_rows
        || columns.saturating_mul(rows) > limits.max_cells
    {
        return Err(TerminalEngineError::Capacity {
            max_columns: limits.max_columns,
            max_rows: limits.max_rows,
            max_cells: limits.max_cells,
        });
    }
    let history_budget = limits
        .max_cells
        .saturating_sub(columns.saturating_mul(rows))
        / columns;
    Ok(limits.max_scrollback_lines.min(history_budget))
}

fn point(point: TerminalPoint) -> Point {
    Point::new(
        Line(point.line.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32),
        Column(usize::from(point.column)),
    )
}

fn alacritty_selection_type(kind: TerminalSelectionKind) -> SelectionType {
    match kind {
        TerminalSelectionKind::Character => SelectionType::Simple,
        TerminalSelectionKind::Line => SelectionType::Lines,
        TerminalSelectionKind::Block => SelectionType::Block,
        TerminalSelectionKind::Word => SelectionType::Semantic,
    }
}

fn alacritty_side(side: TerminalSelectionSide) -> Side {
    match side {
        TerminalSelectionSide::Left => Side::Left,
        TerminalSelectionSide::Right => Side::Right,
    }
}

fn utf8_suffix(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut start = value.len() - max_bytes;
    while !value.is_char_boundary(start) {
        start += 1;
    }
    &value[start..]
}

fn terminal_color(color: Color) -> TerminalColor {
    match color {
        Color::Named(NamedColor::Foreground) => TerminalColor::DefaultForeground,
        Color::Named(NamedColor::Background) => TerminalColor::DefaultBackground,
        Color::Named(NamedColor::Cursor) => TerminalColor::Cursor,
        Color::Named(NamedColor::BrightForeground) => TerminalColor::BrightForeground,
        Color::Named(NamedColor::DimForeground) => TerminalColor::DimForeground,
        Color::Named(named) => {
            let index = named as u16;
            if (0..=15).contains(&index) {
                TerminalColor::Ansi(index as u8)
            } else if (259..=266).contains(&index) {
                TerminalColor::DimAnsi((index - 259) as u8)
            } else {
                TerminalColor::DefaultForeground
            }
        }
        Color::Indexed(index) => TerminalColor::Indexed(index),
        Color::Spec(rgb) => TerminalColor::Rgb {
            red: rgb.r,
            green: rgb.g,
            blue: rgb.b,
        },
    }
}

fn is_spacer(cell: &alacritty_terminal::term::cell::Cell) -> bool {
    cell.flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
}

fn cell_style(cell: &alacritty_terminal::term::cell::Cell) -> TerminalStyle {
    let flags = cell.flags;
    let underline = if flags.contains(Flags::UNDERCURL) {
        UnderlineStyle::Curly
    } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
        UnderlineStyle::Double
    } else if flags.contains(Flags::DOTTED_UNDERLINE) {
        UnderlineStyle::Dotted
    } else if flags.contains(Flags::DASHED_UNDERLINE) {
        UnderlineStyle::Dashed
    } else if flags.contains(Flags::UNDERLINE) {
        UnderlineStyle::Single
    } else {
        UnderlineStyle::None
    };
    TerminalStyle {
        foreground: terminal_color(cell.fg),
        background: terminal_color(cell.bg),
        underline_color: cell.underline_color().map(terminal_color),
        attributes: TerminalAttributes {
            bold: flags.contains(Flags::BOLD),
            dim: flags.contains(Flags::DIM),
            italic: flags.contains(Flags::ITALIC),
            underline,
            inverse: flags.contains(Flags::INVERSE),
            hidden: flags.contains(Flags::HIDDEN),
            strikethrough: flags.contains(Flags::STRIKEOUT),
        },
    }
}

fn cursor_cell_from_cell(
    cell: &alacritty_terminal::term::cell::Cell,
    start_column: u16,
) -> TerminalCursorCell {
    let spacer = cell.flags.contains(Flags::WIDE_CHAR_SPACER);
    let mut text = String::new();
    text.push(if spacer { ' ' } else { cell.c });
    if !spacer && let Some(zerowidth) = cell.zerowidth() {
        text.extend(zerowidth);
    }
    TerminalCursorCell {
        text: text.into(),
        columns: if cell.flags.contains(Flags::WIDE_CHAR) {
            2
        } else {
            1
        },
        start_column,
        style: cell_style(cell),
    }
}

fn push_cell_run(
    runs: &mut Vec<RunBuilder>,
    column: u16,
    cell: &alacritty_terminal::term::cell::Cell,
    style: TerminalStyle,
    hyperlink: Option<TerminalHyperlink>,
) {
    let spacer = cell
        .flags
        .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
    if let Some(last) = runs.last_mut().filter(|last| {
        last.style == style && last.hyperlink == hyperlink && last.end_column == column
    }) {
        last.end_column = column.saturating_add(1);
        let start_byte = last.text.len();
        if !spacer || cell.zerowidth().is_some() {
            if !spacer {
                last.text.push(cell.c);
            }
            if let Some(extra) = cell.zerowidth() {
                last.text.extend(extra);
            }
        }
        if last.text.len() > start_byte {
            let column_width = if !spacer && cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            let end_byte = last.text.len();
            last.cell_spans.push(TerminalTextCellSpan {
                byte_range: start_byte..end_byte,
                column_range: column..column.saturating_add(column_width),
            });
        }
    } else {
        let mut text = String::new();
        if !spacer {
            text.push(cell.c);
        }
        if let Some(extra) = cell.zerowidth() {
            text.extend(extra);
        }
        let cell_spans = if text.is_empty() {
            Vec::new()
        } else {
            let column_width = if !spacer && cell.flags.contains(Flags::WIDE_CHAR) {
                2
            } else {
                1
            };
            vec![TerminalTextCellSpan {
                byte_range: 0..text.len(),
                column_range: column..column.saturating_add(column_width),
            }]
        };
        runs.push(RunBuilder {
            start_column: column,
            end_column: column.saturating_add(1),
            text,
            cell_spans,
            style,
            hyperlink,
        });
    }
}

/// Freeze mutable row builders into the same immutable run representation for rendering and witnesses.
fn freeze_runs(runs: Vec<RunBuilder>) -> Arc<[TerminalRun]> {
    runs.into_iter()
        .map(|run| TerminalRun {
            start_column: run.start_column,
            end_column: run.end_column,
            text: run.text.into(),
            cell_spans: run.cell_spans.into(),
            style: run.style,
            hyperlink: run.hyperlink,
        })
        .collect::<Vec<_>>()
        .into()
}

fn snapshot_modes(mode: TermMode, conpty_mouse_recovery: bool, screen_epoch: u64) -> TerminalModes {
    let mouse_tracking = if mode.contains(TermMode::MOUSE_MOTION) {
        crate::snapshot::MouseTrackingMode::AnyMotion
    } else if mode.contains(TermMode::MOUSE_DRAG) {
        crate::snapshot::MouseTrackingMode::ButtonMotion
    } else if mode.contains(TermMode::MOUSE_REPORT_CLICK) {
        crate::snapshot::MouseTrackingMode::Click
    } else {
        crate::snapshot::MouseTrackingMode::None
    };
    let mut kitty = 0;
    if mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) {
        kitty |= 1;
    }
    if mode.contains(TermMode::REPORT_EVENT_TYPES) {
        kitty |= 2;
    }
    if mode.contains(TermMode::REPORT_ALTERNATE_KEYS) {
        kitty |= 4;
    }
    if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
        kitty |= 8;
    }
    if mode.contains(TermMode::REPORT_ASSOCIATED_TEXT) {
        kitty |= 16;
    }
    TerminalModes {
        screen_epoch,
        alternate_screen: mode.contains(TermMode::ALT_SCREEN),
        application_cursor: mode.contains(TermMode::APP_CURSOR),
        alternate_scroll: mode.contains(TermMode::ALTERNATE_SCROLL),
        bracketed_paste: mode.contains(TermMode::BRACKETED_PASTE),
        mouse_tracking,
        sgr_mouse: mode.contains(TermMode::SGR_MOUSE),
        focus_reporting: mode.contains(TermMode::FOCUS_IN_OUT),
        kitty_keyboard_flags: kitty,
        conpty_mouse_recovery,
    }
}

fn trim_line(line: &mut String) {
    while line.ends_with(' ') {
        line.pop();
    }
}
