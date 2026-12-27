
use super::{CellMapping, KeywordTriggerTracker, LogicalLine, compile_rules};
use dustterm_application::preferences::{
    TerminalKeywordHighlightRule, TerminalKeywordHighlightSettings,
    settings::TerminalKeywordTriggerAction,
};

#[test]
fn initial_snapshot_is_baseline_and_new_output_emits_once() {
    use dustterm_domain::{identity::SessionId, sessions::TerminalSize};
    use dustterm_terminal::{TerminalEngine, TerminalLimits, snapshot::RenderSnapshotRequest};
    let mut rule = TerminalKeywordHighlightRule::new("error", "");
    rule.trigger_action = TerminalKeywordTriggerAction::Notify;
    let settings = TerminalKeywordHighlightSettings {
        enabled: true,
        rules: vec![rule],
    };
    let mut engine = TerminalEngine::new(
        SessionId::new(),
        TerminalSize::new(80, 4, 0, 0).unwrap(),
        TerminalLimits::default(),
    )
    .unwrap();
    engine.process_output(b"old error");
    let mut tracker = KeywordTriggerTracker::default();
    assert!(
        tracker
            .observe(
                &settings,
                &engine.render_snapshot(RenderSnapshotRequest::default())
            )
            .unwrap()
            .is_empty()
    );
    engine.process_output(b"\r\nnew error");
    let snapshot = engine.render_snapshot(RenderSnapshotRequest::default());
    assert_eq!(
        tracker.observe(&settings, &snapshot).unwrap().len(),
        1
    );
    assert!(
        tracker
            .observe(&settings, &snapshot)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn trigger_deduplicates_redraws_but_accepts_new_matches() {
    let mut rule = TerminalKeywordHighlightRule::new("error", "");
    rule.trigger_action = TerminalKeywordTriggerAction::TabBadge;
    let settings = TerminalKeywordHighlightSettings {
        enabled: true,
        rules: vec![rule],
    };
    let mut tracker = KeywordTriggerTracker {
        rules: compile_rules(&settings, false).unwrap(),
        initialized: true,
        ..Default::default()
    };
    let line = |number| LogicalLine {
        text: "error".into(),
        mappings: vec![CellMapping {
            bytes: 0..5,
            line: number,
            columns: 0..5,
        }],
    };
    let mut events = Vec::new();
    let mut budget = 100;
    tracker.observe_line(&line(1), 0, &mut events, &mut budget);
    tracker.observe_line(&line(1), 0, &mut events, &mut budget);
    assert_eq!(events.len(), 1);
    tracker.observe_line(&line(2), 0, &mut events, &mut budget);
    assert_eq!(events.len(), 2);
    tracker.observe_line(&line(1), 1, &mut events, &mut budget);
    assert_eq!(events.len(), 2);
}

#[test]
fn alternate_screen_isolates_triggers_and_rebuilds_primary_baseline() {
    use dustterm_domain::{identity::SessionId, sessions::TerminalSize};
    use dustterm_terminal::{TerminalEngine, TerminalLimits, snapshot::RenderSnapshotRequest};
    let mut rule = TerminalKeywordHighlightRule::new("error", "");
    rule.trigger_action = TerminalKeywordTriggerAction::Notify;
    let settings = TerminalKeywordHighlightSettings {
        enabled: true,
        rules: vec![rule],
    };
    let mut engine = TerminalEngine::new(
        SessionId::new(),
        TerminalSize::new(80, 6, 0, 0).unwrap(),
        TerminalLimits::default(),
    )
    .unwrap();
    let snapshot =
        |engine: &mut TerminalEngine| engine.render_snapshot(RenderSnapshotRequest::default());
    let mut tracker = KeywordTriggerTracker::default();

    engine.process_output(b"old error");
    assert!(
        tracker
            .observe(&settings, &snapshot(&mut engine))
            .unwrap()
            .is_empty()
    );
    engine.process_output(b"\r\nnew error");
    assert_eq!(
        tracker
            .observe(&settings, &snapshot(&mut engine))
            .unwrap()
            .len(),
        1
    );
    assert!(
        tracker
            .observe(&settings, &snapshot(&mut engine))
            .unwrap()
            .is_empty()
    );
    engine.process_output(b"\x1b[?1049h\r\nalt error");
    let alternate = snapshot(&mut engine);
    assert!(alternate.modes.alternate_screen);
    assert!(
        tracker
            .observe(&settings, &alternate)
            .unwrap()
            .is_empty()
    );
    engine.process_output(b"\r\nalt again error");
    assert!(
        tracker
            .observe(&settings, &snapshot(&mut engine))
            .unwrap()
            .is_empty()
    );
    engine.process_output(b"\x1b[?1049l");
    let exited = snapshot(&mut engine);
    assert!(!exited.modes.alternate_screen);
    assert!(
        tracker
            .observe(&settings, &exited)
            .unwrap()
            .is_empty()
    );
    engine.process_output(b"\r\nprimary error");
    assert_eq!(
        tracker
            .observe(&settings, &snapshot(&mut engine))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn skipped_alternate_frame_rebuilds_baseline_from_screen_epoch_only() {
    use dustterm_domain::{identity::SessionId, sessions::TerminalSize};
    use dustterm_terminal::{TerminalEngine, TerminalLimits, snapshot::RenderSnapshotRequest};
    let mut rule = TerminalKeywordHighlightRule::new("error", "");
    rule.trigger_action = TerminalKeywordTriggerAction::Notify;
    let settings = TerminalKeywordHighlightSettings {
        enabled: true,
        rules: vec![rule],
    };
    let mut engine = TerminalEngine::new(
        SessionId::new(),
        TerminalSize::new(80, 8, 0, 0).unwrap(),
        TerminalLimits::default(),
    )
    .unwrap();
    let mut tracker = KeywordTriggerTracker::default();
    let initial = engine.render_snapshot(RenderSnapshotRequest::default());
    engine.process_output(b"old error");
    assert!(
        tracker
            .observe(
                &settings,
                &engine.render_snapshot(RenderSnapshotRequest::default())
            )
            .unwrap()
            .is_empty()
    );

    engine.process_output(b"\r\nnew error");
    let mut skipped = engine.render_snapshot(RenderSnapshotRequest::default());
    skipped.revision = initial.revision + 1;
    skipped.modes.screen_epoch = initial.modes.screen_epoch.wrapping_add(1);
    skipped.grid_epoch = initial.grid_epoch;
    assert!(
        tracker
            .observe(&settings, &skipped)
            .unwrap()
            .is_empty(),
    );

    engine.process_output(b"\r\nfresh error");
    let mut next = engine.render_snapshot(RenderSnapshotRequest::default());
    next.modes.screen_epoch = skipped.modes.screen_epoch;
    next.grid_epoch = skipped.grid_epoch;
    let events = tracker.observe(&settings, &next).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].action, TerminalKeywordTriggerAction::Notify);
}

#[test]
fn older_revision_snapshot_cannot_replace_newer_baseline() {
    use dustterm_domain::{identity::SessionId, sessions::TerminalSize};
    use dustterm_terminal::{TerminalEngine, TerminalLimits, snapshot::RenderSnapshotRequest};
    let mut rule = TerminalKeywordHighlightRule::new("error", "");
    rule.trigger_action = TerminalKeywordTriggerAction::Notify;
    let settings = TerminalKeywordHighlightSettings {
        enabled: true,
        rules: vec![rule],
    };
    let mut engine = TerminalEngine::new(
        SessionId::new(),
        TerminalSize::new(80, 6, 0, 0).unwrap(),
        TerminalLimits::default(),
    )
    .unwrap();
    let mut tracker = KeywordTriggerTracker::default();
    engine.process_output(b"old error");
    let older = engine.render_snapshot(RenderSnapshotRequest::default());
    assert!(tracker.observe(&settings, &older).unwrap().is_empty());

    engine.process_output(b"\r\nnew error");
    let newer = engine.render_snapshot(RenderSnapshotRequest::default());
    assert_eq!(tracker.observe(&settings, &newer).unwrap().len(), 1);

    assert!(
        tracker
            .observe(&settings, &older)
            .unwrap()
            .is_empty()
    );
    assert!(
        tracker
            .observe(&settings, &newer)
            .unwrap()
            .is_empty()
    );
    engine.process_output(b"\r\nnext error");
    assert_eq!(
        tracker
            .observe(
                &settings,
                &engine.render_snapshot(RenderSnapshotRequest::default())
            )
            .unwrap()
            .len(),
        1
    );
}
