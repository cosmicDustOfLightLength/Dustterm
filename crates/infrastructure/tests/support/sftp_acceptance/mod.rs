
use std::{
    collections::HashMap,
    error::Error,
    fs,
    future::Future,
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant as WallClockInstant},
};

use dustterm_application::{
    AppError, AppResult,
    connections::management::{
        HostAuthenticationMode, HostDraft, HostGroupDeletionReceipt, HostGroupDraft,
        HostGroupSnapshot, HostManagementRepository, HostManagementService, 
        HostSftpOptions, HostTerminalOptions, ManagedHost,
    },
    connections::{
        ChannelLane, ConnectionIntent, CredentialResolver, HostConnectionRepository,
        OpenSftpRequest, RemoteConnectionService,
    },
    files::FileService,
    preferences::SftpPerformanceSettings,
    transfers::{
        InMemoryTransferRecoveryRepository, SftpTransferPolicyStore, TransferQueueOptions,
        TransferService,
    },
};
use dustterm_domain::{
    connections::{
        CredentialRef, HostConnectionProfile, HostEndpoint, RemoteProtocol, RemoteShellDialect,
        SshAuthentication,
    },
    files::{
        ConflictPolicy, DeleteTargetKind, FileEndpoint, FileEntryKind, RemotePath,
        TransferFailureKind, TransferKind, TransferRequest, TransferStatus, WriteTextRequest,
        WriteTextStrategy,
    },
    identity::{HostId, TransferId},
    preferences::ConfigRevision,
};
use dustterm_infrastructure::{
    connections::{
        KnownHostsStore, RusshRemoteConnectionDependencies, RusshRemoteConnectionService,
    },
    files::{JsonFileBookmarkRepository, LocalFileProvider, SftpFileProvider, SftpTransferBackend},
    storage::StorageCoordinator,
};
use russh_sftp::client::{Config as SftpClientConfig, SftpSession};
use tokio::{
    runtime::Handle,
    sync::RwLock,
    time::{Instant, sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::support::ssh_harness::TestCredentialResolver;

pub(super) type AcceptanceResult<T = ()> = Result<T, Box<dyn Error>>;

const EXPECTED_FIXTURE_TARGET: &str = "127.0.0.1:22661";
const EXPECTED_FIXTURE_EXTRA_PORTS: [u16; 2] = [22662, 22663];
const EXPECTED_FIXTURE_USERNAME: &str = "kong";
const KEY_REFERENCE: &str = "acceptance:sftp-client-key";
pub(super) const LARGE_FILE_BYTES: u64 = 128 * 1024 * 1024;
pub(super) const CANCELLATION_CHECKPOINT_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const OPERATION_TIMEOUT: Duration = Duration::from_secs(180);
pub(super) const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

pub(super) async fn run_stage<T>(
    label: &str,
    future: impl Future<Output = AcceptanceResult<T>>,
) -> AcceptanceResult<T> {
    let started = stage_begin(label);
    let result = future.await;
    stage_end(label, started, result.is_ok());
    result
}

fn stage_begin(label: &str) -> WallClockInstant {
    eprintln!("[sftp-acceptance] stage={label} event=begin");
    WallClockInstant::now()
}

fn stage_end(label: &str, started: WallClockInstant, succeeded: bool) {
    let result = if succeeded { "ok" } else { "failed" };
    eprintln!(
        "[sftp-acceptance] stage={label} event=end result={result} elapsed_ms={}",
        started.elapsed().as_millis()
    );
}

fn log_transfer_snapshot(
    stage: &str,
    event: &str,
    elapsed: Duration,
    summary: &dustterm_domain::files::TransferSummary,
) {
    let total = summary
        .total_bytes
        .map_or_else(|| "unknown".to_owned(), |bytes| bytes.to_string());
    eprintln!(
        "[sftp-acceptance] stage={stage} event={event} elapsed_ms={} status={:?} bytes={}/{} cleanup_pending={}",
        elapsed.as_millis(),
        summary.status,
        summary.bytes_transferred,
        total,
        summary.cleanup_pending
    );
}

mod files;
pub(super) use files::exercise_local_source_symlink_policy;
mod remote_to_remote;
mod resume;
pub(super) struct OpenSshFixtureConfig {
    target: SocketAddr,
    extra_endpoints: [SocketAddr; 2],
    username: String,
    private_key_file: PathBuf,
    known_hosts_file: PathBuf,
    remote_root: RemotePath,
}

impl OpenSshFixtureConfig {
    pub(super) fn from_environment() -> AcceptanceResult<Self> {
        let target: SocketAddr = std::env::var("DUSTTERM_ACCEPT_SSH_TARGET")?.parse()?;
        let expected: SocketAddr = EXPECTED_FIXTURE_TARGET.parse()?;
        if target != expected || !target.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SFTP acceptance requires the task-private loopback fixture",
            )
            .into());
        }
        let extra_endpoints =
            parse_extra_endpoints(&std::env::var("DUSTTERM_ACCEPT_SSH_EXTRA_ENDPOINTS")?, target)?;
        let username = std::env::var("DUSTTERM_ACCEPT_SSH_USERNAME")?;
        if username != EXPECTED_FIXTURE_USERNAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SFTP fixture username does not match the task fixture",
            )
            .into());
        }
        let remote_root = std::env::var("DUSTTERM_ACCEPT_SSH_REMOTE_ROOT")?;
        let remote_prefix = format!("/home/{username}/.cache/dustterm-gpui-acceptance-ssh.");
        if !remote_root.starts_with(&remote_prefix)
            || !remote_root.ends_with("/remote-root")
            || remote_root.contains("/../")
            || remote_root == "/"
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SFTP fixture remote root is outside its task-private namespace",
            )
            .into());
        }
        let fixture_root = required_path("DUSTTERM_ACCEPT_SSH_FIXTURE_ROOT")?;
        let private_key_file = required_path("DUSTTERM_ACCEPT_SSH_PRIVATE_KEY_FILE")?;
        let known_hosts_file = required_path("DUSTTERM_ACCEPT_SSH_KNOWN_HOSTS_FILE")?;
        if !private_key_file.starts_with(&fixture_root)
            || !known_hosts_file.starts_with(&fixture_root)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "SFTP fixture credentials are outside the task-private fixture root",
            )
            .into());
        }
        Ok(Self {
            target,
            extra_endpoints,
            username,
            private_key_file,
            known_hosts_file,
            remote_root: RemotePath::parse(&remote_root)
                .map_err(|_| io::Error::other("SFTP fixture remote root is not a valid path"))?,
        })
    }
}

