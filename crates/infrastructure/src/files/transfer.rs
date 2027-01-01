//! Transfers between this computer and SFTP; the application layer owns the queue.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    connections::{RemoteConnectionService, management::HostSftpOptions},
    transfers::{
        SftpTransferPolicySnapshot, TransferBackend, TransferCheckpoint, TransferCleanupState,
        TransferExecutionContext, TransferExecutionError, TransferExecutionFailure,
        TransferExecutionResult, TransferPhase, TransferProgressReporter, TransferProgressUpdate,
        TransferRecoveryInspection, TransferRecoveryRecord, TransferResourceCleanup,
        TransferStagingOwnership,
    },
};
use dustterm_domain::{
    files::{
        ConflictPolicy, FileEndpoint, FileEntryKind, FileRevision, TransferFailureKind,
        TransferKind, TransferRequest, TransferSkipReason,
    },
    identity::TransferId,
};
use futures_util::{StreamExt, TryStreamExt, stream};
use russh_sftp::{
    client::{Config as SftpClientConfig, error::Error as SftpError},
    protocol::FileType,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncSeek, AsyncSeekExt, AsyncWrite, AsyncWriteExt, SeekFrom},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    OLD_TEMPORARY_PREFIX, TEMPORARY_PREFIX, sftp::SftpFileProvider, strip_temporary_prefix,
};
use crate::storage::AtomicCommitError;

mod endpoint_session;
mod resume_hash;
use self::endpoint_session::{CommitFailure, EndpointSession, FileCommitMode, ListedChild, ObjectMetadata};
use self::resume_hash::ResumeHashCache;

/// The largest write that OpenSSH accepts, so one part goes out as one request.
const COPY_BUFFER_BYTES: usize = 255 * 1024;
const CHECKPOINT_INTERVAL_BYTES: u64 = 4 * 1024 * 1024;
/// A checkpoint waits for all sent data, so a fast transfer makes them less often.
const CHECKPOINT_INTERVAL: Duration = Duration::from_secs(1);
/// Small files of a folder go side by side; each alone would wait for several round trips.
const TREE_FILES_AT_ONCE: usize = 8;
const STAGING_MARKER_MAX_BYTES: u64 = 1024;
const STAGING_MARKER_SCHEMA_VERSION: u8 = 2;
const MAX_SOURCE_DIRECTORY_DEPTH: usize = 128;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct EffectiveSftpOptions {
    preserve_mtime: bool,
    follow_source_symlinks: bool,
}

fn effective_sftp_options(
    source: &FileEndpoint,
    destination: &FileEndpoint,
    source_sftp: Option<&HostSftpOptions>,
    destination_sftp: Option<&HostSftpOptions>,
) -> EffectiveSftpOptions {
    let follow_options = match (source, destination) {
        (FileEndpoint::Local { .. }, FileEndpoint::Remote { .. }) => destination_sftp,
        (FileEndpoint::Remote { .. }, FileEndpoint::Local { .. })
        | (FileEndpoint::Remote { .. }, FileEndpoint::Remote { .. }) => source_sftp,
        _ => None,
    };
    let mtime_options = match destination {
        FileEndpoint::Remote { .. } => destination_sftp,
        FileEndpoint::Local { .. } => source_sftp,
        FileEndpoint::Container { .. } => None,
    };
    EffectiveSftpOptions {
        preserve_mtime: mtime_options.is_none_or(|options| options.preserve_mtime),
        follow_source_symlinks: follow_options
            .is_some_and(|options| options.follow_source_symlinks),
    }
}

fn sftp_client_config(
    policy: SftpTransferPolicySnapshot,
    request_idle_timeout_seconds: Option<u16>,
) -> SftpClientConfig {
    SftpClientConfig {
        max_packet_len: policy.packet_bytes(),
        max_concurrent_writes: policy.pipeline_depth(),
        request_timeout_secs: request_idle_timeout_seconds
            .map(u64::from)
            .unwrap_or_else(|| policy.idle_timeout().as_secs()),
    }
}

trait AsyncWriteSeek: AsyncWrite + AsyncSeek + Send + Unpin {}
impl<T> AsyncWriteSeek for T where T: AsyncWrite + AsyncSeek + Send + Unpin {}

type BoxWriter = Box<dyn AsyncWriteSeek>;

type CompactTransferResult<T> = Result<T, Box<TransferExecutionError>>;

struct StreamTransferPlan<'a> {
    context: &'a TransferExecutionContext,
    source_session: &'a EndpointSession,
    destination_session: &'a EndpointSession,
    source: &'a FileEndpoint,
    checkpoint_source: Option<&'a FileEndpoint>,
    destination_stage: &'a FileEndpoint,
    staging_token: String,
    staging_tracker: &'a StagingCleanupTracker,
    public_destination: &'a FileEndpoint,
    recovery_destination: Option<&'a FileEndpoint>,
    offset: u64,
    hasher: Sha256,
    base_confirmed: u64,
    source_revision: Option<&'a FileRevision>,
    source_size: u64,
    resume_existing: bool,
    report_progress: bool,
    allow_checkpoint: bool,
}

/// One file for the staging folder of a folder transfer.
struct TreeFile {
    /// From the transferred folder.
    relative: String,
    source: FileEndpoint,
    metadata: ObjectMetadata,
    staging: FileEndpoint,
}

struct CopyTreeFilesPlan<'a> {
    context: &'a TransferExecutionContext,
    source_session: &'a EndpointSession,
    destination_session: &'a EndpointSession,
    public_destination: &'a FileEndpoint,
    total_bytes: &'a AtomicU64,
    preserve_mtime: bool,
}

struct MergeStagedDirectoryPlan<'a> {
    context: &'a TransferExecutionContext,
    destination_session: &'a EndpointSession,
    staging: &'a FileEndpoint,
    destination: &'a FileEndpoint,
    total_bytes: u64,
    staging_tracker: &'a StagingCleanupTracker,
    source_directory_modes: &'a HashMap<FileEndpoint, Option<u32>>,
    source_directory_mtimes: &'a HashMap<FileEndpoint, Option<u64>>,
    preserve_mtime: bool,
}

#[derive(Clone)]
pub struct SftpTransferBackend {
    files: SftpFileProvider,
    resume_hashes: Arc<ResumeHashCache>,
}

struct SftpTransferCleanup {
    sessions: Vec<EndpointSession>,
    staging: StagingCleanupTracker,
}

#[async_trait::async_trait]
impl TransferResourceCleanup for SftpTransferCleanup {
    async fn cleanup_until(&self, deadline: Instant) -> AppResult<()> {
        let mut first_error = self
            .staging
            .cleanup_until(&self.sessions, deadline)
            .await
            .err();
        let retained_sessions = self.staging.pending_session_indices(&self.sessions);
        for (index, session) in self.sessions.iter().enumerate() {
            if retained_sessions.contains(&index) {
                continue;
            }
            if let Err(error) = session.close_until(deadline).await {
                if first_error.is_none() {
                    first_error = Some(error);
                } else {
                    tracing::warn!(
                        error_code = error.public_code().as_str(),
                        "Closing another separate SFTP endpoint session still waits for a retry"
                    );
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

#[derive(Clone)]
struct StagingCleanupTracker {
    entries: Arc<Mutex<Vec<StagingArtifact>>>,
}

impl Default for StagingCleanupTracker {
    fn default() -> Self {
        Self {
            entries: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StagingDisposition {
    Remove,
    Preserve,
    Committed,
}

#[derive(Clone, Copy)]
enum StagingKind {
    File,
    Tree,
}

#[derive(Clone)]
struct StagingArtifact {
    owner: TransferId,
    token: String,
    endpoint: FileEndpoint,
    marker: FileEndpoint,
    kind: StagingKind,
    stage_owned: bool,
    disposition: StagingDisposition,
    recovery_ownership: Option<TransferStagingOwnership>,
}

struct DirectoryMergeFrame {
    source: FileEndpoint,
    destination: FileEndpoint,
    created_permissions: Option<u32>,
    created_modified_seconds: Option<u64>,
    postorder: bool,
}

#[derive(Serialize)]
struct StagingMarker<'a> {
    schema_version: u8,
    owner: &'a str,
    token: &'a str,
    endpoint_sha256: String,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum StagingEndpoint<'a> {
    Local { path: Vec<u8> },
    Remote { host_id: &'a str, path: &'a str },
}

impl StagingArtifact {
    fn new(
        endpoint: FileEndpoint,
        owner: TransferId,
        token: String,
        kind: StagingKind,
    ) -> AppResult<Self> {
        if !valid_staging_token(&token) {
            return Err(AppError::invalid("The staging token format is invalid"));
        }
        let marker = staging_marker_sibling(&endpoint, &token)?;
        Ok(Self {
            owner,
            token,
            endpoint,
            marker,
            kind,
            stage_owned: false,
            disposition: StagingDisposition::Remove,
            recovery_ownership: None,
        })
    }

    async fn register_recovery(
        &mut self,
        context: &TransferExecutionContext,
        actual_destination: &FileEndpoint,
    ) -> AppResult<()> {
        let ownership = self.recovery_record(actual_destination);
        context.progress.register_staging(ownership.clone()).await?;
        self.recovery_ownership = Some(ownership);
        Ok(())
    }

    fn recovery_record(&self, actual_destination: &FileEndpoint) -> TransferStagingOwnership {
        TransferStagingOwnership {
            staging_destination: self.endpoint.clone(),
            actual_destination: actual_destination.clone(),
            staging_owner: self.owner.clone(),
            staging_token: self.token.clone(),
        }
    }

    fn marker_bytes(&self) -> AppResult<Vec<u8>> {
        let endpoint = marker_endpoint(&self.endpoint)?;
        let endpoint_bytes = serde_json::to_vec(&endpoint).map_err(|error| {
            AppError::infrastructure_with_source("Calculating the staging endpoint digest failed", error)
        })?;
        serde_json::to_vec(&StagingMarker {
            schema_version: STAGING_MARKER_SCHEMA_VERSION,
            owner: self.owner.as_str(),
            token: &self.token,
            endpoint_sha256: sha256_hex(&endpoint_bytes),
        })
        .map_err(|error| AppError::infrastructure_with_source("Serializing the staging marker failed", error))
    }
}

fn marker_endpoint(endpoint: &FileEndpoint) -> AppResult<StagingEndpoint<'_>> {
    match endpoint {
        FileEndpoint::Local { path } => Ok(StagingEndpoint::Local {
            path: local_path_identity(path),
        }),
        FileEndpoint::Remote { host_id, path } => Ok(StagingEndpoint::Remote {
            host_id: host_id.as_str(),
            path: path.as_str(),
        }),
        FileEndpoint::Container { .. } => Err(AppError::unsupported("The SFTP marker does not accept container endpoints")),
    }
}

fn local_path_identity(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect()
    }
    #[cfg(not(any(unix, windows)))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

impl StagingCleanupTracker {
    fn recovery_ownerships(&self) -> Vec<TransferStagingOwnership> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter_map(|artifact| artifact.recovery_ownership.clone())
            .collect()
    }

    async fn release_cleaned_recovery_ownerships(
        &self,
        progress: &TransferProgressReporter,
        ownerships: &[TransferStagingOwnership],
        deadline: Instant,
    ) {
        for ownership in ownerships {
            if self.contains(&ownership.staging_destination) {
                continue;
            }
            let result =
                tokio::time::timeout_at(deadline, progress.release_staging(ownership.clone()))
                    .await;
            if !matches!(result, Ok(Ok(()))) {
                tracing::warn!("The release receipt of the cleaned staging is not confirmed; the recovery facts were kept for checking");
            }
        }
    }

    fn register(&self, artifact: StagingArtifact) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(artifact);
    }

    fn contains(&self, endpoint: &FileEndpoint) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|artifact| artifact.endpoint == *endpoint)
    }

    fn is_marker_endpoint(&self, endpoint: &FileEndpoint) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|artifact| artifact.marker == *endpoint)
    }

    fn mark_committed(&self, endpoint: &FileEndpoint) {
        if let Some(artifact) = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter_mut()
            .find(|artifact| artifact.endpoint == *endpoint)
        {
            artifact.disposition = StagingDisposition::Committed;
        }
    }

    async fn retire_committed_file_marker(
        &self,
        session: &EndpointSession,
        endpoint: &FileEndpoint,
        cancellation: &CancellationToken,
    ) -> AppResult<()> {
        let artifact = {
            let entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries
                .iter()
                .find(|artifact| {
                    artifact.endpoint == *endpoint
                        && matches!(artifact.kind, StagingKind::File)
                        && artifact.stage_owned
                        && artifact.disposition == StagingDisposition::Committed
                })
                .cloned()
                .ok_or_else(|| AppError::conflict("The merged file staging is not confirmed as committed"))
        }?;
        await_unless_cancelled(cancellation, session.cleanup_owned_artifact(&artifact))
            .await
            .ok_or_else(|| AppError::cancelled("Cleaning up the merged file staging was cancelled"))??;
        self.remove_entry(&artifact.marker);
        Ok(())
    }

