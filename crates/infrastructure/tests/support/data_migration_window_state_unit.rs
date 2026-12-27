
use std::{fs, path::Path};

use super::plan_window_state_migration_outcome;
use dustterm_application::data_migration::{DataMigrationSubsystem, RecoveryImpact};

const LEGACY: &[u8] = br#"{"main":{"width":1440,"height":900,"x":0,"y":0,"prev_x":-1280,"prev_y":96,"maximized":true,"visible":true,"decorated":true,"fullscreen":false}}"#;
const CURRENT: &[u8] = br#"{"schema_version":1,"revision":7,"state":{"normal_bounds":{"x":10,"y":20,"width":1200,"height":800},"maximized":false,"fullscreen":false}}"#;

#[test]
fn legacy_window_geometry_is_planned_once_without_writing() {
    let fixture = tempfile::tempdir().expect("isolated migration root");
    let root = fixture.path().join("current");
    let legacy_path = fixture.path().join("old-window.json");
    fs::write(&legacy_path, LEGACY).expect("legacy fixture");
    let edits = plan_window_state_migration_outcome(&root, Some(&legacy_path))
        .expect("window plan")
        .edits;
    assert_eq!(edits.len(), 1);
    assert_eq!(edits[0].relative_path.to_str(), Some("window-state.json"));
    assert!(edits[0].before.is_none());
    let document: serde_json::Value =
        serde_json::from_slice(&edits[0].after).expect("current JSON");
    assert_eq!(document["schema_version"], 1);
    assert_eq!(document["revision"], 1);
    assert_eq!(document["state"]["normal_bounds"]["x"], -1280);
    assert_eq!(document["state"]["normal_bounds"]["y"], 96);
    assert_eq!(document["state"]["normal_bounds"]["width"], 1440);
    assert_eq!(document["state"]["normal_bounds"]["height"], 900);
    assert_eq!(document["state"]["maximized"], true);
    assert_eq!(document["state"]["fullscreen"], false);
    assert_eq!(fs::read(&legacy_path).expect("preserved legacy"), LEGACY);
    assert!(
        !root.exists(),
        "planning must not initialize the current root"
    );
}

#[test]
fn current_window_state_prevents_any_legacy_lookup() {
    let root = tempfile::tempdir().expect("isolated current root");
    let current_path = root.path().join("window-state.json");
    fs::write(&current_path, CURRENT).expect("current fixture");
    assert!(
        plan_window_state_migration_outcome(root.path(), Some(root.path()))
            .expect("current wins")
            .edits
            .is_empty()
    );
    assert_eq!(fs::read(current_path).expect("preserved current"), CURRENT);
    assert!(!root.path().join(".storage.lock").exists());
}

#[test]
fn invalid_current_window_state_is_not_replaced_by_legacy() {
    for bytes in [
        b"{broken".as_slice(),
        br#"{"schema_version":9,"revision":7,"state":{}}"#.as_slice(),
    ] {
        let root = tempfile::tempdir().expect("isolated invalid root");
        let current_path = root.path().join("window-state.json");
        let legacy_path = root.path().join("legacy.json");
        fs::write(&current_path, bytes).expect("invalid current");
        fs::write(&legacy_path, LEGACY).expect("valid legacy");
        let outcome = plan_window_state_migration_outcome(root.path(), Some(&legacy_path))
            .expect("invalid current becomes quarantine plan");
        assert!(outcome.edits.is_empty());
        assert_eq!(outcome.quarantine.len(), 1);
        assert_eq!(
            outcome.quarantine[0].subsystem,
            DataMigrationSubsystem::WindowState
        );
        assert_eq!(outcome.quarantine[0].impact, RecoveryImpact::Notice);
        assert_eq!(
            outcome.quarantine[0].relative_path,
            Path::new("window-state.json")
        );
        assert!(outcome.quarantine[0].remove_after_backup);
        assert_eq!(fs::read(current_path).expect("preserved current"), bytes);
        assert_eq!(fs::read(legacy_path).expect("preserved legacy"), LEGACY);
    }
}

#[test]
fn absent_or_invalid_legacy_state_never_initializes_current_storage() {
    let fixture = tempfile::tempdir().expect("isolated fixture");
    let root = fixture.path().join("not-created");
    assert!(
        plan_window_state_migration_outcome(&root, None)
            .expect("no source")
            .edits
            .is_empty()
    );
    let legacy = fixture.path().join("legacy.json");
    for bytes in [
        b"{broken".as_slice(),
        br#"{"main":{"width":1,"height":2,"x":0,"y":0}}"#.as_slice(),
    ] {
        fs::write(&legacy, bytes).expect("invalid legacy");
        let outcome = plan_window_state_migration_outcome(&root, Some(&legacy))
            .expect("invalid legacy is skipped");
        assert!(outcome.edits.is_empty());
        assert!(outcome.quarantine.is_empty());
        assert!(outcome.issues.iter().any(|issue| {
            issue.code == "window_state_legacy_skipped"
                && issue.subsystem == DataMigrationSubsystem::WindowState
                && issue.impact == RecoveryImpact::Notice
        }));
        assert_eq!(fs::read(&legacy).expect("preserved invalid legacy"), bytes);
        assert!(!root.exists());
    }
}
