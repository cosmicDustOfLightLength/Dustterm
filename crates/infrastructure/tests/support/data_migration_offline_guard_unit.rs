
use super::{
    ProbeStatus, classify_linux_name_owner, classify_macos_socket_error, enforce_probe_status,
};

#[test]
fn probe_status_maps_to_closed_migration_outcomes() {
    assert!(enforce_probe_status(ProbeStatus::Stopped, "running").is_ok());
    assert!(matches!(
        enforce_probe_status(ProbeStatus::Running, "running"),
        Err(dustterm_application::AppError::Conflict { .. })
    ));
    assert!(matches!(
        enforce_probe_status(ProbeStatus::Unknown, "running"),
        Err(dustterm_application::AppError::Infrastructure { .. })
    ));
}

#[test]
fn legacy_instance_names_match_the_locked_tauri_plugin_contract() {
    #[cfg(windows)]
    assert_eq!(
        super::WINDOWS_MUTEX_NAME,
        "io.github.kongweiguang.kerminal-sim"
    );
    #[cfg(target_os = "linux")]
    assert_eq!(
        super::LINUX_DBUS_NAME,
        "io.github.kongweiguang.kerminal.SingleInstance"
    );
    #[cfg(target_os = "macos")]
    assert_eq!(
        super::MACOS_SOCKET_PATH,
        "/tmp/io_github_kongweiguang_kerminal_si.sock"
    );
}

#[test]
fn synthetic_macos_path_errors_never_turn_permission_failures_into_absence() {
    use std::io::ErrorKind;

    assert_eq!(
        classify_macos_socket_error(ErrorKind::NotFound),
        ProbeStatus::Stopped
    );
    assert_eq!(
        classify_macos_socket_error(ErrorKind::PermissionDenied),
        ProbeStatus::Unknown
    );
    assert_eq!(
        classify_macos_socket_error(ErrorKind::Other),
        ProbeStatus::Unknown
    );
}

#[test]
fn linux_name_owner_classification_is_explicit() {
    assert_eq!(classify_linux_name_owner(true), ProbeStatus::Running);
    assert_eq!(classify_linux_name_owner(false), ProbeStatus::Stopped);
}

#[cfg(windows)]
#[test]
fn windows_mutex_errors_fail_closed() {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND};

    assert_eq!(
        super::classify_windows_open_error(ERROR_FILE_NOT_FOUND),
        ProbeStatus::Stopped
    );
    assert_eq!(
        super::classify_windows_open_error(ERROR_ACCESS_DENIED),
        ProbeStatus::Unknown
    );
    assert_eq!(
        super::classify_windows_open_error(u32::MAX),
        ProbeStatus::Unknown
    );
}

#[cfg(windows)]
#[test]
fn windows_probe_detects_only_a_synthetic_named_mutex() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{Foundation::CloseHandle, System::Threading::CreateMutexW};

    let name = format!(
        "Dustterm-Migration-Probe-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    );
    let wide_name = std::ffi::OsStr::new(&name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();

    assert_eq!(
        super::probe_windows_mutex(&name)
            .expect("missing synthetic mutex is a stopped observation"),
        ProbeStatus::Stopped
    );
    // SAFETY: The test creates a private mutex with a random name, so it cannot clash with the
    // program.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide_name.as_ptr()) };
    assert!(!handle.is_null(), "synthetic test mutex is created");
    assert_eq!(
        super::probe_windows_mutex(&name)
            .expect("existing synthetic mutex is a running observation"),
        ProbeStatus::Running
    );
    // SAFETY: The test has just created the handle and closes it after the check.
    assert_ne!(unsafe { CloseHandle(handle) }, 0);
}
