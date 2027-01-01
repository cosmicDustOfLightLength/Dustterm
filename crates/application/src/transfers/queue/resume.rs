//! Resuming under the same record: admission, ownership and saving before any write.

use dustterm_domain::{
    files::{TransferFailureKind, TransferKind, TransferSummary},
    identity::TransferId,
};
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;

use super::{
    ShutdownWorkerOwner, TransferRecord, TransferService, external_host_for_request, is_terminal,
    publish, valid_checkpoint,
};
use crate::{AppError, AppResult, platform::external_launch::ExternalTargetLease};

impl TransferService {
    pub async fn resume(&self, id: &TransferId) -> AppResult<TransferSummary> {
        self.resume_inner(id, None).await
    }

    pub async fn resume_with_external_target(
        &self,
        id: &TransferId,
        lease: &ExternalTargetLease,
    ) -> AppResult<TransferSummary> {
        self.resume_inner(id, Some(lease)).await
    }

    async fn resume_inner(
        &self,
        id: &TransferId,
        external_lease: Option<&ExternalTargetLease>,
    ) -> AppResult<TransferSummary> {
        let deadline = Instant::now() + self.inner.options.shutdown_timeout;
        let _shutdown = timeout_at(deadline, self.inner.shutdown_lock.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the transfer recovery lock"))?;
        let _intake = timeout_at(deadline, self.inner.intake_lock.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the transfer queue lock"))?;
        self.ensure_open()?;
        let mut workers = timeout_at(deadline, self.inner.shutdown_workers.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the transfer worker ownership lock"))?;
        {
            let mut records = timeout_at(deadline, self.inner.records.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the transfer record lock"))?;
            let record = records
                .get_mut(id)
                .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
            validate_resume_target(record, external_lease)?;
            if record.drag_staging {
                return Err(AppError::conflict("The drag-out preparation ended; drag again to create a new one"));
            }
            if !is_terminal(record.task.status()) {
                return Ok(record.summary());
            }
            validate_resume_record(record)?;
            let owned_count = workers
                .iter()
                .filter(|owner| worker_owner_id(owner) == id)
                .count();
            if owned_count > 1 || (owned_count != 0 && record.worker.is_some()) {
                return Err(AppError::infrastructure("The transfer worker is owned twice"));
            }
            if let Some(handle) = record.worker.take() {
                workers.push(ShutdownWorkerOwner::Running {
                    id: id.clone(),
                    handle,
                });
                record.worker_join_pending = true;
            } else if owned_count != 0 {
                record.worker_join_pending = true;
            }
        }

        if let Some(index) = workers
            .iter()
            .position(|owner| worker_owner_id(owner) == id)
        {
            let joined = match &mut workers[index] {
                ShutdownWorkerOwner::Running { handle, .. } => {
                    match timeout_at(deadline, &mut *handle).await {
                        Ok(result) => result,
                        Err(_) if handle.is_finished() => (&mut *handle).await,
                        Err(_) => {
                            return Err(AppError::timeout("The original transfer worker is still finishing; its handle was kept"));
                        }
                    }
                }
                ShutdownWorkerOwner::JoinFailed { .. } => {
                    return Err(AppError::infrastructure("The original transfer worker ended unexpectedly; the transfer cannot be resumed"));
                }
            };
            if let Err(error) = joined {
                let cancelled = error.is_cancelled();
                let panicked = error.is_panic();
                workers[index] = ShutdownWorkerOwner::JoinFailed {
                    id: id.clone(),
                    cancelled,
                    panicked,
                };
                self.record_worker_join_failure_until(id, cancelled, panicked, deadline)
                    .await?;
                return Err(AppError::infrastructure("The original transfer worker ended unexpectedly; the transfer cannot be resumed"));
            }
            workers.remove(index);
        }

        let mut records = timeout_at(deadline, self.inner.records.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the resume record lock"))?;
        let active_count = records
            .values()
            .filter(|record| !is_terminal(record.task.status()))
            .count();
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer does not exist"))?;
        record.worker_join_pending = false;
        validate_resume_target(record, external_lease)?;
        validate_resume_record(record)?;
        if !record.attempt_finished {
            return Err(AppError::conflict("The original transfer worker has not confirmed its exit; the transfer cannot be resumed"));
        }
        if active_count >= self.inner.options.max_queued + self.inner.options.max_concurrent {
            return Err(AppError::conflict("The transfer queue is full"));
        }
        let checkpoint = record
            .checkpoint
            .clone()
            .ok_or_else(|| AppError::conflict("The transfer has no trusted checkpoint"))?;
        let mut task = record.task.clone();
        task.resume_from_checkpoint(
            checkpoint.confirmed_bytes,
            Some(checkpoint.source_revision.size),
        )
        .map_err(|_| AppError::conflict("This transfer result cannot continue from the checkpoint"))?;
        let retained_lease = external_lease
            .map(ExternalTargetLease::retain)
            .transpose()?;
        let mut resumed = TransferRecord {
            task,
            origin: record.origin.clone(),
            drag_staging: record.drag_staging,
            drag_evidence_pending: record.drag_evidence_pending,
            checkpoint: Some(checkpoint),
            staging_ownership: record.staging_ownership.clone(),
            sftp_policy: record.sftp_policy,
            source_sftp: record.source_sftp.clone(),
            destination_sftp: record.destination_sftp.clone(),
            phase: None,
            effective_idle_timeout_seconds: record.effective_idle_timeout_seconds,
            speed_bytes_per_second: 0,
            last_progress_at: None,
            progress_sample: None,
            external_target_lease: retained_lease,
            cleanup_owner: None,
            cancellation: CancellationToken::new(),
            commit_finalized: false,
            no_changes_finalized: false,
            attempt_finished: false,
            worker: None,
            worker_join_pending: false,
            sequence: record.sequence,
            skipped: Default::default(),
        };
        timeout_at(deadline, self.persist_recovery_record(&resumed))
            .await
            .map_err(|_| AppError::timeout("Saving the resume data timed out"))??;
        let service = self.clone();
        let worker_id = id.clone();
        resumed.worker = Some(self.inner.runtime.spawn(async move {
            service.run_worker(worker_id).await;
        }));
        let summary = resumed.summary();
        *record = resumed;
        publish(&self.inner.events);
        Ok(summary)
    }
}

fn validate_resume_target(
    record: &TransferRecord,
    lease: Option<&ExternalTargetLease>,
) -> AppResult<()> {
    match (external_host_for_request(record.task.request())?, lease) {
        (Some(_), None) => Err(AppError::conflict("The temporary external target was released; connect it again before resuming")),
        (Some(host_id), Some(lease)) if lease.host_id() != &host_id => {
            Err(AppError::invalid("The resume target does not match the current temporary external connection"))
        }
        (None, Some(_)) => Err(AppError::invalid("The resume request uses no temporary external target")),
        _ => Ok(()),
    }
}

fn validate_resume_record(record: &TransferRecord) -> AppResult<()> {
    if record.task.failure_kind() == Some(TransferFailureKind::CommitUnknown) {
        return Err(AppError::outcome_unknown("The commit result is not confirmed; the transfer cannot be resumed safely"));
    }
    if record.cleanup_owner.is_some() {
        return Err(AppError::conflict("The transfer resource is not confirmed released; it cannot be resumed safely"));
    }
    if record.task.retry_successor().is_some() {
        return Err(AppError::conflict("This transfer already has a follow-up and cannot be resumed again"));
    }
    if !record.task.resumable() || record.task.request().kind != TransferKind::File {
        return Err(AppError::conflict("This transfer result cannot be resumed safely"));
    }
    let checkpoint = record
        .checkpoint
        .as_ref()
        .ok_or_else(|| AppError::conflict("The transfer has no trusted checkpoint"))?;
    if record.task.actual_destination() != Some(&checkpoint.actual_destination)
        || !valid_checkpoint(
            checkpoint,
            checkpoint.confirmed_bytes,
            record.task.actual_destination(),
        )
        || !record.staging_ownership.iter().any(|ownership| {
            ownership.staging_owner == checkpoint.staging_owner
                && ownership.staging_token == checkpoint.staging_token
                && ownership.staging_destination == checkpoint.staging_destination
                && ownership.actual_destination == checkpoint.actual_destination
        })
    {
        return Err(AppError::conflict("The transfer checkpoint does not match the staging ownership"));
    }
    Ok(())
}

fn worker_owner_id(owner: &ShutdownWorkerOwner) -> &TransferId {
    match owner {
        ShutdownWorkerOwner::Running { id, .. } | ShutdownWorkerOwner::JoinFailed { id, .. } => id,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/transfer_resume.rs"]
mod tests;
