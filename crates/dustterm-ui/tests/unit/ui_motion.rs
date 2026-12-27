
use std::time::{Duration, Instant};

use super::{DATA_ENTRANCE_OPACITY, TRANSITION_DURATION, TargetDataEntrance};

fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-5,
        "expected {expected}, got {actual}"
    );
}

fn baseline(motion: &mut TargetDataEntrance, now: Instant) -> u64 {
    let epoch = motion.target_changed(true, true, now);
    assert!(!motion.ready(epoch, now, true));
    assert_close(motion.opacity(now), 1.0);
    assert!(!motion.is_running(now));
    epoch
}

#[test]
fn initial_mount_and_same_target_refresh_do_not_animate() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let epoch = baseline(&mut motion, start);

    let refreshed_at = start + Duration::from_millis(40);
    assert!(!motion.ready(epoch, refreshed_at, true));
    assert_close(motion.opacity(refreshed_at), 1.0);
    assert!(!motion.is_running(refreshed_at));
}

#[test]
fn first_ready_result_after_target_change_enters_once() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let _initial = baseline(&mut motion, start);
    let target_epoch = motion.target_changed(true, true, start);

    assert!(!motion.is_running(start));
    assert_close(motion.opacity(start), 1.0);

    assert!(motion.ready(target_epoch, start, true));
    assert_close(motion.opacity(start), DATA_ENTRANCE_OPACITY);
    assert!(motion.is_running(start));

    let halfway = start + TRANSITION_DURATION / 2;
    let interpolated = motion.opacity(halfway);
    assert!(interpolated > DATA_ENTRANCE_OPACITY && interpolated < 1.0);

    let finished = start + TRANSITION_DURATION;
    assert_close(motion.opacity(finished), 1.0);
    assert!(!motion.is_running(finished));

    assert!(!motion.ready(target_epoch, finished + Duration::from_millis(1), true));
    assert_close(motion.opacity(finished + Duration::from_millis(1)), 1.0);
}

#[test]
fn late_result_for_a_previous_target_is_ignored() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let initial_epoch = baseline(&mut motion, start);
    let current_epoch = motion.target_changed(true, true, start);

    assert!(!motion.ready(initial_epoch, start, true));
    assert_close(motion.opacity(start), 1.0);
    assert!(!motion.is_running(start));

    assert!(motion.ready(current_epoch, start, true));
    assert!(motion.is_running(start));
}

#[test]
fn fast_target_switch_continues_from_the_current_sample() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let _initial = baseline(&mut motion, start);
    let first_epoch = motion.target_changed(true, true, start);
    assert!(motion.ready(first_epoch, start, true));

    let switched_at = start + Duration::from_millis(70);
    let sampled_at_switch = motion.opacity(switched_at);
    assert!(sampled_at_switch > DATA_ENTRANCE_OPACITY && sampled_at_switch < 1.0);

    let second_epoch = motion.target_changed(true, true, switched_at);
    assert_close(motion.opacity(switched_at), 1.0);
    assert!(!motion.is_running(switched_at));

    let ready_at = switched_at + Duration::from_millis(10);
    assert!(motion.ready(second_epoch, ready_at, true));
    assert_close(motion.opacity(ready_at), sampled_at_switch);
    assert_close(motion.opacity(ready_at + TRANSITION_DURATION), 1.0);
    assert!(!motion.is_running(ready_at + TRANSITION_DURATION));
}

#[test]
fn late_ready_after_completed_entrance_restarts_from_the_fixed_opacity() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let _initial = baseline(&mut motion, start);
    let first_epoch = motion.target_changed(true, true, start);
    assert!(motion.ready(first_epoch, start, true));

    let finished = start + TRANSITION_DURATION;
    let second_epoch = motion.target_changed(true, true, finished);
    let ready_at = finished + Duration::from_millis(5);
    assert!(motion.ready(second_epoch, ready_at, true));
    assert_close(motion.opacity(ready_at), DATA_ENTRANCE_OPACITY);
}

#[test]
fn target_rebind_before_first_result_stays_on_the_initial_mount() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let first_epoch = motion.target_changed(true, true, start);
    let rebound_epoch = motion.target_changed(true, true, start);

    assert!(!motion.ready(first_epoch, start, true));
    assert!(!motion.ready(rebound_epoch, start, true));
    assert_close(motion.opacity(start), 1.0);
    assert!(!motion.is_running(start));

    let later_epoch = motion.target_changed(true, true, start);
    assert!(motion.ready(later_epoch, start, true));
    assert!(motion.is_running(start));
}

