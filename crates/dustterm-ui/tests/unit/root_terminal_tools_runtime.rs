
use super::*;

fn owner(source: u64, pane_generation: u64) -> TerminalToolsOwner {
    TerminalToolsOwner {
        source_id: EntityId::from(source),
        session_id: SessionId::parse("session-a").expect("valid fixture session id"),
        scope: TerminalToolsOwnerScope::Workspace {
            pane_id: PaneId::parse("pane-a").expect("valid fixture pane id"),
            generation: pane_generation,
        },
    }
}

#[test]
fn replacement_search_rejects_stale_request_id() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(1, 3);
    let first = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Search,
            Some(41),
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("first search begins");
    let first_cancellation = runtime
        .cancellation_token(&first)
        .expect("search carries a cancellation token");
    let first_commit_gate = runtime
        .search_commit_gate(&first)
        .expect("search carries a viewport commit gate");
    let second = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Search,
            Some(42),
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("a new search replaces a cancellable request");

    assert!(!runtime.is_current(&first));
    assert!(runtime.is_current(&second));
    assert!(first_cancellation.is_cancelled());
    assert!(first_commit_gate.is_cancelled());
    assert!(
        !runtime
            .cancellation_token(&second)
            .expect("replacement search carries its own token")
            .is_cancelled()
    );
    assert!(!runtime.is_search_current(&owner, 41));
    assert!(runtime.is_search_current(&owner, 42));
}

#[test]
fn cancel_search_signals_backend_cancellation() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(2, 1);
    let request = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Search,
            Some(7),
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("search begins");
    let cancellation = runtime
        .cancellation_token(&request)
        .expect("search carries a cancellation token");
    let commit_gate = runtime
        .search_commit_gate(&request)
        .expect("search carries a viewport commit gate");

    runtime.cancel(&owner, TerminalToolsRequestKind::Search);

    assert!(cancellation.is_cancelled());
    assert!(commit_gate.is_cancelled());
    assert!(!commit_gate.try_commit());
    assert!(!runtime.is_current(&request));
}

#[test]
fn search_commit_gate_linearizes_cancel_and_reveal() {
    let cancelled = UiTerminalSearchCommitGate::new();
    assert!(cancelled.cancel());
    assert!(cancelled.is_cancelled());
    assert!(!cancelled.try_commit());

    let committed = UiTerminalSearchCommitGate::new();
    assert!(committed.try_commit());
    assert!(!committed.cancel());
    assert!(!committed.is_cancelled());
}

#[test]
fn selection_copy_gate_waits_for_latest_ack() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(12, 2);
    let first = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("selection begins");
    let first_ack = runtime
        .selection_ack(&owner)
        .expect("selection exposes its completion gate");
    assert_eq!(first_ack.result(), None);
    assert!(runtime.has_pending_selection(&owner));

    runtime.finish_selection(&first, true);
    assert_eq!(first_ack.result(), Some(true));
    assert!(!runtime.has_pending_selection(&owner));

    let stale = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("next drag endpoint replaces the previous one");
    let stale_ack = runtime
        .selection_ack(&owner)
        .expect("replacement owns a fresh completion gate");
    assert_eq!(stale_ack.result(), None);
    assert!(runtime.has_pending_selection(&owner));

    let newest = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("latest endpoint supersedes the stale request");
    assert_eq!(stale_ack.result(), Some(false));
    let newest_ack = runtime.selection_ack(&owner).expect("new gate");
    assert_eq!(newest_ack.result(), None);
    runtime.finish_selection(&newest, true);
    assert_eq!(newest_ack.result(), Some(true));
    assert!(!runtime.is_current(&stale));
}

#[test]
fn confirmed_selection_survives_ack_until_snapshot_reconciles_it() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(17, 2);
    runtime.set_confirmed_selection_present(&owner, true);
    let request = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("selection begins");

    assert!(runtime.selection_may_be_present(&owner));
    runtime.finish_selection(&request, true);

    assert!(!runtime.has_pending_selection(&owner));
    assert!(runtime.selection_may_be_present(&owner));
    runtime.set_confirmed_selection_present(&owner, false);
    assert!(!runtime.selection_may_be_present(&owner));
}

