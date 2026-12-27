
use dustterm_domain::{
    identity::{HostId, PaneId, SessionId, TabId},
    sessions::{
        SessionInfo, SessionLifecycle, SessionOwner, SessionTarget, SshSessionTarget, TerminalSize,
    },
};

use super::{
    ReconnectObservation, ReconnectResultState, SessionOperationKind, SessionReconnectController,
    matching_closed_target,
};
use crate::root::workspace_runtime::RuntimePanePhase;

fn identity() -> (TabId, PaneId, SessionId) {
    (TabId::new(), PaneId::new(), SessionId::new())
}

fn ssh_target() -> SessionTarget {
    SessionTarget::Ssh(SshSessionTarget {
        host_id: HostId::new(),
        working_directory: None,
        command: None,
    })
}

fn observation(
    tab_id: &TabId,
    pane_id: &PaneId,
    session_id: &SessionId,
    target: SessionTarget,
    lifecycle: SessionLifecycle,
    generation: u64,
) -> ReconnectObservation {
    ReconnectObservation {
        info: SessionInfo {
            session_id: session_id.clone(),
            target,
            owner: SessionOwner::Ui {
                tab_id: tab_id.clone(),
                pane_id: pane_id.clone(),
            },
            size: TerminalSize::default(),
            lifecycle,
            exit_status: None,
        },
        session_generation: generation,
        reconnect_status: dustterm_application::sessions::SessionReconnectStatus::default(),
    }
}

fn observe(
    controller: &mut SessionReconnectController,
    tab_id: &TabId,
    pane_id: &PaneId,
    session_id: &SessionId,
    target: SessionTarget,
    lifecycle: SessionLifecycle,
    generation: u64,
) {
    let owner = SessionOwner::Ui {
        tab_id: tab_id.clone(),
        pane_id: pane_id.clone(),
    };
    let ticket = controller.begin_refresh(pane_id, session_id.clone(), owner, target.clone());
    controller.finish_refresh(
        pane_id,
        ticket,
        Ok(observation(
            tab_id, pane_id, session_id, target, lifecycle, generation,
        )),
    );
}

#[test]
fn action_projection_requires_matching_identity_and_supported_lifecycle() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let mut controller = SessionReconnectController::default();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Exited,
        9,
    );

    let projection = controller.action_projection(
        &pane_id,
        &tab_id,
        &session_id,
        &target,
        RuntimePanePhase::Ready,
    );
    assert!(matches!(
        projection,
        Some(projection)
            if projection.binding.session_id == session_id
                && projection.binding.session_generation == 9
                && projection.attempt_id.is_none()
                && !projection.busy
    ));
    assert!(
        controller
            .action_projection(
                &pane_id,
                &tab_id,
                &session_id,
                &target,
                RuntimePanePhase::Closing,
            )
            .is_none()
    );

    let other_tab = TabId::new();
    assert!(
        controller
            .action_projection(
                &pane_id,
                &other_tab,
                &session_id,
                &target,
                RuntimePanePhase::Ready,
            )
            .is_none()
    );

    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Running,
        10,
    );
    assert!(matches!(
        controller.action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        ),
        Some(projection)
            if projection.binding.session_generation == 10
                && projection.attempt_id.is_none()
    ));
}

