
use crate::features::workspace_controller::WorkspaceResourceOperation;
use dustterm_application::{sessions::UiSessionBinding, workspace::WorkspaceSessionTab};
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
    workspace::{SplitDirection, TerminalLayoutNode},
};

use super::super::session_reconnect::SessionActionProjection;
use super::{
    PaneSessionActionKind, PaneSurfaceState, ProjectionIndex, ProjectionLookupError,
    RuntimePanePhase, WorkspacePaneProjection, WorkspacePaneSessionActionEvent,
    candidate_retry_pane, classify_surface_state, close_operation_blocks_retry_or_measurement,
    close_operation_targets_pane, pane_session_action_projection, pane_surface_state,
    validated_pane_session_action, workspace_pane_is_closing, workspace_pane_projection_status,
    workspace_pane_status_banner,
};

fn pane_id() -> PaneId {
    PaneId::new()
}

#[test]
fn close_failed_keeps_failure_banner_and_retry_status() {
    let phase = Some(RuntimePanePhase::CloseFailed);
    let failure: gpui_kit::SharedString = "recorded cleanup failure".into();
    let projected = workspace_pane_projection_status(phase, Some(failure.clone()));

    assert!(!workspace_pane_is_closing(phase));
    assert_eq!(
        workspace_pane_status_banner(projected, false),
        Some(failure)
    );
    assert!(workspace_pane_projection_status(phase, None).is_some());
    assert!(workspace_pane_is_closing(Some(RuntimePanePhase::Closing)));
}

fn two_pane_layout(first: PaneId, second: PaneId) -> TerminalLayoutNode {
    TerminalLayoutNode::Split {
        id: "test-root-split".to_owned(),
        direction: SplitDirection::Horizontal,
        children: vec![
            TerminalLayoutNode::Pane { pane_id: first },
            TerminalLayoutNode::Pane { pane_id: second },
        ],
        sizes: None,
    }
}

fn projection(pane_id: PaneId, session_id: SessionId) -> WorkspacePaneProjection {
    WorkspacePaneProjection {
        pane_id,
        title: "Terminal".into(),
        session_id: Some(session_id),
        target: None,
        snapshot: None,
        status: None,
        is_closing: false,
        split_candidate_cancelable: false,
        close_operation_pending: false,
        close_operation_failure: None,
        split_enabled: true,
        serial_port: false,
        session_action: None,
        session_disconnected: false,
        clear_shortcut: None,
        filter_open: false,
        serial_controls_open: false,
        broadcast: Default::default(),
        recording: Default::default(),
    }
}

#[test]
fn unadmitted_persisted_pending_projection_reaches_restoring_probe_surface() {
    let mut pending = projection(pane_id(), SessionId::new());
    pending.session_id = None;
    pending.status = workspace_pane_projection_status(Some(RuntimePanePhase::RestorePending), None);

    assert!(pending.target.is_none());
    assert!(pending.snapshot.is_none());
    assert!(pending.status.is_none());
    assert_eq!(pane_surface_state(&pending), PaneSurfaceState::Restoring);
}

#[test]
fn failed_restore_projection_keeps_error_surface_and_recorded_message() {
    let mut failed = projection(pane_id(), SessionId::new());
    failed.session_id = None;
    failed.status = workspace_pane_projection_status(Some(RuntimePanePhase::RestoreFailed), None);
    assert!(failed.status.is_some());
    assert_eq!(pane_surface_state(&failed), PaneSurfaceState::Failed);

    let error: gpui_kit::SharedString = "recorded restore error".into();
    failed.status = workspace_pane_projection_status(
        Some(RuntimePanePhase::RestoreFailed),
        Some(error.clone()),
    );
    assert_eq!(failed.status, Some(error));
    assert_eq!(pane_surface_state(&failed), PaneSurfaceState::Failed);
}

