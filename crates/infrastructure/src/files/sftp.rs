//! Files over SFTP; the shared connection service connects and signs in.

use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{Arc, Weak},
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{
        ChannelLane, ConnectionIntent, OpenSftpRequest, RemoteConnectionLease,
        RemoteConnectionService, SftpChannelHandle,
        management::{HostManagementService, HostSftpOptions},
    },
    files::FileAccessProvider,
};
use dustterm_domain::files::{
    DeleteTargetKind, DirectoryListing, FileEndpoint, FileEntry, FileEntryKind, FilePreview,
    FileRevision, LineEnding, RemotePath, TextDocument, WriteTextRequest, WriteTextResult,
    WriteTextStrategy,
};
use futures_util::{StreamExt, stream::FuturesOrdered};
use russh_sftp::{
    client::{Config as SftpClientConfig, RawSftpSession, SftpSession, error::Error as SftpError},
    protocol::{FileAttributes, FileType, OpenFlags, Packet, StatusCode},
};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::{Mutex, OwnedMutexGuard},
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const POSIX_RENAME_EXTENSION: &str = "posix-rename@openssh.com";

type SftpWriteLocks = HashMap<(String, String), Weak<Mutex<()>>>;

#[derive(Clone)]
pub struct SftpFileProvider {
    connections: Arc<dyn RemoteConnectionService>,
    write_locks: Arc<Mutex<SftpWriteLocks>>,
    host_management: Option<HostManagementService>,
}

impl SftpFileProvider {
    pub fn new(connections: Arc<dyn RemoteConnectionService>) -> Self {
        Self {
            connections,
            write_locks: Arc::new(Mutex::new(HashMap::new())),
            host_management: None,
        }
    }

    pub fn with_host_management(mut self, host_management: HostManagementService) -> Self {
        self.host_management = Some(host_management);
        self
    }

    pub(super) async fn open_session(
        &self,
        host_id: &dustterm_domain::identity::HostId,
        lane: ChannelLane,
        cancellation: CancellationToken,
    ) -> AppResult<(SftpSession, RemoteConnectionLease)> {
        self.open_session_with_config(host_id, lane, cancellation, SftpClientConfig::default())
            .await
    }

    /// The sessions of a transfer. The second one reads ahead and commits files; its size limits
    /// also decide how large the writes may be.
    pub(super) async fn open_transfer_sessions(
        &self,
        host_id: &dustterm_domain::identity::HostId,
        cancellation: CancellationToken,
        mut config: SftpClientConfig,
    ) -> AppResult<(SftpSession, RemoteBulkSession, RemoteConnectionLease)> {
        let lease = self.connect(host_id, &cancellation).await?;
        let window = u64::from(config.max_packet_len) * config.max_concurrent_writes as u64;
        let bulk = match open_bulk_session(
            &lease,
            &cancellation,
            window,
            config.request_timeout_secs,
        )
        .await
        {
            Ok(bulk) => bulk,
            Err(error) => {
                close_sftp_initialization_lease(&lease, "SFTP transfer session failed").await?;
                return Err(map_remote_commit_error(error));
            }
        };
        if let Some(packet) = bulk.write_packet_bytes {
            config.max_packet_len = packet;
        }
        config.max_concurrent_writes = packets_in_window(window, config.max_packet_len);
        let (session, lease) =
            initialize_sftp_session_on_lease(lease, ChannelLane::Bulk, cancellation, config)
                .await?;
        Ok((session, bulk, lease))
    }

    pub(super) async fn open_session_with_config(
        &self,
        host_id: &dustterm_domain::identity::HostId,
        lane: ChannelLane,
        cancellation: CancellationToken,
        config: SftpClientConfig,
    ) -> AppResult<(SftpSession, RemoteConnectionLease)> {
        let lease = self.connect(host_id, &cancellation).await?;
        initialize_sftp_session_on_lease(lease, lane, cancellation, config).await
    }

    async fn connect(
        &self,
        host_id: &dustterm_domain::identity::HostId,
        cancellation: &CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        if let Some(hosts) = &self.host_management {
            let host = tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(AppError::cancelled("The SFTP file action was cancelled")),
                host = hosts.load_host(host_id) => host?,
            };
            if host.is_some_and(|host| {
                !HostSftpOptions::enabled_for(host.protocol, host.sftp_options.enabled)
            }) {
                return Err(AppError::unsupported(
                    "SFTP is off for this host; enable it in the connection's transfer settings and try again",
                ));
            }
        }
        self.connections
            .connect(
                host_id.clone(),
                ConnectionIntent::Sftp,
                cancellation.clone(),
            )
            .await
    }

    async fn write_lock(
        &self,
        host_id: &dustterm_domain::identity::HostId,
        path: &RemotePath,
    ) -> OwnedMutexGuard<()> {
        let key = (host_id.as_str().to_owned(), path.as_str().to_owned());
        let lock = {
            let mut locks = self.write_locks.lock().await;
            locks.retain(|_, lock| lock.strong_count() > 0);
            match locks.get(&key).and_then(Weak::upgrade) {
                Some(lock) => lock,
                None => {
                    let lock = Arc::new(Mutex::new(()));
                    locks.insert(key, Arc::downgrade(&lock));
                    lock
                }
            }
        };
        lock.lock_owned().await
    }

    async fn commit_staged_file(
        &self,
        lease: &RemoteConnectionLease,
        temporary: &RemotePath,
        destination: &RemotePath,
        mode: RemoteCommitMode,
        cancellation: CancellationToken,
    ) -> Result<(), RemoteCommitError> {
        let session = open_bulk_session(lease, &cancellation, 0, 10).await?;
        let result = if cancellation.is_cancelled() {
            Err(RemoteCommitError::Application(AppError::cancelled(
                "Committing the SFTP file was cancelled",
            )))
        } else {
            session.commit(temporary, destination, mode).await
        };
        if let Err(error) = session.close()
            && result.is_ok()
        {
            tracing::warn!(error_kind = ?sftp_error_kind(&error), "Closing the channel after the SFTP commit failed");
        }
        result
    }
}

