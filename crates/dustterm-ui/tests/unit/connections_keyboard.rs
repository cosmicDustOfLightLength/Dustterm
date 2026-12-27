
use super::shortcut_may_save;

#[test]
fn save_shortcut_respects_text_and_nested_owners() {
    assert!(shortcut_may_save(false, false, false, false));
    assert!(!shortcut_may_save(true, false, false, false));
    assert!(!shortcut_may_save(false, true, false, false));
    assert!(!shortcut_may_save(false, false, true, false));
    assert!(!shortcut_may_save(false, false, false, true));
}