#[test]
fn failed_candidate_has_retry_target_without_a_session_target() {
    let candidate_pane = pane_id();
    let mut failed = projection(candidate_pane.clone(), SessionId::new());
    failed.session_id = None;
    failed.status = Some("open failed".into());

    assert!(failed.target.is_none());
    assert_eq!(
        candidate_retry_pane(&failed, &candidate_pane),
        Some(candidate_pane.clone())
    );
    assert_eq!(candidate_retry_pane(&failed, &pane_id()), None);

    failed.is_closing = true;
    assert_eq!(candidate_retry_pane(&failed, &candidate_pane), None);

    failed.is_closing = false;
    failed.close_operation_pending = true;
    assert_eq!(pane_surface_state(&failed), PaneSurfaceState::Failed);
    assert_eq!(candidate_retry_pane(&failed, &candidate_pane), None);
}

#[test]
fn close_owned_failure_blocks_both_retry_and_candidate_measurement_paths() {
    let candidate_pane = pane_id();
    let mut failed = projection(candidate_pane.clone(), SessionId::new());
    failed.session_id = None;
    failed.status = Some("restore failed".into());
    failed.close_operation_pending = true;

    assert_eq!(pane_surface_state(&failed), PaneSurfaceState::Failed);
    assert!(close_operation_blocks_retry_or_measurement(&failed, false));
    assert!(close_operation_blocks_retry_or_measurement(&failed, true));
    assert_eq!(candidate_retry_pane(&failed, &candidate_pane), None);

    failed.close_operation_pending = false;
    assert!(!close_operation_blocks_retry_or_measurement(&failed, false));
    assert!(!close_operation_blocks_retry_or_measurement(&failed, true));
    assert_eq!(
        candidate_retry_pane(&failed, &candidate_pane),
        Some(candidate_pane)
    );
}

#[test]
fn pending_close_projection_matches_only_its_resource_targets() {
    let closing_pane = pane_id();
    let unrelated_pane = pane_id();
    let close_pane = WorkspaceResourceOperation::ClosePane {
        operation_id: "close-pane".to_owned(),
        tab_id: TabId::new(),
        pane_id: closing_pane.clone(),
    };
    assert!(close_operation_targets_pane(
        Some(&close_pane),
        &closing_pane
    ));
    assert!(!close_operation_targets_pane(
        Some(&close_pane),
        &unrelated_pane
    ));
    assert!(!close_operation_targets_pane(None, &closing_pane));

    let tab_id = TabId::new();
    let close_tab = WorkspaceResourceOperation::CloseTab {
        operation_id: "close-tab".to_owned(),
        tab_id: tab_id.clone(),
        tab: Box::new(WorkspaceSessionTab::SftpTransfer {
            id: tab_id,
            tab_group_id: None,
            title: "Files".to_owned(),
            machine_id: "local".to_owned(),
            left_host_id: None,
            locked_left_host_id: None,
            right_host_id: None,
            external_launch_id: None,
            initial_left_path: None,
            initial_right_path: None,
            initial_right_selection: None,
        }),
        pane_ids: vec![closing_pane.clone()],
    };
    assert!(close_operation_targets_pane(
        Some(&close_tab),
        &closing_pane
    ));
    assert!(!close_operation_targets_pane(
        Some(&close_tab),
        &unrelated_pane
    ));
}

#[test]
fn projection_lookup_uses_stable_pane_identity_not_list_order() {
    let first_pane = pane_id();
    let second_pane = pane_id();
    let first_session = SessionId::new();
    let second_session = SessionId::new();
    let layout = two_pane_layout(first_pane.clone(), second_pane.clone());
    let index = ProjectionIndex::build(
        &layout,
        &first_pane,
        vec![
            projection(second_pane.clone(), second_session.clone()),
            projection(first_pane.clone(), first_session.clone()),
        ],
    );

    let Ok(first) = index.lookup(&first_pane) else {
        panic!("pane");
    };
    let Ok(second) = index.lookup(&second_pane) else {
        panic!("pane 2");
    };
    assert_eq!(first.session_id, Some(first_session));
    assert_eq!(second.session_id, Some(second_session));
    assert!(!index.has_issues());
}

