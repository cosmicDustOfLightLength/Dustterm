//! Transfer queue with limits: parallel work, retries, cancelling and recovery when idle.

mod close_guard;
mod query;
mod resume;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    path::Path,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use dustterm_domain::{
    files::{
        TransferCommitSummary, TransferFailureKind, TransferKind, TransferRequest, TransferStatus,
        TransferSkippedEntries, TransferSummary, TransferTask,
    },
    identity::{HostId, TransferId},
};
use tokio::{
    runtime::Handle,
    sync::{Mutex, OwnedSemaphorePermit, Semaphore, broadcast, watch},
    task::JoinHandle,
    time::{Instant, sleep, timeout_at},
};
use tokio_util::sync::CancellationToken;

use super::{
    InMemoryTransferRecoveryRepository, SftpTransferPolicySnapshot, SftpTransferPolicyStore,
    TransferBackend, TransferCheckpoint, TransferCleanupState, TransferControlRequest,
    TransferExecutionContext, TransferExecutionError, TransferExecutionFailure, TransferOrigin,
    TransferPhase, TransferProgressReporter, TransferProgressUpdate, TransferQueueEvent,
    TransferQueueSubscription, TransferRecoveryInspection, TransferRecoveryRecord,
    TransferRecoveryRepository, TransferResourceCleanup, TransferStagingOwnership,
};
use crate::{
    AppError, AppResult,
    connections::management::{HostManagementService, HostSftpOptions},
    platform::external_launch::ExternalTargetLease,
    preferences::SftpPerformanceSettings,
};

#[derive(Clone, Debug)]
pub struct TransferQueueOptions {
    pub max_concurrent: usize,
    pub max_concurrent_per_host: usize,
    pub max_queued: usize,
    pub max_history: usize,
    pub idle_timeout: Duration,
    pub recovery_delay: Duration,
    pub shutdown_timeout: Duration,
}

impl Default for TransferQueueOptions {
    fn default() -> Self {
        Self {
            max_concurrent: 3,
            max_concurrent_per_host: 2,
            max_queued: 100,
            max_history: 500,
            idle_timeout: Duration::from_secs(180),
            recovery_delay: Duration::from_secs(2),
            shutdown_timeout: Duration::from_secs(10),
        }
    }
}

#[derive(Clone)]
pub struct TransferService {
    inner: Arc<TransferServiceInner>,
}

struct TransferServiceInner {
    backends: Arc<[Arc<dyn TransferBackend>]>,
    runtime: Handle,
    options: TransferQueueOptions,
    sftp_policy: SftpTransferPolicyStore,
    recovery_repository: Arc<dyn TransferRecoveryRepository>,
    host_management: Option<Arc<HostManagementService>>,
    records: Mutex<BTreeMap<TransferId, TransferRecord>>,
    drag_staging_ids: StdMutex<HashMap<TransferId, bool>>,
    host_slots: Mutex<HashMap<HostId, Arc<Semaphore>>>,
    global_slots: Arc<Semaphore>,
    events: broadcast::Sender<TransferQueueEvent>,
    history_removal_epoch: Arc<AtomicU64>,
    next_sequence: AtomicU64,
    shutting_down: AtomicBool,
    intake_lock: Mutex<()>,
    shutdown_lock: Mutex<()>,
    shutdown_workers: Mutex<Vec<ShutdownWorkerOwner>>,
    shutdown_deadline: watch::Sender<Option<Instant>>,
}

struct TransferRecord {
    task: TransferTask,
    origin: Option<TransferOrigin>,
    drag_staging: bool,
    drag_evidence_pending: bool,
    checkpoint: Option<TransferCheckpoint>,
    staging_ownership: Vec<TransferStagingOwnership>,
    sftp_policy: Option<SftpTransferPolicySnapshot>,
    source_sftp: Option<HostSftpOptions>,
    destination_sftp: Option<HostSftpOptions>,
    phase: Option<TransferPhase>,
    effective_idle_timeout_seconds: u64,
    speed_bytes_per_second: u64,
    last_progress_at: Option<u64>,
    progress_sample: Option<(u64, Instant)>,
    external_target_lease: Option<ExternalTargetLease>,
    cleanup_owner: Option<Arc<dyn TransferResourceCleanup>>,
    cancellation: CancellationToken,
    commit_finalized: bool,
    no_changes_finalized: bool,
    attempt_finished: bool,
    worker: Option<JoinHandle<()>>,
    worker_join_pending: bool,
    sequence: u64,
    skipped: Arc<StdMutex<TransferSkippedEntries>>,
}

impl TransferRecord {
    fn summary(&self) -> TransferSummary {
        let mut summary = self.task.summary();
        summary.cleanup_pending = self.cleanup_owner.is_some();
        summary.resumable &= summary.retry_successor.is_none()
            && self
                .checkpoint
                .as_ref()
                .is_some_and(|checkpoint| checkpoint_matches_staging(self, checkpoint));
        summary.phase = match summary.status {
            TransferStatus::Connecting
            | TransferStatus::Transferring
            | TransferStatus::Committing
            | TransferStatus::Cancelling => self.phase,
            _ => None,
        };
        summary.speed_bytes_per_second = self.speed_bytes_per_second;
        summary.last_progress_at = self.last_progress_at;
        summary.skipped = self
            .skipped
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        summary.effective_idle_timeout_seconds = Some(self.effective_idle_timeout_seconds);
        summary
    }
}

enum ShutdownWorkerOwner {
    Running {
        id: TransferId,
        handle: JoinHandle<()>,
    },
    JoinFailed {
        id: TransferId,
        cancelled: bool,
        panicked: bool,
    },
}

struct TransferAttemptInput<'a> {
    id: &'a TransferId,
    backend: Arc<dyn TransferBackend>,
    request: TransferRequest,
    resume_from: Option<TransferCheckpoint>,
    actual_destination: Option<dustterm_domain::files::FileEndpoint>,
    cancellation: CancellationToken,
    sftp_policy: Option<SftpTransferPolicySnapshot>,
    source_sftp: Option<HostSftpOptions>,
    destination_sftp: Option<HostSftpOptions>,
    effective_idle_timeout_seconds: u64,
}

enum AttemptOutcome {
    Completed(super::TransferExecutionResult),
    Failed(TransferExecutionFailure),
    Cancelled {
        checkpoint: Option<TransferCheckpoint>,
        actual_destination: Option<dustterm_domain::files::FileEndpoint>,
    },
    Idle,
}

enum IdleAction {
    Recover,
    Finished,
}

struct AttemptPermit {
    _sftp: Option<super::policy::SftpTransferPermit>,
    _other: Vec<OwnedSemaphorePermit>,
}

impl TransferService {
    pub fn new(
        backends: Vec<Arc<dyn TransferBackend>>,
        runtime: Handle,
        options: TransferQueueOptions,
    ) -> AppResult<Self> {
        let global_transfers = options.max_concurrent.clamp(1, 16);
        let host_transfers = options
            .max_concurrent_per_host
            .clamp(1, 8)
            .min(global_transfers);
        let policy = SftpTransferPolicyStore::new(SftpPerformanceSettings {
            global_transfers,
            host_transfers,
            ..SftpPerformanceSettings::default()
        })?;
        Self::new_with_sftp_policy(backends, runtime, options, policy)
    }

    pub fn new_with_sftp_policy(
        backends: Vec<Arc<dyn TransferBackend>>,
        runtime: Handle,
        options: TransferQueueOptions,
        sftp_policy: SftpTransferPolicyStore,
    ) -> AppResult<Self> {
        Self::new_with_recovery_repository(
            backends,
            runtime,
            options,
            sftp_policy,
            Arc::new(InMemoryTransferRecoveryRepository::default()),
            None,
        )
    }

    pub fn new_with_recovery_repository(
        backends: Vec<Arc<dyn TransferBackend>>,
        runtime: Handle,
        options: TransferQueueOptions,
        sftp_policy: SftpTransferPolicyStore,
        recovery_repository: Arc<dyn TransferRecoveryRepository>,
        host_management: Option<Arc<HostManagementService>>,
    ) -> AppResult<Self> {
        if backends.is_empty()
            || options.max_concurrent == 0
            || options.max_concurrent > 32
            || options.max_concurrent_per_host == 0
            || options.max_concurrent_per_host > options.max_concurrent
            || options.max_queued == 0
            || options.max_queued > 1_000
            || options.max_history == 0
            || options.max_history > 5_000
            || options.idle_timeout.is_zero()
            || options.idle_timeout > Duration::from_secs(3_600)
            || options.recovery_delay > Duration::from_secs(30)
            || options.shutdown_timeout.is_zero()
            || options.shutdown_timeout > Duration::from_secs(60)
        {
            return Err(AppError::invalid("The transfer queue resource budget is invalid"));
        }
        let (events, _) = broadcast::channel(256);
        let (shutdown_deadline, _) = watch::channel(None);
        Ok(Self {
            inner: Arc::new(TransferServiceInner {
                backends: backends.into(),
                runtime,
                options: options.clone(),
                sftp_policy,
                recovery_repository,
                host_management,
                records: Mutex::new(BTreeMap::new()),
                drag_staging_ids: StdMutex::new(HashMap::new()),
                host_slots: Mutex::new(HashMap::new()),
                global_slots: Arc::new(Semaphore::new(options.max_concurrent)),
                events,
                history_removal_epoch: Arc::new(AtomicU64::new(0)),
                next_sequence: AtomicU64::new(1),
                shutting_down: AtomicBool::new(false),
                intake_lock: Mutex::new(()),
                shutdown_lock: Mutex::new(()),
                shutdown_workers: Mutex::new(Vec::new()),
                shutdown_deadline,
            }),
        })
    }

    pub async fn enqueue(&self, request: TransferRequest) -> AppResult<TransferSummary> {
        self.enqueue_inner(request, None, false, None).await
    }

    pub async fn enqueue_with_external_target(
        &self,
        request: TransferRequest,
        lease: &ExternalTargetLease,
    ) -> AppResult<TransferSummary> {
        let external_host = external_host_for_request(&request)?
            .ok_or_else(|| AppError::invalid("The transfer request uses no temporary external target"))?;
        if &external_host != lease.host_id() {
            return Err(AppError::invalid("The temporary external target does not match the transfer endpoint"));
        }
        let retained_lease = lease.retain()?;
        self.enqueue_inner(request, Some(retained_lease), false, None)
            .await
    }

    pub async fn enqueue_for_origin(
        &self,
        request: TransferRequest,
        origin: TransferOrigin,
        lease: Option<&ExternalTargetLease>,
    ) -> AppResult<TransferSummary> {
        let retained = lease.map(ExternalTargetLease::retain).transpose()?;
        self.enqueue_inner(request, retained, false, Some(origin))
            .await
    }

    pub async fn enqueue_drag_staging(
        &self,
        request: TransferRequest,
        lease: Option<&ExternalTargetLease>,
    ) -> AppResult<TransferSummary> {
        self.enqueue_drag_staging_inner(request, lease, None).await
    }

    pub async fn enqueue_drag_staging_for_origin(
        &self,
        request: TransferRequest,
        origin: TransferOrigin,
        lease: Option<&ExternalTargetLease>,
    ) -> AppResult<TransferSummary> {
        self.enqueue_drag_staging_inner(request, lease, Some(origin))
            .await
    }

    async fn enqueue_drag_staging_inner(
        &self,
        request: TransferRequest,
        lease: Option<&ExternalTargetLease>,
        origin: Option<TransferOrigin>,
    ) -> AppResult<TransferSummary> {
        if !matches!(
            &request.destination,
            dustterm_domain::files::FileEndpoint::Local { .. }
        ) {
            return Err(AppError::invalid("Drag-out preparation can stage only to the local computer"));
        }
        let retained = match lease {
            Some(lease) => {
                let host = external_host_for_request(&request)?
                    .ok_or_else(|| AppError::invalid("The transfer request uses no temporary external target"))?;
                if &host != lease.host_id() {
                    return Err(AppError::invalid("The temporary external target does not match the transfer endpoint"));
                }
                Some(lease.retain()?)
            }
            None => None,
        };
        self.enqueue_inner(request, retained, true, origin).await
    }