    async fn retire_committed_file_markers_before_tree_publish(
        &self,
        session: &EndpointSession,
        tree_root: &FileEndpoint,
        cancellation: &CancellationToken,
    ) -> AppResult<()> {
        let (root_artifact, children) = {
            let entries = self
                .entries
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let root_artifact = entries
                .iter()
                .find(|artifact| {
                    matches!(artifact.kind, StagingKind::Tree) && artifact.endpoint == *tree_root
                })
                .cloned()
                .ok_or_else(|| AppError::conflict("The directory publish has no root staging owner"))?;
            if !root_artifact.stage_owned || root_artifact.disposition != StagingDisposition::Remove
            {
                return Err(AppError::conflict("The staging ownership of the directory root is not confirmed yet"));
            }

            let mut children = Vec::new();
            for artifact in entries.iter().filter(|artifact| {
                artifact.owner == root_artifact.owner && matches!(artifact.kind, StagingKind::File)
            }) {
                if !artifact.marker.same_filesystem(tree_root)
                    || !is_same_or_descendant(tree_root, &artifact.marker)
                {
                    return Err(AppError::conflict(
                        "The owner of a directory file does not belong to the staging tree to publish",
                    ));
                }
                if artifact.disposition != StagingDisposition::Committed || !artifact.stage_owned {
                    return Err(AppError::conflict(
                        "The directory staging contains file staging that is not confirmed as committed",
                    ));
                }
                children.push(artifact.clone());
            }
            (root_artifact, children)
        };

        await_unless_cancelled(cancellation, session.verify_staging_marker(&root_artifact))
            .await
            .ok_or_else(|| AppError::cancelled("Cleaning up the directory staging was cancelled"))??;
        let Some(root_metadata) = await_unless_cancelled(cancellation, session.metadata(tree_root))
            .await
            .ok_or_else(|| AppError::cancelled("Cleaning up the directory staging was cancelled"))??
        else {
            return Err(AppError::conflict("The directory staging disappeared before publishing"));
        };
        if root_metadata.kind != FileEntryKind::Directory {
            return Err(AppError::conflict("The directory staging changed its type before publishing"));
        }

        for artifact in children {
            await_unless_cancelled(cancellation, session.cleanup_owned_artifact(&artifact))
                .await
                .ok_or_else(|| AppError::cancelled("Cleaning up the directory staging was cancelled"))??;
            self.remove_entry(&artifact.marker);
        }
        Ok(())
    }

    fn mark_stage_created(&self, endpoint: &FileEndpoint) {
        if let Some(artifact) = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter_mut()
            .find(|artifact| artifact.endpoint == *endpoint)
        {
            artifact.stage_owned = true;
        }
    }

    fn preserve_checkpoint(&self, checkpoint: &TransferCheckpoint) {
        if let Some(artifact) = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter_mut()
            .find(|artifact| artifact.endpoint == checkpoint.staging_destination)
        {
            artifact.disposition = StagingDisposition::Preserve;
        }
    }

    fn preserve_all(&self) {
        for artifact in self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter_mut()
        {
            if artifact.disposition != StagingDisposition::Committed {
                artifact.disposition = StagingDisposition::Preserve;
            }
        }
    }

    async fn cleanup_until(
        &self,
        sessions: &[EndpointSession],
        deadline: Instant,
    ) -> AppResult<()> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut first_error = None;

        for artifact in entries.iter().filter(|artifact| {
            matches!(artifact.kind, StagingKind::Tree)
                && artifact.stage_owned
                && artifact.disposition == StagingDisposition::Remove
        }) {
            let result = match sessions
                .iter()
                .find(|session| session.owns(&artifact.endpoint))
            {
                Some(session) => tokio::time::timeout_at(
                    deadline,
                    make_owned_staging_tree_writable(session, artifact),
                )
                .await
                .map_err(|_| AppError::timeout("Restoring the transfer staging permissions exceeded the shutdown deadline"))
                .and_then(|result| result),
                None => Err(AppError::infrastructure("Restoring the directory staging permissions has no matching endpoint resource")),
            };
            if let Err(error) = result {
                if first_error.is_none() {
                    first_error = Some(error);
                } else {
                    tracing::warn!(
                        error_code = error.public_code().as_str(),
                        "Restoring the permissions of another staging directory still waits for a retry"
                    );
                }
            }
        }

        for artifact in entries.into_iter().rev() {
            if artifact.disposition == StagingDisposition::Preserve {
                continue;
            }
            let result = match sessions
                .iter()
                .find(|session| session.owns(&artifact.endpoint))
            {
                Some(session) => {
                    tokio::time::timeout_at(deadline, session.cleanup_owned_artifact(&artifact))
                        .await
                        .map_err(|_| AppError::timeout("Cleaning up the transfer staging exceeded the shutdown deadline"))
                        .and_then(|result| result)
                }
                None => Err(AppError::infrastructure("The staging cleanup has no matching endpoint resource")),
            };
            match result {
                Ok(()) => self.remove_entry(&artifact.marker),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    } else {
                        tracing::warn!(
                            error_code = error.public_code().as_str(),
                            "Cleaning up another separate staging object still waits for a retry"
                        );
                    }
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn pending_session_indices(&self, sessions: &[EndpointSession]) -> Vec<usize> {
        let entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut indices = Vec::new();
        for artifact in entries
            .iter()
            .filter(|artifact| artifact.disposition != StagingDisposition::Preserve)
        {
            if let Some(index) = sessions
                .iter()
                .position(|session| session.owns(&artifact.endpoint))
                && !indices.contains(&index)
            {
                indices.push(index);
            }
        }
        indices
    }

    fn remove_entry(&self, marker: &FileEndpoint) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|artifact| artifact.marker != *marker);
    }
}

async fn make_owned_staging_tree_writable(
    session: &EndpointSession,
    artifact: &StagingArtifact,
) -> AppResult<()> {
    session.verify_staging_marker(artifact).await?;
    let Some(root_metadata) = session.metadata(&artifact.endpoint).await? else {
        return Ok(());
    };
    if root_metadata.kind != FileEntryKind::Directory {
        return Err(AppError::conflict("The directory staging object changed its type; restoring permissions was refused"));
    }

    let mut pending = vec![artifact.endpoint.clone()];
    while let Some(directory) = pending.pop() {
        let Some(metadata) = session.metadata(&directory).await? else {
            continue;
        };
        if metadata.kind != FileEntryKind::Directory {
            continue;
        }
        session.set_permissions(&directory, Some(0o700)).await?;
        for child in session.list_children_for_cleanup(&directory).await? {
            if child.metadata.kind == FileEntryKind::Directory {
                pending.push(child.endpoint);
            }
        }
    }
    Ok(())
}

impl SftpTransferBackend {
    pub fn new(connections: Arc<dyn RemoteConnectionService>) -> Self {
        Self {
            files: SftpFileProvider::new(connections),
            resume_hashes: Arc::new(ResumeHashCache::default()),
        }
    }

    async fn execute_with_sessions(
        &self,
        context: &TransferExecutionContext,
        source_session: &EndpointSession,
        destination_session: &EndpointSession,
        staging: &StagingCleanupTracker,
    ) -> CompactTransferResult<TransferExecutionResult> {
        let request = &context.request;
        if context.cancellation.is_cancelled() {
            return Err(Box::new(cancelled(
                context.resume_from.clone(),
                context.actual_destination.clone(),
            )));
        }
        let source_policy = effective_sftp_options(
            &request.source,
            &request.destination,
            context.source_sftp.as_ref(),
            context.destination_sftp.as_ref(),
        );
        let source_metadata = source_session
            .metadata(&request.source)
            .await
            .map_err(|error| {
                verification_error(
                    error,
                    context.resume_from.clone(),
                    context
                        .actual_destination
                        .as_ref()
                        .unwrap_or(&request.destination),
                )
            })?
            .ok_or_else(|| transfer_error(AppError::not_found("The transfer source does not exist"), None, None))?;
        validate_transfer_source(
            request.kind,
            &source_metadata,
            source_policy.follow_source_symlinks,
        )
        .map_err(|error| transfer_error(error, None, context.actual_destination.clone()))?;

        let destination = match context.actual_destination.clone() {
            Some(destination) => destination,
            None => choose_destination(
                destination_session,
                &request.destination,
                request.conflict_policy,
            )
            .await
            .map_err(|error| transfer_error(error, None, None))?,
        };
        let (destination, destination_metadata) = destination_session
            .target_metadata(destination.clone())
            .await
            .map_err(|error| {
                verification_error(error, context.resume_from.clone(), &destination)
            })?;
        validate_destination(
            request.kind,
            destination_metadata.as_ref(),
            request.conflict_policy,
        )
        .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;

        let directory_copy_enters_source = if request.kind == TransferKind::Directory
            && request.source.same_filesystem(&destination)
        {
            if is_same_or_descendant(&request.source, &destination) {
                true
            } else {
                match (&request.source, &destination) {
                    (
                        FileEndpoint::Local { path: source },
                        FileEndpoint::Local { path: target },
                    ) => local_destination_resolves_within_source(
                        source,
                        target,
                        &context.cancellation,
                    )
                    .await
                    .map_err(|error| transfer_error(error, None, Some(destination.clone())))?,
                    _ => false,
                }
            }
        } else {
            false
        };
        if directory_copy_enters_source {
            return Err(Box::new(transfer_error(
                AppError::invalid("A directory cannot be copied into itself or its subdirectory"),
                None,
                Some(destination),
            )));
        }

        let initial_bytes = context
            .resume_from
            .as_ref()
            .map(|checkpoint| checkpoint.confirmed_bytes)
            .unwrap_or(0);
        let total = (request.kind == TransferKind::File).then_some(source_metadata.size);
        context
            .progress
            .begin_transfer(total)
            .await
            .map_err(|error| {
                transfer_error(
                    error,
                    context.resume_from.clone(),
                    Some(destination.clone()),
                )
            })?;
        context.progress.report(TransferProgressUpdate {
            confirmed_bytes: initial_bytes,
            total_bytes: total,
            phase: TransferPhase::Preparing,
            actual_destination: Some(destination.clone()),
            checkpoint: context.resume_from.clone(),
            ..TransferProgressUpdate::default()
        });

        if destination_metadata.is_some() && request.conflict_policy == ConflictPolicy::Skip {
            if context.resume_from.is_some() || initial_bytes != 0 {
                return Err(Box::new(transfer_error(
                    AppError::conflict("The resume target has a conflict; the existing file was not overwritten"),
                    None,
                    Some(destination),
                )));
            }
            return Ok(TransferExecutionResult {
                actual_destination: destination,
                total_bytes: None,
                skipped: true,
                unchanged: false,
            });
        }

        match request.kind {
            TransferKind::File => {
                self.transfer_file(
                    context,
                    source_session,
                    destination_session,
                    destination,
                    staging,
                )
                .await
            }
            TransferKind::Directory => {
                self.transfer_directory(
                    context,
                    source_session,
                    destination_session,
                    destination,
                    destination_metadata.is_some(),
                    staging,
                )
                .await
            }
        }
    }

