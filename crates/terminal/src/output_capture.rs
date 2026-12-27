//! Text between OSC 133 marks, with limits.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;

use vte::{Parser, Perform};

use crate::shell_integration::ShellIntegrationMarker;

pub const TRANSCRIPT_BLOCK_LIMIT: usize = 128;

pub const TRANSCRIPT_BLOCK_BYTES_LIMIT: usize = 256 * 1024;

pub const TRANSCRIPT_SESSION_BYTES_LIMIT: usize = 2 * 1024 * 1024;

const TRANSCRIPT_INPUT_BYTES_LIMIT: usize = TRANSCRIPT_BLOCK_BYTES_LIMIT + 512;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TranscriptCaptureId(u64);

impl TranscriptCaptureId {
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptIncompleteReason {
    Superseded,
    Closed,
    Disconnected,
    Reconnected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalTranscriptState {
    Capturing,
    Complete { exit_code: Option<i32> },
    Incomplete(TranscriptIncompleteReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TranscriptUnavailableReason {
    Evicted,
    UnknownCapture,
}

impl fmt::Display for TranscriptUnavailableReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Evicted => formatter.write_str("The terminal transcript exceeded its retention budget"),
            Self::UnknownCapture => formatter.write_str("The terminal transcript ID does not belong to the current engine"),
        }
    }
}

impl std::error::Error for TranscriptUnavailableReason {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalTranscriptSnapshot {
    pub capture_id: TranscriptCaptureId,
    pub revision: u64,
    pub state: TerminalTranscriptState,
    pub text: Arc<str>,
    pub captured_bytes: usize,
    pub returned_bytes: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalOutputEvent {
    ShellMarker {
        marker: ShellIntegrationMarker,
        capture_id: Option<TranscriptCaptureId>,
    },
    TranscriptChanged {
        capture_id: TranscriptCaptureId,
        revision: u64,
    },
    TranscriptEvicted {
        capture_id: TranscriptCaptureId,
    },
}

struct TranscriptRecord {
    id: TranscriptCaptureId,
    revision: u64,
    state: TerminalTranscriptState,
    text: String,
    input_bytes: usize,
    truncated: bool,
}

struct ActiveTranscript {
    id: TranscriptCaptureId,
    parser: Parser,
    pending_carriage_return: bool,
}

pub(crate) struct OutputCapture {
    records: VecDeque<TranscriptRecord>,
    active: Option<ActiveTranscript>,
    next_id: u64,
    retained_text_bytes: usize,
}

impl Default for OutputCapture {
    fn default() -> Self {
        Self {
            records: VecDeque::new(),
            active: None,
            next_id: 1,
            retained_text_bytes: 0,
        }
    }
}

impl OutputCapture {
    pub(crate) fn start(&mut self) -> (TranscriptCaptureId, Vec<TerminalOutputEvent>) {
        let mut events = Vec::new();
        events.extend(self.invalidate_active(TranscriptIncompleteReason::Superseded));

        while self.records.len() >= TRANSCRIPT_BLOCK_LIMIT {
            let Some(id) = self.evict_oldest_completed() else {
                break;
            };
            events.push(TerminalOutputEvent::TranscriptEvicted { capture_id: id });
        }

        let id = TranscriptCaptureId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.records.push_back(TranscriptRecord {
            id,
            revision: 0,
            state: TerminalTranscriptState::Capturing,
            text: String::new(),
            input_bytes: 0,
            truncated: false,
        });
        self.active = Some(ActiveTranscript {
            id,
            parser: Parser::new(),
            pending_carriage_return: false,
        });
        (id, events)
    }

    pub(crate) fn active_id(&self) -> Option<TranscriptCaptureId> {
        self.active.as_ref().map(|active| active.id)
    }

