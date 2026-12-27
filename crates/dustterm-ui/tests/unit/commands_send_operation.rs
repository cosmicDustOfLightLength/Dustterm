
use super::send_state::{SendOperationKind, SendOperationState};
use super::{ReadStatusSlot, settle_panel_load_status};

#[test]
fn stale_completion_after_session_switch_keeps_the_new_send_active() {
    let mut state = SendOperationState::default();
    let old_command = state
        .begin(SendOperationKind::Command)
        .expect("the first command should acquire the send slot");

    state.invalidate();
    let new_command = state
        .begin(SendOperationKind::Command)
        .expect("the new session should accept another command");

    assert!(!state.finish(old_command));
    assert!(state.active.is_some());
    assert!(state.finish(new_command));
    assert!(state.active.is_none());
}

#[test]
fn reconnect_keeps_the_old_write_busy_until_its_receipt() {
    let mut state = SendOperationState::default();
    let old_command = state
        .begin(SendOperationKind::Command)
        .expect("the command should acquire the send slot");

    assert!(state.begin(SendOperationKind::Command).is_none());
    assert!(state.finish(old_command));
    let reconnected_command = state
        .begin(SendOperationKind::Command)
        .expect("a new binding can submit after the old writer receipt converges");
    assert!(state.finish(reconnected_command));
}

#[test]
fn command_and_broadcast_cannot_own_the_send_slot_together() {
    let mut state = SendOperationState::default();
    let command = state
        .begin(SendOperationKind::Command)
        .expect("the command should acquire an idle send slot");

    assert!(state.begin(SendOperationKind::Broadcast).is_none());
    assert!(state.finish(command));

    let broadcast = state
        .begin(SendOperationKind::Broadcast)
        .expect("broadcast should start after the command receipt");
    assert!(state.begin(SendOperationKind::Command).is_none());
    assert!(state.finish(broadcast));
    assert!(state.active.is_none());
}

#[test]
fn panel_load_success_keeps_the_target_switch_warning() {
    let mut status = Some("Test text".to_owned());
    let mut slot = ReadStatusSlot::default();

    settle_panel_load_status(&mut status, Vec::new(), None, &mut slot);

    assert_eq!(
        status.as_deref(),
        Some("Test text"),
        "a successful read must not erase the warning the switch just published"
    );
}

#[test]
fn late_panel_success_does_not_clear_a_newer_operation_status() {
    let mut status = None;
    let mut slot = ReadStatusSlot::default();
    settle_panel_load_status(&mut status, vec!["Failed to load".to_owned()], None, &mut slot);
    assert_eq!(status.as_deref(), Some("Failed to load"));

    status = Some("Test text 2".to_owned());
    assert_eq!(
        status.as_deref(),
        Some("Test text 2"),
        "the first switch must publish its own prompt before the return switch replaces it"
    );
    status = Some("Test text".to_owned());
    settle_panel_load_status(&mut status, Vec::new(), None, &mut slot);
    assert_eq!(
        status.as_deref(),
        Some("Test text"),
        "neither read may overwrite the newest switch feedback"
    );
}

#[test]
fn panel_retry_clears_only_its_own_failure_and_restores_the_conflict_fallback() {
    let mut status = None;
    let mut slot = ReadStatusSlot::default();
    settle_panel_load_status(&mut status, vec!["Failed to load".to_owned()], None, &mut slot);
    settle_panel_load_status(&mut status, Vec::new(), None, &mut slot);
    assert_eq!(status, None, "the retry owns the failure it replaces");

    settle_panel_load_status(
        &mut status,
        Vec::new(),
        Some("Configuration conflict".to_owned()),
        &mut slot,
    );
    assert_eq!(
        status.as_deref(),
        Some("Configuration conflict"),
        "a clean load must still surface the panel's own conflict notice"
    );
    settle_panel_load_status(
        &mut status,
        Vec::new(),
        Some("Configuration conflict".to_owned()),
        &mut slot,
    );
    assert_eq!(status.as_deref(), Some("Configuration conflict"));
}

#[test]
fn panel_failure_replaces_the_switch_warning_and_keeps_ownership() {
    let mut status = Some("Test text 3".to_owned());
    let mut slot = ReadStatusSlot::default();
    settle_panel_load_status(
        &mut status,
        vec!["Test text 4".to_owned()],
        None,
        &mut slot,
    );
    assert_eq!(status.as_deref(), Some("Test text 4"));

    settle_panel_load_status(&mut status, Vec::new(), None, &mut slot);
    assert_eq!(
        status, None,
        "after the failure is retried away the stale switch warning must not return"
    );
}

#[test]
fn history_read_success_preserves_send_and_broadcast_confirmations() {
    for confirmation in [
        "Test text 5",
        "Test text 1, 0",
        "Workflow completed",
        "History entry deleted",
        "Test text 3 2",
    ] {
        let mut status = Some(confirmation.to_owned());
        let mut slot = ReadStatusSlot::default();
        slot.settle(&mut status, None);
        assert_eq!(
            status.as_deref(),
            Some(confirmation),
            "a history refresh must not hide the operation result that triggered it"
        );
    }
}

#[test]
fn history_read_settles_its_own_failure_only() {
    let mut status = None;
    let mut slot = ReadStatusSlot::default();
    slot.publish(&mut status, "Test text 6".to_owned());
    assert_eq!(status.as_deref(), Some("Test text 6"));

    slot.settle(&mut status, None);
    assert_eq!(status, None);

    status = Some("History entry deleted".to_owned());
    slot.settle(&mut status, None);
    assert_eq!(status.as_deref(), Some("History entry deleted"));
}

#[test]
fn explicit_history_search_replaces_status_but_automatic_reload_does_not() {
    let mut status = Some("Test text 3".to_owned());
    let mut slot = ReadStatusSlot::default();
    slot.replace(&mut status);
    assert_eq!(
        status, None,
        "a user-initiated search may dismiss the previous prompt"
    );

    let mut switch_status = Some("Test text 3".to_owned());
    let mut settle_slot = ReadStatusSlot::default();
    settle_slot.settle(&mut switch_status, None);
    assert_eq!(
        switch_status.as_deref(),
        Some("Test text 3"),
        "automatic reloads must keep the switch warning visible"
    );
}

#[test]
fn panel_conflict_fallback_is_not_cleared_by_a_clean_read() {
    let mut status = Some("Configuration conflict".to_owned());
    let mut slot = ReadStatusSlot {
        owned: Some("Configuration conflict".to_owned()),
    };

    settle_panel_load_status(
        &mut status,
        Vec::new(),
        Some("Configuration conflict".to_owned()),
        &mut slot,
    );

    assert_eq!(
        status.as_deref(),
        Some("Configuration conflict"),
        "a clean read must keep the panel's own conflict notice"
    );
}
