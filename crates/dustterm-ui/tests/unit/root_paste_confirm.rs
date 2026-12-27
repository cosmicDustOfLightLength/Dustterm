
use super::{PREVIEW_LINE_CHARS, input_target_matches, preview, single_line};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};

#[test]
fn preview_counts_all_newline_forms_and_preserves_trailing_empty_line() {
    let (count, shown) = preview("\u{4e00}\r\n\u{4e8c}\r\u{4e09}\n\u{56db}\n");
    assert_eq!(count, 5);
    assert_eq!(shown, "\u{4e00}\n\u{4e8c}\n\u{4e09}\n\u{56db}");
}

#[test]
fn preview_truncates_long_unicode_lines_on_character_boundaries() {
    let text = "\u{5b57}".repeat(PREVIEW_LINE_CHARS + 1);
    let (count, shown) = preview(&text);
    assert_eq!(count, 1);
    assert_eq!(shown, format!("{}…", "\u{5b57}".repeat(PREVIEW_LINE_CHARS)));
}

#[test]
fn confirmation_rejects_stale_binding_and_input_entity() {
    let original = UiSessionBinding {
        session_id: SessionId::new(),
        owner: SessionOwner::Ui {
            tab_id: TabId::new(),
            pane_id: PaneId::new(),
        },
        session_generation: 1,
    };
    let mut reconnected = original.clone();
    reconnected.session_generation += 1;
    let mut moved = original.clone();
    moved.owner = SessionOwner::Ui {
        tab_id: TabId::new(),
        pane_id: PaneId::new(),
    };
    assert!(input_target_matches(
        &original,
        Some(&original),
        Some(&original),
        true
    ));
    assert!(!input_target_matches(
        &original,
        Some(&reconnected),
        Some(&reconnected),
        true
    ));
    assert!(!input_target_matches(
        &original,
        Some(&moved),
        Some(&original),
        true
    ));
    assert!(!input_target_matches(
        &original,
        Some(&original),
        Some(&original),
        false
    ));
    assert!(!input_target_matches(
        &original,
        None,
        Some(&original),
        true
    ));
}

#[test]
fn single_line_preserves_non_newline_text() {
    assert_eq!(single_line("a\r\nb\rc\nd\n"), "a b c d ");
}
