
use super::{PaneId, SplitDirection, TerminalLayoutNode, zoom_for_projection};

#[test]
fn zoom_tracks_focus_and_exits_for_removed_or_single_pane() {
    let a = PaneId::new();
    let b = PaneId::new();
    let c = PaneId::new();
    let layout = TerminalLayoutNode::pane(a.clone())
        .split_pane(&a, b.clone(), SplitDirection::Horizontal, "first", false)
        .unwrap()
        .split_pane(&b, c.clone(), SplitDirection::Vertical, "second", false)
        .unwrap();
    assert_eq!(
        zoom_for_projection(Some(&a), &layout, &b, false),
        Some(b.clone())
    );
    assert_eq!(zoom_for_projection(Some(&a), &layout, &a, true), None);
    let without_a = TerminalLayoutNode::pane(b.clone())
        .split_pane(&b, c.clone(), SplitDirection::Vertical, "second", false)
        .unwrap();
    assert_eq!(zoom_for_projection(Some(&a), &without_a, &b, false), None);
    assert_eq!(
        zoom_for_projection(Some(&b), &TerminalLayoutNode::pane(b.clone()), &b, false),
        None
    );
    assert_eq!(zoom_for_projection(None, &layout, &a, false), None);
}
