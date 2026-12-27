//! Files dropped on the terminal: session and shell quoting.

#[path = "../terminal_clipboard.rs"]
mod terminal_clipboard;

use std::sync::Arc;

use gpui_kit::{App, ClipboardEntry, ClipboardItem, Entity, ExternalPaths, Window};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::connections::RemoteShellDialect;
use dustterm_terminal::input::TerminalInputEvent;

use crate::root::pane_input::PaneTerminalInputHandler;

pub(crate) type RemoteFileDropCallback =
    Arc<dyn Fn(&ExternalPaths, &UiSessionBinding, &mut Window, &mut App) + 'static>;

#[allow(dead_code)]
pub(crate) enum ExternalFileDropHandler {
    Local(RemoteShellDialect),
    Remote(RemoteFileDropCallback),
}

#[derive(Debug)]
pub(crate) enum ExternalFileDropError {
    Unavailable,
    Clipboard(terminal_clipboard::TerminalClipboardError),
}

impl ExternalFileDropError {
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::Unavailable => "Dropping files into this terminal is not available yet; the path was not written.",
            Self::Clipboard(error) => match error {
                terminal_clipboard::TerminalClipboardError::UnknownShellDialect => error.message(),
                terminal_clipboard::TerminalClipboardError::NonUnicodePath => {
                    "The dropped file path is not valid Unicode; it was not written."
                }
                terminal_clipboard::TerminalClipboardError::ControlCharacterInPath => {
                    "The dropped file path contains terminal control characters; it was not written."
                }
            },
        }
    }
}

pub(crate) fn paste_external_files(
    paths: &ExternalPaths,
    dialect: RemoteShellDialect,
    binding: &UiSessionBinding,
    input_handler: &Entity<PaneTerminalInputHandler>,
    cx: &mut App,
) -> Result<(), ExternalFileDropError> {
    let item = ClipboardItem {
        entries: vec![ClipboardEntry::ExternalPaths(paths.clone())],
    };
    if !terminal_clipboard::requires_shell_dialect(&item) {
        return Ok(());
    }
    let text = terminal_clipboard::terminal_paste_text(&item, dialect)
        .map_err(ExternalFileDropError::Clipboard)?;
    let Some(text) = text else {
        return Ok(());
    };
    let accepted = input_handler.update(cx, |handler, cx| {
        handler.binding() == binding
            && handler.emit_input_event(TerminalInputEvent::Paste(text), cx)
    });
    if accepted {
        Ok(())
    } else {
        Err(ExternalFileDropError::Unavailable)
    }
}
