
use dustterm_terminal::cursor_visibility::CursorVisibilityTracker;

#[test]
fn hide_and_show_across_reads_report_both_boundaries() {
    let mut tracker = CursorVisibilityTracker::default();
    let hide = tracker.advance(b"\x1b[m\x1b[?25l");
    assert!(hide.newly_hidden);
    assert!(!hide.after_visible);
    let show = tracker.advance(b"\x1b[93m\x1b[1;20Hab \x08\x1b[?25h");
    assert!(!show.newly_hidden);
    assert!(show.after_visible);
}

#[test]
fn transitions_survive_every_split() {
    let wire = b"\x1b[m\x1b[?25lredraw\x1b[?25h";
    for split in 0..=wire.len() {
        let mut tracker = CursorVisibilityTracker::default();
        tracker.advance(&wire[..split]);
        let second = tracker.advance(&wire[split..]);
        assert!(second.after_visible, "split {split}");
        assert!(!second.newly_hidden, "split {split}");
    }
}

#[test]
fn ordinary_output_keeps_cursor_visible() {
    let mut tracker = CursorVisibilityTracker::default();
    let change = tracker.advance(b"hello \x1b[31mworld\x1b[m");
    assert!(change.after_visible);
    assert!(!change.newly_hidden);
}

#[test]
fn repeated_visibility_requests_are_idempotent() {
    let mut tracker = CursorVisibilityTracker::default();
    let hidden = tracker.advance(b"\x1b[?25l\x1b[?25l\x1b[?25l");
    assert!(hidden.newly_hidden);
    assert!(!hidden.after_visible);
    let still_hidden = tracker.advance(b"\x1b[?25l");
    assert!(!still_hidden.newly_hidden);
    assert!(!still_hidden.after_visible);
    let shown = tracker.advance(b"\x1b[?25h\x1b[?25h");
    assert!(!shown.newly_hidden);
    assert!(shown.after_visible);
}

#[test]
fn show_then_hide_after_hidden_starts_new_cycle() {
    let mut tracker = CursorVisibilityTracker::default();
    assert!(tracker.advance(b"\x1b[?25l").newly_hidden);
    let change = tracker.advance(b"\x1b[?25h\x1b[?25l");
    assert!(change.newly_hidden);
    assert!(!change.after_visible);
    let repeated = tracker.advance(b"\x1b[?25l");
    assert!(!repeated.newly_hidden);
    assert!(!repeated.after_visible);
}

#[test]
fn hide_show_hide_reports_unclosed_final_hide() {
    let mut tracker = CursorVisibilityTracker::default();
    let change = tracker.advance(b"\x1b[?25l\x1b[?25h\x1b[?25l");
    assert!(change.newly_hidden);
    assert!(!change.after_visible);
}

#[test]
fn string_control_payloads_do_not_change_visibility() {
    let mut tracker = CursorVisibilityTracker::default();
    let change = tracker.advance(b"\x1b]0;?25l\x07\x1bP?25l\x1b\\");
    assert!(!change.newly_hidden);
    assert!(change.after_visible);
}

#[test]
fn oversized_osc_does_not_escape_into_visibility_tracker() {
    let mut tracker = CursorVisibilityTracker::default();
    tracker.advance(b"\x1b]52;c;");
    for _ in 0..64 {
        let change = tracker.advance(&[b'A'; 4096]);
        assert!(change.after_visible);
        assert!(!change.newly_hidden);
    }
    let fake = tracker.advance(b"\x1b[?25l");
    assert!(fake.after_visible);
    assert!(!fake.newly_hidden);
    let real = tracker.advance(b"\x07\x1b[?25l");
    assert!(real.newly_hidden);
    assert!(!real.after_visible);
}

#[test]
fn reset_escape_restores_visibility() {
    let mut tracker = CursorVisibilityTracker::default();
    assert!(!tracker.advance(b"\x1b[?25l").after_visible);
    let change = tracker.advance(b"\x1bc");
    assert!(!change.newly_hidden);
    assert!(change.after_visible);
}

#[test]
fn multi_parameter_private_modes_include_cursor_visibility() {
    let mut tracker = CursorVisibilityTracker::default();
    let unrelated = tracker.advance(b"\x1b[?1049h");
    assert!(unrelated.after_visible);
    let hidden = tracker.advance(b"\x1b[?25;1l");
    assert!(hidden.newly_hidden);
    let shown = tracker.advance(b"\x1b[?25;1049h");
    assert!(shown.after_visible);
}