#[test]
fn reduced_motion_finishes_immediately() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let _initial = baseline(&mut motion, start);

    let reduced_epoch = motion.target_changed(true, false, start);
    assert!(!motion.ready(reduced_epoch, start, true));
    assert_close(motion.opacity(start), 1.0);
    assert!(!motion.is_running(start));

    let animated_epoch = motion.target_changed(true, true, start);
    assert!(motion.ready(animated_epoch, start, true));
    let halfway = start + TRANSITION_DURATION / 2;
    assert!(motion.is_running(halfway));
    motion.settle();
    assert_close(motion.opacity(halfway), 1.0);
    assert!(!motion.is_running(halfway));
}

#[test]
fn hiding_stops_frames_and_preserves_a_pending_entrance() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let _initial = baseline(&mut motion, start);

    let pending_epoch = motion.target_changed(true, true, start);
    motion.settle();
    assert!(!motion.is_running(start));
    assert_close(motion.opacity(start), 1.0);

    assert!(motion.ready(pending_epoch, start, true));
    assert!(motion.is_running(start));

    let halfway = start + TRANSITION_DURATION / 2;
    motion.settle();
    assert_close(motion.opacity(halfway), 1.0);
    assert!(!motion.is_running(halfway));
}

#[test]
fn re_showing_the_same_target_does_not_replay_a_consumed_entrance() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let _initial = baseline(&mut motion, start);
    let target_epoch = motion.target_changed(true, true, start);
    assert!(motion.ready(target_epoch, start, true));

    let hidden_at = start + Duration::from_millis(40);
    motion.settle();
    assert_close(motion.opacity(hidden_at), 1.0);
    assert!(!motion.is_running(hidden_at));

    let shown_at = start + Duration::from_millis(80);
    assert!(!motion.ready(target_epoch, shown_at, true));
    assert_close(motion.opacity(shown_at), 1.0);
    assert!(!motion.is_running(shown_at));

    let next_epoch = motion.target_changed(true, true, shown_at);
    assert!(motion.ready(next_epoch, shown_at, true));
    assert!(motion.is_running(shown_at));
}

#[test]
fn failed_first_read_keeps_the_entrance_for_a_retry() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let _initial = baseline(&mut motion, start);
    let target_epoch = motion.target_changed(true, true, start);

    assert!(!motion.is_running(start));
    assert_close(motion.opacity(start), 1.0);

    let retry_at = start + Duration::from_millis(30);
    assert!(motion.ready(target_epoch, retry_at, true));
    assert_close(motion.opacity(retry_at), DATA_ENTRANCE_OPACITY);
    assert_close(motion.opacity(retry_at + TRANSITION_DURATION), 1.0);
}

#[test]
fn awaiting_result_tracks_only_unconsumed_target_changes() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();

    let initial_epoch = motion.target_changed(true, true, start);
    assert!(!motion.awaiting_result());

    motion.ready(initial_epoch, start, true);
    let target_epoch = motion.target_changed(true, true, start);
    assert!(motion.awaiting_result());

    motion.settle();
    assert!(motion.awaiting_result());

    motion.ready(target_epoch, start, true);
    assert!(!motion.awaiting_result());

    motion.target_changed(false, true, start);
    assert!(!motion.awaiting_result());
}

#[test]
fn a_current_preference_denial_at_ready_does_not_replay_later() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let _initial = baseline(&mut motion, start);

    let target_epoch = motion.target_changed(true, true, start);
    assert!(motion.awaiting_result());

    assert!(!motion.ready(target_epoch, start, false));
    assert_close(motion.opacity(start), 1.0);
    assert!(!motion.is_running(start));
    assert!(!motion.awaiting_result());

    let later = start + Duration::from_millis(10);
    assert!(!motion.ready(target_epoch, later, true));
    assert_close(motion.opacity(later), 1.0);
    assert!(!motion.is_running(later));
}

#[test]
fn unavailable_target_settles_and_rejects_stale_epochs() {
    let start = Instant::now();
    let mut motion = TargetDataEntrance::default();
    let _initial = baseline(&mut motion, start);
    let animated_epoch = motion.target_changed(true, true, start);
    assert!(motion.ready(animated_epoch, start, true));

    let unavailable_at = start + Duration::from_millis(20);
    let unavailable_epoch = motion.target_changed(false, true, unavailable_at);
    assert_close(motion.opacity(unavailable_at), 1.0);
    assert!(!motion.is_running(unavailable_at));
    assert!(!motion.ready(unavailable_epoch, unavailable_at, true));
    assert!(!motion.ready(animated_epoch, unavailable_at, true));
    assert_close(motion.opacity(unavailable_at), 1.0);
}
