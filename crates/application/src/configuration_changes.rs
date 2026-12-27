//! Port that reports configuration changes made outside the program; open drafts are kept.

use std::sync::Arc;

use dustterm_domain::preferences::ConfigurationRecoveryState;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigurationChangeEvent {
    pub relative_paths: Vec<String>,
    pub recovery_state: ConfigurationRecoveryState,
    pub full_rescan_required: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConfigurationChangeMessage {
    Changed(ConfigurationChangeEvent),
    RescanRequired,
    Cancelled,
    Closed,
}

pub trait ConfigurationChangeRepository: Send + Sync + 'static {
    fn subscribe_changes(&self) -> broadcast::Receiver<ConfigurationChangeEvent>;

    fn recovery_state(&self) -> ConfigurationRecoveryState;
}

#[derive(Clone)]
pub struct ConfigurationChangeService {
    repository: Arc<dyn ConfigurationChangeRepository>,
}

impl ConfigurationChangeService {
    pub fn new(repository: Arc<dyn ConfigurationChangeRepository>) -> Self {
        Self { repository }
    }

    pub fn subscribe(&self) -> ConfigurationChangeSubscription {
        ConfigurationChangeSubscription {
            receiver: self.repository.subscribe_changes(),
        }
    }

    pub fn recovery_state(&self) -> ConfigurationRecoveryState {
        self.repository.recovery_state()
    }
}

pub struct ConfigurationChangeSubscription {
    receiver: broadcast::Receiver<ConfigurationChangeEvent>,
}

impl ConfigurationChangeSubscription {
    pub async fn recv(&mut self, cancellation: CancellationToken) -> ConfigurationChangeMessage {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => ConfigurationChangeMessage::Cancelled,
            result = self.receiver.recv() => match result {
                Ok(event) => ConfigurationChangeMessage::Changed(event),
                Err(broadcast::error::RecvError::Lagged(_)) => ConfigurationChangeMessage::RescanRequired,
                Err(broadcast::error::RecvError::Closed) => ConfigurationChangeMessage::Closed,
            },
        }
    }
}
