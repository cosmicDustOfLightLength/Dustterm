//! File access of both ends of a transfer.

use std::{
    io,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(not(windows))]
use std::time::Duration;

use dustterm_application::{
    AppError, AppResult,
    connections::{ChannelLane, OpenSftpRequest, RemoteConnectionLease},
};
use dustterm_domain::{
    files::{FileEndpoint, FileEntryKind, FileRevision, RemotePath},
    identity::HostId,
};
use russh_sftp::{
    client::{Config as SftpClientConfig, SftpSession, error::Error as SftpError},
    protocol::{FileAttributes, OpenFlags, StatusCode},
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;

use super::super::sftp::{
    RemoteBulkSession, RemoteCommitError, RemoteCommitMode, RemoteReader, SftpFileProvider,
};
use super::{
    BoxWriter, COPY_BUFFER_BYTES, STAGING_MARKER_MAX_BYTES, StagingArtifact, StagingDisposition,
    StagingKind, absolute_path, local_kind, local_permissions, map_atomic_commit,
    map_directory_rename_error, map_endpoint_io_error, map_io_error, map_remote_stream_error, remote_kind,
};
use crate::storage::{CommitMode, commit_staged_file};
#[derive(Clone)]
pub(super) enum EndpointSession {
    Local,
    Remote {
        host_id: HostId,
        session: Arc<SftpSession>,
        bulk: RemoteBulkSession,
        lease: RemoteConnectionLease,
    },
}

/// Reads a part of a file from either end of a transfer.
pub(super) enum SourceReader {
    Local { file: fs::File, left: u64 },
    Remote(RemoteReader),
}

impl SourceReader {
    /// Empty at the end.
    pub(super) async fn next_part(&mut self) -> io::Result<Vec<u8>> {
        match self {
            Self::Local { file, left } => {
                let mut part = vec![0_u8; (*left).min(COPY_BUFFER_BYTES as u64) as usize];
                if part.is_empty() {
                    return Ok(part);
                }
                let read = file.read(&mut part).await?;
                part.truncate(read);
                *left -= read as u64;
                Ok(part)
            }
            Self::Remote(reader) => reader.next_part().await,
        }
    }
}

impl EndpointSession {
    pub(super) async fn open(
        files: &SftpFileProvider,
        endpoint: &FileEndpoint,
        cancellation: &CancellationToken,
        config: SftpClientConfig,
    ) -> AppResult<Self> {
        match endpoint {
            FileEndpoint::Local { .. } => Ok(Self::Local),
            FileEndpoint::Remote { host_id, .. } => {
                let (session, bulk, lease) = files
                    .open_transfer_sessions(host_id, cancellation.clone(), config)
                    .await?;
                Ok(Self::Remote {
                    host_id: host_id.clone(),
                    session: Arc::new(session),
                    bulk,
                    lease,
                })
            }
            FileEndpoint::Container { .. } => Err(AppError::unsupported("SFTP transfers do not handle container paths")),
        }
    }

    pub(super) async fn close_until(&self, deadline: Instant) -> AppResult<()> {
        if let Self::Remote {
            session,
            bulk,
            lease,
            ..
        } = self
        {
            let _ = bulk.close();
            let channel_result = match timeout_at(deadline, session.close()).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(AppError::infrastructure_with_source(
                    "Closing the transfer SFTP subchannel failed",
                    error,
                )),
                Err(_) => Err(AppError::timeout("Transfer SFTP subchannel close")),
            };
            let lease_result = lease
                .close_until(deadline, "SFTP transfer endpoint completed")
                .await;
            match lease_result {
                Ok(()) => {
                    if let Err(error) = channel_result {
                        tracing::debug!(
                            error_code = error.public_code().as_str(),
                            "The SSH route is closed; the close receipt of an expired subchannel was ignored"
                        );
                    }
                    Ok(())
                }
                Err(error) => Err(error),
            }
        } else {
            Ok(())
        }
    }

    pub(super) async fn create_staging_marker(
        &self,
        artifact: &StagingArtifact,
        cancellation: &CancellationToken,
    ) -> AppResult<()> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Preparing the transfer staging was cancelled"));
        }
        let bytes = artifact.marker_bytes()?;
        match (self, &artifact.marker) {
            (Self::Local, FileEndpoint::Local { path }) => {
                let mut file = fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .await
                    .map_err(map_io_error)?;
                file.write_all(&bytes).await.map_err(map_io_error)?;
                file.sync_all().await.map_err(map_io_error)
            }
            (
                Self::Remote {
                    host_id, session, ..
                },
                FileEndpoint::Remote {
                    host_id: marker_host,
                    path,
                },
            ) if host_id == marker_host => {
                write_remote_staging_marker(session, path, &bytes, cancellation).await
            }
            _ => Err(AppError::unsupported("The staging marker does not match the access channel endpoint")),
        }
    }

    pub(super) async fn verify_staging_marker(&self, artifact: &StagingArtifact) -> AppResult<()> {
        let expected = artifact.marker_bytes()?;
        let actual = self.read_staging_marker(&artifact.marker).await?;
        if actual.as_deref() == Some(expected.as_slice()) {
            Ok(())
        } else {
            Err(AppError::conflict("The transfer staging marker is missing or its owner changed"))
        }
    }

    async fn read_staging_marker(&self, marker: &FileEndpoint) -> AppResult<Option<Vec<u8>>> {
        match (self, marker) {
            (Self::Local, FileEndpoint::Local { path }) => {
                let file = match fs::File::open(path).await {
                    Ok(file) => file,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(error) => return Err(map_io_error(error)),
                };
                let mut bytes = Vec::new();
                file.take(STAGING_MARKER_MAX_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(map_io_error)?;
                if bytes.len() as u64 > STAGING_MARKER_MAX_BYTES {
                    return Err(AppError::conflict("The transfer staging marker size is invalid"));
                }
                Ok(Some(bytes))
            }
            (
                Self::Remote {
                    host_id, session, ..
                },
                FileEndpoint::Remote {
                    host_id: marker_host,
                    path,
                },
            ) if host_id == marker_host => read_remote_staging_marker(session, path).await,
            _ => Err(AppError::unsupported("The staging marker does not match the access channel endpoint")),
        }
    }

    pub(super) async fn cleanup_owned_artifact(&self, artifact: &StagingArtifact) -> AppResult<()> {
        let expected = artifact.marker_bytes()?;
        let actual_marker = self.read_staging_marker(&artifact.marker).await?;
        let stage_metadata = self.metadata(&artifact.endpoint).await?;
        let Some(actual_marker) = actual_marker else {
            return if stage_metadata.is_none() {
                Ok(())
            } else {
                Err(AppError::conflict("The staging object has no owner marker; deleting was refused"))
            };
        };
        if actual_marker != expected {
            return Err(AppError::conflict("The staging owner marker was replaced; deleting was refused"));
        }
        if artifact.disposition == StagingDisposition::Committed {
            if stage_metadata.is_some() {
                return Err(AppError::conflict("A new object appeared at the committed staging path; cleanup was refused"));
            }
        } else if let Some(metadata) = stage_metadata {
            if !artifact.stage_owned {
                return Err(AppError::conflict(
                    "The staging object creation is not confirmed; the marker was kept so that no foreign object is cleaned",
                ));
            }
            let expected_kind = match artifact.kind {
                StagingKind::File => FileEntryKind::File,
                StagingKind::Tree => FileEntryKind::Directory,
            };
            if metadata.kind != expected_kind {
                return Err(AppError::conflict("The staging object type changed; deleting was refused"));
            }
            match artifact.kind {
                StagingKind::File => self.remove_staging_file(&artifact.endpoint).await?,
                StagingKind::Tree => self.remove_staging_tree(&artifact.endpoint).await?,
            }
        }
        self.remove_staging_file(&artifact.marker).await?;
        if self.metadata(&artifact.endpoint).await?.is_some()
            || self.metadata(&artifact.marker).await?.is_some()
        {
            return Err(AppError::conflict(
                "The original path still exists after the staging cleanup; the owner was kept for checking",
            ));
        }
        Ok(())
    }

    pub(super) async fn remove_staging_file(&self, endpoint: &FileEndpoint) -> AppResult<()> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => match fs::remove_file(path).await {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(map_io_error(error)),
            },
            (
                Self::Remote {
                    host_id, session, ..
                },
                FileEndpoint::Remote {
                    host_id: endpoint_host,
                    path,
                },
            ) if host_id == endpoint_host => match session.remove_file(path.as_str()).await {
                Ok(()) => Ok(()),
                Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                    Ok(())
                }
                Err(error) => Err(super::super::sftp::map_sftp_error(error)),
            },
            _ => Err(AppError::unsupported("The staging cleanup endpoint does not match the access channel")),
        }
    }

    async fn remove_staging_tree(&self, root: &FileEndpoint) -> AppResult<()> {
        let mut pending = vec![(root.clone(), false)];
        while let Some((current, visited)) = pending.pop() {
            let Some(metadata) = self.metadata(&current).await? else {
                continue;
            };
            if metadata.kind != FileEntryKind::Directory {
                self.remove_staging_file(&current).await?;
            } else if visited {
                match (self, &current) {
                    (Self::Local, FileEndpoint::Local { path }) => {
                        fs::remove_dir(path).await.map_err(map_io_error)?
                    }
                    (
                        Self::Remote {
                            host_id, session, ..
                        },
                        FileEndpoint::Remote {
                            host_id: endpoint_host,
                            path,
                        },
                    ) if host_id == endpoint_host => session
                        .remove_dir(path.as_str())
                        .await
                        .map_err(super::super::sftp::map_sftp_error)?,
                    _ => return Err(AppError::unsupported("The staging directory endpoint does not match the access channel")),
                }
            } else {
                pending.push((current.clone(), true));
                for child in self.list_children_for_cleanup(&current).await? {
                    pending.push((child.endpoint, false));
                }
            }
        }
        Ok(())
    }

    pub(super) fn owns(&self, endpoint: &FileEndpoint) -> bool {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { .. }) => true,
            (
                Self::Remote { host_id, .. },
                FileEndpoint::Remote {
                    host_id: endpoint_host,
                    ..
                },
            ) => host_id == endpoint_host,
            _ => false,
        }
    }

    pub(super) fn has_remote_resources(&self) -> bool {
        matches!(self, Self::Remote { .. })
    }

    pub(super) async fn metadata(
        &self,
        endpoint: &FileEndpoint,
    ) -> AppResult<Option<ObjectMetadata>> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => match fs::symlink_metadata(path).await {
                Ok(metadata) => Ok(Some(local_metadata(&metadata))),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(map_io_error(error)),
            },
            (Self::Remote { session, .. }, FileEndpoint::Remote { path, .. }) => match session
                .symlink_metadata(path.as_str())
                .await
            {
                Ok(metadata) => Ok(Some(remote_metadata(&metadata))),
                Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
                    Ok(None)
                }
                Err(error) => Err(super::super::sftp::map_sftp_error(error)),
            },
            _ => Err(AppError::unsupported("The file endpoint does not match the open access channel")),
        }
    }

    /// The metadata of a target. When it is a link, the place it leads to becomes the target, so
    /// the link itself stays. A link that leads nowhere is returned as it is.
    pub(super) async fn target_metadata(
        &self,
        target: FileEndpoint,
    ) -> AppResult<(FileEndpoint, Option<ObjectMetadata>)> {
        let metadata = self.metadata(&target).await?;
        if metadata
            .as_ref()
            .is_none_or(|metadata| metadata.kind != FileEntryKind::Symlink)
        {
            return Ok((target, metadata));
        }
        if let Ok(resolved) = self.canonicalize_source(&target).await
            && let Some(behind_link) = self.metadata(&resolved).await?
        {
            return Ok((resolved, Some(behind_link)));
        }
        Ok((target, metadata))
    }

    pub(super) async fn canonicalize_source(
        &self,
        endpoint: &FileEndpoint,
    ) -> AppResult<FileEndpoint> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => Ok(FileEndpoint::Local {
                path: fs::canonicalize(path).await.map_err(map_io_error)?,
            }),
            (
                Self::Remote {
                    host_id, session, ..
                },
                FileEndpoint::Remote {
                    host_id: endpoint_host,
                    path,
                },
            ) if host_id == endpoint_host => {
                let canonical = session
                    .canonicalize(path.as_str())
                    .await
                    .map_err(super::super::sftp::map_sftp_error)?;
                let canonical = RemotePath::parse(&canonical)
                    .map_err(|_| AppError::invalid("The canonical SFTP source path is invalid"))?;
                Ok(FileEndpoint::Remote {
                    host_id: host_id.clone(),
                    path: canonical,
                })
            }
            _ => Err(AppError::unsupported("The source path does not match the open access channel")),
        }
    }

    pub(super) async fn list_children(
        &self,
        endpoint: &FileEndpoint,
    ) -> AppResult<Vec<ListedChild>> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => {
                let mut reader = fs::read_dir(path).await.map_err(map_io_error)?;
                let mut output = Vec::new();
                while let Some(entry) = reader.next_entry().await.map_err(map_io_error)? {
                    let child_path = entry.path();
                    let metadata = fs::symlink_metadata(&child_path)
                        .await
                        .map_err(map_io_error)?;
                    let name = entry
                        .file_name()
                        .into_string()
                        .map_err(|_| AppError::unsupported("The local directory contains a file name that cannot be represented"))?;
                    output.push(ListedChild {
                        endpoint: FileEndpoint::Local { path: child_path },
                        name,
                        metadata: local_metadata(&metadata),
                    });
                }
                Ok(output)
            }
            (Self::Remote { session, .. }, FileEndpoint::Remote { host_id, path }) => {
                read_remote_directory(session, host_id, path).await
            }
            _ => Err(AppError::unsupported("The file endpoint does not match the open access channel")),
        }
    }

    pub(super) async fn list_children_for_cleanup(
        &self,
        endpoint: &FileEndpoint,
    ) -> AppResult<Vec<ListedChild>> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { .. }) => self.list_children(endpoint).await,
            (
                Self::Remote { host_id, lease, .. },
                FileEndpoint::Remote {
                    host_id: endpoint_host,
                    path,
                },
            ) if host_id == endpoint_host => {
                let channel = lease
                    .open_sftp(
                        OpenSftpRequest {
                            lane: ChannelLane::Bulk,
                        },
                        CancellationToken::new(),
                    )
                    .await?;
                let session = SftpSession::new(channel)
                    .await
                    .map_err(super::super::sftp::map_sftp_error)?;
                read_remote_directory_for_cleanup(session, host_id, path).await
            }
            _ => Err(AppError::unsupported("The directory cleanup endpoint does not match the original access channel")),
        }
    }

    /// Reads `offset..end`, so a file that grows meanwhile keeps its size from the start.
    pub(super) async fn open_reader(
        &self,
        endpoint: &FileEndpoint,
        offset: u64,
        end: u64,
    ) -> AppResult<SourceReader> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => {
                let mut file = fs::File::open(path).await.map_err(map_io_error)?;
                if offset > 0 {
                    file.seek(io::SeekFrom::Start(offset))
                        .await
                        .map_err(map_io_error)?;
                }
                Ok(SourceReader::Local {
                    file,
                    left: end.saturating_sub(offset),
                })
            }
            (Self::Remote { bulk, .. }, FileEndpoint::Remote { path, .. }) => Ok(
                SourceReader::Remote(bulk.open_reader(path, offset, end).await?),
            ),
            _ => Err(AppError::unsupported("The file endpoint does not match the open read channel")),
        }
    }

    pub(super) async fn open_writer(
        &self,
        endpoint: &FileEndpoint,
        create_new: bool,
    ) -> AppResult<BoxWriter> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => {
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(create_new);
                #[cfg(unix)]
                if create_new {
                    options.mode(0o600);
                }
                Ok(Box::new(options.open(path).await.map_err(map_io_error)?))
            }
            (Self::Remote { session, .. }, FileEndpoint::Remote { path, .. }) => {
                let file = if create_new {
                    session
                        .open_with_flags_and_attributes(
                            path.as_str(),
                            OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
                            FileAttributes {
                                permissions: Some(0o600),
                                ..FileAttributes::empty()
                            },
                        )
                        .await
                } else {
                    session
                        .open_with_flags(path.as_str(), OpenFlags::WRITE)
                        .await
                }
                .map_err(super::super::sftp::map_sftp_error)?;
                Ok(Box::new(file))
            }
            _ => Err(AppError::unsupported("The file endpoint does not match the open write channel")),
        }
    }

    pub(super) async fn set_permissions(
        &self,
        endpoint: &FileEndpoint,
        mode: Option<u32>,
    ) -> AppResult<()> {
        let Some(mode) = mode else { return Ok(()) };
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(path, std::fs::Permissions::from_mode(mode & 0o7777))
                        .await
                        .map_err(map_io_error)
                }
                #[cfg(not(unix))]
                {
                    let mut permissions = fs::metadata(path)
                        .await
                        .map_err(map_io_error)?
                        .permissions();
                    permissions.set_readonly(mode & 0o222 == 0);
                    fs::set_permissions(path, permissions)
                        .await
                        .map_err(map_io_error)
                }
            }
            (Self::Remote { session, .. }, FileEndpoint::Remote { path, .. }) => session
                .set_metadata(
                    path.as_str(),
                    FileAttributes {
                        permissions: Some(mode & 0o7777),
                        ..FileAttributes::empty()
                    },
                )
                .await
                .or_else(accept_refused_attributes),
            _ => Err(AppError::unsupported("The permission endpoint does not match the access channel")),
        }
    }

    pub(super) async fn set_modified_time(
        &self,
        endpoint: &FileEndpoint,
        seconds: u64,
    ) -> AppResult<()> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => {
                let path = path.to_path_buf();
                tokio::task::spawn_blocking(move || Self::set_local_modified_time(&path, seconds))
                    .await
                    .map_err(|error| {
                        AppError::infrastructure_with_source("The task setting the local modification time failed", error)
                    })?
                    .map_err(map_io_error)
            }
            (Self::Remote { session, .. }, FileEndpoint::Remote { path, .. }) => {
                let mtime = u32::try_from(seconds)
                    .map_err(|_| AppError::invalid("The source file's modification time is outside the SFTP protocol range"))?;
                session
                    .set_metadata(
                        path.as_str(),
                        FileAttributes {
                            // The protocol sends both times together; without this one the file
                            // would count as last read in 1970.
                            atime: Some(seconds_now()),
                            mtime: Some(mtime),
                            ..FileAttributes::empty()
                        },
                    )
                    .await
                    .or_else(accept_refused_attributes)
            }
            _ => Err(AppError::unsupported("The modification time endpoint does not match the access channel")),
        }
    }

    /// Waits until everything written so far is stored. Flushing a remote file also syncs it when
    /// the server can do that.
    pub(super) async fn sync_writer(
        &self,
        writer: &mut BoxWriter,
        endpoint: &FileEndpoint,
    ) -> AppResult<()> {
        writer
            .flush()
            .await
            .map_err(|error| map_endpoint_io_error(endpoint, error))?;
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => fs::OpenOptions::new()
                .write(true)
                .open(path)
                .await
                .map_err(map_io_error)?
                .sync_all()
                .await
                .map_err(map_io_error),
            (Self::Remote { .. }, FileEndpoint::Remote { .. }) => Ok(()),
            _ => Err(AppError::unsupported("The file endpoint does not match the sync channel")),
        }
    }

    fn set_local_modified_time(path: &std::path::Path, seconds: u64) -> io::Result<()> {
        #[cfg(windows)]
        {
            use std::ptr::null;
            use windows_sys::Win32::{
                Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE},
                Storage::FileSystem::{
                    CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
                    FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, OPEN_EXISTING, SetFileTime,
                },
            };

            const WINDOWS_EPOCH_OFFSET_100NS: u64 = 116_444_736_000_000_000;
            const TICKS_PER_SECOND: u64 = 10_000_000;
            let ticks = seconds
                .checked_mul(TICKS_PER_SECOND)
                .and_then(|value| value.checked_add(WINDOWS_EPOCH_OFFSET_100NS))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "The modification time is out of range"))?;
            let timestamp = FILETIME {
                dwLowDateTime: ticks as u32,
                dwHighDateTime: (ticks >> 32) as u32,
            };
            let path_wide = crate::storage::windows_api_path(path)?;
            // SAFETY: the path ends with zero and lives longer than the call; the other pointers may be null.
            let handle = unsafe {
                CreateFileW(
                    path_wide.as_ptr(),
                    FILE_WRITE_ATTRIBUTES,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    null(),
                    OPEN_EXISTING,
                    FILE_FLAG_BACKUP_SEMANTICS,
                    std::ptr::null_mut(),
                )
            };
            if handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: the handle was opened above, and `timestamp` lives longer than the call.
            let updated = unsafe { SetFileTime(handle, null(), null(), &timestamp) } != 0;
            let update_error = (!updated).then(io::Error::last_os_error);
            // SAFETY: the handle was opened above and is not used after this.
            let closed = unsafe { CloseHandle(handle) } != 0;
            match (update_error, closed) {
                (Some(error), _) => Err(error),
                (None, false) => Err(io::Error::last_os_error()),
                (None, true) => Ok(()),
            }
        }
        #[cfg(not(windows))]
        {
            let modified = UNIX_EPOCH
                .checked_add(Duration::from_secs(seconds))
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "The modification time is out of range"))?;
            std::fs::File::open(path)?.set_modified(modified)
        }
    }

    pub(super) async fn truncate_file(&self, endpoint: &FileEndpoint, size: u64) -> AppResult<()> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => {
                let file = fs::OpenOptions::new()
                    .write(true)
                    .open(path)
                    .await
                    .map_err(map_io_error)?;
                file.set_len(size).await.map_err(map_io_error)
            }
            (Self::Remote { session, .. }, FileEndpoint::Remote { path, .. }) => session
                .set_metadata(
                    path.as_str(),
                    FileAttributes {
                        size: Some(size),
                        ..FileAttributes::empty()
                    },
                )
                .await
                .map_err(super::super::sftp::map_sftp_error),
            _ => Err(AppError::unsupported("The file endpoint does not match the truncate channel")),
        }
    }

    pub(super) async fn create_directory(&self, endpoint: &FileEndpoint) -> AppResult<()> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => {
                fs::create_dir(path).await.map_err(map_io_error)
            }
            (Self::Remote { session, .. }, FileEndpoint::Remote { path, .. }) => session
                .create_dir(path.as_str())
                .await
                .map_err(super::super::sftp::map_sftp_error),
            _ => Err(AppError::unsupported("The file endpoint does not match the open write channel")),
        }
    }

    pub(super) async fn create_directory_for_commit(
        &self,
        endpoint: &FileEndpoint,
    ) -> Result<(), CommitFailure> {
        match (self, endpoint) {
            (Self::Local, FileEndpoint::Local { path }) => fs::create_dir(path)
                .await
                .map_err(|error| CommitFailure::Known(map_io_error(error))),
            (Self::Remote { session, .. }, FileEndpoint::Remote { path, .. }) => {
                match session.create_dir(path.as_str()).await {
                    Ok(()) => Ok(()),
                    Err(SftpError::Status(status)) => Err(CommitFailure::Known(
                        super::super::sftp::map_sftp_error(SftpError::Status(status)),
                    )),
                    Err(error) => Err(CommitFailure::Unknown(
                        AppError::outcome_unknown_with_source("The result of creating the SFTP directory is unknown", error),
                    )),
                }
            }
            _ => Err(CommitFailure::Known(AppError::unsupported(
                "The directory creation endpoint does not match the file transfer channel",
            ))),
        }
    }

    pub(super) async fn commit_file(
        &self,
        staging: &FileEndpoint,
        destination: &FileEndpoint,
        mode: FileCommitMode,
    ) -> Result<(), CommitFailure> {
        match (self, staging, destination) {
            (
                Self::Local,
                FileEndpoint::Local { path: source },
                FileEndpoint::Local { path: target },
            ) => {
                let source = absolute_path(source).map_err(CommitFailure::Known)?;
                let target = absolute_path(target).map_err(CommitFailure::Known)?;
                let commit_mode = match mode {
                    FileCommitMode::CreateNew => CommitMode::CreateNew,
                    FileCommitMode::ReplaceExisting => CommitMode::ReplaceExisting,
                };
                tokio::task::spawn_blocking(move || {
                    commit_staged_file(&source, &target, commit_mode)
                })
                .await
                .map_err(|error| {
                    CommitFailure::Unknown(AppError::outcome_unknown_with_source(
                        "The result of the local file commit task is unknown",
                        error,
                    ))
                })?
                .map_err(map_atomic_commit)
            }
            (
                Self::Remote { bulk, .. },
                FileEndpoint::Remote {
                    host_id,
                    path: source,
                },
                FileEndpoint::Remote {
                    host_id: target_host,
                    path: target,
                },
            ) if host_id == target_host => {
                let mode = match mode {
                    FileCommitMode::CreateNew => RemoteCommitMode::CreateNew,
                    FileCommitMode::ReplaceExisting => RemoteCommitMode::ReplaceExisting,
                };
                bulk.commit(source, target, mode)
                    .await
                    .map_err(|error| match error {
                        RemoteCommitError::CommitUnknown(error) => CommitFailure::Unknown(
                            AppError::outcome_unknown_with_source("The result of the SFTP commit is unknown", error),
                        ),
                        RemoteCommitError::NotCommitted(error) => {
                            CommitFailure::Known(super::super::sftp::map_sftp_error(error))
                        }
                        RemoteCommitError::Application(error) => CommitFailure::Known(error),
                    })
            }
            _ => Err(CommitFailure::Known(AppError::unsupported(
                "An atomic file commit must stay on the same file system",
            ))),
        }
    }

    pub(super) async fn commit_directory(
        &self,
        staging: &FileEndpoint,
        destination: &FileEndpoint,
    ) -> Result<(), CommitFailure> {
        match (self, staging, destination) {
            (
                Self::Local,
                FileEndpoint::Local { path: source },
                FileEndpoint::Local { path: target },
            ) => {
                let source = absolute_path(source).map_err(CommitFailure::Known)?;
                let target = absolute_path(target).map_err(CommitFailure::Known)?;
                tokio::task::spawn_blocking(move || {
                    commit_staged_file(&source, &target, CommitMode::MoveNoReplace)
                })
                .await
                .map_err(|error| {
                    CommitFailure::Unknown(AppError::outcome_unknown_with_source(
                        "The result of the local directory commit task is unknown",
                        error,
                    ))
                })?
                .map_err(map_atomic_commit)
            }
            (
                Self::Remote { session, .. },
                FileEndpoint::Remote { path: source, .. },
                FileEndpoint::Remote { path: target, .. },
            ) => session
                .rename(source.as_str(), target.as_str())
                .await
                .map_err(map_directory_rename_error),
            _ => Err(CommitFailure::Known(AppError::unsupported(
                "A directory commit must stay on the same file system",
            ))),
        }
    }
}

