
use std::sync::Arc;

use dustterm_application::configuration_changes::{
    ConfigurationChangeEvent, ConfigurationChangeMessage, ConfigurationChangeRepository,
    ConfigurationChangeService,
};
use dustterm_domain::preferences::{
    ConfigurationIssue, ConfigurationMode, ConfigurationRecoveryState,
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

struct TestChangeRepository {
    sender: broadcast::Sender<ConfigurationChangeEvent>,
    recovery: ConfigurationRecoveryState,
}

impl ConfigurationChangeRepository for TestChangeRepository {
    fn subscribe_changes(&self) -> broadcast::Receiver<ConfigurationChangeEvent> {
        self.sender.subscribe()
    }

    fn recovery_state(&self) -> ConfigurationRecoveryState {
        self.recovery.clone()
    }
}

fn test_service() -> (
    ConfigurationChangeService,
    broadcast::Sender<ConfigurationChangeEvent>,
) {
    let (sender, _) = broadcast::channel(1);
    let repository = Arc::new(TestChangeRepository {
        sender: sender.clone(),
        recovery: ConfigurationRecoveryState {
            mode: ConfigurationMode::ReadOnlyRecovery,
            issues: vec![ConfigurationIssue {
                relative_path: "settings.toml".to_owned(),
                kind: dustterm_domain::preferences::ConfigurationIssueKind::MalformedToml,
                line: Some(2),
                column: Some(1),
            }],
        },
    });
    (ConfigurationChangeService::new(repository), sender)
}

fn test_event() -> ConfigurationChangeEvent {
    ConfigurationChangeEvent {
        relative_paths: vec!["settings.toml".to_owned()],
        recovery_state: ConfigurationRecoveryState {
            mode: ConfigurationMode::ReadWrite,
            issues: Vec::new(),
        },
        full_rescan_required: false,
    }
}

#[tokio::test]
async fn cancellation_stops_a_pending_configuration_receive() {
    let (service, _) = test_service();
    let mut subscription = service.subscribe();
    let cancellation = CancellationToken::new();
    cancellation.cancel();

    assert_eq!(
        subscription.recv(cancellation).await,
        ConfigurationChangeMessage::Cancelled
    );
}

#[tokio::test]
async fn lag_requests_rescan_and_exposes_current_recovery_state() {
    let (service, sender) = test_service();
    let mut subscription = service.subscribe();
    sender.send(test_event()).unwrap();
    sender.send(test_event()).unwrap();

    assert_eq!(
        subscription.recv(CancellationToken::new()).await,
        ConfigurationChangeMessage::RescanRequired
    );
    assert_eq!(
        service.recovery_state().mode,
        ConfigurationMode::ReadOnlyRecovery
    );
}
