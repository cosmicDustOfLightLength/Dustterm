//! System notifications.

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    platform::{NotificationPayload, NotificationPort},
};
use notify_rust::Notification;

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
            Notification::new()
                .appname("Dustterm")
                .summary(&payload.title)
                .body(&payload.body)
                .show()
                .map(|_| ())
                .map_err(|error| AppError::infrastructure_with_source("The system notification service is unavailable", error))
        })
        .await
        .map_err(|error| AppError::infrastructure_with_source("The system notification worker thread failed", error))?
    }
}

#[cfg(test)]
#[path = "../../tests/support/platform_notification_unit.rs"]
mod tests;
