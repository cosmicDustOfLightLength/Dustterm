
use std::{error::Error, io};

use dustterm_application::{AppError, PublicErrorCode};

use super::local_spawn_failure;

fn assert_infrastructure_source(
    error: AppError,
    expected_message: &str,
    expected_kind: io::ErrorKind,
) {
    assert_eq!(error.public_code(), PublicErrorCode::Infrastructure);
    assert_eq!(error.public_message(), expected_message);
    let source = Error::source(&error).unwrap();
    assert_eq!(
        source
            .downcast_ref::<io::Error>()
            .unwrap()
            .kind(),
        expected_kind
    );
}

#[test]
fn missing_known_container_cli_uses_safe_install_guidance() {
    assert_infrastructure_source(
        local_spawn_failure("docker", false, io::Error::from(io::ErrorKind::NotFound)),
        "Could not find or start the local Docker CLI (docker); make sure it is installed and in PATH",
        io::ErrorKind::NotFound,
    );
    assert_infrastructure_source(
        local_spawn_failure("podman", false, io::Error::from(io::ErrorKind::NotFound)),
        "Could not find or start the local Podman CLI (podman); make sure it is installed and in PATH",
        io::ErrorKind::NotFound,
    );
}

#[test]
fn known_container_cli_permission_denied_is_actionable_without_path_details() {
    assert_infrastructure_source(
        local_spawn_failure(
            "docker",
            false,
            io::Error::from(io::ErrorKind::PermissionDenied),
        ),
        "Starting the local Docker CLI (docker) was denied; check its execute permission or the system security policy",
        io::ErrorKind::PermissionDenied,
    );
    assert_infrastructure_source(
        local_spawn_failure(
            "podman",
            false,
            io::Error::from(io::ErrorKind::PermissionDenied),
        ),
        "Starting the local Podman CLI (podman) was denied; check its execute permission or the system security policy",
        io::ErrorKind::PermissionDenied,
    );
}

#[test]
fn ambiguous_spawn_errors_keep_generic_message() {
    let generic = "Starting the local operations command failed";
    for kind in [io::ErrorKind::NotFound, io::ErrorKind::PermissionDenied] {
        assert_infrastructure_source(
            local_spawn_failure("docker", true, io::Error::from(kind)),
            generic,
            kind,
        );
        assert_infrastructure_source(
            local_spawn_failure("podman", true, io::Error::from(kind)),
            generic,
            kind,
        );
    }
    assert_infrastructure_source(
        local_spawn_failure(
            "C:\\private\\docker.exe",
            false,
            io::Error::from(io::ErrorKind::NotFound),
        ),
        generic,
        io::ErrorKind::NotFound,
    );
    assert_infrastructure_source(
        local_spawn_failure(
            "other-tool",
            false,
            io::Error::from(io::ErrorKind::NotFound),
        ),
        generic,
        io::ErrorKind::NotFound,
    );
    assert_infrastructure_source(
        local_spawn_failure("docker", false, io::Error::from(io::ErrorKind::Other)),
        generic,
        io::ErrorKind::Other,
    );
}
