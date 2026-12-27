//! IME candidate geometry and cancellation regressions for pane input handlers.

use super::*;
use dustterm_application::preferences::TerminalSettings;
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};
use dustterm_terminal::snapshot::TerminalCursorShape;

fn ime_projection(scrollback_offset: usize) -> PaneImeProjection {
    PaneImeProjection {
        cursor: TerminalCursor {
            row: 2,
            column: 5,
            shape: TerminalCursorShape::Block,
            style_from_terminal: false,
            blink_from_terminal: false,
            blinking: false,
            visible: true,
        },
        scrollback_offset,
        metrics: TerminalMetrics::from_settings(&TerminalSettings::default(), &[]),
    }
}

#[test]
fn historical_ime_projection_cannot_supply_candidate_anchor() {
    let historical = ime_projection(7);
    let live = ime_projection(0);

    assert!(!historical.allows_candidate_position());
    assert!(live.allows_candidate_position());
}

#[test]
fn cancelling_marked_text_clears_preedit_without_commit_state() {
    let binding = UiSessionBinding {
        session_id: SessionId::parse("session-ime").unwrap(),
        owner: SessionOwner::Ui {
            tab_id: TabId::parse("tab-ime").unwrap(),
            pane_id: PaneId::parse("pane-ime").unwrap(),
        },
        session_generation: 3,
    };
    let mut state = PaneInputState::new(binding);

    let _ = state.update_composition("Test text", None);
    assert!(state.composition.is_some());
    assert_eq!(state.buffer, "Test text");

    state.cancel_composition();
    assert!(state.composition.is_none());
    assert!(state.buffer.is_empty());
    assert!(state.can_send_kitty_associated_text());
}