/// Every server has to accept this much in one request.
const SAFE_PACKET_BYTES: u32 = 32 * 1024;
const LIMITS_EXTENSION: &str = "limits@openssh.com";
/// Handle, offset and the like around the data of one write.
const WRITE_OVERHEAD_BYTES: u32 = 1024;

fn packets_in_window(window: u64, packet: u32) -> usize {
    (window / u64::from(packet.max(1))).clamp(1, 256) as usize
}

async fn open_bulk_session(
    lease: &RemoteConnectionLease,
    cancellation: &CancellationToken,
    window: u64,
    request_timeout_seconds: u64,
) -> Result<RemoteBulkSession, RemoteCommitError> {
    let channel = lease
        .open_sftp(
            OpenSftpRequest {
                lane: ChannelLane::Bulk,
            },
            cancellation.clone(),
        )
        .await
        .map_err(RemoteCommitError::Application)?;
    let session = RawSftpSession::new(channel);
    let version = initialize_raw_sftp_session(&session, cancellation)
        .await
        .map_err(map_raw_sftp_initialization_error)?;
    session.set_timeout(request_timeout_seconds);
    let limits = if window > 0 && version.extensions.contains_key(LIMITS_EXTENSION) {
        session.limits().await.ok()
    } else {
        None
    };
    let largest = |limit: u64| {
        u32::try_from(limit)
            .ok()
            .filter(|limit| *limit > 0)
            .map_or(SAFE_PACKET_BYTES, |limit| limit.min(256 * 1024))
    };
    let read_bytes = limits
        .as_ref()
        .map_or(SAFE_PACKET_BYTES, |limits| largest(limits.max_read_len));
    Ok(RemoteBulkSession {
        posix_rename: version.extensions.contains_key(POSIX_RENAME_EXTENSION),
        session: Arc::new(session),
        read_bytes,
        reads_ahead: packets_in_window(window, read_bytes),
        write_packet_bytes: limits
            .is_none()
            .then_some(SAFE_PACKET_BYTES + WRITE_OVERHEAD_BYTES),
    })
}

/// Reads files ahead and puts finished files in their place. A commit uses only renames: hard
/// links are missing on FAT disks and on many servers.
#[derive(Clone)]
pub(super) struct RemoteBulkSession {
    session: Arc<RawSftpSession>,
    posix_rename: bool,
    read_bytes: u32,
    reads_ahead: usize,
    /// Set for a server that does not tell its limits.
    write_packet_bytes: Option<u32>,
}

impl RemoteBulkSession {
    pub(super) fn close(&self) -> Result<(), SftpError> {
        self.session.close_session()
    }

    /// Reads `offset..end` of the file.
    pub(super) async fn open_reader(
        &self,
        path: &RemotePath,
        offset: u64,
        end: u64,
    ) -> AppResult<RemoteReader> {
        let handle = self
            .session
            .open(path.as_str(), OpenFlags::READ, FileAttributes::empty())
            .await
            .map_err(map_sftp_error)?
            .handle;
        Ok(RemoteReader {
            session: self.session.clone(),
            handle,
            next: offset,
            end,
            chunk: self.read_bytes,
            reads_ahead: self.reads_ahead,
            pending: FuturesOrdered::new(),
        })
    }

    pub(super) async fn commit(
        &self,
        temporary: &RemotePath,
        destination: &RemotePath,
        mode: RemoteCommitMode,
    ) -> Result<(), RemoteCommitError> {
        match mode {
            RemoteCommitMode::CreateNew => {
                // The plain rename must not replace a file, but not every server keeps to that.
                match self.session.lstat(destination.as_str()).await {
                    Ok(_) => {
                        return Err(RemoteCommitError::Application(AppError::conflict(
                            "The target to create already exists",
                        )));
                    }
                    Err(SftpError::Status(status))
                        if status.status_code == StatusCode::NoSuchFile => {}
                    Err(error) => return Err(RemoteCommitError::NotCommitted(error)),
                }
                self.rename(temporary.as_str(), destination.as_str()).await
            }
            RemoteCommitMode::ReplaceExisting if self.posix_rename => {
                let payload = encode_posix_rename(temporary.as_str(), destination.as_str())
                    .map_err(RemoteCommitError::Application)?;
                match self
                    .session
                    .extended(POSIX_RENAME_EXTENSION, payload)
                    .await
                {
                    Ok(Packet::Status(status)) if status.status_code == StatusCode::Ok => Ok(()),
                    Ok(Packet::Status(status)) => {
                        Err(RemoteCommitError::NotCommitted(SftpError::Status(status)))
                    }
                    Ok(_) => Err(RemoteCommitError::CommitUnknown(
                        SftpError::UnexpectedPacket,
                    )),
                    Err(error) => Err(rename_error(error)),
                }
            }
            RemoteCommitMode::ReplaceExisting => {
                self.replace_in_steps(temporary, destination).await
            }
        }
    }