fn parse_extra_endpoints(value: &str, target: SocketAddr) -> io::Result<[SocketAddr; 2]> {
    let endpoints = value
        .split(',')
        .map(|part| {
            part.trim().parse::<SocketAddr>().map_err(|_| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "SFTP acceptance endpoint is invalid",
                )
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    if endpoints.len() != 2
        || endpoints
            .iter()
            .any(|endpoint| endpoint.ip() != target.ip() || *endpoint == target)
        || endpoints[0].port() != EXPECTED_FIXTURE_EXTRA_PORTS[0]
        || endpoints[1].port() != EXPECTED_FIXTURE_EXTRA_PORTS[1]
        || endpoints[0] == endpoints[1]
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SFTP acceptance requires two distinct loopback endpoints",
        ));
    }
    Ok([endpoints[0], endpoints[1]])
}

struct AcceptanceHostRepository {
    profiles: HashMap<HostId, HostConnectionProfile>,
}

impl AcceptanceHostRepository {
    fn new(profiles: Vec<HostConnectionProfile>) -> AppResult<Self> {
        let mut indexed = HashMap::with_capacity(profiles.len());
        for profile in profiles {
            if indexed.insert(profile.host_id.clone(), profile).is_some() {
                return Err(AppError::conflict(
                    "duplicate SFTP acceptance host identity",
                ));
            }
        }
        Ok(Self { profiles: indexed })
    }
}

