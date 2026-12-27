
use std::{ffi::OsString, fs, path::PathBuf};

use dustterm_application::{PublicErrorCode, local_shells::LocalShellDiscovery};
use tokio_util::sync::CancellationToken;

use super::*;

#[test]
fn cancelled_discovery_returns_cancelled_error() {
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    let error = SystemLocalShellDiscovery::new()
        .discover(&cancellation)
        .unwrap_err();
    assert_eq!(error.public_code(), PublicErrorCode::Cancelled);
}

#[test]
fn discovered_candidates_are_bounded_and_have_absolute_programs() {
    let candidates = SystemLocalShellDiscovery::new()
        .discover(&CancellationToken::new())
        .unwrap();

    assert!(candidates.len() <= MAX_LOCAL_SHELL_CANDIDATES);
    let mut ids = HashSet::new();
    for candidate in candidates {
        assert!(ids.insert(candidate.id().to_owned()));
        assert!(PathBuf::from(candidate.program()).is_absolute());
        assert!(
            candidate
                .display_name()
                .chars()
                .all(|character| !character.is_control())
        );
    }
}

#[test]
fn executable_file_check_rejects_missing_paths() {
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("missing-shell");
    assert!(!is_executable_file(&missing));

    let executable = directory
        .path()
        .join(if cfg!(windows) { "shell.exe" } else { "shell" });
    fs::write(&executable, b"fixture").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(!is_executable_file(&executable));
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))
            .unwrap();
        assert!(is_executable_file(&executable));
    }
    #[cfg(windows)]
    assert!(is_executable_file(&executable));
}

#[test]
fn shell_candidates_keep_arguments_as_separate_os_strings() {
    let directory = tempfile::tempdir().unwrap();
    let executable = directory
        .path()
        .join(if cfg!(windows) { "shell.exe" } else { "shell" });
    fs::write(&executable, b"fixture").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))
            .unwrap();
    }
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    let args = vec![OsString::from("argument with spaces")];

    push_candidate(
        &mut candidates,
        &mut seen,
        "test-shell",
        "Test Shell",
        executable,
        args.clone(),
        &CancellationToken::new(),
    )
    .unwrap();

    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].args(), args.as_slice());
}

#[test]
fn unix_shell_discovery_prioritizes_zsh_and_login_args_on_macos() {
    let macos_specs = super::unix_shell_specs(true);
    assert_eq!(macos_specs[0].0, "zsh");
    assert_eq!(macos_specs[1].0, "bash");
    assert_eq!(
        super::unix_shell_default_arguments("zsh", true),
        vec![OsString::from("-l")]
    );
    assert_eq!(
        super::unix_shell_default_arguments("fish", true),
        vec![OsString::from("-l")]
    );
    assert!(super::unix_shell_default_arguments("bash", true).is_empty());

    let linux_specs = super::unix_shell_specs(false);
    assert_eq!(linux_specs[0].0, "bash");
    assert!(super::unix_shell_default_arguments("zsh", false).is_empty());
}