    async fn transfer_file(
        &self,
        context: &TransferExecutionContext,
        source_session: &EndpointSession,
        destination_session: &EndpointSession,
        destination: FileEndpoint,
        staging_tracker: &StagingCleanupTracker,
    ) -> CompactTransferResult<TransferExecutionResult> {
        let request = &context.request;
        let options = effective_sftp_options(
            &request.source,
            &request.destination,
            context.source_sftp.as_ref(),
            context.destination_sftp.as_ref(),
        );
        let source_scope = source_file_scope(
            source_session,
            &request.source,
            options.follow_source_symlinks,
        )
        .await
        .map_err(|error| verification_error(error, context.resume_from.clone(), &destination))?;
        let (source, source_before) = resolve_source_object(
            source_session,
            &request.source,
            options.follow_source_symlinks,
            source_scope.as_ref(),
        )
        .await
        .map_err(|error| verification_error(error, context.resume_from.clone(), &destination))?;
        if source_before.kind != FileEntryKind::File {
            return Err(Box::new(transfer_error(
                AppError::conflict("The file transfer source is not a regular file"),
                None,
                Some(destination),
            )));
        }

        let Some(source_identity) = await_unless_cancelled(
            &context.cancellation,
            source_session.canonicalize_source(&source),
        )
        .await
        else {
            return Err(Box::new(cancelled(
                context.resume_from.clone(),
                Some(destination),
            )));
        };
        let source_identity = source_identity.map_err(|error| {
            verification_error(error, context.resume_from.clone(), &destination)
        })?;

        let resume = context.resume_from.as_ref();
        let staging_token = resume
            .map(|checkpoint| checkpoint.staging_token.clone())
            .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
        let resume_offset = resume
            .map(|checkpoint| checkpoint.confirmed_bytes)
            .unwrap_or(0);
        let source_revision = if let Some(checkpoint) = resume {
            let mut revision = source_before.revision();
            revision.content_digest = checkpoint.source_revision.content_digest.clone();
            let valid_digest = revision.content_digest.as_ref().is_none_or(|digest| {
                digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            });
            if !valid_digest
                || revision != checkpoint.source_revision
                || resume_offset > revision.size
            {
                return Err(Box::new(transfer_error(
                    AppError::conflict("The transfer source or trusted checkpoint changed; the transfer cannot be resumed"),
                    None,
                    Some(destination),
                )));
            }
            revision
        } else {
            source_before.revision()
        };
        if let Some(checkpoint) = resume
            && (checkpoint.source_revision != source_revision
                || checkpoint.actual_destination != destination
                || !checkpoint_owner_matches(
                    &checkpoint.staging_destination,
                    &checkpoint.staging_owner,
                )
                || checkpoint.confirmed_bytes > source_revision.size)
        {
            return Err(Box::new(transfer_error(
                AppError::conflict("The transfer source or trusted checkpoint changed; the transfer cannot be resumed"),
                None,
                Some(destination),
            )));
        }

        let (staging, source_hash) = if let Some(checkpoint) = resume {
            let metadata =
                validate_staging_checkpoint(destination_session, checkpoint, &destination, context)
                    .await?;
            let mut artifact = StagingArtifact::new(
                checkpoint.staging_destination.clone(),
                checkpoint.staging_owner.clone(),
                checkpoint.staging_token.clone(),
                StagingKind::File,
            )
            .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
            artifact.stage_owned = true;
            artifact
                .register_recovery(context, &destination)
                .await
                .map_err(|error| {
                    verification_error(error, context.resume_from.clone(), &destination)
                })?;
            staging_tracker.register(artifact);
            let Some(hasher) = self.resume_hashes.get(&source_identity, checkpoint) else {
                return Err(Box::new(expired_checkpoint(destination)));
            };
            make_checkpoint_staging_accessible(
                destination_session,
                &checkpoint.staging_destination,
                metadata.permissions,
            )
            .await
            .map_err(|error| verification_error(error, resume.cloned(), &destination))?;
            destination_session
                .truncate_file(&checkpoint.staging_destination, checkpoint.confirmed_bytes)
                .await
                .map_err(|error| verification_error(error, resume.cloned(), &destination))?;
            (checkpoint.staging_destination.clone(), hasher)
        } else {
            (
                create_staging_sibling(&destination, &context.transfer_id)
                    .map_err(|error| transfer_error(error, None, Some(destination.clone())))?,
                Sha256::new(),
            )
        };

        let (copied_bytes, final_checkpoint) = match self
            .stream_file(StreamTransferPlan {
                context,
                source_session,
                destination_session,
                source: &source,
                checkpoint_source: Some(&source_identity),
                destination_stage: &staging,
                staging_token,
                staging_tracker,
                public_destination: &destination,
                recovery_destination: Some(&destination),
                offset: resume_offset,
                hasher: source_hash,
                base_confirmed: resume_offset,
                source_revision: Some(&source_revision),
                source_size: source_revision.size,
                resume_existing: resume.is_some(),
                report_progress: true,
                allow_checkpoint: true,
            })
            .await
        {
            Ok(result) => result,
            Err(error) => return Err(error),
        };
        if copied_bytes.saturating_add(resume_offset) != source_revision.size
            || final_checkpoint.as_ref().is_none_or(|checkpoint| {
                checkpoint.confirmed_bytes != source_revision.size
                    || checkpoint
                        .source_revision
                        .content_digest
                        .as_ref()
                        .is_none_or(|digest| {
                            source_revision
                                .content_digest
                                .as_ref()
                                .is_some_and(|expected| expected != digest)
                        })
            })
        {
            return Err(Box::new(transfer_error(
                AppError::conflict("The transferred bytes or full digest do not match the source file"),
                None,
                Some(destination),
            )));
        }
        let Some(final_checkpoint) = final_checkpoint else {
            return Err(Box::new(transfer_error(
                AppError::infrastructure("The transfer finished without a trusted commit state"),
                None,
                Some(destination),
            )));
        };
        if let Err(error) = apply_source_modified_time(
            destination_session,
            &staging,
            &source_before,
            options.preserve_mtime,
        )
        .await
        {
            return Err(Box::new(transfer_error(
                error,
                Some(final_checkpoint),
                Some(destination),
            )));
        }
        if let Err(error) = confirm_source_revision(source_session, &source, &source_before).await {
            return Err(Box::new(verification_error(
                error,
                Some(final_checkpoint),
                &destination,
            )));
        }
        if context.cancellation.is_cancelled() {
            return Err(Box::new(cancelled(
                Some(final_checkpoint),
                Some(destination),
            )));
        }
        let existing_destination =
            match request.conflict_policy {
                ConflictPolicy::Overwrite => destination_session
                    .metadata(&destination)
                    .await
                    .map_err(|error| {
                        transfer_error(
                            error,
                            Some(final_checkpoint.clone()),
                            Some(destination.clone()),
                        )
                    })?,
                ConflictPolicy::Rename | ConflictPolicy::Skip => None,
            };
        let mode = match existing_destination.as_ref() {
            Some(metadata) if metadata.kind == FileEntryKind::File => {
                FileCommitMode::ReplaceExisting
            }
            Some(_) => {
                return Err(Box::new(transfer_error(
                    AppError::conflict("The overwrite target is no longer a regular file"),
                    None,
                    Some(destination),
                )));
            }
            None => FileCommitMode::CreateNew,
        };
        let permissions =
            file_staging_permissions(source_before.permissions, existing_destination.as_ref())
                .map_err(|error| {
                    transfer_error(
                        error,
                        Some(final_checkpoint.clone()),
                        Some(destination.clone()),
                    )
                })?;
        if let Err(error) = destination_session
            .set_permissions(&staging, permissions)
            .await
        {
            return Err(Box::new(transfer_error(
                error,
                Some(final_checkpoint),
                Some(destination),
            )));
        }
        context
            .progress
            .begin_commit(
                destination.clone(),
                source_revision.size,
                Some(source_revision.size),
                Some(final_checkpoint.clone()),
            )
            .await
            .map_err(|error| {
                transfer_error(
                    error,
                    Some(final_checkpoint.clone()),
                    Some(destination.clone()),
                )
            })?;
        match destination_session
            .commit_file(&staging, &destination, mode)
            .await
        {
            Ok(()) => {
                staging_tracker.mark_committed(&staging);
                context
                    .progress
                    .record_committed_entry(source_revision.size)
                    .await
                    .map_err(|error| unknown_commit(error, Some(destination.clone())))?;
                context
                    .progress
                    .finish_commit()
                    .await
                    .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
                Ok(TransferExecutionResult {
                    actual_destination: destination,
                    total_bytes: Some(source_revision.size),
                    skipped: false,
                    unchanged: false,
                })
            }
            Err(CommitFailure::Unknown(error)) => {
                Err(Box::new(unknown_commit(error, Some(destination))))
            }
            Err(CommitFailure::Known(error)) => {
                context
                    .progress
                    .confirm_no_change()
                    .await
                    .map_err(|acknowledgment| {
                        transfer_error(
                            acknowledgment,
                            Some(final_checkpoint.clone()),
                            Some(destination.clone()),
                        )
                    })?;
                // After a refusal a retry starts anew, so no partial file has to stay behind.
                Err(Box::new(verification_error(
                    error,
                    Some(final_checkpoint),
                    &destination,
                )))
            }
        }
    }

    async fn transfer_directory(
        &self,
        context: &TransferExecutionContext,
        source_session: &EndpointSession,
        destination_session: &EndpointSession,
        destination: FileEndpoint,
        merge_existing: bool,
        staging_tracker: &StagingCleanupTracker,
    ) -> CompactTransferResult<TransferExecutionResult> {
        if context.resume_from.is_some() {
            return Err(Box::new(transfer_error(
                AppError::unsupported("The directory transfer has no trusted multi-file recovery manifest yet"),
                None,
                Some(destination),
            )));
        }
        let options = effective_sftp_options(
            &context.request.source,
            &context.request.destination,
            context.source_sftp.as_ref(),
            context.destination_sftp.as_ref(),
        );
        let (source_root, source_root_metadata) = resolve_source_object(
            source_session,
            &context.request.source,
            options.follow_source_symlinks,
            None,
        )
        .await
        .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
        if source_root_metadata.kind != FileEntryKind::Directory {
            return Err(Box::new(transfer_error(
                AppError::conflict("The directory transfer source is not a regular directory"),
                None,
                Some(destination),
            )));
        }
        ensure_directory_destination_outside_source(
            source_session,
            destination_session,
            &source_root,
            &destination,
        )
        .await
        .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
        let source_scope = options.follow_source_symlinks.then(|| source_root.clone());
        let staging = create_staging_sibling(&destination, &context.transfer_id)
            .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
        let staging_token = Uuid::new_v4().simple().to_string();
        let mut root_artifact = StagingArtifact::new(
            staging.clone(),
            context.transfer_id.clone(),
            staging_token,
            StagingKind::Tree,
        )
        .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
        root_artifact
            .register_recovery(context, &destination)
            .await
            .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
        staging_tracker.register(root_artifact.clone());
        if context.cancellation.is_cancelled() {
            return Err(Box::new(cancelled(None, Some(destination))));
        }
        let transferred = AtomicU64::new(0);
        let mut source_directory_modes = HashMap::new();
        let mut source_directory_mtimes = HashMap::new();
        let mut staging_directories_postorder = Vec::new();
        let stage_result = async {
            destination_session
                .create_staging_marker(&root_artifact, &context.cancellation)
                .await
                .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
            destination_session
                .create_directory(&staging)
                .await
                .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
            staging_tracker.mark_stage_created(&staging);
            destination_session
                .set_permissions(&staging, Some(0o700))
                .await
                .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
            let skip = |path: String, reason| context.progress.skip(path, reason);
            let mut pending = vec![(source_root.clone(), staging.clone(), false, 0_usize)];
            let mut visited_source_directories = HashSet::from([source_root.clone()]);
            while let Some((source_directory, staging_directory, visited, depth)) = pending.pop() {
                if context.cancellation.is_cancelled() {
                    return Err(Box::new(cancelled(None, Some(destination.clone()))));
                }
                if visited {
                    let source_metadata = source_session
                        .metadata(&source_directory)
                        .await
                        .map_err(|error| transfer_error(error, None, Some(destination.clone())))?
                        .ok_or_else(|| {
                            transfer_error(
                                AppError::not_found("The directory transfer source disappeared while it was being read"),
                                None,
                                Some(destination.clone()),
                            )
                        })?;
                    if source_metadata.kind != FileEntryKind::Directory {
                        return Err(Box::new(transfer_error(
                            AppError::conflict("The directory transfer source changed its type during the walk"),
                            None,
                            Some(destination.clone()),
                        )));
                    }
                    source_directory_modes
                        .insert(staging_directory.clone(), source_metadata.permissions);
                    source_directory_mtimes
                        .insert(staging_directory.clone(), source_metadata.modified_seconds);
                    staging_directories_postorder.push(staging_directory.clone());
                    continue;
                }
                let relative = relative_path(&staging, &staging_directory);
                pending.push((
                    source_directory.clone(),
                    staging_directory.clone(),
                    true,
                    depth,
                ));
                let entries = match source_session.list_children(&source_directory).await {
                    Ok(entries) => entries,
                    Err(error) => match skippable(&source_directory, &error) {
                        Some(reason) if depth > 0 => {
                            skip(relative, reason);
                            continue;
                        }
                        _ => {
                            return Err(Box::new(transfer_error(
                                error,
                                None,
                                Some(destination.clone()),
                            )));
                        }
                    },
                };
                let mut files = Vec::new();
                for ListedChild {
                    endpoint: listed_child,
                    name,
                    metadata: listed,
                } in entries
                {
                    let child_relative = if relative.is_empty() {
                        name.clone()
                    } else {
                        format!("{relative}/{name}")
                    };
                    let (source_child, metadata) = if listed.kind == FileEntryKind::Symlink {
                        if !options.follow_source_symlinks {
                            skip(child_relative, TransferSkipReason::Link);
                            continue;
                        }
                        match resolve_source_object(
                            source_session,
                            &listed_child,
                            true,
                            source_scope.as_ref(),
                        )
                        .await
                        {
                            Ok(resolved) => resolved,
                            Err(error) => {
                                if matches!(
                                    error.public_code(),
                                    PublicErrorCode::Timeout | PublicErrorCode::Cancelled
                                ) {
                                    return Err(Box::new(transfer_error(
                                        error,
                                        None,
                                        Some(destination.clone()),
                                    )));
                                }
                                skip(child_relative, TransferSkipReason::UnusableLink);
                                continue;
                            }
                        }
                    } else {
                        (listed_child, listed)
                    };
                    let Ok(staging_child) = sibling_child(&staging_directory, &name) else {
                        skip(child_relative, TransferSkipReason::Name);
                        continue;
                    };
                    match metadata.kind {
                        FileEntryKind::Directory => {
                            if register_source_directory(
                                &mut visited_source_directories,
                                &source_child,
                                depth + 1,
                            )
                            .is_err()
                            {
                                skip(child_relative, TransferSkipReason::UnusableLink);
                                continue;
                            }
                            match destination_session.create_directory(&staging_child).await {
                                Ok(()) => {}
                                Err(error) if name_is_taken(&staging_child, &error) => {
                                    skip(child_relative, TransferSkipReason::Name);
                                    continue;
                                }
                                Err(error) => {
                                    return Err(Box::new(transfer_error(
                                        error,
                                        None,
                                        Some(destination.clone()),
                                    )));
                                }
                            }
                            destination_session
                                .set_permissions(&staging_child, Some(0o700))
                                .await
                                .map_err(|error| {
                                    transfer_error(error, None, Some(destination.clone()))
                                })?;
                            pending.push((source_child, staging_child, false, depth + 1));
                        }
                        FileEntryKind::File => {
                            files.push(TreeFile {
                                relative: child_relative,
                                source: source_child,
                                metadata,
                                staging: staging_child,
                            });
                        }
                        FileEntryKind::Symlink => {
                            skip(child_relative, TransferSkipReason::UnusableLink);
                        }
                        FileEntryKind::Other => {
                            skip(child_relative, TransferSkipReason::SpecialFile);
                        }
                    }
                }
                copy_tree_files(
                    &CopyTreeFilesPlan {
                        context,
                        source_session,
                        destination_session,
                        public_destination: &destination,
                        total_bytes: &transferred,
                        preserve_mtime: options.preserve_mtime,
                    },
                    files,
                )
                .await?;
            }
            Ok::<(), Box<TransferExecutionError>>(())
        }
        .await;

        stage_result?;
        let total_bytes = transferred.into_inner();
        if context.cancellation.is_cancelled() {
            return Err(Box::new(cancelled(None, Some(destination))));
        }
        context.progress.report(TransferProgressUpdate {
            confirmed_bytes: total_bytes,
            total_bytes: Some(total_bytes),
            phase: TransferPhase::Preparing,
            actual_destination: Some(destination.clone()),
            ..TransferProgressUpdate::default()
        });
        if merge_existing {
            let merge_result = self
                .merge_staged_directory(MergeStagedDirectoryPlan {
                    context,
                    destination_session,
                    staging: &staging,
                    destination: &destination,
                    total_bytes,
                    staging_tracker,
                    source_directory_modes: &source_directory_modes,
                    source_directory_mtimes: &source_directory_mtimes,
                    preserve_mtime: options.preserve_mtime,
                })
                .await;
            let changed = match merge_result {
                Ok(changed) => changed,
                Err(CommitFailure::Unknown(error)) => {
                    return Err(Box::new(unknown_commit(error, Some(destination))));
                }
                Err(CommitFailure::Known(error)) => {
                    return Err(Box::new(transfer_error(error, None, Some(destination))));
                }
            };
            let barrier = if changed {
                context.progress.finish_commit().await
            } else {
                context.progress.finish_no_changes().await
            };
            if let Err(error) = barrier {
                return Err(Box::new(transfer_error(error, None, Some(destination))));
            }
            Ok(TransferExecutionResult {
                actual_destination: destination,
                total_bytes: Some(total_bytes),
                skipped: false,
                unchanged: !changed,
            })
        } else {
            staging_tracker
                .retire_committed_file_markers_before_tree_publish(
                    destination_session,
                    &staging,
                    &context.cancellation,
                )
                .await
                .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
            if context.cancellation.is_cancelled() {
                return Err(Box::new(cancelled(None, Some(destination.clone()))));
            }
            context
                .progress
                .begin_commit(destination.clone(), total_bytes, Some(total_bytes), None)
                .await
                .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
            let deferred_root_mode = match apply_staging_directory_modes(
                destination_session,
                &staging_directories_postorder,
                &staging,
                &source_directory_modes,
                &source_directory_mtimes,
                options.preserve_mtime,
            )
            .await
            {
                Ok(mode) => mode,
                Err(error) => {
                    if let Err(restore_error) = restore_staging_directory_modes(
                        destination_session,
                        &staging_directories_postorder,
                    )
                    .await
                    {
                        tracing::warn!(
                            error_code = restore_error.public_code().as_str(),
                            "Applying the directory permissions failed; restoring the staging permissions waits for the cleanup owner"
                        );
                    }
                    context
                        .progress
                        .confirm_no_change()
                        .await
                        .map_err(|acknowledgment| {
                            transfer_error(acknowledgment, None, Some(destination.clone()))
                        })?;
                    return Err(Box::new(transfer_error(error, None, Some(destination))));
                }
            };
            match destination_session
                .commit_directory(&staging, &destination)
                .await
            {
                Ok(()) => {
                    staging_tracker.mark_committed(&staging);
                    if let Err(error) = destination_session
                        .set_permissions(&destination, deferred_root_mode)
                        .await
                    {
                        return Err(Box::new(unknown_commit(error, Some(destination))));
                    }
                    context
                        .progress
                        .record_committed_entry(total_bytes)
                        .await
                        .map_err(|error| unknown_commit(error, Some(destination.clone())))?;
                    context
                        .progress
                        .finish_commit()
                        .await
                        .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
                    Ok(TransferExecutionResult {
                        actual_destination: destination,
                        total_bytes: Some(total_bytes),
                        skipped: false,
                        unchanged: false,
                    })
                }
                Err(CommitFailure::Unknown(error)) => {
                    Err(Box::new(unknown_commit(error, Some(destination))))
                }
                Err(CommitFailure::Known(error)) => {
                    if let Err(restore_error) = restore_staging_directory_modes(
                        destination_session,
                        &staging_directories_postorder,
                    )
                    .await
                    {
                        tracing::warn!(
                            error_code = restore_error.public_code().as_str(),
                            "The atomic directory publish was not confirmed; restoring the staging permissions waits for the cleanup owner"
                        );
                    }
                    context
                        .progress
                        .confirm_no_change()
                        .await
                        .map_err(|acknowledgment| {
                            transfer_error(acknowledgment, None, Some(destination.clone()))
                        })?;
                    Err(Box::new(transfer_error(error, None, Some(destination))))
                }
            }
        }
    }

