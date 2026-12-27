//! Tests a connection that is not saved.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::probe::{
        ConnectionProbeBackend, ConnectionProbeOutcome, ConnectionProbeTarget, ProbeCredential,
        ProbeCredentialMaterial, ProbeVerificationLevel,
        SftpProbeStatus,
    },
    connections::{
        ChannelLane, ConnectionIntent, CredentialResolver, HostConnectionRepository,
        KnownHostsRepository, OpenSftpRequest, RemoteConnectionLease, RemoteConnectionService,
        ResolvedCredential,
    },
    sessions::{
        DEFAULT_SESSION_CLOSE_BUDGET, SessionOpenCleanupOwner, SessionTransportControl,
        SessionTransportFactory, SessionTransportOpenError,
    },
};
use dustterm_domain::{
    connections::{HostConnectionProfile, RemoteProtocol},
    files::RemotePath,
    sessions::{SessionTarget, TelnetSessionTarget, TerminalSize},
};
use russh_sftp::{
    client::{SftpSession, error::Error as SftpError},
    protocol::StatusCode,
};
use tokio::{
    sync::{Mutex, oneshot},
    time::timeout_at,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use zeroize::Zeroizing;

use super::{RusshRemoteConnectionDependencies, RusshRemoteConnectionService};

#[derive(Clone)]
pub struct SystemConnectionProbe {
    credentials: Arc<dyn CredentialResolver>,
    known_hosts: Arc<dyn KnownHostsRepository>,
    transports: Arc<dyn SessionTransportFactory>,
    workers: Arc<ProbeWorkerSupervisor>,
    pending_cleanup: Arc<ProbeCleanupRegistry>,
}

#[derive(Clone)]
struct ProbeWorkerSupervisor {
    state: Arc<StdMutex<ProbeWorkerState>>,
    tasks: TaskTracker,
}

#[derive(Default)]
struct ProbeWorkerState {
    accepting: bool,
    next_id: u64,
    active: BTreeMap<u64, CancellationToken>,
}

#[derive(Clone, Copy)]
struct ProbeDeadlines {
    operation: tokio::time::Instant,
    cleanup: tokio::time::Instant,
}

impl ProbeDeadlines {
    fn from_timeout(timeout: Duration) -> Self {
        let operation = tokio::time::Instant::now() + timeout;
        Self {
            operation,
            cleanup: operation + DEFAULT_SESSION_CLOSE_BUDGET,
        }
    }
}

impl ProbeWorkerSupervisor {
    fn new() -> Self {
        Self {
            state: Arc::new(StdMutex::new(ProbeWorkerState {
                accepting: true,
                ..ProbeWorkerState::default()
            })),
            tasks: TaskTracker::new(),
        }
    }

    fn spawn<T, F>(
        &self,
        cancellation: CancellationToken,
        future: F,
    ) -> AppResult<oneshot::Receiver<AppResult<T>>>
    where
        T: Send + 'static,
        F: std::future::Future<Output = AppResult<T>> + Send + 'static,
    {
        let (sender, receiver) = oneshot::channel();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !state.accepting {
            return Err(AppError::cancelled("The application is closing; new connection tests are refused"));
        }
        let worker_id = state.next_id;
        state.next_id = state
            .next_id
            .checked_add(1)
            .ok_or_else(|| AppError::infrastructure("The connection test worker identifiers are exhausted"))?;
        state.active.insert(worker_id, cancellation);

        let supervisor = self.clone();
        self.tasks.spawn(async move {
            let _completion = ProbeWorkerCompletion {
                supervisor,
                worker_id,
            };
            let result = future.await;
            let _ = sender.send(result);
        });
        Ok(receiver)
    }

    fn begin_shutdown(&self) {
        let cancellations = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.accepting = false;
            state.active.values().cloned().collect::<Vec<_>>()
        };
        self.tasks.close();
        for cancellation in cancellations {
            cancellation.cancel();
        }
    }

    async fn wait_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        timeout_at(deadline, self.tasks.wait())
            .await
            .map_err(|_| AppError::timeout("Connection test worker cleanup"))
    }

    fn finish(&self, worker_id: u64) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.active.remove(&worker_id);
    }
}

struct ProbeWorkerCompletion {
    supervisor: ProbeWorkerSupervisor,
    worker_id: u64,
}

impl Drop for ProbeWorkerCompletion {
    fn drop(&mut self) {
        self.supervisor.finish(self.worker_id);
    }
}

#[derive(Default)]
struct ProbeCleanupRegistry {
    owners: Mutex<Vec<PendingProbeCleanup>>,
}

