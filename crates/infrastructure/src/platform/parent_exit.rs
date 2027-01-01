//! Ends the program when the one that started it is gone.

use tokio_util::sync::CancellationToken;

pub struct ParentExitWatcher {
    #[cfg(windows)]
    _inner: Option<windows_impl::WindowsParentWatcher>,
    #[cfg(unix)]
    task: Option<tokio::task::JoinHandle<()>>,
}

impl ParentExitWatcher {
    pub fn spawn(shutdown: CancellationToken) -> Self {
        #[cfg(windows)]
        {
            Self {
                _inner: windows_impl::spawn(shutdown),
            }
        }
        #[cfg(unix)]
        {
            Self {
                task: unix_impl::spawn(shutdown),
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = shutdown;
            Self {}
        }
    }
}

#[cfg(unix)]
impl Drop for ParentExitWatcher {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::{
        mem::size_of,
        ptr,
        sync::Arc,
        thread::{self, JoinHandle},
    };

    use tokio_util::sync::CancellationToken;
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, GetLastError, HANDLE,
            INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                CreateEventW, GetCurrentProcess, GetProcessTimes, INFINITE, OpenProcess,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, SetEvent,
                WaitForMultipleObjects,
            },
        },
    };

    #[derive(Debug)]
    struct OwnedHandle(HANDLE);

    // SAFETY: Win32 process and event handles may move between threads; CloseHandle runs in one
    // place.
    unsafe impl Send for OwnedHandle {}
    // SAFETY: WaitForMultipleObjects and SetEvent may use the same handle from several threads.
    unsafe impl Sync for OwnedHandle {}

    impl OwnedHandle {
        fn new(raw: HANDLE) -> Option<Self> {
            if raw.is_null() || raw == INVALID_HANDLE_VALUE {
                None
            } else {
                Some(Self(raw))
            }
        }

        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: OwnedHandle::new guarantees that self.0 is a valid handle, and it is released
            // once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    pub(super) struct WindowsParentWatcher {
        cancel_event: Arc<OwnedHandle>,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for WindowsParentWatcher {
        fn drop(&mut self) {
            // SAFETY: cancel_event is still valid during Drop; SetEvent wakes the waiting thread.
            unsafe {
                let _ = SetEvent(self.cancel_event.raw());
            }
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    #[derive(Debug)]
    enum ParentLookup {
        Alive(OwnedHandle),
        AlreadyExited,
        Unavailable,
    }

    pub(super) fn spawn(shutdown: CancellationToken) -> Option<WindowsParentWatcher> {
        let parent_pid = query_parent_pid()?;
        let parent_handle = match open_verified_parent(parent_pid) {
            ParentLookup::Alive(handle) => handle,
            ParentLookup::AlreadyExited => {
                tracing::info!(
                    event = "PARENT_PROCESS_ALREADY_EXITED",
                    parent_pid,
                    "The direct parent process exited; clean shutdown starts now",
                );
                shutdown.cancel();
                return None;
            }
            ParentLookup::Unavailable => return None,
        };

        // SAFETY: Creates an unnamed manual event, not signalled, used only to stop the wait on
        // Drop.
        let cancel_event =
            OwnedHandle::new(unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) })
                .map(Arc::new)?;
        let thread_cancel = Arc::clone(&cancel_event);
        let thread = thread::Builder::new()
            .name("dustterm-parent-watch".to_owned())
            .spawn(move || {
                let handles = [parent_handle.raw(), thread_cancel.raw()];
                // SAFETY: Both handles are kept alive by this thread or an Arc for the whole wait.
                let wait_result =
                    unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                if wait_result == WAIT_OBJECT_0 {
                    tracing::info!(
                        event = "PARENT_PROCESS_EXITED",
                        parent_pid,
                        "The direct parent process exited; the windowless service is shutting down cleanly",
                    );
                    shutdown.cancel();
                }
            })
            .ok()?;

        Some(WindowsParentWatcher {
            cancel_event,
            thread: Some(thread),
        })
    }

    fn query_parent_pid() -> Option<u32> {
        let current_pid = std::process::id();
        // SAFETY: TH32CS_SNAPPROCESS needs no buffer; OwnedHandle releases the snapshot.
        let snapshot =
            OwnedHandle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) })?;
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: entry.dwSize is the size of PROCESSENTRY32W in bytes.
        if unsafe { Process32FirstW(snapshot.raw(), &mut entry) } == 0 {
            return None;
        }
        loop {
            if entry.th32ProcessID == current_pid {
                return (entry.th32ParentProcessID != 0).then_some(entry.th32ParentProcessID);
            }
            // SAFETY: The snapshot is valid and entry.dwSize is set.
            if unsafe { Process32NextW(snapshot.raw(), &mut entry) } == 0 {
                return None;
            }
        }
    }

    fn open_verified_parent(parent_pid: u32) -> ParentLookup {
        // SAFETY: Only waiting and limited queries are requested, not writing or terminating.
        let handle = OwnedHandle::new(unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                parent_pid,
            )
        });
        let Some(handle) = handle else {
            // SAFETY: Reads the error code right after the failed OpenProcess call.
            if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER {
                return ParentLookup::AlreadyExited;
            }
            let fallback =
                OwnedHandle::new(unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, parent_pid) });
            return match fallback {
                Some(handle) => ParentLookup::Alive(handle),
                None => ParentLookup::Unavailable,
            };
        };

        if let (Some(parent_created), Some(self_created)) = (
            process_creation_time(handle.raw()),
            // SAFETY: GetCurrentProcess returns a pseudo handle that must not be closed.
            process_creation_time(unsafe { GetCurrentProcess() }),
        ) && super::parent_pid_was_reused(parent_created, self_created)
        {
            return ParentLookup::AlreadyExited;
        }

        ParentLookup::Alive(handle)
    }

    fn process_creation_time(handle: HANDLE) -> Option<u64> {
        let mut created = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut exited = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut kernel = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let mut user = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        // SAFETY: All pointers refer to writable FILETIME values on the stack.
        let ok =
            unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
        (ok != 0)
            .then(|| super::filetime_parts_to_u64(created.dwLowDateTime, created.dwHighDateTime))
    }
}

