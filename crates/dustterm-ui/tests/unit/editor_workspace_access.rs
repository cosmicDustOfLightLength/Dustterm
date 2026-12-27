
use super::{
    clean_tab_can_reload_without_confirmation, editor_file_full_path,
    editor_tab_generation_matches, effective_readonly, user_reload_request_is_available,
};
use dustterm_domain::files::editor::EditorPhase;

#[test]
fn workspace_access_never_loosens_file_system_readonly() {
    assert!(effective_readonly(true, false));
    assert!(effective_readonly(false, true));
    assert!(!effective_readonly(false, false));
}

#[test]
fn user_reload_request_preserves_existing_confirmation_and_io_owners() {
    assert!(user_reload_request_is_available(
        false,
        false,
        false,
        [None]
    ));
    assert!(!user_reload_request_is_available(
        true,
        false,
        false,
        [None]
    ));
    assert!(!user_reload_request_is_available(
        false,
        true,
        false,
        [None]
    ));
    assert!(!user_reload_request_is_available(
        false,
        false,
        true,
        [None]
    ));
    assert!(!user_reload_request_is_available(
        false,
        false,
        false,
        [Some(EditorPhase::Saving)],
    ));
}

#[test]
fn clean_ready_reload_skips_confirmation_only_when_safe() {
    assert!(clean_tab_can_reload_without_confirmation(
        Some(EditorPhase::Ready),
        false,
        true,
        false,
        false,
    ));
    for (phase, dirty, has_editor, loading, close_pending) in [
        (Some(EditorPhase::Ready), true, true, false, false),
        (Some(EditorPhase::Ready), false, false, false, false),
        (Some(EditorPhase::Conflict), false, true, false, false),
        (Some(EditorPhase::OutcomeUnknown), false, true, false, false),
        (Some(EditorPhase::Failed), false, true, false, false),
        (Some(EditorPhase::Saving), false, true, false, false),
        (Some(EditorPhase::Ready), false, true, true, false),
        (Some(EditorPhase::Ready), false, true, false, true),
        (None, false, false, false, false),
    ] {
        assert!(!clean_tab_can_reload_without_confirmation(
            phase,
            dirty,
            has_editor,
            loading,
            close_pending,
        ));
    }
}

#[test]
fn another_tab_save_blocks_reload_confirmation_until_receipt_finishes() {
    assert!(!user_reload_request_is_available(
        false,
        false,
        false,
        [Some(EditorPhase::Saving), Some(EditorPhase::Ready)],
    ));
    assert!(user_reload_request_is_available(
        false,
        false,
        false,
        [Some(EditorPhase::Ready), Some(EditorPhase::Ready)],
    ));
}

#[test]
fn editor_tab_actions_require_the_captured_load_generation() {
    assert!(editor_tab_generation_matches(Some(7), 7));
    assert!(!editor_tab_generation_matches(Some(8), 7));
    assert!(!editor_tab_generation_matches(None, 7));
}

#[test]
fn editor_file_copy_path_uses_endpoint_path_only() {
    let endpoint = dustterm_domain::files::FileEndpoint::Remote {
        host_id: dustterm_domain::identity::HostId::parse("ssh-host-1")
            .expect("valid test host id"),
        path: dustterm_domain::files::RemotePath::parse("/srv/app/notes.txt")
            .expect("valid remote path"),
    };
    assert_eq!(
        editor_file_full_path(&endpoint).as_deref(),
        Some("/srv/app/notes.txt")
    );
}