    /// For servers that cannot replace a file in one step: the old file waits under another name
    /// until the new one is in place.
    async fn replace_in_steps(
        &self,
        temporary: &RemotePath,
        destination: &RemotePath,
    ) -> Result<(), RemoteCommitError> {
        let previous = format!("{}.{}.old", destination.as_str(), Uuid::new_v4().simple());
        self.rename(destination.as_str(), &previous).await?;
        if let Err(error) = self.rename(temporary.as_str(), destination.as_str()).await {
            return Err(
                match self.session.rename(previous, destination.as_str()).await {
                    Ok(_) => error,
                    Err(restore) => RemoteCommitError::CommitUnknown(restore),
                },
            );
        }
        if let Err(error) = self.session.remove(previous).await {
            tracing::warn!(error_kind = ?sftp_error_kind(&error), "The replaced file could not be removed");
        }
        Ok(())
    }

    async fn rename(&self, from: &str, to: &str) -> Result<(), RemoteCommitError> {
        self.session
            .rename(from, to)
            .await
            .map(|_| ())
            .map_err(rename_error)
    }
}

type PendingRead = Pin<Box<dyn Future<Output = Result<(u32, Vec<u8>), SftpError>> + Send>>;

/// Asks for the next parts of a file before the earlier ones arrive. One request at a time would
/// wait a whole round trip for each part.
pub(super) struct RemoteReader {
    session: Arc<RawSftpSession>,
    handle: String,
    next: u64,
    end: u64,
    chunk: u32,
    reads_ahead: usize,
    pending: FuturesOrdered<PendingRead>,
}

impl RemoteReader {
    /// Empty at the end.
    pub(super) async fn next_part(&mut self) -> std::io::Result<Vec<u8>> {
        while self.pending.len() < self.reads_ahead && self.next < self.end {
            let length = u64::from(self.chunk).min(self.end - self.next) as u32;
            self.pending.push_back(Box::pin(read_part(
                self.session.clone(),
                self.handle.clone(),
                self.next,
                length,
            )));
            self.next += u64::from(length);
        }
        match self.pending.next().await {
            None => Ok(Vec::new()),
            Some(Ok((expected, bytes))) => {
                if bytes.len() < expected as usize {
                    // The file became shorter; the parts behind this one do not follow it.
                    self.end = 0;
                    self.pending.clear();
                }
                Ok(bytes)
            }
            Some(Err(error)) => Err(std::io::Error::other(error.to_string())),
        }
    }
}

impl Drop for RemoteReader {
    fn drop(&mut self) {
        let session = self.session.clone();
        let handle = std::mem::take(&mut self.handle);
        // Nothing depends on the answer, so the transfer does not wait for it.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                let _ = session.close(handle).await;
            });
        }
    }
}

/// A server may answer with less than was asked for.
async fn read_part(
    session: Arc<RawSftpSession>,
    handle: String,
    offset: u64,
    length: u32,
) -> Result<(u32, Vec<u8>), SftpError> {
    let mut bytes: Vec<u8> = Vec::new();
    while bytes.len() < length as usize {
        let wanted = length - bytes.len() as u32;
        match session
            .read(handle.as_str(), offset + bytes.len() as u64, wanted)
            .await
        {
            Ok(part) if part.data.is_empty() => break,
            Ok(part) if bytes.is_empty() => bytes = part.data,
            Ok(part) => bytes.extend_from_slice(&part.data),
            Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => break,
            Err(error) => return Err(error),
        }
    }
    Ok((length, bytes))
}

/// A refusal by the server changed nothing; after any other error the result is not known.
fn rename_error(error: SftpError) -> RemoteCommitError {
    match error {
        SftpError::Status(_) => RemoteCommitError::NotCommitted(error),
        error => RemoteCommitError::CommitUnknown(error),
    }
}

async fn initialize_sftp_session_on_lease(
    lease: RemoteConnectionLease,
    lane: ChannelLane,
    cancellation: CancellationToken,
    config: SftpClientConfig,
) -> AppResult<(SftpSession, RemoteConnectionLease)> {
    let channel = match lease
        .open_sftp(OpenSftpRequest { lane }, cancellation.clone())
        .await
    {
        Ok(channel) => channel,
        Err(error) => {
            if let Err(close_error) =
                close_sftp_initialization_lease(&lease, "SFTP channel open failed").await
            {
                tracing::warn!(
                    operation_error = ?error.public_code(),
                    close_error = ?close_error.public_code(),
                    "SFTP channel open failed and its lease could not be confirmed closed"
                );
                return Err(close_error);
            }
            return Err(error);
        }
    };

    match initialize_sftp_client(channel, &cancellation, config).await {
        Err(SftpClientInitializationError::Cancelled) => {
            close_sftp_initialization_lease(&lease, "SFTP session initialization cancelled")
                .await?;
            Err(AppError::cancelled("Initializing the SFTP file session was cancelled"))
        }
        Ok(session) => Ok((session, lease)),
        Err(SftpClientInitializationError::Protocol(error)) => {
            if let Err(close_error) =
                close_sftp_initialization_lease(&lease, "SFTP session initialization failed").await
            {
                tracing::warn!(
                    operation_error = ?sftp_error_kind(&error),
                    close_error = ?close_error.public_code(),
                    "SFTP session initialization failed and its lease could not be confirmed closed"
                );
                return Err(close_error);
            }
            Err(map_sftp_error(error))
        }
    }
}

enum SftpClientInitializationError {
    Cancelled,
    Protocol(SftpError),
}

async fn initialize_sftp_client(
    channel: SftpChannelHandle,
    cancellation: &CancellationToken,
    config: SftpClientConfig,
) -> Result<SftpSession, SftpClientInitializationError> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(SftpClientInitializationError::Cancelled),
        result = SftpSession::new_with_config(channel, config) => {
            result.map_err(SftpClientInitializationError::Protocol)
        }
    }
}

