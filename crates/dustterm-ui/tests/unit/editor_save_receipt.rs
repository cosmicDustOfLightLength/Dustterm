
use super::super::{EditorSaveFailureAction, EditorSaveSuccessAction};
use super::{save_failure_decision, save_success_action};

#[test]
fn before_commit_cancel_preserves_the_editor_and_cancels_close_followups() {
    let decision = save_failure_decision(true, false, false, true, true, true);

    assert_eq!(decision.action, EditorSaveFailureAction::PreserveWorkspace);
    assert!(!decision.arm_close_after_readback);
    assert!(decision.cancel_followup_intents);
}

#[test]
fn after_commit_success_keeps_the_editor_open_after_cancel_request() {
    assert_eq!(
        save_success_action(true, true, true, true, false),
        EditorSaveSuccessAction::KeepOpen
    );
}

#[test]
fn after_commit_unknown_does_not_reuse_cancelled_close_intent() {
    let decision = save_failure_decision(true, false, true, true, true, true);

    assert_eq!(decision.action, EditorSaveFailureAction::PreserveWorkspace);
    assert!(!decision.arm_close_after_readback);
    assert!(decision.cancel_followup_intents);
}

#[test]
fn uncancelled_unknown_close_requires_readback_before_removal() {
    let decision = save_failure_decision(false, false, true, true, false, false);

    assert_eq!(decision.action, EditorSaveFailureAction::PreserveWorkspace);
    assert!(decision.arm_close_after_readback);
    assert!(!decision.cancel_followup_intents);
}

#[test]
fn cancelled_conflict_does_not_continue_with_overwrite_confirmation() {
    let decision = save_failure_decision(true, true, false, true, false, false);

    assert_eq!(decision.action, EditorSaveFailureAction::PreserveWorkspace);
    assert!(!decision.arm_close_after_readback);
    assert!(decision.cancel_followup_intents);
}
