
use dustterm_ui::features::editor::{
    EditorQuitGate, EditorSaveFailureAction, EditorSaveSuccessAction, editor_save_failure_action,
    editor_save_success_action, evaluate_editor_quit_gate,
};

#[test]
fn loading_blocks_fast_quit() {
    assert_eq!(
        evaluate_editor_quit_gate(true, false, false, false),
        EditorQuitGate::WaitingForLoad
    );
}

#[test]
fn saving_waits_for_a_definite_result() {
    assert_eq!(
        evaluate_editor_quit_gate(false, true, false, false),
        EditorQuitGate::WaitingForSave
    );
}

#[test]
fn failed_save_keeps_dirty_content_on_the_confirmation_path() {
    assert_eq!(
        evaluate_editor_quit_gate(false, false, false, true),
        EditorQuitGate::ConfirmUnsaved
    );
}

#[test]
fn save_failure_preserves_only_explicit_conflict_resolution_intent() {
    assert_eq!(
        editor_save_failure_action(false, false, false, true),
        EditorSaveFailureAction::CancelQuitIntent
    );
    assert_eq!(
        editor_save_failure_action(false, false, true, false),
        EditorSaveFailureAction::CancelQuitIntent
    );
    assert_eq!(
        editor_save_failure_action(false, false, false, false),
        EditorSaveFailureAction::PreserveWorkspace
    );
    assert_eq!(
        editor_save_failure_action(true, true, false, false),
        EditorSaveFailureAction::ConfirmOverwrite
    );
    assert_eq!(
        editor_save_failure_action(true, false, true, false),
        EditorSaveFailureAction::ConfirmOverwrite
    );
    assert_eq!(
        editor_save_failure_action(true, false, false, true),
        EditorSaveFailureAction::ConfirmOverwrite
    );
    assert_eq!(
        editor_save_failure_action(true, false, false, false),
        EditorSaveFailureAction::PreserveWorkspace
    );
}

#[test]
fn clean_idle_workspace_can_quit_immediately() {
    assert_eq!(
        evaluate_editor_quit_gate(false, false, false, false),
        EditorQuitGate::Ready
    );
}

#[test]
fn unknown_save_result_requires_readback_before_quit() {
    assert_eq!(
        evaluate_editor_quit_gate(false, false, true, false),
        EditorQuitGate::ReadbackRequired
    );
    assert_eq!(
        evaluate_editor_quit_gate(true, false, true, false),
        EditorQuitGate::WaitingForLoad
    );
}

#[test]
fn edits_made_during_save_require_a_fresh_close_decision() {
    assert_eq!(
        editor_save_success_action(true, false, false, true),
        EditorSaveSuccessAction::ConfirmClose
    );
    assert_eq!(
        editor_save_success_action(true, true, true, true),
        EditorSaveSuccessAction::ConfirmQuit
    );
    assert_eq!(
        editor_save_success_action(false, false, true, true),
        EditorSaveSuccessAction::ConfirmQuit
    );
}

#[test]
fn clean_save_completion_honors_the_requested_flow() {
    assert_eq!(
        editor_save_success_action(true, false, false, false),
        EditorSaveSuccessAction::Close
    );
    assert_eq!(
        editor_save_success_action(true, true, true, false),
        EditorSaveSuccessAction::CloseAndQuit
    );
    assert_eq!(
        editor_save_success_action(false, false, true, false),
        EditorSaveSuccessAction::ContinueQuit
    );
    assert_eq!(
        editor_save_success_action(false, false, false, false),
        EditorSaveSuccessAction::KeepOpen
    );
}