#[cfg(unix)]
mod unix_impl {
    use std::time::Duration;

    use tokio::time::{MissedTickBehavior, interval};
    use tokio_util::sync::CancellationToken;

    const PARENT_POLL_INTERVAL: Duration = Duration::from_millis(500);

    pub(super) fn spawn(shutdown: CancellationToken) -> Option<tokio::task::JoinHandle<()>> {
        // SAFETY: getppid has no preconditions and returns the parent PID.
        let initial_ppid = unsafe { libc::getppid() };
        if initial_ppid <= 1 {
            return None;
        }
        Some(tokio::spawn(async move {
            let mut ticker = interval(PARENT_POLL_INTERVAL);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    biased;
                    _ = shutdown.cancelled() => return,
                    _ = ticker.tick() => {
                        // SAFETY: getppid has no preconditions; after the parent exits, the kernel
                        // moves the child to init or a subreaper.
                        let current_ppid = unsafe { libc::getppid() };
                        if current_ppid != initial_ppid {
                            tracing::info!(
                                event = "PARENT_PROCESS_EXITED",
                                initial_ppid,
                                current_ppid,
                                "The direct parent process exited; the windowless service is shutting down cleanly",
                            );
                            shutdown.cancel();
                            return;
                        }
                    }
                }
            }
        }))
    }
}

#[cfg(any(windows, test))]
pub(crate) const fn filetime_parts_to_u64(low: u32, high: u32) -> u64 {
    ((high as u64) << 32) | (low as u64)
}

#[cfg(any(windows, test))]
pub(crate) const fn parent_pid_was_reused(parent_created: u64, self_created: u64) -> bool {
    parent_created > self_created
}

#[cfg(test)]
#[path = "../../tests/support/parent_exit_unit.rs"]
mod tests;