enum PendingProbeCleanup {
    Open(Arc<dyn SessionOpenCleanupOwner>),
    Transport(Arc<dyn SessionTransportControl>),
    Ssh(Arc<RusshRemoteConnectionService>),
}

impl PendingProbeCleanup {
    async fn close_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        match self {
            Self::Open(owner) => owner.close_until(deadline).await,
            Self::Transport(control) => control.close_until(deadline).await,
            Self::Ssh(service) => service.shutdown_until(deadline).await,
        }
    }
}

impl ProbeCleanupRegistry {
    async fn retain(&self, owner: PendingProbeCleanup) {
        self.owners.lock().await.push(owner);
    }

    async fn shutdown_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        let owners = {
            let mut owners = self.owners.lock().await;
            std::mem::take(&mut *owners)
        };
        let mut remaining = Vec::new();
        let mut errors: Option<AppError> = None;
        let mut owners = owners.into_iter();

        while let Some(owner) = owners.next() {
            if tokio::time::Instant::now() >= deadline {
                errors = append_cleanup_error(errors, AppError::timeout("Connection test resource cleanup"));
                remaining.push(owner);
                remaining.extend(owners);
                break;
            }
            if let Err(error) = owner.close_until(deadline).await {
                errors = append_cleanup_error(errors, error);
                remaining.push(owner);
            }
        }

        let mut shared = self.owners.lock().await;
        remaining.append(&mut *shared);
        *shared = remaining;
        if !shared.is_empty() {
            errors = append_cleanup_error(
                errors,
                AppError::conflict("Resources are still waiting for cleanup while the connection test closes"),
            );
        }
        errors.map_or(Ok(()), Err)
    }
}

impl SystemConnectionProbe {
    pub fn new(
        credentials: Arc<dyn CredentialResolver>,
        known_hosts: Arc<dyn KnownHostsRepository>,
        transports: Arc<dyn SessionTransportFactory>,
    ) -> Self {
        Self {
            credentials,
            known_hosts,
            transports,
            workers: Arc::new(ProbeWorkerSupervisor::new()),
            pending_cleanup: Arc::new(ProbeCleanupRegistry::default()),
        }
    }

