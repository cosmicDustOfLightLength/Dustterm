//! Ties an SSH session channel and its own connection to one way of closing.

use std::sync::Arc;

use async_trait::async_trait;
use dustterm_domain::sessions::{SessionExitStatus, TerminalSize};
use tokio::time::Instant;

use super::RemoteConnectionLease;
use crate::{AppResult, sessions::SessionTransportControl};

pub struct LeasedSessionTransportControl {
    channel: Arc<dyn SessionTransportControl>,
    lease: RemoteConnectionLease,
    close_reason: &'static str,
}

impl LeasedSessionTransportControl {
    pub fn new(
        channel: Arc<dyn SessionTransportControl>,
        lease: RemoteConnectionLease,
        close_reason: &'static str,
    ) -> Self {
        Self {
            channel,
            lease,
            close_reason,
        }
    }
}

#[async_trait]
impl SessionTransportControl for LeasedSessionTransportControl {
    async fn resize(&self, size: TerminalSize) -> AppResult<()> {
        self.channel.resize(size).await
    }

    async fn close_until(&self, deadline: Instant) -> AppResult<()> {
        let channel_result = self.channel.close_until(deadline).await;
        let lease_result = self.lease.close_until(deadline, self.close_reason).await;
        match (channel_result, lease_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
            (Err(error), Err(lease_error)) => Err(error.with_source(lease_error)),
        }
    }

    async fn wait_exit(&self) -> AppResult<SessionExitStatus> {
        self.channel.wait_exit().await
    }
}
