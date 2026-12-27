
use dustterm_application::platform::window_state::{ClosePolicy, close_policy};

#[test]
fn ordinary_close_hides_only_with_an_installed_tray_owner() {
    assert_eq!(close_policy(true), ClosePolicy::HideToTray);
    assert_eq!(close_policy(false), ClosePolicy::RequestQuit);
}