    async fn merge_staged_directory(
        &self,
        plan: MergeStagedDirectoryPlan<'_>,
    ) -> Result<bool, CommitFailure> {
        let MergeStagedDirectoryPlan {
            context,
            destination_session,
            staging,
            destination,
            total_bytes,
            staging_tracker,
            source_directory_modes,
            source_directory_mtimes,
            preserve_mtime,
        } = plan;
        let mut pending = vec![DirectoryMergeFrame {
            source: staging.clone(),
            destination: destination.clone(),
            created_permissions: None,
            created_modified_seconds: None,
            postorder: false,
        }];
        let mut changed = false;
        while let Some(frame) = pending.pop() {
            if frame.postorder {
                if let Some(seconds) = frame.created_modified_seconds {
                    destination_session
                        .set_modified_time(&frame.destination, seconds)
                        .await
                        .map_err(CommitFailure::Known)?;
                }
                if let Some(mode) = frame.created_permissions {
                    destination_session
                        .set_permissions(&frame.destination, Some(mode))
                        .await
                        .map_err(CommitFailure::Known)?;
                }
                continue;
            }
            if context.cancellation.is_cancelled() {
                return Err(CommitFailure::Known(AppError::cancelled("The directory merge was cancelled")));
            }
            let entries = destination_session
                .list_children(&frame.source)
                .await
                .map_err(CommitFailure::Known)?;
            if context.cancellation.is_cancelled() {
                return Err(CommitFailure::Known(AppError::cancelled("The directory merge was cancelled")));
            }
            pending.push(DirectoryMergeFrame {
                source: frame.source.clone(),
                destination: frame.destination.clone(),
                created_permissions: frame.created_permissions,
                created_modified_seconds: frame.created_modified_seconds,
                postorder: true,
            });
            for ListedChild {
                endpoint: source_child,
                name,
                metadata,
            } in entries
            {
                if context.cancellation.is_cancelled() {
                    return Err(CommitFailure::Known(AppError::cancelled("The directory merge was cancelled")));
                }
                if staging_tracker.is_marker_endpoint(&source_child) {
                    continue;
                }
                let destination_child =
                    sibling_child(&frame.destination, &name).map_err(CommitFailure::Known)?;
                match metadata.kind {
                    FileEntryKind::Directory => {
                        let source_metadata = destination_session
                            .metadata(&source_child)
                            .await
                            .map_err(CommitFailure::Known)?
                            .ok_or_else(|| {
                                CommitFailure::Known(AppError::not_found(
                                    "A directory staging item disappeared during the merge",
                                ))
                            })?;
                        if source_metadata.kind != FileEntryKind::Directory {
                            return Err(CommitFailure::Known(AppError::conflict(
                                "A directory staging item changed its type during the merge",
                            )));
                        }
                        let (destination_child, existing) = destination_session
                            .target_metadata(destination_child)
                            .await
                            .map_err(CommitFailure::Known)?;
                        match existing {
                            Some(metadata) if metadata.kind == FileEntryKind::Directory => {
                                pending.push(DirectoryMergeFrame {
                                    source: source_child,
                                    destination: destination_child,
                                    created_permissions: None,
                                    created_modified_seconds: None,
                                    postorder: false,
                                });
                                continue;
                            }
                            Some(_) => {
                                context.progress.skip(
                                    relative_path(staging, &source_child),
                                    TransferSkipReason::OtherType,
                                );
                                continue;
                            }
                            None => {}
                        }
                        let created_permissions = source_directory_modes
                            .get(&source_child)
                            .copied()
                            .ok_or_else(|| {
                                CommitFailure::Known(AppError::conflict(
                                    "The directory permission snapshot lacks a staging directory that was walked",
                                ))
                            })?;
                        let created_modified_seconds = if preserve_mtime {
                            Some(
                                source_directory_mtimes
                                    .get(&source_child)
                                    .copied()
                                    .flatten()
                                    .ok_or_else(|| {
                                        CommitFailure::Known(AppError::unsupported(
                                            "The source directory provided no modification time to keep",
                                        ))
                                    })?,
                            )
                        } else {
                            None
                        };
                        context
                            .progress
                            .begin_commit(destination.clone(), total_bytes, Some(total_bytes), None)
                            .await
                            .map_err(CommitFailure::Known)?;
                        match destination_session
                            .create_directory_for_commit(&destination_child)
                            .await
                        {
                            Ok(()) => {
                                context.progress.record_committed_entry(0).await.map_err(
                                    |error| {
                                        CommitFailure::Unknown(
                                            AppError::outcome_unknown_with_source(
                                                "The directory entry was created, but the queue did not confirm its commit receipt",
                                                error,
                                            ),
                                        )
                                    },
                                )?;
                                changed = true;
                            }
                            Err(CommitFailure::Known(error)) => {
                                context
                                    .progress
                                    .confirm_no_change()
                                    .await
                                    .map_err(CommitFailure::Known)?;
                                return Err(CommitFailure::Known(error));
                            }
                            Err(CommitFailure::Unknown(error)) => {
                                return Err(CommitFailure::Unknown(error));
                            }
                        }
                        pending.push(DirectoryMergeFrame {
                            source: source_child,
                            destination: destination_child,
                            created_permissions,
                            created_modified_seconds,
                            postorder: false,
                        });
                    }
                    FileEntryKind::File => {
                        let (destination_child, exists) = destination_session
                            .target_metadata(destination_child)
                            .await
                            .map_err(CommitFailure::Known)?;
                        if exists
                            .as_ref()
                            .is_some_and(|item| item.kind != FileEntryKind::File)
                        {
                            context.progress.skip(
                                relative_path(staging, &source_child),
                                TransferSkipReason::OtherType,
                            );
                            continue;
                        }
                        let replacement_permissions = match exists.as_ref() {
                            Some(existing) => Some(existing.permissions.ok_or_else(|| {
                                CommitFailure::Known(AppError::unsupported(
                                    "The existing remote file provided no permissions; it cannot be overwritten while keeping them",
                                ))
                            })?),
                            None => metadata.permissions,
                        };
                        let mode = if exists.is_some() {
                            FileCommitMode::ReplaceExisting
                        } else {
                            FileCommitMode::CreateNew
                        };

                        // The staged file moves to its place. Only when the target is on another
                        // disk its content has to go through this computer once more.
                        if replacement_permissions != metadata.permissions {
                            destination_session
                                .set_permissions(&source_child, replacement_permissions)
                                .await
                                .map_err(CommitFailure::Known)?;
                        }
                        context
                            .progress
                            .begin_commit(destination.clone(), total_bytes, Some(total_bytes), None)
                            .await
                            .map_err(CommitFailure::Known)?;
                        match destination_session
                            .commit_file(&source_child, &destination_child, mode)
                            .await
                        {
                            Ok(()) => {
                                context
                                    .progress
                                    .record_committed_entry(metadata.size)
                                    .await
                                    .map_err(|error| {
                                        CommitFailure::Unknown(
                                            AppError::outcome_unknown_with_source(
                                                "The directory file was committed, but the queue did not confirm its receipt",
                                                error,
                                            ),
                                        )
                                    })?;
                                changed = true;
                                continue;
                            }
                            Err(CommitFailure::Known(error)) => {
                                context
                                    .progress
                                    .confirm_no_change()
                                    .await
                                    .map_err(CommitFailure::Known)?;
                                if error.public_code() != PublicErrorCode::Infrastructure {
                                    return Err(CommitFailure::Known(error));
                                }
                            }
                            Err(CommitFailure::Unknown(error)) => {
                                return Err(CommitFailure::Unknown(error));
                            }
                        }

                        let temporary =
                            temporary_sibling(&destination_child).map_err(CommitFailure::Known)?;
                        let copied = match self
                            .stream_file(StreamTransferPlan {
                                context,
                                source_session: destination_session,
                                destination_session,
                                source: &source_child,
                                checkpoint_source: None,
                                destination_stage: &temporary,
                                staging_token: Uuid::new_v4().simple().to_string(),
                                staging_tracker,
                                public_destination: destination,
                                recovery_destination: Some(&destination_child),
                                offset: 0,
                                hasher: Sha256::new(),
                                base_confirmed: 0,
                                source_revision: None,
                                source_size: metadata.size,
                                resume_existing: false,
                                report_progress: false,
                                allow_checkpoint: false,
                            })
                            .await
                        {
                            Ok(copied) => copied,
                            Err(error) => match *error {
                                TransferExecutionError::Failed(_) => {
                                    return Err(CommitFailure::Known(AppError::infrastructure(
                                        "Copying the directory staging file failed",
                                    )));
                                }
                                TransferExecutionError::Cancelled { .. } => {
                                    return Err(CommitFailure::Known(AppError::cancelled(
                                        "The directory merge was cancelled",
                                    )));
                                }
                            },
                        };
                        if copied.0 != metadata.size {
                            return Err(CommitFailure::Known(AppError::conflict(
                                "The directory staging file changed during the merge",
                            )));
                        }
                        if preserve_mtime {
                            let modified_seconds = metadata.modified_seconds.ok_or_else(|| {
                                CommitFailure::Known(AppError::unsupported(
                                    "The directory staging file has no modification time to keep",
                                ))
                            })?;
                            destination_session
                                .set_modified_time(&temporary, modified_seconds)
                                .await
                                .map_err(CommitFailure::Known)?;
                        }
                        if let Err(error) = destination_session
                            .set_permissions(&temporary, replacement_permissions)
                            .await
                        {
                            return Err(CommitFailure::Known(error));
                        }
                        if context.cancellation.is_cancelled() {
                            return Err(CommitFailure::Known(AppError::cancelled(
                                "The directory merge was cancelled",
                            )));
                        }
                        if let Err(error) = context
                            .progress
                            .begin_commit(destination.clone(), total_bytes, Some(total_bytes), None)
                            .await
                        {
                            return Err(CommitFailure::Known(error));
                        }
                        match destination_session
                            .commit_file(&temporary, &destination_child, mode)
                            .await
                        {
                            Ok(()) => {
                                staging_tracker.mark_committed(&temporary);
                                context
                                    .progress
                                    .record_committed_entry(metadata.size)
                                    .await
                                    .map_err(|error| {
                                        CommitFailure::Unknown(
                                            AppError::outcome_unknown_with_source(
                                                "The directory file was committed, but the queue did not confirm its receipt",
                                                error,
                                            ),
                                        )
                                    })?;
                                if let Err(error) = staging_tracker
                                    .retire_committed_file_marker(
                                        destination_session,
                                        &temporary,
                                        &context.cancellation,
                                    )
                                    .await
                                {
                                    tracing::warn!(
                                        error_code = error.public_code().as_str(),
                                        "Cleaning up a committed directory file marker failed; its owner was kept for a retry at shutdown"
                                    );
                                }
                                changed = true;
                            }
                            Err(CommitFailure::Known(error)) => {
                                context
                                    .progress
                                    .confirm_no_change()
                                    .await
                                    .map_err(CommitFailure::Known)?;
                                return Err(CommitFailure::Known(error));
                            }
                            Err(CommitFailure::Unknown(error)) => {
                                return Err(CommitFailure::Unknown(error));
                            }
                        }
                    }
                    FileEntryKind::Symlink | FileEntryKind::Other => {
                        return Err(CommitFailure::Known(AppError::unsupported(
                            "The directory merge hit an unsupported special file",
                        )));
                    }
                }
            }
        }
        Ok(changed)
    }