    pub async fn shutdown_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.workers.begin_shutdown();
        self.workers.wait_until(deadline).await?;
        self.pending_cleanup.shutdown_until(deadline).await
    }

    async fn probe_inner(
        &self,
        target: ConnectionProbeTarget,
        caller_cancellation: CancellationToken,
        deadlines: ProbeDeadlines,
    ) -> AppResult<ConnectionProbeOutcome> {
        if caller_cancellation.is_cancelled() {
            return Err(AppError::cancelled("The connection test was cancelled"));
        }
        let operation_cancellation = caller_cancellation.child_token();
        let operation_token = operation_cancellation.clone();
        let operation = async move {
            match target.profile.protocol {
                RemoteProtocol::Ssh | RemoteProtocol::Sftp => {
                    self.probe_ssh(target, operation_token.clone(), deadlines)
                        .await
                }
                RemoteProtocol::Telnet | RemoteProtocol::Serial => {
                    self.probe_terminal_transport(target, operation_token.clone(), deadlines)
                        .await
                }
            }
        };
        tokio::pin!(operation);
        let result = tokio::select! {
            biased;
            _ = caller_cancellation.cancelled() => {
                operation_cancellation.cancel();
                operation.as_mut().await
            }
            _ = tokio::time::sleep_until(deadlines.operation) => {
                operation_cancellation.cancel();
                operation.as_mut().await
            }
            result = operation.as_mut() => result,
        };

        if caller_cancellation.is_cancelled() {
            Err(AppError::cancelled("The connection test was cancelled"))
        } else if operation_cancellation.is_cancelled()
            || tokio::time::Instant::now() >= deadlines.operation
        {
            Err(AppError::timeout("Connection test"))
        } else {
            result
        }
    }

    async fn probe_ssh(
        &self,
        mut target: ConnectionProbeTarget,
        cancellation: CancellationToken,
        deadlines: ProbeDeadlines,
    ) -> AppResult<ConnectionProbeOutcome> {
        let credentials: Arc<dyn CredentialResolver> = Arc::new(ProbeCredentialResolver {
            saved: Arc::clone(&self.credentials),
            transient: std::mem::take(&mut target.transient_credentials),
        });
        let hosts: Arc<dyn HostConnectionRepository> = Arc::new(ProbeHostRepository {
            profile: target.profile.clone(),
        });
        let service = create_ssh_service(hosts, credentials, Arc::clone(&self.known_hosts));
        let result = connect_and_check_sftp(
            service.as_ref(),
            &target.profile,
            target.sftp_remote_start_directory.as_ref(),
            target.check_optional_sftp,
            &cancellation,
            deadlines,
        )
        .await;
        let shutdown = self.close_ssh_service(&service, deadlines.cleanup).await;
        combine_cleanup(result, shutdown)
    }

    async fn probe_terminal_transport(
        &self,
        target: ConnectionProbeTarget,
        cancellation: CancellationToken,
        deadlines: ProbeDeadlines,
    ) -> AppResult<ConnectionProbeOutcome> {
        let (session_target, level) = match target.profile.protocol {
            RemoteProtocol::Telnet => (
                SessionTarget::Telnet(TelnetSessionTarget {
                    host: target.profile.endpoint.host,
                    port: target.profile.endpoint.port,
                }),
                ProbeVerificationLevel::TelnetTransportConnected,
            ),
            RemoteProtocol::Serial => (
                SessionTarget::Serial(
                    target
                        .serial
                        .ok_or_else(|| AppError::invalid("The serial connection parameters are incomplete"))?,
                ),
                ProbeVerificationLevel::SerialDeviceOpened,
            ),
            _ => return Err(AppError::invalid("The terminal transport probe protocol does not match")),
        };
        let size = TerminalSize::new(80, 24, 0, 0)
            .map_err(|_| AppError::invalid("The connection test terminal size is invalid"))?;
        ensure_probe_active(&cancellation, deadlines.operation)?;
        let transport = match self
            .transports
            .open(&session_target, size, cancellation.clone())
            .await
        {
            Ok(transport) => transport,
            Err(error) => return self.finish_open_error(error, deadlines.cleanup).await,
        };

        let outcome =
            if cancellation.is_cancelled() || tokio::time::Instant::now() >= deadlines.operation {
                Err(AppError::cancelled("The connection test was cancelled"))
            } else {
                Ok(ConnectionProbeOutcome::Verified(level))
            };
        let control = Arc::clone(&transport.control);
        let cleanup = self.close_transport(control, deadlines.cleanup).await;
        drop(transport);
        combine_cleanup(outcome, cleanup)
    }

    async fn finish_open_error(
        &self,
        error: SessionTransportOpenError,
        deadline: tokio::time::Instant,
    ) -> AppResult<ConnectionProbeOutcome> {
        let (operation_error, cleanup_owner) = error.into_parts();
        let cleanup = match cleanup_owner {
            Some(owner) => {
                let result = owner.close_until(deadline).await;
                if result.is_err() {
                    self.pending_cleanup
                        .retain(PendingProbeCleanup::Open(owner))
                        .await;
                }
                result
            }
            None => Ok(()),
        };
        combine_cleanup(Err(operation_error), cleanup)
    }

    async fn close_transport(
        &self,
        control: Arc<dyn SessionTransportControl>,
        deadline: tokio::time::Instant,
    ) -> AppResult<()> {
        let result = control.close_until(deadline).await;
        if result.is_err() {
            self.pending_cleanup
                .retain(PendingProbeCleanup::Transport(control))
                .await;
        }
        result
    }

    async fn close_ssh_service(
        &self,
        service: &Arc<RusshRemoteConnectionService>,
        deadline: tokio::time::Instant,
    ) -> AppResult<()> {
        let result = service.shutdown_until(deadline).await;
        if result.is_err() {
            self.pending_cleanup
                .retain(PendingProbeCleanup::Ssh(Arc::clone(service)))
                .await;
        }
        result
    }
}

#[async_trait]
impl ConnectionProbeBackend for SystemConnectionProbe {
    async fn probe(
        &self,
        target: ConnectionProbeTarget,
        cancellation: CancellationToken,
    ) -> AppResult<ConnectionProbeOutcome> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The connection test was cancelled"));
        }
        let deadlines = ProbeDeadlines::from_timeout(target.timeout);
        let worker_cancellation = cancellation.child_token();
        let mut cancellation_guard = CancelWorkerOnDrop {
            token: worker_cancellation.clone(),
            completed: false,
        };
        let worker = self.clone();
        let worker_token = worker_cancellation.clone();
        let result_receiver = self.workers.spawn(worker_cancellation, async move {
            worker.probe_inner(target, worker_token, deadlines).await
        })?;
        let result = result_receiver
            .await
            .map_err(|_| AppError::infrastructure("The connection test worker ended unexpectedly"))?;
        cancellation_guard.completed = true;
        result
    }
}

