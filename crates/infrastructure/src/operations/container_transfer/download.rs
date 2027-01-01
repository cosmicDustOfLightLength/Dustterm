//! Copies from a container to this computer.

use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    operations::{CommandStreamEvent, OperationsCommandExecutor},
    transfers::{
        TransferCleanupState, TransferExecutionContext, TransferExecutionError,
        TransferExecutionFailure, TransferExecutionResult, TransferPhase, TransferResourceCleanup,
    },
};
use dustterm_domain::files::{FileEndpoint, TransferFailureKind, TransferKind};
use tokio::{
    sync::{Mutex, mpsc},
    task::JoinHandle,
    time::{Instant, timeout_at},
};

use super::{
    archive::extract_local_archive_into_existing,
    backend::{
        ContainerPostStreamCleanup, ContainerStreamFailure, app_failure, app_failure_with_cleanup,
        close_failed_stream_with_cleanup, open_stream, probe_container, remote_parent_name,
        report_progress, select_local_destination, unknown_commit, validate_remote_source,
        with_cleanup_error,
    },
    local_commit::{LocalCommitError, commit_local_action, plan_local_archive},
    model::{container_endpoint, validate_archive_name},
};

const ARCHIVE_BUFFER_CHUNKS: usize = 8;
const STREAM_SCRIPT: &str = "set -eu; p=$1; parent=$2; name=$3; [ ! -L \"$p\" ] || exit 42; if [ -f \"$p\" ]; then :; elif [ -d \"$p\" ]; then :; else exit 40; fi; tar -c -f - -C \"$parent\" -- \"$name\"";

struct ArchiveReceiveRequest<'a> {
    endpoint: &'a FileEndpoint,
    source_parent: &'a dustterm_domain::files::RemotePath,
    source_name: &'a str,
    staging_root: &'a Path,
    kind: TransferKind,
    destination: &'a FileEndpoint,
    total_bytes: Option<u64>,
}

