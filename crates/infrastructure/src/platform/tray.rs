//! Tray icon; on Linux without GTK.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use dustterm_application::{
    AppError, AppResult,
    platform::{PlatformAvailability, TrayAction, TrayPort},
};
use tokio::sync::mpsc;
use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

const TRAY_ID: &str = "io.github.cosmicdustoflightlength.dustterm";
const SHOW_ID: &str = "dustterm.tray.show";
const HIDE_ID: &str = "dustterm.tray.hide";
const QUIT_ID: &str = "dustterm.tray.quit";
const MAX_EVENTS_PER_SOURCE_PER_TURN: usize = 32;

/// Texts of the tray menu in the language of the interface.
pub struct TrayTexts {
    pub show: String,
    pub hide: String,
    pub hide_unavailable: String,
    pub quit: String,
}

struct TrayItems {
    show: MenuItem,
    hide: MenuItem,
    quit: MenuItem,
}

pub struct NativeTrayAdapter {
    icon: Option<TrayIcon>,
    items: TrayItems,
    stop_bridge: Option<Arc<AtomicBool>>,
    bridge_thread: Option<JoinHandle<()>>,
    hide_window_supported: bool,
}

impl NativeTrayAdapter {
    pub fn new(hide_window_supported: bool, texts: &TrayTexts) -> Self {
        let adapter = Self {
            icon: None,
            items: TrayItems {
                show: MenuItem::with_id(SHOW_ID, "", true, None),
                hide: MenuItem::with_id(HIDE_ID, "", hide_window_supported, None),
                quit: MenuItem::with_id(QUIT_ID, "", true, None),
            },
            stop_bridge: None,
            bridge_thread: None,
            hide_window_supported,
        };
        adapter.set_texts(texts);
        adapter
    }

    /// Also changes the menu of an icon that is already shown.
    pub fn set_texts(&self, texts: &TrayTexts) {
        self.items.show.set_text(&texts.show);
        self.items.hide.set_text(if self.hide_window_supported {
            &texts.hide
        } else {
            &texts.hide_unavailable
        });
        self.items.quit.set_text(&texts.quit);
    }
}

impl TrayPort for NativeTrayAdapter {
    fn install(&mut self, actions: mpsc::Sender<TrayAction>) -> AppResult<()> {
        if self.icon.is_some() {
            return Err(AppError::conflict("The system tray is already installed"));
        }

        let separator = PredefinedMenuItem::separator();
        let TrayItems { show, hide, quit } = &self.items;
        let menu = Menu::with_items(&[show, hide, &separator, quit])
            .map_err(|error| AppError::infrastructure_with_source("Creating the tray menu failed", error))?;
        let tray = TrayIconBuilder::new()
            .with_id(TRAY_ID)
            .with_tooltip("Dustterm")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_icon(dustterm_tray_icon()?)
            .build()
            .map_err(|error| AppError::infrastructure_with_source("Installing the system tray failed", error))?;

        let tray_id = tray.id().clone();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let tray_events = TrayIconEvent::receiver().clone();
        let menu_events = MenuEvent::receiver().clone();
        let bridge_thread = thread::Builder::new()
            .name("dustterm-tray-events".to_owned())
            .spawn(move || {
                tracing::debug!(target: "desktop.tray", event = "TRAY_BRIDGE_THREAD_STARTED");
                run_event_bridge(
                    &thread_stop,
                    || tray_events.try_recv().ok(),
                    |event| {
                        if event.id() == &tray_id && tray_event_requests_show(&event) {
                            dispatch_tray_action(&actions, &thread_stop, TrayAction::Show);
                        }
                    },
                    || menu_events.try_recv().ok(),
                    |event| {
                        if let Some(action) = tray_action_for_menu_id(event.id().as_ref()) {
                            dispatch_tray_action(&actions, &thread_stop, action);
                        }
                    },
                );
                tracing::debug!(target: "desktop.tray", event = "TRAY_BRIDGE_THREAD_EXITED");
            })
            .map_err(|error| {
                AppError::infrastructure_with_source("Starting the tray event bridge thread failed", error)
            })?;

        self.icon = Some(tray);
        self.stop_bridge = Some(stop);
        self.bridge_thread = Some(bridge_thread);
        Ok(())
    }

