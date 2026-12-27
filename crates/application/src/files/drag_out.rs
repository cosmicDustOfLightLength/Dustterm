//! Dragging files out goes through the transfer queue; the system gets only finished files.

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dustterm_domain::{
    files::{
        ConflictPolicy, FileEndpoint, TransferFailureKind, TransferKind, TransferRequest,
        TransferStatus, TransferSummary,
    },
    identity::TransferId,
};
use tokio_util::sync::CancellationToken;

use crate::{
    AppError, AppResult,
    files::FileService,
    platform::external_launch::ExternalTargetLease,
    transfers::{TransferOrigin, TransferService},
};

#[async_trait::async_trait]
pub trait DragStaging: Send + Sync + 'static {
    fn path_for(&self, name: &str) -> AppResult<PathBuf>;

    fn directory(&self) -> PathBuf;

    fn preserve(&self);

    fn is_preserved(&self) -> bool;

    async fn cleanup(&self) -> AppResult<()>;
}

#[derive(Clone)]
pub struct DragOutSource {
    pub endpoint: FileEndpoint,
    pub name: String,
    pub kind: TransferKind,
    pub external_target_lease: Option<ExternalTargetLease>,
}

pub struct PreparedDragOut {
    pub paths: Vec<(PathBuf, bool)>,
    pub session: Arc<DragOutSession>,
}

pub struct DragOutSession {
    staging: Arc<dyn DragStaging>,
    transfers: TransferService,
    uncertain: AtomicBool,
    cleaned: AtomicBool,
    cleanup_lock: tokio::sync::Mutex<()>,
}

impl DragOutSession {
    pub fn directory(&self) -> PathBuf {
        self.staging.directory()
    }

    pub fn preserve(&self) {
        self.uncertain.store(true, Ordering::Release);
        self.staging.preserve();
    }

    pub async fn retain_unknown(&self) {
        self.preserve();
        self.transfers
            .expose_drag_staging_evidence(&self.directory())
            .await;
    }

    pub async fn cleanup(&self) -> AppResult<()> {
        let _cleanup = self.cleanup_lock.lock().await;
        if self.cleaned.load(Ordering::Acquire) {
            return Ok(());
        }
        if self.uncertain.load(Ordering::Acquire) {
            return Err(AppError::outcome_unknown("The drag-out result is unknown; the staging directory was kept"));
        }
        let directory = self.directory();
        if let Err(error) = self
            .transfers
            .validate_drag_staging_release(&directory)
            .await
        {
            self.retain_unknown().await;
            return Err(error);
        }
        if let Err(error) = self.staging.cleanup().await {
            self.retain_unknown().await;
            return Err(error);
        }
        if let Err(error) = self
            .transfers
            .release_drag_staging_evidence(&directory)
            .await
        {
            self.retain_unknown().await;
            return Err(error);
        }
        self.cleaned.store(true, Ordering::Release);
        Ok(())
    }

    pub fn is_preserved(&self) -> bool {
        self.staging.is_preserved()
    }

    pub fn is_uncertain(&self) -> bool {
        self.uncertain.load(Ordering::Acquire)
    }
}

pub async fn prepare_drag_out(
    files: FileService,
    transfers: TransferService,
    cancellation: CancellationToken,
    sources: Vec<DragOutSource>,
) -> AppResult<PreparedDragOut> {
    let captured = Arc::new(Mutex::new(None::<Arc<DragOutSession>>));
    let observed = captured.clone();
    let result =
        prepare_drag_out_observed(files, transfers, cancellation, sources, move |session| {
            *observed.lock().unwrap_or_else(|error| error.into_inner()) = Some(session);
        })
        .await;
    if result.is_err() {
        let session = captured
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Some(session) = session {
            let _ = session.cleanup().await;
        }
    }
    result
}

pub async fn prepare_drag_out_observed(
    files: FileService,
    transfers: TransferService,
    cancellation: CancellationToken,
    sources: Vec<DragOutSource>,
    on_staging: impl FnOnce(Arc<DragOutSession>) + Send,
) -> AppResult<PreparedDragOut> {
    prepare_drag_out_observed_inner(files, transfers, cancellation, sources, None, on_staging).await
}