pub(super) async fn download(
    commands: &dyn OperationsCommandExecutor,
    context: &TransferExecutionContext,
    requested_path: &Path,
) -> Result<TransferExecutionResult, Box<TransferExecutionError>> {
    let source = match &context.request.source {
        endpoint @ FileEndpoint::Container { .. } => endpoint,
        _ => {
            return Err(app_failure(
                AppError::unsupported("The container download source type is invalid"),
                context.actual_destination.clone(),
                false,
            )
            .into());
        }
    };
    let source_target = container_endpoint(source)
        .map_err(|error| app_failure(error, context.actual_destination.clone(), false))?;
    let (source_parent, source_name) = remote_parent_name(source)
        .map_err(|error| app_failure(error, context.actual_destination.clone(), false))?;
    validate_archive_name(&source_name)
        .map_err(|error| app_failure(error, context.actual_destination.clone(), false))?;
    let source_metadata = probe_container(
        commands,
        source,
        source_target.path.as_str(),
        context.cancellation.clone(),
    )
    .await
    .map_err(|error| app_failure(error, context.actual_destination.clone(), true))?;
    let total_bytes = validate_remote_source(source_metadata, context.request.kind)
        .map_err(|error| app_failure(error, context.actual_destination.clone(), false))?;

    let Some(destination) = select_local_destination(
        requested_path,
        context.request.kind,
        context.request.conflict_policy,
        context.actual_destination.as_ref(),
    )
    .map_err(|error| app_failure(error, context.actual_destination.clone(), true))?
    else {
        let endpoint = context.request.destination.clone();
        context
            .progress
            .begin_transfer(total_bytes)
            .await
            .map_err(|error| app_failure(error, Some(endpoint.clone()), false))?;
        return Ok(TransferExecutionResult {
            actual_destination: endpoint,
            total_bytes: Some(0),
            skipped: true,
            unchanged: false,
        });
    };
    let destination_endpoint = FileEndpoint::Local {
        path: logical_local_destination(
            requested_path,
            context.actual_destination.as_ref(),
            &destination,
        )
        .map_err(|error| app_failure(error, context.actual_destination.clone(), false))?,
    };
    context
        .progress
        .begin_transfer(total_bytes)
        .await
        .map_err(|error| app_failure(error, Some(destination_endpoint.clone()), false))?;
    let owner = safe_owner(context.transfer_id.as_str());
    let staging_root = staging_root_for(&destination, &owner)
        .map_err(|error| app_failure(error, Some(destination_endpoint.clone()), false))?;
    fs::create_dir(&staging_root).map_err(|error| {
        app_failure(
            AppError::infrastructure_with_source("Creating the private local transfer staging failed", error),
            Some(destination_endpoint.clone()),
            false,
        )
    })?;
    let transferred_bytes = match receive_archive(
        commands,
        context,
        ArchiveReceiveRequest {
            endpoint: source,
            source_parent: &source_parent,
            source_name: &source_name,
            staging_root: &staging_root,
            kind: context.request.kind,
            destination: &destination_endpoint,
            total_bytes,
        },
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(ContainerStreamFailure { error, cleanup, .. }) => {
            tracing::warn!(
                error_code = error.public_code().as_str(),
                reason = error.public_message(),
                "Downloading the container archive failed"
            );
            if !cleanup.is_released() {
                return Err(app_failure_with_cleanup(
                    error,
                    Some(destination_endpoint),
                    true,
                    cleanup,
                )
                .into());
            }
            return Err(cleanup_staging_failure(
                &staging_root,
                error,
                Some(destination_endpoint),
                true,
            )
            .await
            .into());
        }
    };
    let actions = match plan_local_archive(
        &staging_root,
        &source_name,
        &destination,
        context.request.kind,
        context.request.conflict_policy,
    ) {
        Ok(actions) => actions,
        Err(error) => {
            let failure = map_local_commit_error(error, Some(destination_endpoint.clone()), false);
            return Err(cleanup_staging_transfer_failure(
                &staging_root,
                failure,
                Some(destination_endpoint),
            )
            .await
            .into());
        }
    };
    if actions.is_empty() {
        if context.request.kind != TransferKind::Directory {
            return Err(cleanup_staging_failure(
                &staging_root,
                AppError::infrastructure("The file transfer plan has no target to commit"),
                Some(destination_endpoint),
                false,
            )
            .await
            .into());
        }
        cleanup_staging_before_success(&staging_root, &destination_endpoint).await?;
        context
            .progress
            .finish_no_changes()
            .await
            .map_err(|error| app_failure(error, Some(destination_endpoint.clone()), false))?;
        return Ok(TransferExecutionResult {
            actual_destination: destination_endpoint,
            total_bytes,
            skipped: false,
            unchanged: true,
        });
    }
    for action in &actions {
        if context.cancellation.is_cancelled() {
            return Err(cleanup_staging_failure(
                &staging_root,
                AppError::cancelled("Downloading the container file was cancelled"),
                Some(destination_endpoint),
                false,
            )
            .await
            .into());
        }
        report_progress(
            context,
            transferred_bytes,
            total_bytes,
            &destination_endpoint,
            TransferPhase::Committing,
        );
        if let Err(error) = context
            .progress
            .begin_commit(
                destination_endpoint.clone(),
                transferred_bytes,
                total_bytes,
                None,
            )
            .await
        {
            return Err(cleanup_staging_failure(
                &staging_root,
                error,
                Some(destination_endpoint),
                false,
            )
            .await
            .into());
        }
        let action = action.clone();
        let owner_for_commit = owner.clone();
        let result =
            tokio::task::spawn_blocking(move || commit_local_action(&action, &owner_for_commit))
                .await
                .map_err(|source| {
                    AppError::infrastructure_with_source("The local file commit worker did not exit normally", source)
                });
        let committed_bytes = match result {
            Err(_) => return Err(unknown_commit(Some(destination_endpoint)).into()),
            Ok(Err(error @ LocalCommitError::Unknown(_))) => {
                return Err(
                    map_local_commit_error(error, Some(destination_endpoint), false).into(),
                );
            }
            Ok(Err(LocalCommitError::Known(error))) => {
                return Err(cleanup_staging_failure(
                    &staging_root,
                    AppError::infrastructure_with_source("Committing the local transfer target failed", error),
                    Some(destination_endpoint),
                    false,
                )
                .await
                .into());
            }
            Ok(Ok(bytes)) => bytes,
        };
        if context
            .progress
            .record_committed_entry(committed_bytes)
            .await
            .is_err()
        {
            return Err(unknown_commit(Some(destination_endpoint)).into());
        }
    }
    cleanup_staging_before_success(&staging_root, &destination_endpoint).await?;
    context
        .progress
        .finish_commit()
        .await
        .map_err(|error| app_failure(error, Some(destination_endpoint.clone()), false))?;
    Ok(TransferExecutionResult {
        actual_destination: destination_endpoint,
        total_bytes,
        skipped: false,
        unchanged: false,
    })
}