#[test]
fn stale_snapshot_cannot_clear_newer_confirmed_selection() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(18, 2);
    runtime.set_confirmed_selection_present(&owner, true);
    let stale_watermark = runtime
        .confirmed_selection_watermark(&owner)
        .expect("confirmed selection exposes its watermark");

    runtime.set_confirmed_selection_present(&owner, true);
    assert!(!runtime.clear_confirmed_selection_if_unchanged(&owner, Some(stale_watermark)));
    assert!(runtime.selection_may_be_present(&owner));

    let fresh_watermark = runtime
        .confirmed_selection_watermark(&owner)
        .expect("new acknowledgement owns a new watermark");
    assert_ne!(stale_watermark, fresh_watermark);
    assert!(runtime.clear_confirmed_selection_if_unchanged(&owner, Some(fresh_watermark)));
    assert!(!runtime.selection_may_be_present(&owner));
}

#[test]
fn snapshot_reconcile_is_scoped_to_unchanged_owner_watermark() {
    let mut runtime = TerminalToolsRuntime::default();
    let first = owner(19, 1);
    let second = owner(20, 1);

    runtime.set_confirmed_selection_present(&first, true);
    assert!(!runtime.clear_confirmed_selection_if_unchanged(&first, None));
    assert!(runtime.selection_may_be_present(&first));

    let first_watermark = runtime.confirmed_selection_watermark(&first);
    runtime.set_confirmed_selection_present(&second, true);
    assert!(runtime.clear_confirmed_selection_if_unchanged(&first, first_watermark));
    assert!(!runtime.selection_may_be_present(&first));
    assert!(runtime.selection_may_be_present(&second));
}

#[test]
fn pending_selection_keeps_interrupt_guard_after_snapshot_clear() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(21, 3);
    runtime.set_confirmed_selection_present(&owner, true);
    let watermark = runtime.confirmed_selection_watermark(&owner);
    let request = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("selection begins");

    assert!(runtime.clear_confirmed_selection_if_unchanged(&owner, watermark));
    assert!(!runtime.confirmed_selection_present.contains_key(&owner));
    assert!(runtime.selection_may_be_present(&owner));

    runtime.finish_selection(&request, true);
    assert!(!runtime.has_pending_selection(&owner));
    assert!(!runtime.selection_may_be_present(&owner));
}

#[test]
fn selection_ack_finish_is_first_write_wins() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(22, 4);
    let accepted_request = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("selection begins");
    let accepted_ack = runtime
        .selection_ack(&owner)
        .expect("selection exposes its completion gate");
    runtime.finish_selection(&accepted_request, true);
    assert_eq!(accepted_ack.result(), Some(true));

    let _replacement = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("a later move replaces the accepted request");
    assert_eq!(accepted_ack.result(), Some(true));

    let pending_request = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("pending move begins");
    let pending_ack = runtime
        .selection_ack(&owner)
        .expect("pending move owns a completion gate");
    assert_eq!(pending_ack.result(), None);
    let _newest = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("newer move replaces the pending one");
    assert_eq!(pending_ack.result(), Some(false));
    assert!(!runtime.is_current(&pending_request));
}

#[test]
fn selection_anchor_ack_is_stable_across_moves_and_scoped_to_gesture() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(13, 4);
    let anchor = runtime
        .begin_with_gesture_id(
            owner.clone(),
            TerminalToolsRequestKind::SelectionAnchor,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
            Some(77),
        )
        .expect("mouse down anchor begins");
    let anchor_ack = runtime
        .selection_anchor_ack(&owner, 77)
        .expect("matching gesture can wait for its anchor");
    let anchor_cancellation = runtime
        .cancellation_token(&anchor)
        .expect("anchor has a cancellation token");
    runtime.finish_selection(&anchor, true);

    let first_move = runtime
        .begin_with_gesture_id(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
            Some(77),
        )
        .expect("first move begins");
    assert_eq!(
        runtime.selection_ack(&owner).and_then(|ack| ack.result()),
        None
    );
    let second_move = runtime
        .begin_with_gesture_id(
            owner.clone(),
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
            Some(77),
        )
        .expect("new move replaces the pending move");
    let second_move_cancellation = runtime
        .cancellation_token(&second_move)
        .expect("move has a cancellation token");
    assert_eq!(
        runtime.selection_ack(&owner).and_then(|ack| ack.result()),
        None
    );
    assert!(!runtime.is_current(&first_move));
    assert!(!anchor_cancellation.is_cancelled());
    assert_eq!(anchor_ack.result(), Some(true));
    assert_eq!(
        runtime
            .selection_anchor_ack(&owner, 77)
            .and_then(|ack| ack.result()),
        Some(true)
    );

    let next_anchor = runtime
        .begin_with_gesture_id(
            owner.clone(),
            TerminalToolsRequestKind::SelectionAnchor,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
            Some(88),
        )
        .expect("a later mouse down replaces the previous anchor");
    assert!(runtime.selection_anchor_ack(&owner, 77).is_none());
    assert!(!runtime.is_current(&second_move));
    assert!(second_move_cancellation.is_cancelled());
    assert_eq!(
        runtime
            .selection_anchor_ack(&owner, 88)
            .and_then(|ack| ack.result()),
        None
    );
    runtime.cancel_selection_gesture(&owner, 88);
    assert!(!runtime.is_current(&next_anchor));
    assert!(runtime.selection_anchor_ack(&owner, 88).is_none());
}

