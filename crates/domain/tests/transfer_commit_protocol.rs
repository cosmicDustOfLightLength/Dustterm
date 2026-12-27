
use dustterm_domain::files::transfer_commit_protocol::{
    TransferCommitProtocol, TransferCommitTransitionError,
};

#[test]
fn confirmed_receipt_opens_cancellation_window_between_items() {
    let mut protocol = TransferCommitProtocol::default();
    protocol.begin_item().expect("first item starts");
    assert!(protocol.cancellation_is_deferred());
    protocol
        .record_confirmed_receipt(64)
        .expect("receipt is recorded");

    assert!(!protocol.cancellation_is_deferred());
    assert_eq!(protocol.summary().committed_entries(), 1);
    assert_eq!(protocol.summary().committed_bytes(), 64);
}

#[test]
fn cancel_waits_for_current_item_then_stops_following_items() {
    let mut protocol = TransferCommitProtocol::default();
    protocol.begin_item().expect("item starts");
    protocol.request_cancel();
    assert!(protocol.cancellation_requested());
    assert!(protocol.cancellation_is_deferred());

    protocol
        .record_confirmed_receipt(11)
        .expect("current item receipt resolves commit boundary");
    assert!(!protocol.cancellation_is_deferred());
    assert_eq!(
        protocol.begin_item(),
        Err(TransferCommitTransitionError::CancellationRequested),
    );
    assert_eq!(protocol.summary().committed_bytes(), 11);
}

#[test]
fn final_receipts_win_over_late_cancellation() {
    let mut protocol = TransferCommitProtocol::default();
    protocol.begin_item().expect("last item starts");
    protocol
        .record_confirmed_receipt(23)
        .expect("last item receipt");
    protocol.request_cancel();

    protocol
        .finish_receipts()
        .expect("backend confirms the full receipt set");
    assert!(protocol.is_finalized());
    assert!(protocol.cancellation_is_deferred());
    assert_eq!(protocol.summary().committed_bytes(), 23);
}

#[test]
fn final_receipt_barrier_rejects_empty_and_late_items() {
    let mut empty = TransferCommitProtocol::default();
    assert_eq!(
        empty.finish_receipts(),
        Err(TransferCommitTransitionError::NoConfirmedReceipt),
    );

    let mut protocol = TransferCommitProtocol::default();
    protocol.begin_item().expect("item starts");
    protocol
        .record_confirmed_receipt(0)
        .expect("empty file still has a commit receipt");
    protocol
        .finish_receipts()
        .expect("all receipts are complete");
    assert!(protocol.is_finalized());
    assert!(protocol.cancellation_is_deferred());
    assert_eq!(
        protocol.begin_item(),
        Err(TransferCommitTransitionError::AlreadyFinalized),
    );
    assert_eq!(
        protocol.finish_receipts(),
        Err(TransferCommitTransitionError::AlreadyFinalized),
    );
}

#[test]
fn unknown_receipt_does_not_count_current_item_or_allow_retry() {
    let mut protocol = TransferCommitProtocol::default();
    protocol.begin_item().expect("first item starts");
    protocol
        .record_confirmed_receipt(10)
        .expect("first item receipt");
    protocol.begin_item().expect("second item starts");
    protocol
        .mark_outcome_unknown()
        .expect("second item has unknown receipt");

    assert!(protocol.is_outcome_unknown());
    assert!(!protocol.can_retry_safely());
    assert_eq!(protocol.summary().committed_entries(), 1);
    assert_eq!(protocol.summary().committed_bytes(), 10);
    assert_eq!(
        protocol.finish_receipts(),
        Err(TransferCommitTransitionError::OutcomeUnknown),
    );
}

#[test]
fn receipt_requires_an_open_item_and_cannot_be_repeated() {
    let mut protocol = TransferCommitProtocol::default();
    assert_eq!(
        protocol.record_confirmed_receipt(8),
        Err(TransferCommitTransitionError::NoItemInProgress),
    );
    protocol.begin_item().expect("item starts");
    protocol
        .record_confirmed_receipt(8)
        .expect("first receipt accepted");
    assert_eq!(
        protocol.record_confirmed_receipt(8),
        Err(TransferCommitTransitionError::NoItemInProgress),
    );
}

#[test]
fn undelivered_commit_permission_can_be_aborted_without_unknown_result() {
    let mut protocol = TransferCommitProtocol::default();
    protocol.begin_item().expect("item reservation starts");
    protocol
        .abort_unacknowledged_item()
        .expect("undelivered permission is safely revoked");

    assert!(!protocol.item_in_progress());
    assert!(protocol.can_retry_safely());
    assert_eq!(protocol.summary().committed_entries(), 0);
}

#[test]
fn undelivered_permission_abort_preserves_racing_cancellation() {
    let mut protocol = TransferCommitProtocol::default();
    protocol.begin_item().expect("item reservation starts");
    protocol.request_cancel();
    protocol
        .abort_unacknowledged_item()
        .expect("no mutation was allowed before permission delivery");

    assert!(protocol.cancellation_requested());
    assert!(!protocol.item_in_progress());
    assert!(!protocol.can_retry_safely());
    assert_eq!(protocol.summary().committed_entries(), 0);
}

#[test]
fn concurrent_item_commit_is_rejected() {
    let mut protocol = TransferCommitProtocol::default();
    protocol.begin_item().expect("first item starts");
    assert_eq!(
        protocol.begin_item(),
        Err(TransferCommitTransitionError::ItemAlreadyInProgress),
    );
}
