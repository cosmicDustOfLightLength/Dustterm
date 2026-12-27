//! Decides whether the editor may close.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditorQuitGate {
    Ready,
    WaitingForLoad,
    WaitingForSave,
    ReadbackRequired,
    ConfirmUnsaved,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditorSaveSuccessAction {
    KeepOpen,
    ConfirmClose,
    ConfirmQuit,
    Close,
    CloseAndQuit,
    ContinueQuit,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditorSaveFailureAction {
    PreserveWorkspace,
    CancelQuitIntent,
    ConfirmOverwrite,
}

pub fn evaluate_editor_quit_gate(
    loading: bool,
    saving: bool,
    readback_required: bool,
    dirty: bool,
) -> EditorQuitGate {
    if loading {
        EditorQuitGate::WaitingForLoad
    } else if saving {
        EditorQuitGate::WaitingForSave
    } else if readback_required {
        EditorQuitGate::ReadbackRequired
    } else if dirty {
        EditorQuitGate::ConfirmUnsaved
    } else {
        EditorQuitGate::Ready
    }
}

pub fn editor_save_success_action(
    close_after_success: bool,
    quit_after_success: bool,
    quit_flow: bool,
    dirty_after_success: bool,
) -> EditorSaveSuccessAction {
    let should_quit = quit_after_success || quit_flow;
    if dirty_after_success {
        if should_quit {
            EditorSaveSuccessAction::ConfirmQuit
        } else if close_after_success {
            EditorSaveSuccessAction::ConfirmClose
        } else {
            EditorSaveSuccessAction::KeepOpen
        }
    } else if close_after_success && should_quit {
        EditorSaveSuccessAction::CloseAndQuit
    } else if close_after_success {
        EditorSaveSuccessAction::Close
    } else if should_quit {
        EditorSaveSuccessAction::ContinueQuit
    } else {
        EditorSaveSuccessAction::KeepOpen
    }
}

pub fn editor_save_failure_action(
    conflict: bool,
    close_after_success: bool,
    quit_after_success: bool,
    quit_flow: bool,
) -> EditorSaveFailureAction {
    if conflict && (close_after_success || quit_after_success || quit_flow) {
        EditorSaveFailureAction::ConfirmOverwrite
    } else if quit_flow || quit_after_success {
        EditorSaveFailureAction::CancelQuitIntent
    } else {
        EditorSaveFailureAction::PreserveWorkspace
    }
}