fn logical_local_destination(
    requested: &Path,
    pinned: Option<&FileEndpoint>,
    resolved: &Path,
) -> AppResult<PathBuf> {
    if let Some(endpoint) = pinned {
        return match endpoint {
            FileEndpoint::Local { path } => Ok(path.clone()),
            _ => Err(AppError::invalid("The pinned local transfer target type is invalid")),
        };
    }
    let name = resolved
        .file_name()
        .ok_or_else(|| AppError::invalid("The local transfer target has no file name"))?;
    if requested.file_name() == Some(name) {
        Ok(requested.to_path_buf())
    } else {
        Ok(requested.with_file_name(name))
    }
}

async fn receive_archive(
    commands: &dyn OperationsCommandExecutor,
    context: &TransferExecutionContext,
    request: ArchiveReceiveRequest<'_>,
) -> Result<u64, ContainerStreamFailure> {
    let ArchiveReceiveRequest {
        endpoint,
        source_parent,
        source_name,
        staging_root,
        kind,
        destination,
        total_bytes,
    } = request;
    let stream = open_stream(
        commands,
        endpoint,
        STREAM_SCRIPT,
        vec![
            endpoint
                .remote_path()
                .ok_or_else(|| {
                    ContainerStreamFailure::released(AppError::invalid("The container source has no remote path"))
                })?
                .as_str()
                .to_owned(),
            source_parent.as_str().to_owned(),
            source_name.to_owned(),
        ],
        context.cancellation.clone(),
    )
    .await
    .map_err(ContainerStreamFailure::released)?;
    let stream = Arc::new(Mutex::new(stream));
    let (sender, receiver) = mpsc::channel(ARCHIVE_BUFFER_CHUNKS);
    let stage = staging_root.to_path_buf();
    let name = source_name.to_owned();
    let cancellation = context.clone();
    let destination = destination.clone();
    let bytes = Arc::new(AtomicU64::new(0));
    let byte_counter = bytes.clone();
    let extraction = tokio::task::spawn_blocking(move || {
        extract_local_archive_into_existing(
            ChannelReader::new(receiver),
            &stage,
            &name,
            kind,
            move |delta| {
                let confirmed = byte_counter
                    .fetch_add(delta, Ordering::Relaxed)
                    .saturating_add(delta);
                report_progress(
                    &cancellation,
                    confirmed,
                    total_bytes,
                    &destination,
                    TransferPhase::Transferring,
                );
            },
        )
    });
    let mut extraction = Some(extraction);
    let mut extraction_result = None;
    let mut sender = Some(sender);
    let mut output_finished = false;
    loop {
        if output_finished && extraction.is_none() {
            break;
        }
        tokio::select! {
            _ = context.cancellation.cancelled() => {
                drop(sender.take());
                let extract_result = join_extractor_if_running(extraction.take()).await;
                let error = with_cleanup_error(
                    AppError::cancelled("Downloading the container file was cancelled"),
                    extract_result,
                );
                return Err(close_failed_stream_with_cleanup(
                    stream.clone(),
                    error,
                    cleanup_deadline(context),
                    Some(Arc::new(LocalStagingCleanup {
                        path: staging_root.to_path_buf(),
                    })),
                ).await);
            }
            event = async { stream.lock().await.next_event().await }, if !output_finished => match event {
                Ok(Some(CommandStreamEvent::Stdout(bytes))) => {
                    if extraction.is_some() {
                        let send_result = match sender.as_ref() {
                            Some(sender) => send_archive_chunk(
                                sender,
                                &mut extraction,
                                bytes,
                                &context.cancellation,
                            ).await,
                            None => Err(AppError::infrastructure("The local tar input channel is unavailable")),
                        };
                        match send_result {
                            Ok(Some(path)) => {
                                extraction_result = Some(path);
                                drop(sender.take());
                            }
                            Ok(None) => {}
                            Err(error) => {
                                drop(sender.take());
                                let extract_result = join_extractor_if_running(extraction.take()).await;
                                let error = with_cleanup_error(error, extract_result);
                                return Err(close_failed_stream_with_cleanup(
                                    stream.clone(),
                                    error,
                                    cleanup_deadline(context),
                                    Some(Arc::new(LocalStagingCleanup {
                                        path: staging_root.to_path_buf(),
                                    })),
                                ).await);
                            }
                        }
                    }
                }
                Ok(Some(CommandStreamEvent::Stderr(_))) => {},
                Ok(None) => {
                    output_finished = true;
                    drop(sender.take());
                }
                Err(error) => {
                    drop(sender.take());
                    let extract_result = join_extractor_if_running(extraction.take()).await;
                    let error = with_cleanup_error(error, extract_result);
                    return Err(close_failed_stream_with_cleanup(
                        stream.clone(),
                        error,
                        cleanup_deadline(context),
                        Some(Arc::new(LocalStagingCleanup {
                            path: staging_root.to_path_buf(),
                        })),
                    ).await);
                }
            },
                result = async {
                    match extraction.as_mut() {
                        Some(extractor) => Some(extractor.await),
                        None => None,
                    }
                }, if extraction.is_some() => {
                extraction = None;
                    match result.map(map_extractor_result) {
                        Some(Ok(path)) => extraction_result = Some(path),
                        Some(Err(error)) => {
                            drop(sender.take());
                            return Err(close_failed_stream_with_cleanup(
                                stream.clone(),
                                error,
                                cleanup_deadline(context),
                                Some(Arc::new(LocalStagingCleanup {
                                    path: staging_root.to_path_buf(),
                                })),
                            ).await);
                        }
                        None => return Err(ContainerStreamFailure::released(AppError::infrastructure("The local tar extraction worker has no completion result"))),
                    }
            },
        }
    }
    let finish_result = {
        let mut guard = stream.lock().await;
        guard.finish().await
    };
    let exit = match finish_result {
        Ok(exit) => exit,
        Err(error) => {
            return Err(close_failed_stream_with_cleanup(
                stream.clone(),
                error,
                cleanup_deadline(context),
                Some(Arc::new(LocalStagingCleanup {
                    path: staging_root.to_path_buf(),
                })),
            )
            .await);
        }
    };
    if exit.exit_code != Some(0) {
        return Err(ContainerStreamFailure::released(stream_exit_error(
            exit.exit_code,
        )));
    }
    if extraction_result.is_none() {
        extraction_result = match join_extractor(extraction.take()).await {
            Ok(path) => Some(path),
            Err(error) => return Err(ContainerStreamFailure::released(error)),
        };
    }
    extraction_result.ok_or_else(|| {
        ContainerStreamFailure::released(AppError::infrastructure(
            "The container archive produced no local staging object",
        ))
    })?;
    Ok(bytes.load(Ordering::Relaxed))
}

