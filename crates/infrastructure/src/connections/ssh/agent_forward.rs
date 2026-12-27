//! SSH agent forwarding with limits.

use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use dustterm_application::{AppError, AppResult, connections::AsyncDuplex};
use russh::{
    Channel, ChannelOpenFailure,
    client::{ChannelOpenHandle, Msg},
};
use tokio::sync::Semaphore;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const MAX_AGENT_CHANNELS: usize = 16;
const AGENT_BUFFER_BYTES: usize = 16 * 1024;
const AGENT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(windows)]
const WINDOWS_ERROR_PIPE_BUSY: i32 = 231;

type AgentConnectFuture = Pin<Box<dyn Future<Output = io::Result<Box<dyn AsyncDuplex>>> + Send>>;
type AgentConnector = dyn Fn() -> AgentConnectFuture + Send + Sync;

pub(super) struct AgentForward {
    enabled: bool,
    state: Mutex<AgentState>,
    cancel: CancellationToken,
    tasks: TaskTracker,
    permits: Arc<Semaphore>,
    connector: Arc<AgentConnector>,
}

#[derive(Default)]
struct AgentState {
    grants: usize,
    closed: bool,
    current: Option<Arc<AgentEpoch>>,
    retired: Vec<Arc<AgentEpoch>>,
}

struct AgentEpoch {
    cancel: CancellationToken,
    tasks: TaskTracker,
}

impl AgentEpoch {
    fn new(parent: &CancellationToken) -> Arc<Self> {
        Arc::new(Self {
            cancel: parent.child_token(),
            tasks: TaskTracker::new(),
        })
    }

    fn retire(&self) {
        self.cancel.cancel();
        self.tasks.close();
    }
}

pub(in crate::connections) struct AgentGrant {
    owner: Arc<AgentForward>,
    retired: Mutex<Option<Vec<Arc<AgentEpoch>>>>,
}

impl AgentGrant {
    pub(in crate::connections) fn revoke(&self) {
        let mut retired = self
            .retired
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if retired.is_none() {
            *retired = Some(self.owner.revoke());
        }
    }

    pub(in crate::connections) async fn close_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> AppResult<()> {
        self.revoke();
        let epochs = self
            .retired
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
            .unwrap_or_default();
        for epoch in epochs {
            tokio::time::timeout_at(deadline, epoch.tasks.wait())
                .await
                .map_err(|_| AppError::timeout("SSH Agent PTY forwarding task cleanup"))?;
        }
        Ok(())
    }
}

impl Drop for AgentGrant {
    fn drop(&mut self) {
        self.revoke();
    }
}

impl AgentForward {
    pub(super) fn new(enabled: bool) -> Arc<Self> {
        Self::with_connector(enabled, Arc::new(system_agent_connector))
    }

    fn with_connector(enabled: bool, connector: Arc<AgentConnector>) -> Arc<Self> {
        Arc::new(Self {
            enabled,
            state: Mutex::new(AgentState::default()),
            cancel: CancellationToken::new(),
            tasks: TaskTracker::new(),
            permits: Arc::new(Semaphore::new(MAX_AGENT_CHANNELS)),
            connector,
        })
    }

    pub(super) fn arm(self: &Arc<Self>) -> Option<Arc<AgentGrant>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if !self.enabled || state.closed {
            return None;
        }
        state.grants = state.grants.checked_add(1)?;
        if state.current.is_none() {
            state.current = Some(AgentEpoch::new(&self.cancel));
        }
        Some(Arc::new(AgentGrant {
            owner: Arc::clone(self),
            retired: Mutex::new(None),
        }))
    }

    fn revoke(&self) -> Vec<Arc<AgentEpoch>> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.grants = state.grants.saturating_sub(1);
        state.retired.retain(|epoch| !epoch.tasks.is_empty());
        if let Some(epoch) = state.current.take() {
            epoch.retire();
            state.retired.push(epoch);
        }
        if state.grants > 0 && !state.closed {
            state.current = Some(AgentEpoch::new(&self.cancel));
        }
        state.retired.clone()
    }

    pub(super) fn accept(&self, channel: Channel<Msg>, reply: ChannelOpenHandle) {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let Some(epoch) = state
            .current
            .as_ref()
            .filter(|_| self.enabled && state.grants > 0 && !state.closed)
            .cloned()
        else {
            drop(state);
            drop(reply);
            return;
        };
        let Ok(permit) = Arc::clone(&self.permits).try_acquire_owned() else {
            drop(state);
            drop(reply);
            return;
        };
        let cancel = epoch.cancel.clone();
        let connector = Arc::clone(&self.connector);
        self.tasks.spawn(epoch.tasks.track_future(async move {
            let _permit = permit;
            let connected = tokio::select! {
                _ = cancel.cancelled() => return,
                result = tokio::time::timeout(AGENT_CONNECT_TIMEOUT, connector()) => match result {
                    Ok(result) => result,
                    Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "SSH Agent connection timed out")),
                },
            };
            let mut agent = match connected {
                Ok(agent) => agent,
                Err(error) => {
                    tracing::debug!(kind = ?error.kind(), "The SSH Agent connection is unavailable; the forwarding channel was refused");
                    tokio::select! {
                        _ = cancel.cancelled() => {},
                        () = reply.reject(ChannelOpenFailure::ConnectFailed) => {},
                    }
                    return;
                }
            };
            tokio::select! {
                _ = cancel.cancelled() => return,
                () = reply.accept() => {},
            }
            let mut remote = channel.into_stream();
            bridge(&mut remote, &mut agent, &cancel).await;
        }));
    }

    pub(super) fn cancel(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.closed = true;
        self.cancel.cancel();
        if let Some(epoch) = state.current.as_ref() {
            epoch.retire();
        }
        self.tasks.close();
    }

    pub(super) async fn close_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.cancel();
        tokio::time::timeout_at(deadline, self.tasks.wait())
            .await
            .map_err(|_| AppError::timeout("SSH Agent forwarding task cleanup"))
    }
}

fn system_agent_connector() -> AgentConnectFuture {
    Box::pin(async {
        connect_system_agent()
            .await
            .map(|agent| Box::new(agent) as Box<dyn AsyncDuplex>)
    })
}

async fn bridge<A, B>(remote: &mut A, agent: &mut B, cancel: &CancellationToken)
where
    A: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    B: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    tokio::select! {
        _ = cancel.cancelled() => {},
        result = tokio::io::copy_bidirectional_with_sizes(remote, agent, AGENT_BUFFER_BYTES, AGENT_BUFFER_BYTES) => {
            if let Err(error) = result {
                tracing::debug!(kind = ?error.kind(), "The SSH Agent forwarding channel ended");
            }
        },
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/ssh_agent_forward_lifecycle.rs"]
mod tests;

#[cfg(windows)]
async fn connect_system_agent() -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    connect_named_agent(r"\\.\pipe\openssh-ssh-agent").await
}

#[cfg(windows)]
async fn connect_named_agent(
    path: &str,
) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    loop {
        match tokio::net::windows::named_pipe::ClientOptions::new().open(path) {
            Ok(agent) => return Ok(agent),
            Err(error) if error.raw_os_error() == Some(WINDOWS_ERROR_PIPE_BUSY) => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(unix)]
async fn connect_system_agent() -> io::Result<tokio::net::UnixStream> {
    let path = std::env::var_os("SSH_AUTH_SOCK")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "SSH_AUTH_SOCK unavailable"))?;
    tokio::net::UnixStream::connect(path).await
}
