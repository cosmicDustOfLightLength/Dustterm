//! Chooses how to copy container files and sorts the errors.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    operations::{
        CommandExecutionLimits, CommandExecutionResult, CommandExecutionTarget, CommandInvocation,
        ContainerStageCleanupCapability, OperationsCommandExecutor, OperationsCommandStream,
    },
    transfers::{
        TransferBackend, TransferCleanupState, TransferExecutionContext, TransferExecutionError,
        TransferExecutionFailure, TransferExecutionResult, TransferPhase, TransferProgressUpdate,
        TransferResourceCleanup,
    },
};
use dustterm_domain::files::{ConflictPolicy, FileEndpoint, TransferFailureKind, TransferKind};
use dustterm_domain::identity::TransferId;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::{download::download, model::*, upload::upload};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
const CONTROL_OUTPUT_LIMIT: usize = 64 * 1024;
pub(super) const STREAM_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) const CREATE_STAGE_SCRIPT: &str = "set -eu; parent=$1; stage_name=$2; owner=$3; stage=\"${parent%/}/$stage_name\"; [ -d \"$parent\" ] && [ ! -L \"$parent\" ] || exit 40; [ ! -e \"$stage\" ] && [ ! -L \"$stage\" ] || exit 41; mkdir -m 700 -- \"$stage\" || exit 42; marker=\"$stage/.dustterm-owner\"; (set -C; printf '%s\\n' \"$owner\" > \"$marker\") || exit 43; [ -f \"$marker\" ] && [ ! -L \"$marker\" ] && [ \"$(cat -- \"$marker\")\" = \"$owner\" ] || exit 44";
pub(crate) const CLEANUP_STAGE_SCRIPT: &str = "set -eu; parent=$1; stage_name=$2; owner=$3; stage=\"${parent%/}/$stage_name\"; marker=\"$stage/.dustterm-owner\"; if [ ! -e \"$stage\" ] && [ ! -L \"$stage\" ]; then exit 0; fi; [ -d \"$stage\" ] && [ ! -L \"$stage\" ] || exit 44; [ -f \"$marker\" ] && [ ! -L \"$marker\" ] || exit 45; [ \"$(cat -- \"$marker\")\" = \"$owner\" ] || exit 46; rm -rf -- \"$stage\" || exit 47; [ ! -e \"$stage\" ] && [ ! -L \"$stage\" ] || exit 48";

pub struct ContainerTransferBackend {
    pub(super) commands: Arc<dyn OperationsCommandExecutor>,
}

impl ContainerTransferBackend {
    pub fn new(commands: Arc<dyn OperationsCommandExecutor>) -> Self {
        Self { commands }
    }
}

#[async_trait]
impl TransferBackend for ContainerTransferBackend {
    fn supports(&self, request: &dustterm_domain::files::TransferRequest) -> bool {
        matches!(
            (&request.source, &request.destination),
            (FileEndpoint::Local { .. }, FileEndpoint::Container { .. })
                | (FileEndpoint::Container { .. }, FileEndpoint::Local { .. })
        )
    }

    async fn execute(
        &self,
        context: TransferExecutionContext,
    ) -> Result<TransferExecutionResult, TransferExecutionError> {
        if context.cancellation.is_cancelled() {
            return Err(TransferExecutionError::Cancelled {
                checkpoint: None,
                actual_destination: context.actual_destination,
            });
        }
        if context.resume_from.is_some() {
            return Err(failed(
                TransferFailureKind::Unsupported,
                false,
                context.actual_destination,
            ));
        }
        if !self.supports(&context.request) {
            return Err(failed(
                TransferFailureKind::Unsupported,
                false,
                context.actual_destination,
            ));
        }
        match (&context.request.source, &context.request.destination) {
            (FileEndpoint::Local { path }, FileEndpoint::Container { .. }) => {
                upload(self.commands.as_ref(), &context, path)
                    .await
                    .map_err(|error| *error)
            }
            (FileEndpoint::Container { .. }, FileEndpoint::Local { path }) => {
                download(self.commands.as_ref(), &context, path)
                    .await
                    .map_err(|error| *error)
            }
            _ => Err(failed(
                TransferFailureKind::Unsupported,
                false,
                context.actual_destination,
            )),
        }
    }
}