async fn send_archive_chunk(
    sender: &mpsc::Sender<Vec<u8>>,
    extraction: &mut Option<JoinHandle<io::Result<PathBuf>>>,
    bytes: Vec<u8>,
    cancellation: &tokio_util::sync::CancellationToken,
) -> AppResult<Option<PathBuf>> {
    tokio::select! {
        _ = cancellation.cancelled() => Err(AppError::cancelled("Downloading the container file was cancelled")),
        result = sender.send(bytes) => match result {
            Ok(()) => Ok(None),
            Err(_) => join_extractor(extraction.take()).await.map(Some),
        },
    }
}

struct LocalStagingCleanup {
    path: PathBuf,
}

#[async_trait]
impl ContainerPostStreamCleanup for LocalStagingCleanup {
    async fn cleanup_until(&self, deadline: Instant) -> AppResult<()> {
        self.remove_until(deadline).await
    }
}

#[async_trait]
impl TransferResourceCleanup for LocalStagingCleanup {
    async fn cleanup_until(&self, deadline: Instant) -> AppResult<()> {
        self.remove_until(deadline).await
    }
}

impl LocalStagingCleanup {
    async fn remove_until(&self, deadline: Instant) -> AppResult<()> {
        let path = self.path.clone();
        let cleanup = tokio::task::spawn_blocking(move || remove_owned_staging_checked(&path));
        timeout_at(deadline, cleanup)
            .await
            .map_err(|_| AppError::timeout("Private local staging cleanup"))?
            .map_err(|source| {
                AppError::infrastructure_with_source("The local staging cleanup worker failed", source)
            })?
            .map_err(|source| {
                AppError::infrastructure_with_source("Cleaning up the private local staging failed", source)
            })
    }
}

