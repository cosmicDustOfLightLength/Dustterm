//! Suggestions of paths, programs and Git for an SSH session. Only fixed read-only commands are
//! run; typed text is used for local filtering and never becomes part of a remote command.

mod cache;
mod git;
mod local;
mod projection;
mod remote_command;
mod remote_path;
mod syntax;

pub use local::LocalCommandSuggestionProvider;

use projection::{
    CandidateContext, candidate, command_cache_key_for_git, parse_remote_path, prefix_score,
    requested,
};

use std::{
    future::Future,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    commands::CommandSuggestionProvider,
    connections::{
        ChannelLane, CommandEvent, CommandStreamHandle, ConnectionIntent, ExecRequest,
        OpenSftpRequest, RemoteConnectionLease, RemoteConnectionService, RemoteShellKind,
        management::{HostManagementService, HostSftpOptions},
    },
    files::FileService,
};
use dustterm_domain::{
    commands::{
        CommandHistoryTarget, CommandSuggestionCandidate, CommandSuggestionRequest,
        SuggestionProviderKind,
    },
    connections::RemoteShellDialect,
    files::{FileEndpoint, FileEntryKind, RemotePath},
    identity::HostId,
};
use russh_sftp::{
    client::{Config as SftpClientConfig, SftpSession, error::Error as SftpError},
    protocol::{FileType, StatusCode},
};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use tokio::{sync::Mutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;

use self::cache::{BoundedAsyncCache, HostFailureBackoff, lock_gate};

const REMOTE_QUERY_BUDGET: Duration = Duration::from_secs(4);
const REMOTE_EXECUTION_RESERVE: Duration = Duration::from_millis(500);
const REMOTE_OPERATION_CLEANUP_BUDGET: Duration = Duration::from_millis(250);
const REMOTE_FAILURE_BACKOFF: Duration = Duration::from_secs(4);
const HOST_FAILURE_INITIAL_BACKOFF: Duration = Duration::from_secs(10);
const HOST_FAILURE_MAX_BACKOFF: Duration = Duration::from_secs(60);
const HOST_AUTH_FAILURE_BACKOFF: Duration = Duration::from_secs(60);
const HOST_FAILURE_CAPACITY: usize = 64;
const DIRECTORY_CACHE_TTL: Duration = Duration::from_secs(60);
const COMMAND_CACHE_TTL: Duration = Duration::from_secs(300);
const GIT_CACHE_TTL: Duration = Duration::from_secs(60);
const DIRECTORY_CACHE_CAPACITY: usize = 128;
const COMMAND_CACHE_CAPACITY: usize = 64;
const GIT_CACHE_CAPACITY: usize = 64;
const SHELL_CACHE_CAPACITY: usize = 64;
const MAX_DIRECTORY_CACHE_ENTRIES: usize = 8_192;
const MAX_PATH_ENTRIES: usize = 80;
const MAX_COMMAND_ENTRIES: usize = 8_192;
const MAX_GIT_REFS: usize = 500;
const MAX_PATH_DIRECTORIES: usize = 12;
const MAX_PROBE_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_REQUEST_INPUT_CHARACTERS: usize = 4_096;
const MAX_REQUEST_CWD_CHARACTERS: usize = 4_096;
const MAX_REQUEST_CONTEXT_CHARACTERS: usize = 1_024;

struct RemoteSuggestionQuery<'a> {
    request: &'a CommandSuggestionRequest,
    prefix: &'a syntax::ParsedPrefix,
    host_id: &'a HostId,
    lease: Option<&'a RemoteConnectionLease>,
    trusted_shell: Option<(RemoteShellKind, RemoteShellDialect)>,
    cancellation: &'a CancellationToken,
    operation_deadline: Instant,
    cleanup_deadline: Instant,
    host_failure_recorded: &'a AtomicBool,
}

impl RemoteSuggestionQuery<'_> {
    pub(super) fn mark_host_failure_recorded(&self) {
        self.host_failure_recorded.store(true, Ordering::Release);
    }
}

pub(super) struct ReadOnlyCommand {
    pub(super) source: SuggestionProviderKind,
    pub(super) program: &'static str,
    pub(super) arguments: Vec<String>,
    pub(super) working_directory: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CachedDirectoryEntry {
    pub(super) name: String,
    pub(super) kind: FileEntryKind,
    pub(super) executable: bool,
}

#[derive(Clone, Default)]
pub struct RemoteSuggestionPolicy {
    runtime_available: Arc<AtomicBool>,
}

impl RemoteSuggestionPolicy {
    pub fn new(runtime_available: bool) -> Self {
        Self {
            runtime_available: Arc::new(AtomicBool::new(runtime_available)),
        }
    }

    pub fn set_runtime_available(&self, available: bool) {
        self.runtime_available.store(available, Ordering::Release);
    }

    pub fn runtime_available(&self) -> bool {
        self.runtime_available.load(Ordering::Acquire)
    }

