//! Asks the real queue who owns a transfer before a workspace closes.

use std::collections::HashSet;

use dustterm_domain::files::{TransferFailureKind, TransferSummary};
use tokio_util::sync::CancellationToken;

use super::{TransferRecord, TransferService, is_terminal};
use crate::{
    AppError, AppResult,
    transfers::{TransferOrigin, TransferQueryScope},
};

impl TransferService {
    pub async fn origin_has_close_blockers(
        &self,
        origin: &TransferOrigin,
        cancellation: CancellationToken,
    ) -> AppResult<bool> {
        self.scope_has_close_blockers(&TransferQueryScope::origins([origin.clone()]), cancellation)
            .await
    }

    pub async fn scope_has_close_blockers(
        &self,
        scope: &TransferQueryScope,
        cancellation: CancellationToken,
    ) -> AppResult<bool> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Checking the transfer shutdown state was cancelled"));
        }
        let recovery = self
            .list_recovery_for_scope(scope, cancellation.clone())
            .await?;
        let records = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                return Err(AppError::cancelled("Checking the transfer shutdown state was cancelled"));
            }
            records = self.inner.records.lock() => records,
        };
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Checking the transfer shutdown state was cancelled"));
        }
        let live_records = records
            .values()
            .filter(|record| scope.matches_origin(record.origin.as_ref()))
            .collect::<Vec<_>>();
        let live_ids = live_records
            .iter()
            .map(|record| record.summary().id)
            .collect::<HashSet<_>>();
        if live_records
            .iter()
            .any(|record| live_transfer_blocks_close(record, self))
        {
            return Ok(true);
        }

        Ok(recovery
            .iter()
            .any(|record| recovery_orphan_blocks_close(record, &live_ids)))
    }
}

fn live_transfer_blocks_close(record: &TransferRecord, service: &TransferService) -> bool {
    let summary = record.summary();
    let worker_finished = record.attempt_finished
        && !record.worker_join_pending
        && record
            .worker
            .as_ref()
            .is_none_or(|worker| worker.is_finished());
    transfer_summary_blocks_close(
        &summary,
        worker_finished,
        service.is_drag_staging_pending_delivery(&summary.id),
    )
}

fn transfer_summary_blocks_close(
    summary: &TransferSummary,
    worker_finished: bool,
    pending_delivery: bool,
) -> bool {
    !worker_finished
        || !is_terminal(summary.status)
        || summary.cleanup_pending
        || summary.failure_kind == Some(TransferFailureKind::CommitUnknown)
        || summary.resumable
        || pending_delivery
}

fn recovery_orphan_blocks_close(
    record: &super::super::TransferRecoveryRecord,
    live_ids: &HashSet<dustterm_domain::identity::TransferId>,
) -> bool {
    !live_ids.contains(&record.id)
        && (!record.archived
            || record.cleanup_pending
            || record.checkpoint.is_some()
            || !record.staging_ownership.is_empty()
            || record.drag_staging)
}

#[cfg(test)]
#[path = "../../../tests/unit/transfer_close_guard.rs"]
mod tests;