    async fn stream_file(
        &self,
        plan: StreamTransferPlan<'_>,
    ) -> CompactTransferResult<(u64, Option<TransferCheckpoint>)> {
        let StreamTransferPlan {
            context,
            source_session,
            destination_session,
            source,
            checkpoint_source,
            destination_stage,
            staging_token,
            staging_tracker,
            public_destination,
            recovery_destination,
            offset,
            mut hasher,
            base_confirmed,
            source_revision,
            source_size,
            resume_existing,
            report_progress,
            allow_checkpoint,
        } = plan;
        if report_progress {
            context.progress.report(TransferProgressUpdate {
                confirmed_bytes: base_confirmed,
                total_bytes: (context.request.kind == TransferKind::File)
                    .then(|| source_revision.map(|revision| revision.size))
                    .flatten(),
                phase: TransferPhase::Preparing,
                actual_destination: Some(public_destination.clone()),
                checkpoint: context.resume_from.clone(),
                ..TransferProgressUpdate::default()
            });
        }
        let staging_owner = context
            .resume_from
            .as_ref()
            .map(|checkpoint| checkpoint.staging_owner.clone())
            .unwrap_or_else(|| context.transfer_id.clone());
        let mut staging_artifact = StagingArtifact::new(
            destination_stage.clone(),
            staging_owner.clone(),
            staging_token.clone(),
            StagingKind::File,
        )
        .map_err(|error| {
            transfer_error(
                error,
                context.resume_from.clone(),
                Some(public_destination.clone()),
            )
        })?;
        if let Some(actual_destination) = recovery_destination {
            staging_artifact
                .register_recovery(context, actual_destination)
                .await
                .map_err(|error| {
                    transfer_error(
                        error,
                        context.resume_from.clone(),
                        Some(public_destination.clone()),
                    )
                })?;
        }
        if resume_existing {
            tokio::select! {
                biased;
                _ = context.cancellation.cancelled() => {
                    return Err(Box::new(cancelled(context.resume_from.clone(), Some(public_destination.clone()))));
                }
                result = destination_session.verify_staging_marker(&staging_artifact) => {
                    result.map_err(|error| Box::new(verification_error(
                        error,
                        context.resume_from.clone(),
                        public_destination,
                    )))?;
                }
            }
            if !staging_tracker.contains(destination_stage) {
                let mut staging_artifact = staging_artifact;
                staging_artifact.stage_owned = true;
                staging_tracker.register(staging_artifact);
            }
        } else {
            if !staging_tracker.contains(destination_stage) {
                staging_tracker.register(staging_artifact.clone());
                if context.cancellation.is_cancelled() {
                    return Err(Box::new(cancelled(
                        context.resume_from.clone(),
                        Some(public_destination.clone()),
                    )));
                }
                destination_session
                    .create_staging_marker(&staging_artifact, &context.cancellation)
                    .await
                    .map_err(|error| {
                        transfer_error(error, None, Some(public_destination.clone()))
                    })?;
            }
        }
        if context.cancellation.is_cancelled() {
            return Err(Box::new(cancelled(
                context.resume_from.clone(),
                Some(public_destination.clone()),
            )));
        }
        let Some(opened_reader) =
            await_unless_cancelled(
                &context.cancellation,
                source_session.open_reader(source, offset, source_size),
            )
            .await
        else {
            return Err(Box::new(cancelled(
                context.resume_from.clone(),
                Some(public_destination.clone()),
            )));
        };
        let mut reader = opened_reader.map_err(|error| {
            Box::new(verification_error(
                error,
                context.resume_from.clone(),
                public_destination,
            ))
        })?;
        let mut writer = tokio::select! {
            biased;
            _ = context.cancellation.cancelled() => {
                return Err(Box::new(cancelled(
                    context.resume_from.clone(),
                    Some(public_destination.clone()),
                )));
            }
            result = destination_session.open_writer(destination_stage, !resume_existing) => {
                result.map_err(|error| verification_error(
                    error, context.resume_from.clone(), public_destination,
                ))?
            }
        };
        if !resume_existing {
            staging_tracker.mark_stage_created(destination_stage);
        }
        if offset > 0 {
            tokio::select! {
                biased;
                _ = context.cancellation.cancelled() => {
                    return Err(Box::new(cancelled(
                        context.resume_from.clone(),
                        Some(public_destination.clone()),
                    )));
                }
                result = writer.seek(SeekFrom::Start(offset)) => {
                    result.map_err(|error| verification_error(
                        map_endpoint_io_error(destination_stage, error), context.resume_from.clone(), public_destination,
                    ))?;
                }
            }
        }

        let mut copied = 0_u64;
        let mut confirmed = offset;
        let mut last_checkpoint_at = offset;
        let mut last_checkpoint_time = Instant::now();
        let mut checkpoint = context.resume_from.clone();
        let mut interrupted = false;
        loop {
            if context.cancellation.is_cancelled() {
                interrupted = true;
                break;
            }
            let part = tokio::select! {
                biased;
                _ = context.cancellation.cancelled() => {
                    interrupted = true;
                    break;
                }
                result = reader.next_part() => result.map_err(|error| {
                    transfer_error(
                        map_endpoint_io_error(source, error),
                        checkpoint.clone(),
                        Some(public_destination.clone()),
                    )
                })?,
            };
            if part.is_empty() {
                break;
            }
            tokio::select! {
                biased;
                _ = context.cancellation.cancelled() => {
                    interrupted = true;
                    break;
                }
                result = writer.write_all(&part) => result.map_err(|error| {
                    transfer_error(
                        map_endpoint_io_error(destination_stage, error),
                        checkpoint.clone(),
                        Some(public_destination.clone()),
                    )
                })?,
            }
            hasher.update(&part);
            copied = copied.saturating_add(part.len() as u64);
            confirmed = confirmed.saturating_add(part.len() as u64);

            let checkpoint_due = allow_checkpoint
                && source_revision.is_some_and(|revision| {
                    (confirmed.saturating_sub(last_checkpoint_at) >= CHECKPOINT_INTERVAL_BYTES
                        && last_checkpoint_time.elapsed() >= CHECKPOINT_INTERVAL)
                        || confirmed == revision.size
                });
            if checkpoint_due && let Some(revision) = source_revision {
                tokio::select! {
                    biased;
                    _ = context.cancellation.cancelled() => {
                        interrupted = true;
                        break;
                    }
                    result = destination_session.sync_writer(&mut writer, destination_stage) => result.map_err(|error| {
                        transfer_error(
                            error,
                            checkpoint.clone(),
                            Some(public_destination.clone()),
                        )
                    })?,
                }
                checkpoint = Some(TransferCheckpoint {
                    source_revision: revision.clone(),
                    confirmed_bytes: confirmed,
                    confirmed_prefix_sha256: sha256_hex(hasher.clone().finalize().as_slice()),
                    staging_owner: staging_owner.clone(),
                    staging_destination: destination_stage.clone(),
                    staging_token: staging_token.clone(),
                    actual_destination: public_destination.clone(),
                });
                if let (Some(source), Some(checkpoint)) = (checkpoint_source, checkpoint.as_ref()) {
                    self.resume_hashes.insert(source, checkpoint, &hasher);
                }
                last_checkpoint_at = confirmed;
                last_checkpoint_time = Instant::now();
            }
            if report_progress {
                context.progress.report(TransferProgressUpdate {
                    confirmed_bytes: base_confirmed.saturating_add(copied),
                    total_bytes: if context.request.kind == TransferKind::File {
                        source_revision.map(|revision| revision.size)
                    } else {
                        None
                    },
                    phase: TransferPhase::Transferring,
                    actual_destination: Some(public_destination.clone()),
                    checkpoint: checkpoint.clone(),
                    ..TransferProgressUpdate::default()
                });
            }
        }
        drop(reader);
        // The checkpoint at the end of the file has already stored everything.
        if !interrupted && (confirmed != last_checkpoint_at || checkpoint.is_none()) {
            tokio::select! {
                biased;
                _ = context.cancellation.cancelled() => interrupted = true,
                result = destination_session.sync_writer(&mut writer, destination_stage) => result.map_err(|error| {
                    transfer_error(error, checkpoint.clone(), Some(public_destination.clone()))
                })?,
            }
        }
        if !interrupted {
            tokio::select! {
                biased;
                _ = context.cancellation.cancelled() => interrupted = true,
                result = writer.shutdown() => result.map_err(|error| {
                    transfer_error(
                        map_endpoint_io_error(destination_stage, error),
                        checkpoint.clone(),
                        Some(public_destination.clone()),
                    )
                })?,
            }
        }
        if interrupted {
            if allow_checkpoint
                && confirmed > last_checkpoint_at
                && let Some(revision) = source_revision
            {
                let deadline = Instant::now() + Duration::from_secs(2);
                let deadline = context
                    .shutdown_deadline()
                    .map_or(deadline, |limit| limit.min(deadline));
                match tokio::time::timeout_at(
                    deadline,
                    destination_session.sync_writer(&mut writer, destination_stage),
                )
                .await
                {
                    Ok(Ok(())) => {
                        checkpoint = Some(TransferCheckpoint {
                            source_revision: revision.clone(),
                            confirmed_bytes: confirmed,
                            confirmed_prefix_sha256: sha256_hex(
                                hasher.clone().finalize().as_slice(),
                            ),
                            staging_owner,
                            staging_destination: destination_stage.clone(),
                            staging_token,
                            actual_destination: public_destination.clone(),
                        });
                        if let (Some(source), Some(checkpoint)) =
                            (checkpoint_source, checkpoint.as_ref())
                        {
                            self.resume_hashes.insert(source, checkpoint, &hasher);
                        }
                    }
                    Ok(Err(error)) => tracing::warn!(
                        error_code = error.public_code().as_str(),
                        "The latest confirmed prefix could not be synced while pausing; the previous checkpoint was kept"
                    ),
                    Err(_) => tracing::warn!("Syncing the latest confirmed prefix while pausing timed out; the previous checkpoint was kept"),
                }
            }
            return Err(Box::new(cancelled(
                checkpoint,
                Some(public_destination.clone()),
            )));
        }
        if let Some(revision) = source_revision.filter(|_| allow_checkpoint)
            && confirmed == revision.size
        {
            let mut completed_revision = revision.clone();
            completed_revision.content_digest =
                Some(sha256_hex(hasher.clone().finalize().as_slice()));
            checkpoint = Some(TransferCheckpoint {
                source_revision: completed_revision,
                confirmed_bytes: confirmed,
                confirmed_prefix_sha256: sha256_hex(hasher.clone().finalize().as_slice()),
                staging_owner,
                staging_destination: destination_stage.clone(),
                staging_token,
                actual_destination: public_destination.clone(),
            });
            if let (Some(source), Some(checkpoint)) = (checkpoint_source, checkpoint.as_ref()) {
                self.resume_hashes.insert(source, checkpoint, &hasher);
            }
        }
        if let Some(revision) = source_revision
            && (confirmed != revision.size
                || revision.content_digest.as_ref().is_some_and(|expected| {
                    sha256_hex(hasher.clone().finalize().as_slice()) != expected.as_str()
                }))
        {
            return Err(Box::new(transfer_error(
                AppError::conflict("The transfer stream length or content does not match the source file version"),
                None,
                Some(public_destination.clone()),
            )));
        }
        Ok((copied, checkpoint))
    }
}

/// The path of an entry from the root of its tree, for the list of skipped entries.
fn relative_path(root: &FileEndpoint, entry: &FileEndpoint) -> String {
    match (root, entry) {
        (FileEndpoint::Local { path: root }, FileEndpoint::Local { path }) => path
            .strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/"),
        (FileEndpoint::Remote { path: root, .. }, FileEndpoint::Remote { path, .. }) => path
            .as_str()
            .strip_prefix(root.as_str())
            .unwrap_or(path.as_str())
            .trim_start_matches('/')
            .to_owned(),
        _ => String::new(),
    }
}

/// Problems of a single source entry. Anything else, such as a lost connection, ends the transfer.
fn skippable(source: &FileEndpoint, error: &AppError) -> Option<TransferSkipReason> {
    match error.public_code() {
        PublicErrorCode::NotFound => Some(TransferSkipReason::Missing),
        // Also how a server reports missing permissions.
        PublicErrorCode::Conflict => Some(TransferSkipReason::Unreadable),
        // Here it can only be the file itself, for example when another program has locked it.
        _ if matches!(source, FileEndpoint::Local { .. }) => Some(TransferSkipReason::Unreadable),
        _ => None,
    }
}

/// On Windows `Name` and `name` are the same file, and some names are not allowed at all.
fn name_is_taken(target: &FileEndpoint, error: &AppError) -> bool {
    matches!(target, FileEndpoint::Local { .. })
        && matches!(
            error.public_code(),
            PublicErrorCode::Conflict | PublicErrorCode::Invalid
        )
}

