//! Transfer limits, refreshing and clearing of finished transfers.

use std::collections::BTreeSet;

use gpui_kit::Context;
use dustterm_application::AppResult;
use dustterm_application::transfers::TransferOrigin;
use dustterm_domain::{
    files::{ConflictPolicy, TransferFailureKind, TransferStatus, TransferSummary},
    identity::TransferId,
};
use tokio_util::sync::CancellationToken;

use super::FilesPane;
use crate::locale;

pub(super) fn is_clearable_history(summary: &TransferSummary) -> bool {
    matches!(
        summary.status,
        TransferStatus::Succeeded
            | TransferStatus::Skipped
            | TransferStatus::Unchanged
            | TransferStatus::Failed
            | TransferStatus::Cancelled
    ) && summary.failure_kind != Some(TransferFailureKind::CommitUnknown)
        && !(summary.status == TransferStatus::Cancelled && summary.resumable)
}

pub(super) struct TransferQueueUi {
    pub(super) conflict_policy: ConflictPolicy,
    pub(super) history_expanded: bool,
    pub(super) list_scroll: gpui_kit::ScrollHandle,
    clear_completed_cancellation: Option<CancellationToken>,
    clear_completed_origin: Option<TransferOrigin>,
    pending_retries: BTreeSet<TransferId>,
    pending_cancels: BTreeSet<TransferId>,
    pending_discards: BTreeSet<TransferId>,
    pending_recovery_dismissals: BTreeSet<TransferId>,
    pub(super) recovery_list_loading: bool,
    pub(super) recovery_list_error: Option<String>,
    refresh_generation: u64,
    uncertain_refresh_pending: bool,
}

impl Default for TransferQueueUi {
    fn default() -> Self {
        Self {
            conflict_policy: ConflictPolicy::Rename,
            history_expanded: true,
            list_scroll: gpui_kit::ScrollHandle::new(),
            clear_completed_cancellation: None,
            clear_completed_origin: None,
            pending_retries: BTreeSet::new(),
            pending_cancels: BTreeSet::new(),
            pending_discards: BTreeSet::new(),
            pending_recovery_dismissals: BTreeSet::new(),
            recovery_list_loading: false,
            recovery_list_error: None,
            refresh_generation: 0,
            uncertain_refresh_pending: false,
        }
    }
}

impl TransferQueueUi {
    pub(super) fn mark_uncertain_transfer_change(&mut self) {
        self.uncertain_refresh_pending = true;
    }

    pub(super) fn take_uncertain_transfer_change(&mut self) -> bool {
        std::mem::take(&mut self.uncertain_refresh_pending)
    }

    pub(super) fn begin_transfer_refresh(&mut self) -> u64 {
        self.refresh_generation = self.refresh_generation.wrapping_add(1);
        self.recovery_list_loading = true;
        self.refresh_generation
    }

    pub(super) fn accepts_transfer_refresh(&self, generation: u64) -> bool {
        self.refresh_generation == generation
    }

    pub(super) fn finish_recovery_refresh(
        &mut self,
        generation: u64,
        result: AppResult<()>,
    ) -> bool {
        if !self.accepts_transfer_refresh(generation) {
            return false;
        }
        self.recovery_list_loading = false;
        match result {
            Ok(()) => self.recovery_list_error = None,
            Err(error) => self.recovery_list_error = Some(super::localized_error(&error)),
        }
        true
    }

    pub(super) fn begin_transfer_retry(&mut self, id: TransferId) -> bool {
        self.clear_completed_cancellation.is_none()
            && !self.pending_discards.contains(&id)
            && self.pending_retries.insert(id)
    }

    pub(super) fn finish_transfer_retry(&mut self, id: &TransferId) {
        self.pending_retries.remove(id);
    }

    pub(super) fn is_retrying_transfer(&self, id: &TransferId) -> bool {
        self.pending_retries.contains(id)
    }

    pub(super) fn begin_transfer_cancel(&mut self, id: TransferId) -> bool {
        self.pending_cancels.insert(id)
    }

    pub(super) fn finish_transfer_cancel(&mut self, id: &TransferId) {
        self.pending_cancels.remove(id);
    }

    pub(super) fn is_cancelling_transfer(&self, id: &TransferId) -> bool {
        self.pending_cancels.contains(id)
    }