    pub(super) fn allows(&self, provider: SuggestionProviderKind) -> bool {
        self.runtime_available()
            && matches!(
                provider,
                SuggestionProviderKind::RemotePath
                    | SuggestionProviderKind::RemoteCommand
                    | SuggestionProviderKind::Git
            )
    }
}

pub struct RemoteCommandSuggestionProvider {
    files: FileService,
    connections: Arc<dyn RemoteConnectionService>,
    host_management: Option<HostManagementService>,
    policy: RemoteSuggestionPolicy,
    remote_exec_gate: Mutex<()>,
    pending_cleanup: Mutex<Option<PendingRemoteCleanup>>,
    host_failures: HostFailureBackoff,
    host_shells: BoundedAsyncCache<String, (RemoteShellKind, RemoteShellDialect)>,
    directories: BoundedAsyncCache<(String, String), Vec<CachedDirectoryEntry>>,
    executables: BoundedAsyncCache<(String, String), Vec<String>>,
    git_refs: BoundedAsyncCache<(String, String), Vec<String>>,
    git_remotes: BoundedAsyncCache<(String, String), Vec<String>>,
}

struct PendingRemoteCleanup {
    operation: Option<PendingRemoteOperation>,
    stream: Option<CommandStreamHandle>,
    lease: Option<RemoteConnectionLease>,
}

enum PendingRemoteOperation {
    Connecting(JoinHandle<AppResult<RemoteConnectionLease>>),
    Executing {
        task: JoinHandle<AppResult<CommandStreamHandle>>,
        lease: RemoteConnectionLease,
    },
}

impl PendingRemoteCleanup {
    async fn close_until(&mut self, deadline: Instant) -> AppResult<()> {
        if let Some(mut operation) = self.operation.take() {
            let mut pending_error = None;
            match &mut operation {
                PendingRemoteOperation::Connecting(task) => {
                    match timeout_at(deadline, task).await {
                        Ok(Ok(Ok(lease))) => self.lease = Some(lease),
                        Ok(Ok(Err(_))) | Ok(Err(_)) => {}
                        Err(_) => pending_error = Some("The SSH connection for remote suggestions is still being cleaned up"),
                    }
                }
                PendingRemoteOperation::Executing { task, lease } => {
                    match timeout_at(deadline, task).await {
                        Ok(Ok(Ok(stream))) => self.stream = Some(stream),
                        Ok(Ok(Err(_))) | Ok(Err(_)) => {}
                        Err(_) => pending_error = Some("The exec channel for remote suggestions is still being cleaned up"),
                    }
                    self.lease = Some(lease.clone());
                }
            }
            if let Some(message) = pending_error {
                self.operation = Some(operation);
                return Err(AppError::timeout(message));
            }
        }
        if let Some(stream) = self.stream.as_mut() {
            stream.close_until(deadline).await?;
            self.stream = None;
        }
        if let Some(lease) = self.lease.as_ref() {
            lease.close_until(deadline, "Remote suggestion query end").await?;
            self.lease = None;
        }
        Ok(())
    }
}

impl RemoteCommandSuggestionProvider {
    pub fn new(
        files: FileService,
        connections: Arc<dyn RemoteConnectionService>,
        policy: RemoteSuggestionPolicy,
    ) -> Self {
        Self {
            files,
            connections,
            host_management: None,
            policy,
            remote_exec_gate: Mutex::new(()),
            pending_cleanup: Mutex::new(None),
            host_failures: HostFailureBackoff::new(
                HOST_FAILURE_CAPACITY,
                HOST_FAILURE_INITIAL_BACKOFF,
                HOST_FAILURE_MAX_BACKOFF,
                HOST_AUTH_FAILURE_BACKOFF,
            ),
            host_shells: BoundedAsyncCache::new(SHELL_CACHE_CAPACITY, COMMAND_CACHE_TTL),
            directories: BoundedAsyncCache::new(DIRECTORY_CACHE_CAPACITY, DIRECTORY_CACHE_TTL),
            executables: BoundedAsyncCache::new(COMMAND_CACHE_CAPACITY, COMMAND_CACHE_TTL),
            git_refs: BoundedAsyncCache::new(GIT_CACHE_CAPACITY, GIT_CACHE_TTL),
            git_remotes: BoundedAsyncCache::new(GIT_CACHE_CAPACITY, GIT_CACHE_TTL),
        }
    }

    pub fn with_host_management(mut self, host_management: HostManagementService) -> Self {
        self.host_management = Some(host_management);
        self
    }

    pub(super) async fn mark_host_failure(&self, host_id: &HostId, authentication_failed: bool) {
        self.host_failures
            .mark_failure(host_id.as_str(), authentication_failed)
            .await;
    }

    pub async fn shutdown_until(&self, deadline: Instant) -> AppResult<()> {
        let _guard = timeout_at(deadline, self.remote_exec_gate.lock())
            .await
            .map_err(|_| AppError::timeout("Remote suggestion connection cleanup on exit"))?;
        self.flush_pending_cleanup(deadline).await
    }

    async fn flush_pending_cleanup(&self, deadline: Instant) -> AppResult<()> {
        let pending = self.pending_cleanup.lock().await.take();
        let Some(mut pending) = pending else {
            return Ok(());
        };
        if let Err(error) = pending.close_until(deadline).await {
            *self.pending_cleanup.lock().await = Some(pending);
            return Err(error);
        }
        Ok(())
    }

    async fn close_lease(&self, lease: RemoteConnectionLease, deadline: Instant) -> AppResult<()> {
        if self.pending_cleanup.lock().await.is_some() {
            return Ok(());
        }
        match lease.close_until(deadline, "Remote suggestion query end").await {
            Ok(()) => Ok(()),
            Err(error) => {
                let mut pending = self.pending_cleanup.lock().await;
                if pending.is_none() {
                    *pending = Some(PendingRemoteCleanup {
                        operation: None,
                        stream: None,
                        lease: Some(lease),
                    });
                }
                Err(error)
            }
        }
    }