#[test]
fn session_action_projection_requires_a_supported_lifecycle() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    for lifecycle in [
        SessionLifecycle::Running,
        SessionLifecycle::Exited,
        SessionLifecycle::Failed,
    ] {
        let mut controller = SessionReconnectController::default();
        observe(
            &mut controller,
            &tab_id,
            &pane_id,
            &session_id,
            target.clone(),
            lifecycle,
            11,
        );
        let projection = controller.action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        );
        assert!(matches!(
            &projection,
            Some(projection)
                if projection.binding.session_id == session_id
                    && projection.binding.session_generation == 11
                    && !projection.busy
                    && projection.attempt_id.is_none()
        ));
        let binding = projection.expect("supported lifecycle action").binding;
        let (_, _, operation) = controller
            .begin_attempt(&pane_id, &tab_id, binding, target.clone())
            .expect("supported lifecycle should start reconnect");
        assert_eq!(
            operation,
            if lifecycle == SessionLifecycle::Running {
                SessionOperationKind::Restart
            } else {
                SessionOperationKind::Reconnect
            }
        );
    }

    let mut controller = SessionReconnectController::default();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Starting,
        11,
    );
    let starting = controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .expect("starting lifecycle is visible");
    assert!(starting.busy);
    assert_eq!(starting.attempt_id, None);
    assert_eq!(starting.binding.session_generation, 11);
    assert!(
        controller
            .begin_attempt(&pane_id, &tab_id, starting.binding, target.clone())
            .is_none()
    );

    for lifecycle in [SessionLifecycle::Closing, SessionLifecycle::Closed] {
        let mut controller = SessionReconnectController::default();
        observe(
            &mut controller,
            &tab_id,
            &pane_id,
            &session_id,
            target.clone(),
            lifecycle,
            11,
        );
        assert!(
            controller
                .action_projection(
                    &pane_id,
                    &tab_id,
                    &session_id,
                    &target,
                    RuntimePanePhase::Ready,
                )
                .is_none()
        );
    }
}

#[test]
fn reconnect_paths_share_a_busy_pane_lock() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let mut controller = SessionReconnectController::default();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Running,
        4,
    );
    let binding = controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .unwrap()
        .binding;
    let Some((attempt_id, _, operation)) =
        controller.begin_attempt(&pane_id, &tab_id, binding.clone(), target.clone())
    else {
        panic!("Test text");
    };
    assert_eq!(operation, SessionOperationKind::Restart);

    assert!(
        controller
            .begin_attempt(&pane_id, &tab_id, binding.clone(), target.clone())
            .is_none()
    );
    assert!(matches!(
        controller.action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        ),
        Some(projection)
            if projection.busy
                && projection.binding == binding
                && projection.attempt_id == Some(attempt_id)
                && !projection.cancelling
    ));

    assert!(
        controller
            .finish_attempt(
                attempt_id,
                Ok(observation(
                    &tab_id,
                    &pane_id,
                    &session_id,
                    target.clone(),
                    SessionLifecycle::Running,
                    5,
                )),
            )
            .is_some()
    );
    assert!(matches!(
        controller.action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        ),
        Some(projection)
            if !projection.busy
                && projection.binding.session_generation == 5
                && projection.attempt_id.is_none()
    ));
}

#[test]
fn reconnect_rejects_running_ack_without_a_new_generation() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let mut controller = SessionReconnectController::default();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Exited,
        8,
    );
    let binding = controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .unwrap()
        .binding;
    let (attempt_id, _, operation) = controller
        .begin_attempt(&pane_id, &tab_id, binding, target.clone())
        .unwrap();
    assert_eq!(operation, SessionOperationKind::Reconnect);

    assert!(
        controller
            .finish_attempt(
                attempt_id,
                Ok(observation(
                    &tab_id,
                    &pane_id,
                    &session_id,
                    target,
                    SessionLifecycle::Running,
                    8,
                )),
            )
            .is_some()
    );
    assert!(matches!(
        controller.panes.get(&pane_id).map(|state| &state.result),
        Some(ReconnectResultState::Failed(_))
    ));
}

