
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{SerialPortDescriptor, SerialPortRepository, SerialPortService},
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

struct FakeSerialPortRepository {
    calls: AtomicUsize,
    fail: bool,
}

struct WaitingSerialPortRepository {
    started: Notify,
}

#[async_trait]
impl SerialPortRepository for WaitingSerialPortRepository {
    async fn list(&self, cancel: CancellationToken) -> AppResult<Vec<SerialPortDescriptor>> {
        self.started.notify_one();
        cancel.cancelled().await;
        Err(AppError::cancelled("Test text"))
    }
}

#[async_trait]
impl SerialPortRepository for FakeSerialPortRepository {
    async fn list(&self, cancel: CancellationToken) -> AppResult<Vec<SerialPortDescriptor>> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Test text 2"));
        }
        if self.fail {
            return Err(AppError::infrastructure("Test text 3"));
        }
        Ok(vec![SerialPortDescriptor {
            name: "COM17".to_owned(),
            manufacturer: Some("Test vendor".to_owned()),
            product: Some("Test adapter".to_owned()),
            vendor_id: Some(0x1234),
            product_id: Some(0x5678),
            busy: false,
        }])
    }
}

#[tokio::test]
async fn lists_platform_descriptors_without_rewriting_identity() {
    let repository = Arc::new(FakeSerialPortRepository {
        calls: AtomicUsize::new(0),
        fail: false,
    });
    let service = SerialPortService::new(repository.clone());

    let ports = service
        .list(CancellationToken::new())
        .await
        .expect("serial directory is available");

    assert_eq!(ports.len(), 1);
    assert_eq!(ports[0].name, "COM17");
    assert_eq!(ports[0].manufacturer.as_deref(), Some("Test vendor"));
    assert_eq!(ports[0].product.as_deref(), Some("Test adapter"));
    assert_eq!(ports[0].vendor_id, Some(0x1234));
    assert_eq!(ports[0].product_id, Some(0x5678));
    assert_eq!(repository.calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn does_not_enumerate_after_request_was_cancelled() {
    let repository = Arc::new(FakeSerialPortRepository {
        calls: AtomicUsize::new(0),
        fail: false,
    });
    let service = SerialPortService::new(repository.clone());
    let cancel = CancellationToken::new();
    cancel.cancel();

    let error = service.list(cancel).await.expect_err("cancel is respected");

    assert_eq!(error.public_code().as_str(), "cancelled");
    assert_eq!(repository.calls.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn forwards_cancellation_to_an_in_flight_enumeration() {
    let repository = Arc::new(WaitingSerialPortRepository {
        started: Notify::new(),
    });
    let service = SerialPortService::new(repository.clone());
    let cancel = CancellationToken::new();
    let task = {
        let service = service.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move { service.list(cancel).await })
    };

    repository.started.notified().await;
    cancel.cancel();
    let error = task
        .await
        .expect("enumeration task joins")
        .expect_err("cancelled enumeration is not a successful empty list");

    assert_eq!(error.public_code().as_str(), "cancelled");
}

#[tokio::test]
async fn preserves_repository_failure_category() {
    let repository = Arc::new(FakeSerialPortRepository {
        calls: AtomicUsize::new(0),
        fail: true,
    });
    let service = SerialPortService::new(repository.clone());

    let error = service
        .list(CancellationToken::new())
        .await
        .expect_err("repository failure is surfaced");

    assert_eq!(error.public_code().as_str(), "infrastructure");
    assert_eq!(repository.calls.load(Ordering::Relaxed), 1);
}