    async fn connect_for_suggestions(
        &self,
        host_id: &HostId,
        cancellation: &CancellationToken,
        operation_deadline: Instant,
        cleanup_deadline: Instant,
    ) -> AppResult<Option<RemoteConnectionLease>> {
        let operation_cancel = cancellation.child_token();
        let task_cancellation = operation_cancel.clone();
        let connections = self.connections.clone();
        let host_id = host_id.clone();
        let mut task = tokio::spawn(async move {
            connections
                .connect(host_id, ConnectionIntent::Exec, task_cancellation)
                .await
        });
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                operation_cancel.cancel();
                self.retain_or_close(PendingRemoteCleanup {
                    operation: Some(PendingRemoteOperation::Connecting(task)),
                    stream: None,
                    lease: None,
                }, cleanup_deadline).await;
                Err(AppError::cancelled("The remote suggestion query was cancelled"))
            }
            _ = sleep_until(operation_deadline) => {
                operation_cancel.cancel();
                self.retain_or_close(PendingRemoteCleanup {
                    operation: Some(PendingRemoteOperation::Connecting(task)),
                    stream: None,
                    lease: None,
                }, cleanup_deadline).await;
                Err(AppError::timeout("The remote suggestion connection timed out"))
            }
            result = &mut task => match result {
                Ok(Ok(lease)) => Ok(Some(lease)),
                Ok(Err(error)) => Err(error),
                Err(_) => Err(AppError::infrastructure("The remote suggestion connection task ended unexpectedly")),
            }
        }
    }

    async fn retain_or_close(
        &self,
        mut pending_operation: PendingRemoteCleanup,
        deadline: Instant,
    ) {
        if pending_operation.close_until(deadline).await.is_ok() {
            return;
        }
        let mut pending = self.pending_cleanup.lock().await;
        if pending.is_none() {
            *pending = Some(pending_operation);
        }
    }

    async fn execute_read_only(
        &self,
        query: &RemoteSuggestionQuery<'_>,
        command: ReadOnlyCommand,
    ) -> AppResult<Option<Vec<u8>>> {
        let Some(lease) = query.lease else {
            return Ok(None);
        };
        if !self.policy.allows(command.source)
            || lease.shell_dialect() == RemoteShellDialect::Unknown
        {
            return Ok(None);
        }
        let request = ExecRequest {
            program: command.program.to_owned(),
            args: command.arguments,
            environment: Default::default(),
            working_directory: command.working_directory,
        };
        let operation_cancel = query.cancellation.child_token();
        let task_cancellation = operation_cancel.clone();
        let owned_lease = lease.clone();
        let mut task =
            tokio::spawn(async move { owned_lease.exec_stream(request, task_cancellation).await });
        let mut stream = tokio::select! {
            biased;
            _ = query.cancellation.cancelled() => {
                operation_cancel.cancel();
                self.retain_or_close(PendingRemoteCleanup {
                    operation: Some(PendingRemoteOperation::Executing { task, lease: lease.clone() }),
                    stream: None,
                    lease: None,
                }, query.cleanup_deadline).await;
                return Err(AppError::cancelled("The remote suggestion query was cancelled"));
            }
            _ = sleep_until(query.operation_deadline) => {
                operation_cancel.cancel();
                self.retain_or_close(PendingRemoteCleanup {
                    operation: Some(PendingRemoteOperation::Executing { task, lease: lease.clone() }),
                    stream: None,
                    lease: None,
                }, query.cleanup_deadline).await;
                return Err(AppError::timeout("The remote suggestion probe timed out"));
            }
            result = &mut task => match result {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => return Err(error),
                Err(_) => return Err(AppError::infrastructure("The remote suggestion probe task ended unexpectedly")),
            }
        };
        let output = collect_command_output(
            &mut stream,
            query.cancellation,
            query.operation_deadline,
            MAX_PROBE_OUTPUT_BYTES,
        )
        .await;
        if let Err(error) = stream.close_until(query.cleanup_deadline).await {
            let mut pending = self.pending_cleanup.lock().await;
            if pending.is_none() {
                *pending = Some(PendingRemoteCleanup {
                    operation: None,
                    stream: Some(stream),
                    lease: Some(lease.clone()),
                });
            }
            if query.cancellation.is_cancelled() {
                return Err(AppError::cancelled("The remote suggestion query was cancelled"));
            }
            return Err(error);
        }
        if query.cancellation.is_cancelled() {
            return Err(AppError::cancelled("The remote suggestion query was cancelled"));
        }
        if !self.policy.allows(command.source) {
            return Ok(None);
        }
        output
    }

    pub(super) async fn directory_entries(
        &self,
        source: SuggestionProviderKind,
        host_id: &HostId,
        path: &RemotePath,
        cancellation: &CancellationToken,
        deadline: Instant,
    ) -> AppResult<Option<Arc<Vec<CachedDirectoryEntry>>>> {
        if !self.policy.allows(source) {
            return Ok(None);
        }
        if !self.sftp_allowed_for_host(host_id, cancellation).await? {
            return Ok(None);
        }
        let key = (host_id.as_str().to_owned(), path.as_str().to_owned());
        if let Some(entries) = self.directories.get(&key).await {
            return Ok(Some(entries));
        }
        if self.directories.is_backing_off(&key).await
            || self.host_failures.is_backing_off(host_id.as_str()).await
        {
            return Err(AppError::infrastructure("The remote suggestion directory is unavailable right now"));
        }
        let gate = self.directories.gate(&key);
        let guard = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("The remote suggestion query was cancelled")),
            _ = sleep_until(deadline) => return Err(AppError::timeout("Reading the remote suggestion directory timed out")),
            guard = lock_gate(gate, cancellation) => guard,
        };
        let Some(_guard) = guard else {
            return Err(AppError::cancelled("The remote suggestion query was cancelled"));
        };
        if let Some(entries) = self.directories.get(&key).await {
            return Ok(Some(entries));
        }
        if self.directories.is_backing_off(&key).await
            || self.host_failures.is_backing_off(host_id.as_str()).await
        {
            return Err(AppError::infrastructure("The remote suggestion directory is unavailable right now"));
        }

        let endpoint = FileEndpoint::Remote {
            host_id: host_id.clone(),
            path: path.clone(),
        };
        if !self.policy.allows(source) {
            return Ok(None);
        }
        if !self.sftp_allowed_for_host(host_id, cancellation).await? {
            return Ok(None);
        }
        let listing = self
            .run_bounded(cancellation, deadline, |cancel| {
                self.files.list_directory(cancel, endpoint.clone())
            })
            .await;
        let listing = match listing {
            Ok(listing) => listing,
            Err(error) => {
                if !cancellation.is_cancelled() {
                    self.directories
                        .mark_failure(key, REMOTE_FAILURE_BACKOFF)
                        .await;
                    if should_mark_host_failure(&error) {
                        self.mark_host_failure(
                            host_id,
                            error.public_code() == PublicErrorCode::AuthenticationFailed,
                        )
                        .await;
                    }
                }
                return Err(error);
            }
        };
        let Some(listing) = listing else {
            self.directories
                .mark_failure(key, REMOTE_FAILURE_BACKOFF)
                .await;
            return Err(AppError::infrastructure("Reading the remote suggestion directory failed"));
        };
        if !self.policy.allows(source) {
            return Ok(None);
        }
        if listing.directory != endpoint {
            self.directories
                .mark_failure(key, REMOTE_FAILURE_BACKOFF)
                .await;
            return Err(AppError::infrastructure("The remote suggestion directory returned a target that does not match"));
        }
        let entries = listing
            .entries
            .into_iter()
            .take(MAX_DIRECTORY_CACHE_ENTRIES)
            .filter(|entry| {
                !entry.name.is_empty()
                    && entry.name != "."
                    && entry.name != ".."
                    && !entry.name.chars().any(char::is_control)
            })
            .map(|entry| CachedDirectoryEntry {
                name: entry.name,
                kind: entry.kind,
                executable: entry
                    .permissions
                    .is_some_and(|permissions| permissions & 0o111 != 0),
            })
            .collect::<Vec<_>>();
        let entries = Arc::new(entries);
        self.directories.insert(key, (*entries).clone()).await;
        self.host_failures.clear(host_id.as_str()).await;
        Ok(Some(entries))
    }

    pub(super) async fn batch_directory_entries(
        &self,
        source: SuggestionProviderKind,
        host_id: &HostId,
        directories: &[RemotePath],
        lease: Option<&RemoteConnectionLease>,
        cancellation: &CancellationToken,
        deadline: Instant,
    ) -> AppResult<(Vec<Arc<Vec<CachedDirectoryEntry>>>, bool)> {
        let mut results = Vec::with_capacity(directories.len());
        let mut uncached = Vec::new();
        for directory in directories {
            if cancellation.is_cancelled() {
                return Err(AppError::cancelled("Remote command suggestions were cancelled"));
            }
            let key = (host_id.as_str().to_owned(), directory.as_str().to_owned());
            if let Some(entries) = self.directories.get(&key).await {
                results.push(entries);
            } else {
                uncached.push(directory.clone());
            }
        }
        if uncached.is_empty() {
            return Ok((results, true));
        }

        if !self.sftp_allowed_for_host(host_id, cancellation).await? {
            return Err(AppError::capability_not_supported("SFTP is disabled for the current host"));
        }

        if let Some(lease) = lease {
            match self
                .read_directories_on_lease(
                    source,
                    host_id,
                    lease,
                    &uncached,
                    cancellation,
                    deadline,
                )
                .await
            {
                Ok((fetched, completed)) => {
                    results.extend(fetched);
                    return Ok((results, completed));
                }
                Err(error)
                    if matches!(
                        error.public_code(),
                        PublicErrorCode::Unsupported | PublicErrorCode::CapabilityNotSupported
                    ) =>
                {
                }
                Err(error) => return Err(error),
            }
        }

        let mut completed_all = true;
        for directory in uncached {
            if cancellation.is_cancelled() {
                return Err(AppError::cancelled("Remote command suggestions were cancelled"));
            }
            if Instant::now() >= deadline {
                completed_all = false;
                break;
            }
            match self
                .directory_entries(source, host_id, &directory, cancellation, deadline)
                .await
            {
                Ok(Some(entries)) => results.push(entries),
                Ok(None) => completed_all = false,
                Err(error)
                    if matches!(
                        error.public_code(),
                        PublicErrorCode::NotFound | PublicErrorCode::Conflict
                    ) =>
                {
                    let key = (host_id.as_str().to_owned(), directory.as_str().to_owned());
                    self.directories.insert(key, Vec::new()).await;
                }
                Err(error) => return Err(error),
            }
        }
        Ok((results, completed_all))
    }

    async fn read_directories_on_lease(
        &self,
        source: SuggestionProviderKind,
        host_id: &HostId,
        lease: &RemoteConnectionLease,
        directories: &[RemotePath],
        cancellation: &CancellationToken,
        deadline: Instant,
    ) -> AppResult<(Vec<Arc<Vec<CachedDirectoryEntry>>>, bool)> {
        if !self.policy.allows(source) {
            return Ok((Vec::new(), false));
        }
        let open_cancel = cancellation.child_token();
        let channel = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                open_cancel.cancel();
                return Err(AppError::cancelled("Remote command suggestions were cancelled"));
            }
            _ = sleep_until(deadline) => {
                open_cancel.cancel();
                return Err(AppError::timeout("Opening the SFTP channel for remote suggestions timed out"));
            }
            result = lease.open_sftp(
                OpenSftpRequest {
                    lane: ChannelLane::Interactive,
                },
                open_cancel.clone(),
            ) => result?,
        };
        let session = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Remote command suggestions were cancelled")),
            _ = sleep_until(deadline) => return Err(AppError::timeout("Initializing SFTP for remote suggestions timed out")),
            result = SftpSession::new_with_config(channel, SftpClientConfig::default()) => {
                result.map_err(|error| AppError::infrastructure_with_source("Initializing SFTP for remote suggestions failed", error))?
            }
        };

        let mut results = Vec::with_capacity(directories.len());
        let mut completed_all = true;
        let mut scan_error = None;
        for directory in directories {
            if cancellation.is_cancelled() {
                scan_error = Some(AppError::cancelled("Remote command suggestions were cancelled"));
                break;
            }
            if !self.policy.allows(source) {
                completed_all = false;
                break;
            }
            if Instant::now() >= deadline {
                completed_all = false;
                break;
            }
            let key = (host_id.as_str().to_owned(), directory.as_str().to_owned());
            if let Some(cached) = self.directories.get(&key).await {
                results.push(cached);
                continue;
            }
            let read_result = tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    scan_error = Some(AppError::cancelled("Remote command suggestions were cancelled"));
                    break;
                }
                _ = sleep_until(deadline) => {
                    completed_all = false;
                    break;
                }
                result = session.read_dir(directory.as_str()) => result,
            };
            match read_result {
                Ok(dir_entries) => {
                    let entries = dir_entries
                        .take(MAX_DIRECTORY_CACHE_ENTRIES)
                        .filter_map(|entry| {
                            let name = entry.file_name();
                            if name.is_empty()
                                || name == "."
                                || name == ".."
                                || name.chars().any(char::is_control)
                            {
                                return None;
                            }
                            let metadata = entry.metadata();
                            let kind = match metadata.file_type() {
                                FileType::Dir => FileEntryKind::Directory,
                                FileType::File => FileEntryKind::File,
                                FileType::Symlink => FileEntryKind::Symlink,
                                FileType::Other => FileEntryKind::Other,
                            };
                            let executable = metadata
                                .permissions
                                .is_some_and(|permissions| permissions & 0o111 != 0);
                            Some(CachedDirectoryEntry {
                                name,
                                kind,
                                executable,
                            })
                        })
                        .collect::<Vec<_>>();
                    let entries = Arc::new(entries);
                    self.directories.insert(key, (*entries).clone()).await;
                    results.push(entries);
                }
                Err(SftpError::Status(status))
                    if matches!(
                        status.status_code,
                        StatusCode::NoSuchFile | StatusCode::PermissionDenied | StatusCode::Failure
                    ) =>
                {
                    self.directories.insert(key, Vec::new()).await;
                }
                Err(SftpError::Timeout) => {
                    completed_all = false;
                    break;
                }
                Err(error) => {
                    scan_error = Some(AppError::infrastructure_with_source(
                        "Reading the SFTP directory for remote suggestions failed",
                        error,
                    ));
                    break;
                }
            }
        }
        let _ = timeout(REMOTE_OPERATION_CLEANUP_BUDGET, session.close()).await;
        if let Some(error) = scan_error {
            return Err(error);
        }
        Ok((results, completed_all))
    }

    async fn sftp_allowed_for_host(
        &self,
        host_id: &HostId,
        cancellation: &CancellationToken,
    ) -> AppResult<bool> {
        let Some(hosts) = &self.host_management else {
            return Ok(true);
        };
        let host = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Remote command suggestions were cancelled")),
            host = hosts.load_host(host_id) => host?,
        };
        Ok(host.is_none_or(|host| {
            HostSftpOptions::enabled_for(host.protocol, host.sftp_options.enabled)
        }))
    }

    pub(super) async fn run_bounded<T, Build, Fut>(
        &self,
        cancellation: &CancellationToken,
        deadline: Instant,
        build: Build,
    ) -> AppResult<Option<T>>
    where
        Build: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = AppResult<T>>,
    {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The remote suggestion query was cancelled"));
        }
        if Instant::now() >= deadline {
            return Err(AppError::timeout("The remote suggestion action timed out"));
        }
        let operation_cancel = cancellation.child_token();
        let operation = build(operation_cancel.clone());
        tokio::pin!(operation);
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                operation_cancel.cancel();
                let _ = timeout(REMOTE_OPERATION_CLEANUP_BUDGET, &mut operation).await;
                Err(AppError::cancelled("The remote suggestion query was cancelled"))
            }
            _ = sleep_until(deadline) => {
                operation_cancel.cancel();
                let _ = timeout(REMOTE_OPERATION_CLEANUP_BUDGET, &mut operation).await;
                Err(AppError::timeout("The remote suggestion action timed out"))
            }
            result = &mut operation => match result {
                Ok(value) => Ok(Some(value)),
                Err(error) => Err(error),
            }
        }
    }

    pub(super) fn request_host(
        request: &CommandSuggestionRequest,
        cancellation: &CancellationToken,
    ) -> AppResult<Option<HostId>> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The remote suggestion query was cancelled"));
        }
        if request.target != CommandHistoryTarget::Ssh {
            return Ok(None);
        }
        let Some(value) = request.remote_host_id.as_deref() else {
            return Ok(None);
        };
        Ok(HostId::parse(value).ok())
    }

    pub(super) fn command_cache_key(
        host_id: &HostId,
        request: &CommandSuggestionRequest,
    ) -> (String, String) {
        (
            host_id.as_str().to_owned(),
            request.session_id.clone().unwrap_or_default(),
        )
    }

    pub(super) fn cwd_cache_key(
        host_id: &HostId,
        request: &CommandSuggestionRequest,
    ) -> (String, String) {
        (
            host_id.as_str().to_owned(),
            request.cwd.clone().unwrap_or_default(),
        )
    }
}

