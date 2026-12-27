
use super::{
    BroadcastTargetAvailability, MAX_BROADCAST_TARGETS, classify_target, project_target_checks,
    validate_target_ids,
};
use dustterm_domain::{
    identity::SessionId,
    sessions::{
        LocalSessionTarget, SessionInfo, SessionLifecycle, SessionOwner, SessionTarget,
        TerminalSize,
    },
};
use std::{collections::BTreeMap, ffi::OsString};

#[test]
fn rejects_empty_target_set() {
    assert!(validate_target_ids(&[]).is_err());
}

#[test]
fn rejects_duplicate_target_ids() {
    let session_id = SessionId::parse("session-a").expect("valid fixture id");
    assert!(validate_target_ids(&[session_id.clone(), session_id]).is_err());
}

#[test]
fn rejects_target_sets_above_the_shared_limit() {
    let session_ids = (0..=MAX_BROADCAST_TARGETS)
        .map(|index| SessionId::parse(&format!("session-{index}")).expect("valid fixture id"))
        .collect::<Vec<_>>();
    assert!(validate_target_ids(&session_ids).is_err());
}

#[test]
fn classifies_running_and_closing_targets_without_rebinding() {
    let running_id = SessionId::parse("session-running").expect("valid fixture id");
    let closing_id = SessionId::parse("session-closing").expect("valid fixture id");
    let missing_id = SessionId::parse("session-missing").expect("valid fixture id");
    let sessions = vec![
        session(running_id.clone(), SessionLifecycle::Running),
        session(closing_id.clone(), SessionLifecycle::Closing),
    ];

    assert_eq!(
        classify_target(&running_id, &sessions),
        BroadcastTargetAvailability::Ready
    );
    assert_eq!(
        classify_target(&closing_id, &sessions),
        BroadcastTargetAvailability::NotRunning(SessionLifecycle::Closing)
    );
    assert_eq!(
        classify_target(&missing_id, &sessions),
        BroadcastTargetAvailability::Missing
    );
}

#[test]
fn target_projection_preserves_the_requested_order() {
    let first_id = SessionId::parse("session-first").expect("valid fixture id");
    let second_id = SessionId::parse("session-second").expect("valid fixture id");
    let live_sessions = vec![
        session(second_id.clone(), SessionLifecycle::Running),
        session(first_id.clone(), SessionLifecycle::Running),
    ];

    let checks = project_target_checks(&[first_id.clone(), second_id.clone()], &live_sessions);

    assert_eq!(checks[0].session_id, first_id);
    assert_eq!(checks[1].session_id, second_id);
}

fn session(session_id: SessionId, lifecycle: SessionLifecycle) -> SessionInfo {
    SessionInfo {
        session_id,
        target: SessionTarget::Local(LocalSessionTarget {
            program: OsString::from("pwsh"),
            args: Vec::new(),
            working_directory: None,
            environment: BTreeMap::new(),
        }),
        owner: SessionOwner::Service {
            name: "test".to_owned(),
        },
        size: TerminalSize::default(),
        lifecycle,
        exit_status: None,
    }
}