    pub fn is_drag_staging(&self, id: &TransferId) -> bool {
        self.inner
            .drag_staging_ids
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .contains_key(id)
    }

    pub fn is_drag_staging_pending_delivery(&self, id: &TransferId) -> bool {
        self.inner
            .drag_staging_ids
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(id)
            .copied()
            .unwrap_or(false)
    }

    async fn enqueue_inner(
        &self,
        request: TransferRequest,
        external_target_lease: Option<ExternalTargetLease>,
        drag_staging: bool,
        origin: Option<TransferOrigin>,
    ) -> AppResult<TransferSummary> {
        let _intake = self.inner.intake_lock.lock().await;
        self.ensure_open()?;
        let request_external_host = external_host_for_request(&request)?;
        match (&request_external_host, &external_target_lease) {
            (Some(_), None) => {
                return Err(AppError::conflict(
                    "A temporary external target can be queued only while the current file workspace holds its lease",
                ));
            }
            (Some(host_id), Some(lease)) if host_id != lease.host_id() => {
                return Err(AppError::invalid("The temporary external target does not match the transfer endpoint"));
            }
            (None, Some(_)) => {
                return Err(AppError::invalid("The transfer request uses no temporary external target"));
            }
            _ => {}
        }
        if request
            .idle_timeout_seconds
            .is_some_and(|seconds| !(30..=3_600).contains(&seconds))
        {
            return Err(AppError::invalid("The transfer no-progress limit must be between 30 and 3600 seconds"));
        }
        let backend = self.backend_for(&request)?;
        let sftp_policy = backend
            .uses_sftp_policy(&request)
            .then(|| self.inner.sftp_policy.snapshot());
        let (source_sftp, destination_sftp) = if sftp_policy.is_some() {
            (
                self.sftp_options_for_endpoint(&request.source).await?,
                self.sftp_options_for_endpoint(&request.destination).await?,
            )
        } else {
            (None, None)
        };
        let effective_idle_timeout_seconds = request
            .idle_timeout_seconds
            .map(u64::from)
            .or_else(|| {
                sftp_policy
                    .as_ref()
                    .map(|policy| policy.idle_timeout().as_secs())
            })
            .unwrap_or(self.inner.options.idle_timeout.as_secs());

        let id = TransferId::new();
        let task = TransferTask::queued(id.clone(), request)
            .map_err(|_| AppError::invalid("The transfer source and target cannot be the same"))?;
        let summary = {
            let mut records = self.inner.records.lock().await;
            let active_count = records
                .values()
                .filter(|record| !is_terminal(record.task.status()))
                .count();
            if active_count >= self.inner.options.max_queued + self.inner.options.max_concurrent {
                return Err(AppError::conflict("The transfer queue is full"));
            }
            let record = TransferRecord {
                task,
                origin,
                drag_staging,
                drag_evidence_pending: drag_staging,
                checkpoint: None,
                staging_ownership: Vec::new(),
                sftp_policy,
                source_sftp,
                destination_sftp,
                phase: None,
                effective_idle_timeout_seconds,
                speed_bytes_per_second: 0,
                last_progress_at: None,
                progress_sample: None,
                external_target_lease,
                cleanup_owner: None,
                cancellation: CancellationToken::new(),
                commit_finalized: false,
                no_changes_finalized: false,
                attempt_finished: false,
                worker: None,
                worker_join_pending: false,
                sequence: self.inner.next_sequence.fetch_add(1, Ordering::Relaxed),
                skipped: Arc::default(),
            };
            self.persist_recovery_record(&record).await?;
            let summary = record.summary();
            records.insert(id.clone(), record);
            if drag_staging {
                self.inner
                    .drag_staging_ids
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(id.clone(), true);
            }
            publish(&self.inner.events);
            summary
        };
        self.spawn_worker(id).await;
        Ok(summary)
    }

