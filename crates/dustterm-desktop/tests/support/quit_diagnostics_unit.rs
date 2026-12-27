
use super::{ActiveTiming, is_same_poll, source_basename};

#[test]
fn source_basename_drops_both_build_path_families() {
    assert_eq!(
        source_basename("C:\\private-build\\src\\actions.rs"),
        "actions.rs"
    );
    assert_eq!(
        source_basename("/private-build/src/actions.rs"),
        "actions.rs"
    );
    assert_eq!(source_basename("actions.rs"), "actions.rs");
}

#[test]
fn same_poll_requires_the_original_poll_start() {
    let timing = gpui::profiler::TaskTiming::placeholder();
    let current = ActiveTiming {
        location: timing.location,
        spawned: timing.spawned,
        start: timing.start,
    };
    assert!(!is_same_poll(None, &current));
    assert!(is_same_poll(Some(current), &current));
    let later_poll = ActiveTiming {
        start: current.start + std::time::Duration::from_millis(1),
        ..current
    };
    assert!(!is_same_poll(Some(current), &later_poll));
}