fn failed(
    kind: TransferFailureKind,
    retryable: bool,
    destination: Option<FileEndpoint>,
) -> TransferExecutionError {
    TransferExecutionError::Failed(TransferExecutionFailure::new(
        kind,
        retryable,
        false,
        None,
        destination,
        TransferCleanupState::Released,
    ))
}

pub(super) fn container_invocation(
    endpoint: &FileEndpoint,
    script: &'static str,
    arguments: Vec<String>,
) -> AppResult<(CommandExecutionTarget, CommandInvocation)> {
    let target = container_endpoint(endpoint)?;
    let mut command_arguments = vec![
        "exec".to_owned(),
        "--interactive".to_owned(),
        target.container_id.to_owned(),
        "sh".to_owned(),
        "-c".to_owned(),
        script.to_owned(),
        "dustterm".to_owned(),
    ];
    command_arguments.extend(arguments);
    Ok((
        command_target(target.host_id),
        CommandInvocation::new(runtime_program(target.runtime), command_arguments),
    ))
}

pub(crate) fn stage_owner_marker(transfer_id: &TransferId) -> String {
    let digest = Sha256::digest(transfer_id.as_str().as_bytes());
    let compact = digest[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("dustterm-transfer-{compact}")
}

pub(crate) fn stage_cleanup_invocation(
    endpoint: &FileEndpoint,
    owner: &str,
    script: &'static str,
) -> AppResult<(CommandExecutionTarget, CommandInvocation)> {
    let (parent, stage_name) = remote_parent_name(endpoint)?;
    container_invocation(
        endpoint,
        script,
        vec![parent.as_str().to_owned(), stage_name, owner.to_owned()],
    )
}

pub(super) async fn execute_control(
    commands: &dyn OperationsCommandExecutor,
    endpoint: &FileEndpoint,
    script: &'static str,
    arguments: Vec<String>,
    cancellation: CancellationToken,
) -> AppResult<CommandExecutionResult> {
    let (target, invocation) = container_invocation(endpoint, script, arguments)?;
    let result = commands
        .execute(
            target,
            invocation,
            CommandExecutionLimits {
                timeout: CONTROL_TIMEOUT,
                max_output_bytes: CONTROL_OUTPUT_LIMIT,
            },
            cancellation,
        )
        .await?;
    if result.truncated {
        return Err(AppError::infrastructure("The container transfer control command output exceeds the safety limit"));
    }
    Ok(result)
}

pub(super) async fn open_stream(
    commands: &dyn OperationsCommandExecutor,
    endpoint: &FileEndpoint,
    script: &'static str,
    arguments: Vec<String>,
    cancellation: CancellationToken,
) -> AppResult<dustterm_application::operations::OperationsCommandStream> {
    let (target, invocation) = container_invocation(endpoint, script, arguments)?;
    commands
        .execute_stream(
            target,
            invocation,
            CommandExecutionLimits {
                timeout: STREAM_TIMEOUT,
                max_output_bytes: CONTROL_OUTPUT_LIMIT,
            },
            cancellation,
        )
        .await
}

pub(super) fn ensure_success(result: &CommandExecutionResult) -> AppResult<()> {
    if result.truncated {
        return Err(AppError::infrastructure("The container transfer control output is incomplete"));
    }
    match result.exit_code {
        Some(0) => Ok(()),
        Some(40) => Err(AppError::not_found("The container transfer source or target does not exist")),
        Some(41) => Err(AppError::conflict("The container transfer target has a conflict")),
        Some(42) => Err(AppError::conflict("The container transfer path type is invalid")),
        Some(127) => Err(AppError::unsupported(
            "The container needs a POSIX sh, tar and GNU fileutils",
        )),
        code => Err(AppError::remote_exit(code)),
    }
}

pub(super) async fn probe_container(
    commands: &dyn OperationsCommandExecutor,
    endpoint: &FileEndpoint,
    path: &str,
    cancellation: CancellationToken,
) -> AppResult<RemoteObject> {
    const SCRIPT: &str = "set -eu; p=$1; if [ -L \"$p\" ]; then printf 'link\\n'; elif [ -f \"$p\" ]; then printf 'file\\n'; stat -c '%s' -- \"$p\"; elif [ -d \"$p\" ]; then printf 'directory\\n'; elif [ -e \"$p\" ]; then printf 'other\\n'; else printf 'missing\\n'; fi";
    let result = execute_control(
        commands,
        endpoint,
        SCRIPT,
        vec![path.to_owned()],
        cancellation,
    )
    .await?;
    ensure_success(&result)?;
    let mut lines = result.stdout.split(|byte| *byte == b'\n');
    let kind = match lines.next().unwrap_or_default() {
        b"file" => RemoteObjectKind::File,
        b"directory" => RemoteObjectKind::Directory,
        b"link" => RemoteObjectKind::Symlink,
        b"missing" => RemoteObjectKind::Missing,
        _ => RemoteObjectKind::Other,
    };
    let size = if kind == RemoteObjectKind::File {
        Some(
            std::str::from_utf8(lines.next().unwrap_or_default())
                .ok()
                .and_then(|value| value.trim().parse().ok())
                .ok_or_else(|| AppError::infrastructure("The container file length receipt is invalid"))?,
        )
    } else {
        None
    };
    Ok(RemoteObject { kind, size })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RemoteObjectKind {
    Missing,
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RemoteObject {
    pub kind: RemoteObjectKind,
    pub size: Option<u64>,
}

pub(super) async fn select_remote_destination(
    commands: &dyn OperationsCommandExecutor,
    requested: &FileEndpoint,
    requested_kind: TransferKind,
    policy: ConflictPolicy,
    cancellation: CancellationToken,
    pinned: Option<&FileEndpoint>,
) -> AppResult<Option<FileEndpoint>> {
    let endpoint = pinned.unwrap_or(requested);
    let target = container_endpoint(endpoint)?;
    let existing = probe_container(
        commands,
        endpoint,
        target.path.as_str(),
        cancellation.clone(),
    )
    .await?;
    if pinned.is_some() {
        if existing.kind != RemoteObjectKind::Missing && policy != ConflictPolicy::Overwrite {
            return Err(AppError::conflict("The pinned transfer target had a conflict before the retry"));
        }
        validate_existing_kind(existing, requested_kind, policy)?;
        return Ok(Some(endpoint.clone()));
    }
    if existing.kind == RemoteObjectKind::Symlink || existing.kind == RemoteObjectKind::Other {
        return Err(AppError::conflict("The container target is not a regular object that can be copied safely"));
    }
    if existing.kind == RemoteObjectKind::Missing {
        return Ok(Some(endpoint.clone()));
    }
    match policy {
        ConflictPolicy::Skip => Ok(None),
        ConflictPolicy::Overwrite => {
            validate_existing_kind(existing, requested_kind, policy)?;
            Ok(Some(endpoint.clone()))
        }
        ConflictPolicy::Rename => {
            for index in 1..=10_000_u32 {
                let candidate_path = renamed_remote_candidate(target.path, index)?;
                let candidate = FileEndpoint::Container {
                    host_id: target.host_id.cloned(),
                    runtime: target.runtime,
                    container_id: target.container_id.to_owned(),
                    path: candidate_path,
                };
                let candidate_target = container_endpoint(&candidate)?;
                let candidate_probe = probe_container(
                    commands,
                    &candidate,
                    candidate_target.path.as_str(),
                    cancellation.clone(),
                )
                .await?;
                if candidate_probe.kind == RemoteObjectKind::Missing {
                    return Ok(Some(candidate));
                }
            }
            Err(AppError::conflict("No stable new name could be chosen for the container transfer"))
        }
    }
}

pub(super) fn select_local_destination(
    requested: &Path,
    requested_kind: TransferKind,
    policy: ConflictPolicy,
    pinned: Option<&FileEndpoint>,
) -> AppResult<Option<PathBuf>> {
    let normalized = canonical_local_target(match pinned {
        Some(FileEndpoint::Local { path }) => path,
        Some(_) => return Err(AppError::invalid("The endpoint type of the retried target changed")),
        None => requested,
    })?;
    let existing = fs::symlink_metadata(&normalized);
    let exists = match existing {
        Ok(metadata) => Some(if metadata.file_type().is_symlink() {
            RemoteObjectKind::Symlink
        } else if metadata.is_file() {
            RemoteObjectKind::File
        } else if metadata.is_dir() {
            RemoteObjectKind::Directory
        } else {
            RemoteObjectKind::Other
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(io_failure("Checking the local transfer target failed", error)),
    };
    if pinned.is_some() {
        let object = exists.unwrap_or(RemoteObjectKind::Missing);
        if object != RemoteObjectKind::Missing && policy != ConflictPolicy::Overwrite {
            return Err(AppError::conflict("The pinned local transfer target had a conflict before the retry"));
        }
        validate_existing_kind(
            RemoteObject {
                kind: object,
                size: None,
            },
            requested_kind,
            policy,
        )?;
        return Ok(Some(normalized));
    }
    let Some(kind) = exists else {
        return Ok(Some(normalized));
    };
    if kind == RemoteObjectKind::Symlink || kind == RemoteObjectKind::Other {
        return Err(AppError::conflict("The local target is not a regular object that can be copied safely"));
    }
    match policy {
        ConflictPolicy::Skip => Ok(None),
        ConflictPolicy::Overwrite => {
            validate_existing_kind(RemoteObject { kind, size: None }, requested_kind, policy)?;
            Ok(Some(normalized))
        }
        ConflictPolicy::Rename => {
            for index in 1..=10_000_u32 {
                let candidate = renamed_local_candidate(&normalized, index)?;
                match fs::symlink_metadata(&candidate) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        return Ok(Some(candidate));
                    }
                    Ok(_) => continue,
                    Err(error) => return Err(io_failure("Checking the local rename target failed", error)),
                }
            }
            Err(AppError::conflict("No stable new name could be chosen for the local transfer"))
        }
    }
}

fn validate_existing_kind(
    existing: RemoteObject,
    requested: TransferKind,
    policy: ConflictPolicy,
) -> AppResult<()> {
    if existing.kind == RemoteObjectKind::Missing {
        return Ok(());
    }
    if existing.kind == RemoteObjectKind::Other || existing.kind == RemoteObjectKind::Symlink {
        return Err(AppError::conflict("The transfer target type is not supported"));
    }
    if policy == ConflictPolicy::Rename {
        return Ok(());
    }
    let matches = matches!(
        (requested, existing.kind),
        (TransferKind::File, RemoteObjectKind::File)
            | (TransferKind::Directory, RemoteObjectKind::Directory)
    );
    if matches {
        Ok(())
    } else {
        Err(AppError::conflict("The transfer target type does not match the source type"))
    }
}

pub(super) fn report_progress(
    context: &TransferExecutionContext,
    bytes: u64,
    total_bytes: Option<u64>,
    destination: &FileEndpoint,
    phase: TransferPhase,
) {
    context.progress.report(TransferProgressUpdate {
        confirmed_bytes: bytes,
        total_bytes,
        phase,
        actual_destination: Some(destination.clone()),
        checkpoint: None,
        ..TransferProgressUpdate::default()
    });
}

pub(super) fn app_failure(
    error: AppError,
    destination: Option<FileEndpoint>,
    retryable: bool,
) -> TransferExecutionError {
    app_failure_with_cleanup(
        error,
        destination,
        retryable,
        TransferCleanupState::Released,
    )
}

pub(super) fn app_failure_with_cleanup(
    error: AppError,
    destination: Option<FileEndpoint>,
    retryable: bool,
    cleanup: TransferCleanupState,
) -> TransferExecutionError {
    tracing::warn!(
        error_code = error.public_code().as_str(),
        reason = error.public_message(),
        "The container transfer failed"
    );
    if error.public_code() == PublicErrorCode::Cancelled && cleanup.is_released() {
        return TransferExecutionError::Cancelled {
            checkpoint: None,
            actual_destination: destination,
        };
    }
    let kind = match error.public_code() {
        PublicErrorCode::Invalid | PublicErrorCode::NotFound => TransferFailureKind::InvalidSource,
        PublicErrorCode::Conflict => TransferFailureKind::Conflict,
        PublicErrorCode::Unsupported | PublicErrorCode::CapabilityNotSupported => {
            TransferFailureKind::Unsupported
        }
        PublicErrorCode::AuthenticationFailed | PublicErrorCode::Infrastructure => {
            TransferFailureKind::Connection
        }
        PublicErrorCode::Timeout => TransferFailureKind::IdleTimeout,
        PublicErrorCode::OutcomeUnknown => TransferFailureKind::CommitUnknown,
        _ => TransferFailureKind::Internal,
    };
    let retryable = retryable
        && cleanup.is_released()
        && matches!(
            kind,
            TransferFailureKind::Connection | TransferFailureKind::IdleTimeout
        );
    TransferExecutionError::Failed(TransferExecutionFailure::new(
        kind,
        retryable,
        false,
        None,
        destination,
        cleanup,
    ))
}

pub(super) struct ContainerStageCleanupOwner {
    capability: Arc<dyn ContainerStageCleanupCapability>,
}

impl ContainerStageCleanupOwner {
    pub(super) fn new(capability: Arc<dyn ContainerStageCleanupCapability>) -> Self {
        Self { capability }
    }
}

#[async_trait]
impl ContainerPostStreamCleanup for ContainerStageCleanupOwner {
    async fn cleanup_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.capability.cleanup_until(deadline).await
    }
}

#[async_trait]
impl TransferResourceCleanup for ContainerStageCleanupOwner {
    async fn cleanup_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.capability.cleanup_until(deadline).await
    }
}

pub(super) async fn cleanup_stage_capability(
    capability: Arc<dyn ContainerStageCleanupCapability>,
    deadline: tokio::time::Instant,
) -> (AppResult<()>, TransferCleanupState) {
    match capability.cleanup_until(deadline).await {
        Ok(()) => (Ok(()), TransferCleanupState::Released),
        Err(error) => (
            Err(error),
            TransferCleanupState::pending(Arc::new(ContainerStageCleanupOwner::new(capability))),
        ),
    }
}

pub(super) struct ContainerStreamCleanupOwner {
    stream: Arc<Mutex<OperationsCommandStream>>,
    after_close: Option<Arc<dyn ContainerPostStreamCleanup>>,
}

impl ContainerStreamCleanupOwner {
    pub(super) fn new(stream: Arc<Mutex<OperationsCommandStream>>) -> Self {
        Self {
            stream,
            after_close: None,
        }
    }

    pub(super) fn with_after_close(
        stream: Arc<Mutex<OperationsCommandStream>>,
        after_close: Arc<dyn ContainerPostStreamCleanup>,
    ) -> Self {
        Self {
            stream,
            after_close: Some(after_close),
        }
    }
}

#[async_trait]
pub(super) trait ContainerPostStreamCleanup: Send + Sync {
    async fn cleanup_until(&self, deadline: tokio::time::Instant) -> AppResult<()>;
}

#[async_trait]
impl TransferResourceCleanup for ContainerStreamCleanupOwner {
    async fn cleanup_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        let mut stream = self.stream.lock().await;
        stream.close_until(deadline).await?;
        drop(stream);
        if let Some(after_close) = &self.after_close {
            after_close.cleanup_until(deadline).await?;
        }
        Ok(())
    }
}