#[test]
fn reused_tool_entity_rejects_old_pane_generation() {
    let mut runtime = TerminalToolsRuntime::default();
    let old_owner = owner(7, 2);
    let new_owner = owner(7, 3);
    let old = runtime
        .begin(
            old_owner,
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("selection begins");
    let new = runtime
        .begin(
            new_owner,
            TerminalToolsRequestKind::Selection,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("rebound tool view accepts a new generation");

    assert!(!runtime.is_current(&old));
    assert!(runtime.is_current(&new));
}

#[test]
fn log_mutation_rejects_duplicate_until_completion() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(9, 1);
    let first = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::LogMutation,
            None,
            TerminalToolsRequestPolicy::RejectWhileRunning,
        )
        .expect("log mutation begins");

    assert!(
        runtime
            .begin(
                owner.clone(),
                TerminalToolsRequestKind::LogMutation,
                None,
                TerminalToolsRequestPolicy::RejectWhileRunning,
            )
            .is_none()
    );
    runtime.finish(&first);
    assert!(
        runtime
            .begin(
                owner,
                TerminalToolsRequestKind::LogMutation,
                None,
                TerminalToolsRequestPolicy::RejectWhileRunning,
            )
            .is_some()
    );
}

#[test]
fn session_cleanup_cancels_reads_and_preserves_log_receipt_owner() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(10, 4);
    let search = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::Search,
            Some(2),
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("search begins");
    let log = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::LogMutation,
            None,
            TerminalToolsRequestPolicy::RejectWhileRunning,
        )
        .expect("log write begins");

    runtime.cancel_session(&owner.session_id);

    assert!(!runtime.is_current(&search));
    assert!(runtime.is_current(&log));
}

#[test]
fn selection_conflict_is_suppressed_only_for_reconnect_generation_changes() {
    let pane_id = PaneId::new();
    let binding = UiSessionBinding {
        session_id: SessionId::new(),
        owner: SessionOwner::Ui {
            tab_id: dustterm_domain::identity::TabId::new(),
            pane_id,
        },
        session_generation: 4,
    };
    let mut rebound = binding.clone();
    rebound.session_generation = 5;

    assert!(selection_conflict_is_generation_race(
        PublicErrorCode::Conflict,
        &binding,
        None,
        false,
    ));
    assert!(selection_conflict_is_generation_race(
        PublicErrorCode::Conflict,
        &binding,
        Some(&rebound),
        false,
    ));
    assert!(selection_conflict_is_generation_race(
        PublicErrorCode::Conflict,
        &binding,
        Some(&binding),
        true,
    ));
    assert!(!selection_conflict_is_generation_race(
        PublicErrorCode::Conflict,
        &binding,
        Some(&binding),
        false,
    ));
    assert!(!selection_conflict_is_generation_race(
        PublicErrorCode::NotFound,
        &binding,
        Some(&rebound),
        true,
    ));
}

#[test]
fn log_mutation_has_priority_over_state_refresh() {
    let mut runtime = TerminalToolsRuntime::default();
    let owner = owner(11, 5);
    let refresh = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::LogRead,
            None,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        )
        .expect("refresh begins");

    runtime.cancel(&owner, TerminalToolsRequestKind::LogRead);
    let mutation = runtime
        .begin(
            owner.clone(),
            TerminalToolsRequestKind::LogMutation,
            None,
            TerminalToolsRequestPolicy::RejectWhileRunning,
        )
        .expect("mutation begins after refresh is invalidated");

    assert!(!runtime.is_current(&refresh));
    assert!(runtime.is_running(&owner, TerminalToolsRequestKind::LogMutation));
    runtime.finish(&mutation);
    assert!(!runtime.is_running(&owner, TerminalToolsRequestKind::LogMutation));
}