    pub async fn list(&self) -> Vec<TransferSummary> {
        let records = self.inner.records.lock().await;
        self.inner
            .drag_staging_ids
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|id, _| records.contains_key(id));
        let mut ordered = records.values().collect::<Vec<_>>();
        ordered.sort_unstable_by_key(|record| std::cmp::Reverse(record.sequence));
        ordered.into_iter().map(|record| record.summary()).collect()
    }

    pub async fn list_for_origin(&self, origin: &TransferOrigin) -> Vec<TransferSummary> {
        self.list_for_scope(&super::TransferQueryScope::origins([origin.clone()]))
            .await
    }

    pub async fn list_recovery(
        &self,
        cancellation: CancellationToken,
    ) -> AppResult<Vec<TransferRecoveryRecord>> {
        let mut recovery = self.inner.recovery_repository.list(cancellation).await?;
        let records = self.inner.records.lock().await;
        recovery.retain(|record| {
            records.get(&record.id).is_none_or(|live| {
                is_terminal(live.task.status())
                    && ((live.drag_staging && !live.drag_evidence_pending)
                        || live.task.failure_kind() == Some(TransferFailureKind::CommitUnknown)
                        || live.cleanup_owner.is_some())
            })
        });
        Ok(recovery)
    }

    pub async fn list_recovery_for_origin(
        &self,
        origin: &TransferOrigin,
        cancellation: CancellationToken,
    ) -> AppResult<Vec<TransferRecoveryRecord>> {
        self.list_recovery_for_scope(
            &super::TransferQueryScope::origins([origin.clone()]),
            cancellation,
        )
        .await
    }

    pub async fn ensure_origin(
        &self,
        id: &TransferId,
        origin: &TransferOrigin,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        if let Some(record) = self.inner.records.lock().await.get(id) {
            return if record.origin.as_ref() == Some(origin) {
                Ok(())
            } else {
                Err(AppError::not_found("The transfer does not belong to the current workspace"))
            };
        }
        if self
            .inner
            .recovery_repository
            .list(cancellation)
            .await?
            .iter()
            .any(|record| &record.id == id && record.origin.as_ref() == Some(origin))
        {
            Ok(())
        } else {
            Err(AppError::not_found("The transfer does not belong to the current workspace"))
        }
    }

    pub async fn inspect_recovery(
        &self,
        id: &TransferId,
        cancellation: CancellationToken,
    ) -> AppResult<TransferRecoveryRecord> {
        let _shutdown = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Checking the transfer recovery was cancelled")),
            guard = self.inner.shutdown_lock.lock() => guard,
        };
        let _intake = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Checking the transfer recovery was cancelled")),
            guard = self.inner.intake_lock.lock() => guard,
        };
        self.ensure_open()?;
        self.ensure_recovery_idle(id).await?;
        let mut record = self
            .inner
            .recovery_repository
            .list(cancellation.clone())
            .await?
            .into_iter()
            .find(|record| &record.id == id)
            .ok_or_else(|| {
                AppError::not_found("The transfer recovery record does not exist or is archived; archived evidence cannot be checked again")
            })?;
        if record.archived {
            return Err(AppError::conflict("Archived evidence cannot be checked again and the original conclusion cannot be overwritten"));
        }
        if external_host_for_request(&record.request)?.is_some() {
            return Err(AppError::conflict(
                "The temporary external target expired; keep the record and check the original target manually",
            ));
        }
        record.inspection = self
            .backend_for(&record.request)?
            .inspect_recovery(&record, cancellation.clone())
            .await?;
        self.inner
            .recovery_repository
            .upsert(record.clone(), cancellation)
            .await?;
        publish(&self.inner.events);
        Ok(record)
    }

    pub async fn archive_recovery(
        &self,
        id: &TransferId,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        let _shutdown = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Archiving the transfer recovery record was cancelled")),
            guard = self.inner.shutdown_lock.lock() => guard,
        };
        let _intake = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Archiving the transfer recovery record was cancelled")),
            guard = self.inner.intake_lock.lock() => guard,
        };
        self.ensure_open()?;
        self.ensure_recovery_idle(id).await?;
        if self
            .inner
            .records
            .lock()
            .await
            .get(id)
            .is_some_and(|live| live.cleanup_owner.is_some())
        {
            return Err(AppError::conflict("The original transfer still has a resource owner; retry the cleanup first"));
        }
        if self
            .inner
            .records
            .lock()
            .await
            .get(id)
            .is_some_and(|live| live.drag_evidence_pending)
        {
            return Err(AppError::conflict("The drag-out still uses its prepared copy and cannot be archived yet"));
        }
        self.inner
            .recovery_repository
            .archive(id, cancellation)
            .await?;
        let mut records = self.inner.records.lock().await;
        if records.get(id).is_some_and(|live| {
            is_terminal(live.task.status())
                && live.cleanup_owner.is_none()
                && live.external_target_lease.is_none()
                && live
                    .worker
                    .as_ref()
                    .is_none_or(|worker| worker.is_finished())
        }) {
            records.remove(id);
            self.inner
                .drag_staging_ids
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(id);
            self.inner
                .history_removal_epoch
                .fetch_add(1, Ordering::Release);
        }
        publish(&self.inner.events);
        Ok(())
    }

    pub async fn list_archived_recovery(
        &self,
        cursor: Option<TransferId>,
        limit: usize,
        cancellation: CancellationToken,
    ) -> AppResult<super::TransferRecoveryPage> {
        super::recovery::validate_archive_page_limit(limit)?;
        self.inner
            .recovery_repository
            .list_archived(cursor, limit, cancellation)
            .await
    }

    async fn ensure_recovery_idle(&self, id: &TransferId) -> AppResult<()> {
        let records = self.inner.records.lock().await;
        if records.get(id).is_some_and(|record| {
            !is_terminal(record.task.status())
                || !record.attempt_finished
                || record.worker_join_pending
                || record
                    .worker
                    .as_ref()
                    .is_some_and(|worker| !worker.is_finished())
        }) {
            Err(AppError::conflict("The original transfer is still finishing; wait before checking it"))
        } else {
            Ok(())
        }
    }

    async fn sftp_options_for_endpoint(
        &self,
        endpoint: &dustterm_domain::files::FileEndpoint,
    ) -> AppResult<Option<HostSftpOptions>> {
        let dustterm_domain::files::FileEndpoint::Remote { host_id, .. } = endpoint else {
            return Ok(None);
        };
        if host_id.as_str().starts_with("external:") {
            return Ok(None);
        }
        let Some(management) = &self.inner.host_management else {
            return Ok(None);
        };
        let host = management
            .load_host(host_id)
            .await?
            .ok_or_else(|| AppError::not_found("The transfer host does not exist"))?;
        if !HostSftpOptions::enabled_for(host.protocol, host.sftp_options.enabled) {
            return Err(AppError::unsupported(
                "SFTP is off for this host; enable it in the connection settings first",
            ));
        }
        Ok(Some(host.sftp_options))
    }

    async fn persist_recovery_record(&self, record: &TransferRecord) -> AppResult<()> {
        let summary = record.summary();
        let cancellation = CancellationToken::new();
        if matches!(
            summary.status,
            TransferStatus::Succeeded | TransferStatus::Skipped | TransferStatus::Unchanged
        ) && !record.drag_staging
            && record.cleanup_owner.is_none()
            && record.attempt_finished
        {
            return self
                .inner
                .recovery_repository
                .remove(&summary.id, cancellation)
                .await;
        }
        let commit_unknown = summary.failure_kind == Some(TransferFailureKind::CommitUnknown)
            || record.task.commit_item_in_progress();
        let mut checkpoint = record.checkpoint.clone();
        if commit_unknown && checkpoint.is_none() {
            checkpoint = self
                .inner
                .recovery_repository
                .list(cancellation.clone())
                .await?
                .into_iter()
                .find(|saved| saved.id == summary.id)
                .and_then(|saved| saved.checkpoint);
        }
        self.inner
            .recovery_repository
            .upsert(
                TransferRecoveryRecord {
                    id: summary.id,
                    origin: record.origin.clone(),
                    request: summary.request,
                    drag_staging: record.drag_staging,
                    actual_destination: summary.actual_destination,
                    checkpoint,
                    staging_ownership: record.staging_ownership.clone(),
                    cleanup_pending: record.cleanup_owner.is_some(),
                    commit_unknown,
                    inspection: TransferRecoveryInspection::Insufficient,
                    archived: false,
                },
                cancellation,
            )
            .await
    }

    pub fn default_idle_timeout_seconds(&self) -> u64 {
        self.inner.sftp_policy.snapshot().idle_timeout().as_secs()
    }

    pub async fn get(&self, id: &TransferId) -> AppResult<TransferSummary> {
        self.inner
            .records
            .lock()
            .await
            .get(id)
            .map(|record| record.summary())
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))
    }

    pub async fn get_settled(&self, id: &TransferId) -> AppResult<Option<TransferSummary>> {
        let records = self.inner.records.lock().await;
        let record = records
            .get(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        Ok(
            (record.attempt_finished && is_terminal(record.task.status()))
                .then(|| record.summary()),
        )
    }

    pub async fn validate_drag_staging_release(&self, directory: &Path) -> AppResult<()> {
        let records = self.inner.records.lock().await;
        for record in records
            .values()
            .filter(|record| is_drag_record_in_directory(record, directory))
        {
            if !record.attempt_finished
                || !is_terminal(record.task.status())
                || record.cleanup_owner.is_some()
                || record.task.failure_kind() == Some(TransferFailureKind::CommitUnknown)
            {
                return Err(AppError::outcome_unknown(
                    "The drag-out transfer or cleanup is not confirmed finished",
                ));
            }
        }
        Ok(())
    }

    pub async fn release_drag_staging_evidence(&self, directory: &Path) -> AppResult<()> {
        let _shutdown = self.inner.shutdown_lock.lock().await;
        let _intake = self.inner.intake_lock.lock().await;
        let mut records = self.inner.records.lock().await;
        let ids = records
            .iter()
            .filter(|(_, record)| is_drag_record_in_directory(record, directory))
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            let record = records
                .get(&id)
                .ok_or_else(|| AppError::not_found("The drag-out preparation record does not exist"))?;
            if !record.attempt_finished
                || !is_terminal(record.task.status())
                || record.cleanup_owner.is_some()
                || record.task.failure_kind() == Some(TransferFailureKind::CommitUnknown)
            {
                return Err(AppError::outcome_unknown(
                    "The drag-out transfer or cleanup is not confirmed finished",
                ));
            }
            self.inner
                .recovery_repository
                .remove(&id, CancellationToken::new())
                .await?;
            if let Some(record) = records.get_mut(&id) {
                record.drag_evidence_pending = false;
            }
            if let Some(pending) = self
                .inner
                .drag_staging_ids
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get_mut(&id)
            {
                *pending = false;
            }
        }
        publish(&self.inner.events);
        Ok(())
    }

    pub async fn expose_drag_staging_evidence(&self, directory: &Path) {
        let mut records = self.inner.records.lock().await;
        for (id, record) in records
            .iter_mut()
            .filter(|(_, record)| is_drag_record_in_directory(record, directory))
        {
            record.drag_evidence_pending = false;
            if let Some(pending) = self
                .inner
                .drag_staging_ids
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get_mut(id)
            {
                *pending = false;
            }
        }
        publish(&self.inner.events);
    }

    pub async fn clear_completed(
        &self,
        cancellation: CancellationToken,
    ) -> AppResult<(usize, usize)> {
        self.clear_completed_inner(None, false, cancellation).await
    }

    pub async fn clear_completed_for_origin(
        &self,
        origin: &TransferOrigin,
        cancellation: CancellationToken,
    ) -> AppResult<(usize, usize)> {
        self.clear_completed_inner(Some(origin), false, cancellation)
            .await
    }

    pub async fn dismiss_completed_for_origin(
        &self,
        origin: &TransferOrigin,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        self.clear_completed_inner(Some(origin), true, cancellation)
            .await
            .map(|_| ())
    }

    async fn clear_completed_inner(
        &self,
        origin: Option<&TransferOrigin>,
        archive_recovery: bool,
        cancellation: CancellationToken,
    ) -> AppResult<(usize, usize)> {
        let deadline = Instant::now() + self.inner.options.shutdown_timeout;
        let _shutdown = cancellable_clear(&cancellation, async {
            timeout_at(deadline, self.inner.shutdown_lock.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the transfer cleanup lock"))
        })
        .await?;
        let _intake = cancellable_clear(&cancellation, async {
            timeout_at(deadline, self.inner.intake_lock.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the transfer queue lock"))
        })
        .await?;
        self.ensure_open()?;

        let mut owned_workers = cancellable_clear(&cancellation, async {
            timeout_at(deadline, self.inner.shutdown_workers.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the transfer worker ownership lock"))
        })
        .await?;
        let terminal_ids = {
            let mut records = cancellable_clear(&cancellation, async {
                timeout_at(deadline, self.inner.records.lock())
                    .await
                    .map_err(|_| AppError::timeout("Wait for the transfer record lock"))
            })
            .await?;
            let mut terminal_ids = Vec::new();
            for (id, record) in records.iter_mut() {
                if origin.is_none_or(|origin| record.origin.as_ref() == Some(origin))
                    && is_removable_history_record(record)
                {
                    terminal_ids.push(id.clone());
                    if let Some(handle) = record.worker.take() {
                        owned_workers.push(ShutdownWorkerOwner::Running {
                            id: id.clone(),
                            handle,
                        });
                    }
                }
            }
            terminal_ids
        };

        let mut join_failed = false;
        let mut index = 0;
        while index < owned_workers.len() {
            let id = match &owned_workers[index] {
                ShutdownWorkerOwner::Running { id, .. }
                | ShutdownWorkerOwner::JoinFailed { id, .. } => id.clone(),
            };
            let is_terminal_id = terminal_ids.contains(&id);
            if !is_terminal_id
                && (origin.is_some()
                    || matches!(&owned_workers[index], ShutdownWorkerOwner::Running { .. }))
            {
                index += 1;
                continue;
            }
            let joined = match &mut owned_workers[index] {
                ShutdownWorkerOwner::Running { handle, .. } => {
                    cancellable_clear(&cancellation, async {
                        Ok(if handle.is_finished() {
                            Some((&mut *handle).await)
                        } else {
                            match timeout_at(deadline, &mut *handle).await {
                                Ok(result) => Some(result),
                                Err(_) if handle.is_finished() => Some((&mut *handle).await),
                                Err(_) => None,
                            }
                        })
                    })
                    .await?
                }
                ShutdownWorkerOwner::JoinFailed {
                    cancelled,
                    panicked,
                    ..
                } => {
                    cancellable_clear(
                        &cancellation,
                        self.record_worker_join_failure_until(&id, *cancelled, *panicked, deadline),
                    )
                    .await?;
                    join_failed = true;
                    index += 1;
                    continue;
                }
            };
            match joined {
                None => {
                    return Err(AppError::timeout(
                        "The cleanup of the finished transfer worker exceeded its deadline; the JoinHandle was kept for later cleanup",
                    ));
                }
                Some(Ok(())) => {
                    owned_workers.remove(index);
                }
                Some(Err(error)) => {
                    let cancelled = error.is_cancelled();
                    let panicked = error.is_panic();
                    tracing::error!(
                        transfer_id = %id,
                        cancelled,
                        panicked,
                        "The worker join failed while clearing the transfer history"
                    );
                    owned_workers[index] = ShutdownWorkerOwner::JoinFailed {
                        id: id.clone(),
                        cancelled,
                        panicked,
                    };
                    cancellable_clear(
                        &cancellation,
                        self.record_worker_join_failure_until(&id, cancelled, panicked, deadline),
                    )
                    .await?;
                    join_failed = true;
                    index += 1;
                }
            }
        }
        if join_failed {
            return Err(AppError::infrastructure("The transfer history worker did not end normally"));
        }

        let mut records = cancellable_clear(&cancellation, async {
            timeout_at(deadline, self.inner.records.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the transfer record cleanup"))
        })
        .await?;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Clearing transfer history was cancelled"));
        }
        let removed = terminal_ids
            .into_iter()
            .filter(|id| {
                records.get(id).is_some_and(|record| {
                    is_removable_history_record(record) && record.worker.is_none()
                })
            })
            .collect::<Vec<_>>();
        if archive_recovery {
            let recovery = self
                .inner
                .recovery_repository
                .list(cancellation.clone())
                .await?;
            for id in &removed {
                if cancellation.is_cancelled() {
                    return Err(AppError::cancelled("Clearing transfer history was cancelled"));
                }
                if recovery.iter().any(|saved| &saved.id == id) {
                    if let Err(error) = self
                        .inner
                        .recovery_repository
                        .archive(id, cancellation.clone())
                        .await
                    {
                        if let Some(record) = records.get_mut(id) {
                            record.checkpoint = None;
                        }
                        publish(&self.inner.events);
                        return Err(error);
                    }
                }
                records.remove(id);
                self.inner
                    .drag_staging_ids
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .remove(id);
                self.inner
                    .history_removal_epoch
                    .fetch_add(1, Ordering::Release);
                let _ = self.inner.events.send(TransferQueueEvent::Cleared);
            }
            for saved in recovery {
                if !removed.contains(&saved.id)
                    && origin.is_some_and(|origin| saved.origin.as_ref() == Some(origin))
                    && !records.contains_key(&saved.id)
                    && saved.can_dismiss_without_live_task()
                {
                    self.inner
                        .recovery_repository
                        .archive(&saved.id, cancellation.clone())
                        .await?;
                    publish(&self.inner.events);
                }
            }
        } else {
            let mut markers = self
                .inner
                .drag_staging_ids
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            for id in &removed {
                records.remove(id);
                markers.remove(id);
            }
        }
        let remaining = records
            .values()
            .filter(|record| origin.is_none_or(|origin| record.origin.as_ref() == Some(origin)))
            .count();
        if !archive_recovery && !removed.is_empty() {
            self.inner
                .history_removal_epoch
                .fetch_add(1, Ordering::Release);
            let _ = self.inner.events.send(TransferQueueEvent::Cleared);
        }
        Ok((removed.len(), remaining))
    }

    pub async fn cancel(&self, id: &TransferId) -> AppResult<TransferSummary> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        match record.task.status() {
            TransferStatus::Succeeded
            | TransferStatus::Skipped
            | TransferStatus::Unchanged
            | TransferStatus::Failed
            | TransferStatus::Cancelled => {
                return Ok(record.summary());
            }
            _ => {}
        }
        if record.task.request_cancel() {
            if !record.task.commit_item_in_progress() {
                record.cancellation.cancel();
            }
            let summary = record.summary();
            publish(&self.inner.events);
            Ok(summary)
        } else {
            Ok(record.summary())
        }
    }

    pub async fn retry(&self, id: &TransferId) -> AppResult<TransferSummary> {
        self.retry_inner(id, None).await
    }

    pub async fn retry_with_external_target(
        &self,
        id: &TransferId,
        lease: &ExternalTargetLease,
    ) -> AppResult<TransferSummary> {
        self.retry_inner(id, Some(lease)).await
    }

    pub async fn retry_cleanup_until(&self, id: &TransferId, deadline: Instant) -> AppResult<()> {
        let _shutdown = timeout_at(deadline, self.inner.shutdown_lock.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the transfer cleanup lock"))?;
        self.retry_cleanup_locked(id, deadline).await
    }

    async fn retry_cleanup_locked(&self, id: &TransferId, deadline: Instant) -> AppResult<()> {
        let owner = {
            let records = timeout_at(deadline, self.inner.records.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the transfer cleanup record lock"))?;
            let record = records
                .get(id)
                .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
            record.cleanup_owner.as_ref().cloned()
        };
        let Some(owner) = owner else {
            return Ok(());
        };
        timeout_at(deadline, owner.cleanup_until(deadline))
            .await
            .map_err(|_| AppError::timeout("Cleaning up the transfer resource exceeded its deadline"))??;

        let mut records = timeout_at(deadline, self.inner.records.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the transfer cleanup receipt lock"))?;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        let still_same_owner = record
            .cleanup_owner
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &owner));
        if !still_same_owner {
            return Err(AppError::conflict("The transfer resource owner changed; the cleanup result was not confirmed"));
        }
        record.cleanup_owner = None;
        record.external_target_lease.take();
        self.persist_recovery_record(record).await?;
        publish(&self.inner.events);
        Ok(())
    }

    async fn retry_inner(
        &self,
        id: &TransferId,
        external_lease: Option<&ExternalTargetLease>,
    ) -> AppResult<TransferSummary> {
        if self.is_drag_staging(id) {
            return Err(AppError::conflict("The drag-out preparation ended; drag again to create a new one"));
        }
        let _intake = self.inner.intake_lock.lock().await;
        self.ensure_open()?;
        let successor = TransferId::new();
        {
            let mut records = self.inner.records.lock().await;
            let old = records
                .get(id)
                .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
            if old.task.summary().failure_kind == Some(TransferFailureKind::CommitUnknown) {
                return Err(AppError::outcome_unknown("The commit result is not confirmed; the transfer cannot be retried safely"));
            }
            if old.cleanup_owner.is_some() {
                return Err(AppError::conflict("The transfer resource is not confirmed released; it cannot be retried safely"));
            }
            if let Some(existing) = old.task.retry_successor() {
                return records
                    .get(existing)
                    .map(|record| record.summary())
                    .ok_or_else(|| AppError::infrastructure("The follow-up transfer record is missing"));
            }
            if !old.task.retryable() {
                return Err(AppError::conflict("This transfer result cannot be retried safely"));
            }
            let external_target_lease = match external_host_for_request(old.task.request())? {
                Some(host_id) => {
                    let lease = external_lease.ok_or_else(|| {
                        AppError::conflict("The temporary external target was released; connect it again before retrying")
                    })?;
                    if lease.host_id() != &host_id {
                        return Err(AppError::invalid("The retry target does not match the current temporary external connection"));
                    }
                    Some(lease.retain()?)
                }
                None => {
                    if external_lease.is_some() {
                        return Err(AppError::invalid("The retry request uses no temporary external target"));
                    }
                    None
                }
            };
            let active_count = records
                .values()
                .filter(|record| !is_terminal(record.task.status()))
                .count();
            if active_count >= self.inner.options.max_queued + self.inner.options.max_concurrent {
                return Err(AppError::conflict("The transfer queue is full"));
            }
            let request = old.task.request().clone();
            let origin = old.origin.clone();
            let effective_idle_timeout_seconds = old.effective_idle_timeout_seconds;
            let source_sftp = old.source_sftp.clone();
            let destination_sftp = old.destination_sftp.clone();
            let backend = self.backend_for(&request)?;
            let sftp_policy = backend
                .uses_sftp_policy(&request)
                .then(|| self.inner.sftp_policy.snapshot());
            let checkpoint = if old.task.resumable() {
                old.checkpoint.clone()
            } else {
                None
            };
            let stable_destination = old.task.actual_destination().cloned();
            let staging_ownership = old.staging_ownership.clone();
            let mut task = TransferTask::queued(successor.clone(), request)
                .map_err(|_| AppError::invalid("The transfer request is no longer valid"))?;
            if let Some(checkpoint) = &checkpoint {
                task.restore_confirmed_progress(
                    checkpoint.confirmed_bytes,
                    Some(checkpoint.source_revision.size),
                )
                .map_err(|_| AppError::conflict("The trusted transfer checkpoint does not fit the file size"))?;
            }
            if let Some(destination) = stable_destination {
                task.select_actual_destination(destination)
                    .map_err(|_| AppError::conflict("The original transfer target could not be kept"))?;
            }
            let record = TransferRecord {
                task,
                origin,
                drag_staging: false,
                drag_evidence_pending: false,
                checkpoint,
                staging_ownership,
                sftp_policy,
                source_sftp,
                destination_sftp,
                phase: None,
                effective_idle_timeout_seconds,
                speed_bytes_per_second: 0,
                last_progress_at: None,
                progress_sample: None,
                external_target_lease,
                cleanup_owner: None,
                cancellation: CancellationToken::new(),
                commit_finalized: false,
                no_changes_finalized: false,
                attempt_finished: false,
                worker: None,
                worker_join_pending: false,
                sequence: self.inner.next_sequence.fetch_add(1, Ordering::Relaxed),
                skipped: Arc::default(),
            };
            self.persist_recovery_record(&record).await?;
            records
                .get_mut(id)
                .ok_or_else(|| AppError::not_found("The transfer does not exist"))?
                .task
                .set_retry_successor(successor.clone())
                .map_err(|_| AppError::conflict("This transfer was already retried"))?;
            records.insert(successor.clone(), record);
            publish(&self.inner.events);
        }
        self.spawn_worker(successor.clone()).await;
        self.get(&successor).await
    }

    pub fn subscribe(&self) -> TransferQueueSubscription {
        let observed_history_removal_epoch =
            self.inner.history_removal_epoch.load(Ordering::Acquire);
        TransferQueueSubscription {
            receiver: self.inner.events.subscribe(),
            history_removal_epoch: self.inner.history_removal_epoch.clone(),
            observed_history_removal_epoch,
        }
    }

    pub async fn shutdown(&self) -> AppResult<()> {
        self.shutdown_until(Instant::now() + self.inner.options.shutdown_timeout)
            .await
    }

    pub async fn shutdown_until(&self, deadline: Instant) -> AppResult<()> {
        let _shutdown = timeout_at(deadline, self.inner.shutdown_lock.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the transfer queue to close"))?;
        self.inner.shutdown_deadline.send_replace(Some(deadline));
        self.inner.shutting_down.store(true, Ordering::Release);
        self.inner.sftp_policy.close();

        let _intake = timeout_at(deadline, self.inner.intake_lock.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the transfer queue lock to close"))?;
        let mut workers = timeout_at(deadline, self.inner.shutdown_workers.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the transfer worker ownership lock to close"))?;
        let mut records = timeout_at(deadline, self.inner.records.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the transfer record lock to close"))?;
        for (id, record) in records.iter_mut() {
            if !is_terminal(record.task.status()) && record.task.request_cancel() {
                if !record.task.commit_item_in_progress() {
                    record.cancellation.cancel();
                }
                publish(&self.inner.events);
            }
            if let Some(handle) = record.worker.take() {
                record.worker_join_pending = true;
                workers.push(ShutdownWorkerOwner::Running {
                    id: id.clone(),
                    handle,
                });
            }
        }
        drop(records);

        let mut join_failed = false;
        let mut index = 0;
        while index < workers.len() {
            let id = match &workers[index] {
                ShutdownWorkerOwner::Running { id, .. }
                | ShutdownWorkerOwner::JoinFailed { id, .. } => id.clone(),
            };
            let join_result = match &mut workers[index] {
                ShutdownWorkerOwner::Running { handle, .. } => {
                    if handle.is_finished() {
                        Some((&mut *handle).await)
                    } else {
                        match timeout_at(deadline, &mut *handle).await {
                            Ok(result) => Some(result),
                            Err(_) if handle.is_finished() => Some((&mut *handle).await),
                            Err(_) => None,
                        }
                    }
                }
                ShutdownWorkerOwner::JoinFailed {
                    cancelled,
                    panicked,
                    ..
                } => {
                    join_failed = true;
                    self.record_worker_join_failure_until(&id, *cancelled, *panicked, deadline)
                        .await?;
                    index += 1;
                    continue;
                }
            };
            match join_result {
                Some(Ok(())) => {
                    workers.remove(index);
                }
                Some(Err(error)) => {
                    let cancelled = error.is_cancelled();
                    let panicked = error.is_panic();
                    workers[index] = ShutdownWorkerOwner::JoinFailed {
                        id: id.clone(),
                        cancelled,
                        panicked,
                    };
                    tracing::error!(
                        transfer_id = %id,
                        cancelled,
                        panicked,
                        "The transfer worker ended unexpectedly"
                    );
                    self.record_worker_join_failure_until(&id, cancelled, panicked, deadline)
                        .await?;
                    join_failed = true;
                    index += 1;
                }
                None => {
                    return Err(AppError::timeout(
                        "The transfer worker cleanup exceeded the shutdown deadline; the application has not closed its resources",
                    ));
                }
            }
        }
        drop(workers);
        if join_failed {
            return Err(AppError::infrastructure(
                "The transfer worker ended unexpectedly; the queue marked the item as failed or as unknown",
            ));
        }
        drop(_intake);
        let cleanup_ids = {
            let records = timeout_at(deadline, self.inner.records.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the pending transfer cleanup record"))?;
            records
                .iter()
                .filter_map(|(id, record)| record.cleanup_owner.as_ref().map(|_| id.clone()))
                .collect::<Vec<_>>()
        };
        for id in cleanup_ids {
            self.retry_cleanup_locked(&id, deadline).await?;
        }
        Ok(())
    }

    fn backend_for(&self, request: &TransferRequest) -> AppResult<Arc<dyn TransferBackend>> {
        let mut supported = self
            .inner
            .backends
            .iter()
            .filter(|backend| backend.supports(request));
        let backend = supported
            .next()
            .cloned()
            .ok_or_else(|| AppError::unsupported("This endpoint combination has no transfer implementation"))?;
        if supported.next().is_some() {
            return Err(AppError::infrastructure("The transfer request matches several backends"));
        }
        Ok(backend)
    }

    fn ensure_open(&self) -> AppResult<()> {
        if self.inner.shutting_down.load(Ordering::Acquire) {
            Err(AppError::conflict("The transfer queue is closing"))
        } else {
            Ok(())
        }
    }

    async fn spawn_worker(&self, id: TransferId) {
        let mut records = self.inner.records.lock().await;
        let Some(record) = records.get_mut(&id) else {
            return;
        };
        let service = self.clone();
        let worker_id = id.clone();
        let handle = self.inner.runtime.spawn(async move {
            service.run_worker(worker_id).await;
        });
        record.worker = Some(handle);
    }

    async fn run_worker(&self, id: TransferId) {
        self.run_worker_inner(id.clone()).await;
        let mut records = self.inner.records.lock().await;
        if let Some(record) = records.get_mut(&id) {
            record.attempt_finished = true;
            if self.persist_recovery_record(record).await.is_err() {
                tracing::error!(transfer_id = %id, "Saving the final transfer recovery data was not confirmed; the pre-commit evidence is kept for checking");
            }
            publish(&self.inner.events);
        }
    }

    async fn run_worker_inner(&self, id: TransferId) {
        let (request, cancellation, sftp_policy, source_sftp, destination_sftp) = {
            let records = self.inner.records.lock().await;
            let Some(record) = records.get(&id) else {
                return;
            };
            (
                record.task.request().clone(),
                record.cancellation.clone(),
                record.sftp_policy,
                record.source_sftp.clone(),
                record.destination_sftp.clone(),
            )
        };
        let Ok(backend) = self.backend_for(&request) else {
            self.finish_failure(
                &id,
                TransferExecutionFailure::new(
                    TransferFailureKind::Unsupported,
                    false,
                    false,
                    None,
                    None,
                    TransferCleanupState::Released,
                ),
            )
            .await;
            return;
        };

        loop {
            if cancellation.is_cancelled() {
                self.finish_cancelled(&id, None, None).await;
                break;
            }
            if self.transition_connecting(&id).await.is_err() {
                if cancellation.is_cancelled() {
                    self.finish_cancelled(&id, None, None).await;
                } else {
                    self.finish_failure(
                        &id,
                        TransferExecutionFailure::new(
                            TransferFailureKind::Internal,
                            false,
                            false,
                            None,
                            None,
                            TransferCleanupState::Released,
                        ),
                    )
                    .await;
                }
                break;
            }
            let permits = match self
                .acquire_permits(
                    &request,
                    sftp_policy,
                    source_sftp.as_ref(),
                    destination_sftp.as_ref(),
                    &cancellation,
                )
                .await
            {
                Ok(permits) => permits,
                Err(()) => {
                    self.finish_cancelled(&id, None, None).await;
                    break;
                }
            };
            let (checkpoint, actual_destination, effective_idle_timeout_seconds) = {
                let records = self.inner.records.lock().await;
                let Some(record) = records.get(&id) else {
                    return;
                };
                (
                    record.checkpoint.clone(),
                    record.task.actual_destination().cloned(),
                    record.effective_idle_timeout_seconds,
                )
            };
            let attempt_cancel = cancellation.child_token();
            let outcome = self
                .run_attempt(TransferAttemptInput {
                    id: &id,
                    backend: backend.clone(),
                    request: request.clone(),
                    resume_from: checkpoint.clone(),
                    actual_destination,
                    cancellation: attempt_cancel,
                    sftp_policy,
                    source_sftp: source_sftp.clone(),
                    destination_sftp: destination_sftp.clone(),
                    effective_idle_timeout_seconds,
                })
                .await;
            drop(permits);
            match outcome {
                AttemptOutcome::Completed(result) => {
                    self.finish_success(&id, result).await;
                    break;
                }
                AttemptOutcome::Failed(failure) => {
                    self.finish_failure(&id, failure).await;
                    break;
                }
                AttemptOutcome::Cancelled {
                    checkpoint,
                    actual_destination,
                } => {
                    self.finish_cancelled(&id, checkpoint, actual_destination)
                        .await;
                    break;
                }
                AttemptOutcome::Idle => match self.handle_idle(&id).await {
                    IdleAction::Recover => {
                        tokio::select! {
                            _ = cancellation.cancelled() => {
                                self.finish_cancelled(&id, None, None).await;
                                break;
                            }
                            _ = sleep(self.inner.options.recovery_delay) => {}
                        }
                    }
                    IdleAction::Finished => break,
                },
            }
        }
    }

    async fn acquire_permits(
        &self,
        request: &TransferRequest,
        sftp_policy: Option<SftpTransferPolicySnapshot>,
        source_sftp: Option<&HostSftpOptions>,
        destination_sftp: Option<&HostSftpOptions>,
        cancellation: &CancellationToken,
    ) -> Result<AttemptPermit, ()> {
        if let Some(snapshot) = sftp_policy {
            let hosts = [
                (&request.source, source_sftp),
                (&request.destination, destination_sftp),
            ]
            .into_iter()
            .filter_map(|(endpoint, options)| {
                endpoint.host_id().map(|host| {
                    (
                        host.clone(),
                        options.and_then(|value| value.concurrency).map(usize::from),
                    )
                })
            });
            let permit = self
                .inner
                .sftp_policy
                .acquire_with_host_limits_at_snapshot(hosts, snapshot, cancellation)
                .await
                .map_err(|_| ())?;
            return Ok(AttemptPermit {
                _sftp: Some(permit),
                _other: Vec::new(),
            });
        }

        let mut permits = Vec::new();
        let global = tokio::select! {
            _ = cancellation.cancelled() => return Err(()),
            result = self.inner.global_slots.clone().acquire_owned() => result.map_err(|_| ())?,
        };
        permits.push(global);

        let hosts = request
            .source
            .host_id()
            .into_iter()
            .chain(request.destination.host_id())
            .cloned()
            .collect::<BTreeSet<_>>();
        for host_id in hosts {
            let semaphore = {
                let mut slots = self.inner.host_slots.lock().await;
                slots
                    .entry(host_id)
                    .or_insert_with(|| {
                        Arc::new(Semaphore::new(self.inner.options.max_concurrent_per_host))
                    })
                    .clone()
            };
            let permit = tokio::select! {
                _ = cancellation.cancelled() => return Err(()),
                result = semaphore.acquire_owned() => result.map_err(|_| ())?,
            };
            permits.push(permit);
        }
        Ok(AttemptPermit {
            _sftp: None,
            _other: permits,
        })
    }

    async fn run_attempt(&self, attempt: TransferAttemptInput<'_>) -> AttemptOutcome {
        let TransferAttemptInput {
            id,
            backend,
            request,
            resume_from,
            actual_destination,
            cancellation,
            sftp_policy,
            source_sftp,
            destination_sftp,
            effective_idle_timeout_seconds,
        } = attempt;
        let idle_timeout = Duration::from_secs(effective_idle_timeout_seconds);
        // Each attempt starts a folder from the beginning, so its list starts empty too.
        let skipped = Arc::<StdMutex<TransferSkippedEntries>>::default();
        if let Some(record) = self.inner.records.lock().await.get_mut(id) {
            record.skipped = skipped.clone();
        }
        let (sender, mut progress) = tokio::sync::watch::channel(TransferProgressUpdate::default());
        let (control_sender, mut control_requests) = tokio::sync::mpsc::channel(4);
        let context = TransferExecutionContext {
            transfer_id: id.clone(),
            request,
            resume_from,
            actual_destination,
            cancellation: cancellation.clone(),
            progress: TransferProgressReporter::new(sender, control_sender, skipped),
            sftp_policy,
            source_sftp,
            destination_sftp,
            shutdown_deadline: self.inner.shutdown_deadline.subscribe(),
        };
        let mut execution = Box::pin(backend.execute(context));
        let mut last_update = TransferProgressUpdate::default();
        let mut last_activity = Instant::now();
        let mut progress_open = true;
        let mut control_requests_open = true;
        let mut commit_item_in_progress = false;
        let mut commit_started = false;
        let mut commit_finalized = false;
        let mut idle_expired = false;
        let mut cancellation_observed = false;
        let mut control_rejected = false;
        let mut no_changes_finalized = false;

        loop {
            let deadline = last_activity + idle_timeout;
            tokio::select! {
                biased;
                _ = cancellation.cancelled(), if !commit_item_in_progress && !commit_finalized && !no_changes_finalized && !cancellation_observed => {
                    cancellation_observed = true;
                }
                changed = progress.changed(), if progress_open => {
                    if changed.is_err() {
                        progress_open = false;
                        continue;
                    }
                    let update = progress.borrow_and_update().clone();
                    if has_activity(&last_update, &update) {
                        last_activity = Instant::now();
                    }
                    last_update = update.clone();
                    if self.apply_progress(id, update).await.is_err() {
                        control_rejected = true;
                        cancellation.cancel();
                        cancellation_observed = true;
                    }
                }
                control_request = control_requests.recv(), if control_requests_open => {
                    let Some(request) = control_request else {
                        control_requests_open = false;
                        continue;
                    };
                    let (request_kind, succeeded, cancelled, acknowledgment_failed) = match request {
                        TransferControlRequest::BeginTransfer { total_bytes, acknowledgment } => {
                            let result = self.apply_begin_transfer(id, total_bytes).await;
                            let cancelled = is_cancelled_result(&result);
                            let succeeded = result.is_ok();
                            let acknowledgment_failed = acknowledgment.send(result).is_err();
                            (0, succeeded, cancelled, acknowledgment_failed)
                        }
                        TransferControlRequest::BeginCommit {
                            destination,
                            confirmed_bytes,
                            total_bytes,
                            checkpoint,
                            acknowledgment,
                        } => {
                            let result = self.apply_commit_barrier(
                                id,
                                destination,
                                confirmed_bytes,
                                total_bytes,
                                checkpoint.map(|checkpoint| *checkpoint),
                            )
                            .await;
                            let cancelled = is_cancelled_result(&result);
                            let succeeded = result.is_ok();
                            let acknowledgment_failed = acknowledgment.send(result).is_err();
                            (1, succeeded, cancelled, acknowledgment_failed)
                        }
                        TransferControlRequest::RecordCommittedEntry {
                            committed_bytes,
                            acknowledgment,
                        } => {
                            let result = self.apply_record_committed_entry(id, committed_bytes).await;
                            let cancelled = is_cancelled_result(&result);
                            let succeeded = result.is_ok();
                            let acknowledgment_failed = acknowledgment.send(result).is_err();
                            (2, succeeded, cancelled, acknowledgment_failed)
                        }
                        TransferControlRequest::ConfirmNoChange { acknowledgment } => {
                            let result = self.apply_confirm_no_change(id).await;
                            let cancelled = is_cancelled_result(&result);
                            let succeeded = result.is_ok();
                            let acknowledgment_failed = acknowledgment.send(result).is_err();
                            (5, succeeded, cancelled, acknowledgment_failed)
                        }
                        TransferControlRequest::FinishCommit { acknowledgment } => {
                            let result = self.apply_finish_commit(id).await;
                            let cancelled = is_cancelled_result(&result);
                            let succeeded = result.is_ok();
                            let acknowledgment_failed = acknowledgment.send(result).is_err();
                            (3, succeeded, cancelled, acknowledgment_failed)
                        }
                        TransferControlRequest::FinishNoChanges { acknowledgment } => {
                            let result = self.apply_finish_no_changes(id).await;
                            let cancelled = is_cancelled_result(&result);
                            let succeeded = result.is_ok();
                            let acknowledgment_failed = acknowledgment.send(result).is_err();
                            (4, succeeded, cancelled, acknowledgment_failed)
                        }
                        TransferControlRequest::RetainCleanupOwner { owner, acknowledgment } => {
                            let result = self.apply_retain_cleanup_owner(id, owner).await;
                            let cancelled = is_cancelled_result(&result);
                            let succeeded = result.is_ok();
                            let acknowledgment_failed = acknowledgment.send(result).is_err();
                            (6, succeeded, cancelled, acknowledgment_failed)
                        }
                        TransferControlRequest::ReleaseCleanupOwner { owner, acknowledgment } => {
                            let result = self.apply_release_cleanup_owner(id, owner).await;
                            let cancelled = is_cancelled_result(&result);
                            let succeeded = result.is_ok();
                            let acknowledgment_failed = acknowledgment.send(result).is_err();
                            (7, succeeded, cancelled, acknowledgment_failed)
                        }
                        TransferControlRequest::UpdateStagingOwnership { ownership, retained, acknowledgment } => {
                            let result = self.apply_staging_ownership(id, ownership, retained).await;
                            let cancelled = is_cancelled_result(&result);
                            let succeeded = result.is_ok();
                            let acknowledgment_failed = acknowledgment.send(result).is_err();
                            (if retained { 8 } else { 9 }, succeeded, cancelled, acknowledgment_failed)
                        }
                    };
                    if request_kind == 1 && succeeded && acknowledgment_failed {
                        self.abort_unacknowledged_commit_item(id).await;
                    } else if request_kind == 1 && succeeded {
                        commit_started = true;
                        commit_item_in_progress = true;
                    }
                    if request_kind == 2 && succeeded {
                        commit_item_in_progress = false;
                    }
                    if request_kind == 5 && succeeded {
                        commit_item_in_progress = false;
                    }
                    if request_kind == 3 && succeeded {
                        commit_finalized = true;
                    }
                    if request_kind == 4 && succeeded {
                        no_changes_finalized = true;
                    }
                    if (request_kind < 6 || request_kind == 8)
                        && (cancelled || !succeeded || (acknowledgment_failed && request_kind != 4))
                    {
                        cancellation.cancel();
                        cancellation_observed = true;
                        control_rejected |= (!succeeded || acknowledgment_failed) && !cancelled;
                    }
                }
                result = &mut execution => {
                    let final_update = progress.borrow().clone();
                    if final_update != last_update {
                        if self.apply_progress(id, final_update.clone()).await.is_err() {
                            control_rejected = true;
                            cancellation.cancel();
                        }
                        last_update = final_update;
                    }
                    if control_rejected {
                        return match result {
                            Err(TransferExecutionError::Failed(failure)) => {
                                AttemptOutcome::Failed(failure)
                            }
                            Err(TransferExecutionError::Cancelled {
                                actual_destination,
                                ..
                            }) if commit_item_in_progress => {
                                AttemptOutcome::Failed(TransferExecutionFailure::new(
                                    TransferFailureKind::CommitUnknown,
                                    false,
                                    false,
                                    None,
                                    actual_destination.or(last_update.actual_destination),
                                    TransferCleanupState::Released,
                                ))
                            }
                            _ => AttemptOutcome::Failed(TransferExecutionFailure::new(
                                TransferFailureKind::Internal,
                                false,
                                false,
                                None,
                                last_update.actual_destination,
                                TransferCleanupState::Released,
                            )),
                        };
                    }
                    if idle_expired {
                        let checkpoint = match result {
                            Err(TransferExecutionError::Failed(failure))
                                if !failure.cleanup_state().is_released()
                                    || failure.kind() == TransferFailureKind::CommitUnknown
                                    || !failure.resumable() =>
                            {
                                return AttemptOutcome::Failed(failure);
                            }
                            Err(TransferExecutionError::Failed(failure)) => failure
                                .checkpoint()
                                .cloned()
                                .map(|checkpoint| (checkpoint, failure.actual_destination().cloned())),
                            Err(TransferExecutionError::Cancelled {
                                checkpoint: Some(checkpoint),
                                actual_destination,
                            }) => Some((checkpoint, actual_destination)),
                            _ => None,
                        };
                        if let Some((checkpoint, actual_destination)) = checkpoint
                            && self.apply_idle_checkpoint(id, &last_update, checkpoint, actual_destination).await.is_err()
                        {
                            return AttemptOutcome::Failed(TransferExecutionFailure::new(
                                TransferFailureKind::Internal, false, false, None,
                                last_update.actual_destination,
                                TransferCleanupState::Released,
                            ));
                        }
                        return AttemptOutcome::Idle;
                    }
                    return match result {
                        Ok(result) if result.skipped && !result.unchanged && !commit_started && !no_changes_finalized => AttemptOutcome::Completed(result),
                        Ok(result) if result.unchanged && no_changes_finalized && !result.skipped => AttemptOutcome::Completed(result),
                        Ok(result) if commit_finalized && !result.skipped && !result.unchanged => AttemptOutcome::Completed(result),
                        Ok(_) => AttemptOutcome::Failed(TransferExecutionFailure::new(
                            TransferFailureKind::Internal, false, false, None, None,
                            TransferCleanupState::Released,
                        )),
                        Err(TransferExecutionError::Cancelled { checkpoint, actual_destination }) => {
                            if commit_item_in_progress {
                                AttemptOutcome::Failed(TransferExecutionFailure::new(
                                    TransferFailureKind::CommitUnknown, false, false, None,
                                    actual_destination.or(last_update.actual_destination),
                                    TransferCleanupState::Released,
                                ))
                            } else {
                                AttemptOutcome::Cancelled {
                                    checkpoint: checkpoint.or(last_update.checkpoint),
                                    actual_destination: actual_destination.or(last_update.actual_destination),
                                }
                            }
                        }
                        Err(TransferExecutionError::Failed(failure)) if commit_item_in_progress => {
                            if failure.kind() == TransferFailureKind::CommitUnknown {
                                AttemptOutcome::Failed(failure)
                            } else {
                                AttemptOutcome::Failed(TransferExecutionFailure::new(
                                    TransferFailureKind::CommitUnknown, false, false, None,
                                    failure.actual_destination().cloned().or(last_update.actual_destination),
                                    failure.cleanup_state().clone(),
                                ))
                            }
                        }
                        Err(TransferExecutionError::Failed(failure)) if failure.kind() == TransferFailureKind::CommitUnknown => {
                            AttemptOutcome::Failed(TransferExecutionFailure::new(
                                TransferFailureKind::Internal, false, false, None,
                                failure.actual_destination().cloned().or(last_update.actual_destination),
                                failure.cleanup_state().clone(),
                            ))
                        }
                        Err(TransferExecutionError::Failed(failure)) => AttemptOutcome::Failed(failure),
                    };
                }
                _ = tokio::time::sleep_until(deadline), if !idle_expired && !commit_item_in_progress && !commit_finalized && !no_changes_finalized => {
                    cancellation.cancel();
                    idle_expired = true;
                }
            }
        }
    }

    async fn apply_staging_ownership(
        &self,
        id: &TransferId,
        ownership: TransferStagingOwnership,
        retained: bool,
    ) -> AppResult<()> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        if !valid_staging_token(&ownership.staging_token)
            || ownership.staging_destination == ownership.actual_destination
            || !ownership
                .staging_destination
                .same_filesystem(&ownership.actual_destination)
            || !ownership
                .actual_destination
                .same_filesystem(&record.task.request().destination)
            || !same_parent_directory(
                &ownership.staging_destination,
                &ownership.actual_destination,
            )
        {
            return Err(AppError::invalid("The staging ownership path or token is invalid"));
        }
        if retained
            && (record.cancellation.is_cancelled()
                || matches!(
                    record.task.status(),
                    TransferStatus::Cancelling | TransferStatus::Cancelled
                ))
        {
            return Err(AppError::cancelled("The transfer was cancelled; no new staging object may be created"));
        }
        if retained && is_terminal(record.task.status()) {
            return Err(AppError::conflict("A finished transfer cannot create a new staging object"));
        }
        if retained && record.task.actual_destination().is_none() {
            record
                .task
                .select_actual_destination(ownership.actual_destination.clone())
                .map_err(|_| AppError::conflict("The actual staging target could not be registered"))?;
        }
        if let Some(current) = record
            .staging_ownership
            .iter()
            .find(|current| current.staging_destination == ownership.staging_destination)
        {
            if current != &ownership {
                return Err(AppError::conflict(
                    "This path already has a different staging owner; it will not be overwritten or released",
                ));
            }
            if !retained {
                record
                    .staging_ownership
                    .retain(|current| current != &ownership);
                if record
                    .checkpoint
                    .as_ref()
                    .is_some_and(|checkpoint| !checkpoint_matches_staging(record, checkpoint))
                {
                    record.checkpoint = None;
                }
            }
        } else if retained {
            if record.staging_ownership.len() >= 512 {
                return Err(AppError::conflict("The transfer staging ownership records reached their limit"));
            }
            record.staging_ownership.push(ownership);
        } else {
            return Ok(());
        }
        self.persist_recovery_record(record).await?;
        publish(&self.inner.events);
        Ok(())
    }

    async fn apply_progress(
        &self,
        id: &TransferId,
        update: TransferProgressUpdate,
    ) -> AppResult<()> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        let previous_destination = record.task.actual_destination().cloned();
        let previous_checkpoint = record.checkpoint.clone();
        match record.task.status() {
            TransferStatus::Transferring => {
                if let Some(destination) = update.actual_destination.clone().or_else(|| {
                    update
                        .checkpoint
                        .as_ref()
                        .map(|checkpoint| checkpoint.actual_destination.clone())
                }) {
                    record
                        .task
                        .select_actual_destination(destination)
                        .map_err(|_| AppError::conflict("The actual transfer target cannot change while it runs"))?;
                }
                let previous_bytes = record.task.bytes_transferred();
                record
                    .task
                    .record_progress(update.confirmed_bytes, update.total_bytes)
                    .map_err(|_| AppError::conflict("The confirmed transfer bytes are not contiguous"))?;
                update_progress_telemetry(record, previous_bytes, update.confirmed_bytes);
                if update.phase != TransferPhase::Committing {
                    record.phase = Some(update.phase);
                }
            }
            TransferStatus::Committing | TransferStatus::Cancelling => return Ok(()),
            TransferStatus::Connecting if update.confirmed_bytes == 0 => return Ok(()),
            _ => return Err(AppError::conflict("The transfer progress is beyond its current state")),
        }
        if let Some(checkpoint) = update.checkpoint
            && checkpoint_can_advance(record, &checkpoint, update.confirmed_bytes)
        {
            record.checkpoint = Some(checkpoint);
        }
        if previous_destination != record.task.actual_destination().cloned()
            || previous_checkpoint != record.checkpoint
        {
            self.persist_recovery_record(record).await?;
        }
        publish(&self.inner.events);
        Ok(())
    }

    async fn apply_commit_barrier(
        &self,
        id: &TransferId,
        destination: dustterm_domain::files::FileEndpoint,
        confirmed_bytes: u64,
        total_bytes: Option<u64>,
        checkpoint: Option<TransferCheckpoint>,
    ) -> AppResult<()> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        match record.task.status() {
            TransferStatus::Transferring => {
                let previous_bytes = record.task.bytes_transferred();
                record
                    .task
                    .record_progress(confirmed_bytes, total_bytes)
                    .map_err(|_| AppError::conflict("The final confirmed bytes do not match the transfer progress"))?;
                update_progress_telemetry(record, previous_bytes, confirmed_bytes);
                if let Some(checkpoint) = checkpoint {
                    if checkpoint.actual_destination != destination
                        || checkpoint.confirmed_bytes != checkpoint.source_revision.size
                        || checkpoint.source_revision.content_digest.is_none()
                        || !checkpoint_can_advance(record, &checkpoint, confirmed_bytes)
                    {
                        return Err(AppError::conflict("The checkpoint passed at commit failed validation"));
                    }
                    record.checkpoint = Some(checkpoint);
                }
                record
                    .task
                    .select_actual_destination(destination.clone())
                    .map_err(|_| AppError::conflict("The actual commit target cannot change"))?;
            }
            TransferStatus::Committing
                if record.task.commit_between_items()
                    && record.task.actual_destination() == Some(&destination)
                    && record.task.bytes_transferred() == confirmed_bytes
                    && total_bytes
                        .is_none_or(|total| record.summary().total_bytes == Some(total))
                    && checkpoint.is_none() => {}
            TransferStatus::Cancelling | TransferStatus::Cancelled => {
                return Err(AppError::cancelled("Transfer cancelled"));
            }
            _ => return Err(AppError::conflict("The transfer cannot enter the commit stage now")),
        }
        record
            .task
            .begin_commit(destination)
            .map_err(|_| AppError::conflict("The commit stage change is invalid"))?;
        if let Err(error) = self.persist_recovery_record(record).await {
            let _ = record.task.abort_unacknowledged_commit_item();
            return Err(error);
        }
        record.phase = Some(TransferPhase::Committing);
        publish(&self.inner.events);
        Ok(())
    }

    async fn apply_record_committed_entry(
        &self,
        id: &TransferId,
        committed_bytes: u64,
    ) -> AppResult<TransferCommitSummary> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        let summary = record
            .task
            .record_committed_entry(committed_bytes)
            .map_err(|_| AppError::conflict("There is no target item receipt to confirm"))?;
        record.checkpoint = None;
        record.phase = None;
        if record.task.status() == TransferStatus::Cancelling {
            record.cancellation.cancel();
        }
        self.persist_recovery_record(record).await?;
        publish(&self.inner.events);
        Ok(summary)
    }

    async fn apply_confirm_no_change(&self, id: &TransferId) -> AppResult<TransferCommitSummary> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        let summary = record
            .task
            .confirm_commit_item_unchanged()
            .map_err(|_| AppError::conflict("There is no side-effect-free commit item to confirm"))?;
        record.phase = None;
        if record.task.status() == TransferStatus::Cancelling {
            record.cancellation.cancel();
        }
        publish(&self.inner.events);
        Ok(summary)
    }

    async fn apply_finish_commit(&self, id: &TransferId) -> AppResult<TransferCommitSummary> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        if record
            .summary()
            .total_bytes
            .is_some_and(|total| record.task.bytes_transferred() != total)
        {
            return Err(AppError::conflict("Not all transfer bytes were confirmed before the commit receipt"));
        }
        let summary = record
            .task
            .finish_commit()
            .map_err(|_| AppError::conflict("Not all target item receipts finished, or the final barrier is duplicated"))?;
        record
            .task
            .complete()
            .map_err(|_| AppError::conflict("The final transfer result barrier is invalid"))?;
        record.commit_finalized = true;
        record.checkpoint = None;
        record.phase = None;
        publish(&self.inner.events);
        prune_history(
            &mut records,
            self.inner.options.max_history,
            &self.inner.drag_staging_ids,
            &self.inner.history_removal_epoch,
            &self.inner.events,
        );
        Ok(summary)
    }

    async fn apply_finish_no_changes(&self, id: &TransferId) -> AppResult<TransferCommitSummary> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        let summary = record
            .task
            .finish_no_changes()
            .map_err(|_| AppError::conflict("The no-change result does not match the directory transfer state"))?;
        record.checkpoint = None;
        record.no_changes_finalized = true;
        record.phase = None;
        publish(&self.inner.events);
        prune_history(
            &mut records,
            self.inner.options.max_history,
            &self.inner.drag_staging_ids,
            &self.inner.history_removal_epoch,
            &self.inner.events,
        );
        Ok(summary)
    }

    async fn apply_retain_cleanup_owner(
        &self,
        id: &TransferId,
        owner: Arc<dyn TransferResourceCleanup>,
    ) -> AppResult<()> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        if !is_terminal(record.task.status()) {
            return Err(AppError::conflict("Only a finished transfer can register a cleanup owner"));
        }
        if let Some(current) = &record.cleanup_owner {
            if !Arc::ptr_eq(current, &owner) {
                return Err(AppError::conflict("This transfer already has a different cleanup owner"));
            }
        } else {
            record.cleanup_owner = Some(owner);
        }
        self.persist_recovery_record(record).await?;
        publish(&self.inner.events);
        Ok(())
    }

    async fn apply_release_cleanup_owner(
        &self,
        id: &TransferId,
        owner: Arc<dyn TransferResourceCleanup>,
    ) -> AppResult<()> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        match record.cleanup_owner.as_ref() {
            Some(current) if Arc::ptr_eq(current, &owner) => {
                record.cleanup_owner = None;
                record.external_target_lease.take();
                self.persist_recovery_record(record).await?;
                publish(&self.inner.events);
            }
            Some(_) => return Err(AppError::conflict("The cleanup owner changed; the stale release receipt was refused")),
            None => return Ok(()),
        }
        prune_history(
            &mut records,
            self.inner.options.max_history,
            &self.inner.drag_staging_ids,
            &self.inner.history_removal_epoch,
            &self.inner.events,
        );
        Ok(())
    }

    async fn abort_unacknowledged_commit_item(&self, id: &TransferId) {
        let mut records = self.inner.records.lock().await;
        let Some(record) = records.get_mut(id) else {
            return;
        };
        if record.task.abort_unacknowledged_commit_item().is_ok() {
            record.phase = None;
            if record.task.status() == TransferStatus::Cancelling {
                record.cancellation.cancel();
            }
            publish(&self.inner.events);
        }
    }

    async fn apply_begin_transfer(
        &self,
        id: &TransferId,
        total_bytes: Option<u64>,
    ) -> AppResult<()> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        match record.task.status() {
            TransferStatus::Cancelling | TransferStatus::Cancelled => {
                return Err(AppError::cancelled("Transfer cancelled"));
            }
            TransferStatus::Connecting => {}
            _ => return Err(AppError::conflict("This transfer cannot start right now")),
        }
        record
            .task
            .begin_transferring(total_bytes)
            .map_err(|_| AppError::conflict("The transfer stage change is invalid"))?;
        record.phase = Some(TransferPhase::Preparing);
        record.progress_sample = Some((record.task.bytes_transferred(), Instant::now()));
        record.speed_bytes_per_second = 0;
        publish(&self.inner.events);
        Ok(())
    }

    async fn transition_connecting(&self, id: &TransferId) -> AppResult<()> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        if record.task.status() == TransferStatus::Cancelled {
            return Err(AppError::cancelled("Transfer cancelled"));
        }
        record
            .task
            .begin_connecting()
            .map_err(|_| AppError::conflict("The transfer cannot start right now"))?;
        record.phase = None;
        publish(&self.inner.events);
        Ok(())
    }

    async fn apply_idle_checkpoint(
        &self,
        id: &TransferId,
        update: &TransferProgressUpdate,
        checkpoint: TransferCheckpoint,
        actual_destination: Option<dustterm_domain::files::FileEndpoint>,
    ) -> AppResult<()> {
        let mut records = self.inner.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        let confirmed_bytes = record
            .task
            .bytes_transferred()
            .max(update.confirmed_bytes)
            .max(checkpoint.confirmed_bytes);
        if !matches!(
            record.task.status(),
            TransferStatus::Transferring | TransferStatus::Cancelling
        ) || record.task.request().kind != TransferKind::File
            || record.task.actual_destination() != Some(&checkpoint.actual_destination)
            || actual_destination
                .as_ref()
                .is_some_and(|destination| destination != &checkpoint.actual_destination)
            || update
                .actual_destination
                .as_ref()
                .is_some_and(|destination| destination != &checkpoint.actual_destination)
            || confirmed_bytes > checkpoint.source_revision.size
            || record
                .task
                .total_bytes()
                .is_some_and(|total| total != checkpoint.source_revision.size)
            || update
                .total_bytes
                .is_some_and(|total| total != checkpoint.source_revision.size)
            || !checkpoint_can_advance(record, &checkpoint, confirmed_bytes)
        {
            return Ok(());
        }
        let previous_bytes = record.task.bytes_transferred();
        let progress_result = if record.task.status() == TransferStatus::Cancelling {
            record.task.record_cancellation_checkpoint_progress(
                confirmed_bytes,
                Some(checkpoint.source_revision.size),
            )
        } else {
            record
                .task
                .record_progress(confirmed_bytes, Some(checkpoint.source_revision.size))
        };
        progress_result.map_err(|_| AppError::conflict("The confirmed bytes of the idle checkpoint do not match the transfer state"))?;
        update_progress_telemetry(record, previous_bytes, confirmed_bytes);
        record.checkpoint = Some(checkpoint);
        self.persist_recovery_record(record).await?;
        publish(&self.inner.events);
        Ok(())
    }

    async fn handle_idle(&self, id: &TransferId) -> IdleAction {
        let mut records = self.inner.records.lock().await;
        let Some(record) = records.get_mut(id) else {
            return IdleAction::Finished;
        };
        if record.task.commit_item_in_progress() {
            let _ = record.task.fail(
                TransferFailureKind::CommitUnknown,
                "It is unknown whether the target file was committed".to_owned(),
                false,
                false,
            );
            record.checkpoint = None;
            record.phase = None;
            publish(&self.inner.events);
            return IdleAction::Finished;
        }
        let checkpoint = record.checkpoint.clone().filter(|checkpoint| {
            valid_checkpoint(
                checkpoint,
                record.task.bytes_transferred(),
                record.task.actual_destination(),
            ) && record.task.actual_destination() == Some(&checkpoint.actual_destination)
                && record
                    .task
                    .total_bytes()
                    .is_none_or(|total| total == checkpoint.source_revision.size)
                && checkpoint_matches_staging(record, checkpoint)
        });
        if record.task.status() == TransferStatus::Cancelling {
            let _ = record.task.confirm_cancelled(checkpoint.is_some());
            if record.cleanup_owner.is_none() {
                record.external_target_lease.take();
            }
            record.phase = None;
            publish(&self.inner.events);
            return IdleAction::Finished;
        }
        if let Some(checkpoint) = checkpoint.clone()
            && record
                .task
                .begin_automatic_recovery_from_checkpoint(
                    checkpoint.confirmed_bytes,
                    Some(checkpoint.source_revision.size),
                )
                .is_ok()
        {
            record.checkpoint = Some(checkpoint);
            record.phase = None;
            record.progress_sample = None;
            record.speed_bytes_per_second = 0;
            record.last_progress_at = None;
            publish(&self.inner.events);
            return IdleAction::Recover;
        }
        let resumable = checkpoint.is_some();
        let _ = record.task.fail(
            TransferFailureKind::IdleTimeout,
            "The transfer has had no confirmed progress for a long time".to_owned(),
            true,
            resumable,
        );
        record.external_target_lease.take();
        record.phase = None;
        publish(&self.inner.events);
        IdleAction::Finished
    }

    async fn finish_success(&self, id: &TransferId, result: super::TransferExecutionResult) {
        let mut records = self.inner.records.lock().await;
        let Some(record) = records.get_mut(id) else {
            return;
        };
        record.phase = None;
        if record.commit_finalized {
            if record.task.status() != TransferStatus::Succeeded
                || record.task.actual_destination() != Some(&result.actual_destination)
            {
                tracing::error!(transfer_id = %id, "The final receipt was published, but the backend result does not match");
            }
            if record.cleanup_owner.is_none() {
                record.external_target_lease.take();
            }
            return;
        }
        if record.no_changes_finalized {
            if record.task.status() != TransferStatus::Unchanged
                || !result.unchanged
                || result.skipped
                || record.task.actual_destination() != Some(&result.actual_destination)
            {
                tracing::error!(transfer_id = %id, "The no-change barrier was published, but the backend result does not match");
            }
            if record.cleanup_owner.is_none() {
                record.external_target_lease.take();
            }
            return;
        }
        if result.skipped {
            if record.task.status() == TransferStatus::Cancelling {
                let _ = record.task.confirm_cancelled(false);
            } else if record.task.status() != TransferStatus::Transferring
                || record.task.bytes_transferred() != 0
                || record.task.actual_destination() != Some(&result.actual_destination)
                || record.task.skip().is_err()
            {
                let _ = record.task.fail(
                    TransferFailureKind::Internal,
                    "The skipped result does not match the transfer state".to_owned(),
                    false,
                    false,
                );
            }
            record.checkpoint = None;
            record.external_target_lease.take();
            publish(&self.inner.events);
            prune_history(
                &mut records,
                self.inner.options.max_history,
                &self.inner.drag_staging_ids,
                &self.inner.history_removal_epoch,
                &self.inner.events,
            );
            return;
        }
        let commit_unknown = record.task.commit_item_in_progress();
        let valid_result = record.task.status() == TransferStatus::Succeeded
            && record.task.actual_destination() == Some(&result.actual_destination)
            && result
                .total_bytes
                .is_none_or(|total| record.task.bytes_transferred() == total);
        if !valid_result {
            let kind = if commit_unknown {
                TransferFailureKind::CommitUnknown
            } else {
                TransferFailureKind::Internal
            };
            let _ = record
                .task
                .fail(kind, super::failure_message(kind).to_owned(), false, false);
            record.checkpoint = None;
            if kind != TransferFailureKind::CommitUnknown {
                record.external_target_lease.take();
            }
            publish(&self.inner.events);
            return;
        }
        record.external_target_lease.take();
    }

    async fn finish_failure(&self, id: &TransferId, failure: TransferExecutionFailure) {
        let mut records = self.inner.records.lock().await;
        let Some(record) = records.get_mut(id) else {
            return;
        };
        record.phase = None;
        if is_terminal(record.task.status()) {
            if let Some(owner) = failure.cleanup_state().cleanup_owner() {
                record.cleanup_owner = Some(owner);
            }
            let commit_unknown =
                record.task.failure_kind() == Some(TransferFailureKind::CommitUnknown);
            if record.cleanup_owner.is_none() && !commit_unknown {
                record.external_target_lease.take();
            }
            publish(&self.inner.events);
            return;
        }
        record.cleanup_owner = failure.cleanup_state().cleanup_owner();
        let failure_kind = if failure.kind() == TransferFailureKind::CommitUnknown
            && !record.task.commit_item_in_progress()
        {
            TransferFailureKind::Internal
        } else {
            failure.kind()
        };
        let safe_message = if failure_kind == failure.kind() {
            failure.safe_message()
        } else {
            super::failure_message(TransferFailureKind::Internal)
        };
        if failure_kind == TransferFailureKind::CommitUnknown {
            let _ = record.task.fail(
                TransferFailureKind::CommitUnknown,
                safe_message.to_owned(),
                false,
                false,
            );
            record.checkpoint = None;
        } else if record.task.status() == TransferStatus::Cancelling
            && failure.kind() != TransferFailureKind::CommitUnknown
            && failure.cleanup_state().is_released()
        {
            if !failure.resumable() {
                record.checkpoint = None;
            } else if let Some(checkpoint) = failure.checkpoint().cloned()
                && failure
                    .actual_destination()
                    .is_none_or(|destination| destination == &checkpoint.actual_destination)
                && checkpoint_can_advance(record, &checkpoint, checkpoint.confirmed_bytes)
            {
                record.checkpoint = Some(checkpoint);
            }
            let _ = record.task.confirm_cancelled(record.checkpoint.is_some());
        } else {
            if let Some(checkpoint) = failure.checkpoint().cloned()
                && failure
                    .actual_destination()
                    .is_none_or(|destination| destination == &checkpoint.actual_destination)
                && checkpoint_can_advance(record, &checkpoint, checkpoint.confirmed_bytes)
            {
                record.checkpoint = Some(checkpoint);
            }
            let _ = record.task.fail(
                failure_kind,
                safe_message.to_owned(),
                failure.retryable(),
                failure.resumable() && record.checkpoint.is_some(),
            );
        }
        if record.cleanup_owner.is_none() && failure_kind != TransferFailureKind::CommitUnknown {
            record.external_target_lease.take();
        }
        publish(&self.inner.events);
        prune_history(
            &mut records,
            self.inner.options.max_history,
            &self.inner.drag_staging_ids,
            &self.inner.history_removal_epoch,
            &self.inner.events,
        );
    }

    async fn finish_cancelled(
        &self,
        id: &TransferId,
        checkpoint: Option<TransferCheckpoint>,
        actual_destination: Option<dustterm_domain::files::FileEndpoint>,
    ) {
        let mut records = self.inner.records.lock().await;
        let Some(record) = records.get_mut(id) else {
            return;
        };
        record.phase = None;
        let commit_unknown = record.task.commit_item_in_progress()
            || record.task.failure_kind() == Some(TransferFailureKind::CommitUnknown);
        if record.task.commit_item_in_progress() {
            let _ = record.task.fail(
                TransferFailureKind::CommitUnknown,
                super::failure_message(TransferFailureKind::CommitUnknown).to_owned(),
                false,
                false,
            );
            record.checkpoint = None;
        } else if record.task.status() != TransferStatus::Cancelled {
            if let Some(destination) = actual_destination.as_ref()
                && matches!(
                    record.task.status(),
                    TransferStatus::Queued
                        | TransferStatus::Connecting
                        | TransferStatus::Transferring
                )
            {
                let _ = record.task.select_actual_destination(destination.clone());
            }
            if record.task.status() != TransferStatus::Cancelling {
                let _ = record.task.request_cancel();
            }
            if let Some(checkpoint) = checkpoint
                && actual_destination
                    .as_ref()
                    .is_none_or(|destination| destination == &checkpoint.actual_destination)
                && checkpoint_can_advance(record, &checkpoint, checkpoint.confirmed_bytes)
            {
                record.checkpoint = Some(checkpoint);
            }
            if record.task.status() == TransferStatus::Cancelling {
                let _ = record.task.confirm_cancelled(record.checkpoint.is_some());
            }
        }
        if !commit_unknown && record.cleanup_owner.is_none() {
            record.external_target_lease.take();
        }
        publish(&self.inner.events);
        prune_history(
            &mut records,
            self.inner.options.max_history,
            &self.inner.drag_staging_ids,
            &self.inner.history_removal_epoch,
            &self.inner.events,
        );
    }

    async fn record_worker_join_failure_until(
        &self,
        id: &TransferId,
        cancelled: bool,
        panicked: bool,
        deadline: Instant,
    ) -> AppResult<()> {
        let mut records = timeout_at(deadline, self.inner.records.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the transfer failure record"))?;
        let Some(record) = records.get_mut(id) else {
            return Ok(());
        };
        if is_terminal(record.task.status()) {
            return Ok(());
        }
        record.phase = None;
        let committing = record.task.commit_item_in_progress();
        let kind = if committing {
            TransferFailureKind::CommitUnknown
        } else {
            TransferFailureKind::Internal
        };
        let message = if committing {
            super::failure_message(TransferFailureKind::CommitUnknown)
        } else {
            "The transfer background task ended unexpectedly"
        };
        let _ = record.task.fail(kind, message.to_owned(), false, false);
        record.checkpoint = None;
        tracing::error!(transfer_id = %id, cancelled, panicked, "The unexpected exit of the transfer worker was recorded");
        publish(&self.inner.events);
        Ok(())
    }
}