pub(super) struct ContainerStreamFailure {
    pub error: AppError,
    pub cleanup: TransferCleanupState,
    pub retryable_after_cleanup: bool,
}

impl ContainerStreamFailure {
    pub(super) fn released(error: AppError) -> Self {
        Self {
            error,
            cleanup: TransferCleanupState::Released,
            retryable_after_cleanup: false,
        }
    }

    pub(super) fn retryable_after_cleanup(mut self) -> Self {
        self.retryable_after_cleanup = true;
        self
    }
}

pub(super) async fn close_failed_stream_with_cleanup(
    stream: Arc<Mutex<OperationsCommandStream>>,
    error: AppError,
    deadline: tokio::time::Instant,
    after_close: Option<Arc<dyn ContainerPostStreamCleanup>>,
) -> ContainerStreamFailure {
    let owner = match after_close {
        Some(after_close) => ContainerStreamCleanupOwner::with_after_close(stream, after_close),
        None => ContainerStreamCleanupOwner::new(stream),
    };
    match owner.cleanup_until(deadline).await {
        Ok(()) => ContainerStreamFailure::released(error),
        Err(cleanup_error) => ContainerStreamFailure {
            error: error.with_source(cleanup_error),
            cleanup: TransferCleanupState::pending(Arc::new(owner)),
            retryable_after_cleanup: false,
        },
    }
}