enum RawSftpInitializationError {
    Cancelled,
    Protocol(SftpError),
    ChannelClose {
        initialization: Option<SftpError>,
        error: SftpError,
    },
}

async fn initialize_raw_sftp_session(
    session: &RawSftpSession,
    cancellation: &CancellationToken,
) -> Result<russh_sftp::protocol::Version, RawSftpInitializationError> {
    let initialization = tokio::select! {
        biased;
        _ = cancellation.cancelled() => None,
        result = session.init() => Some(result),
    };
    match initialization {
        None => match session.close_session() {
            Ok(()) => Err(RawSftpInitializationError::Cancelled),
            Err(error) => Err(RawSftpInitializationError::ChannelClose {
                initialization: None,
                error,
            }),
        },
        Some(Ok(version)) => Ok(version),
        Some(Err(initialization)) => match session.close_session() {
            Ok(()) => Err(RawSftpInitializationError::Protocol(initialization)),
            Err(error) => Err(RawSftpInitializationError::ChannelClose {
                initialization: Some(initialization),
                error,
            }),
        },
    }
}

fn map_raw_sftp_initialization_error(error: RawSftpInitializationError) -> RemoteCommitError {
    match error {
        RawSftpInitializationError::Cancelled => {
            RemoteCommitError::Application(AppError::cancelled("Initializing the SFTP file commit was cancelled"))
        }
        RawSftpInitializationError::Protocol(error) => RemoteCommitError::NotCommitted(error),
        RawSftpInitializationError::ChannelClose {
            initialization,
            error,
        } => {
            tracing::warn!(
                initialization_error = ?initialization.as_ref().map(sftp_error_kind),
                close_error = ?sftp_error_kind(&error),
                "Closing the subchannel after the SFTP initialization was not confirmed"
            );
            RemoteCommitError::Application(AppError::infrastructure_with_source(
                "Closing the subchannel after the SFTP initialization was not confirmed",
                error,
            ))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemoteCommitMode {
    CreateNew,
    ReplaceExisting,
}

pub(super) enum RemoteCommitError {
    Application(AppError),
    NotCommitted(SftpError),
    CommitUnknown(SftpError),
}

#[async_trait]
impl FileAccessProvider for SftpFileProvider {
    fn supports(&self, endpoint: &FileEndpoint) -> bool {
        matches!(endpoint, FileEndpoint::Remote { .. })
    }

    async fn list_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        let (host_id, path) = remote_endpoint(&endpoint)?;
        let (session, lease) = self
            .open_session(host_id, ChannelLane::Interactive, cancellation.clone())
            .await?;
        let result = cancellable_read(&cancellation, async {
            let entries = session
                .read_dir(path.as_str())
                .await
                .map_err(map_sftp_error)?;
            project_sftp_directory(
                endpoint.clone(),
                entries.map(|entry| (entry.file_name(), entry.metadata())),
            )
        })
        .await;
        finish_session(session, lease, result).await
    }

    async fn preview_file(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        max_bytes: usize,
    ) -> AppResult<FilePreview> {
        let (host_id, path) = remote_endpoint(&endpoint)?;
        let (session, lease) = self
            .open_session(host_id, ChannelLane::Interactive, cancellation.clone())
            .await?;
        let result = cancellable_read(&cancellation, async {
            let metadata = session
                .metadata(path.as_str())
                .await
                .map_err(map_sftp_error)?;
            if !metadata.file_type().is_file() {
                return Err(AppError::conflict("The preview target is not a regular file"));
            }
            let mut file = session.open(path.as_str()).await.map_err(map_sftp_error)?;
            let mut limited = (&mut file).take(max_bytes.saturating_add(1) as u64);
            let mut bytes = Vec::with_capacity(max_bytes.min(64 * 1024));
            limited
                .read_to_end(&mut bytes)
                .await
                .map_err(map_io_error)?;
            let truncated = bytes.len() > max_bytes;
            bytes.truncate(max_bytes);
            let total_size = metadata.size;
            Ok(FilePreview {
                endpoint: endpoint.clone(),
                binary: is_binary_preview(&bytes, truncated),
                truncated: truncated || total_size.is_some_and(|size| size > max_bytes as u64),
                revision: Some(sftp_revision(&metadata, None)),
                bytes,
                total_size,
            })
        })
        .await;
        finish_session(session, lease, result).await
    }

    async fn read_text_file(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        max_bytes: usize,
    ) -> AppResult<TextDocument> {
        let (host_id, path) = remote_endpoint(&endpoint)?;
        let (session, lease) = self
            .open_session(host_id, ChannelLane::Interactive, cancellation.clone())
            .await?;
        let result = cancellable_read(&cancellation, async {
            let metadata = session
                .symlink_metadata(path.as_str())
                .await
                .map_err(map_sftp_error)?;
            if metadata.file_type().is_symlink() {
                return Err(AppError::unsupported(
                    "A symbolic link can be previewed, but editing needs its real file path",
                ));
            }
            if !metadata.file_type().is_file() {
                return Err(AppError::conflict("The edit target is not a regular file"));
            }
            let mut file = session.open(path.as_str()).await.map_err(map_sftp_error)?;
            let mut limited = (&mut file).take(max_bytes.saturating_add(1) as u64);
            let mut bytes = Vec::with_capacity(max_bytes.min(64 * 1024));
            limited
                .read_to_end(&mut bytes)
                .await
                .map_err(map_io_error)?;
            let truncated = bytes.len() > max_bytes;
            bytes.truncate(max_bytes);
            let content = String::from_utf8(bytes.clone())
                .map_err(|_| AppError::unsupported("The file is not UTF-8 text and cannot be edited as text"))?;
            Ok(TextDocument {
                endpoint: endpoint.clone(),
                line_ending: line_ending(&bytes),
                revision: sftp_revision(&metadata, Some(&bytes)),
                readonly: truncated || metadata.permissions.is_some_and(|mode| mode & 0o222 == 0),
                truncated,
                content,
            })
        })
        .await;
        finish_session(session, lease, result).await
    }

    async fn write_text_file(
        &self,
        cancellation: CancellationToken,
        request: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        let (host_id, path) = remote_endpoint(&request.endpoint)?;
        let _write_guard = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Writing the SFTP file was cancelled")),
            guard = self.write_lock(host_id, path) => guard,
        };
        let (session, lease) = self
            .open_session(host_id, ChannelLane::Interactive, cancellation.clone())
            .await?;
        let result = async {
            let current = tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(AppError::cancelled("Writing the SFTP file was cancelled")),
                result = session.symlink_metadata(path.as_str()) => result,
            };
            let (expected, existing_metadata) = match (&request.strategy, current) {
                (WriteTextStrategy::CreateNew, Ok(_)) => return Err(AppError::conflict("The target to create already exists")),
                (WriteTextStrategy::CreateNew, Err(SftpError::Status(status)))
                    if status.status_code == StatusCode::NoSuchFile => (None, None),
                (WriteTextStrategy::CreateNew, Err(error)) => return Err(map_sftp_error(error)),
                (WriteTextStrategy::CompareRevision(expected), Ok(metadata))
                    if metadata.file_type().is_symlink() => {
                    return Err(AppError::unsupported("A symbolic link can be previewed, but editing needs its real file path"));
                }
                (WriteTextStrategy::CompareRevision(expected), Ok(metadata))
                    if metadata.file_type().is_file() => (Some(expected), Some(metadata)),
                (WriteTextStrategy::CompareRevision(_), Ok(_)) => {
                    return Err(AppError::conflict("The edit target is not a regular file"));
                }
                (WriteTextStrategy::CompareRevision(_), Err(error)) => return Err(map_sftp_error(error)),
                (WriteTextStrategy::ExplicitOverwrite, Ok(metadata))
                    if metadata.file_type().is_symlink() => {
                    return Err(AppError::unsupported("A symbolic link can be previewed, but editing needs its real file path"));
                }
                (WriteTextStrategy::ExplicitOverwrite, Ok(metadata))
                    if metadata.file_type().is_file() => (None, Some(metadata)),
                (WriteTextStrategy::ExplicitOverwrite, Ok(_)) => {
                    return Err(AppError::conflict("The overwrite target is not a regular file"));
                }
                (WriteTextStrategy::ExplicitOverwrite, Err(error)) => return Err(map_sftp_error(error)),
            };
            if let (Some(expected), Some(metadata)) = (expected, existing_metadata.as_ref()) {
                let digest = if expected.content_digest.is_some() {
                    Some(read_file_bounded(&session, path.as_str(), expected.size, &cancellation).await?)
                } else {
                    None
                };
                if sftp_revision(metadata, digest.as_deref()) != *expected {
                    return Err(AppError::conflict("The file was changed by another action while it was being edited"));
                }
            }

            let temporary = temporary_remote_sibling(path)?;
            let mut file = session
                .open_with_flags(
                    temporary.as_str(),
                    OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
                )
                .await
                .map_err(map_sftp_error)?;
            if cancellation.is_cancelled() {
                drop(file);
                cleanup_remote_temporary(&session, temporary.as_str()).await;
                return Err(AppError::cancelled("Writing the SFTP file was cancelled"));
            }
            let write_result = tokio::select! {
                biased;
                _ = cancellation.cancelled() => Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled")),
                result = file.write_all(request.content.as_bytes()) => result,
            };
            if let Err(error) = write_result {
                drop(file);
                cleanup_remote_temporary(&session, temporary.as_str()).await;
                return Err(if cancellation.is_cancelled() { AppError::cancelled("Writing the SFTP file was cancelled") } else { map_io_error(error) });
            }
            if let Err(error) = file.sync_all().await {
                drop(file);
                cleanup_remote_temporary(&session, temporary.as_str()).await;
                return Err(map_sftp_error(error));
            }
            if let Err(error) = file.shutdown().await {
                drop(file);
                cleanup_remote_temporary(&session, temporary.as_str()).await;
                return Err(map_io_error(error));
            }
            drop(file);
            if cancellation.is_cancelled() {
                cleanup_remote_temporary(&session, temporary.as_str()).await;
                return Err(AppError::cancelled("Writing the SFTP file was cancelled"));
            }

            if let Some(permissions) = existing_metadata.as_ref().and_then(|metadata| metadata.permissions) {
                if let Err(error) = session
                    .set_metadata(
                        temporary.as_str(),
                        FileAttributes { permissions: Some(permissions), ..FileAttributes::empty() },
                    )
                    .await
                {
                    cleanup_remote_temporary(&session, temporary.as_str()).await;
                    return Err(map_sftp_error(error));
                }
                if cancellation.is_cancelled() {
                    cleanup_remote_temporary(&session, temporary.as_str()).await;
                    return Err(AppError::cancelled("Writing the SFTP file was cancelled"));
                }
            }

            if let Some(expected) = expected {
                let metadata = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => {
                        cleanup_remote_temporary(&session, temporary.as_str()).await;
                        return Err(AppError::cancelled("Writing the SFTP file was cancelled"));
                    }
                    result = session.symlink_metadata(path.as_str()) => result.map_err(map_sftp_error)?,
                };
                if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
                    cleanup_remote_temporary(&session, temporary.as_str()).await;
                    return Err(AppError::conflict("The edit target type changed while saving"));
                }
                let digest = if expected.content_digest.is_some() {
                    match read_file_bounded(&session, path.as_str(), expected.size, &cancellation).await {
                        Ok(bytes) => Some(bytes),
                        Err(error) => {
                            cleanup_remote_temporary(&session, temporary.as_str()).await;
                            return Err(error);
                        }
                    }
                } else {
                    None
                };
                if sftp_revision(&metadata, digest.as_deref()) != *expected {
                    cleanup_remote_temporary(&session, temporary.as_str()).await;
                    return Err(AppError::conflict("The file was changed by another action before the save was committed"));
                }
            }
            if cancellation.is_cancelled() {
                cleanup_remote_temporary(&session, temporary.as_str()).await;
                return Err(AppError::cancelled("Writing the SFTP file was cancelled"));
            }

            let strategy = match request.strategy {
                WriteTextStrategy::CreateNew => RemoteCommitMode::CreateNew,
                WriteTextStrategy::CompareRevision(_) | WriteTextStrategy::ExplicitOverwrite => {
                    RemoteCommitMode::ReplaceExisting
                }
            };
            match self
                .commit_staged_file(
                    &lease,
                    &temporary,
                    path,
                    strategy,
                    cancellation.clone(),
                )
                .await
            {
                Ok(()) => {}
                Err(error) => {
                    if !matches!(error, RemoteCommitError::CommitUnknown(_)) {
                        cleanup_remote_temporary(&session, temporary.as_str()).await;
                    }
                    return Err(map_remote_commit_error(error));
                }
            }
            let metadata = session.metadata(path.as_str()).await.map_err(|error| {
                AppError::outcome_unknown_with_source("The SFTP file was committed, but reading back its revision failed", error)
            })?;
            let bytes = request.content.as_bytes();
            Ok(WriteTextResult {
                bytes_written: bytes.len() as u64,
                revision: sftp_revision(&metadata, Some(bytes)),
            })
        }
        .await;
        finish_session(session, lease, result).await
    }

    async fn create_directory(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<()> {
        let (host_id, path) = remote_endpoint(&endpoint)?;
        let (session, lease) = self
            .open_session(host_id, ChannelLane::Interactive, cancellation.clone())
            .await?;
        let result = if cancellation.is_cancelled() {
            Err(AppError::cancelled("The SFTP file action was cancelled"))
        } else {
            session
                .create_dir(path.as_str())
                .await
                .map_err(|error| map_sftp_mutation_error(error, "The result of creating the remote directory is unknown"))
        };
        finish_session(session, lease, result).await
    }

    async fn rename(
        &self,
        cancellation: CancellationToken,
        source: FileEndpoint,
        destination: FileEndpoint,
    ) -> AppResult<()> {
        let (host_id, source_path) = remote_endpoint(&source)?;
        let (destination_host, destination_path) = remote_endpoint(&destination)?;
        if host_id != destination_host {
            return Err(AppError::unsupported("An SFTP rename must stay on the same host"));
        }
        let (session, lease) = self
            .open_session(host_id, ChannelLane::Interactive, cancellation.clone())
            .await?;
        let result = if cancellation.is_cancelled() {
            Err(AppError::cancelled("The SFTP file action was cancelled"))
        } else {
            session
                .rename(source_path.as_str(), destination_path.as_str())
                .await
                .map_err(|error| map_sftp_mutation_error(error, "The result of the SFTP rename is unknown"))
        };
        finish_session(session, lease, result).await
    }

    async fn chmod(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        mode: u32,
    ) -> AppResult<()> {
        let (host_id, path) = remote_endpoint(&endpoint)?;
        let (session, lease) = self
            .open_session(host_id, ChannelLane::Interactive, cancellation.clone())
            .await?;
        let result = if cancellation.is_cancelled() {
            Err(AppError::cancelled("The SFTP file action was cancelled"))
        } else {
            session
                .set_metadata(
                    path.as_str(),
                    FileAttributes {
                        permissions: Some(mode),
                        ..FileAttributes::empty()
                    },
                )
                .await
                .map_err(|error| map_sftp_mutation_error(error, "The result of the SFTP permission change is unknown"))
        };
        finish_session(session, lease, result).await
    }

    async fn delete(
        &self,
        cancellation: CancellationToken,
        endpoint: FileEndpoint,
        kind: DeleteTargetKind,
    ) -> AppResult<()> {
        let (host_id, path) = remote_endpoint(&endpoint)?;
        let (session, lease) = self
            .open_session(host_id, ChannelLane::Interactive, cancellation.clone())
            .await?;
        let result = if cancellation.is_cancelled() {
            Err(AppError::cancelled("The SFTP file action was cancelled"))
        } else {
            match kind {
                DeleteTargetKind::File => session.remove_file(path.as_str()).await,
                DeleteTargetKind::Directory => session.remove_dir(path.as_str()).await,
            }
            .map_err(|error| map_sftp_mutation_error(error, "The result of the SFTP delete is unknown"))
        };
        finish_session(session, lease, result).await
    }
}

