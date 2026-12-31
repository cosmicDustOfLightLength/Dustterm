//! System notifications.

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    platform::{NotificationPayload, NotificationPort},
};
use notify_rust::Notification;

/// The name under which Windows knows Dustterm. Without it the notifications belong to
/// "Windows PowerShell" and follow the settings of that program.
#[cfg(windows)]
const WINDOWS_APP_ID: &str = "CosmicDustOfLightLength.Dustterm";

#[derive(Clone, Copy, Debug, Default)]
pub struct NotifyRustAdapter;

#[async_trait]
impl NotificationPort for NotifyRustAdapter {
    async fn send(&self, payload: NotificationPayload) -> AppResult<()> {
        if payload.title.trim().is_empty()
            || payload.title.len() > 72
            || payload.body.len() > 180
            || payload.title.contains('\0')
            || payload.body.contains('\0')
        {
            return Err(AppError::invalid("The desktop notification text exceeds the safety limit"));
        }

        tokio::task::spawn_blocking(move || {
            let mut notification = Notification::new();
            notification
                .appname("Dustterm")
                .summary(&payload.title)
                .body(&payload.body);
            #[cfg(windows)]
            {
                register_windows_app()?;
                notification.app_id(WINDOWS_APP_ID);
            }
            notification
                .show()
                .map(|_| ())
                .map_err(|error| AppError::infrastructure_with_source("The system notification service is unavailable", error))
        })
        .await
        .map_err(|error| AppError::infrastructure_with_source("The system notification worker thread failed", error))?
    }
}

/// Windows drops notifications of a program that it does not know, without an error.
#[cfg(windows)]
fn register_windows_app() -> AppResult<()> {
    let icon = windows_icon()
        .inspect_err(|error| tracing::warn!(event = "NOTIFICATION_ICON_UNAVAILABLE", %error))
        .ok();
    windows_registry::CURRENT_USER
        .create(format!(r"Software\Classes\AppUserModelId\{WINDOWS_APP_ID}"))
        .and_then(|key| {
            key.set_string("DisplayName", "Dustterm")?;
            match icon.as_deref().and_then(std::path::Path::to_str) {
                Some(icon) => key.set_string("IconUri", icon),
                None => Ok(()),
            }
        })
        .map_err(|error| AppError::infrastructure_with_source("The system notification service is unavailable", error))
}

/// Windows reads the icon of a notification only from an image file, not from the program.
#[cfg(windows)]
fn windows_icon() -> std::io::Result<std::path::PathBuf> {
    const ICON: &[u8] = include_bytes!("../../../../resources/icons/128x128.png");
    let folder = dirs::data_local_dir()
        .ok_or(std::io::ErrorKind::NotFound)?
        .join("Dustterm");
    let path = folder.join("notification.png");
    if !std::fs::read(&path).is_ok_and(|current| current == ICON) {
        std::fs::create_dir_all(&folder)?;
        std::fs::write(&path, ICON)?;
    }
    Ok(path)
}

#[cfg(test)]
#[path = "../../tests/support/platform_notification_unit.rs"]
mod tests;
