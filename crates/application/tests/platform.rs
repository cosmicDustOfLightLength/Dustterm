
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::{
    AppError,
    platform::{
        DesktopNotificationEvent, DesktopNotificationService, NotificationDisposition,
        NotificationPayload, NotificationPort, WindowVisibility,
    },
    preferences::settings::DesktopNotificationSettings as PreferenceNotificationSettings,
};

#[derive(Default)]
struct FakeNotificationPort {
    sent: Mutex<Vec<NotificationPayload>>,
    fail_once: Mutex<bool>,
}

#[async_trait]
impl NotificationPort for FakeNotificationPort {
    async fn send(&self, payload: NotificationPayload) -> dustterm_application::AppResult<()> {
        let mut fail_once = self.fail_once.lock().expect("fake notification lock");
        if *fail_once {
            *fail_once = false;
            return Err(AppError::infrastructure("Test text"));
        }
        drop(fail_once);
        self.sent
            .lock()
            .expect("fake notification lock")
            .push(payload);
        Ok(())
    }
}

#[tokio::test]
async fn desktop_notification_policy_respects_settings_and_visibility() {
    let adapter = Arc::new(FakeNotificationPort::default());
    let service =
        DesktopNotificationService::new(adapter.clone(), PreferenceNotificationSettings::default());
    let event = DesktopNotificationEvent::SftpBatchCompleted {
        host_label: Some("prod".to_owned()),
        total_count: 2,
        succeeded_count: Some(2),
        failed_count: Some(0),
        duration: Duration::from_secs(2),
        importance: None,
    };

    assert_eq!(
        service
            .notify(event.clone(), WindowVisibility::Hidden)
            .await
            .expect("disabled policy is a normal skip"),
        NotificationDisposition::Disabled
    );

    let foreground_settings = PreferenceNotificationSettings {
        enabled: true,
        background_only: false,
        ..PreferenceNotificationSettings::default()
    };
    service
        .update_settings(foreground_settings)
        .expect("apply current preference snapshot");
    assert_eq!(
        service
            .notify(event.clone(), WindowVisibility::Foreground)
            .await
            .expect("short event is a normal skip"),
        NotificationDisposition::ForegroundShortEvent
    );
    assert!(
        adapter
            .sent
            .lock()
            .expect("fake notification lock")
            .is_empty()
    );

    assert_eq!(
        service
            .notify(event, WindowVisibility::Hidden)
            .await
            .expect("hidden window receives the completion notice"),
        NotificationDisposition::Submitted
    );
}

#[tokio::test]
async fn desktop_notification_policy_keeps_urgent_failures_and_throttles() {
    let adapter = Arc::new(FakeNotificationPort::default());
    let settings = PreferenceNotificationSettings {
        enabled: true,
        background_only: false,
        important_only: true,
        min_duration_ms: 120_000,
        throttle_ms: 600_000,
    };
    let service = DesktopNotificationService::new(adapter.clone(), settings);
    let event = DesktopNotificationEvent::SftpTransferFailed {
        host_label: Some("prod".to_owned()),
        failed_count: 1,
        importance: None,
    };
    assert_eq!(
        service
            .notify(event.clone(), WindowVisibility::Foreground)
            .await
            .expect("high priority failure is submitted"),
        NotificationDisposition::Submitted
    );
    assert_eq!(
        service
            .notify(event, WindowVisibility::Hidden)
            .await
            .expect("duplicate notification is throttled"),
        NotificationDisposition::Throttled
    );
    assert_eq!(
        adapter.sent.lock().expect("fake notification lock").len(),
        1
    );
}

#[tokio::test]
async fn notification_failure_can_retry_and_payload_is_sanitized() {
    let adapter = Arc::new(FakeNotificationPort {
        sent: Mutex::new(Vec::new()),
        fail_once: Mutex::new(true),
    });
    let settings = PreferenceNotificationSettings {
        enabled: true,
        background_only: false,
        throttle_ms: 600_000,
        ..PreferenceNotificationSettings::default()
    };
    let service = DesktopNotificationService::new(adapter.clone(), settings);
    let event = DesktopNotificationEvent::TerminalNotification {
        session_id: dustterm_domain::identity::SessionId::new(),
        title: None,
        body: "Bearer live-token-value token=sk-abcdefghijklmnop password=hunter2 C:\\Users\\Alice\\.ssh\\id_ed25519 -----BEGIN PRIVATE KEY-----private-material-----END PRIVATE KEY-----".to_owned(),
    };
    assert!(
        service
            .notify(event.clone(), WindowVisibility::Hidden)
            .await
            .is_err()
    );
    assert_eq!(
        service
            .notify(event, WindowVisibility::Hidden)
            .await
            .expect("failed send leaves retry available"),
        NotificationDisposition::Submitted
    );
    let sent = adapter.sent.lock().expect("fake notification lock");
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].body.contains("hunter2"));
    assert!(!sent[0].body.contains("live-token-value"));
    assert!(!sent[0].body.contains("private-material"));
    assert!(!sent[0].body.contains("Alice"));
    assert!(sent[0].body.contains("token=[hidden-token]"));
    assert!(sent[0].body.contains("[hidden-token]"));
    assert!(sent[0].body.contains("[hidden-private-key]"));
    assert!(sent[0].body.len() <= 180);
}

#[tokio::test]
async fn desktop_notification_uses_updated_runtime_settings() {
    let adapter = Arc::new(FakeNotificationPort::default());
    let service =
        DesktopNotificationService::new(adapter.clone(), PreferenceNotificationSettings::default());
    let event = DesktopNotificationEvent::SftpTransferFailed {
        host_label: None,
        failed_count: 1,
        importance: None,
    };

    assert_eq!(
        service
            .notify(event.clone(), WindowVisibility::Hidden)
            .await
            .expect("disabled preferences skip the event"),
        NotificationDisposition::Disabled
    );
    service
        .update_settings(PreferenceNotificationSettings {
            enabled: true,
            background_only: false,
            ..PreferenceNotificationSettings::default()
        })
        .expect("update runtime notification policy");
    assert_eq!(
        service
            .notify(event, WindowVisibility::Hidden)
            .await
            .expect("new policy is effective immediately"),
        NotificationDisposition::Submitted
    );
    assert_eq!(
        adapter.sent.lock().expect("fake notification lock").len(),
        1
    );
}