fn remote_endpoint(
    endpoint: &FileEndpoint,
) -> AppResult<(&dustterm_domain::identity::HostId, &RemotePath)> {
    match endpoint {
        FileEndpoint::Remote { host_id, path } => Ok((host_id, path)),
        _ => Err(AppError::unsupported("The SFTP file adapter handles only remote host paths")),
    }
}

pub(super) fn directory_child_path(path: &RemotePath, name: &str) -> AppResult<RemotePath> {
    path.join_posix_name(name).map_err(|error| match error {
        dustterm_domain::files::FilePathError::ControlCharacter => {
            AppError::unsupported("The directory contains a name with unsupported control characters; rename it with another tool, then refresh")
        }
        _ => AppError::infrastructure("An SFTP directory entry name is invalid"),
    })
}

fn project_sftp_directory(
    endpoint: FileEndpoint,
    entries: impl Iterator<Item = (String, FileAttributes)>,
) -> AppResult<DirectoryListing> {
    let (host_id, path) = remote_endpoint(&endpoint)?;
    let mut output = Vec::new();
    for (name, metadata) in entries {
        let child = directory_child_path(path, &name)?;
        let kind = sftp_entry_kind(metadata.file_type());
        let raw = sftp_attribute_line(&name, kind, &metadata);
        let is_hidden = name.starts_with('.');
        output.push(FileEntry {
            endpoint: FileEndpoint::Remote {
                host_id: host_id.clone(),
                path: child,
            },
            name,
            kind,
            size: metadata.size,
            modified: metadata
                .mtime
                .map(|seconds| (u64::from(seconds) * 1_000_000_000).to_string()),
            permissions: metadata.permissions.map(|mode| mode & 0o7777),
            is_hidden,
            raw: Some(raw),
        });
    }
    output.sort_by(|left, right| {
        let left_directory = left.kind == FileEntryKind::Directory;
        let right_directory = right.kind == FileEntryKind::Directory;
        right_directory
            .cmp(&left_directory)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    Ok(DirectoryListing {
        directory: endpoint,
        entries: output,
    })
}

fn sftp_entry_kind(file_type: FileType) -> FileEntryKind {
    match file_type {
        FileType::Dir => FileEntryKind::Directory,
        FileType::File => FileEntryKind::File,
        FileType::Symlink => FileEntryKind::Symlink,
        FileType::Other => FileEntryKind::Other,
    }
}

fn sftp_attribute_line(name: &str, kind: FileEntryKind, attributes: &FileAttributes) -> String {
    let mode = attributes
        .permissions
        .map(|value| sftp_permission_string(kind, value & 0o7777))
        .unwrap_or_else(|| format!("{}?????????", file_type_mark(kind)));
    let owner = attributes
        .user
        .clone()
        .or_else(|| attributes.uid.map(|uid| uid.to_string()))
        .unwrap_or_else(|| "?".to_owned());
    let group = attributes
        .group
        .clone()
        .or_else(|| attributes.gid.map(|gid| gid.to_string()))
        .unwrap_or_else(|| "?".to_owned());
    let size = attributes
        .size
        .map(|size| size.to_string())
        .unwrap_or_else(|| "?".to_owned());
    let modified = attributes
        .mtime
        .map(|seconds| format!("@{seconds}"))
        .unwrap_or_else(|| "?".to_owned());
    format!("{mode} ? {owner} {group} {size} {modified} {name}")
}

fn sftp_permission_string(kind: FileEntryKind, mode: u32) -> String {
    let mut output = String::with_capacity(10);
    output.push(file_type_mark(kind));
    for (read, write, execute, special) in [
        (0o400, 0o200, 0o100, 0o4000),
        (0o040, 0o020, 0o010, 0o2000),
        (0o004, 0o002, 0o001, 0o1000),
    ] {
        output.push(if mode & read != 0 { 'r' } else { '-' });
        output.push(if mode & write != 0 { 'w' } else { '-' });
        let execute_mark = if mode & special != 0 {
            if mode & execute != 0 {
                if special == 0o1000 { 't' } else { 's' }
            } else if special == 0o1000 {
                'T'
            } else {
                'S'
            }
        } else if mode & execute != 0 {
            'x'
        } else {
            '-'
        };
        output.push(execute_mark);
    }
    output
}

fn file_type_mark(kind: FileEntryKind) -> char {
    match kind {
        FileEntryKind::File => '-',
        FileEntryKind::Directory => 'd',
        FileEntryKind::Symlink => 'l',
        FileEntryKind::Other => '?',
    }
}

fn sftp_revision(attributes: &FileAttributes, content: Option<&[u8]>) -> FileRevision {
    FileRevision {
        size: attributes.size.unwrap_or_default(),
        modified: attributes
            .mtime
            .map(|seconds| (u64::from(seconds) * 1_000_000_000).to_string()),
        permissions: attributes.permissions.map(|mode| mode & 0o7777),
        content_digest: content.map(sha256_hex),
    }
}

async fn read_file_bounded(
    session: &SftpSession,
    path: &str,
    expected_size: u64,
    cancellation: &CancellationToken,
) -> AppResult<Vec<u8>> {
    if expected_size > dustterm_application::files::MAX_TEXT_FILE_READ_BYTES as u64 {
        return Err(AppError::unsupported(
            "A file above the editing limit cannot be compared by content revision",
        ));
    }
    cancellable_read(cancellation, async {
        let mut file = session.open(path).await.map_err(map_sftp_error)?;
        let mut limited = (&mut file).take(expected_size.saturating_add(1));
        let mut bytes = Vec::with_capacity(expected_size as usize);
        limited
            .read_to_end(&mut bytes)
            .await
            .map_err(map_io_error)?;
        if bytes.len() as u64 != expected_size {
            return Err(AppError::conflict("The file changed during the revision check"));
        }
        Ok(bytes)
    })
    .await
}

fn temporary_remote_sibling(path: &RemotePath) -> AppResult<RemotePath> {
    let suffix = format!(".kerminal-edit-{}.partial", Uuid::new_v4());
    path.parent()
        .and_then(|parent| parent.join_name(&suffix).ok())
        .ok_or_else(|| AppError::invalid("A staging file cannot be created next to the remote file path"))
}

fn encode_posix_rename(source: &str, destination: &str) -> AppResult<Vec<u8>> {
    let mut payload = Vec::with_capacity(source.len() + destination.len() + 8);
    for value in [source, destination] {
        let length = u32::try_from(value.len())
            .map_err(|_| AppError::invalid("The remote path exceeds the protocol's length limit"))?;
        payload.extend_from_slice(&length.to_be_bytes());
        payload.extend_from_slice(value.as_bytes());
    }
    Ok(payload)
}

fn map_remote_commit_error(error: RemoteCommitError) -> AppError {
    match error {
        RemoteCommitError::Application(error) => error,
        RemoteCommitError::NotCommitted(error) => map_sftp_error(error),
        RemoteCommitError::CommitUnknown(error) => {
            AppError::outcome_unknown_with_source("The result of the SFTP commit is unknown; read the target again to confirm", error)
        }
    }
}

async fn cleanup_remote_temporary(session: &SftpSession, path: &str) {
    if let Err(error) = session.remove_file(path).await {
        tracing::warn!(error_kind = ?sftp_error_kind(&error), "Cleaning up the SFTP temporary file failed");
    }
}

async fn close_sftp_initialization_lease(
    lease: &RemoteConnectionLease,
    reason: &str,
) -> AppResult<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    match timeout_at(deadline, lease.close_until(deadline, reason)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(AppError::infrastructure_with_source(
            "Closing the connection after the SFTP initialization was not confirmed",
            error,
        )),
        Err(error) => Err(AppError::infrastructure_with_source(
            "Closing the connection after the SFTP initialization was not confirmed",
            error,
        )),
    }
}

pub(super) fn map_sftp_error(error: SftpError) -> AppError {
    match &error {
        SftpError::Status(status) if status.status_code == StatusCode::NoSuchFile => {
            AppError::not_found("The remote file or directory does not exist")
        }
        SftpError::Status(status) if status.status_code == StatusCode::PermissionDenied => {
            AppError::conflict("Insufficient permissions for the remote file")
        }
        SftpError::Timeout => AppError::timeout("SFTP request"),
        SftpError::Limited(_) => {
            AppError::infrastructure_with_source("The SFTP resource quota is too low or the request exceeds a limit", error)
        }
        _ => AppError::infrastructure_with_source("The SFTP file action failed", error),
    }
}

fn map_io_error(error: std::io::Error) -> AppError {
    AppError::infrastructure_with_source("The SFTP file data stream failed", error)
}

async fn finish_session<T>(
    session: SftpSession,
    lease: RemoteConnectionLease,
    result: AppResult<T>,
) -> AppResult<T> {
    let deadline = Instant::now() + Duration::from_secs(5);
    match timeout_at(deadline, session.close()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::warn!(error_kind = ?sftp_error_kind(&error), "Closing the SFTP subchannel failed")
        }
        Err(_) => tracing::warn!("Closing the SFTP subchannel exceeded the resource cleanup deadline"),
    }
    if lease
        .close_until(deadline, "SFTP operation completed")
        .await
        .is_err()
    {
        tracing::warn!("Closing the SFTP connection exceeded the resource cleanup deadline");
    }
    result
}