    pub(super) fn begin_transfer_discard(&mut self, id: TransferId) -> bool {
        self.clear_completed_cancellation.is_none()
            && !self.pending_retries.contains(&id)
            && self.pending_discards.insert(id)
    }

    pub(super) fn finish_transfer_discard(&mut self, id: &TransferId) {
        self.pending_discards.remove(id);
    }

    pub(super) fn is_discarding_transfer(&self, id: &TransferId) -> bool {
        self.pending_discards.contains(id)
    }

    pub(super) fn has_pending_discard(&self) -> bool {
        !self.pending_discards.is_empty()
    }

    pub(super) fn begin_recovery_dismissal(&mut self, id: &TransferId) -> bool {
        self.pending_recovery_dismissals.insert(id.clone())
    }

    pub(super) fn finish_recovery_dismissal(&mut self, id: &TransferId) {
        self.pending_recovery_dismissals.remove(id);
    }

    pub(super) fn is_dismissing_recovery(&self, id: &TransferId) -> bool {
        self.pending_recovery_dismissals.contains(id)
    }

    pub(super) fn has_pending_recovery_dismissal(&self) -> bool {
        !self.pending_recovery_dismissals.is_empty()
    }

    pub(super) fn has_pending_retry(&self) -> bool {
        !self.pending_retries.is_empty()
    }

    pub(super) fn is_clearing_history(&self) -> bool {
        self.clear_completed_cancellation.is_some()
    }

    pub(super) fn begin_clear_completed_history(&mut self) -> Option<CancellationToken> {
        if self.is_clearing_history() || self.has_pending_retry() || self.has_pending_discard() {
            return None;
        }
        let cancellation = CancellationToken::new();
        self.clear_completed_cancellation = Some(cancellation.clone());
        Some(cancellation)
    }

    pub(super) fn finish_clear_completed_history(&mut self) -> bool {
        self.clear_completed_origin = None;
        self.clear_completed_cancellation.take().is_some()
    }

    pub(super) fn cancel_clear_completed_history(&self) -> bool {
        let Some(cancellation) = self.clear_completed_cancellation.as_ref() else {
            return false;
        };
        cancellation.cancel();
        true
    }

    pub(super) fn is_clearing_for_origin(&self, origin: Option<&TransferOrigin>) -> bool {
        self.clear_completed_cancellation.is_some()
            && self.clear_completed_origin.as_ref() == origin
    }
}

impl Drop for TransferQueueUi {
    fn drop(&mut self) {
        if let Some(cancellation) = self.clear_completed_cancellation.as_ref() {
            cancellation.cancel();
        }
    }
}

impl FilesPane {
    pub(super) fn set_conflict_policy(&mut self, policy: ConflictPolicy, cx: &mut Context<Self>) {
        self.queue.conflict_policy = policy;
        cx.notify();
    }

    pub(super) fn toggle_transfer_history(&mut self, cx: &mut Context<Self>) {
        self.queue.history_expanded = !self.queue.history_expanded;
        cx.notify();
    }

    pub(crate) fn reveal_transfer_queue(&mut self, cx: &mut Context<Self>) {
        self.queue.history_expanded = true;
        self.reload_transfers(cx);
        cx.notify();
    }

