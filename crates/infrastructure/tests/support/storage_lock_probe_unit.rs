
use super::{TargetPidStatus, probe_target_pid};

#[cfg(any(windows, unix))]
#[test]
fn target_pid_probe_recognizes_current_process() {
    assert_eq!(
        probe_target_pid(std::process::id()),
        TargetPidStatus::Running
    );
}

#[cfg(unix)]
#[test]
fn unix_probe_error_classification_is_conservative() {
    use super::classify_unix_kill_error;

    assert_eq!(
        classify_unix_kill_error(Some(libc::ESRCH)),
        TargetPidStatus::Missing
    );
    assert_eq!(
        classify_unix_kill_error(Some(libc::EPERM)),
        TargetPidStatus::Unknown
    );
    assert_eq!(
        classify_unix_kill_error(Some(libc::EINTR)),
        TargetPidStatus::Unknown
    );
    assert_eq!(classify_unix_kill_error(None), TargetPidStatus::Unknown);
}

#[cfg(unix)]
#[test]
fn unix_probe_keeps_out_of_range_pid_unknown() {
    assert_eq!(probe_target_pid(u32::MAX), TargetPidStatus::Unknown);
}

#[cfg(unix)]
#[test]
fn unix_probe_recognizes_an_unused_pid() {
    assert_eq!(probe_target_pid(i32::MAX as u32), TargetPidStatus::Missing);
}

#[cfg(windows)]
#[test]
fn windows_probe_error_classification_is_conservative() {
    use super::classify_windows_open_process_error;
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER};

    assert_eq!(
        classify_windows_open_process_error(ERROR_INVALID_PARAMETER),
        TargetPidStatus::Missing
    );
    assert_eq!(
        classify_windows_open_process_error(ERROR_ACCESS_DENIED),
        TargetPidStatus::Unknown
    );
    assert_eq!(
        classify_windows_open_process_error(u32::MAX),
        TargetPidStatus::Unknown
    );
}

#[cfg(windows)]
#[test]
fn windows_probe_recognizes_an_unused_pid() {
    assert_eq!(probe_target_pid(u32::MAX), TargetPidStatus::Missing);
}
