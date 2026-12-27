
use std::ffi::OsStr;

use dustterm_application::preferences::DefaultLocalShellProvider;

use super::*;

#[cfg(unix)]
#[test]
fn unix_default_target_exports_the_selected_shell() {
    let target = SystemDefaultLocalShellProvider::new()
        .resolve_default()
        .unwrap();

    let selected = target.program.to_str().unwrap();
    assert!(usable_unix_shell(selected));
    assert_eq!(
        target.environment.get(OsStr::new("SHELL")),
        Some(&target.program)
    );
}

#[cfg(unix)]
#[test]
fn unix_shell_validation_rejects_relative_path_and_directory() {
    let directory = tempfile::tempdir().unwrap();
    let directory_path = directory.path().to_str().unwrap();

    assert!(!usable_unix_shell("bin/sh"));
    assert!(!usable_unix_shell(directory_path));
}

#[cfg(windows)]
#[test]
fn windows_default_target_does_not_define_unix_shell() {
    let target = SystemDefaultLocalShellProvider::new()
        .resolve_default()
        .unwrap();

    assert!(!target.environment.contains_key(OsStr::new("SHELL")));
}

#[test]
fn macos_default_shell_enables_login_mode_for_zsh_and_fish_only() {
    assert_eq!(
        default_unix_shell_arguments("/bin/zsh", true),
        vec![OsString::from("-l")]
    );
    assert_eq!(
        default_unix_shell_arguments("/opt/homebrew/bin/fish", true),
        vec![OsString::from("-l")]
    );
    assert!(default_unix_shell_arguments("/bin/bash", true).is_empty());
    assert!(default_unix_shell_arguments("/bin/zsh", false).is_empty());
}
