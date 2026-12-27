
use std::{collections::BTreeMap, ffi::OsString, path::PathBuf};

use dustterm_domain::{
    files::ContainerRuntime,
    identity::{HostId, PaneId, SessionId, TabId},
    sessions::{
        ContainerSessionTarget, LocalSessionTarget, SerialSessionTarget, SessionInfo,
        SessionLifecycle, SessionOwner, SessionTarget, SshSessionTarget, TelnetSessionTarget,
        TerminalSize,
    },
};

use super::{ReconnectObservation, ReconnectResultState, SessionReconnectController};
use crate::root::workspace_runtime::RuntimePanePhase;

fn manual_reconnect_targets() -> Vec<SessionTarget> {
    vec![
        SessionTarget::Local(LocalSessionTarget {
            program: OsString::from("cmd.exe"),
            args: Vec::new(),
            working_directory: None,
            environment: BTreeMap::new(),
        }),
        SessionTarget::Ssh(SshSessionTarget {
            host_id: HostId::new(),
            working_directory: None,
            command: None,
        }),
        SessionTarget::Telnet(TelnetSessionTarget {
            host: "localhost".into(),
            port: 23,
        }),
        SessionTarget::Serial(SerialSessionTarget::new(PathBuf::from("COM1"))),
        SessionTarget::Container(ContainerSessionTarget {
            host_id: None,
            runtime: ContainerRuntime::Docker,
            container_id: "container-id".into(),
            command: Vec::new(),
        }),
    ]
}

fn identity() -> (TabId, PaneId, SessionId) {
    (TabId::new(), PaneId::new(), SessionId::new())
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
fn supported_runtime_targets_offer_one_reconnect_action() {
    for target in manual_reconnect_targets() {
        for lifecycle in [
            SessionLifecycle::Running,
            SessionLifecycle::Exited,
            SessionLifecycle::Failed,
            SessionLifecycle::Starting,
        ] {
            let (tab_id, pane_id, session_id) = identity();
            let mut controller = SessionReconnectController::default();
            observe(
                &mut controller,
                &tab_id,
                &pane_id,
                &session_id,
                target.clone(),
                lifecycle,
                4,
            );

            let projection = controller.action_projection(
                &pane_id,
                &tab_id,
                &session_id,
                &target,
                RuntimePanePhase::Ready,
            );
            let Some(projection) = projection else {
                panic!("Test text {target:?}");
            };
            assert_eq!(projection.binding.session_id, session_id);
            assert_eq!(projection.binding.session_generation, 4);
            assert!(projection.attempt_id.is_none());
            let starting = lifecycle == SessionLifecycle::Starting;
            assert_eq!(projection.is_automatic_connecting(), starting);
            assert_eq!(
                controller
                    .begin_attempt(&pane_id, &tab_id, projection.binding, target.clone())
                    .is_none(),
                starting
            );
        }

        for lifecycle in [SessionLifecycle::Closing, SessionLifecycle::Closed] {
            let (tab_id, pane_id, session_id) = identity();
            let mut controller = SessionReconnectController::default();
            observe(
                &mut controller,
                &tab_id,
                &pane_id,
                &session_id,
                target.clone(),
                lifecycle,
                5,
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
}

#[test]
fn terminal_reconnect_remains_retryable_after_cancel_and_failure() {
    for target in manual_reconnect_targets() {
        let (tab_id, pane_id, session_id) = identity();
        let mut controller = SessionReconnectController::default();
        observe(
            &mut controller,
            &tab_id,
            &pane_id,
            &session_id,
            target.clone(),
            SessionLifecycle::Exited,
            7,
        );
        let binding = controller
            .action_projection(
                &pane_id,
                &tab_id,
                &session_id,
                &target,
                RuntimePanePhase::Ready,
            )
            .map(|projection| projection.binding)
            .unwrap();

        let Some((cancelled_attempt, cancellation, _)) =
            controller.begin_attempt(&pane_id, &tab_id, binding.clone(), target.clone())
        else {
            panic!("Test text");
        };
        assert!(controller.cancel_attempt(&pane_id, &binding, cancelled_attempt));
        assert!(
            cancellation
                .requested
                .load(std::sync::atomic::Ordering::Acquire)
        );
        let late_installed_token = tokio_util::sync::CancellationToken::new();
        cancellation.install(late_installed_token.clone());
        assert!(late_installed_token.is_cancelled());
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
                    && projection.attempt_id == Some(cancelled_attempt)
        ));
        assert!(
            controller
                .begin_attempt(&pane_id, &tab_id, binding.clone(), target.clone())
                .is_none(),
        );
        assert!(
            controller
                .finish_attempt(
                    cancelled_attempt,
                    Err(dustterm_application::AppError::cancelled("Test cancelled")),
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
                    && projection.attempt_id.is_none()
                    && controller
                        .panes
                        .get(&pane_id)
                        .is_some_and(|state| state.result == ReconnectResultState::Cancelled)
        ));

        let Some((failed_attempt, _, _)) =
            controller.begin_attempt(&pane_id, &tab_id, binding.clone(), target.clone())
        else {
            panic!("ACK");
        };
        assert!(
            controller
                .finish_attempt(
                    failed_attempt,
                    Err(dustterm_application::AppError::infrastructure(
                        "Test text 2"
                    )),
                )
                .is_some()
        );
        let failed_projection = controller.action_projection(
            &pane_id,
            &tab_id,
            &session_id,
            &target,
            RuntimePanePhase::Ready,
        );
        assert!(matches!(
            failed_projection,
            Some(projection)
                if projection.attempt_id.is_none()
                    && controller
                        .panes
                        .get(&pane_id)
                        .is_some_and(|state| {
                            matches!(state.result, ReconnectResultState::Failed(_))
                        })
        ));
        assert!(
            controller
                .begin_attempt(&pane_id, &tab_id, binding, target)
                .is_some()
        );
    }
}

#[path = "root_protocol_reconnect_identity.rs"]
mod identity_tests;