fn seconds_now() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as u32)
}

/// FAT disks and some servers have no permissions or times to change; the content still counts.
fn accept_refused_attributes(error: SftpError) -> AppResult<()> {
    match error {
        SftpError::Status(status)
            if matches!(
                status.status_code,
                StatusCode::PermissionDenied | StatusCode::OpUnsupported
            ) =>
        {
            tracing::warn!("The server refused to change the permissions or the time of a file");
            Ok(())
        }
        error => Err(super::super::sftp::map_sftp_error(error)),
    }
}

async fn read_remote_directory(
    session: &SftpSession,
    host_id: &HostId,
    path: &RemotePath,
) -> AppResult<Vec<ListedChild>> {
    let entries = session
        .read_dir(path.as_str())
        .await
        .map_err(super::super::sftp::map_sftp_error)?;
    let mut output = Vec::new();
    for entry in entries {
        let name = entry.file_name();
        let child_path = super::super::sftp::directory_child_path(path, &name)?;
        let metadata = entry.metadata();
        output.push(ListedChild {
            endpoint: FileEndpoint::Remote {
                host_id: host_id.clone(),
                path: child_path,
            },
            name,
            metadata: remote_metadata(&metadata),
        });
    }
    Ok(output)
}

async fn read_remote_directory_for_cleanup(
    session: SftpSession,
    host_id: &HostId,
    path: &RemotePath,
) -> AppResult<Vec<ListedChild>> {
    let result = read_remote_directory(&session, host_id, path).await;
    if let Err(error) = session.close().await {
        let close_error = AppError::infrastructure_with_source("Closing the SFTP channel of the directory cleanup failed", error);
        if result.is_ok() {
            return Err(close_error);
        }
        tracing::warn!(
            error_code = close_error.public_code().as_str(),
            "Reading the directory to clean failed and closing its subchannel also failed"
        );
    }
    result
}