#[test]
fn cancellation_keeps_owner_until_ack_and_stale_finish_cannot_touch_replacement() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let mut controller = SessionReconnectController::default();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Failed,
        2,
    );
    let binding = controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .map(|projection| projection.binding);
    let Some(binding) = binding else {
        panic!("UI SSH pane");
    };
    let Some((attempt_id, cancellation, operation)) =
        controller.begin_attempt(&pane_id, &tab_id, binding.clone(), target.clone())
    else {
        panic!("attempt");
    };
    assert_eq!(operation, SessionOperationKind::Reconnect);

    assert!(
        controller
            .begin_attempt(&pane_id, &tab_id, binding.clone(), target.clone())
            .is_none()
    );
    assert!(controller.cancel_attempt(&pane_id, &binding, attempt_id));
    assert!(
        cancellation
            .requested
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert_eq!(controller.in_flight.len(), 1);
    assert!(matches!(
        controller.action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        ),
        Some(projection)
            if projection.busy
                && projection.cancelling
                && projection.attempt_id == Some(attempt_id)
    ));

    controller.cancel_for_pane(&pane_id);
    assert!(!controller.panes.contains_key(&pane_id));
    assert_eq!(controller.in_flight.len(), 1);

    let replacement_session = SessionId::new();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &replacement_session,
        target.clone(),
        SessionLifecycle::Exited,
        1,
    );
    assert!(
        controller
            .action_projection(
                &pane_id,
                &tab_id,
                &replacement_session,
                &target,
                RuntimePanePhase::Ready,
            )
            .is_none()
    );

    assert!(
        controller
            .finish_attempt(
                attempt_id,
                Err(dustterm_application::AppError::cancelled("Test cancelled")),
            )
            .is_none()
    );
    assert_eq!(controller.in_flight.len(), 0);
    assert!(matches!(
        controller.action_projection(
            &pane_id,
            &tab_id,
            &replacement_session,
            &target,
            RuntimePanePhase::Ready,
        ),
        Some(projection)
            if !projection.busy
                && !projection.cancelling
                && projection.attempt_id.is_none()
                && projection.binding.session_generation == 1
    ));
}

#[test]
fn stale_refresh_does_not_replace_newer_observation() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let owner = SessionOwner::Ui {
        tab_id: tab_id.clone(),
        pane_id: pane_id.clone(),
    };
    let mut controller = SessionReconnectController::default();
    let old_ticket =
        controller.begin_refresh(&pane_id, session_id.clone(), owner.clone(), target.clone());
    let new_ticket = controller.begin_refresh(&pane_id, session_id.clone(), owner, target.clone());
    controller.finish_refresh(
        &pane_id,
        new_ticket,
        Ok(observation(
            &tab_id,
            &pane_id,
            &session_id,
            target.clone(),
            SessionLifecycle::Exited,
            5,
        )),
    );
    controller.finish_refresh(
        &pane_id,
        old_ticket,
        Ok(observation(
            &tab_id,
            &pane_id,
            &session_id,
            target.clone(),
            SessionLifecycle::Running,
            4,
        )),
    );

    let projection = controller.action_projection(
        &pane_id,
        &tab_id,
        &session_id,
        &target,
        RuntimePanePhase::Ready,
    );
    assert!(matches!(
        projection,
        Some(projection)
            if projection.binding.session_generation == 5
                && projection.attempt_id.is_none()
    ));
}

#[test]
fn completed_attempt_requires_same_session_and_new_running_generation() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let mut controller = SessionReconnectController::default();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Exited,
        11,
    );
    let Some(binding) = controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .map(|projection| projection.binding)
    else {
        panic!("Test text 2");
    };
    let Some((attempt_id, _, _)) =
        controller.begin_attempt(&pane_id, &tab_id, binding, target.clone())
    else {
        panic!("Test text 3");
    };
    let result = observation(
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Running,
        12,
    );
    assert!(controller.finish_attempt(attempt_id, Ok(result)).is_some());
    assert!(matches!(
        controller.action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        ),
        Some(projection)
            if projection.binding.session_generation == 12
                && projection.attempt_id.is_none()
    ));

    let (tab_id, pane_id, session_id) = identity();
    let mut same_generation_controller = SessionReconnectController::default();
    observe(
        &mut same_generation_controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Exited,
        12,
    );
    let Some(binding) = same_generation_controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .map(|projection| projection.binding)
    else {
        panic!("Test text 2");
    };
    let Some((attempt_id, _, _)) =
        same_generation_controller.begin_attempt(&pane_id, &tab_id, binding, target.clone())
    else {
        panic!("Test text 3");
    };
    let same_generation_result = observation(
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Running,
        12,
    );
    assert!(
        same_generation_controller
            .finish_attempt(attempt_id, Ok(same_generation_result))
            .is_some()
    );
    assert!(matches!(
        same_generation_controller.action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        ),
        Some(projection)
            if projection.attempt_id.is_none()
                && same_generation_controller
                    .panes
                    .get(&pane_id)
                    .is_some_and(|state| {
                        matches!(state.result, ReconnectResultState::Failed(_))
                    })
    ));
}