#[test]
fn duplicate_projection_is_not_rendered_as_either_session() {
    let first_pane = pane_id();
    let second_pane = pane_id();
    let layout = two_pane_layout(first_pane.clone(), second_pane.clone());
    let index = ProjectionIndex::build(
        &layout,
        &first_pane,
        vec![
            projection(first_pane.clone(), SessionId::new()),
            projection(first_pane.clone(), SessionId::new()),
            projection(second_pane.clone(), SessionId::new()),
        ],
    );

    assert!(matches!(
        index.lookup(&first_pane),
        Err(ProjectionLookupError::Duplicate)
    ));
    assert!(index.lookup(&second_pane).is_ok());
    assert!(index.has_issues());
}

#[test]
fn projection_index_reports_incomplete_and_unexpected_state() {
    let first_pane = pane_id();
    let second_pane = pane_id();
    let unexpected_pane = pane_id();
    let missing_focus = pane_id();
    let layout = two_pane_layout(first_pane.clone(), second_pane.clone());
    let index = ProjectionIndex::build(
        &layout,
        &missing_focus,
        vec![
            projection(first_pane.clone(), SessionId::new()),
            projection(unexpected_pane.clone(), SessionId::new()),
        ],
    );

    assert!(index.has_issues());
    assert!(index.lookup(&first_pane).is_ok());
    assert!(matches!(
        index.lookup(&second_pane),
        Err(ProjectionLookupError::Missing)
    ));
}

#[test]
fn surface_state_requires_matching_session_snapshot() {
    let session = SessionId::new();
    let other_session = SessionId::new();

    assert_eq!(
        classify_surface_state(Some(&session), Some(&session), false, false),
        PaneSurfaceState::Ready
    );
    assert_eq!(
        classify_surface_state(Some(&session), Some(&other_session), false, false),
        PaneSurfaceState::SnapshotSessionMismatch
    );
    assert_eq!(
        classify_surface_state(Some(&session), None, false, false),
        PaneSurfaceState::Restoring
    );
    assert_eq!(
        classify_surface_state(None, None, true, false),
        PaneSurfaceState::Failed
    );
    assert_eq!(
        classify_surface_state(Some(&session), Some(&other_session), false, true),
        PaneSurfaceState::SnapshotSessionMismatch
    );
    assert_eq!(
        classify_surface_state(Some(&session), Some(&session), false, true),
        PaneSurfaceState::Closing
    );
}

#[test]
fn session_actions_share_one_header_slot() {
    let pane_id = pane_id();
    let binding = UiSessionBinding {
        session_id: SessionId::new(),
        owner: SessionOwner::Ui {
            tab_id: TabId::new(),
            pane_id: pane_id.clone(),
        },
        session_generation: 3,
    };
    let mut pane = projection(pane_id, binding.session_id.clone());
    pane.session_action = Some(SessionActionProjection {
        binding: binding.clone(),
        busy: false,
        attempt_id: None,
        cancelling: false,
        auto_reconnecting: false,
        attempt: 0,
        max_attempts: 0,
        last_error: None,
    });

    let reconnect = pane_session_action_projection(&pane).expect("stable pane action");
    assert_eq!(reconnect.kind, PaneSessionActionKind::Reconnect);
    assert!(reconnect.enabled);
    assert!(!reconnect.busy);
    assert_eq!(reconnect.attempt_id, None);

    pane.session_action = Some(SessionActionProjection {
        binding: binding.clone(),
        busy: true,
        attempt_id: None,
        cancelling: false,
        auto_reconnecting: false,
        attempt: 0,
        max_attempts: 0,
        last_error: None,
    });
    let starting = pane_session_action_projection(&pane).expect("non-cancellable starting action");
    assert_eq!(starting.kind, PaneSessionActionKind::Reconnect);
    assert!(starting.busy);
    assert!(!starting.enabled);

    pane.session_action = Some(SessionActionProjection {
        binding: binding.clone(),
        busy: true,
        attempt_id: None,
        cancelling: false,
        auto_reconnecting: true,
        attempt: 2,
        max_attempts: 8,
        last_error: Some("Test text".to_owned()),
    });
    let auto_cancel = pane_session_action_projection(&pane).expect("auto reconnect action");
    assert_eq!(auto_cancel.kind, PaneSessionActionKind::CancelReconnect);
    assert!(auto_cancel.busy);
    assert!(auto_cancel.enabled);
    assert!(auto_cancel.auto_reconnecting);
    assert_eq!(auto_cancel.attempt, 2);
    assert_eq!(auto_cancel.max_attempts, 8);
    assert_eq!(auto_cancel.attempt_id, None);

    pane.session_action = Some(SessionActionProjection {
        binding: binding.clone(),
        busy: true,
        attempt_id: Some(7),
        cancelling: false,
        auto_reconnecting: false,
        attempt: 0,
        max_attempts: 0,
        last_error: None,
    });
    let cancel = pane_session_action_projection(&pane).expect("connecting pane action");
    assert_eq!(cancel.kind, PaneSessionActionKind::CancelReconnect);
    assert!(cancel.enabled);
    assert!(cancel.busy);
    assert_eq!(cancel.attempt_id, Some(7));

    pane.session_action = Some(SessionActionProjection {
        binding,
        busy: true,
        attempt_id: Some(7),
        cancelling: true,
        auto_reconnecting: false,
        attempt: 0,
        max_attempts: 0,
        last_error: None,
    });
    let cancelling = pane_session_action_projection(&pane).expect("cancelling pane action");
    assert_eq!(cancelling.kind, PaneSessionActionKind::CancelReconnect);
    assert!(!cancelling.enabled);
}

