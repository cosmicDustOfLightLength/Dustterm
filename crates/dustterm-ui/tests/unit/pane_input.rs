
use super::*;
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};

fn ui_binding(session: &str, tab: &str, pane: &str, generation: u64) -> UiSessionBinding {
    UiSessionBinding {
        session_id: SessionId::parse(session).unwrap(),
        owner: SessionOwner::Ui {
            tab_id: TabId::parse(tab).unwrap(),
            pane_id: PaneId::parse(pane).unwrap(),
        },
        session_generation: generation,
    }
}

fn service_binding(session: &str, agent: &str, generation: u64) -> UiSessionBinding {
    UiSessionBinding {
        session_id: SessionId::parse(session).unwrap(),
        owner: SessionOwner::Service {
            name: agent.to_owned(),
        },
        session_generation: generation,
    }
}

#[test]
fn composition_commit_keeps_binding_and_generation() {
    let target = ui_binding("session-a", "tab-a", "pane-a", 4);
    let mut state = PaneInputState::new(target.clone());

    let generation = state
        .update_composition("A😀\u{4e2d}", Some(3..4))
        .unwrap();
    assert_eq!(
        state
            .composition
            .as_ref()
            .map(ImeCompositionBinding::generation),
        Some(1)
    );
    assert_eq!(state.selection_bytes, 5..8);
    assert!(!state.can_send_kitty_associated_text());

    let (text, origin) = state.commit_text("Result").unwrap();
    assert_eq!(text, "Result");
    assert_eq!(origin, ImeTextSource::Composition { generation });
    assert_eq!(state.binding, target);
    assert!(state.can_send_kitty_associated_text());
}

#[test]
fn invalidated_old_generation_cannot_retarget_commit() {
    let old_binding = ui_binding("session-a", "tab-a", "pane-a", 4);
    let new_binding = ui_binding("session-a", "tab-a", "pane-a", 5);
    let mut old_state = PaneInputState::new(old_binding.clone());
    old_state.update_composition("Late", None);
    old_state.invalidate();

    assert_eq!(old_state.binding, old_binding);
    assert!(old_state.commit_text("Old commit").is_none());
    assert!(!old_state.can_send_kitty_associated_text());

    let mut new_state = PaneInputState::new(new_binding.clone());
    let (text, source) = new_state
        .commit_text("New text")
        .unwrap();
    assert_eq!(text, "New text");
    assert_eq!(source, ImeTextSource::Plain);
    assert_eq!(new_state.binding, new_binding);
}

#[test]
fn cancelled_composition_restores_plain_input() {
    let target = ui_binding("session-a", "tab-a", "pane-a", 2);
    let mut state = PaneInputState::new(target);
    state.update_composition("Uncommitted", None);
    assert!(!state.can_send_kitty_associated_text());

    state.cancel_composition();
    assert!(state.buffer.is_empty());
    assert!(state.can_send_kitty_associated_text());
    assert_eq!(
        state.commit_text("Plain text").unwrap().1,
        ImeTextSource::Plain
    );
}

#[test]
fn service_binding_is_preserved_without_live_focus_lookup() {
    let target = service_binding("session-agent", "service-a", 8);
    let mut state = PaneInputState::new(target.clone());

    let committed = state
        .commit_text("agent input")
        .unwrap();
    assert_eq!(committed.1, ImeTextSource::Plain);
    assert_eq!(state.binding, target);
}

#[test]
fn blur_rejects_late_commit_until_matching_fresh_keydown() {
    let target = ui_binding("session-a", "tab-a", "pane-a", 4);
    let mut state = PaneInputState::new(target);
    state.update_composition("preedit", None);

    state.lose_focus();
    assert!(state.commit_text("Late commit").is_none());
    assert!(state.focus_loss_pending);

    state.note_plain_keydown_after_focus_loss(Some("New character"));
    let (text, source) = state
        .commit_text("New character")
        .unwrap();
    assert_eq!(text, "New character");
    assert_eq!(source, ImeTextSource::Plain);
    assert!(!state.focus_loss_pending);
}

#[test]
fn refocused_handler_can_start_a_new_composition() {
    let target = ui_binding("session-a", "tab-a", "pane-a", 4);
    let mut state = PaneInputState::new(target);
    let old_generation = state.update_composition("Old group", None).unwrap();

    state.lose_focus();
    let new_generation = state.update_composition("New group", None).unwrap();
    assert!(new_generation > old_generation);

    let (text, source) = state.commit_text("New commit").unwrap();
    assert_eq!(text, "New commit");
    assert_eq!(
        source,
        ImeTextSource::Composition {
            generation: new_generation
        }
    );
}

#[test]
fn focused_input_gate_requires_exact_binding_identity() {
    let original = ui_binding("session-a", "tab-a", "pane-a", 4);
    let other_tab = ui_binding("session-a", "tab-b", "pane-a", 4);
    let other_pane = ui_binding("session-a", "tab-a", "pane-b", 4);
    let other_generation = ui_binding("session-a", "tab-a", "pane-a", 5);
    let agent = service_binding("session-a", "service-a", 4);

    assert!(input_binding_is_focused(
        &original,
        &original,
        Some(&original),
        true
    ));
    for stale in [&other_tab, &other_pane, &other_generation, &agent] {
        assert!(!input_binding_is_focused(
            &original,
            &original,
            Some(stale),
            true
        ));
    }
    assert!(!input_binding_is_focused(
        &original,
        &original,
        Some(&original),
        false
    ));
}

#[test]
fn cursor_projection_requires_exact_binding_and_session() {
    let original = ui_binding("session-a", "tab-a", "pane-a", 4);
    let reconnected = ui_binding("session-a", "tab-a", "pane-a", 5);
    let other_session = SessionId::parse("session-b").unwrap();
    let session_a = SessionId::parse("session-a").unwrap();

    assert!(projection_matches_binding(
        &original, &original, &session_a, true
    ));
    assert!(!projection_matches_binding(
        &original,
        &reconnected,
        &session_a,
        true
    ));
    assert!(!projection_matches_binding(
        &original,
        &original,
        &other_session,
        true
    ));
    assert!(!projection_matches_binding(
        &original, &original, &session_a, false
    ));
}

#[test]
fn utf16_selection_round_trip_keeps_unicode_boundaries() {
    let text = "A😀\u{4e2d}";
    let bytes = utf16_range_to_bytes(text, 1..4);
    assert_eq!(bytes, 1..8);
    assert_eq!(bytes_to_utf16_range(text, bytes), 1..4);

    assert_eq!(utf16_range_to_bytes(text, 2..3), 1..5);
    assert_eq!(utf16_range_to_bytes(text, 99..101), text.len()..text.len());
}

#[test]
fn blur_without_composition_preserves_direct_text_commit_on_refocus() {
    let target = ui_binding("session-a", "tab-a", "pane-a", 1);
    let mut state = PaneInputState::new(target);

    state.lose_focus();
    assert!(!state.needs_focus_loss_cancellation());
    assert_eq!(
        state.commit_text(", "),
        Some((", ".to_owned(), ImeTextSource::Plain))
    );
}
