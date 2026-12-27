//! Finds the default shell.

#[cfg(windows)]
use std::env;
use std::ffi::OsString;

use dustterm_application::{AppResult, preferences::DefaultLocalShellProvider};
use dustterm_domain::sessions::LocalSessionTarget;
#[cfg(unix)]
use portable_pty::CommandBuilder;

#[cfg(not(windows))]
use dustterm_application::AppError;
#[cfg(unix)]
use std::path::Path;

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemDefaultLocalShellProvider;

impl SystemDefaultLocalShellProvider {
    pub const fn new() -> Self {
        Self
    }
}

impl DefaultLocalShellProvider for SystemDefaultLocalShellProvider {
    fn resolve_default(&self) -> AppResult<LocalSessionTarget> {
        #[cfg(windows)]
        let (program, args) = windows_shell();

        #[cfg(unix)]
        let (program, args) = unix_shell()?;

        #[cfg(not(any(windows, unix)))]
        return Err(AppError::unsupported("This platform has no default local shell adapter"));

        #[cfg(windows)]
        let environment: std::collections::BTreeMap<OsString, OsString> = Default::default();

        #[cfg(unix)]
        let mut environment: std::collections::BTreeMap<OsString, OsString> = Default::default();

        #[cfg(unix)]
        environment.insert(OsString::from("SHELL"), program.clone());

        #[cfg(any(windows, unix))]
        Ok(LocalSessionTarget {
            program,
            args,
            working_directory: None,
            environment,
        })
    }
}

#[cfg(windows)]
fn windows_shell() -> (OsString, Vec<OsString>) {
    let system_root = env::var_os("SystemRoot").map(std::path::PathBuf::from);
    let system_powershell = system_root.map(|root| {
        root.join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe")
    });
    let program = system_powershell
        .filter(|path| path.is_file())
        .map(|path| path.into_os_string())
        .unwrap_or_else(|| OsString::from("powershell.exe"));
    (program, vec![OsString::from("-NoLogo")])
}

#[cfg(unix)]
fn unix_shell() -> AppResult<(OsString, Vec<OsString>)> {
    let mut builder = CommandBuilder::new_default_prog();
    let selected = builder.get_shell();
    if usable_unix_shell(&selected) {
        let arguments = default_unix_shell_arguments(&selected, cfg!(target_os = "macos"));
        return Ok((OsString::from(selected), arguments));
    }

    builder.env_remove("SHELL");
    let account_shell = builder.get_shell();
    if usable_unix_shell(&account_shell) {
        let arguments = default_unix_shell_arguments(&account_shell, cfg!(target_os = "macos"));
        return Ok((OsString::from(account_shell), arguments));
    }
    Err(AppError::unsupported("No usable local shell was found"))
}

#[cfg(any(unix, test))]
fn default_unix_shell_arguments(shell: &str, is_macos: bool) -> Vec<OsString> {
    if !is_macos {
        return Vec::new();
    }
    let name = std::path::Path::new(shell)
        .file_name()
        .and_then(|segment| segment.to_str())
        .map(str::to_ascii_lowercase);
    match name.as_deref() {
        Some("zsh" | "fish") => vec![OsString::from("-l")],
        _ => Vec::new(),
    }
}

#[cfg(unix)]
fn usable_unix_shell(shell: &str) -> bool {
    let path = Path::new(shell);
    path.is_absolute() && path.is_file()
}

#[cfg(test)]
#[path = "../../tests/unit/default_shell.rs"]
mod tests;
