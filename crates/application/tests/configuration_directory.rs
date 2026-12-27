
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use dustterm_application::configuration_directory::ConfigurationDirectoryPort;
use dustterm_application::{
    AppError, AppResult, ConfigurationDirectoryKind, ConfigurationDirectoryService,
    OpenConfigurationDirectoryResult,
};
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct FakeDirectoryPort {
    calls: Mutex<Vec<ConfigurationDirectoryKind>>,
}

#[async_trait]
impl ConfigurationDirectoryPort for FakeDirectoryPort {
    async fn request_open(
        &self,
        kind: ConfigurationDirectoryKind,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Test text"));
        }
        self.calls.lock().expect("calls mutex").push(kind);
        Ok(())
    }
}

#[tokio::test]
async fn returns_request_accepted_for_fixed_snippets_kind() {
    let port = Arc::new(FakeDirectoryPort::default());
    let service = ConfigurationDirectoryService::new(port.clone());

    let result = service
        .open(
            ConfigurationDirectoryKind::Snippets,
            CancellationToken::new(),
        )
        .await
        .expect("open request");

    assert_eq!(
        result,
        OpenConfigurationDirectoryResult::RequestAccepted {
            kind: ConfigurationDirectoryKind::Snippets,
        }
    );
    assert_eq!(
        *port.calls.lock().expect("calls mutex"),
        [ConfigurationDirectoryKind::Snippets]
    );
}

#[tokio::test]
async fn opens_the_fixed_configuration_root_kind() {
    let port = Arc::new(FakeDirectoryPort::default());
    let service = ConfigurationDirectoryService::new(port.clone());

    let result = service
        .open(ConfigurationDirectoryKind::Root, CancellationToken::new())
        .await
        .expect("open request");

    assert_eq!(
        result,
        OpenConfigurationDirectoryResult::RequestAccepted {
            kind: ConfigurationDirectoryKind::Root,
        }
    );
    assert_eq!(
        *port.calls.lock().expect("calls mutex"),
        [ConfigurationDirectoryKind::Root]
    );
}

#[tokio::test]
async fn cancellation_prevents_open_request() {
    let port = Arc::new(FakeDirectoryPort::default());
    let service = ConfigurationDirectoryService::new(port.clone());
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    assert!(
        service
            .open(ConfigurationDirectoryKind::Snippets, cancellation)
            .await
            .is_err()
    );
    assert!(port.calls.lock().expect("calls mutex").is_empty());
}
