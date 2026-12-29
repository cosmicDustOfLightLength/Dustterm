//! Tells when Windows locks its screen or the computer goes to sleep.

/// Whether this system tells it.
pub const SUPPORTED: bool = cfg!(windows);

/// Calls `locked` from its own thread each time. Does nothing on other systems.
pub fn watch(locked: impl Fn() + Send + Sync + 'static) {
    #[cfg(windows)]
    windows::watch(Box::new(locked));
    #[cfg(not(windows))]
    drop(locked);
}

#[cfg(windows)]
mod windows {
    use std::{io, ptr, sync::OnceLock, thread};

    use windows_sys::{
        Win32::{
            Foundation::{HWND, LPARAM, LRESULT, WPARAM},
            System::{
                LibraryLoader::GetModuleHandleW,
                RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification},
            },
            UI::WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG,
                PBT_APMSUSPEND, RegisterClassExW, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE,
                WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WTS_SESSION_LOCK,
            },
        },
        w,
    };

    static LOCKED: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

    pub(super) fn watch(locked: Box<dyn Fn() + Send + Sync>) {
        if LOCKED.set(locked).is_err() {
            return;
        }
        let started = thread::Builder::new()
            .name("screen-lock".to_owned())
            .spawn(|| {
                if let Err(error) = run() {
                    tracing::warn!(event = "SCREEN_LOCK_WATCH_FAILED", %error);
                }
            });
        if let Err(error) = started {
            tracing::warn!(event = "SCREEN_LOCK_WATCH_FAILED", %error);
        }
    }

    /// A window that is never shown: Windows sends these messages only to top-level windows.
    fn run() -> io::Result<()> {
        // SAFETY: plain Win32 calls with a class and strings that live for the whole program; the
        // window belongs to this thread, which also reads its messages.
        unsafe {
            let instance = GetModuleHandleW(ptr::null());
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(window_procedure),
                hInstance: instance,
                lpszClassName: w!("DusttermScreenLock"),
                ..Default::default()
            };
            if RegisterClassExW(&class) == 0 {
                return Err(io::Error::last_os_error());
            }
            let window = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.lpszClassName,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                instance,
                ptr::null(),
            );
            if window.is_null() {
                return Err(io::Error::last_os_error());
            }
            if WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) == 0 {
                // Going to sleep is still noticed.
                let error = io::Error::last_os_error();
                tracing::warn!(event = "SCREEN_LOCK_REGISTRATION_FAILED", %error);
            }
            let mut message = MSG::default();
            while GetMessageW(&mut message, ptr::null_mut(), 0, 0) > 0 {
                DispatchMessageW(&message);
            }
        }
        Ok(())
    }

    unsafe extern "system" fn window_procedure(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let locks = match message {
            WM_WTSSESSION_CHANGE => wparam == WTS_SESSION_LOCK as usize,
            WM_POWERBROADCAST => wparam == PBT_APMSUSPEND as usize,
            _ => false,
        };
        if locks && let Some(locked) = LOCKED.get() {
            tracing::info!(event = "SCREEN_LOCKED");
            locked();
        }
        // SAFETY: passes on exactly what Windows gave.
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }
}