async fn cleanup_staging_failure(
    path: &Path,
    error: AppError,
    destination: Option<FileEndpoint>,
    retryable: bool,
) -> TransferExecutionError {
    let owner = Arc::new(LocalStagingCleanup {
        path: path.to_path_buf(),
    });
    match owner
        .remove_until(Instant::now() + Duration::from_secs(5))
        .await
    {
        Ok(()) => app_failure(error, destination, retryable),
        Err(cleanup_error) => app_failure_with_cleanup(
            error.with_source(cleanup_error),
            destination,
            retryable,
            TransferCleanupState::pending(owner),
        ),
    }
}

async fn cleanup_staging_transfer_failure(
    path: &Path,
    failure: TransferExecutionError,
    destination: Option<FileEndpoint>,
) -> TransferExecutionError {
    let owner = Arc::new(LocalStagingCleanup {
        path: path.to_path_buf(),
    });
    match owner
        .remove_until(Instant::now() + Duration::from_secs(5))
        .await
    {
        Ok(()) => failure,
        Err(cleanup_error) => match failure {
            TransferExecutionError::Failed(failure) => {
                tracing::warn!(
                    error_code = ?failure.kind(),
                    cleanup_error_code = cleanup_error.public_code().as_str(),
                    "Cleaning up the local transfer staging failed; the original failure type and cleanup owner were kept"
                );
                TransferExecutionError::Failed(TransferExecutionFailure::new(
                    failure.kind(),
                    failure.retryable(),
                    failure.resumable(),
                    failure.checkpoint().cloned(),
                    failure.actual_destination().cloned().or(destination),
                    TransferCleanupState::pending(owner),
                ))
            }
            TransferExecutionError::Cancelled {
                actual_destination, ..
            } => {
                tracing::warn!(
                    cleanup_error_code = cleanup_error.public_code().as_str(),
                    "The cancelled local transfer staging was not cleaned up; its cleanup owner was kept"
                );
                TransferExecutionError::Failed(TransferExecutionFailure::new(
                    TransferFailureKind::Internal,
                    false,
                    false,
                    None,
                    actual_destination.or(destination),
                    TransferCleanupState::pending(owner),
                ))
            }
        },
    }
}

