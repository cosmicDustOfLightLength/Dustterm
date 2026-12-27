//! What the shell's edit buffer allows, with versioned snapshots.

use std::fmt;

use super::{TerminalCommandContextVersion, UiSessionBinding};

pub const SHELL_EDITING_MAX_INPUT_CHARACTERS: usize =
    dustterm_terminal::shell_editing::MAX_SHELL_EDITING_INPUT_CHARACTERS;

pub const SHELL_EDITING_MAX_SUFFIX_BYTES: usize = 4_096;

pub const SHELL_EDITING_INPUT_TOO_LONG_CONTEXT: &str = "The shell input is too long; shorten it to get command suggestions again";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellEditingShell {
    Bash,
    Zsh,
    Fish,
    PowerShell,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellEditingAvailability {
    Pending,
    Available,
    Unavailable(ShellEditingUnavailableReason),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellEditingUnavailableReason {
    Unsupported,
    IntegrationNotObserved,
    KeyBindingConflict,
    PromptNotReady,
    ProbeTimedOut,
    SessionChanged,
}

#[derive(Clone, Eq, PartialEq)]
pub struct ShellEditingSnapshot {
    pub binding: UiSessionBinding,
    pub context: TerminalCommandContextVersion,
    pub revision: u64,
    pub input: String,
    pub cursor: usize,
    pub cwd: Option<String>,
    pub shell: ShellEditingShell,
    pub shell_version: Option<String>,
    pub shell_prediction_visible: Option<bool>,
}

impl ShellEditingSnapshot {
    pub fn cursor_at_end(&self) -> bool {
        self.cursor == self.input.chars().count()
    }
}

impl fmt::Debug for ShellEditingSnapshot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShellEditingSnapshot")
            .field("binding", &self.binding)
            .field("context", &self.context)
            .field("revision", &self.revision)
            .field("input", &"[redacted]")
            .field("cursor", &self.cursor)
            .field("cwd", &self.cwd.as_ref().map(|_| "[redacted]"))
            .field("shell", &self.shell)
            .field("shell_version", &self.shell_version)
            .field("shell_prediction_visible", &self.shell_prediction_visible)
            .finish()
    }
}