async fn copy_tree_files(
    plan: &CopyTreeFilesPlan<'_>,
    files: Vec<TreeFile>,
) -> CompactTransferResult<()> {
    stream::iter(files)
        .map(|file| copy_tree_file(plan, file))
        .buffer_unordered(TREE_FILES_AT_ONCE)
        .try_for_each(|()| std::future::ready(Ok(())))
        .await
}

/// The staging folder is not visible yet and is removed as a whole, so its files are written in
/// place, without a staging file of their own.
async fn copy_tree_file(
    plan: &CopyTreeFilesPlan<'_>,
    file: TreeFile,
) -> CompactTransferResult<()> {
    let CopyTreeFilesPlan {
        context,
        source_session,
        destination_session,
        public_destination,
        total_bytes,
        preserve_mtime,
    } = plan;
    let failed = |error| {
        Box::new(transfer_error(
            error,
            None,
            Some((*public_destination).clone()),
        ))
    };
    let skip = |reason| context.progress.skip(file.relative.clone(), reason);
    let copy = async {
        let mut reader = match source_session
            .open_reader(&file.source, 0, file.metadata.size)
            .await
        {
            Ok(reader) => reader,
            Err(error) => {
                let Some(reason) = skippable(&file.source, &error) else {
                    return Err(failed(error));
                };
                skip(reason);
                return Ok(());
            }
        };
        let mut writer = match destination_session.open_writer(&file.staging, true).await {
            Ok(writer) => writer,
            Err(error) if name_is_taken(&file.staging, &error) => {
                skip(TransferSkipReason::Name);
                return Ok(());
            }
            Err(error) => return Err(failed(error)),
        };
        let mut copied = 0_u64;
        loop {
            let part = reader
                .next_part()
                .await
                .map_err(|error| failed(map_endpoint_io_error(&file.source, error)))?;
            if part.is_empty() {
                break;
            }
            writer
                .write_all(&part)
                .await
                .map_err(|error| failed(map_endpoint_io_error(&file.staging, error)))?;
            let read = part.len() as u64;
            copied += read;
            context.progress.report(TransferProgressUpdate {
                confirmed_bytes: total_bytes.fetch_add(read, Ordering::Relaxed) + read,
                phase: TransferPhase::Transferring,
                actual_destination: Some((*public_destination).clone()),
                ..TransferProgressUpdate::default()
            });
        }
        writer
            .shutdown()
            .await
            .map_err(|error| failed(map_endpoint_io_error(&file.staging, error)))?;
        drop(writer);
        if copied != file.metadata.size {
            destination_session
                .remove_staging_file(&file.staging)
                .await
                .map_err(failed)?;
            skip(TransferSkipReason::Changed);
            return Ok(());
        }
        if let Err(error) =
            confirm_source_revision(source_session, &file.source, &file.metadata).await
        {
            match error.public_code() {
                // The whole file is here already, so its copy stays.
                PublicErrorCode::NotFound => {}
                PublicErrorCode::Conflict => skip(TransferSkipReason::ChangedCopy),
                _ => return Err(failed(error)),
            }
        }
        apply_source_modified_time(
            destination_session,
            &file.staging,
            &file.metadata,
            *preserve_mtime,
        )
        .await
        .map_err(failed)?;
        destination_session
            .set_permissions(&file.staging, file.metadata.permissions)
            .await
            .map_err(failed)
    };
    await_unless_cancelled(&context.cancellation, copy)
        .await
        .unwrap_or_else(|| {
            Err(Box::new(cancelled(
                None,
                Some((*public_destination).clone()),
            )))
        })
}

#[async_trait::async_trait]
impl TransferBackend for SftpTransferBackend {
    fn supports(&self, request: &TransferRequest) -> bool {
        let local_or_remote = |endpoint: &FileEndpoint| {
            matches!(
                endpoint,
                FileEndpoint::Local { .. } | FileEndpoint::Remote { .. }
            )
        };
        local_or_remote(&request.source) && local_or_remote(&request.destination)
    }

    fn uses_sftp_policy(&self, request: &TransferRequest) -> bool {
        self.supports(request)
            && (matches!(request.source, FileEndpoint::Remote { .. })
                || matches!(request.destination, FileEndpoint::Remote { .. }))
    }

    async fn inspect_recovery(
        &self,
        record: &TransferRecoveryRecord,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> AppResult<TransferRecoveryInspection> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Checking the transfer recovery was cancelled"));
        }
        let Some((destination, expected_sha256, expected_size)) = recovery_file_evidence(record)
        else {
            return Ok(TransferRecoveryInspection::Insufficient);
        };
        if !self.supports(&record.request) {
            return Ok(TransferRecoveryInspection::Insufficient);
        }

        let mut config = SftpClientConfig::default();
        if let Some(timeout) = record.request.idle_timeout_seconds {
            config.request_timeout_secs = u64::from(timeout);
        }
        let session =
            EndpointSession::open(&self.files, destination, &cancellation, config).await?;
        let inspection = inspect_recovery_destination(
            &session,
            destination,
            expected_size,
            expected_sha256,
            &cancellation,
        )
        .await;
        let cleanup = session
            .close_until(Instant::now() + Duration::from_secs(5))
            .await;
        match (inspection, cleanup) {
            (Ok(inspection), Ok(())) => Ok(inspection),
            (Err(error), Ok(())) => Err(error),
            (Ok(_), Err(error)) => Err(error),
            (Err(error), Err(cleanup_error)) => {
                tracing::warn!(
                    inspection_error_code = error.public_code().as_str(),
                    error_code = cleanup_error.public_code().as_str(),
                    "After the failed recovery check, closing the SFTP endpoint is still up to the connection service"
                );
                Err(cleanup_error)
            }
        }
    }

    async fn execute(
        &self,
        context: TransferExecutionContext,
    ) -> Result<TransferExecutionResult, TransferExecutionError> {
        let requires_sftp_policy = matches!(context.request.source, FileEndpoint::Remote { .. })
            || matches!(context.request.destination, FileEndpoint::Remote { .. });
        let policy = context.sftp_policy;
        if requires_sftp_policy && policy.is_none() {
            return Err(transfer_error(
                AppError::infrastructure("The SFTP transfer has no policy snapshot from when it was queued"),
                context.resume_from.clone(),
                context.actual_destination.clone(),
            ));
        }
        let request_idle_timeout = context.request.idle_timeout_seconds;
        let source_config = policy
            .map(|snapshot| sftp_client_config(snapshot, request_idle_timeout))
            .unwrap_or_default();
        let source_session = EndpointSession::open(
            &self.files,
            &context.request.source,
            &context.cancellation,
            source_config,
        )
        .await
        .map_err(|error| {
            transfer_error(
                error,
                context.resume_from.clone(),
                context.actual_destination.clone(),
            )
        })?;
        let destination_config = policy
            .map(|snapshot| sftp_client_config(snapshot, request_idle_timeout))
            .unwrap_or_default();
        let destination_session = match EndpointSession::open(
            &self.files,
            &context.request.destination,
            &context.cancellation,
            destination_config,
        )
        .await
        {
            Ok(session) => session,
            Err(error) => {
                let deadline = context
                    .shutdown_deadline()
                    .unwrap_or_else(|| Instant::now() + Duration::from_secs(5));
                let source_close = source_session.close_until(deadline).await;
                let failure = transfer_error(
                    error,
                    context.resume_from.clone(),
                    context.actual_destination.clone(),
                );
                if let Err(close_error) = source_close {
                    tracing::error!(
                        error_code = close_error.public_code().as_str(),
                        "Opening the target endpoint failed and closing the source connection was not confirmed"
                    );
                    let cleanup = pending_cleanup_for_sessions(&[&source_session])
                        .unwrap_or(TransferCleanupState::Released);
                    return Err(with_pending_cleanup(failure, cleanup));
                }
                return Err(failure);
            }
        };
        let staging = StagingCleanupTracker::default();
        let outcome = self
            .execute_with_sessions(&context, &source_session, &destination_session, &staging)
            .await
            .map_err(|error| *error);
        preserve_staging_for_outcome(&staging, &outcome);
        let artifacts = staging
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let deadline = context
            .shutdown_deadline()
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(5));
        let cleanup_owner = Arc::new(SftpTransferCleanup {
            sessions: vec![source_session.clone(), destination_session.clone()],
            staging: staging.clone(),
        });
        let recovery_ownerships = staging.recovery_ownerships();
        let cleanup_result = cleanup_owner.cleanup_until(deadline).await;
        staging
            .release_cleaned_recovery_ownerships(&context.progress, &recovery_ownerships, deadline)
            .await;
        let outcome = if cleanup_result.is_ok() {
            outcome
        } else {
            let cleanup = TransferCleanupState::pending(cleanup_owner.clone());
            match outcome {
                Ok(result) => match context
                    .progress
                    .retain_cleanup_owner(cleanup_owner.clone())
                    .await
                {
                    Ok(()) => Ok(result),
                    Err(_) => Err(TransferExecutionError::Failed(
                        TransferExecutionFailure::new(
                            TransferFailureKind::Internal,
                            false,
                            false,
                            None,
                            Some(result.actual_destination),
                            cleanup,
                        ),
                    )),
                },
                Err(outcome) => Err(with_pending_cleanup(outcome, cleanup)),
            }
        };
        let retained = match &outcome {
            Err(TransferExecutionError::Cancelled { checkpoint, .. }) => checkpoint.as_ref(),
            Err(TransferExecutionError::Failed(failure)) if failure.resumable() => {
                failure.checkpoint()
            }
            _ => None,
        };
        self.resume_hashes
            .finish_attempt(&artifacts, context.resume_from.as_ref(), retained);
        outcome
    }
}

fn validate_transfer_source(
    kind: TransferKind,
    source: &ObjectMetadata,
    follow_source_symlinks: bool,
) -> AppResult<()> {
    match (kind, source.kind) {
        (TransferKind::File, FileEntryKind::File)
        | (TransferKind::Directory, FileEntryKind::Directory) => Ok(()),
        (_, FileEntryKind::Symlink) if follow_source_symlinks => Ok(()),
        (_, FileEntryKind::Symlink) => Err(AppError::unsupported("Transfers do not follow symbolic links")),
        _ => Err(AppError::conflict("The transfer source type does not match the request")),
    }
}

fn validate_destination(
    kind: TransferKind,
    destination: Option<&ObjectMetadata>,
    policy: ConflictPolicy,
) -> AppResult<()> {
    let Some(destination) = destination else {
        return Ok(());
    };
    if policy != ConflictPolicy::Overwrite && policy != ConflictPolicy::Skip {
        return Ok(());
    }
    let valid = matches!(
        (kind, destination.kind),
        (TransferKind::File, FileEntryKind::File)
            | (TransferKind::Directory, FileEntryKind::Directory)
    );
    if valid {
        Ok(())
    } else {
        Err(AppError::conflict("The transfer target type does not match the source type"))
    }
}

async fn choose_destination(
    session: &EndpointSession,
    requested: &FileEndpoint,
    policy: ConflictPolicy,
) -> AppResult<FileEndpoint> {
    let Some(_) = session.metadata(requested).await? else {
        return Ok(requested.clone());
    };
    match policy {
        ConflictPolicy::Skip | ConflictPolicy::Overwrite => Ok(requested.clone()),
        ConflictPolicy::Rename => {
            let name = endpoint_name(requested)?;
            let parent = endpoint_parent(requested)?;
            let (stem, extension) = split_extension(&name);
            for index in 1..=10_000_u32 {
                let suffix = if extension.is_empty() {
                    format!("{stem} ({index})")
                } else {
                    format!("{stem} ({index}).{extension}")
                };
                let candidate = sibling_child(&parent, &suffix)?;
                if session.metadata(&candidate).await?.is_none() {
                    return Ok(candidate);
                }
            }
            Err(AppError::conflict("No stable new name could be chosen for the transfer target"))
        }
    }
}

async fn validate_staging_checkpoint(
    session: &EndpointSession,
    checkpoint: &TransferCheckpoint,
    destination: &FileEndpoint,
    context: &TransferExecutionContext,
) -> CompactTransferResult<ObjectMetadata> {
    let staging = &checkpoint.staging_destination;
    if !staging.same_filesystem(destination)
        || !same_parent_directory(staging, destination)
        || staging.same_object(destination)
        || checkpoint.actual_destination != *destination
        || checkpoint.staging_owner.as_str()
            != context
                .resume_from
                .as_ref()
                .map(|item| item.staging_owner.as_str())
                .unwrap_or("")
        || !checkpoint_owner_matches(staging, &checkpoint.staging_owner)
        || !valid_staging_token(&checkpoint.staging_token)
    {
        return Err(Box::new(transfer_error(
            AppError::conflict("The transfer checkpoint is not bound to the current target"),
            None,
            Some(destination.clone()),
        )));
    }
    let artifact = StagingArtifact::new(
        staging.clone(),
        checkpoint.staging_owner.clone(),
        checkpoint.staging_token.clone(),
        StagingKind::File,
    )
    .map_err(|error| transfer_error(error, None, Some(destination.clone())))?;
    session
        .verify_staging_marker(&artifact)
        .await
        .map_err(|error| {
            Box::new(verification_error(
                error,
                context.resume_from.clone(),
                destination,
            ))
        })?;
    let metadata = session
        .metadata(staging)
        .await
        .map_err(|error| {
            Box::new(verification_error(
                error,
                context.resume_from.clone(),
                destination,
            ))
        })?
        .ok_or_else(|| {
            transfer_error(
                AppError::conflict("The trusted transfer staging file no longer exists"),
                None,
                Some(destination.clone()),
            )
        })?;
    if metadata.kind != FileEntryKind::File || metadata.size < checkpoint.confirmed_bytes {
        return Err(Box::new(transfer_error(
            AppError::conflict("The trusted transfer staging file type or length is invalid"),
            None,
            Some(destination.clone()),
        )));
    }
    Ok(metadata)
}

