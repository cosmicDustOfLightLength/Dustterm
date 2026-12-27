//! Finds programs for local terminals on Windows.

use std::ffi::OsString;

use portable_pty::CommandBuilder;

pub(super) fn set_command_search_environment(
    command: &mut CommandBuilder,
    path: Option<OsString>,
    pathext: Option<OsString>,
) {
    match path {
        Some(path) => command.env("PATH", path),
        None => command.env_remove("PATH"),
    }
    match pathext {
        Some(pathext) => command.env("PATHEXT", pathext),
        None => command.env_remove("PATHEXT"),
    }
}
