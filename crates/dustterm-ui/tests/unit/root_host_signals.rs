
use std::collections::HashMap;

use dustterm_application::preferences::SettingsSnapshot;
use dustterm_domain::identity::SessionId;

use super::{allows_clipboard_write, expire_visual_bell};

#[test]
fn clipboard_write_requires_loaded_enabled_settings() {
    assert!(!allows_clipboard_write(None));
    let mut settings = SettingsSnapshot::default();
    settings.terminal.osc52_clipboard_write = false;
    assert!(!allows_clipboard_write(Some(&settings)));
    settings.terminal.osc52_clipboard_write = true;
    assert!(allows_clipboard_write(Some(&settings)));
}

#[test]
fn old_bell_timer_cannot_clear_newer_bell() {
    let first = SessionId::new();
    let second = SessionId::new();
    let mut bells = HashMap::from([(first.clone(), 2), (second.clone(), 1)]);
    assert!(!expire_visual_bell(&mut bells, &first, 1));
    assert_eq!(bells.get(&first), Some(&2));
    assert!(expire_visual_bell(&mut bells, &first, 2));
    assert_eq!(bells.get(&second), Some(&1));
}
