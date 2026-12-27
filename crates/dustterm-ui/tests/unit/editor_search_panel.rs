
use super::SearchPanelMode;

#[test]
fn find_shortcut_keeps_replace_collapsed() {
    assert_eq!(SearchPanelMode::Closed.show_find(), SearchPanelMode::Find);
    assert_eq!(SearchPanelMode::Replace.show_find(), SearchPanelMode::Find);
    assert!(SearchPanelMode::Find.is_visible());
    assert!(!SearchPanelMode::Find.shows_replace());
}

#[test]
fn replace_shortcut_opens_replace_from_any_search_mode() {
    assert_eq!(
        SearchPanelMode::Closed.show_replace(),
        SearchPanelMode::Replace
    );
    assert_eq!(
        SearchPanelMode::Find.show_replace(),
        SearchPanelMode::Replace
    );
    assert!(SearchPanelMode::Replace.shows_replace());
}

#[test]
fn close_hides_both_find_and_replace() {
    let closed = SearchPanelMode::Replace.close();
    assert_eq!(closed, SearchPanelMode::Closed);
    assert!(!closed.is_visible());
    assert!(!closed.shows_replace());
}