async fn read_remote_staging_marker(
    session: &SftpSession,
    path: &RemotePath,
) -> AppResult<Option<Vec<u8>>> {
    let mut file = match session.open(path.as_str()).await {
        Ok(file) => file,
        Err(SftpError::Status(status)) if status.status_code == StatusCode::NoSuchFile => {
            return Ok(None);
        }
        Err(error) => return Err(super::super::sftp::map_sftp_error(error)),
    };
    let mut bytes = Vec::new();
    let read_result = async {
        (&mut file)
            .take(STAGING_MARKER_MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .map_err(map_remote_stream_error)?;
        if bytes.len() as u64 > STAGING_MARKER_MAX_BYTES {
            return Err(AppError::conflict("The transfer staging marker size is invalid"));
        }
        Ok(Some(bytes))
    }
    .await;
    let close_result = file.shutdown().await.map_err(map_remote_stream_error);
    match (read_result, close_result) {
        (Err(error), Err(close_error)) => {
            tracing::warn!(
                error_code = close_error.public_code().as_str(),
                "Reading the staging marker failed and closing its handle also failed; the endpoint owner cleans it up"
            );
            Err(error)
        }
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
        (Ok(bytes), Ok(())) => Ok(bytes),
    }
}

async fn write_remote_staging_marker(
    session: &SftpSession,
    path: &RemotePath,
    bytes: &[u8],
    cancellation: &CancellationToken,
) -> AppResult<()> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(AppError::cancelled("Preparing the transfer staging was cancelled")),
        result = async {
            let mut file = session
                .open_with_flags(
                    path.as_str(),
                    OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
                )
                .await
                .map_err(super::super::sftp::map_sftp_error)?;
            file.write_all(bytes).await.map_err(map_remote_stream_error)?;
            file.flush().await.map_err(map_remote_stream_error)?;
            file.shutdown().await.map_err(map_remote_stream_error)
        } => result,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/sftp_staging_marker.rs"]
mod marker_tests;

pub(super) struct ListedChild {
    pub(super) endpoint: FileEndpoint,
    pub(super) name: String,
    pub(super) metadata: ObjectMetadata,
}

#[derive(Clone)]
pub(super) struct ObjectMetadata {
    pub(super) kind: FileEntryKind,
    pub(super) size: u64,
    pub(super) modified: Option<String>,
    pub(super) modified_seconds: Option<u64>,
    pub(super) permissions: Option<u32>,
}

impl ObjectMetadata {
    pub(super) fn revision(&self) -> FileRevision {
        FileRevision {
            size: self.size,
            modified: self.modified.clone(),
            permissions: self.permissions,
            content_digest: None,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum FileCommitMode {
    CreateNew,
    ReplaceExisting,
}

pub(super) enum CommitFailure {
    Known(AppError),
    Unknown(AppError),
}

fn local_metadata(metadata: &std::fs::Metadata) -> ObjectMetadata {
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok());
    ObjectMetadata {
        kind: local_kind(metadata),
        size: metadata.len(),
        modified: modified.map(|duration| duration.as_nanos().to_string()),
        modified_seconds: modified.map(|duration| duration.as_secs()),
        permissions: local_permissions(metadata),
    }
}

fn remote_metadata(metadata: &FileAttributes) -> ObjectMetadata {
    ObjectMetadata {
        kind: remote_kind(metadata.file_type()),
        size: metadata.size.unwrap_or_default(),
        modified: metadata
            .mtime
            .map(|seconds| (u64::from(seconds) * 1_000_000_000).to_string()),
        modified_seconds: metadata.mtime.map(u64::from),
        permissions: metadata.permissions.map(|mode| mode & 0o7777),
    }
}
