
use std::sync::Arc;

use async_trait::async_trait;
use dustterm_application::{
    AppResult,
    platform::{
        DesktopNotificationService, NotificationPayload, NotificationPort, WindowVisibility,
    },
    preferences::settings::DesktopNotificationSettings,
};

#[derive(Clone, Copy)]
struct NoopNotificationPort;

#[async_trait]
impl NotificationPort for NoopNotificationPort {
    async fn send(&self, _payload: NotificationPayload) -> AppResult<()> {
        Ok(())
    }
}

#[test]
fn notification_visibility_is_shared_and_defaults_to_foreground() {
    let service = DesktopNotificationService::new(
        Arc::new(NoopNotificationPort),
        DesktopNotificationSettings::default(),
    );
    let clone = service.clone();

    assert_eq!(
        service.window_visibility().expect("default visibility"),
        WindowVisibility::Foreground
    );
    clone
        .set_window_visibility(WindowVisibility::Minimized)
        .expect("update shared visibility");
    assert_eq!(
        service.window_visibility().expect("shared visibility"),
        WindowVisibility::Minimized
    );
}
