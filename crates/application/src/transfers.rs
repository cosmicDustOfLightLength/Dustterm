//! Transfer queue: types and limited progress channels.

use dustterm_domain::files::{
    FileEndpoint, FileRevision, TransferCommitSummary, TransferFailureKind, TransferRequest,
    TransferSkipReason, TransferSkippedEntries,
};
use dustterm_domain::identity::{PaneId, TabId, TransferId};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::{AppError, AppResult};

mod policy;
mod queue;
mod recovery;
mod subscription;

pub use dustterm_domain::files::TransferPhase;
pub use policy::{SftpTransferPolicySnapshot, SftpTransferPolicyStore};
pub use queue::{TransferQueueOptions, TransferService};
pub use recovery::{
    InMemoryTransferRecoveryRepository, MAX_TRANSFER_ARCHIVE_PAGE_SIZE, TransferRecoveryInspection,
    TransferRecoveryPage, TransferRecoveryRecord, TransferRecoveryRepository,
    TransferStagingOwnership,
};

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum TransferOrigin {
    TerminalPane(PaneId),
    SftpWorkspace(TabId),
    WorkspaceFile(TabId),
    SharedWorkbench,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TransferQueryScope {
    All,
    Origins(Vec<TransferOrigin>),
}

impl TransferQueryScope {
    pub fn origins(origins: impl IntoIterator<Item = TransferOrigin>) -> Self {
        let mut seen = std::collections::HashSet::new();
        Self::Origins(
            origins
                .into_iter()
                .filter(|origin| seen.insert(origin.clone()))
                .collect(),
        )
    }

    pub(crate) fn matches_origin(&self, origin: Option<&TransferOrigin>) -> bool {
        match self {
            Self::All => true,
            Self::Origins(origins) => origin.is_some_and(|origin| origins.contains(origin)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferProgressUpdate {
    pub confirmed_bytes: u64,
    pub total_bytes: Option<u64>,
    pub phase: TransferPhase,
    pub actual_destination: Option<FileEndpoint>,
    pub checkpoint: Option<TransferCheckpoint>,
    pub activity_sequence: u64,
}

impl Default for TransferProgressUpdate {
    fn default() -> Self {
        Self {
            confirmed_bytes: 0,
            total_bytes: None,
            phase: TransferPhase::Preparing,
            actual_destination: None,
            checkpoint: None,
            activity_sequence: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferCheckpoint {
    pub source_revision: FileRevision,
    pub confirmed_bytes: u64,
    pub confirmed_prefix_sha256: String,
    pub staging_owner: TransferId,
    pub staging_destination: FileEndpoint,
    pub staging_token: String,
    pub actual_destination: FileEndpoint,
}

pub(crate) enum TransferControlRequest {
    UpdateStagingOwnership {
        ownership: TransferStagingOwnership,
        retained: bool,
        acknowledgment: oneshot::Sender<AppResult<()>>,
    },
    BeginTransfer {
        total_bytes: Option<u64>,
        acknowledgment: oneshot::Sender<AppResult<()>>,
    },
    BeginCommit {
        destination: FileEndpoint,
        confirmed_bytes: u64,
        total_bytes: Option<u64>,
        checkpoint: Option<Box<TransferCheckpoint>>,
        acknowledgment: oneshot::Sender<AppResult<()>>,
    },
    RecordCommittedEntry {
        committed_bytes: u64,
        acknowledgment: oneshot::Sender<AppResult<TransferCommitSummary>>,
    },
    ConfirmNoChange {
        acknowledgment: oneshot::Sender<AppResult<TransferCommitSummary>>,
    },
    FinishCommit {
        acknowledgment: oneshot::Sender<AppResult<TransferCommitSummary>>,
    },
    FinishNoChanges {
        acknowledgment: oneshot::Sender<AppResult<TransferCommitSummary>>,
    },
    RetainCleanupOwner {
        owner: Arc<dyn TransferResourceCleanup>,
        acknowledgment: oneshot::Sender<AppResult<()>>,
    },
    ReleaseCleanupOwner {
        owner: Arc<dyn TransferResourceCleanup>,
        acknowledgment: oneshot::Sender<AppResult<()>>,
    },
}

#[derive(Clone)]
pub struct TransferExecutionContext {
    pub transfer_id: TransferId,
    pub request: TransferRequest,
    pub resume_from: Option<TransferCheckpoint>,
    pub actual_destination: Option<FileEndpoint>,
    pub cancellation: CancellationToken,
    pub progress: TransferProgressReporter,
    pub sftp_policy: Option<SftpTransferPolicySnapshot>,
    pub source_sftp: Option<crate::connections::management::HostSftpOptions>,
    pub destination_sftp: Option<crate::connections::management::HostSftpOptions>,
    shutdown_deadline: watch::Receiver<Option<tokio::time::Instant>>,
}

impl TransferExecutionContext {
    pub fn shutdown_deadline(&self) -> Option<tokio::time::Instant> {
        *self.shutdown_deadline.borrow()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferExecutionResult {
    pub actual_destination: FileEndpoint,
    pub total_bytes: Option<u64>,
    pub skipped: bool,
    pub unchanged: bool,
}

#[async_trait::async_trait]
pub trait TransferResourceCleanup: Send + Sync + 'static {
    async fn cleanup_until(&self, deadline: Instant) -> AppResult<()>;
}

#[derive(Clone)]
pub enum TransferCleanupState {
    Released,
    Pending(Arc<dyn TransferResourceCleanup>),
}

impl std::fmt::Debug for TransferCleanupState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Released => formatter.write_str("Released"),
            Self::Pending(_) => formatter.write_str("Pending([owner omitted])"),
        }
    }
}

impl TransferCleanupState {
    pub fn pending(owner: Arc<dyn TransferResourceCleanup>) -> Self {
        Self::Pending(owner)
    }

    pub const fn is_released(&self) -> bool {
        matches!(self, Self::Released)
    }

    pub fn cleanup_owner(&self) -> Option<Arc<dyn TransferResourceCleanup>> {
        match self {
            Self::Released => None,
            Self::Pending(owner) => Some(Arc::clone(owner)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TransferExecutionFailure {
    kind: TransferFailureKind,
    retryable: bool,
    resumable: bool,
    checkpoint: Option<TransferCheckpoint>,
    actual_destination: Option<FileEndpoint>,
    cleanup: TransferCleanupState,
    safe_message: &'static str,
}

impl TransferExecutionFailure {
    pub fn new(
        kind: TransferFailureKind,
        retryable: bool,
        resumable: bool,
        checkpoint: Option<TransferCheckpoint>,
        actual_destination: Option<FileEndpoint>,
        cleanup: TransferCleanupState,
    ) -> Self {
        let commit_unknown = kind == TransferFailureKind::CommitUnknown;
        Self {
            kind,
            retryable: retryable && !commit_unknown,
            resumable: resumable && checkpoint.is_some() && !commit_unknown,
            checkpoint: if commit_unknown { None } else { checkpoint },
            actual_destination,
            cleanup,
            safe_message: failure_message(kind),
        }
    }

    pub fn with_safe_message(mut self, message: &'static str) -> Self {
        self.safe_message = message;
        self
    }

    pub const fn kind(&self) -> TransferFailureKind {
        self.kind
    }

    pub const fn retryable(&self) -> bool {
        self.retryable
    }

    pub const fn resumable(&self) -> bool {
        self.resumable
    }

    pub fn checkpoint(&self) -> Option<&TransferCheckpoint> {
        self.checkpoint.as_ref()
    }

    pub fn actual_destination(&self) -> Option<&FileEndpoint> {
        self.actual_destination.as_ref()
    }

    pub fn cleanup_state(&self) -> &TransferCleanupState {
        &self.cleanup
    }

    pub fn safe_message(&self) -> &'static str {
        self.safe_message
    }
}

#[derive(Debug, Clone)]
pub enum TransferExecutionError {
    Cancelled {
        checkpoint: Option<TransferCheckpoint>,
        actual_destination: Option<FileEndpoint>,
    },
    Failed(TransferExecutionFailure),
}

#[async_trait::async_trait]
pub trait TransferBackend: Send + Sync + 'static {
    fn supports(&self, request: &TransferRequest) -> bool;

    fn uses_sftp_policy(&self, _request: &TransferRequest) -> bool {
        false
    }

    async fn inspect_recovery(
        &self,
        _record: &TransferRecoveryRecord,
        _cancellation: CancellationToken,
    ) -> AppResult<TransferRecoveryInspection> {
        Ok(TransferRecoveryInspection::Insufficient)
    }

    async fn execute(
        &self,
        context: TransferExecutionContext,
    ) -> Result<TransferExecutionResult, TransferExecutionError>;
}

#[derive(Clone)]
pub struct TransferProgressReporter {
    sender: watch::Sender<TransferProgressUpdate>,
    control_sender: mpsc::Sender<TransferControlRequest>,
    activity_sequence: Arc<AtomicU64>,
    skipped: Arc<Mutex<TransferSkippedEntries>>,
}

impl TransferProgressReporter {
    pub async fn register_staging(&self, ownership: TransferStagingOwnership) -> AppResult<()> {
        self.update_staging_ownership(ownership, true).await
    }

    pub async fn release_staging(&self, ownership: TransferStagingOwnership) -> AppResult<()> {
        self.update_staging_ownership(ownership, false).await
    }

    async fn update_staging_ownership(
        &self,
        ownership: TransferStagingOwnership,
        retained: bool,
    ) -> AppResult<()> {
        let (acknowledgment, result) = oneshot::channel();
        self.control_sender
            .send(TransferControlRequest::UpdateStagingOwnership {
                ownership,
                retained,
                acknowledgment,
            })
            .await
            .map_err(|_| AppError::cancelled("The transfer queue stopped; staging ownership was not confirmed"))?;
        result.await.map_err(|_| {
            AppError::outcome_unknown("The staging ownership receipt is unknown; creating or blind cleanup is not allowed")
        })?
    }

    pub(crate) fn new(
        sender: watch::Sender<TransferProgressUpdate>,
        control_sender: mpsc::Sender<TransferControlRequest>,
        skipped: Arc<Mutex<TransferSkippedEntries>>,
    ) -> Self {
        Self {
            sender,
            control_sender,
            activity_sequence: Arc::new(AtomicU64::new(0)),
            skipped,
        }
    }

    /// Notes an entry that a folder transfer leaves out; the transfer itself goes on.
    pub fn skip(&self, path: String, reason: TransferSkipReason) {
        self.skipped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .add(path, reason);
    }

    pub fn report(&self, mut update: TransferProgressUpdate) {
        update.activity_sequence = self
            .activity_sequence
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        self.sender.send_replace(update);
    }

    pub async fn begin_transfer(&self, total_bytes: Option<u64>) -> AppResult<()> {
        let (acknowledgment, result) = oneshot::channel();
        self.control_sender
            .send(TransferControlRequest::BeginTransfer {
                total_bytes,
                acknowledgment,
            })
            .await
            .map_err(|_| AppError::cancelled("The transfer queue stopped"))?;
        result
            .await
            .map_err(|_| AppError::cancelled("The transfer stage confirmation was revoked"))?
    }

    pub async fn begin_commit(
        &self,
        destination: FileEndpoint,
        confirmed_bytes: u64,
        total_bytes: Option<u64>,
        checkpoint: Option<TransferCheckpoint>,
    ) -> AppResult<()> {
        self.request_commit(destination, confirmed_bytes, total_bytes, checkpoint, None)
            .await
    }

    pub async fn record_committed_entry(
        &self,
        committed_bytes: u64,
    ) -> AppResult<TransferCommitSummary> {
        let (acknowledgment, result) = oneshot::channel();
        self.control_sender
            .send(TransferControlRequest::RecordCommittedEntry {
                committed_bytes,
                acknowledgment,
            })
            .await
            .map_err(|_| AppError::cancelled("The transfer queue stopped"))?;
        result
            .await
            .map_err(|_| AppError::cancelled("The target item receipt confirmation was revoked"))?
    }

    pub async fn confirm_no_change(&self) -> AppResult<TransferCommitSummary> {
        let (acknowledgment, result) = oneshot::channel();
        self.control_sender
            .send(TransferControlRequest::ConfirmNoChange { acknowledgment })
            .await
            .map_err(|_| AppError::cancelled("The transfer queue stopped"))?;
        result
            .await
            .map_err(|_| AppError::cancelled("The side-effect-free commit confirmation was revoked"))?
    }

    pub async fn finish_commit(&self) -> AppResult<TransferCommitSummary> {
        let (acknowledgment, result) = oneshot::channel();
        self.control_sender
            .send(TransferControlRequest::FinishCommit { acknowledgment })
            .await
            .map_err(|_| AppError::cancelled("The transfer queue stopped"))?;
        result
            .await
            .map_err(|_| AppError::cancelled("The final commit receipt confirmation was revoked"))?
    }

    pub async fn finish_no_changes(&self) -> AppResult<TransferCommitSummary> {
        let (acknowledgment, result) = oneshot::channel();
        self.control_sender
            .send(TransferControlRequest::FinishNoChanges { acknowledgment })
            .await
            .map_err(|_| AppError::cancelled("The transfer queue stopped"))?;
        result
            .await
            .map_err(|_| AppError::cancelled("The no-change confirmation was revoked"))?
    }

    pub async fn retain_cleanup_owner(
        &self,
        owner: Arc<dyn TransferResourceCleanup>,
    ) -> AppResult<()> {
        let (acknowledgment, result) = oneshot::channel();
        self.control_sender
            .send(TransferControlRequest::RetainCleanupOwner {
                owner,
                acknowledgment,
            })
            .await
            .map_err(|_| AppError::cancelled("The transfer queue stopped; the cleanup owner could not be registered"))?;
        result
            .await
            .map_err(|_| AppError::cancelled("The cleanup owner registration was revoked"))?
    }

    pub async fn release_cleanup_owner(
        &self,
        owner: Arc<dyn TransferResourceCleanup>,
    ) -> AppResult<()> {
        let (acknowledgment, result) = oneshot::channel();
        self.control_sender
            .send(TransferControlRequest::ReleaseCleanupOwner {
                owner,
                acknowledgment,
            })
            .await
            .map_err(|_| AppError::cancelled("The transfer queue stopped; the cleanup owner could not be confirmed"))?;
        result
            .await
            .map_err(|_| AppError::cancelled("The cleanup owner release was revoked"))?
    }

    async fn request_commit(
        &self,
        destination: FileEndpoint,
        confirmed_bytes: u64,
        total_bytes: Option<u64>,
        checkpoint: Option<TransferCheckpoint>,
        enqueued: Option<oneshot::Sender<()>>,
    ) -> AppResult<()> {
        let (acknowledgment, result) = oneshot::channel();
        self.control_sender
            .send(TransferControlRequest::BeginCommit {
                destination,
                confirmed_bytes,
                total_bytes,
                checkpoint: checkpoint.map(Box::new),
                acknowledgment,
            })
            .await
            .map_err(|_| AppError::cancelled("The transfer queue stopped"))?;
        if let Some(enqueued) = enqueued {
            let _ = enqueued.send(());
        }
        result
            .await
            .map_err(|_| AppError::cancelled("The transfer commit permit was revoked"))?
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferQueueEvent {
    Changed,
    Cleared,
    Resync,
}

pub struct TransferQueueSubscription {
    receiver: broadcast::Receiver<TransferQueueEvent>,
    history_removal_epoch: Arc<AtomicU64>,
    observed_history_removal_epoch: u64,
}

impl TransferQueueSubscription {
    pub async fn recv(&mut self, cancellation: CancellationToken) -> Option<()> {
        self.recv_event(cancellation).await.map(|_| ())
    }

    pub async fn recv_event(
        &mut self,
        cancellation: CancellationToken,
    ) -> Option<TransferQueueEvent> {
        if cancellation.is_cancelled() {
            return None;
        }
        if self.take_history_removal() {
            return Some(TransferQueueEvent::Resync);
        }
        let event = subscription::receive_transfer_event(&mut self.receiver, &cancellation).await?;
        if self.take_history_removal() {
            return Some(match event {
                TransferQueueEvent::Cleared => TransferQueueEvent::Cleared,
                _ => TransferQueueEvent::Resync,
            });
        }
        Some(TransferQueueEvent::Changed)
    }

    fn take_history_removal(&mut self) -> bool {
        let current = self.history_removal_epoch.load(Ordering::Acquire);
        if current == self.observed_history_removal_epoch {
            return false;
        }
        self.observed_history_removal_epoch = current;
        true
    }
}

fn failure_message(kind: TransferFailureKind) -> &'static str {
    match kind {
        TransferFailureKind::IdleTimeout => "The transfer has had no confirmed progress for a long time",
        TransferFailureKind::Connection => "The transfer connection failed",
        TransferFailureKind::Permission => "Insufficient permissions on the target",
        TransferFailureKind::Conflict => "The transfer target has a conflict",
        TransferFailureKind::InvalidSource => "The transfer source changed or cannot be read",
        TransferFailureKind::Unsupported => "This endpoint combination does not support transfers",
        TransferFailureKind::CommitUnknown => "It is unknown whether the target file was committed; check the target first",
        TransferFailureKind::Internal => "The transfer could not finish",
    }
}