#[async_trait::async_trait]
impl HostConnectionRepository for AcceptanceHostRepository {
    async fn load(&self, host_id: &HostId) -> AppResult<HostConnectionProfile> {
        self.profiles
            .get(host_id)
            .cloned()
            .ok_or_else(|| AppError::not_found("SFTP acceptance host does not exist"))
    }
}

struct AcceptanceHostManagementRepository {
    hosts: RwLock<HashMap<HostId, ManagedHost>>,
}

impl AcceptanceHostManagementRepository {
    fn new(profiles: Vec<HostConnectionProfile>) -> AppResult<Self> {
        let mut hosts = HashMap::with_capacity(profiles.len());
        for profile in profiles {
            let host = fixture_managed_host(&profile);
            if hosts.insert(host.id.clone(), host).is_some() {
                return Err(AppError::conflict(
                    "duplicate SFTP acceptance host identity",
                ));
            }
        }
        Ok(Self {
            hosts: RwLock::new(hosts),
        })
    }

    async fn set_sftp_options(&self, host_id: &HostId, options: HostSftpOptions) -> AppResult<()> {
        let mut hosts = self.hosts.write().await;
        let host = hosts
            .get_mut(host_id)
            .ok_or_else(|| AppError::not_found("SFTP acceptance host does not exist"))?;
        host.sftp_options = options;
        Ok(())
    }
}

fn fixture_managed_host(profile: &HostConnectionProfile) -> ManagedHost {
    ManagedHost {
        icon: None,
        id: profile.host_id.clone(),
        group_id: None,
        name: "Task-private OpenSSH acceptance".to_owned(),
        note: None,
        protocol: profile.protocol,
        endpoint: profile.endpoint.clone(),
        authentication: profile.authentication.clone(),
        authentication_mode: HostAuthenticationMode::PrivateKey,
        serial: None,
        tags: Vec::new(),
        sort_order: 0,
        alive_check: None,
        connect_timeout_ms: profile.connect_timeout_ms,
        keepalive_interval_ms: profile.keepalive_interval_ms,
        terminal_options: HostTerminalOptions::default(),
        sftp_options: HostSftpOptions::default(),
        created_at: "fixture".to_owned(),
        updated_at: "fixture".to_owned(),
        revision: ConfigRevision::from_sha256("sftp-acceptance-fixture".to_owned()),
    }
}

#[async_trait::async_trait]
impl HostManagementRepository for AcceptanceHostManagementRepository {
    async fn ensure_host_writable(&self) -> AppResult<()> {
        Ok(())
    }

    async fn list_hosts(&self) -> AppResult<Vec<ManagedHost>> {
        Ok(self.hosts.read().await.values().cloned().collect())
    }

    async fn load_host(&self, host_id: &HostId) -> AppResult<Option<ManagedHost>> {
        Ok(self.hosts.read().await.get(host_id).cloned())
    }

