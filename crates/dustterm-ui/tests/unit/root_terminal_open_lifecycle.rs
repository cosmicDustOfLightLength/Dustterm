
use std::collections::HashMap;

use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::{SessionLifecycle, SessionOwner},
};

use crate::root::terminal_open::{
    lifecycle_context_generation_is_current, lifecycle_context_request_is_current,
    lifecycle_retains_terminal_history, register_lifecycle_context_request,
};

fn test_owner() -> SessionOwner {
    SessionOwner::Ui {
        tab_id: TabId::new(),
        pane_id: PaneId::new(),
    }
}

#[test]
fn delayed_lifecycle_results_are_fenced_by_restart_and_running_ticket() {
    let session_id = SessionId::new();
    let owner = test_owner();
    let mut request_generation = 0;
    let mut requests = HashMap::new();

    let old_running_ticket = register_lifecycle_context_request(
        &mut request_generation,
        &mut requests,
        session_id.clone(),
        owner.clone(),
    );
    let old_context_generation = 7;

    requests.remove(&session_id);
    let starting_ticket = register_lifecycle_context_request(
        &mut request_generation,
        &mut requests,
        session_id.clone(),
        owner.clone(),
    );

    requests.remove(&session_id);
    let current_service_generation = 8;
    let running_ticket = register_lifecycle_context_request(
        &mut request_generation,
        &mut requests,
        session_id.clone(),
        owner.clone(),
    );

    for _result_kind in ["context", "empty", "error"] {
        assert!(!lifecycle_context_request_is_current(
            requests.get(&session_id),
            old_running_ticket,
            &owner,
        ));
    }
    assert!(!lifecycle_context_request_is_current(
        requests.get(&session_id),
        starting_ticket,
        &owner,
    ));
    assert!(lifecycle_context_request_is_current(
        requests.get(&session_id),
        running_ticket,
        &owner,
    ));

    assert!(!lifecycle_context_generation_is_current(
        old_context_generation,
        Some(current_service_generation),
    ));
    assert!(lifecycle_context_generation_is_current(
        current_service_generation,
        Some(current_service_generation),
    ));
    assert!(lifecycle_context_generation_is_current(1, None));
}

#[test]
fn newer_lifecycle_request_fences_the_initial_ready_ticket() {
    let session_id = SessionId::new();
    let owner = test_owner();
    let mut request_generation = 0;
    let mut requests = HashMap::new();

    let ready_ticket = register_lifecycle_context_request(
        &mut request_generation,
        &mut requests,
        session_id.clone(),
        owner.clone(),
    );
    assert!(lifecycle_context_request_is_current(
        requests.get(&session_id),
        ready_ticket,
        &owner,
    ));
    requests.get_mut(&session_id).unwrap().output_during_lookup = Some(true);

    let lifecycle_ticket = register_lifecycle_context_request(
        &mut request_generation,
        &mut requests,
        session_id.clone(),
        owner.clone(),
    );
    assert!(!lifecycle_context_request_is_current(
        requests.get(&session_id),
        ready_ticket,
        &owner,
    ));
    assert!(lifecycle_context_request_is_current(
        requests.get(&session_id),
        lifecycle_ticket,
        &owner,
    ));
    assert_eq!(requests[&session_id].output_during_lookup, Some(false));
}

#[test]
fn only_recoverable_ended_lifecycles_retain_terminal_history_binding() {
    assert!(lifecycle_retains_terminal_history(SessionLifecycle::Exited));
    assert!(lifecycle_retains_terminal_history(SessionLifecycle::Failed));
    for lifecycle in [
        SessionLifecycle::Starting,
        SessionLifecycle::Running,
        SessionLifecycle::Closing,
        SessionLifecycle::Closed,
    ] {
        assert!(!lifecycle_retains_terminal_history(lifecycle));
    }
}