    pub(crate) fn advance(&mut self, bytes: &[u8]) -> Vec<TerminalOutputEvent> {
        let Some(active_id) = self.active.as_ref().map(|active| active.id) else {
            return Vec::new();
        };
        let Some((input_remaining, text_remaining)) = self
            .records
            .iter_mut()
            .find(|record| record.id == active_id)
            .map(|record| {
                let input_remaining =
                    TRANSCRIPT_INPUT_BYTES_LIMIT.saturating_sub(record.input_bytes);
                let text_remaining = TRANSCRIPT_BLOCK_BYTES_LIMIT.saturating_sub(record.text.len());
                (input_remaining, text_remaining)
            })
        else {
            self.active = None;
            return Vec::new();
        };

        let input_length = bytes.len().min(input_remaining);
        let accepted = &bytes[..input_length];
        if let Some(record) = self
            .records
            .iter_mut()
            .find(|record| record.id == active_id)
        {
            record.input_bytes = record.input_bytes.saturating_add(input_length);
        }

        let active = match self.active.as_mut() {
            Some(active) => active,
            None => return Vec::new(),
        };
        let mut collector = PlainTextCollector::new(text_remaining, active.pending_carriage_return);
        active.parser.advance(&mut collector, accepted);
        active.pending_carriage_return = collector.pending_carriage_return;

        let parsed_text = collector.text;
        let collector_truncated = collector.truncated;
        let mut events = self.append_text(active_id, &parsed_text);
        if (input_length < bytes.len() || collector_truncated)
            && let Some(event) = self.mark_truncated(active_id)
        {
            events.push(event);
        }
        events
    }

    pub(crate) fn finish(&mut self, exit_code: Option<i32>) -> Vec<TerminalOutputEvent> {
        let Some(active) = self.active.take() else {
            return Vec::new();
        };
        let mut events =
            self.flush_pending_carriage_return(active.id, active.pending_carriage_return);
        if let Some(record) = self
            .records
            .iter_mut()
            .find(|record| record.id == active.id)
        {
            record.state = TerminalTranscriptState::Complete { exit_code };
            record.revision = record.revision.wrapping_add(1);
            events.push(TerminalOutputEvent::TranscriptChanged {
                capture_id: active.id,
                revision: record.revision,
            });
        }
        events
    }

    pub(crate) fn invalidate_active(
        &mut self,
        reason: TranscriptIncompleteReason,
    ) -> Vec<TerminalOutputEvent> {
        let Some(active) = self.active.take() else {
            return Vec::new();
        };
        let mut events =
            self.flush_pending_carriage_return(active.id, active.pending_carriage_return);
        let Some(record) = self
            .records
            .iter_mut()
            .find(|record| record.id == active.id)
        else {
            return events;
        };
        record.state = TerminalTranscriptState::Incomplete(reason);
        record.revision = record.revision.wrapping_add(1);
        events.push(TerminalOutputEvent::TranscriptChanged {
            capture_id: active.id,
            revision: record.revision,
        });
        events
    }

    pub(crate) fn snapshot(
        &self,
        id: TranscriptCaptureId,
        max_bytes: usize,
    ) -> Result<TerminalTranscriptSnapshot, TranscriptUnavailableReason> {
        let record = self.records.iter().find(|record| record.id == id).ok_or(
            if id.0 != 0 && id.0 < self.next_id {
                TranscriptUnavailableReason::Evicted
            } else {
                TranscriptUnavailableReason::UnknownCapture
            },
        )?;
        let mut returned_bytes = record.text.len().min(max_bytes);
        while !record.text.is_char_boundary(returned_bytes) {
            returned_bytes = returned_bytes.saturating_sub(1);
        }
        Ok(TerminalTranscriptSnapshot {
            capture_id: id,
            revision: record.revision,
            state: record.state,
            text: Arc::from(&record.text[..returned_bytes]),
            captured_bytes: record.text.len(),
            returned_bytes,
            truncated: record.truncated || returned_bytes < record.text.len(),
        })
    }