    pub(super) fn clear_completed_transfer_history(&mut self, cx: &mut Context<Self>) {
        let dustterm_application::transfers::TransferQueryScope::Origins(origins) =
            self.current_source_scope.clone()
        else {
            return;
        };
        if origins.is_empty()
            || matches!(
                self.transfer_query_scope,
                dustterm_application::transfers::TransferQueryScope::All
            )
        {
            return;
        }
        let result_origin = self.transfer_origin.clone();
        let origin = self.transfer_origin.clone();
        let Some(cancellation) = self.queue.begin_clear_completed_history() else {
            self.status =
                Some(locale::text("Transfer history is already being cleared.").to_string());
            cx.notify();
            return;
        };
        self.queue.clear_completed_origin = origin;
        let transfers = self.transfers.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |task_cancellation| async move {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
                    let cleanup = async {
                        for summary in transfers.list_for_scope(&dustterm_application::transfers::TransferQueryScope::origins(origins.clone())).await {
                            if summary.cleanup_pending
                                && is_clearable_history(&summary)
                                && !transfers.is_drag_staging_pending_delivery(&summary.id)
                            {
                                transfers.retry_cleanup_until(&summary.id, deadline.into()).await?;
                            }
                        }
                        Ok::<(), dustterm_application::AppError>(())
                    };
                    task_cancellation.run_until_cancelled(cleanup).await
                        .ok_or_else(|| dustterm_application::AppError::cancelled("Clearing transfer history was cancelled"))??;
                    for origin in origins {
                        transfers.dismiss_completed_for_origin(&origin, task_cancellation.clone()).await?;
                    }
                    Ok(())
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |pane, cx| {
                    pane.queue.finish_clear_completed_history();
                    if pane.transfer_origin != result_origin {
                        pane.reload_transfers(cx);
                        return;
                    }
                    pane.status = match result {
                        Ok(_) => {
                            pane.status_details_expanded = false;
                            None
                        }
                        Err(error)
                            if error.public_code()
                                == dustterm_application::PublicErrorCode::Cancelled =>
                        {
                            Some(locale::text(
                                "History cleanup was cancelled; tasks needing review or resource cleanup remain.",
                            )
                            .to_string())
                        }
                        Err(error) => Some(crate::features::files::localized_error(&error)),
                    };
                    pane.reload_transfers(cx);
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn cancel_completed_transfer_history(&mut self, cx: &mut Context<Self>) {
        if self
            .queue
            .is_clearing_for_origin(self.transfer_origin.as_ref())
            && self.queue.cancel_clear_completed_history()
        {
            self.status = Some(
                locale::text("History cleanup cancellation requested; confirming queue state.")
                    .to_string(),
            );
            cx.notify();
        }
    }

    pub(super) fn discard_paused_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        if !self.queue.begin_transfer_discard(id.clone()) {
            return;
        }
        let scope = self.transfer_query_scope.clone();
        let result_scope = scope.clone();
        let result_origin = self.transfer_origin.clone();
        let result_generation = self.transfer_query_generation;
        let transfers = self.transfers.clone();
        let executor = self.executor.clone();
        let discard_id = id.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    let summary = transfers.get_for_scope(&discard_id, &scope).await?;
                    if summary.status != TransferStatus::Cancelled || !summary.resumable {
                        return Err(dustterm_application::AppError::conflict(
                            "This transfer is no longer paused, so it cannot be discarded",
                        ));
                    }
                    if summary.cleanup_pending {
                        let deadline =
                            std::time::Instant::now() + std::time::Duration::from_secs(30);
                        cancellation
                            .run_until_cancelled(
                                transfers.retry_cleanup_until(&discard_id, deadline.into()),
                            )
                            .await
                            .ok_or_else(|| {
                                dustterm_application::AppError::cancelled("Discarding the paused transfer was cancelled")
                            })??;
                    }
                    transfers.archive_recovery(&discard_id, cancellation).await
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |pane, cx| {
                    pane.queue.finish_transfer_discard(&id);
                    if pane.transfer_query_scope != result_scope
                        || pane.transfer_origin != result_origin
                        || pane.transfer_query_generation != result_generation
                    {
                        pane.reload_transfers(cx);
                        cx.notify();
                        return;
                    }
                    pane.status = match result {
                        Ok(()) => None,
                        Err(error) => Some(crate::features::files::localized_error(&error)),
                    };
                    pane.reload_transfers(cx);
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn dismiss_transfer_recovery(&mut self, id: TransferId, cx: &mut Context<Self>) {
        if !self.queue.begin_recovery_dismissal(&id) {
            return;
        }
        let result_origin = self.transfer_origin.clone();
        let transfers = self.transfers.clone();
        let executor = self.executor.clone();
        let dismiss_id = id.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    transfers.archive_recovery(&dismiss_id, cancellation).await
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |pane, cx| {
                    pane.queue.finish_recovery_dismissal(&id);
                    if pane.transfer_origin != result_origin {
                        pane.reload_transfers(cx);
                        cx.notify();
                        return;
                    }
                    pane.status = match result {
                        Ok(()) => None,
                        Err(error) => Some(crate::features::files::localized_error(&error)),
                    };
                    pane.reload_transfers(cx);
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/files_transfer_queue_state.rs"]
mod tests;