pub async fn prepare_drag_out_observed_for_origin(
    files: FileService,
    transfers: TransferService,
    cancellation: CancellationToken,
    sources: Vec<DragOutSource>,
    origin: TransferOrigin,
    on_staging: impl FnOnce(Arc<DragOutSession>) + Send,
) -> AppResult<PreparedDragOut> {
    prepare_drag_out_observed_inner(
        files,
        transfers,
        cancellation,
        sources,
        Some(origin),
        on_staging,
    )
    .await
}

async fn prepare_drag_out_observed_inner(
    files: FileService,
    transfers: TransferService,
    cancellation: CancellationToken,
    sources: Vec<DragOutSource>,
    origin: Option<TransferOrigin>,
    on_staging: impl FnOnce(Arc<DragOutSession>) + Send,
) -> AppResult<PreparedDragOut> {
    if sources.is_empty() {
        return Err(AppError::invalid("There is no file or directory to drag out"));
    }
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("Dragging out the file was cancelled"));
    }

    let staging = files.create_drag_staging().await?;
    staging.preserve();
    let session = Arc::new(DragOutSession {
        staging: staging.clone(),
        transfers: transfers.clone(),
        uncertain: AtomicBool::new(false),
        cleaned: AtomicBool::new(false),
        cleanup_lock: tokio::sync::Mutex::new(()),
    });
    on_staging(session.clone());
    let mut destinations = HashSet::with_capacity(sources.len());
    let mut paths = Vec::with_capacity(sources.len());
    for source in sources {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Dragging out the file was cancelled"));
        }
        let path = staging.path_for(&source.name)?;
        if !destinations.insert(source.name.to_lowercase()) {
            return Err(AppError::conflict("The selected items have a name conflict on this computer"));
        }
        let destination = FileEndpoint::Local { path: path.clone() };
        let request = TransferRequest {
            source: source.endpoint,
            destination: destination.clone(),
            kind: source.kind,
            conflict_policy: ConflictPolicy::Skip,
            idle_timeout_seconds: None,
        };
        let mut subscription = transfers.subscribe();
        let summary = match &origin {
            Some(origin) => {
                transfers
                    .enqueue_drag_staging_for_origin(
                        request,
                        origin.clone(),
                        source.external_target_lease.as_ref(),
                    )
                    .await?
            }
            None => {
                transfers
                    .enqueue_drag_staging(request, source.external_target_lease.as_ref())
                    .await?
            }
        };
        let result = loop {
            if cancellation.is_cancelled() {
                break None;
            }
            match transfers.get_settled(&summary.id).await {
                Ok(Some(current)) => break Some(current),
                Ok(None) => {}
                Err(_) => break None,
            }
            if subscription.recv(cancellation.clone()).await.is_none() {
                break None;
            }
        };
        let Some(result) = result else {
            let result = cancel_and_drain(&transfers, &summary.id).await;
            if result.as_ref().is_none_or(transfer_cleanup_uncertain) {
                session.retain_unknown().await;
            }
            return Err(AppError::cancelled("Dragging out the file was cancelled or the transfer state is unavailable"));
        };
        if transfer_cleanup_uncertain(&result) {
            session.retain_unknown().await;
        }
        if result.status != TransferStatus::Succeeded
            || result.actual_destination.as_ref() != Some(&destination)
            || result.cleanup_pending
        {
            return Err(AppError::infrastructure(
                "The drag-out files are not fully staged; check the transfer list",
            ));
        }
        paths.push((path, source.kind == TransferKind::Directory));
    }
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("Dragging out the file was cancelled"));
    }
    Ok(PreparedDragOut { paths, session })
}

fn transfer_cleanup_uncertain(summary: &TransferSummary) -> bool {
    summary.cleanup_pending || summary.failure_kind == Some(TransferFailureKind::CommitUnknown)
}

async fn cancel_and_drain(transfers: &TransferService, id: &TransferId) -> Option<TransferSummary> {
    let mut subscription = transfers.subscribe();
    let _ = transfers.cancel(id).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        let cancellation = CancellationToken::new();
        loop {
            if let Some(summary) = transfers.get_settled(id).await.ok()? {
                return Some(summary);
            }
            subscription.recv(cancellation.clone()).await?;
        }
    })
    .await
    .ok()
    .flatten()
}