#[test]
fn stale_header_session_actions_are_rejected() {
    let pane_id = pane_id();
    let binding = UiSessionBinding {
        session_id: SessionId::new(),
        owner: SessionOwner::Ui {
            tab_id: TabId::new(),
            pane_id: pane_id.clone(),
        },
        session_generation: 4,
    };
    let mut pane = projection(pane_id.clone(), binding.session_id.clone());
    pane.session_action = Some(SessionActionProjection {
        binding: binding.clone(),
        busy: false,
        attempt_id: None,
        cancelling: false,
        auto_reconnecting: false,
        attempt: 0,
        max_attempts: 0,
        last_error: None,
    });
    let stable_reconnect = WorkspacePaneSessionActionEvent {
        pane_id: pane_id.clone(),
        binding: binding.clone(),
        kind: PaneSessionActionKind::Reconnect,
        attempt_id: None,
    };
    assert_eq!(
        validated_pane_session_action(&pane, &stable_reconnect),
        Some(PaneSessionActionKind::Reconnect)
    );

    pane.session_action = Some(SessionActionProjection {
        binding: binding.clone(),
        busy: true,
        attempt_id: Some(9),
        cancelling: false,
        auto_reconnecting: false,
        attempt: 0,
        max_attempts: 0,
        last_error: None,
    });

    let late_reconnect = WorkspacePaneSessionActionEvent {
        pane_id: pane_id.clone(),
        binding: binding.clone(),
        kind: PaneSessionActionKind::Reconnect,
        attempt_id: None,
    };
    assert_eq!(validated_pane_session_action(&pane, &late_reconnect), None);

    let stale_cancel = WorkspacePaneSessionActionEvent {
        pane_id: pane_id.clone(),
        binding: binding.clone(),
        kind: PaneSessionActionKind::CancelReconnect,
        attempt_id: Some(8),
    };
    assert_eq!(validated_pane_session_action(&pane, &stale_cancel), None);

    let current_cancel = WorkspacePaneSessionActionEvent {
        pane_id: pane_id.clone(),
        binding: binding.clone(),
        kind: PaneSessionActionKind::CancelReconnect,
        attempt_id: Some(9),
    };
    assert_eq!(
        validated_pane_session_action(&pane, &current_cancel),
        Some(PaneSessionActionKind::CancelReconnect)
    );

    pane.session_action = Some(SessionActionProjection {
        binding: binding.clone(),
        busy: true,
        attempt_id: None,
        cancelling: false,
        auto_reconnecting: true,
        attempt: 3,
        max_attempts: 8,
        last_error: None,
    });
    assert_eq!(validated_pane_session_action(&pane, &current_cancel), None);
    let auto_cancel = WorkspacePaneSessionActionEvent {
        pane_id,
        binding,
        kind: PaneSessionActionKind::CancelReconnect,
        attempt_id: None,
    };
    assert_eq!(
        validated_pane_session_action(&pane, &auto_cancel),
        Some(PaneSessionActionKind::CancelReconnect)
    );
}
