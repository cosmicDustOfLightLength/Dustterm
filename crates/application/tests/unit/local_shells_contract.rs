
use std::{ffi::OsString, path::PathBuf};

use super::*;

#[test]
fn local_shell_candidate_requires_stable_id_and_absolute_program() {
    let candidate = LocalShellCandidate::new(
        "pwsh",
        "PowerShell 7",
        std::env::current_exe()
            .unwrap()
            .into_os_string(),
        vec![OsString::from("-NoLogo")],
    )
    .unwrap();

    assert_eq!(candidate.id(), "pwsh");
    assert_eq!(candidate.display_name(), "PowerShell 7");
    assert!(PathBuf::from(candidate.program()).is_absolute());

    assert!(
        LocalShellCandidate::new(
            "invalid id",
            "Shell",
            std::env::current_exe()
                .unwrap()
                .into_os_string(),
            Vec::new(),
        )
        .is_err()
    );
    assert!(
        LocalShellCandidate::new(
            "relative",
            "Shell",
            PathBuf::from("shell").into_os_string(),
            Vec::new(),
        )
        .is_err()
    );
}
