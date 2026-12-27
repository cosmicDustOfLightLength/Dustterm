//! Commit state of each item in a transfer: receipts, the time when it can be cancelled and the
//! final result.

use crate::files::transfer_outcome::{TransferCommitSummary, TransferCommitSummaryOverflow};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitPhase {
    Ready,
    ItemInProgress,
    BetweenItems,
    Finalized,
    OutcomeUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferCommitTransitionError {
    ItemAlreadyInProgress,
    NoItemInProgress,
    CancellationRequested,
    NoConfirmedReceipt,
    NoChangesNotAllowed,
    AlreadyFinalized,
    OutcomeUnknown,
    SummaryOverflow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferCommitProtocol {
    phase: CommitPhase,
    summary: TransferCommitSummary,
    cancel_requested: bool,
}

impl Default for TransferCommitProtocol {
    fn default() -> Self {
        Self {
            phase: CommitPhase::Ready,
            summary: TransferCommitSummary::empty(),
            cancel_requested: false,
        }
    }
}

impl TransferCommitProtocol {
    pub fn begin_item(&mut self) -> Result<(), TransferCommitTransitionError> {
        if self.cancel_requested {
            return Err(TransferCommitTransitionError::CancellationRequested);
        }
        match self.phase {
            CommitPhase::Ready | CommitPhase::BetweenItems => {
                self.phase = CommitPhase::ItemInProgress;
                Ok(())
            }
            CommitPhase::ItemInProgress => {
                Err(TransferCommitTransitionError::ItemAlreadyInProgress)
            }
            CommitPhase::Finalized => Err(TransferCommitTransitionError::AlreadyFinalized),
            CommitPhase::OutcomeUnknown => Err(TransferCommitTransitionError::OutcomeUnknown),
        }
    }

    pub fn request_cancel(&mut self) {
        if !matches!(
            self.phase,
            CommitPhase::Finalized | CommitPhase::OutcomeUnknown
        ) {
            self.cancel_requested = true;
        }
    }

    pub fn record_confirmed_receipt(
        &mut self,
        committed_bytes: u64,
    ) -> Result<TransferCommitSummary, TransferCommitTransitionError> {
        if self.phase != CommitPhase::ItemInProgress {
            return Err(TransferCommitTransitionError::NoItemInProgress);
        }
        let mut next = self.summary;
        next.record_confirmed_entry(committed_bytes)
            .map_err(|TransferCommitSummaryOverflow| {
                TransferCommitTransitionError::SummaryOverflow
            })?;
        self.summary = next;
        self.phase = CommitPhase::BetweenItems;
        Ok(self.summary)
    }

    pub fn confirm_item_unchanged(
        &mut self,
    ) -> Result<TransferCommitSummary, TransferCommitTransitionError> {
        if self.phase != CommitPhase::ItemInProgress {
            return Err(TransferCommitTransitionError::NoItemInProgress);
        }
        self.phase = if self.summary.is_empty() {
            CommitPhase::Ready
        } else {
            CommitPhase::BetweenItems
        };
        Ok(self.summary)
    }

    pub fn abort_unacknowledged_item(
        &mut self,
    ) -> Result<TransferCommitSummary, TransferCommitTransitionError> {
        if self.phase != CommitPhase::ItemInProgress {
            return Err(TransferCommitTransitionError::NoItemInProgress);
        }
        self.phase = if self.summary.is_empty() {
            CommitPhase::Ready
        } else {
            CommitPhase::BetweenItems
        };
        Ok(self.summary)
    }

    pub fn finish_receipts(
        &mut self,
    ) -> Result<TransferCommitSummary, TransferCommitTransitionError> {
        match self.phase {
            CommitPhase::BetweenItems if !self.summary.is_empty() => {
                self.phase = CommitPhase::Finalized;
                Ok(self.summary)
            }
            CommitPhase::Ready | CommitPhase::BetweenItems => {
                Err(TransferCommitTransitionError::NoConfirmedReceipt)
            }
            CommitPhase::ItemInProgress => {
                Err(TransferCommitTransitionError::ItemAlreadyInProgress)
            }
            CommitPhase::Finalized => Err(TransferCommitTransitionError::AlreadyFinalized),
            CommitPhase::OutcomeUnknown => Err(TransferCommitTransitionError::OutcomeUnknown),
        }
    }

    pub fn finish_no_changes(
        &mut self,
    ) -> Result<TransferCommitSummary, TransferCommitTransitionError> {
        if self.cancel_requested {
            return Err(TransferCommitTransitionError::CancellationRequested);
        }
        match self.phase {
            CommitPhase::Ready if self.summary.is_empty() => {
                self.phase = CommitPhase::Finalized;
                Ok(self.summary)
            }
            CommitPhase::ItemInProgress => {
                Err(TransferCommitTransitionError::ItemAlreadyInProgress)
            }
            CommitPhase::Finalized => Err(TransferCommitTransitionError::AlreadyFinalized),
            CommitPhase::OutcomeUnknown => Err(TransferCommitTransitionError::OutcomeUnknown),
            CommitPhase::Ready | CommitPhase::BetweenItems => {
                Err(TransferCommitTransitionError::NoChangesNotAllowed)
            }
        }
    }

    pub fn mark_outcome_unknown(
        &mut self,
    ) -> Result<TransferCommitSummary, TransferCommitTransitionError> {
        if self.phase != CommitPhase::ItemInProgress {
            return Err(TransferCommitTransitionError::NoItemInProgress);
        }
        self.phase = CommitPhase::OutcomeUnknown;
        Ok(self.summary)
    }

    pub const fn cancellation_is_deferred(self) -> bool {
        matches!(
            self.phase,
            CommitPhase::ItemInProgress | CommitPhase::Finalized | CommitPhase::OutcomeUnknown
        )
    }

    pub const fn cancellation_requested(self) -> bool {
        self.cancel_requested
    }

    pub const fn item_in_progress(self) -> bool {
        matches!(self.phase, CommitPhase::ItemInProgress)
    }

    pub const fn between_items(self) -> bool {
        matches!(self.phase, CommitPhase::BetweenItems)
    }

    pub const fn can_retry_safely(self) -> bool {
        !self.cancel_requested
            && !matches!(
                self.phase,
                CommitPhase::ItemInProgress | CommitPhase::Finalized | CommitPhase::OutcomeUnknown
            )
            && self.summary.is_empty()
    }

    pub const fn summary(self) -> TransferCommitSummary {
        self.summary
    }

    pub const fn is_finalized(self) -> bool {
        matches!(self.phase, CommitPhase::Finalized)
    }

    pub const fn is_outcome_unknown(self) -> bool {
        matches!(self.phase, CommitPhase::OutcomeUnknown)
    }
}
