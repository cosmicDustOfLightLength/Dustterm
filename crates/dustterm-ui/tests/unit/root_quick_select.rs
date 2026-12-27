
use super::*;
use crate::root::copy_test_frames::frame;
use dustterm_application::AppError;
use dustterm_domain::{identity::SessionId, sessions::SessionOwner};

#[test]
fn delayed_engine_or_projection_change_rejects_quick_copy() {
    let captured = frame(SessionId::new(), Default::default());
    let binding = UiSessionBinding {
        session_id: captured.session_id.clone(),
        session_generation: 3,
        owner: SessionOwner::Service {
            name: "test".to_owned(),
        },
    };
    let state = QuickSelectState {
        binding: binding.clone(),
        captured: captured.clone(),
        verification: None,
        matches: Arc::from([]),
        prefix: String::new(),
    };
    assert!(state.can_commit(Some(&binding), Some(&captured), Ok(())));
    assert!(!state.can_commit(
        Some(&binding),
        Some(&captured),
        Err(AppError::conflict("Test text"))
    ));
    let mut advanced = captured.clone();
    advanced.revision += 1;
    assert!(!state.can_commit(Some(&binding), Some(&advanced), Ok(())));
    let mut scrolled = captured.clone();
    scrolled.scrollback_offset += 1;
    assert!(!state.can_commit(Some(&binding), Some(&scrolled), Ok(())));
    let reconnected = UiSessionBinding {
        session_generation: 4,
        ..binding
    };
    assert!(!state.can_commit(Some(&reconnected), Some(&captured), Ok(())));
}
