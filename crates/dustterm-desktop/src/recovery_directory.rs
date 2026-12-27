//! The "Open data folder" action of the recovery window.

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use dustterm_application::preferences::InterfaceLanguage;

use crate::recovery_support::{is_plain_directory, normalized_active_root};
use crate::recovery_text::localized_recovery_text;

/// Keeps the English text; the language is chosen when it is shown.
#[derive(Clone, Debug)]
pub(crate) struct RecoveryOpenError {
    en_us: String,
}

impl RecoveryOpenError {
    /// Maps a known error to its text on screen; unknown errors get the general hint.
    pub(crate) fn from_message(message: String) -> Self {
        let en_us = match message.as_str() {
            "Neither the data folder nor its parent folder is available" => {
                "Neither the data folder nor its parent folder is available."
            }
            "The data folder does not exist or is not a regular directory" => {
                "The data folder does not exist or is not a regular directory."
            }
            "Could not start the system file manager" => "Could not start the system file manager.",
            "The absolute path of the data root could not be resolved" => {
                "Could not resolve the current data folder's absolute path."
            }
            "Could not open the main Dustterm window; try again." => {
                "Could not open the Dustterm Workbench window. Please retry."
            }
            _ => "The folder could not be opened. Check the path and try again.",
        }
        .to_owned();
        Self { en_us }
    }

    pub fn localized(&self) -> String {
        self.localized_with(None)
    }

    pub fn localized_with(&self, language: Option<InterfaceLanguage>) -> String {
        localized_recovery_text(&self.en_us, language)
    }
}

pub(crate) fn open_directory_in_background(
    runtime: &tokio::runtime::Handle,
    active_root: PathBuf,
) -> tokio::task::JoinHandle<Result<(), RecoveryOpenError>> {
    runtime.spawn_blocking(move || open_directory(&active_root))
}

fn open_directory(active_root: &Path) -> Result<(), RecoveryOpenError> {
    let active_root = normalized_active_root(active_root).map_err(RecoveryOpenError::from_message)?;
    let active_root = active_root.as_path();
    let candidate = if is_plain_directory(active_root) {
        active_root.to_path_buf()
    } else if let Some(parent) = active_root.parent()
        && is_plain_directory(parent)
    {
        parent.to_path_buf()
    } else {
        return Err(RecoveryOpenError::from_message(
            "Neither the data folder nor its parent folder is available".to_owned(),
        ));
    };
    if !is_plain_directory(&candidate) {
        return Err(RecoveryOpenError::from_message(
            "The data folder does not exist or is not a regular directory".to_owned(),
        ));
    }
    #[cfg(target_os = "windows")]
    let mut command = Command::new("explorer.exe");
    #[cfg(target_os = "macos")]
    let mut command = Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = Command::new("xdg-open");
    #[cfg(not(any(unix, target_os = "windows")))]
    let mut command = Command::new("xdg-open");
    command
        .arg(&candidate)
        .spawn()
        .map(|_| ())
        .map_err(|_| RecoveryOpenError::from_message("Could not start the system file manager".to_owned()))
}