fn publish(sender: &broadcast::Sender<TransferQueueEvent>) {
    let _ = sender.send(TransferQueueEvent::Changed);
}

fn is_cancelled_result<T>(result: &AppResult<T>) -> bool {
    matches!(
        result,
        Err(error) if error.public_code() == crate::PublicErrorCode::Cancelled
    )
}

fn is_terminal(status: TransferStatus) -> bool {
    matches!(
        status,
        TransferStatus::Succeeded
            | TransferStatus::Skipped
            | TransferStatus::Unchanged
            | TransferStatus::Failed
            | TransferStatus::Cancelled
    )
}

fn is_drag_record_in_directory(record: &TransferRecord, directory: &Path) -> bool {
    record.drag_staging
        && matches!(&record.task.request().destination, dustterm_domain::files::FileEndpoint::Local { path } if path.parent() == Some(directory))
}

fn is_removable_history_record(record: &TransferRecord) -> bool {
    is_terminal(record.task.status())
        && !(record.task.status() == TransferStatus::Cancelled && record.summary().resumable)
        && !record.drag_evidence_pending
        && record.cleanup_owner.is_none()
        && record.external_target_lease.is_none()
        && record.task.failure_kind() != Some(TransferFailureKind::CommitUnknown)
}

async fn cancellable_clear<T>(
    cancellation: &CancellationToken,
    operation: impl Future<Output = AppResult<T>>,
) -> AppResult<T> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(AppError::cancelled("Clearing transfer history was cancelled")),
        result = operation => result,
    }
}

