use super::SurfaceMapping;

#[test]
fn remap_stays_hidden_until_a_visible_configure_and_successful_frame() {
    let mut state = SurfaceMapping::Mapped;
    assert!(state.hide());
    assert_eq!(state, SurfaceMapping::Hidden);
    assert!(state.show());
    assert_eq!(state, SurfaceMapping::Remapping);
    assert!(!state.can_render(false));
    assert!(!state.presented(false));
    assert_eq!(state, SurfaceMapping::Remapping);
    assert!(state.can_render(true));
    assert!(state.presented(true));
    assert_eq!(state, SurfaceMapping::Mapped);
    assert!(!state.presented(true));
}

#[test]
fn repeated_requests_are_idempotent_and_hide_cancels_pending_remap() {
    let mut state = SurfaceMapping::Mapped;
    assert!(state.hide());
    assert!(!state.hide());
    assert!(state.show());
    assert!(!state.show());
    assert!(state.hide());
    assert_eq!(state, SurfaceMapping::Hidden);
    assert!(!state.presented(true));
    assert!(state.show());
}
