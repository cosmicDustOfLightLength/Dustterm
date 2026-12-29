//! Interactive terminals in containers.

use std::{collections::BTreeMap, ffi::OsString, sync::Arc, time::Duration};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{
        ConnectionIntent, RemoteConnectionLease, RemoteConnectionService, TerminalOpenRequest,
    },
    sessions::{
        SessionOpenCleanupOwner, SessionTransport, SessionTransportFactory,
        SessionTransportOpenError,
    },
};
use dustterm_domain::{
    files::ContainerRuntime,
    sessions::{ContainerSessionTarget, LocalSessionTarget, SessionTarget, TerminalSize},
};
use tokio_util::sync::CancellationToken;

use crate::{connections::attach_owned_ssh_lease, local_pty::LocalPtySessionTransportFactory};

const LEASE_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);

struct ContainerLeaseCleanupOwner {
    lease: RemoteConnectionLease,
}

#[async_trait]
impl SessionOpenCleanupOwner for ContainerLeaseCleanupOwner {
    async fn close_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.lease
            .close_until(deadline, "container session transport open failed")
            .await
    }
}

pub struct ContainerSessionTransportFactory {
    local: LocalPtySessionTransportFactory,
    connections: Arc<dyn RemoteConnectionService>,
}

impl ContainerSessionTransportFactory {
    pub fn new(connections: Arc<dyn RemoteConnectionService>) -> Self {
        Self {
            local: LocalPtySessionTransportFactory::new(),
            connections,
        }
    }
}

#[async_trait]
impl SessionTransportFactory for ContainerSessionTransportFactory {
    async fn open(
        &self,
        target: &SessionTarget,
        size: TerminalSize,
        cancellation: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        let SessionTarget::Container(target) = target else {
            return Err(AppError::unsupported("The container terminal provider does not support this session target").into());
        };
        validate_container_target(target)?;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Creating the container terminal was cancelled").into());
        }

        match target.host_id.as_ref() {
            None => {
                let local_target = SessionTarget::Local(LocalSessionTarget {
                    program: runtime_program(target.runtime).into(),
                    args: runtime_arguments(target),
                    working_directory: None,
                    environment: BTreeMap::new(),
                });
                self.local.open(&local_target, size, cancellation).await
            }
            Some(host_id) => self.open_remote(target, host_id, size, cancellation).await,
        }
    }
}

impl ContainerSessionTransportFactory {
    async fn open_remote(
        &self,
        target: &ContainerSessionTarget,
        host_id: &dustterm_domain::identity::HostId,
        size: TerminalSize,
        cancellation: CancellationToken,
    ) -> Result<SessionTransport, SessionTransportOpenError> {
        let arguments = runtime_arguments(target)
            .into_iter()
            .map(|argument| {
                argument
                    .into_string()
                    .map_err(|_| AppError::invalid("The remote container command contains a non-UTF-8 argument"))
            })
            .collect::<AppResult<Vec<_>>>()?;
        let lease = self
            .connections
            .connect(
                host_id.clone(),
                ConnectionIntent::Terminal,
                cancellation.clone(),
            )
            .await?;
        if cancellation.is_cancelled() {
            return Err(close_failed_lease(lease, AppError::cancelled("Creating the container terminal was cancelled")).await);
        }
        match lease
            .open_terminal(
                TerminalOpenRequest {
                    plain_shell: false,
                    term: "xterm-256color".to_owned(),
                    size,
                    environment: BTreeMap::new(),
                    command: None,
                    program: Some(runtime_program(target.runtime).to_owned()),
                    args: arguments,
                    working_directory: None,
                },
                cancellation.clone(),
            )
            .await
        {
            Ok(transport) => Ok(attach_owned_ssh_lease(
                transport,
                lease,
                "remote container terminal session closed",
            )),
            Err(error) => Err(close_failed_lease(lease, error).await),
        }
    }
}

fn validate_container_target(target: &ContainerSessionTarget) -> AppResult<()> {
    let mut chars = target.container_id.chars();
    if !chars
        .next()
        .is_some_and(|character| character.is_ascii_alphanumeric())
        || target.container_id.len() > 128
        || !chars.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
        })
    {
        return Err(AppError::invalid("The container identifier format is invalid"));
    }
    if target.command.is_empty()
        || target.command.iter().any(|argument| {
            argument.is_empty() || argument.to_string_lossy().chars().any(char::is_control)
        })
    {
        return Err(AppError::invalid("The container exec command is invalid"));
    }
    Ok(())
}

fn runtime_program(runtime: ContainerRuntime) -> &'static str {
    match runtime {
        ContainerRuntime::Docker => "docker",
        ContainerRuntime::Podman => "podman",
    }
}

fn runtime_arguments(target: &ContainerSessionTarget) -> Vec<OsString> {
    let mut arguments = vec![
        OsString::from("exec"),
        OsString::from("--interactive"),
        OsString::from("--tty"),
        OsString::from(&target.container_id),
    ];
    arguments.extend(target.command.iter().cloned());
    arguments
}

async fn close_failed_lease(
    lease: RemoteConnectionLease,
    error: AppError,
) -> SessionTransportOpenError {
    match lease
        .close_until(
            tokio::time::Instant::now() + LEASE_CLEANUP_TIMEOUT,
            "Creating the container terminal failed",
        )
        .await
    {
        Ok(()) => SessionTransportOpenError::new(error),
        Err(cleanup) => SessionTransportOpenError::with_cleanup(
            error.with_source(cleanup),
            Arc::new(ContainerLeaseCleanupOwner { lease }),
        ),
    }
}