async fn cancellable_read<T>(
    cancellation: &CancellationToken,
    operation: impl Future<Output = AppResult<T>>,
) -> AppResult<T> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(AppError::cancelled("Reading the SFTP file was cancelled")),
        result = operation => result,
    }
}

fn map_sftp_mutation_error(error: SftpError, unknown_context: &'static str) -> AppError {
    match &error {
        SftpError::Status(_) => map_sftp_error(error),
        _ => AppError::outcome_unknown_with_source(unknown_context, error),
    }
}

fn is_binary_preview(bytes: &[u8], truncated: bool) -> bool {
    if bytes.contains(&0) {
        return true;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => false,
        Err(error) => !truncated || error.error_len().is_some(),
    }
}

pub(super) fn sftp_error_kind(error: &SftpError) -> &'static str {
    match error {
        SftpError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => "not_found",
            StatusCode::PermissionDenied => "permission_denied",
            _ => "status",
        },
        SftpError::Timeout => "timeout",
        SftpError::IO(_) => "io",
        SftpError::Limited(_) => "limit",
        SftpError::UnexpectedPacket => "unexpected_packet",
        SftpError::UnexpectedBehavior(_) => "unexpected_behavior",
    }
}

fn line_ending(bytes: &[u8]) -> LineEnding {
    let crlf = bytes.windows(2).filter(|pair| *pair == b"\r\n").count();
    let lf = bytes
        .iter()
        .filter(|byte| **byte == b'\n')
        .count()
        .saturating_sub(crlf);
    match (crlf > 0, lf > 0) {
        (true, true) => LineEnding::Mixed,
        (true, false) => LineEnding::Crlf,
        _ => LineEnding::Lf,
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
#[path = "../../tests/files/sftp_preview.rs"]
mod preview_tests;

#[cfg(test)]
#[path = "../../tests/unit/sftp_directory_names.rs"]
mod directory_name_tests;

#[cfg(test)]
#[path = "../../tests/unit/sftp_initialization_cancellation.rs"]
mod initialization_cancellation_tests;

#[cfg(test)]
#[path = "../../tests/unit/sftp_error_mapping.rs"]
mod error_mapping_tests;
