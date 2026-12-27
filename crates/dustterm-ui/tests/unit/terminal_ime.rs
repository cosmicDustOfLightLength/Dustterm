
#[path = "../../src/root/terminal_ime.rs"]
mod terminal_ime;

use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};
use terminal_ime::{ImeInputDecision, ImeTextSource, TerminalImeState};

fn binding(session: &str, tab: &str, pane: &str, generation: u64) -> UiSessionBinding {
    UiSessionBinding {
        session_id: SessionId::parse(session).unwrap(),
        owner: SessionOwner::Ui {
            tab_id: TabId::parse(tab).unwrap(),
            pane_id: PaneId::parse(pane).unwrap(),
        },
        session_generation: generation,
    }
}

#[test]
fn preedit_updates_keep_binding_and_commit_returns_original_target() {
    let target = binding("session-a", "tab-a", "pane-a", 4);
    let mut state = TerminalImeState::new(target.clone());

    let first = state.begin_or_update_composition();
    let updated = state.begin_or_update_composition();
    assert_eq!(first, updated);
    assert_eq!(
        state.accept_plain_text(Some(&target), "\u{4e2d}\u{6587}"),
        ImeInputDecision::CompositionActive
    );

    let decision = state.commit_composition(Some(&updated), Some(&target), "\u{4e2d}\u{6587}");
    let ImeInputDecision::Accepted(committed) = decision else {
        panic!("Test text");
    };
    assert_eq!(committed.session, target);
    assert_eq!(committed.text, "\u{4e2d}\u{6587}");
    assert_eq!(
        committed.source,
        ImeTextSource::Composition { generation: 1 }
    );
}

#[test]
fn stale_composition_is_rejected_after_binding_changes() {
    let old_target = binding("session-a", "tab-a", "pane-a", 4);
    let new_target = binding("session-a", "tab-a", "pane-a", 5);
    let mut state = TerminalImeState::new(old_target.clone());
    let old_token = state.begin_or_update_composition();

    let retired = state
        .cancel_for_focus_loss()
        .unwrap();
    assert_eq!(retired, old_token);
    assert_eq!(
        state.commit_composition(Some(&old_token), Some(&new_target), "Late text"),
        ImeInputDecision::Stale {
            expected: old_target,
        }
    );
}

#[test]
fn old_session_commit_cannot_be_retargeted_to_new_focus() {
    let old_target = binding("session-a", "tab-a", "pane-a", 2);
    let new_target = binding("session-b", "tab-b", "pane-b", 1);
    let mut state = TerminalImeState::new(old_target.clone());
    let token = state.begin_or_update_composition();

    assert_eq!(
        state.commit_composition(Some(&token), Some(&new_target), "Late commit"),
        ImeInputDecision::Stale {
            expected: old_target,
        }
    );
}

#[test]
fn stale_token_does_not_cancel_a_newer_composition() {
    let target = binding("session-a", "tab-a", "pane-a", 2);
    let mut state = TerminalImeState::new(target.clone());
    let old_token = state.begin_or_update_composition();
    assert_eq!(state.cancel_for_close(), Some(old_token.clone()));
    let current_token = state.begin_or_update_composition();

    assert!(current_token.generation() > old_token.generation());
    assert!(matches!(
        state.commit_composition(Some(&old_token), Some(&target), "Old text"),
        ImeInputDecision::Stale { .. }
    ));
    assert_eq!(
        state.accept_plain_text(Some(&target), "duplicate"),
        ImeInputDecision::CompositionActive
    );
    assert!(matches!(
        state.commit_composition(Some(&current_token), Some(&target), "New text"),
        ImeInputDecision::Accepted(_)
    ));
}

#[test]
fn composition_suppresses_duplicate_text_but_plain_input_recovers_after_cancel() {
    let target = binding("session-a", "tab-a", "pane-a", 2);
    let mut state = TerminalImeState::new(target.clone());
    let _token = state.begin_or_update_composition();

    assert_eq!(
        state.accept_plain_text(Some(&target), "n"),
        ImeInputDecision::CompositionActive
    );
    assert_eq!(
        state.accept_plain_text(Some(&target), "duplicate"),
        ImeInputDecision::CompositionActive
    );

    assert!(state.cancel_for_close().is_some());
    assert!(matches!(
        state.accept_plain_text(Some(&target), "x"),
        ImeInputDecision::Accepted(_)
    ));
}

#[test]
fn stale_handler_plain_text_is_not_retargeted() {
    let old_target = binding("session-a", "tab-a", "pane-a", 2);
    let new_target = binding("session-b", "tab-b", "pane-b", 1);
    let state = TerminalImeState::new(old_target.clone());

    assert_eq!(
        state.accept_plain_text(Some(&new_target), "unexpected"),
        ImeInputDecision::Stale {
            expected: old_target,
        }
    );
}

#[test]
fn unbound_composition_commit_is_rejected() {
    let target = binding("session-a", "tab-a", "pane-a", 2);
    let mut state = TerminalImeState::new(target.clone());

    assert_eq!(
        state.commit_composition(None, Some(&target), "Test text 2"),
        ImeInputDecision::Unbound
    );
}