struct CancelWorkerOnDrop {
    token: CancellationToken,
    completed: bool,
}

impl Drop for CancelWorkerOnDrop {
    fn drop(&mut self) {
        if !self.completed {
            self.token.cancel();
        }
    }
}

struct ProbeHostRepository {
    profile: HostConnectionProfile,
}

#[async_trait]
impl HostConnectionRepository for ProbeHostRepository {
    async fn load(
        &self,
        host_id: &dustterm_domain::identity::HostId,
    ) -> AppResult<HostConnectionProfile> {
        if host_id == &self.profile.host_id {
            Ok(self.profile.clone())
        } else {
            Err(AppError::not_found("The temporary connection target does not exist"))
        }
    }
}

struct ProbeCredentialResolver {
    saved: Arc<dyn CredentialResolver>,
    transient: Vec<ProbeCredential>,
}

#[async_trait]
impl CredentialResolver for ProbeCredentialResolver {
    async fn unlock(&self, cancel: &CancellationToken) -> AppResult<()> {
        if self.transient.is_empty() {
            self.saved.unlock(cancel).await?;
        }
        Ok(())
    }

    async fn resolve(
        &self,
        reference: &dustterm_domain::connections::CredentialRef,
        cancel: &CancellationToken,
    ) -> AppResult<ResolvedCredential> {
        if let Some(credential) = self
            .transient
            .iter()
            .find(|credential| credential.reference == *reference)
        {
            return Ok(match &credential.material {
                ProbeCredentialMaterial::Password(secret) => {
                    ResolvedCredential::Password(Zeroizing::new(secret.as_str().to_owned()))
                }
                ProbeCredentialMaterial::PrivateKey(secret) => {
                    ResolvedCredential::PrivateKey(Zeroizing::new(secret.to_vec()))
                }
                ProbeCredentialMaterial::KeyPassphrase(secret) => {
                    ResolvedCredential::KeyPassphrase(Zeroizing::new(secret.as_str().to_owned()))
                }
            });
        }
        self.saved.resolve(reference, cancel).await
    }
}

fn create_ssh_service(
    hosts: Arc<dyn HostConnectionRepository>,
    credentials: Arc<dyn CredentialResolver>,
    known_hosts: Arc<dyn KnownHostsRepository>,
) -> Arc<RusshRemoteConnectionService> {
    Arc::new(RusshRemoteConnectionService::new(
        RusshRemoteConnectionDependencies {
            hosts,
            credentials,
            known_hosts,
        },
    ))
}

async fn connect_and_check_sftp(
    service: &dyn RemoteConnectionService,
    profile: &HostConnectionProfile,
    remote_start_directory: Option<&RemotePath>,
    check_optional_sftp: bool,
    cancellation: &CancellationToken,
    deadlines: ProbeDeadlines,
) -> AppResult<ConnectionProbeOutcome> {
    ensure_probe_active(cancellation, deadlines.operation)?;
    let lease = await_probe_operation(
        service.connect(
            profile.host_id.clone(),
            ConnectionIntent::Sftp,
            cancellation.clone(),
        ),
        cancellation,
        deadlines.operation,
        "SSH/SFTP authentication",
    )
    .await?;
    if profile.protocol != RemoteProtocol::Sftp {
        let result = if check_optional_sftp {
            let attempt =
                probe_sftp_directory(&lease, remote_start_directory, cancellation, deadlines).await;
            let outcome = match attempt.result {
                Ok(()) => Ok(ConnectionProbeOutcome::SshAuthenticated {
                    sftp: SftpProbeStatus::Available,
                }),
                Err(error)
                    if error.public_code() == dustterm_application::PublicErrorCode::Cancelled =>
                {
                    Err(error)
                }
                Err(error) => Ok(ConnectionProbeOutcome::SshAuthenticated {
                    sftp: SftpProbeStatus::Failed {
                        code: error.public_code(),
                        message: error.public_message(),
                    },
                }),
            };
            combine_cleanup(outcome, attempt.cleanup)
        } else {
            Ok(ConnectionProbeOutcome::Verified(
                ProbeVerificationLevel::SshAuthenticated,
            ))
        };
        let cleanup = lease
            .close_until(deadlines.cleanup, "connection probe complete")
            .await;
        return combine_cleanup(result, cleanup);
    }

    let attempt =
        probe_sftp_directory(&lease, remote_start_directory, cancellation, deadlines).await;
    let result = combine_cleanup(
        attempt.result.map(|_| {
            ConnectionProbeOutcome::Verified(ProbeVerificationLevel::SftpDirectoryAccessible)
        }),
        attempt.cleanup,
    );
    let lease_cleanup = lease
        .close_until(deadlines.cleanup, "connection probe complete")
        .await;
    combine_cleanup(result, lease_cleanup)
}