    async fn save_host(
        &self,
        _host_id: HostId,
        _draft: HostDraft,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ManagedHost> {
        Err(AppError::unsupported(
            "SFTP acceptance host settings are not persisted",
        ))
    }

    async fn delete_host(
        &self,
        _host_id: &HostId,
        _expected_revision: &ConfigRevision,
    ) -> AppResult<ManagedHost> {
        Err(AppError::unsupported(
            "SFTP acceptance host deletion is not supported",
        ))
    }

    async fn load_groups(&self) -> AppResult<HostGroupSnapshot> {
        Ok(HostGroupSnapshot::default())
    }

    async fn save_group(
        &self,
        _draft: HostGroupDraft,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<HostGroupSnapshot> {
        Err(AppError::unsupported(
            "SFTP acceptance group editing is not supported",
        ))
    }

    async fn delete_group_and_reassign(
        &self,
        _group_id: String,
        _destination_group_id: Option<String>,
        _expected_group_revision: ConfigRevision,
        _expected_hosts: Vec<dustterm_application::connections::management::HostDocumentRevision>,
    ) -> AppResult<HostGroupDeletionReceipt> {
        Err(AppError::unsupported(
            "SFTP acceptance group migration is not supported",
        ))
    }
}
pub(super) async fn create_owned_remote_symlink(
    fixture: &SftpAcceptanceFixture,
    host_id: &HostId,
    link: &RemotePath,
    target: &RemotePath,
) -> AcceptanceResult {
    let is_within = |root: &str, candidate: &str| {
        candidate == root
            || candidate
                .strip_prefix(root)
                .is_some_and(|suffix| suffix.starts_with('/'))
    };
    let link_is_owned = is_within(fixture.source_workspace.as_str(), link.as_str());
    let target_is_owned = is_within(fixture.source_workspace.as_str(), target.as_str())
        || is_within(fixture.workspace.as_str(), target.as_str());
    if !link_is_owned || !target_is_owned {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "SFTP acceptance symlink path is outside its owned fixture roots",
        )
        .into());
    }
    let cancellation = CancellationToken::new();
    let lease = fixture
        .connections
        .connect(
            host_id.clone(),
            ConnectionIntent::Sftp,
            cancellation.clone(),
        )
        .await?;
    let channel = lease
        .open_sftp(
            OpenSftpRequest {
                lane: ChannelLane::Bulk,
            },
            cancellation,
        )
        .await?;
    let session = SftpSession::new_with_config(channel, SftpClientConfig::default()).await?;
    let operation = timeout(
        OPERATION_TIMEOUT,
        session.symlink(target.as_str().to_owned(), link.as_str().to_owned()),
    )
    .await
    .map_err(|_| {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "fixture SFTP link creation timed out",
        )
    })
    .and_then(|result| result.map_err(io::Error::other));
    let close = timeout(OPERATION_TIMEOUT, session.close())
        .await
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "fixture SFTP session close timed out",
            )
        })
        .and_then(|result| result.map_err(io::Error::other));
    match (operation, close) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(primary), Ok(())) => Err(primary.into()),
        (Ok(()), Err(cleanup)) => Err(cleanup.into()),
        (Err(primary), Err(cleanup)) => Err(io::Error::other(format!(
            "fixture SFTP link creation failed ({primary}); channel close also failed ({cleanup})"
        ))
        .into()),
    }
}

fn fixture_endpoint(address: SocketAddr, username: &str) -> HostEndpoint {
    HostEndpoint {
        host: address.ip().to_string(),
        port: address.port(),
        username: username.to_owned(),
    }
}

fn fixture_profile(
    endpoint: HostEndpoint,
    authentication: SshAuthentication,
) -> HostConnectionProfile {
    HostConnectionProfile {
        host_id: HostId::new(),
        protocol: RemoteProtocol::Ssh,
        endpoint,
        authentication: Some(authentication),
        shell_dialect: RemoteShellDialect::Posix,
        connect_timeout_ms: 20_000,
        keepalive_interval_ms: None,
        forward_agent: false,
        host_key_policy: Default::default(),
    }
}

pub(super) struct SftpAcceptanceFixture {
    connections: Arc<RusshRemoteConnectionService>,
    files: FileService,
    transfers: TransferService,
    host_management: Arc<AcceptanceHostManagementRepository>,
    host_id: HostId,
    source_host_id: HostId,
    workspace: RemotePath,
    source_workspace: RemotePath,
    workspace_created: AtomicBool,
    source_workspace_created: AtomicBool,
    local_root: tempfile::TempDir,
    _known_hosts_root: tempfile::TempDir,
}

