
use super::{
    CloseGateAction, QuitDeferral, close_gate_action, quit_deferral,
    should_flush_settings_before_close,
};
use crate::features::preferences::{CloseRequest, DraftStatus};

#[test]
fn vault_and_profile_transactions_defer_quit() {
    assert_eq!(
        quit_deferral(false, true, None, None),
        Some(QuitDeferral::VaultOperation)
    );
    assert_eq!(
        quit_deferral(true, false, None, None),
        Some(QuitDeferral::ProfileOperation)
    );
}

#[test]
fn unknown_write_requires_readback_before_quit() {
    assert_eq!(
        quit_deferral(
            false,
            false,
            Some(DraftStatus::OutcomeUnknown),
            Some(DraftStatus::Saving),
        ),
        Some(QuitDeferral::OutcomeUnknown)
    );
    assert_eq!(
        quit_deferral(false, false, Some(DraftStatus::Saving), None),
        Some(QuitDeferral::Saving)
    );
}

#[test]
fn clean_or_dirty_ready_drafts_do_not_get_misclassified_as_busy() {
    assert_eq!(
        quit_deferral(false, false, Some(DraftStatus::Ready), None),
        None
    );
    assert_eq!(
        quit_deferral(false, false, Some(DraftStatus::Failed), None),
        None
    );
}

#[test]
fn navigation_close_gate_waits_confirms_or_proceeds_from_draft_state() {
    assert_eq!(
        close_gate_action(CloseRequest::WaitForSave, CloseRequest::CloseNow, false),
        CloseGateAction::Wait
    );
    assert_eq!(
        close_gate_action(CloseRequest::CloseNow, CloseRequest::ConfirmDiscard, false),
        CloseGateAction::ConfirmDiscard
    );
    assert_eq!(
        close_gate_action(CloseRequest::CloseNow, CloseRequest::CloseNow, true),
        CloseGateAction::ConfirmDiscard
    );
    assert_eq!(
        close_gate_action(CloseRequest::CloseNow, CloseRequest::CloseNow, false),
        CloseGateAction::Proceed
    );
}

#[test]
fn settings_close_flushes_only_valid_dirty_snapshots() {
    assert!(should_flush_settings_before_close(
        Some(DraftStatus::Ready),
        true,
        false
    ));
    assert!(should_flush_settings_before_close(
        Some(DraftStatus::Failed),
        true,
        false
    ));
    assert!(!should_flush_settings_before_close(
        Some(DraftStatus::Ready),
        true,
        true
    ));
    assert!(!should_flush_settings_before_close(
        Some(DraftStatus::Saving),
        true,
        false
    ));
    assert!(!should_flush_settings_before_close(
        Some(DraftStatus::OutcomeUnknown),
        true,
        false
    ));
    assert!(!should_flush_settings_before_close(
        Some(DraftStatus::Ready),
        false,
        false
    ));
}
