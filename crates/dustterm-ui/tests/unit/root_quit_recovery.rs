
use gpui_kit::SharedString;
use dustterm_application::platform::window_state::ClosePolicy;

use super::{
    HostShutdownPresentation, RootHostLifecycle, can_retry_exit,
    host_shutdown_presentation_for_role, quit_preparation_is_running,
    window_close_policy, workspace_quit_preparation_failure, workspace_quit_preparation_in_flight,
};

fn host_shutdown_presentation(
    requested: bool,
    lifecycle: RootHostLifecycle,
    failure: Option<&SharedString>,
) -> Option<HostShutdownPresentation> {
    host_shutdown_presentation_for_role(requested, lifecycle, failure, false)
}

#[test]
fn preparing_or_cancelled_quit_keeps_the_normal_workbench() {
    for lifecycle in [RootHostLifecycle::Running, RootHostLifecycle::Stopping] {
        assert!(host_shutdown_presentation(false, lifecycle, None).is_none());
    }
    assert_eq!(
        window_close_policy(false, true, false),
        ClosePolicy::HideToTray
    );
    assert_eq!(
        window_close_policy(false, false, false),
        ClosePolicy::RequestQuit
    );
}

#[test]
fn every_failed_host_terminal_state_can_retry_exit_without_becoming_usable() {
    for lifecycle in [
        RootHostLifecycle::StopFailed,
    ] {
        assert!(can_retry_exit(lifecycle));
        let projection = host_shutdown_presentation(true, lifecycle, None)
            .expect("failure cannot restore the ordinary workbench");
        assert!(projection.retry_exit);
        assert!(!projection.title.is_empty());
        assert_eq!(
            window_close_policy(true, true, false),
            ClosePolicy::RequestQuit
        );
        assert_eq!(
            window_close_policy(true, false, false),
            ClosePolicy::RequestQuit
        );
    }
    for lifecycle in [
        RootHostLifecycle::Running,
        RootHostLifecycle::Stopping,
        RootHostLifecycle::Stopped,
    ] {
        assert!(!can_retry_exit(lifecycle));
    }
}

#[test]
fn a_committed_shutdown_never_projects_a_usable_workbench() {
    let projection = host_shutdown_presentation(true, RootHostLifecycle::Running, None)
        .expect("the submitted shutdown is the authoritative irreversible boundary");
    assert!(!projection.retry_exit);
    assert_eq!(
        window_close_policy(true, true, false),
        ClosePolicy::RequestQuit
    );
}

#[test]
fn late_layout_receipt_waits_for_original_workspace_cas() {
    let mut lifecycle = RootHostLifecycle::Stopping;
    let mut pending = Some(super::QuitIntent::Exit);
    let mut resumed = 0;
    let mut emitted = 0;
    if quit_preparation_is_running(lifecycle, false) && pending.is_some() {
        resumed += 1;
    }
    if !workspace_quit_preparation_in_flight(lifecycle, false) {
        let _ = pending.take();
        emitted += 1;
    }
    assert_eq!(resumed, 0);
    assert_eq!(emitted, 0);
    assert_eq!(pending, Some(super::QuitIntent::Exit));

    lifecycle = RootHostLifecycle::Running;
    assert!(quit_preparation_is_running(lifecycle, false));
    assert!(!workspace_quit_preparation_in_flight(lifecycle, false));
    assert!(!quit_preparation_is_running(lifecycle, true));
}

#[test]
fn quit_receipt_phase_policy_covers_every_existing_lifecycle() {
    for lifecycle in [
        RootHostLifecycle::Running,
        RootHostLifecycle::Stopping,
        RootHostLifecycle::StopFailed,
        RootHostLifecycle::Stopped,
    ] {
        for requested in [false, true] {
            assert_eq!(
                quit_preparation_is_running(lifecycle, requested),
                lifecycle == RootHostLifecycle::Running && !requested,
            );
            assert_eq!(
                workspace_quit_preparation_in_flight(lifecycle, requested),
                lifecycle == RootHostLifecycle::Stopping && !requested,
            );
        }
    }
}

#[test]
fn blocked_workspace_quit_keeps_failure_visible_and_prevents_tray_hide() {
    use super::terminal_open::WorkspaceSnapshotSaveCompletion;
    for result in [
        WorkspaceSnapshotSaveCompletion::Busy,
        WorkspaceSnapshotSaveCompletion::Conflict,
        WorkspaceSnapshotSaveCompletion::ReadbackConfirmedUncommitted,
        WorkspaceSnapshotSaveCompletion::OutcomeUnknown,
        WorkspaceSnapshotSaveCompletion::Failed("Test text".into()),
    ] {
        let failure = workspace_quit_preparation_failure(&result)
            .expect("rejected workspace preparation must remain visible");
        assert!(!failure.is_empty());
        assert!(
            host_shutdown_presentation(false, RootHostLifecycle::Running, None).is_none()
        );
        for tray_installed in [false, true] {
            assert_eq!(
                window_close_policy(false, tray_installed, true),
                ClosePolicy::RequestQuit,
            );
        }
    }
    assert_eq!(
        workspace_quit_preparation_failure(&WorkspaceSnapshotSaveCompletion::Failed(
            "Test text 2".into(),
        )),
        Some(SharedString::from("Test text 2")),
    );
}

#[test]
fn successful_or_cancelled_preparation_restores_normal_close_policy() {
    use super::terminal_open::WorkspaceSnapshotSaveCompletion;
    for result in [
        WorkspaceSnapshotSaveCompletion::Saved,
        WorkspaceSnapshotSaveCompletion::NoChanges,
    ] {
        assert!(workspace_quit_preparation_failure(&result).is_none());
    }
    assert_eq!(
        window_close_policy(false, true, false),
        ClosePolicy::HideToTray
    );
    assert_eq!(
        window_close_policy(false, false, false),
        ClosePolicy::RequestQuit
    );
    assert_eq!(
        window_close_policy(true, true, false),
        ClosePolicy::RequestQuit
    );
    assert_eq!(
        window_close_policy(true, true, true),
        ClosePolicy::RequestQuit
    );
}
