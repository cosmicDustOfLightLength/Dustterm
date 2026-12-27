//! Turns clipboard contents into text for the terminal. Only file paths are quoted, for the shell
//! that runs in the session.

use gpui_kit::{ClipboardEntry, ClipboardItem};
use dustterm_domain::connections::RemoteShellDialect;

use crate::shell_arguments::quote_shell_argument;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TerminalClipboardError {
    UnknownShellDialect,
    NonUnicodePath,
    ControlCharacterInPath,
}

impl TerminalClipboardError {
    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::UnknownShellDialect => "The current terminal's shell type is unknown; file paths cannot be pasted safely",
            Self::NonUnicodePath => "A file path in the clipboard is not valid Unicode; nothing was pasted",
            Self::ControlCharacterInPath => "A file path in the clipboard contains terminal control characters; nothing was pasted",
        }
    }
}

pub(crate) fn requires_shell_dialect(item: &ClipboardItem) -> bool {
    let has_text = item
        .entries
        .iter()
        .any(|entry| matches!(entry, ClipboardEntry::String(value) if !value.text.is_empty()));
    if has_text {
        return false;
    }

    item.entries
        .iter()
        .any(|entry| matches!(entry, ClipboardEntry::ExternalPaths(paths) if !paths.0.is_empty()))
}

pub(crate) fn terminal_paste_text(
    item: &ClipboardItem,
    dialect: RemoteShellDialect,
) -> Result<Option<String>, TerminalClipboardError> {
    let mut text = String::new();
    for entry in &item.entries {
        if let ClipboardEntry::String(value) = entry {
            text.push_str(&value.text);
        }
    }
    if !text.is_empty() {
        return Ok(Some(text));
    }

    let mut quoted_paths = Vec::new();
    for entry in &item.entries {
        let ClipboardEntry::ExternalPaths(paths) = entry else {
            continue;
        };
        for path in &paths.0 {
            let path = path
                .to_str()
                .ok_or(TerminalClipboardError::NonUnicodePath)?;
            if path.chars().any(|character| character.is_control()) {
                return Err(TerminalClipboardError::ControlCharacterInPath);
            }
            quoted_paths.push(
                quote_shell_argument(path, dialect)
                    .ok_or(TerminalClipboardError::UnknownShellDialect)?,
            );
        }
    }

    if quoted_paths.is_empty() {
        Ok(None)
    } else {
        Ok(Some(quoted_paths.join(" ")))
    }
}

#[cfg(test)]
#[path = "../tests/unit/terminal_clipboard.rs"]
mod tests;