fn external_host_for_request(request: &TransferRequest) -> AppResult<Option<HostId>> {
    let mut external_host = None;
    for endpoint in [&request.source, &request.destination] {
        let Some(host_id) = endpoint
            .host_id()
            .filter(|host_id| host_id.as_str().starts_with("external:"))
        else {
            continue;
        };
        if external_host
            .as_ref()
            .is_some_and(|existing: &HostId| existing != host_id)
        {
            return Err(AppError::unsupported("One transfer cannot mix two temporary external connections"));
        }
        external_host = Some(host_id.clone());
    }
    Ok(external_host)
}

fn has_activity(previous: &TransferProgressUpdate, next: &TransferProgressUpdate) -> bool {
    next.activity_sequence != previous.activity_sequence
}

fn update_progress_telemetry(
    record: &mut TransferRecord,
    previous_bytes: u64,
    confirmed_bytes: u64,
) {
    if confirmed_bytes <= previous_bytes {
        return;
    }

    let sampled_at = Instant::now();
    let (sample_bytes, sample_time) = record
        .progress_sample
        .unwrap_or((previous_bytes, sampled_at));
    let delta_bytes = confirmed_bytes.saturating_sub(sample_bytes);
    let elapsed_seconds = sampled_at
        .saturating_duration_since(sample_time)
        .as_secs_f64();
    if delta_bytes > 0 && elapsed_seconds > 0.0 {
        record.speed_bytes_per_second = ((delta_bytes as f64 / elapsed_seconds)
            .round()
            .min(u64::MAX as f64)) as u64;
    }
    record.progress_sample = Some((confirmed_bytes, sampled_at));
    record.last_progress_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64);
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_checkpoint(
    checkpoint: &TransferCheckpoint,
    confirmed_bytes: u64,
    actual_destination: Option<&dustterm_domain::files::FileEndpoint>,
) -> bool {
    let owner = checkpoint.staging_owner.as_str();
    checkpoint.confirmed_bytes <= confirmed_bytes
        && checkpoint.confirmed_bytes <= checkpoint.source_revision.size
        && valid_sha256(&checkpoint.confirmed_prefix_sha256)
        && checkpoint
            .source_revision
            .content_digest
            .as_deref()
            .is_none_or(|source_digest| {
                valid_sha256(source_digest)
                    && (checkpoint.confirmed_bytes != checkpoint.source_revision.size
                        || source_digest.eq_ignore_ascii_case(&checkpoint.confirmed_prefix_sha256))
            })
        && !owner.is_empty()
        && valid_staging_token(&checkpoint.staging_token)
        && !checkpoint
            .staging_destination
            .same_object(&checkpoint.actual_destination)
        && checkpoint
            .staging_destination
            .same_filesystem(&checkpoint.actual_destination)
        && same_parent_directory(
            &checkpoint.staging_destination,
            &checkpoint.actual_destination,
        )
        && actual_destination
            .is_none_or(|destination| destination == &checkpoint.actual_destination)
}

