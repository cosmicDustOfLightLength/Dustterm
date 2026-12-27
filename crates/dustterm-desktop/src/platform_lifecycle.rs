//! Life of the tray icon on the main thread and its link to quitting.

use gpui_kit::{AnyWindowHandle, App, AsyncApp, Entity, Global};
use dustterm_application::{
    AppResult,
    platform::{PlatformAvailability, TrayAction, TrayPort},
};
use dustterm_infrastructure::platform::tray::{NativeTrayAdapter, TrayTexts};
use dustterm_ui::{QuitIntent, RootView, locale};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct TrayLifecycle {
    adapter: NativeTrayAdapter,
    language: locale::UiLanguage,
    cancellation: CancellationToken,
}

impl Global for TrayLifecycle {}

pub(super) struct TrayInstallReceipt {
    pub(super) availability: PlatformAvailability,
    pub(super) owner_installed: bool,
}

impl Drop for TrayLifecycle {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

pub fn install(
    cx: &mut App,
    root: Entity<RootView>,
    window: AnyWindowHandle,
) -> AppResult<TrayInstallReceipt> {
    let hide_window_supported = window
        .update(cx, |_, window, _| window.supports_visibility_control())
        .unwrap_or(false);
    let mut adapter = NativeTrayAdapter::new(hide_window_supported, &tray_texts());
    let availability = adapter.availability();
    if matches!(availability, PlatformAvailability::Unsupported { .. }) {
        return Ok(TrayInstallReceipt {
            availability,
            owner_installed: false,
        });
    }

    let (actions, mut receiver) = mpsc::channel(16);
    adapter.install(actions)?;
    let cancellation = CancellationToken::new();
    cx.set_global(TrayLifecycle {
        adapter,
        language: locale::current_language(),
        cancellation: cancellation.clone(),
    });

    // The language can be changed in the settings while the icon is shown.
    cx.observe(&root, |_, cx| {
        let language = locale::current_language();
        if cx
            .try_global::<TrayLifecycle>()
            .is_some_and(|tray| tray.language != language)
        {
            let tray = cx.global_mut::<TrayLifecycle>();
            tray.language = language;
            tray.adapter.set_texts(&tray_texts());
        }
    })
    .detach();

    cx.spawn(async move |cx| {
        loop {
            let action = tokio::select! {
                biased;
                _ = cancellation.cancelled() => break,
                action = receiver.recv() => action,
            };
            let Some(action) = action else {
                break;
            };
            dispatch_action(action, &root, window, cx);
        }
    })
    .detach();

    Ok(TrayInstallReceipt {
        availability,
        owner_installed: true,
    })
}

fn tray_texts() -> TrayTexts {
    TrayTexts {
        show: locale::text("Show Dustterm").to_string(),
        hide: locale::text("Hide Dustterm").to_string(),
        hide_unavailable: locale::text("Hiding the window is unavailable").to_string(),
        quit: locale::text("Quit Dustterm").to_string(),
    }
}

fn dispatch_action(
    action: TrayAction,
    root: &Entity<RootView>,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) {
    match action {
        TrayAction::Show => set_window_visibility(true, root, window, cx),
        TrayAction::Hide => set_window_visibility(false, root, window, cx),
        TrayAction::Quit => {
            root.update(cx, |root, cx| {
                root.request_quit(QuitIntent::Exit, cx);
            });
        }
    }
}

fn set_window_visibility(
    visible: bool,
    root: &Entity<RootView>,
    window: AnyWindowHandle,
    cx: &mut AsyncApp,
) {
    let result = window.update(cx, |_, window, app| {
        let supported = window.supports_visibility_control();
        let applied = supported && window.set_window_visibility(visible).is_ok();
        if supported && applied && visible {
            window.activate_window();
            app.activate(true);
        }
        (supported, applied)
    });

    match result {
        Ok((true, true)) => {}
        Ok((false, _)) => {
            tracing::warn!(event = "TRAY_WINDOW_VISIBILITY_UNSUPPORTED");
            report_visibility_failure(visible, root, cx);
        }
        Ok((true, false)) | Err(_) => {
            tracing::warn!(event = "TRAY_WINDOW_VISIBILITY_FAILED");
            report_visibility_failure(visible, root, cx);
        }
    }
}

fn report_visibility_failure(visible: bool, root: &Entity<RootView>, cx: &mut AsyncApp) {
    let message = if visible {
        "The window restore request failed; restore it from the system window list."
    } else {
        "This platform could not hide the window; it stays open."
    };
    root.update(cx, |root, cx| {
        root.report_host_status(message.to_owned(), cx)
    });
}
