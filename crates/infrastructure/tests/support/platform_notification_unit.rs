
use crate::platform::notification::NotifyRustAdapter;
use dustterm_application::platform::NotificationPort;
use dustterm_application::{AppError, platform::NotificationPayload};

#[tokio::test]
async fn adapter_rejects_unbounded_payload_without_touching_os() {
    let result = NotifyRustAdapter
        .send(NotificationPayload {
            title: "T".repeat(73),
            body: "body".to_owned(),
        })
        .await;
    assert!(matches!(result, Err(AppError::Invalid { .. })));
}

#[tokio::test]
async fn adapter_rejects_invalid_native_text() {
    let empty_title = NotifyRustAdapter
        .send(NotificationPayload {
            title: "  ".to_owned(),
            body: "body".to_owned(),
        })
        .await;
    let nul_body = NotifyRustAdapter
        .send(NotificationPayload {
            title: "Dustterm".to_owned(),
            body: "unsafe\0body".to_owned(),
        })
        .await;
    assert!(matches!(empty_title, Err(AppError::Invalid { .. })));
    assert!(matches!(nul_body, Err(AppError::Invalid { .. })));
}