impl SftpAcceptanceFixture {
    pub(super) fn new(config: &OpenSshFixtureConfig) -> AcceptanceResult<Self> {
        let private_key = Zeroizing::new(fs::read(&config.private_key_file)?);
        if private_key.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "fixture key is empty").into());
        }
        let resolver = Arc::new(TestCredentialResolver::default());
        resolver.insert_private_key(KEY_REFERENCE, private_key.as_slice());
        let credentials: Arc<dyn CredentialResolver> = resolver;

        let known_hosts_root = tempfile::tempdir()?;
        fs::copy(
            &config.known_hosts_file,
            known_hosts_root.path().join("known_hosts"),
        )?;
        let known_hosts = Arc::new(KnownHostsStore::new(
            StorageCoordinator::new(known_hosts_root.path()),
            false,
        ));

        let authentication = SshAuthentication::PrivateKey {
            path: None,
            secret: Some(
                CredentialRef::new(KEY_REFERENCE)
                    .map_err(|_| io::Error::other("invalid fixture credential reference"))?,
            ),
            passphrase: None,
        };
        let [source, _] = config.extra_endpoints;
        let source_profile = fixture_profile(
            fixture_endpoint(source, &config.username),
            authentication.clone(),
        );
        let target_profile = fixture_profile(
            fixture_endpoint(config.target, &config.username),
            authentication,
        );
        let host_id = target_profile.host_id.clone();
        let source_host_id = source_profile.host_id.clone();
        let host_management = Arc::new(AcceptanceHostManagementRepository::new(vec![
            target_profile.clone(),
            source_profile.clone(),
        ])?);
        let hosts = Arc::new(AcceptanceHostRepository::new(vec![
            target_profile,
            source_profile,
        ])?);
        let connections = Arc::new(RusshRemoteConnectionService::new(
            RusshRemoteConnectionDependencies {
                hosts,
                credentials,
                known_hosts,
            },
        ));
        let remote: Arc<dyn RemoteConnectionService> = connections.clone();
        let local_root = tempfile::tempdir()?;
        let files = FileService::new(
            vec![
                Arc::new(LocalFileProvider),
                Arc::new(SftpFileProvider::new(Arc::clone(&remote))),
            ],
            Arc::new(JsonFileBookmarkRepository::new(local_root.path())),
        )?;
        let transfers = TransferService::new_with_recovery_repository(
            vec![Arc::new(SftpTransferBackend::new(remote))],
            Handle::current(),
            TransferQueueOptions::default(),
            SftpTransferPolicyStore::new(SftpPerformanceSettings::default())?,
            Arc::new(InMemoryTransferRecoveryRepository::default()),
            Some(Arc::new(HostManagementService::new(
                host_management.clone(),
            ))),
        )?;
        let workspace = config
            .remote_root
            .join_name(&format!("sftp-acceptance-{}", Uuid::new_v4().simple()))
            .map_err(|_| io::Error::other("could not allocate isolated remote workspace"))?;
        let source_workspace = config
            .remote_root
            .join_name(&format!(
                "sftp-acceptance-source-{}",
                Uuid::new_v4().simple()
            ))
            .map_err(|_| io::Error::other("could not allocate isolated source workspace"))?;
        Ok(Self {
            connections,
            files,
            transfers,
            host_management,
            host_id,
            source_host_id,
            workspace,
            source_workspace,
            workspace_created: AtomicBool::new(false),
            source_workspace_created: AtomicBool::new(false),
            local_root,
            _known_hosts_root: known_hosts_root,
        })
    }

    pub(super) async fn cleanup(&self) -> AcceptanceResult {
        let deadline = Instant::now() + Duration::from_secs(40);
        let mut cleanup_errors = Vec::new();
        let shutdown_started = stage_begin("cleanup.transfer_queue_shutdown");
        let shutdown_result = self.transfers.shutdown_until(deadline).await;
        stage_end(
            "cleanup.transfer_queue_shutdown",
            shutdown_started,
            shutdown_result.is_ok(),
        );
        let queue_shutdown_confirmed = match shutdown_result {
            Ok(()) => true,
            Err(error) => {
                cleanup_errors.push(format!("transfer queue: {}", error.public_code().as_str()));
                false
            }
        };
        let list_started = stage_begin("cleanup.list_before_owner_retry");
        let tasks_before_retry = self.transfers.list().await;
        stage_end("cleanup.list_before_owner_retry", list_started, true);
        let mut pending_owner_index = 0;
        for task in tasks_before_retry {
            if task.cleanup_pending {
                pending_owner_index += 1;
                let stage = format!("cleanup.retry_pending_owner_{pending_owner_index}");
                let retry_started = stage_begin(&stage);
                let retry_result = self.transfers.retry_cleanup_until(&task.id, deadline).await;
                stage_end(&stage, retry_started, retry_result.is_ok());
                if let Err(error) = retry_result {
                    cleanup_errors.push(format!(
                        "transfer cleanup: {}",
                        error.public_code().as_str()
                    ));
                }
            }
        }
        let snapshot_started = stage_begin("cleanup.verify_transfer_owners");
        let tasks = self.transfers.list().await;
        let pending_cleanup_count = tasks.iter().filter(|task| task.cleanup_pending).count();
        let unknown_commit_count = tasks
            .iter()
            .filter(|task| task.failure_kind == Some(TransferFailureKind::CommitUnknown))
            .count();
        eprintln!(
            "[sftp-acceptance] stage=cleanup.transfer_owner_snapshot event=summary tasks={} cleanup_pending={} commit_unknown={}",
            tasks.len(),
            pending_cleanup_count,
            unknown_commit_count
        );
        stage_end("cleanup.verify_transfer_owners", snapshot_started, true);
        let tasks_are_terminal_and_clean = tasks.iter().all(|task| {
            !task.cleanup_pending
                && matches!(
                    task.status,
                    TransferStatus::Succeeded
                        | TransferStatus::Skipped
                        | TransferStatus::Unchanged
                        | TransferStatus::Failed
                        | TransferStatus::Cancelled
                )
        });
        let transfer_resources_confirmed = queue_shutdown_confirmed && tasks_are_terminal_and_clean;
        if !transfer_resources_confirmed {
            cleanup_errors.push(
                "remote test workspaces and SSH owner retained because transfer cleanup is unconfirmed"
                    .to_owned(),
            );
        } else {
            let commit_outcome_known = tasks
                .iter()
                .all(|task| task.failure_kind != Some(TransferFailureKind::CommitUnknown));
            if !commit_outcome_known {
                cleanup_errors.push(
                    "remote test workspaces retained because a transfer commit outcome is unknown"
                        .to_owned(),
                );
            } else {
                if self.workspace_created.load(Ordering::Acquire) {
                    let remove_started = stage_begin("cleanup.remove_target_workspace");
                    let remove_result = remove_remote_tree(
                        &self.files,
                        remote_endpoint(&self.host_id, &self.workspace),
                    )
                    .await;
                    stage_end(
                        "cleanup.remove_target_workspace",
                        remove_started,
                        remove_result.is_ok(),
                    );
                    if let Err(error) = remove_result {
                        cleanup_errors.push(format!(
                            "remote test directory: {}",
                            error.public_code().as_str()
                        ));
                    }
                }
                if self.source_workspace_created.load(Ordering::Acquire) {
                    let remove_started = stage_begin("cleanup.remove_source_workspace");
                    let remove_result = remove_remote_tree(
                        &self.files,
                        remote_endpoint(&self.source_host_id, &self.source_workspace),
                    )
                    .await;
                    stage_end(
                        "cleanup.remove_source_workspace",
                        remove_started,
                        remove_result.is_ok(),
                    );
                    if let Err(error) = remove_result {
                        cleanup_errors.push(format!(
                            "remote source test directory: {}",
                            error.public_code().as_str()
                        ));
                    }
                }
            }
            let connection_shutdown_started = stage_begin("cleanup.ssh_connection_owner_shutdown");
            let connection_shutdown = self.connections.shutdown_until(deadline).await;
            stage_end(
                "cleanup.ssh_connection_owner_shutdown",
                connection_shutdown_started,
                connection_shutdown.is_ok(),
            );
            if let Err(error) = connection_shutdown {
                cleanup_errors.push(format!(
                    "SSH connection owner: {}",
                    error.public_code().as_str()
                ));
            }
        }
        if cleanup_errors.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other(cleanup_errors.join("; ")).into())
        }
    }
}
pub(super) async fn prepare_target_workspace(fixture: &SftpAcceptanceFixture) -> AcceptanceResult {
    fixture
        .files
        .create_directory(
            CancellationToken::new(),
            remote_endpoint(&fixture.host_id, &fixture.workspace),
        )
        .await?;
    fixture.workspace_created.store(true, Ordering::Release);
    Ok(())
}

