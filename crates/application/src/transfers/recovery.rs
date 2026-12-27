//! Recovery after a broken transfer stores only facts that can be checked, never connections or
//! passwords.

use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use dustterm_domain::{
    files::{FileEndpoint, TransferRequest},
    identity::TransferId,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::TransferCheckpoint;
use crate::{AppError, AppResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferRecoveryInspection {
    DestinationMatches,
    DestinationMissing,
    DestinationDiffers,
    Insufficient,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferStagingOwnership {
    pub staging_destination: FileEndpoint,
    pub actual_destination: FileEndpoint,
    pub staging_owner: TransferId,
    pub staging_token: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRecoveryRecord {
    pub id: TransferId,
    pub origin: Option<super::TransferOrigin>,
    pub request: TransferRequest,
    pub drag_staging: bool,
    pub actual_destination: Option<FileEndpoint>,
    pub checkpoint: Option<TransferCheckpoint>,
    pub staging_ownership: Vec<TransferStagingOwnership>,
    pub cleanup_pending: bool,
    pub commit_unknown: bool,
    pub inspection: TransferRecoveryInspection,
    pub archived: bool,
}

impl TransferRecoveryRecord {
    pub fn can_dismiss_without_live_task(&self) -> bool {
        !self.archived
            && !self.drag_staging
            && !self.cleanup_pending
            && !self.commit_unknown
            && self.checkpoint.is_none()
            && self.staging_ownership.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRecoveryPage {
    pub records: Vec<TransferRecoveryRecord>,
    pub next_cursor: Option<TransferId>,
}

pub const MAX_TRANSFER_ARCHIVE_PAGE_SIZE: usize = 100;

#[async_trait]
pub trait TransferRecoveryRepository: Send + Sync + 'static {
    async fn list(&self, cancellation: CancellationToken)
    -> AppResult<Vec<TransferRecoveryRecord>>;

    async fn upsert(
        &self,
        record: TransferRecoveryRecord,
        cancellation: CancellationToken,
    ) -> AppResult<()>;

    async fn remove(&self, id: &TransferId, cancellation: CancellationToken) -> AppResult<()>;

    async fn archive(&self, id: &TransferId, cancellation: CancellationToken) -> AppResult<()>;

    async fn list_archived(
        &self,
        cursor: Option<TransferId>,
        limit: usize,
        cancellation: CancellationToken,
    ) -> AppResult<TransferRecoveryPage>;
}

#[derive(Clone, Default)]
pub struct InMemoryTransferRecoveryRepository {
    records: Arc<Mutex<BTreeMap<TransferId, TransferRecoveryRecord>>>,
}

#[async_trait]
impl TransferRecoveryRepository for InMemoryTransferRecoveryRepository {
    async fn list(
        &self,
        cancellation: CancellationToken,
    ) -> AppResult<Vec<TransferRecoveryRecord>> {
        ensure_not_cancelled(&cancellation)?;
        Ok(self
            .records
            .lock()
            .await
            .values()
            .filter(|record| !record.archived)
            .cloned()
            .collect())
    }

    async fn upsert(
        &self,
        record: TransferRecoveryRecord,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        let mut records = self.records.lock().await;
        if record.archived
            || records
                .get(&record.id)
                .is_some_and(|current| current.archived)
        {
            return Err(AppError::conflict("Archived evidence cannot be overwritten by a transfer update"));
        }
        records.insert(record.id.clone(), record);
        Ok(())
    }

    async fn remove(&self, id: &TransferId, cancellation: CancellationToken) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        let mut records = self.records.lock().await;
        if records.get(id).is_some_and(|record| !record.archived) {
            records.remove(id);
        }
        Ok(())
    }

    async fn archive(&self, id: &TransferId, cancellation: CancellationToken) -> AppResult<()> {
        ensure_not_cancelled(&cancellation)?;
        let mut records = self.records.lock().await;
        let record = records
            .get_mut(id)
            .ok_or_else(|| AppError::not_found("The transfer recovery record does not exist"))?;
        record.archived = true;
        Ok(())
    }

    async fn list_archived(
        &self,
        cursor: Option<TransferId>,
        limit: usize,
        cancellation: CancellationToken,
    ) -> AppResult<TransferRecoveryPage> {
        ensure_not_cancelled(&cancellation)?;
        validate_archive_page_limit(limit)?;
        let records = self.records.lock().await;
        let mut page = records
            .values()
            .filter(|record| {
                record.archived && cursor.as_ref().is_none_or(|cursor| &record.id > cursor)
            })
            .take(limit + 1)
            .cloned()
            .collect::<Vec<_>>();
        let has_more = page.len() > limit;
        page.truncate(limit);
        let next_cursor = page
            .last()
            .filter(|_| has_more)
            .map(|record| record.id.clone());
        Ok(TransferRecoveryPage {
            records: page,
            next_cursor,
        })
    }
}

pub(crate) fn validate_archive_page_limit(limit: usize) -> AppResult<()> {
    if (1..=MAX_TRANSFER_ARCHIVE_PAGE_SIZE).contains(&limit) {
        Ok(())
    } else {
        Err(AppError::invalid("The archive page size must be 1–100"))
    }
}

fn ensure_not_cancelled(cancellation: &CancellationToken) -> AppResult<()> {
    if cancellation.is_cancelled() {
        Err(AppError::cancelled("The transfer recovery record action was cancelled"))
    } else {
        Ok(())
    }
}
