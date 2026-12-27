//! OSC 133 command blocks; text is taken only from input confirmed by the interface.

use std::fmt;
use std::sync::Arc;

use dustterm_domain::commands::NormalizedCommandHistory;
use dustterm_domain::identity::SessionId;
use dustterm_terminal::input::{
    InputModifiers, KeyPhase, TerminalInputEvent, TerminalKey, TerminalKeyAlternates,
};

pub const COMMAND_BLOCK_RETENTION_LIMIT: usize = 128;

pub const MAX_COMMAND_BLOCK_TEXT_BYTES: usize = 32 * 1024;

pub const MAX_COMMAND_BLOCK_OUTPUT_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct CommandBlockId {
    pub session_generation: u64,
    pub prompt_epoch: u64,
    pub ordinal: u64,
}

#[derive(Clone, Eq, PartialEq)]
pub enum CommandBlockText {
    Known(String),
    Unknown(CommandBlockTextUnknownReason),
}

impl fmt::Debug for CommandBlockText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Known(_) => formatter.write_str("Known(<redacted>)"),
            Self::Unknown(reason) => formatter.debug_tuple("Unknown").field(reason).finish(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandBlockTextUnknownReason {
    NotCaptured,
    SensitiveOrUnsafe,
    WriteNotAcknowledged,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandBlockState {
    Running,
    Finished { exit_code: Option<i32> },
    Unknown(CommandBlockUnknownReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandBlockUnknownReason {
    Superseded,
    Disconnected,
    ReaderFailed,
    WriterFailed,
    Closed,
    Reconnected,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandBlock {
    pub id: CommandBlockId,
    pub command: CommandBlockText,
    pub state: CommandBlockState,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandBlockSnapshot {
    pub session_id: SessionId,
    pub session_generation: u64,
    pub revision: u64,
    pub blocks: Vec<CommandBlock>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandBlockOutputIncompleteReason {
    Superseded,
    Closed,
    Disconnected,
    Reconnected,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandBlockOutputState {
    NotCaptured,
    Capturing,
    Complete { exit_code: Option<i32> },
    Incomplete(CommandBlockOutputIncompleteReason),
    Evicted,
}

#[derive(Clone, Eq, PartialEq)]
pub struct CommandBlockOutputText(Arc<str>);

impl CommandBlockOutputText {
    pub fn from_capture(text: Arc<str>) -> Self {
        Self(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CommandBlockOutputText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommandBlockOutputText")
            .field("bytes", &self.0.len())
            .field("text", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct CommandBlockOutputSnapshot {
    pub session_id: SessionId,
    pub block_id: CommandBlockId,
    pub state: CommandBlockOutputState,
    pub capture_revision: Option<u64>,
    pub text: Option<CommandBlockOutputText>,
    pub captured_bytes: usize,
    pub returned_bytes: usize,
    pub truncated: bool,
}

impl fmt::Debug for CommandBlockOutputSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CommandBlockOutputSnapshot")
            .field("session_id", &self.session_id)
            .field("block_id", &self.block_id)
            .field("state", &self.state)
            .field("capture_revision", &self.capture_revision)
            .field("text", &self.text.as_ref().map(|_| "<redacted>"))
            .field("captured_bytes", &self.captured_bytes)
            .field("returned_bytes", &self.returned_bytes)
            .field("truncated", &self.truncated)
            .finish()
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct UiTerminalCommandSubmissionRequest {
    pub input: super::UiTerminalInputRequest,
    pub command: String,
}

impl fmt::Debug for UiTerminalCommandSubmissionRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UiTerminalCommandSubmissionRequest")
            .field("input", &"<redacted>")
            .field("command", &"<redacted>")
            .finish()
    }
}

pub fn classify_command_block_text(command: &str) -> CommandBlockText {
    if command.len() > MAX_COMMAND_BLOCK_TEXT_BYTES || command.chars().any(char::is_control) {
        return CommandBlockText::Unknown(CommandBlockTextUnknownReason::SensitiveOrUnsafe);
    }
    let Ok(normalized) = NormalizedCommandHistory::new(command) else {
        return CommandBlockText::Unknown(CommandBlockTextUnknownReason::SensitiveOrUnsafe);
    };
    if normalized.sensitive_skip_reason().is_some() {
        return CommandBlockText::Unknown(CommandBlockTextUnknownReason::SensitiveOrUnsafe);
    }
    CommandBlockText::Known(normalized.command)
}

pub fn is_plain_command_enter(event: &TerminalInputEvent) -> bool {
    let plain_enter = |key: TerminalKey, phase: KeyPhase, modifiers: InputModifiers| {
        key == TerminalKey::Enter
            && phase == KeyPhase::Press
            && modifiers == InputModifiers::default()
    };
    match event {
        TerminalInputEvent::Key(event) => plain_enter(event.key, event.phase, event.modifiers),
        TerminalInputEvent::KeyWithText {
            event,
            text,
            alternates,
        } => {
            plain_enter(event.key, event.phase, event.modifiers)
                && matches!(text.as_str(), "" | "\r" | "\n")
                && *alternates == TerminalKeyAlternates::default()
        }
        TerminalInputEvent::Text(text) => matches!(text.as_str(), "\r" | "\n" | "\r\n"),
        TerminalInputEvent::Paste(_)
        | TerminalInputEvent::Mouse(_)
        | TerminalInputEvent::Wheel { .. }
        | TerminalInputEvent::Focus(_) => false,
    }
}