#[async_trait::async_trait]
impl CommandSuggestionProvider for RemoteCommandSuggestionProvider {
    fn supported_providers(&self) -> Vec<SuggestionProviderKind> {
        vec![
            SuggestionProviderKind::RemotePath,
            SuggestionProviderKind::RemoteCommand,
            SuggestionProviderKind::Git,
        ]
    }

    fn supports_provider_target(
        &self,
        provider: SuggestionProviderKind,
        target: CommandHistoryTarget,
    ) -> bool {
        match provider {
            SuggestionProviderKind::Git => matches!(
                target,
                CommandHistoryTarget::Local | CommandHistoryTarget::Ssh
            ),
            SuggestionProviderKind::RemotePath | SuggestionProviderKind::RemoteCommand => {
                target == CommandHistoryTarget::Ssh
            }
            _ => false,
        }
    }

    async fn suggest(
        &self,
        request: CommandSuggestionRequest,
        cancellation: CancellationToken,
    ) -> AppResult<Vec<CommandSuggestionCandidate>> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The remote suggestion query was cancelled"));
        }
        if request.target == CommandHistoryTarget::Local {
            return local::git_suggestions(&request, cancellation).await;
        }
        let input_characters = request
            .input
            .chars()
            .take(MAX_REQUEST_INPUT_CHARACTERS + 1)
            .count();
        if !self.policy.runtime_available()
            || request.target != CommandHistoryTarget::Ssh
            || request.session_id.as_deref().is_none_or(|session| {
                session.trim().is_empty()
                    || session
                        .chars()
                        .take(MAX_REQUEST_CONTEXT_CHARACTERS + 1)
                        .count()
                        > MAX_REQUEST_CONTEXT_CHARACTERS
                    || session.chars().any(char::is_control)
            })
            || request.generation.is_none()
            || input_characters > MAX_REQUEST_INPUT_CHARACTERS
            || request.cursor != input_characters
            || request.input.chars().any(char::is_control)
            || request.cwd.as_deref().is_some_and(|cwd| {
                cwd.chars().take(MAX_REQUEST_CWD_CHARACTERS + 1).count()
                    > MAX_REQUEST_CWD_CHARACTERS
                    || cwd.chars().any(char::is_control)
            })
            || request.context_key.as_deref().is_some_and(|context| {
                context
                    .chars()
                    .take(MAX_REQUEST_CONTEXT_CHARACTERS + 1)
                    .count()
                    > MAX_REQUEST_CONTEXT_CHARACTERS
                    || context.chars().any(char::is_control)
            })
            || request.shell.as_deref().is_some_and(|shell| {
                shell.chars().take(257).count() > 256 || shell.chars().any(char::is_control)
            })
            || request
                .providers
                .as_ref()
                .is_some_and(|providers| providers.is_empty())
        {
            return Ok(Vec::new());
        }
        let Some(host_id) = Self::request_host(&request, &cancellation)? else {
            return Ok(Vec::new());
        };
        let path_only = requested(&request, SuggestionProviderKind::RemotePath)
            && !requested(&request, SuggestionProviderKind::RemoteCommand)
            && !requested(&request, SuggestionProviderKind::Git);
        let initial_shell = if path_only {
            syntax::named_shell_family(request.shell.as_deref())
        } else {
            syntax::ShellFamily::Unknown
        };
        let Some(initial_prefix) =
            syntax::parse_prefix(&request.input, request.cursor, initial_shell)
        else {
            return Ok(Vec::new());
        };
        let deadline = Instant::now() + REMOTE_QUERY_BUDGET;
        let operation_deadline = deadline - REMOTE_EXECUTION_RESERVE;
        let host_backing_off = self.host_failures.is_backing_off(host_id.as_str()).await;
        let cached_shell = self
            .host_shells
            .get(&host_id.as_str().to_owned())
            .await
            .map(|entry| *entry);
        let cached_shell_supports_exec =
            cached_shell.is_none_or(|(_, dialect)| dialect != RemoteShellDialect::Unknown);
        let cached_shell_supports_command = cached_shell.is_none_or(|(kind, dialect)| {
            matches!(
                kind,
                RemoteShellKind::Bash
                    | RemoteShellKind::Zsh
                    | RemoteShellKind::Fish
                    | RemoteShellKind::PowerShell
            ) && dialect != RemoteShellDialect::Unknown
        });
        let dynamic_command = requested(&request, SuggestionProviderKind::RemoteCommand)
            && self.policy.allows(SuggestionProviderKind::RemoteCommand)
            && remote_command::requires_remote_query(&initial_prefix);
        let command_cache_key = Self::command_cache_key(&host_id, &request);
        let sftp_allowed = if dynamic_command
            && !host_backing_off
            && cached_shell_supports_command
            && self.executables.get(&command_cache_key).await.is_none()
            && !self.executables.is_backing_off(&command_cache_key).await
        {
            self.sftp_allowed_for_host(&host_id, &cancellation).await?
        } else {
            true
        };
        let dynamic_command_needs_ssh = dynamic_command
            && sftp_allowed
            && !host_backing_off
            && cached_shell_supports_command
            && self.executables.get(&command_cache_key).await.is_none()
            && !self.executables.is_backing_off(&command_cache_key).await;
        let git_query_kind = if requested(&request, SuggestionProviderKind::Git)
            && self.policy.allows(SuggestionProviderKind::Git)
            && request.cwd.as_deref().is_some_and(is_absolute_remote_cwd)
        {
            git::required_remote_query_kind(&initial_prefix)
        } else {
            None
        };
        let dynamic_git_needs_ssh = if host_backing_off || !cached_shell_supports_exec {
            false
        } else {
            match git_query_kind {
                Some(git::GitRemoteQueryKind::Refs) => {
                    let key = command_cache_key_for_git(&host_id, &request);
                    self.git_refs.get(&key).await.is_none()
                        && !self.git_refs.is_backing_off(&key).await
                }
                Some(git::GitRemoteQueryKind::Remotes) => {
                    let key = command_cache_key_for_git(&host_id, &request);
                    self.git_remotes.get(&key).await.is_none()
                        && !self.git_remotes.is_backing_off(&key).await
                }
                None => false,
            }
        };
        let needs_ssh = dynamic_command_needs_ssh || dynamic_git_needs_ssh;
        let _remote_exec_guard = if needs_ssh {
            let guard = tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(AppError::cancelled("The remote suggestion query was cancelled")),
                _ = sleep_until(operation_deadline) => return Err(AppError::timeout("Waiting for a remote suggestion slot timed out")),
                guard = self.remote_exec_gate.lock() => guard,
            };
            Some(guard)
        } else {
            None
        };
        let needs_ssh = if needs_ssh {
            let still_backing_off = self.host_failures.is_backing_off(host_id.as_str()).await;
            if still_backing_off {
                false
            } else {
                let latest_shell = self
                    .host_shells
                    .get(&host_id.as_str().to_owned())
                    .await
                    .map(|entry| *entry);
                let latest_shell_supports_exec =
                    latest_shell.is_none_or(|(_, dialect)| dialect != RemoteShellDialect::Unknown);
                let latest_shell_supports_command = latest_shell.is_none_or(|(kind, dialect)| {
                    matches!(
                        kind,
                        RemoteShellKind::Bash
                            | RemoteShellKind::Zsh
                            | RemoteShellKind::Fish
                            | RemoteShellKind::PowerShell
                    ) && dialect != RemoteShellDialect::Unknown
                });
                let command_missing = dynamic_command_needs_ssh
                    && latest_shell_supports_command
                    && self.executables.get(&command_cache_key).await.is_none()
                    && !self.executables.is_backing_off(&command_cache_key).await;
                let git_missing = match git_query_kind {
                    Some(git::GitRemoteQueryKind::Refs)
                        if dynamic_git_needs_ssh && latest_shell_supports_exec =>
                    {
                        let key = command_cache_key_for_git(&host_id, &request);
                        self.git_refs.get(&key).await.is_none()
                            && !self.git_refs.is_backing_off(&key).await
                    }
                    Some(git::GitRemoteQueryKind::Remotes)
                        if dynamic_git_needs_ssh && latest_shell_supports_exec =>
                    {
                        let key = command_cache_key_for_git(&host_id, &request);
                        self.git_remotes.get(&key).await.is_none()
                            && !self.git_remotes.is_backing_off(&key).await
                    }
                    _ => false,
                };
                command_missing || git_missing
            }
        } else {
            false
        };
        if needs_ssh {
            self.flush_pending_cleanup(deadline).await?;
        }
        let lease = if needs_ssh {
            match self
                .connect_for_suggestions(&host_id, &cancellation, operation_deadline, deadline)
                .await
            {
                Ok(lease) => {
                    if let Some(lease) = lease.as_ref() {
                        let detected = (lease.shell_kind(), lease.shell_dialect());
                        self.host_shells
                            .insert(host_id.as_str().to_owned(), detected)
                            .await;
                    }
                    lease
                }
                Err(error) => {
                    if !cancellation.is_cancelled() && should_mark_host_failure(&error) {
                        self.mark_host_failure(
                            &host_id,
                            error.public_code() == PublicErrorCode::AuthenticationFailed,
                        )
                        .await;
                    }
                    return Err(error);
                }
            }
        } else {
            None
        };
        let trusted_shell = lease
            .as_ref()
            .map(|lease| (lease.shell_kind(), lease.shell_dialect()))
            .or(cached_shell)
            .or(self
                .host_shells
                .get(&host_id.as_str().to_owned())
                .await
                .map(|entry| *entry));
        let shell = trusted_shell
            .map(|(kind, _)| syntax::remote_shell_family(kind))
            .unwrap_or(initial_shell);
        let Some(prefix) = syntax::parse_prefix(&request.input, request.cursor, shell) else {
            if let Some(lease) = lease {
                self.close_lease(lease, deadline).await?;
            }
            return Ok(Vec::new());
        };
        let host_failure_recorded = AtomicBool::new(false);
        let query = RemoteSuggestionQuery {
            request: &request,
            prefix: &prefix,
            host_id: &host_id,
            lease: lease.as_ref(),
            trusted_shell,
            cancellation: &cancellation,
            operation_deadline,
            cleanup_deadline: deadline,
            host_failure_recorded: &host_failure_recorded,
        };
        let candidates = async {
            let mut candidates = Vec::new();
            if self.policy.allows(SuggestionProviderKind::RemotePath)
                && requested(&request, SuggestionProviderKind::RemotePath)
            {
                let source_candidates = remote_path::suggestions(self, &query).await?;
                if self.policy.allows(SuggestionProviderKind::RemotePath) {
                    candidates.extend(source_candidates);
                }
            }
            if self.policy.allows(SuggestionProviderKind::RemoteCommand)
                && requested(&request, SuggestionProviderKind::RemoteCommand)
            {
                let source_candidates = remote_command::suggestions(self, &query).await?;
                if self.policy.allows(SuggestionProviderKind::RemoteCommand) {
                    candidates.extend(source_candidates);
                }
            }
            if self.policy.allows(SuggestionProviderKind::Git)
                && requested(&request, SuggestionProviderKind::Git)
            {
                let source_candidates = git::suggestions(self, &query).await?;
                if self.policy.allows(SuggestionProviderKind::Git) {
                    candidates.extend(source_candidates);
                }
            }
            Ok::<_, AppError>(candidates)
        }
        .await;
        if let Some(lease) = lease {
            if candidates.is_ok() && !host_failure_recorded.load(Ordering::Acquire) {
                self.host_failures.clear(host_id.as_str()).await;
            } else if let Err(error) = &candidates
                && !cancellation.is_cancelled()
                && should_mark_host_failure(error)
            {
                self.mark_host_failure(
                    &host_id,
                    error.public_code() == PublicErrorCode::AuthenticationFailed,
                )
                .await;
            }
            let close_result = self.close_lease(lease, deadline).await;
            if candidates.is_ok() {
                close_result?;
            }
        }
        let mut candidates = candidates?;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The remote suggestion query was cancelled"));
        }
        candidates.truncate(request.limit.unwrap_or(20).clamp(1, 100));
        Ok(candidates)
    }
}