fn checkpoint_can_advance(
    record: &TransferRecord,
    checkpoint: &TransferCheckpoint,
    confirmed_bytes: u64,
) -> bool {
    if record.task.request().kind != TransferKind::File
        || record
            .task
            .total_bytes()
            .is_some_and(|total| total != checkpoint.source_revision.size)
        || !valid_checkpoint(
            checkpoint,
            confirmed_bytes,
            record.task.actual_destination(),
        )
        || !checkpoint_matches_staging(record, checkpoint)
    {
        return false;
    }
    let Some(previous) = &record.checkpoint else {
        return true;
    };
    let previous_revision = &previous.source_revision;
    let current_revision = &checkpoint.source_revision;
    previous_revision.size == current_revision.size
        && previous_revision.modified == current_revision.modified
        && previous_revision.permissions == current_revision.permissions
        && previous.staging_owner == checkpoint.staging_owner
        && previous.staging_token == checkpoint.staging_token
        && previous.staging_destination == checkpoint.staging_destination
        && previous.actual_destination == checkpoint.actual_destination
        && previous.confirmed_bytes <= checkpoint.confirmed_bytes
        && (previous.confirmed_bytes != checkpoint.confirmed_bytes
            || previous.confirmed_prefix_sha256 == checkpoint.confirmed_prefix_sha256)
        && match (
            previous_revision.content_digest.as_deref(),
            current_revision.content_digest.as_deref(),
        ) {
            (None, None) => true,
            (None, Some(_)) => checkpoint.confirmed_bytes == current_revision.size,
            (Some(previous), Some(current)) => previous == current,
            (Some(_), None) => false,
        }
}

