
use super::shortcut_sequence_issue;
use crate::keybindings::KeybindingPlatform::{Linux, Mac, Windows};

#[test]
fn standalone_gpui_modifiers_are_rejected() {
    for input in ["Ctrl", "Shift", "Alt", "Cmd", "Win", "Fn"] {
        assert!(
            shortcut_sequence_issue(input, Windows).is_some(),
            "modifier-only input must be rejected: {input}"
        );
    }
    assert!(shortcut_sequence_issue("Ctrl+Shift+F12", Windows).is_none());
}

#[test]
fn ctrl_insert_is_recordable_on_windows_and_linux() {
    for platform in [Windows, Linux, Mac] {
        assert!(
            shortcut_sequence_issue("Ctrl+Insert", platform).is_none(),
            "Ctrl+Insert must stay configurable beside the default copy gesture"
        );
        assert!(shortcut_sequence_issue("Shift+Insert", platform).is_none());
    }
    for platform in [Windows, Linux, Mac] {
        assert!(shortcut_sequence_issue("Ctrl+C", platform).is_some());
        assert!(shortcut_sequence_issue("Ctrl+Shift+C", platform).is_some());
    }
    assert!(shortcut_sequence_issue("Cmd+C", Mac).is_some());
}

#[test]
fn existing_editing_keys_are_not_rejected() {
    for input in [
        "Tab",
        "Shift+Tab",
        "Enter",
        "Space",
        "Backspace",
        "Ctrl+Tab",
    ] {
        assert!(
            shortcut_sequence_issue(input, Windows).is_none(),
            "existing binding must stay valid: {input}"
        );
    }
}
