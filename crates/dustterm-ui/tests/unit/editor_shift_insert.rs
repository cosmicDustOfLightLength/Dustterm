
use super::is_shift_insert_paste;
use gpui_kit::{KeyDownEvent, Keystroke};

fn key_event(binding: &'static str, prefer_character_input: bool) -> KeyDownEvent {
    KeyDownEvent {
        keystroke: Keystroke::parse(binding).expect("test keystroke must be valid"),
        is_held: false,
        prefer_character_input,
    }
}

#[test]
fn shift_insert_paste_respects_ime_and_modifier_boundaries() {
    assert!(is_shift_insert_paste(&key_event("shift-insert", false)));
    assert!(!is_shift_insert_paste(&key_event("shift-insert", true)));
    assert!(!is_shift_insert_paste(&key_event(
        "ctrl-shift-insert",
        false
    )));
    assert!(!is_shift_insert_paste(&key_event(
        "alt-shift-insert",
        false
    )));
    assert!(!is_shift_insert_paste(&key_event("shift-delete", false)));
}
