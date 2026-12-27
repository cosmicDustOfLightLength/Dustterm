//! Restores the normal environment for terminals started from an AppImage. Its AppRun changes PATH,
//! LD_LIBRARY_PATH and Python variables, which would break programs of the system.

use std::ffi::{OsStr, OsString};
use std::path::Path;

const APPIMAGE_PATH_LIST_VARIABLES: &[&str] = &[
    "PATH",
    "LD_LIBRARY_PATH",
    "PYTHONPATH",
    "XDG_DATA_DIRS",
    "PERLLIB",
    "GSETTINGS_SCHEMA_DIR",
    "QT_PLUGIN_PATH",
    "GST_PLUGIN_SYSTEM_PATH",
    "GST_PLUGIN_SYSTEM_PATH_1_0",
];

#[cfg(any(target_os = "linux", test))]
pub(crate) fn appdir_from_executable(executable: &Path) -> Option<std::path::PathBuf> {
    let bin_dir = executable.parent()?;
    if bin_dir.file_name() != Some(OsStr::new("bin")) {
        return None;
    }
    let usr_dir = bin_dir.parent()?;
    if usr_dir.file_name() != Some(OsStr::new("usr")) {
        return None;
    }
    let appdir = usr_dir.parent()?;
    if appdir.parent().is_none() || !appdir.join("AppRun").is_file() {
        return None;
    }
    Some(appdir.to_path_buf())
}

fn restore_path_list(value: &OsStr, appdir: &Path) -> Option<OsString> {
    let mut removed = false;
    let mut retained = Vec::new();
    for component in std::env::split_paths(value) {
        if component.starts_with(appdir) {
            removed = true;
        } else {
            retained.push(component);
        }
    }
    if !removed {
        return Some(value.to_os_string());
    }
    if retained.is_empty()
        || retained
            .iter()
            .all(|component| component.as_os_str().is_empty())
    {
        return None;
    }
    match std::env::join_paths(retained) {
        Ok(joined) => Some(joined),
        Err(_) => Some(value.to_os_string()),
    }
}

pub(crate) fn restore_host_environment(command: &mut portable_pty::CommandBuilder, appdir: &Path) {
    let changes = host_environment_changes(appdir, |name| {
        command.get_env(name).map(OsStr::to_os_string)
    });
    for (name, value) in changes {
        match value {
            Some(restored) => command.env(name, restored),
            None => command.env_remove(name),
        }
    }
}

fn host_environment_changes(
    appdir: &Path,
    mut get: impl FnMut(&str) -> Option<OsString>,
) -> Vec<(&'static str, Option<OsString>)> {
    let mut changes = Vec::new();
    for &name in APPIMAGE_PATH_LIST_VARIABLES {
        if let Some(value) = get(name) {
            let restored = restore_path_list(&value, appdir);
            if restored.as_deref() != Some(value.as_os_str()) {
                changes.push((name, restored));
            }
        }
    }
    if get("PYTHONHOME").is_some_and(|value| Path::new(&value) == appdir.join("usr")) {
        changes.push(("PYTHONHOME", None));
    }
    changes
}