pub(super) fn with_cleanup_error(primary: AppError, cleanup: AppResult<()>) -> AppError {
    match cleanup {
        Ok(()) => primary,
        Err(cleanup_error) => {
            tracing::warn!(
                operation_error_code = primary.public_code().as_str(),
                cleanup_error_code = cleanup_error.public_code().as_str(),
                "The end of the container transfer was not fully confirmed"
            );
            primary.with_source(cleanup_error)
        }
    }
}

pub(super) fn unknown_commit(destination: Option<FileEndpoint>) -> TransferExecutionError {
    TransferExecutionError::Failed(TransferExecutionFailure::new(
        TransferFailureKind::CommitUnknown,
        false,
        false,
        None,
        destination,
        TransferCleanupState::Released,
    ))
}

pub(super) fn validate_remote_source(
    object: RemoteObject,
    requested: TransferKind,
) -> AppResult<Option<u64>> {
    match (requested, object.kind) {
        (TransferKind::File, RemoteObjectKind::File) => Ok(object.size),
        (TransferKind::Directory, RemoteObjectKind::Directory) => Ok(None),
        (_, RemoteObjectKind::Symlink) => Err(AppError::unsupported("Container transfers do not follow symbolic links yet")),
        _ => Err(AppError::conflict("The container transfer source type does not match the request")),
    }
}