fn should_mark_host_failure(error: &AppError) -> bool {
    matches!(
        error.public_code(),
        PublicErrorCode::Infrastructure
            | PublicErrorCode::Timeout
            | PublicErrorCode::AuthenticationFailed
    )
}

fn is_absolute_remote_cwd(cwd: &str) -> bool {
    let bytes = cwd.as_bytes();
    cwd.starts_with('/')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/'))
}

async fn collect_command_output(
    stream: &mut CommandStreamHandle,
    cancellation: &CancellationToken,
    deadline: Instant,
    maximum_bytes: usize,
) -> AppResult<Option<Vec<u8>>> {
    let mut stdout = Vec::new();
    let mut total_bytes = 0usize;
    loop {
        let event = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("The remote suggestion query was cancelled")),
            _ = sleep_until(deadline) => return Err(AppError::timeout("Reading the remote suggestion output timed out")),
            event = stream.next_event() => event,
        };
        let event = event?.ok_or_else(|| AppError::infrastructure("The remote suggestion output ended early"))?;
        match event {
            CommandEvent::Stdout(bytes) => {
                total_bytes = total_bytes.saturating_add(bytes.len());
                if total_bytes > maximum_bytes {
                    return Err(AppError::infrastructure("The remote suggestion output exceeds the limit"));
                }
                stdout.extend(bytes);
            }
            CommandEvent::Stderr(bytes) => {
                total_bytes = total_bytes.saturating_add(bytes.len());
                if total_bytes > maximum_bytes {
                    return Err(AppError::infrastructure("The remote suggestion output exceeds the limit"));
                }
            }
            CommandEvent::Exited { code, signal } => {
                return Ok((code == Some(0) && signal.is_none()).then_some(stdout));
            }
        }
    }
}