async fn make_checkpoint_staging_accessible(
    session: &EndpointSession,
    staging: &FileEndpoint,
    permissions: Option<u32>,
) -> AppResult<()> {
    if let Some(mode) = permissions
        && mode & 0o600 != 0o600
    {
        session.set_permissions(staging, Some(mode | 0o600)).await?;
    }
    Ok(())
}

fn file_staging_permissions(
    source_permissions: Option<u32>,
    existing_destination: Option<&ObjectMetadata>,
) -> AppResult<Option<u32>> {
    match existing_destination {
        Some(metadata) if metadata.kind != FileEntryKind::File => {
            Err(AppError::conflict("The overwrite target is no longer a regular file"))
        }
        Some(metadata) => metadata
            .permissions
            .map(Some)
            .ok_or_else(|| AppError::unsupported("The existing target provided no permissions; it cannot be overwritten while keeping them")),
        None => Ok(source_permissions),
    }
}

async fn await_unless_cancelled<T>(
    cancellation: &CancellationToken,
    operation: impl Future<Output = T>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => None,
        result = operation => Some(result),
    }
}

fn verification_error(
    error: AppError,
    checkpoint: Option<TransferCheckpoint>,
    destination: &FileEndpoint,
) -> TransferExecutionError {
    let checkpoint = match error.public_code() {
        PublicErrorCode::Cancelled | PublicErrorCode::Timeout | PublicErrorCode::Infrastructure => {
            checkpoint
        }
        _ => None,
    };
    transfer_error(error, checkpoint, Some(destination.clone()))
}

fn expired_checkpoint(destination: FileEndpoint) -> TransferExecutionError {
    TransferExecutionError::Failed(
        TransferExecutionFailure::new(
            TransferFailureKind::Internal,
            true,
            false,
            None,
            Some(destination),
            TransferCleanupState::Released,
        )
        .with_safe_message("The resume state expired; retry the transfer"),
    )
}

async fn confirm_source_revision(
    session: &EndpointSession,
    source: &FileEndpoint,
    initial: &ObjectMetadata,
) -> AppResult<()> {
    let current = session
        .metadata(source)
        .await?
        .ok_or_else(|| AppError::not_found("The transfer source disappeared before the commit"))?;
    // A file that only grew, such as a log, was copied up to its size from the start.
    let grew = current.kind == FileEntryKind::File && current.size > initial.size;
    if !grew
        && (current.kind != FileEntryKind::File || current.revision() != initial.revision())
    {
        return Err(AppError::conflict("The transfer source attributes changed before the commit"));
    }
    Ok(())
}

fn recovery_file_evidence(record: &TransferRecoveryRecord) -> Option<(&FileEndpoint, &str, u64)> {
    if record.archived || !record.commit_unknown || record.request.kind != TransferKind::File {
        return None;
    }
    let checkpoint = record.checkpoint.as_ref()?;
    let expected_sha256 = checkpoint.source_revision.content_digest.as_deref()?;
    if !checkpoint_owner_matches(&checkpoint.staging_destination, &checkpoint.staging_owner)
        || !valid_staging_token(&checkpoint.staging_token)
        || checkpoint.confirmed_bytes != checkpoint.source_revision.size
        || expected_sha256.len() != 64
        || !expected_sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
        || !checkpoint
            .confirmed_prefix_sha256
            .eq_ignore_ascii_case(expected_sha256)
    {
        return None;
    }
    let destination = record.actual_destination.as_ref()?;
    let same_staging_parent = match (
        endpoint_parent(&checkpoint.staging_destination),
        endpoint_parent(destination),
    ) {
        (Ok(staging_parent), Ok(destination_parent)) => staging_parent == destination_parent,
        _ => false,
    };
    let same_requested_parent = match (
        endpoint_parent(&record.request.destination),
        endpoint_parent(destination),
    ) {
        (Ok(requested_parent), Ok(actual_parent)) => requested_parent == actual_parent,
        _ => false,
    };
    if &checkpoint.actual_destination != destination
        || !checkpoint.staging_destination.same_filesystem(destination)
        || checkpoint.staging_destination.same_object(destination)
        || !record.request.destination.same_filesystem(destination)
        || !same_staging_parent
        || !same_requested_parent
        || !matches!(
            destination,
            FileEndpoint::Local { .. } | FileEndpoint::Remote { .. }
        )
    {
        return None;
    }
    Some((
        destination,
        expected_sha256,
        checkpoint.source_revision.size,
    ))
}

async fn inspect_recovery_destination(
    session: &EndpointSession,
    destination: &FileEndpoint,
    expected_size: u64,
    expected_sha256: &str,
    cancellation: &tokio_util::sync::CancellationToken,
) -> AppResult<TransferRecoveryInspection> {
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("Checking the transfer recovery was cancelled"));
    }
    let Some(before) = session.metadata(destination).await? else {
        return Ok(TransferRecoveryInspection::DestinationMissing);
    };
    if before.kind != FileEntryKind::File || before.size != expected_size {
        return Ok(TransferRecoveryInspection::DestinationDiffers);
    }
    let mut reader = match session.open_reader(destination, 0, expected_size).await {
        Ok(reader) => reader,
        Err(error) => {
            if cancellation.is_cancelled() {
                return Err(AppError::cancelled("Checking the transfer recovery was cancelled"));
            }
            return if session.metadata(destination).await?.is_none() {
                Ok(TransferRecoveryInspection::DestinationMissing)
            } else {
                Err(error)
            };
        }
    };
    let Some(opened) = session.metadata(destination).await? else {
        return Ok(TransferRecoveryInspection::DestinationMissing);
    };
    if opened.kind != FileEntryKind::File || opened.revision() != before.revision() {
        return Ok(TransferRecoveryInspection::DestinationDiffers);
    }
    let mut hasher = Sha256::new();
    loop {
        let part = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                return Err(AppError::cancelled("Checking the transfer recovery was cancelled"));
            }
            part = reader.next_part() => part.map_err(|error| map_endpoint_io_error(destination, error))?,
        };
        if part.is_empty() {
            break;
        }
        hasher.update(&part);
    }
    drop(reader);
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("Checking the transfer recovery was cancelled"));
    }
    let Some(after) = session.metadata(destination).await? else {
        return Ok(TransferRecoveryInspection::DestinationMissing);
    };
    if after.kind != FileEntryKind::File || after.revision() != before.revision() {
        return Ok(TransferRecoveryInspection::DestinationDiffers);
    }
    let observed_sha256 = sha256_hex(hasher.finalize().as_slice());
    if observed_sha256.eq_ignore_ascii_case(expected_sha256) {
        Ok(TransferRecoveryInspection::DestinationMatches)
    } else {
        Ok(TransferRecoveryInspection::DestinationDiffers)
    }
}

async fn apply_staging_directory_modes(
    session: &EndpointSession,
    postorder: &[FileEndpoint],
    root: &FileEndpoint,
    source_modes: &HashMap<FileEndpoint, Option<u32>>,
    source_mtimes: &HashMap<FileEndpoint, Option<u64>>,
    preserve_mtime: bool,
) -> AppResult<Option<u32>> {
    let mut deferred_root_mode = None;
    for directory in postorder {
        let mode = source_modes
            .get(directory)
            .copied()
            .ok_or_else(|| AppError::conflict("The directory permission snapshot lacks a staging directory that was walked"))?;
        if preserve_mtime {
            let modified_seconds = source_mtimes
                .get(directory)
                .copied()
                .flatten()
                .ok_or_else(|| AppError::unsupported("The source directory provided no modification time to keep"))?;
            session
                .set_modified_time(directory, modified_seconds)
                .await?;
        }
        if directory == root {
            deferred_root_mode = mode;
            continue;
        }
        session.set_permissions(directory, mode).await?;
    }
    Ok(deferred_root_mode)
}

async fn restore_staging_directory_modes(
    session: &EndpointSession,
    postorder: &[FileEndpoint],
) -> AppResult<()> {
    let mut first_error = None;
    for directory in postorder.iter().rev() {
        if let Err(error) = session.set_permissions(directory, Some(0o700)).await {
            if first_error.is_none() {
                first_error = Some(error);
            } else {
                tracing::warn!(
                    error_code = error.public_code().as_str(),
                    "Another permission restore of the directory staging still waits for a retry"
                );
            }
        }
    }
    match first_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn sibling_child(parent: &FileEndpoint, name: &str) -> AppResult<FileEndpoint> {
    if matches!(parent, FileEndpoint::Container { .. }) {
        return Err(AppError::unsupported("SFTP transfers do not accept container endpoints"));
    }
    parent
        .join_name(name)
        .map_err(|_| AppError::invalid("The file name cannot be saved safely on the target file system; rename it and try again"))
}

fn create_staging_sibling(
    destination: &FileEndpoint,
    owner: &TransferId,
) -> AppResult<FileEndpoint> {
    endpoint_name(destination)?;
    let owner = safe_owner(owner.as_str());
    let staging_name = format!(
        "{TEMPORARY_PREFIX}transfer-{owner}-{}.partial",
        Uuid::new_v4().simple()
    );
    let parent = endpoint_parent(destination)?;
    sibling_child(&parent, &staging_name)
}

fn temporary_sibling(destination: &FileEndpoint) -> AppResult<FileEndpoint> {
    endpoint_name(destination)?;
    let staging_name = format!("{TEMPORARY_PREFIX}file-{}.partial", Uuid::new_v4().simple());
    sibling_child(&endpoint_parent(destination)?, &staging_name)
}

fn staging_marker_sibling(endpoint: &FileEndpoint, token: &str) -> AppResult<FileEndpoint> {
    if !valid_staging_token(token) {
        return Err(AppError::invalid("The staging token format is invalid"));
    }
    let prefix = if endpoint_name(endpoint)?.starts_with(OLD_TEMPORARY_PREFIX) {
        OLD_TEMPORARY_PREFIX
    } else {
        TEMPORARY_PREFIX
    };
    sibling_child(
        &endpoint_parent(endpoint)?,
        &format!("{prefix}owner-{token}.marker"),
    )
}

fn valid_staging_token(token: &str) -> bool {
    token.len() == 32
        && token
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn checkpoint_owner_matches(staging: &FileEndpoint, owner: &TransferId) -> bool {
    let prefix = format!("transfer-{}-", safe_owner(owner.as_str()));
    endpoint_name(staging).is_ok_and(|name| {
        strip_temporary_prefix(&name)
            .and_then(|name| name.strip_prefix(&prefix))
            .and_then(|nonce| nonce.strip_suffix(".partial"))
            .is_some_and(valid_staging_token)
    })
}

fn endpoint_name(endpoint: &FileEndpoint) -> AppResult<String> {
    match endpoint {
        FileEndpoint::Local { path } => path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .ok_or_else(|| AppError::invalid("The file path has no name that can be represented")),
        FileEndpoint::Remote { path, .. } => path
            .as_str()
            .rsplit('/')
            .next()
            .filter(|name| !name.is_empty() && *name != ".")
            .map(str::to_owned)
            .ok_or_else(|| AppError::invalid("The remote file path has no name")),
        FileEndpoint::Container { .. } => Err(AppError::unsupported("SFTP transfers do not accept container endpoints")),
    }
}

fn endpoint_parent(endpoint: &FileEndpoint) -> AppResult<FileEndpoint> {
    match endpoint {
        FileEndpoint::Local { path } => path
            .parent()
            .map(|parent| FileEndpoint::Local {
                path: parent.to_path_buf(),
            })
            .ok_or_else(|| AppError::invalid("The local target has no usable parent directory")),
        FileEndpoint::Remote { host_id, path } => path
            .parent()
            .map(|parent| FileEndpoint::Remote {
                host_id: host_id.clone(),
                path: parent,
            })
            .ok_or_else(|| AppError::invalid("The remote target has no usable parent directory")),
        FileEndpoint::Container { .. } => Err(AppError::unsupported("SFTP transfers do not accept container endpoints")),
    }
}

fn endpoint_path_is_within(root: &FileEndpoint, candidate: &FileEndpoint) -> bool {
    match (root, candidate) {
        (FileEndpoint::Local { path: root }, FileEndpoint::Local { path: candidate }) => {
            candidate == root || candidate.starts_with(root)
        }
        (
            FileEndpoint::Remote {
                host_id: root_host,
                path: root,
            },
            FileEndpoint::Remote {
                host_id: candidate_host,
                path: candidate,
            },
        ) if root_host == candidate_host => {
            let root = root.as_str().trim_end_matches('/');
            let candidate = candidate.as_str();
            candidate == root
                || if root.is_empty() {
                    candidate.starts_with('/')
                } else {
                    candidate
                        .strip_prefix(root)
                        .is_some_and(|suffix| suffix.starts_with('/'))
                }
        }
        _ => false,
    }
}

async fn ensure_directory_destination_outside_source(
    source_session: &EndpointSession,
    destination_session: &EndpointSession,
    source_root: &FileEndpoint,
    destination: &FileEndpoint,
) -> AppResult<()> {
    if !source_root.same_filesystem(destination) {
        return Ok(());
    }

    let canonical_source_root = source_session.canonicalize_source(source_root).await?;
    let destination_parent = endpoint_parent(destination)?;
    let canonical_destination_parent = destination_session
        .canonicalize_source(&destination_parent)
        .await?;
    let canonical_destination =
        sibling_child(&canonical_destination_parent, &endpoint_name(destination)?)?;
    if canonical_source_root.same_filesystem(&canonical_destination)
        && endpoint_path_is_within(&canonical_source_root, &canonical_destination)
    {
        return Err(AppError::invalid("A directory cannot be copied into itself or its subdirectory"));
    }
    Ok(())
}

async fn resolve_source_object(
    session: &EndpointSession,
    source: &FileEndpoint,
    follow_symlinks: bool,
    allowed_root: Option<&FileEndpoint>,
) -> AppResult<(FileEndpoint, ObjectMetadata)> {
    let original = session
        .metadata(source)
        .await?
        .ok_or_else(|| AppError::not_found("The transfer source does not exist"))?;
    if original.kind == FileEntryKind::Symlink && !follow_symlinks {
        return Err(AppError::unsupported(
            "The source path is a symbolic link; the current transfer policy does not follow it",
        ));
    }
    let resolved = if follow_symlinks {
        session.canonicalize_source(source).await?
    } else {
        source.clone()
    };
    let metadata = if follow_symlinks {
        session
            .metadata(&resolved)
            .await?
            .ok_or_else(|| AppError::not_found("The symbolic link target does not exist"))?
    } else {
        original
    };
    if metadata.kind == FileEntryKind::Symlink {
        return Err(AppError::conflict("The canonical source path still points to a symbolic link; recursive resolving was refused"));
    }
    if let Some(root) = allowed_root
        && !endpoint_path_is_within(root, &resolved)
    {
        return Err(AppError::unsupported("The symbolic link target is outside the chosen source directory"));
    }
    Ok((resolved, metadata))
}

async fn source_file_scope(
    session: &EndpointSession,
    source: &FileEndpoint,
    follow_symlinks: bool,
) -> AppResult<Option<FileEndpoint>> {
    if !follow_symlinks {
        return Ok(None);
    }
    session
        .canonicalize_source(&endpoint_parent(source)?)
        .await
        .map(Some)
}

async fn apply_source_modified_time(
    session: &EndpointSession,
    destination: &FileEndpoint,
    source_metadata: &ObjectMetadata,
    preserve: bool,
) -> AppResult<()> {
    if !preserve {
        return Ok(());
    }
    let seconds = source_metadata
        .modified_seconds
        .ok_or_else(|| AppError::unsupported("The source file system provided no modification time to keep"))?;
    session.set_modified_time(destination, seconds).await
}

fn register_source_directory(
    visited: &mut HashSet<FileEndpoint>,
    directory: &FileEndpoint,
    depth: usize,
) -> AppResult<()> {
    if depth > MAX_SOURCE_DIRECTORY_DEPTH {
        return Err(AppError::unsupported("The directory transfer exceeds the maximum source depth"));
    }
    if !visited.insert(directory.clone()) {
        return Err(AppError::conflict("The source directory contains circular or duplicate symbolic link targets"));
    }
    Ok(())
}

fn is_same_or_descendant(source: &FileEndpoint, destination: &FileEndpoint) -> bool {
    match (source, destination) {
        (FileEndpoint::Local { path: source }, FileEndpoint::Local { path: destination }) => {
            let source = normalize_local_path(source);
            let destination = normalize_local_path(destination);
            local_path_starts_with(&destination, &source)
        }
        (
            FileEndpoint::Remote { path: source, .. },
            FileEndpoint::Remote {
                path: destination, ..
            },
        ) => {
            let source = source.as_str().trim_end_matches('/');
            let destination = destination.as_str().trim_end_matches('/');
            destination == source
                || destination
                    .strip_prefix(source)
                    .is_some_and(|suffix| suffix.starts_with('/'))
        }
        _ => false,
    }
}

async fn local_destination_resolves_within_source(
    source: &Path,
    destination: &Path,
    cancellation: &tokio_util::sync::CancellationToken,
) -> AppResult<bool> {
    let canonical_source = canonical_local_path_for_containment(source, cancellation).await?;
    let canonical_destination =
        canonical_local_path_for_containment(destination, cancellation).await?;
    Ok(local_path_starts_with(
        &canonical_destination,
        &canonical_source,
    ))
}

async fn canonical_local_path_for_containment(
    path: &Path,
    cancellation: &tokio_util::sync::CancellationToken,
) -> AppResult<PathBuf> {
    let mut probe = absolute_path(path)?;
    let mut missing_tail = Vec::new();
    loop {
        let canonicalized = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                return Err(AppError::cancelled("Checking the directory target path was cancelled"));
            }
            result = tokio::fs::canonicalize(&probe) => result,
        };
        match canonicalized {
            Ok(mut canonical) => {
                for component in missing_tail.iter().rev() {
                    canonical.push(component);
                }
                if cancellation.is_cancelled() {
                    return Err(AppError::cancelled("Checking the directory target path was cancelled"));
                }
                return Ok(canonical);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let entry = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => {
                        return Err(AppError::cancelled("Checking the directory target path was cancelled"));
                    }
                    result = tokio::fs::symlink_metadata(&probe) => result,
                };
                match entry {
                    Ok(_) => return Err(AppError::invalid("The directory target contains a link that cannot be resolved")),
                    Err(metadata_error) if metadata_error.kind() == io::ErrorKind::NotFound => {}
                    Err(metadata_error) => return Err(map_io_error(metadata_error)),
                }

                let Some(name) = probe.file_name() else {
                    return Err(map_io_error(error));
                };
                if name == "." || name == ".." {
                    return Err(AppError::invalid("The directory target path contains a parent segment that cannot be resolved safely"));
                }
                missing_tail.push(name.to_os_string());
                let Some(parent) = probe.parent() else {
                    return Err(map_io_error(error));
                };
                probe = parent.to_path_buf();
            }
            Err(error) => return Err(map_io_error(error)),
        }
    }
}