pub(super) fn remote_parent_name(
    endpoint: &FileEndpoint,
) -> AppResult<(dustterm_domain::files::RemotePath, String)> {
    let target = container_endpoint(endpoint)?;
    let path = target.path.as_str();
    let name = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| AppError::invalid("The container transfer target must be a plain path"))?
        .to_owned();
    validate_archive_name(&name)?;
    let parent = target
        .path
        .parent()
        .ok_or_else(|| AppError::invalid("The container transfer target has no parent directory"))?;
    Ok((parent, name))
}

pub(super) fn ensure_same_destination_kind(
    requested: &FileEndpoint,
    actual: &FileEndpoint,
) -> AppResult<()> {
    match (requested, actual) {
        (
            FileEndpoint::Container {
                host_id: left_host,
                runtime: left_runtime,
                container_id: left_id,
                ..
            },
            FileEndpoint::Container {
                host_id: right_host,
                runtime: right_runtime,
                container_id: right_id,
                ..
            },
        ) if left_host == right_host && left_runtime == right_runtime && left_id == right_id => {
            Ok(())
        }
        (FileEndpoint::Local { .. }, FileEndpoint::Local { .. }) => Ok(()),
        _ => Err(AppError::invalid("The endpoint identity of the retried transfer target changed")),
    }
}

fn io_failure(context: &'static str, error: io::Error) -> AppError {
    match error.kind() {
        io::ErrorKind::NotFound => AppError::not_found(context),
        io::ErrorKind::AlreadyExists => AppError::conflict(context),
        _ => AppError::infrastructure_with_source(context, error),
    }
}
