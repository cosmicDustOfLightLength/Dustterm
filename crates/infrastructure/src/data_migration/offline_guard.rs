//! Checks whether the old program is running before the migration. It cannot stop a later start, so
//! the old program must not be used on the same data again.

use dustterm_application::{AppError, AppResult};

#[cfg(windows)]
const WINDOWS_MUTEX_NAME: &str = "io.github.kongweiguang.kerminal-sim";
#[cfg(target_os = "linux")]
const LINUX_DBUS_NAME: &str = "io.github.kongweiguang.kerminal.SingleInstance";
#[cfg(target_os = "macos")]
const MACOS_SOCKET_PATH: &str = "/tmp/io_github_kongweiguang_kerminal_si.sock";

const LEGACY_INSTANCE_RUNNING: &str = "The old Kerminal is still running; exit it before migrating";
const MACOS_SOCKET_PRESENT: &str =
    "The single-instance socket of the old macOS version still exists; make sure it has exited and check leftover markers before migrating";
const LEGACY_INSTANCE_STATUS_UNKNOWN: &str = "It is unknown whether the old Kerminal is running; exit it, then retry the migration";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProbeStatus {
    Stopped,
    Running,
    Unknown,
}

pub(super) fn ensure_legacy_instance_stopped() -> AppResult<()> {
    #[cfg(windows)]
    let status = probe_windows_instance()?;

    #[cfg(target_os = "macos")]
    let status = probe_macos_instance()?;

    #[cfg(target_os = "linux")]
    let status = probe_linux_instance()?;

    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let status = ProbeStatus::Unknown;

    let context = if cfg!(target_os = "macos") {
        MACOS_SOCKET_PRESENT
    } else {
        LEGACY_INSTANCE_RUNNING
    };
    enforce_probe_status(status, context)
}

fn enforce_probe_status(status: ProbeStatus, conflict_context: &'static str) -> AppResult<()> {
    match status {
        ProbeStatus::Stopped => Ok(()),
        ProbeStatus::Running => Err(AppError::conflict(conflict_context)),
        ProbeStatus::Unknown => Err(AppError::infrastructure(LEGACY_INSTANCE_STATUS_UNKNOWN)),
    }
}

#[cfg(windows)]
fn classify_windows_open_error(error_code: u32) -> ProbeStatus {
    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;

    if error_code == ERROR_FILE_NOT_FOUND {
        ProbeStatus::Stopped
    } else {
        ProbeStatus::Unknown
    }
}

#[cfg(windows)]
fn probe_windows_instance() -> AppResult<ProbeStatus> {
    probe_windows_mutex(WINDOWS_MUTEX_NAME)
}

#[cfg(windows)]
fn probe_windows_mutex(mutex_name: &str) -> AppResult<ProbeStatus> {
    use std::{ffi::OsStr, io, os::windows::ffi::OsStrExt};
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError},
        System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE},
    };

    let name = OsStr::new(mutex_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    // SAFETY: The name is a constant UTF-16 string ending in NUL; only the right to wait is
    // requested.
    let handle = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
    if handle.is_null() {
        // SAFETY: Reads the error code of the OpenMutexW call that has just failed.
        let error_code = unsafe { GetLastError() };
        return match classify_windows_open_error(error_code) {
            ProbeStatus::Stopped => Ok(ProbeStatus::Stopped),
            ProbeStatus::Running => Ok(ProbeStatus::Running),
            ProbeStatus::Unknown => Err(AppError::infrastructure_with_source(
                LEGACY_INSTANCE_STATUS_UNKNOWN,
                io::Error::from_raw_os_error(error_code as i32),
            )),
        };
    }

    // SAFETY: The handle comes from OpenMutexW above and is closed only here.
    if unsafe { CloseHandle(handle) } == 0 {
        return Err(AppError::infrastructure_with_source(
            LEGACY_INSTANCE_STATUS_UNKNOWN,
            io::Error::last_os_error(),
        ));
    }
    Ok(ProbeStatus::Running)
}

#[cfg(target_os = "macos")]
fn probe_macos_instance() -> AppResult<ProbeStatus> {
    use std::{fs, os::unix::net::UnixStream};

    match fs::symlink_metadata(MACOS_SOCKET_PATH) {
        Ok(_) => match UnixStream::connect(MACOS_SOCKET_PATH) {
            Ok(stream) => {
                drop(stream);
                Ok(ProbeStatus::Running)
            }
            Err(error) => match classify_macos_socket_error(error.kind()) {
                ProbeStatus::Stopped => Ok(ProbeStatus::Stopped),
                ProbeStatus::Running => Ok(ProbeStatus::Running),
                ProbeStatus::Unknown => Err(AppError::infrastructure_with_source(
                    LEGACY_INSTANCE_STATUS_UNKNOWN,
                    error,
                )),
            },
        },
        Err(error) if classify_macos_socket_error(error.kind()) == ProbeStatus::Stopped => {
            Ok(ProbeStatus::Stopped)
        }
        Err(error) => Err(AppError::infrastructure_with_source(
            LEGACY_INSTANCE_STATUS_UNKNOWN,
            error,
        )),
    }
}

#[cfg(any(test, target_os = "macos"))]
fn classify_macos_socket_error(error_kind: std::io::ErrorKind) -> ProbeStatus {
    match error_kind {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
            ProbeStatus::Stopped
        }
        _ => ProbeStatus::Unknown,
    }
}

#[cfg(target_os = "linux")]
fn probe_linux_instance() -> AppResult<ProbeStatus> {
    let run_probe = || -> AppResult<ProbeStatus> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| {
                AppError::infrastructure_with_source(LEGACY_INSTANCE_STATUS_UNKNOWN, error)
            })?;
        runtime.block_on(async {
            use zbus::{Connection, fdo::DBusProxy, names::BusName};

            let connection = match Connection::session().await {
                Ok(connection) => connection,
                Err(_) => return Ok(ProbeStatus::Unknown),
            };
            let proxy = match DBusProxy::new(&connection).await {
                Ok(proxy) => proxy,
                Err(_) => return Ok(ProbeStatus::Unknown),
            };
            let name = BusName::try_from(LINUX_DBUS_NAME).map_err(|error| {
                AppError::infrastructure_with_source(LEGACY_INSTANCE_STATUS_UNKNOWN, error)
            })?;
            let has_owner = match proxy.name_has_owner(name).await {
                Ok(has_owner) => has_owner,
                Err(_) => return Ok(ProbeStatus::Unknown),
            };

            Ok(classify_linux_name_owner(has_owner))
        })
    };

    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::spawn(run_probe)
            .join()
            .map_err(|_| AppError::infrastructure(LEGACY_INSTANCE_STATUS_UNKNOWN))?
    } else {
        run_probe()
    }
}

#[cfg(any(test, target_os = "linux"))]
fn classify_linux_name_owner(has_owner: bool) -> ProbeStatus {
    if has_owner {
        ProbeStatus::Running
    } else {
        ProbeStatus::Stopped
    }
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_offline_guard_unit.rs"]
mod unit;