    fn append_text(&mut self, id: TranscriptCaptureId, text: &str) -> Vec<TerminalOutputEvent> {
        if text.is_empty() {
            return Vec::new();
        }
        let mut events = Vec::new();
        while self.retained_text_bytes.saturating_add(text.len()) > TRANSCRIPT_SESSION_BYTES_LIMIT {
            let Some(evicted) = self.evict_oldest_completed_except(id) else {
                break;
            };
            events.push(TerminalOutputEvent::TranscriptEvicted {
                capture_id: evicted,
            });
        }

        let session_remaining =
            TRANSCRIPT_SESSION_BYTES_LIMIT.saturating_sub(self.retained_text_bytes);
        let accepted_limit = text.len().min(session_remaining);
        let mut accepted_length = accepted_limit;
        while !text.is_char_boundary(accepted_length) {
            accepted_length = accepted_length.saturating_sub(1);
        }

        if let Some(record) = self.records.iter_mut().find(|record| record.id == id) {
            let block_remaining = TRANSCRIPT_BLOCK_BYTES_LIMIT.saturating_sub(record.text.len());
            let mut block_length = accepted_length.min(block_remaining);
            while !text.is_char_boundary(block_length) {
                block_length = block_length.saturating_sub(1);
            }
            if block_length > 0 {
                record.text.push_str(&text[..block_length]);
                self.retained_text_bytes = self.retained_text_bytes.saturating_add(block_length);
                record.revision = record.revision.wrapping_add(1);
                events.push(TerminalOutputEvent::TranscriptChanged {
                    capture_id: id,
                    revision: record.revision,
                });
            }
            if block_length < text.len() && !record.truncated {
                record.truncated = true;
                record.revision = record.revision.wrapping_add(1);
                events.push(TerminalOutputEvent::TranscriptChanged {
                    capture_id: id,
                    revision: record.revision,
                });
            }
        }
        events
    }

    fn flush_pending_carriage_return(
        &mut self,
        id: TranscriptCaptureId,
        pending: bool,
    ) -> Vec<TerminalOutputEvent> {
        if !pending {
            return Vec::new();
        }
        self.append_text(id, "\n")
    }

    fn mark_truncated(&mut self, id: TranscriptCaptureId) -> Option<TerminalOutputEvent> {
        let record = self.records.iter_mut().find(|record| record.id == id)?;
        if record.truncated {
            return None;
        }
        record.truncated = true;
        record.revision = record.revision.wrapping_add(1);
        Some(TerminalOutputEvent::TranscriptChanged {
            capture_id: id,
            revision: record.revision,
        })
    }

    fn evict_oldest_completed(&mut self) -> Option<TranscriptCaptureId> {
        self.evict_oldest_completed_except(TranscriptCaptureId(0))
    }

    fn evict_oldest_completed_except(
        &mut self,
        protected_id: TranscriptCaptureId,
    ) -> Option<TranscriptCaptureId> {
        let index = self.records.iter().position(|record| {
            record.id != protected_id && !matches!(record.state, TerminalTranscriptState::Capturing)
        })?;
        let record = self.records.remove(index)?;
        self.retained_text_bytes = self.retained_text_bytes.saturating_sub(record.text.len());
        Some(record.id)
    }
}

struct PlainTextCollector {
    text: String,
    remaining_bytes: usize,
    truncated: bool,
    pending_carriage_return: bool,
}

impl PlainTextCollector {
    fn new(remaining_bytes: usize, pending_carriage_return: bool) -> Self {
        Self {
            text: String::new(),
            remaining_bytes,
            truncated: false,
            pending_carriage_return,
        }
    }

    fn push_char(&mut self, character: char) {
        let bytes = character.len_utf8();
        if bytes > self.remaining_bytes {
            self.truncated = true;
            return;
        }
        self.text.push(character);
        self.remaining_bytes -= bytes;
    }

    fn flush_carriage_return(&mut self) {
        if self.pending_carriage_return {
            self.push_char('\n');
            self.pending_carriage_return = false;
        }
    }
}

impl Perform for PlainTextCollector {
    fn print(&mut self, character: char) {
        if self.pending_carriage_return {
            if character == '\n' {
                self.push_char('\n');
                self.pending_carriage_return = false;
                return;
            }
            self.flush_carriage_return();
        }
        if character == '\r' {
            self.pending_carriage_return = true;
        } else {
            self.push_char(character);
        }
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\r' => {
                self.pending_carriage_return = true;
            }
            b'\n' => {
                self.pending_carriage_return = false;
                self.push_char('\n');
            }
            b'\t' => {
                self.flush_carriage_return();
                self.push_char('\t');
            }
            _ => self.flush_carriage_return(),
        }
    }
}