fn normalize_local_path(path: &Path) -> PathBuf {
    use std::path::Component;

    let mut normalized = PathBuf::new();
    let rooted = path.has_root();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                normalized.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized.file_name().is_some() {
                    normalized.pop();
                } else if !rooted {
                    normalized.push("..");
                }
            }
        }
    }
    normalized
}

fn local_path_starts_with(candidate: &Path, parent: &Path) -> bool {
    #[cfg(windows)]
    {
        let candidate = candidate.to_string_lossy().to_lowercase();
        let parent = parent.to_string_lossy().to_lowercase();
        candidate == parent
            || candidate
                .strip_prefix(&parent)
                .is_some_and(|suffix| suffix.starts_with('\\') || suffix.starts_with('/'))
    }
    #[cfg(not(windows))]
    {
        candidate.starts_with(parent)
    }
}

fn same_parent_directory(left: &FileEndpoint, right: &FileEndpoint) -> bool {
    match (left, right) {
        (FileEndpoint::Local { path: left }, FileEndpoint::Local { path: right }) => {
            left.parent() == right.parent()
        }
        (
            FileEndpoint::Remote {
                host_id: left_host,
                path: left,
            },
            FileEndpoint::Remote {
                host_id: right_host,
                path: right,
            },
        ) => left_host == right_host && left.parent() == right.parent(),
        _ => false,
    }
}

fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(index) if index > 0 => (&name[..index], &name[index + 1..]),
        _ => (name, ""),
    }
}

fn safe_owner(owner: &str) -> String {
    owner
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

fn absolute_path(path: &Path) -> AppResult<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|current| current.join(path))
            .map_err(map_io_error)
    }
}

fn pending_cleanup_for_sessions(sessions: &[&EndpointSession]) -> Option<TransferCleanupState> {
    let retained = sessions
        .iter()
        .filter(|session| session.has_remote_resources())
        .map(|session| (*session).clone())
        .collect::<Vec<_>>();
    (!retained.is_empty()).then(|| {
        TransferCleanupState::pending(Arc::new(SftpTransferCleanup {
            sessions: retained,
            staging: StagingCleanupTracker::default(),
        }))
    })
}

fn preserve_staging_for_outcome(
    staging: &StagingCleanupTracker,
    outcome: &Result<TransferExecutionResult, TransferExecutionError>,
) {
    match outcome {
        Ok(_) => {}
        Err(TransferExecutionError::Cancelled {
            checkpoint: Some(checkpoint),
            ..
        }) => staging.preserve_checkpoint(checkpoint),
        Err(TransferExecutionError::Cancelled {
            checkpoint: None, ..
        }) => {}
        Err(TransferExecutionError::Failed(failure))
            if failure.kind() == TransferFailureKind::CommitUnknown =>
        {
            staging.preserve_all();
        }
        Err(TransferExecutionError::Failed(failure)) if failure.resumable() => {
            if let Some(checkpoint) = failure.checkpoint() {
                staging.preserve_checkpoint(checkpoint);
            }
        }
        Err(TransferExecutionError::Failed(_)) => {}
    }
}

fn with_pending_cleanup(
    error: TransferExecutionError,
    cleanup: TransferCleanupState,
) -> TransferExecutionError {
    let failure = match error {
        TransferExecutionError::Failed(failure) => TransferExecutionFailure::new(
            failure.kind(),
            failure.retryable(),
            failure.resumable(),
            failure.checkpoint().cloned(),
            failure.actual_destination().cloned(),
            cleanup,
        )
        .with_safe_message(failure.safe_message()),
        TransferExecutionError::Cancelled {
            checkpoint,
            actual_destination,
        } => {
            let resumable = checkpoint.is_some();
            TransferExecutionFailure::new(
                TransferFailureKind::Internal,
                true,
                resumable,
                checkpoint,
                actual_destination,
                cleanup,
            )
            .with_safe_message("Transfer cancelled")
        }
    };
    TransferExecutionError::Failed(failure)
}

fn transfer_error(
    error: AppError,
    checkpoint: Option<TransferCheckpoint>,
    actual_destination: Option<FileEndpoint>,
) -> TransferExecutionError {
    if error.public_code() == PublicErrorCode::Cancelled {
        return cancelled(checkpoint, actual_destination);
    }
    let safe_message = error.public_message();
    let kind = match error.public_code() {
        PublicErrorCode::Conflict => TransferFailureKind::Conflict,
        PublicErrorCode::Unsupported | PublicErrorCode::CapabilityNotSupported => {
            TransferFailureKind::Unsupported
        }
        PublicErrorCode::Invalid | PublicErrorCode::NotFound => TransferFailureKind::InvalidSource,
        PublicErrorCode::Timeout => TransferFailureKind::IdleTimeout,
        PublicErrorCode::Infrastructure | PublicErrorCode::AuthenticationFailed => {
            TransferFailureKind::Connection
        }
        _ => TransferFailureKind::Internal,
    };
    let retryable = matches!(
        kind,
        TransferFailureKind::Connection | TransferFailureKind::IdleTimeout
    ) || checkpoint.is_some();
    TransferExecutionError::Failed(
        TransferExecutionFailure::new(
            kind,
            retryable,
            checkpoint.is_some(),
            checkpoint,
            actual_destination,
            TransferCleanupState::Released,
        )
        .with_safe_message(safe_message),
    )
}

fn map_atomic_commit(error: AtomicCommitError) -> CommitFailure {
    match error {
        AtomicCommitError::NotCommitted(error) => CommitFailure::Known(map_io_error(error)),
        AtomicCommitError::CommitUnknown(error) => CommitFailure::Unknown(
            AppError::outcome_unknown_with_source("The result of the local file commit is unknown", error),
        ),
    }
}

fn map_directory_rename_error(error: SftpError) -> CommitFailure {
    match error {
        SftpError::Status(status) => {
            CommitFailure::Known(super::sftp::map_sftp_error(SftpError::Status(status)))
        }
        error => CommitFailure::Unknown(AppError::outcome_unknown_with_source(
            "The result of the SFTP directory commit is unknown",
            error,
        )),
    }
}

fn unknown_commit(
    error: AppError,
    actual_destination: Option<FileEndpoint>,
) -> TransferExecutionError {
    let failure = TransferExecutionFailure::new(
        TransferFailureKind::CommitUnknown,
        false,
        false,
        None,
        actual_destination,
        TransferCleanupState::Released,
    );
    tracing::warn!(
        error_code = error.public_code().as_str(),
        "The result of the transfer commit is unknown"
    );
    TransferExecutionError::Failed(failure)
}

fn cancelled(
    checkpoint: Option<TransferCheckpoint>,
    actual_destination: Option<FileEndpoint>,
) -> TransferExecutionError {
    TransferExecutionError::Cancelled {
        checkpoint,
        actual_destination,
    }
}

fn local_kind(metadata: &std::fs::Metadata) -> FileEntryKind {
    let kind = metadata.file_type();
    if kind.is_symlink() {
        FileEntryKind::Symlink
    } else if kind.is_dir() {
        FileEntryKind::Directory
    } else if kind.is_file() {
        FileEntryKind::File
    } else {
        FileEntryKind::Other
    }
}

fn remote_kind(kind: FileType) -> FileEntryKind {
    match kind {
        FileType::File => FileEntryKind::File,
        FileType::Dir => FileEntryKind::Directory,
        FileType::Symlink => FileEntryKind::Symlink,
        FileType::Other => FileEntryKind::Other,
    }
}

fn local_permissions(metadata: &std::fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Some(metadata.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let readonly = metadata.permissions().readonly();
        Some(if metadata.is_dir() {
            if readonly { 0o555 } else { 0o755 }
        } else if readonly {
            0o444
        } else {
            0o644
        })
    }
}

fn map_io_error(error: io::Error) -> AppError {
    match error.kind() {
        io::ErrorKind::NotFound => AppError::not_found("The local file or directory does not exist"),
        io::ErrorKind::AlreadyExists => AppError::conflict("The local transfer target already exists"),
        io::ErrorKind::PermissionDenied => AppError::conflict("Insufficient permissions for the local file"),
        _ => AppError::infrastructure_with_source("The local file transfer failed", error),
    }
}

fn map_endpoint_io_error(endpoint: &FileEndpoint, error: io::Error) -> AppError {
    match endpoint {
        FileEndpoint::Local { .. } => map_io_error(error),
        FileEndpoint::Remote { .. } => map_remote_stream_error(error),
        FileEndpoint::Container { .. } => {
            AppError::infrastructure_with_source("The container file data stream failed", error)
        }
    }
}

fn map_remote_stream_error(error: io::Error) -> AppError {
    AppError::infrastructure_with_source("The remote SFTP data stream failed", error)
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
#[path = "../../tests/unit/private_transfer.rs"]
mod private_tests;

#[cfg(test)]
#[path = "../../tests/unit/transfer_verification.rs"]
mod verification_tests;