#[test]
fn empty_controller_does_not_invent_a_reconnect_observation() {
    let (tab_id, pane_id, session_id) = identity();
    let controller = SessionReconnectController::default();
    assert!(
        controller
            .action_projection(
                &pane_id,
                &tab_id,
                &session_id,
                &ssh_target(),
                RuntimePanePhase::Ready,
            )
            .is_none()
    );
}

#[test]
fn panel_observation_requires_exact_identity_and_no_in_flight_reconnect() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let mut controller = SessionReconnectController::default();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Running,
        17,
    );

    let panel = controller
        .panel_observation(&pane_id, &tab_id, &session_id, &target)
        .unwrap();
    assert_eq!(panel.binding.session_id, session_id);
    assert_eq!(panel.binding.session_generation, 17);
    assert_eq!(panel.target, target);
    assert_eq!(panel.lifecycle, SessionLifecycle::Running);

    let other_tab = TabId::new();
    assert!(
        controller
            .panel_observation(&pane_id, &other_tab, &session_id, &ssh_target())
            .is_none()
    );
    assert!(
        controller
            .panel_observation(&pane_id, &tab_id, &SessionId::new(), &ssh_target())
            .is_none()
    );
}

#[test]
fn panel_observation_is_unavailable_while_reconnect_owns_the_pane() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let mut controller = SessionReconnectController::default();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Exited,
        17,
    );
    let binding = controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .unwrap()
        .binding;
    controller
        .begin_attempt(&pane_id, &tab_id, binding, target.clone())
        .unwrap();

    assert!(
        controller
            .panel_observation(&pane_id, &tab_id, &session_id, &target)
            .is_none()
    );
}

#[test]
fn closed_receipt_for_another_session_leaves_panel_observation_unchanged() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let mut controller = SessionReconnectController::default();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Running,
        17,
    );

    let before = controller
        .panel_observation(&pane_id, &tab_id, &session_id, &target)
        .unwrap();
    assert!(
        matching_closed_target(
            &tab_id,
            Some(&session_id),
            Some(&target),
            RuntimePanePhase::Ready,
            &tab_id,
            &SessionId::new(),
        )
        .is_none()
    );
    let after = controller
        .panel_observation(&pane_id, &tab_id, &session_id, &target)
        .unwrap();
    assert_eq!(after, before);
}