async fn probe_sftp_directory(
    lease: &RemoteConnectionLease,
    remote_start_directory: Option<&RemotePath>,
    cancellation: &CancellationToken,
    deadlines: ProbeDeadlines,
) -> SftpProbeAttempt {
    let channel = match await_probe_operation(
        lease.open_sftp(
            OpenSftpRequest {
                lane: ChannelLane::Bulk,
            },
            cancellation.clone(),
        ),
        cancellation,
        deadlines.operation,
        "SFTP subsystem",
    )
    .await
    {
        Ok(channel) => channel,
        Err(error) => return SftpProbeAttempt::failed(error),
    };
    let session = match await_probe_operation(
        async {
            SftpSession::new(channel).await.map_err(|error| {
                AppError::infrastructure_with_source("Initializing the SFTP subsystem failed", error)
            })
        },
        cancellation,
        deadlines.operation,
        "SFTP subsystem initialization",
    )
    .await
    {
        Ok(session) => session,
        Err(error) => return SftpProbeAttempt::failed(error),
    };
    let directory =
        remote_start_directory.map_or_else(|| "/".to_owned(), |path| path.as_str().to_owned());
    let result = await_probe_operation(
        async {
            session
                .read_dir(directory)
                .await
                .map(|_| ())
                .map_err(map_sftp_probe_error)
        },
        cancellation,
        deadlines.operation,
        "SFTP start directory read",
    )
    .await;
    let cleanup = close_probe_sftp_session(&session, deadlines.cleanup).await;
    SftpProbeAttempt { result, cleanup }
}

struct SftpProbeAttempt {
    result: AppResult<()>,
    cleanup: AppResult<()>,
}

impl SftpProbeAttempt {
    fn failed(error: AppError) -> Self {
        Self {
            result: Err(error),
            cleanup: Ok(()),
        }
    }
}

async fn close_probe_sftp_session(
    session: &SftpSession,
    cleanup_deadline: tokio::time::Instant,
) -> AppResult<()> {
    match timeout_at(cleanup_deadline, session.close()).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(AppError::infrastructure_with_source(
            "Closing the SFTP test channel failed",
            error,
        )),
        Err(_) => Err(AppError::timeout("SFTP test channel cleanup")),
    }
}

fn map_sftp_probe_error(error: SftpError) -> AppError {
    match &error {
        SftpError::Status(status) if status.status_code == StatusCode::NoSuchFile => {
            AppError::not_found("The SFTP start directory does not exist")
        }
        SftpError::Status(status) if status.status_code == StatusCode::PermissionDenied => {
            AppError::conflict("The SFTP start directory is not accessible")
        }
        _ => AppError::infrastructure_with_source("Reading the SFTP start directory failed", error),
    }
}

fn ensure_probe_active(
    cancellation: &CancellationToken,
    operation_deadline: tokio::time::Instant,
) -> AppResult<()> {
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("The connection test was cancelled"));
    }
    if tokio::time::Instant::now() >= operation_deadline {
        return Err(AppError::timeout("Connection test"));
    }
    Ok(())
}

async fn await_probe_operation<T, F>(
    future: F,
    cancellation: &CancellationToken,
    deadline: tokio::time::Instant,
    operation_name: &'static str,
) -> AppResult<T>
where
    F: std::future::Future<Output = AppResult<T>>,
{
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(AppError::cancelled("The connection test was cancelled")),
        result = timeout_at(deadline, future) => {
            result.unwrap_or_else(|_| Err(AppError::timeout(operation_name)))
        }
    }
}

fn append_cleanup_error(primary: Option<AppError>, next: AppError) -> Option<AppError> {
    Some(match primary {
        Some(primary) => primary.with_source(next),
        None => next,
    })
}

fn combine_cleanup<T>(operation: AppResult<T>, cleanup: AppResult<()>) -> AppResult<T> {
    match (operation, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
        (Err(error), Err(cleanup_error)) => Err(error.with_source(cleanup_error)),
    }
}

impl fmt::Debug for SystemConnectionProbe {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SystemConnectionProbe([redacted dependencies])")
    }
}

#[cfg(test)]
#[path = "../../tests/support/connections_probe.rs"]
mod tests;