async fn cleanup_staging_before_success(
    path: &Path,
    destination: &FileEndpoint,
) -> Result<(), Box<TransferExecutionError>> {
    let owner = Arc::new(LocalStagingCleanup {
        path: path.to_path_buf(),
    });
    owner
        .remove_until(Instant::now() + Duration::from_secs(5))
        .await
        .map_err(|cleanup_error| {
            Box::new(app_failure_with_cleanup(
                AppError::infrastructure_with_source("The local transfer staging cleanup did not finish", cleanup_error),
                Some(destination.clone()),
                false,
                TransferCleanupState::pending(owner),
            ))
        })
}

async fn join_extractor_if_running(
    extractor: Option<JoinHandle<io::Result<PathBuf>>>,
) -> AppResult<()> {
    match extractor {
        Some(extractor) => map_extractor_result(extractor.await).map(|_| ()),
        None => Ok(()),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/container_download_stream.rs"]
mod stream_tests;

struct ChannelReader {
    receiver: mpsc::Receiver<Vec<u8>>,
    current: Vec<u8>,
    offset: usize,
}

impl ChannelReader {
    fn new(receiver: mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            receiver,
            current: Vec::new(),
            offset: 0,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if self.offset >= self.current.len() {
            let Some(next) = self.receiver.blocking_recv() else {
                return Ok(0);
            };
            self.current = next;
            self.offset = 0;
        }
        let count = output
            .len()
            .min(self.current.len().saturating_sub(self.offset));
        output[..count].copy_from_slice(&self.current[self.offset..self.offset + count]);
        self.offset += count;
        Ok(count)
    }
}

async fn join_extractor(extractor: Option<JoinHandle<io::Result<PathBuf>>>) -> AppResult<PathBuf> {
    let Some(extractor) = extractor else {
        return Err(AppError::infrastructure(
            "The local tar extraction worker has no completion handle",
        ));
    };
    map_extractor_result(extractor.await)
}

fn map_extractor_result(
    result: Result<io::Result<PathBuf>, tokio::task::JoinError>,
) -> AppResult<PathBuf> {
    result
        .map_err(|source| {
            AppError::infrastructure_with_source("The local tar extraction worker did not exit normally", source)
        })?
        .map_err(|source| {
            AppError::infrastructure_with_source("The container tar archive is incomplete or contains an unsafe path", source)
        })
}

fn remove_owned_staging_checked(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() && !metadata.file_type().is_symlink() => {
            fs::remove_dir_all(path)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging path no longer names a regular directory",
        )),
        Err(error) => Err(error),
    }
}

fn staging_root_for(destination: &Path, owner: &str) -> AppResult<PathBuf> {
    let parent = destination
        .parent()
        .ok_or_else(|| AppError::invalid("The local target has no parent directory"))?;
    Ok(parent.join(format!(".dustterm-transfer-{owner}.stage")))
}

fn safe_owner(value: &str) -> String {
    let safe = value
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || *character == '-')
        .take(64)
        .collect::<String>();
    if safe.is_empty() {
        "transfer".to_owned()
    } else {
        safe
    }
}

fn stream_exit_error(code: Option<i32>) -> AppError {
    match code {
        Some(40) => AppError::not_found("The container transfer source does not exist"),
        Some(42) => AppError::conflict("The container source cannot be a symbolic link"),
        Some(127) => AppError::unsupported("The container needs a POSIX sh and tar"),
        _ => AppError::remote_exit(code),
    }
}

fn map_local_commit_error(
    error: LocalCommitError,
    destination: Option<FileEndpoint>,
    retryable: bool,
) -> TransferExecutionError {
    match error {
        LocalCommitError::Known(error) => app_failure(
            AppError::infrastructure_with_source("The local transfer target precheck failed", error),
            destination,
            retryable,
        ),
        LocalCommitError::Unknown(error) => {
            tracing::warn!(
                error_kind = ?error.kind(),
                "The local file commit receipt is unknown; the queue will not retry it automatically"
            );
            unknown_commit(destination)
        }
    }
}

fn cleanup_deadline(context: &TransferExecutionContext) -> Instant {
    context
        .shutdown_deadline()
        .unwrap_or_else(|| Instant::now() + Duration::from_secs(5))
}
