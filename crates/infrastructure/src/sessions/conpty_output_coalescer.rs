//! Joins split redraws of ConPTY, remote PowerShell and Bash. Normal output is passed on at once;
//! it waits only while the cursor is hidden or Bash has just cleared the prompt.

use super::editing_runtime::BashProbeGate;
use dustterm_application::sessions::{SessionTransport, TerminalResizeCapability};
use dustterm_domain::{connections::RemoteShellDialect, sessions::SessionTarget};
use dustterm_terminal::{
    cursor_visibility::CursorVisibilityTracker,
    shell_editing::{FilteredShellEditingOutput, ShellEditingFrameFilter},
};
use std::{io, pin::Pin, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

pub(super) const CURSOR_HOLD_DEADLINE: Duration = Duration::from_millis(32);

pub(super) const BASH_REDRAW_HOLD_DEADLINE: Duration = Duration::from_millis(32);

const BASH_REDRAW_ERASE: &[u8] = b"\r\x1b[K";

const PROMPT_BOUNDARY_PREFIX: &[u8] = b"\x1b]133;B";

pub(super) fn enabled(target: &SessionTarget, transport: &SessionTransport) -> bool {
    transport.control.terminal_resize_capability() == TerminalResizeCapability::WindowsConPty
        || (matches!(target, SessionTarget::Ssh(_))
            && transport.shell_dialect == RemoteShellDialect::PowerShell)
}

pub(super) enum ReaderEvent {
    Data(FilteredShellEditingOutput),
    End,
    Failed(io::Error),
    Cancelled,
}

pub(super) struct SessionOutputReader {
    reader: Pin<Box<dyn AsyncRead + Send + 'static>>,
    cancellation: CancellationToken,
    filter: ShellEditingFrameFilter,
    tracker: Option<CursorVisibilityTracker>,
    bash_probe: Option<BashProbeGate>,
    erase: EraseScanner,
    terminated: Option<ReaderEvent>,
}

impl SessionOutputReader {
    pub(super) fn new(
        reader: Pin<Box<dyn AsyncRead + Send + 'static>>,
        cancellation: CancellationToken,
        coalesce_cursor: bool,
    ) -> Self {
        Self {
            reader,
            cancellation,
            filter: ShellEditingFrameFilter::default(),
            tracker: coalesce_cursor.then(CursorVisibilityTracker::default),
            bash_probe: None,
            erase: EraseScanner::default(),
            terminated: None,
        }
    }

    pub(super) fn with_bash_probe(mut self, gate: Option<BashProbeGate>) -> Self {
        self.bash_probe = gate;
        self
    }

    pub(super) fn finish(&mut self) -> Vec<u8> {
        self.filter.finish()
    }

    pub(super) fn disable_coalescing(&mut self) {
        self.tracker = None;
        self.bash_probe = None;
    }

    pub(super) async fn read(&mut self, buffer: &mut [u8]) -> ReaderEvent {
        let mut output = FilteredShellEditingOutput {
            visible: Vec::new(),
            frames: Vec::new(),
            overflowed: false,
        };
        if let Some(event) = self.terminated.take() {
            return event;
        }
        let mut filled = 0;
        let mut cursor_deadline: Option<Instant> = None;
        let mut bash_hold: Option<BashRedrawHold> = None;
        loop {
            let deadline = match (
                cursor_deadline,
                bash_hold.as_ref().map(|hold| hold.deadline),
            ) {
                (Some(cursor), Some(bash)) => Some(cursor.min(bash)),
                (cursor, bash) => cursor.or(bash),
            };
            let hold = async move {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            };
            let terminal_event = tokio::select! {
                biased;
                _ = self.cancellation.cancelled() => ReaderEvent::Cancelled,
                _ = hold => return ReaderEvent::Data(output),
                result = self.reader.read(&mut buffer[filled..]) => match result {
                    Ok(0) => ReaderEvent::End,
                    Err(error) => ReaderEvent::Failed(error),
                    Ok(read) => {
                        let visible_start = output.visible.len();
                        output.visible.reserve(read);
                        let raw = &buffer[filled..filled + read];
                        self.filter.advance_into(raw, &mut output);
                        filled += read;
                        let visible = &output.visible[visible_start..];
                        let cursor_change = self
                            .tracker
                            .as_mut()
                            .map(|tracker| tracker.advance(visible));
                        let cursor_should_hold = cursor_change.is_some_and(|change| {
                            change.newly_hidden || (cursor_deadline.is_some() && !change.after_visible)
                        });
                        match cursor_change {
                            Some(change) if change.after_visible => cursor_deadline = None,
                            Some(change) if change.newly_hidden => {
                                cursor_deadline
                                    .get_or_insert_with(|| Instant::now() + CURSOR_HOLD_DEADLINE);
                            }
                            _ => {}
                        }
                        let mut boundary = false;
                        if let Some(hold) = bash_hold.as_mut() {
                            boundary = hold.boundary.scan(visible);
                        } else if self.bash_probe.as_ref().is_some_and(BashProbeGate::in_flight) {
                            if let Some(end) = self.erase.scan(visible) {
                                let mut scanner = PromptBoundaryScanner::default();
                                boundary = scanner.scan(&visible[end..]);
                                bash_hold = Some(BashRedrawHold {
                                    deadline: Instant::now() + BASH_REDRAW_HOLD_DEADLINE,
                                    boundary: scanner,
                                });
                            }
                        } else {
                            self.erase.reset();
                        }
                        if boundary {
                            bash_hold = None;
                        }
                        let has_room = filled < buffer.len();
                        if has_room && (cursor_should_hold || bash_hold.is_some()) {
                            continue;
                        }
                        return ReaderEvent::Data(output);
                    }
                },
            };
            if filled == 0 {
                return terminal_event;
            }
            self.terminated = Some(terminal_event);
            return ReaderEvent::Data(output);
        }
    }
}

struct BashRedrawHold {
    deadline: Instant,
    boundary: PromptBoundaryScanner,
}

#[derive(Default)]
struct EraseScanner {
    matched: usize,
}

impl EraseScanner {
    fn scan(&mut self, bytes: &[u8]) -> Option<usize> {
        let start = if self.matched == 0 {
            bytes
                .iter()
                .position(|&byte| byte == BASH_REDRAW_ERASE[0])?
        } else {
            0
        };
        for (index, &byte) in bytes.iter().enumerate().skip(start) {
            if byte == BASH_REDRAW_ERASE[self.matched] {
                self.matched += 1;
                if self.matched == BASH_REDRAW_ERASE.len() {
                    self.matched = 0;
                    return Some(index + 1);
                }
            } else {
                self.matched = if byte == BASH_REDRAW_ERASE[0] { 1 } else { 0 };
            }
        }
        None
    }

    fn reset(&mut self) {
        self.matched = 0;
    }
}

#[derive(Default)]
struct PromptBoundaryScanner {
    phase: BoundaryPhase,
}

#[derive(Clone, Copy)]
enum BoundaryPhase {
    Prefix(usize),
    Terminator,
    Escape,
}

impl Default for BoundaryPhase {
    fn default() -> Self {
        Self::Prefix(0)
    }
}

impl PromptBoundaryScanner {
    fn scan(&mut self, bytes: &[u8]) -> bool {
        for &byte in bytes {
            self.phase = match self.phase {
                BoundaryPhase::Prefix(index) if byte == PROMPT_BOUNDARY_PREFIX[index] => {
                    let next = index + 1;
                    if next == PROMPT_BOUNDARY_PREFIX.len() {
                        BoundaryPhase::Terminator
                    } else {
                        BoundaryPhase::Prefix(next)
                    }
                }
                BoundaryPhase::Terminator if byte == b'\x07' => return true,
                BoundaryPhase::Terminator if byte == b'\x1b' => BoundaryPhase::Escape,
                BoundaryPhase::Escape if byte == b'\\' => return true,
                BoundaryPhase::Escape if byte == b'\x1b' => BoundaryPhase::Escape,
                _ => restart_boundary(byte),
            };
        }
        false
    }
}

fn restart_boundary(byte: u8) -> BoundaryPhase {
    if byte == PROMPT_BOUNDARY_PREFIX[0] {
        BoundaryPhase::Prefix(1)
    } else {
        BoundaryPhase::Prefix(0)
    }
}