pub(super) async fn exercise_sftp(fixture: &SftpAcceptanceFixture) -> AcceptanceResult {
    run_stage("workspace.create_target", prepare_target_workspace(fixture)).await?;
    run_stage("workspace.create_source", async {
        fixture
            .files
            .create_directory(
                CancellationToken::new(),
                remote_endpoint(&fixture.source_host_id, &fixture.source_workspace),
            )
            .await?;
        fixture
            .source_workspace_created
            .store(true, Ordering::Release);
        Ok(())
    })
    .await?;

    run_stage(
        "files.empty_binary_atomic_overwrite_and_download",
        files::exercise_empty_binary_and_atomic_overwrite(fixture),
    )
    .await?;
    run_stage(
        "files.mtime_and_remote_source_symlink_policy",
        files::exercise_mtime_and_remote_source_symlink_policy(fixture),
    )
    .await?;
    run_stage(
        "files.directory_merge",
        files::exercise_directory_merge(fixture),
    )
    .await?;
    run_stage(
        "files.editor_revision_conflict",
        files::exercise_editor_revision_conflict(fixture),
    )
    .await?;
    run_stage(
        "remote_to_remote.scenarios",
        remote_to_remote::exercise_remote_to_remote(fixture),
    )
    .await?;
    run_stage(
        "resume.cancel_retry_and_download",
        resume::exercise_cancel_and_trusted_resume(fixture),
    )
    .await?;
    Ok(())
}
async fn run_transfer(
    fixture: &SftpAcceptanceFixture,
    stage: &'static str,
    request: TransferRequest,
) -> AcceptanceResult<dustterm_domain::files::TransferSummary> {
    run_stage(stage, async {
    let source_kind = match &request.source {
        FileEndpoint::Local { .. } => "local",
        FileEndpoint::Remote { .. } => "remote",
        FileEndpoint::Container { .. } => "container",
    };
    let destination_kind = match &request.destination {
        FileEndpoint::Local { .. } => "local",
        FileEndpoint::Remote { .. } => "remote",
        FileEndpoint::Container { .. } => "container",
    };
    let transfer_kind = format!("{:?}", request.kind);
    let conflict_policy = format!("{:?}", request.conflict_policy);
    let initial = fixture.transfers.enqueue(request).await?;
    eprintln!("[sftp-acceptance] stage={stage} event=enqueued");
    let summary = wait_for_terminal(&fixture.transfers, &initial.id, stage).await?;
    if !matches!(
        summary.status,
        TransferStatus::Succeeded | TransferStatus::Unchanged
    ) {
        return Err(io::Error::other(format!(
            "SFTP task {} ended as {:?}; transfer={}; route={source_kind}->{destination_kind}; conflict_policy={conflict_policy}; failure={:?}; retryable={}; resumable={}; bytes={}/ {:?}; confirmed_entries={}; confirmed_bytes={}; cleanup_pending={}; safe_error={}",
            summary.id,
            summary.status,
            transfer_kind,
            summary.failure_kind,
            summary.retryable,
            summary.resumable,
            summary.bytes_transferred,
            summary.total_bytes,
            summary.commit_summary.committed_entries(),
            summary.commit_summary.committed_bytes(),
            summary.cleanup_pending,
            summary.safe_error.as_deref().unwrap_or("<none>")
        ))
        .into());
    }
    if summary.cleanup_pending {
        let cleanup_stage = format!("{stage}.cleanup_owner_retry");
        run_stage(&cleanup_stage, async {
            fixture
                .transfers
                .retry_cleanup_until(&summary.id, Instant::now() + Duration::from_secs(20))
                .await?;
            Ok(())
        })
        .await?;
    }
    Ok(summary)
    })
    .await
}