    fn availability(&self) -> PlatformAvailability {
        #[cfg(target_os = "linux")]
        {
            PlatformAvailability::Conditional {
                reason: "Linux uses pure D-Bus StatusNotifierItem; the desktop needs an SNI watcher, and GNOME usually needs the AppIndicator extension.".to_owned(),
            }
        }
        #[cfg(target_os = "macos")]
        {
            PlatformAvailability::Conditional {
                reason: "The macOS tray must be installed on the main thread after the GPUI event loop starts.".to_owned(),
            }
        }
        #[cfg(target_os = "windows")]
        {
            PlatformAvailability::Conditional {
                reason: "The Windows tray must be installed on the GPUI native event loop thread.".to_owned(),
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            PlatformAvailability::Unsupported {
                reason: "This target platform has no native system tray implementation.".to_owned(),
            }
        }
    }
}

impl Drop for NativeTrayAdapter {
    fn drop(&mut self) {
        if let Some(stop) = self.stop_bridge.take() {
            tracing::debug!(target: "desktop.tray", event = "TRAY_BRIDGE_STOP_REQUESTED");
            stop.store(true, Ordering::Release);
        }
        if let Some(thread) = self.bridge_thread.take() {
            tracing::debug!(target: "desktop.tray", event = "TRAY_BRIDGE_JOIN_BEGIN");
            match thread.join() {
                Ok(()) => {
                    tracing::debug!(target: "desktop.tray", event = "TRAY_BRIDGE_JOIN_COMPLETE")
                }
                Err(_) => {
                    tracing::warn!(target: "desktop.tray", event = "TRAY_BRIDGE_JOIN_PANICKED")
                }
            }
        }
        if self.icon.is_some() {
            tracing::debug!(target: "desktop.tray", event = "TRAY_NATIVE_ICON_RELEASE_BEGIN");
            drop(self.icon.take());
            tracing::debug!(target: "desktop.tray", event = "TRAY_NATIVE_ICON_RELEASE_COMPLETE");
        }
    }
}

fn run_event_bridge<T, M>(
    stop: &AtomicBool,
    mut try_tray_event: impl FnMut() -> Option<T>,
    mut handle_tray_event: impl FnMut(T),
    mut try_menu_event: impl FnMut() -> Option<M>,
    mut handle_menu_event: impl FnMut(M),
) {
    loop {
        if stop.load(Ordering::Acquire) {
            break;
        }

        let tray_count = drain_event_batch(stop, &mut try_tray_event, &mut handle_tray_event);
        if stop.load(Ordering::Acquire) {
            break;
        }

        let menu_count = drain_event_batch(stop, &mut try_menu_event, &mut handle_menu_event);
        if stop.load(Ordering::Acquire) {
            break;
        }

        if tray_count == 0 && menu_count == 0 {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn drain_event_batch<E>(
    stop: &AtomicBool,
    try_event: &mut impl FnMut() -> Option<E>,
    handle_event: &mut impl FnMut(E),
) -> usize {
    let mut handled = 0;
    while handled < MAX_EVENTS_PER_SOURCE_PER_TURN && !stop.load(Ordering::Acquire) {
        let Some(event) = try_event() else {
            break;
        };
        handled += 1;
        handle_event(event);
    }
    handled
}

fn tray_action_for_menu_id(menu_id: &str) -> Option<TrayAction> {
    match menu_id {
        SHOW_ID => Some(TrayAction::Show),
        HIDE_ID => Some(TrayAction::Hide),
        QUIT_ID => Some(TrayAction::Quit),
        _ => None,
    }
}

fn tray_event_requests_show(event: &TrayIconEvent) -> bool {
    matches!(
        event,
        TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } | TrayIconEvent::DoubleClick {
            button: MouseButton::Left,
            ..
        }
    )
}

fn dispatch_tray_action(
    actions: &mpsc::Sender<TrayAction>,
    stop: &AtomicBool,
    mut action: TrayAction,
) {
    loop {
        match actions.try_send(action) {
            Ok(()) => return,
            Err(mpsc::error::TrySendError::Closed(_)) => {
                tracing::warn!(target: "desktop.tray", "tray action queue is closed");
                return;
            }
            Err(mpsc::error::TrySendError::Full(returned)) => {
                action = returned;
                if stop.load(Ordering::Acquire) {
                    tracing::debug!(target: "desktop.tray", "tray action abandoned during shutdown");
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn dustterm_tray_icon() -> AppResult<Icon> {
    let image = image::load_from_memory_with_format(
        include_bytes!("../../../../resources/icons/32x32.png"),
        image::ImageFormat::Png,
    )
    .map_err(|error| AppError::infrastructure_with_source("Decoding the system tray icon failed", error))?
    .into_rgba8();
    let (width, height) = image.dimensions();
    Icon::from_rgba(image.into_raw(), width, height)
        .map_err(|error| AppError::infrastructure_with_source("Creating the system tray icon failed", error))
}

#[cfg(test)]
#[path = "../../tests/support/platform_tray_unit.rs"]
mod tests;