#[test]
fn exact_closed_receipt_cancels_stale_work_and_preserves_readonly_identity() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let mut controller = SessionReconnectController::default();
    observe(
        &mut controller,
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Exited,
        17,
    );
    let binding = controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .unwrap()
        .binding;
    let (attempt_id, cancellation, _) = controller
        .begin_attempt(&pane_id, &tab_id, binding.clone(), target.clone())
        .unwrap();
    let stale_refresh = controller.begin_refresh(
        &pane_id,
        session_id.clone(),
        binding.owner.clone(),
        target.clone(),
    );

    assert!(
        matching_closed_target(
            &tab_id,
            Some(&session_id),
            Some(&target),
            RuntimePanePhase::Ready,
            &tab_id,
            &session_id,
        )
        .is_some()
    );
    controller.record_closed_observation(&tab_id, &pane_id, &session_id, &target);
    assert!(
        cancellation
            .requested
            .load(std::sync::atomic::Ordering::Acquire)
    );

    controller.finish_refresh(
        &pane_id,
        stale_refresh,
        Ok(observation(
            &tab_id,
            &pane_id,
            &session_id,
            target.clone(),
            SessionLifecycle::Running,
            18,
        )),
    );
    let panel = controller
        .panel_observation(&pane_id, &tab_id, &session_id, &target)
        .unwrap();
    assert_eq!(panel.binding, binding);
    assert_eq!(panel.lifecycle, SessionLifecycle::Closed);

    assert!(
        controller
            .finish_attempt(
                attempt_id,
                Ok(observation(
                    &tab_id,
                    &pane_id,
                    &session_id,
                    target.clone(),
                    SessionLifecycle::Running,
                    18,
                )),
            )
            .is_none(),
    );
    assert_eq!(
        controller
            .panel_observation(&pane_id, &tab_id, &session_id, &target)
            .unwrap()
            .lifecycle,
        SessionLifecycle::Closed
    );
}

#[test]
fn auto_reconnect_backoff_keeps_busy_projection_and_allows_cancel() {
    let (tab_id, pane_id, session_id) = identity();
    let target = ssh_target();
    let owner = SessionOwner::Ui {
        tab_id: tab_id.clone(),
        pane_id: pane_id.clone(),
    };
    let mut controller = SessionReconnectController::default();

    let ticket =
        controller.begin_refresh(&pane_id, session_id.clone(), owner.clone(), target.clone());
    let mut backoff_obs = observation(
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Failed,
        11,
    );
    backoff_obs.reconnect_status = dustterm_application::sessions::SessionReconnectStatus {
        active: true,
        attempt: 2,
        max_attempts: 8,
        last_error: Some("Test text 4".to_owned()),
    };
    controller.finish_refresh(&pane_id, ticket, Ok(backoff_obs));

    let projection = controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .unwrap();
    assert!(projection.busy);
    assert!(projection.auto_reconnecting);
    assert!(!projection.cancelling);
    assert!(projection.is_automatic_connecting());
    assert_eq!(projection.attempt, 2);
    assert_eq!(projection.max_attempts, 8);
    assert_eq!(projection.last_error.as_deref(), Some("Test text 4"));

    assert!(
        controller
            .begin_attempt(
                &pane_id,
                &tab_id,
                projection.binding.clone(),
                target.clone()
            )
            .is_none()
    );

    let (incarnation, cancelled_session) = controller
        .begin_auto_cancel(&pane_id, &projection.binding)
        .unwrap();
    assert_eq!(cancelled_session, session_id);
    let cancelling = controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .unwrap();
    assert!(cancelling.cancelling);
    assert!(
        controller
            .begin_auto_cancel(&pane_id, &projection.binding)
            .is_none(),
    );

    controller.finish_auto_cancel(&pane_id, incarnation);
    let settled_ticket =
        controller.begin_refresh(&pane_id, session_id.clone(), owner, target.clone());
    let mut settled_obs = observation(
        &tab_id,
        &pane_id,
        &session_id,
        target.clone(),
        SessionLifecycle::Failed,
        11,
    );
    settled_obs.reconnect_status = dustterm_application::sessions::SessionReconnectStatus {
        active: false,
        attempt: 0,
        max_attempts: 8,
        last_error: Some("Test text 4".to_owned()),
    };
    controller.finish_refresh(&pane_id, settled_ticket, Ok(settled_obs));

    let idle = controller
        .action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        )
        .unwrap();
    assert!(!idle.busy);
    assert!(!idle.auto_reconnecting);
    assert!(!idle.cancelling);
    assert_eq!(idle.last_error.as_deref(), Some("Test text 4"));
}