async fn wait_for_terminal(
    transfers: &TransferService,
    id: &TransferId,
    stage: &str,
) -> AcceptanceResult<dustterm_domain::files::TransferSummary> {
    let wait_stage = format!("{stage}.await_terminal");
    let wait_started = stage_begin(&wait_stage);
    let started = WallClockInstant::now();
    let result = async {
        let summary = timeout(OPERATION_TIMEOUT, async {
            let mut next_heartbeat = Instant::now() + HEARTBEAT_INTERVAL;
            loop {
                let summary = transfers.get(id).await?;
                if matches!(
                    summary.status,
                    TransferStatus::Succeeded
                        | TransferStatus::Unchanged
                        | TransferStatus::Skipped
                        | TransferStatus::Failed
                        | TransferStatus::Cancelled
                ) {
                    log_transfer_snapshot(&wait_stage, "terminal", started.elapsed(), &summary);
                    return Ok::<_, AppError>(summary);
                }
                let now = Instant::now();
                if now >= next_heartbeat {
                    log_transfer_snapshot(&wait_stage, "progress", started.elapsed(), &summary);
                    next_heartbeat = now + HEARTBEAT_INTERVAL;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await??;
        Ok(summary)
    }
    .await;
    stage_end(&wait_stage, wait_started, result.is_ok());
    result
}

async fn write_remote_text(
    fixture: &SftpAcceptanceFixture,
    parent: &RemotePath,
    name: &str,
    content: &str,
) -> AppResult<()> {
    fixture
        .files
        .write_text_file(
            CancellationToken::new(),
            WriteTextRequest {
                endpoint: remote_child(&fixture.host_id, parent, name)?,
                content: content.to_owned(),
                strategy: WriteTextStrategy::CreateNew,
            },
        )
        .await?;
    Ok(())
}

async fn remove_remote_tree(files: &FileService, endpoint: FileEndpoint) -> AppResult<()> {
    let mut pending = vec![(endpoint, false)];
    while let Some((directory, visited)) = pending.pop() {
        if visited {
            files
                .delete(
                    CancellationToken::new(),
                    directory,
                    DeleteTargetKind::Directory,
                )
                .await?;
            continue;
        }
        let listing = files
            .list_directory(CancellationToken::new(), directory.clone())
            .await?;
        pending.push((directory, true));
        for entry in listing.entries {
            match entry.kind {
                FileEntryKind::Directory => pending.push((entry.endpoint, false)),
                FileEntryKind::File | FileEntryKind::Symlink => {
                    files
                        .delete(
                            CancellationToken::new(),
                            entry.endpoint,
                            DeleteTargetKind::File,
                        )
                        .await?;
                }
                FileEntryKind::Other => {
                    return Err(AppError::unsupported(
                        "test cleanup found an unsupported remote entry",
                    ));
                }
            }
        }
    }
    Ok(())
}

fn request(
    source: FileEndpoint,
    destination: FileEndpoint,
    kind: TransferKind,
    conflict_policy: ConflictPolicy,
) -> TransferRequest {
    TransferRequest {
        source,
        destination,
        kind,
        conflict_policy,
        idle_timeout_seconds: Some(180),
    }
}

fn remote_endpoint(host_id: &HostId, path: &RemotePath) -> FileEndpoint {
    FileEndpoint::Remote {
        host_id: host_id.clone(),
        path: path.clone(),
    }
}

fn remote_child(host_id: &HostId, parent: &RemotePath, name: &str) -> AppResult<FileEndpoint> {
    let child = parent
        .join_posix_name(name)
        .map_err(|_| AppError::invalid("invalid isolated SFTP child name"))?;
    Ok(remote_endpoint(host_id, &child))
}

fn destination_path(endpoint: &FileEndpoint) -> AppResult<RemotePath> {
    match endpoint {
        FileEndpoint::Remote { path, .. } => Ok(path.clone()),
        _ => Err(AppError::invalid("expected a remote SFTP endpoint")),
    }
}

fn require(condition: bool, message: &'static str) -> AcceptanceResult {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(message).into())
    }
}

fn required_path(name: &str) -> AcceptanceResult<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("required task-private fixture path {name} is missing"),
        )
        .into()
    })
}