fn checkpoint_matches_staging(record: &TransferRecord, checkpoint: &TransferCheckpoint) -> bool {
    record.staging_ownership.iter().any(|ownership| {
        ownership.staging_owner == checkpoint.staging_owner
            && ownership.staging_token == checkpoint.staging_token
            && ownership.staging_destination == checkpoint.staging_destination
            && ownership.actual_destination == checkpoint.actual_destination
    })
}

fn valid_staging_token(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn same_parent_directory(
    staging: &dustterm_domain::files::FileEndpoint,
    destination: &dustterm_domain::files::FileEndpoint,
) -> bool {
    use dustterm_domain::files::FileEndpoint;
    match (staging, destination) {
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
        (
            FileEndpoint::Container {
                host_id: left_host,
                runtime: left_runtime,
                container_id: left_id,
                path: left,
            },
            FileEndpoint::Container {
                host_id: right_host,
                runtime: right_runtime,
                container_id: right_id,
                path: right,
            },
        ) => {
            left_host == right_host
                && left_runtime == right_runtime
                && left_id == right_id
                && left.parent() == right.parent()
        }
        _ => false,
    }
}

fn prune_history(
    records: &mut BTreeMap<TransferId, TransferRecord>,
    max_history: usize,
    drag_staging_ids: &StdMutex<HashMap<TransferId, bool>>,
    history_removal_epoch: &AtomicU64,
    events: &broadcast::Sender<TransferQueueEvent>,
) {
    let mut terminal = records
        .iter()
        .filter(|(_, record)| {
            is_removable_history_record(record)
                && !record.worker_join_pending
                && record
                    .worker
                    .as_ref()
                    .is_none_or(|worker| worker.is_finished())
        })
        .map(|(id, record)| (record.sequence, id.clone()))
        .collect::<Vec<_>>();
    if terminal.len() <= max_history {
        return;
    }
    terminal.sort_unstable_by_key(|(sequence, _)| *sequence);
    let excess = terminal.len().saturating_sub(max_history);
    let mut markers = drag_staging_ids
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    for (_, id) in terminal.into_iter().take(excess) {
        records.remove(&id);
        markers.remove(&id);
    }
    history_removal_epoch.fetch_add(1, Ordering::Release);
    publish(events);
}

#[cfg(test)]
#[path = "../../tests/unit/private_queue.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/transfer_idle_checkpoint.rs"]
mod idle_checkpoint_tests;
