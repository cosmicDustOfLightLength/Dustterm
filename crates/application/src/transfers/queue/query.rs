//! Filters the queue by source without changing the stored source.

use std::collections::HashSet;

use dustterm_domain::{files::TransferSummary, identity::TransferId};
use tokio_util::sync::CancellationToken;

use super::TransferService;
use crate::{
    AppError, AppResult,
    transfers::{TransferQueryScope, TransferRecoveryRecord},
};

impl TransferService {
    pub async fn list_for_scope(&self, scope: &TransferQueryScope) -> Vec<TransferSummary> {
        if matches!(scope, TransferQueryScope::All) {
            return self.list().await;
        }
        let records = self.inner.records.lock().await;
        let mut ordered = records
            .values()
            .filter(|record| scope.matches_origin(record.origin.as_ref()))
            .collect::<Vec<_>>();
        ordered.sort_unstable_by_key(|record| std::cmp::Reverse(record.sequence));
        ordered.into_iter().map(|record| record.summary()).collect()
    }

    pub async fn get_for_scope(
        &self,
        id: &TransferId,
        scope: &TransferQueryScope,
    ) -> AppResult<TransferSummary> {
        let records = self.inner.records.lock().await;
        if matches!(scope, TransferQueryScope::All) {
            self.inner
                .drag_staging_ids
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .retain(|id, _| records.contains_key(id));
        }
        records
            .get(id)
            .filter(|record| scope.matches_origin(record.origin.as_ref()))
            .map(|record| record.summary())
            .ok_or_else(|| AppError::not_found("The transfer does not belong to the current query"))
    }

    pub async fn list_recovery_for_scope(
        &self,
        scope: &TransferQueryScope,
        cancellation: CancellationToken,
    ) -> AppResult<Vec<TransferRecoveryRecord>> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Querying the transfer recovery scope was cancelled"));
        }
        let mut records = tokio::select! {
            biased;
            _ = cancellation.cancelled() => {
                return Err(AppError::cancelled("Querying the transfer recovery scope was cancelled"));
            }
            records = self.list_recovery(cancellation.clone()) => records?,
        };
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Querying the transfer recovery scope was cancelled"));
        }
        let mut seen = HashSet::new();
        records.retain(|record| {
            scope.matches_origin(record.origin.as_ref()) && seen.insert(record.id.clone())
        });
        Ok(records)
    }
}
