
use std::{fs, sync::Arc};

use dustterm_application::{
    data_migration::{DataMigrationOutcome, DataMigrationReadiness, DataMigrationRepository},
    workspace::{WorkspaceSessionLoad, WorkspaceSessionService},
};
use dustterm_infrastructure::{
    data_migration::FileDataMigrationRepository, storage::StorageCoordinator,
    workspace::WorkspaceSessionStore,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

const CURRENT_WORKSPACE_FIXTURE: &str =
    include_str!("../../../tests/fixtures/workspace_session_v3.json");

#[test]
fn current_marker_with_legacy_file_tabs_is_quarantined_without_blocking() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("workspace")).unwrap();
    let bytes = CURRENT_WORKSPACE_FIXTURE.as_bytes();
    fs::write(root.path().join("workspace/session.json"), bytes).unwrap();
    fs::write(
        root.path().join(".kerminal-format.toml"),
        b"data_format = 4\nmigration_contract = 5\n",
    )
    .unwrap();
    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().unwrap();
    assert_eq!(inspection.readiness, DataMigrationReadiness::Current);
    assert!(inspection.blockers.is_empty());
    assert!(!inspection.issues.is_empty());
    let report = repository.migrate().unwrap();
    let recovery = report.recovery_summary.unwrap();
    let backup = root
        .path()
        .join(recovery.recovery_dir_relative_path.unwrap())
        .join("originals/workspace/session.json");
    assert_eq!(fs::read(backup).unwrap(), bytes);
    assert!(!root.path().join("workspace/session.json").exists());
    assert!(!root.path().join(".kerminal-migration").exists());
    assert!(!root.path().join(".storage.lock").exists());
}

#[test]
fn previous_file_contract_is_read_only_until_explicit_migration() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("workspace")).unwrap();
    let bytes = CURRENT_WORKSPACE_FIXTURE.as_bytes();
    fs::write(root.path().join("workspace/session.json"), bytes).unwrap();
    fs::write(
        root.path().join(".kerminal-format.toml"),
        b"data_format = 4\nmigration_contract = 3\n",
    )
    .unwrap();
    let repository = FileDataMigrationRepository::new(root.path());
    assert_eq!(
        repository.inspect().unwrap().readiness,
        DataMigrationReadiness::Legacy
    );
    assert_eq!(
        fs::read(root.path().join("workspace/session.json")).unwrap(),
        bytes
    );
    assert!(!root.path().join(".kerminal-migration").exists());
    assert!(!root.path().join(".storage.lock").exists());
    let report = repository.migrate().unwrap();
    let after: Value =
        serde_json::from_slice(&fs::read(root.path().join("workspace/session.json")).unwrap())
            .unwrap();
    assert!(
        after["terminalTabs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|tab| tab["kind"] != "workspaceFile")
    );
    let file = after["terminalTabs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tab| tab["kind"] == "fileWorkspace")
        .unwrap();
    assert_eq!(file["id"], "tab-file");
    assert_eq!(file["state"]["items"][1]["futureFile"], 2);
    assert_eq!(file["state"]["sourceTabIds"], json!(["tab-file"]));
    assert_eq!(
        fs::read(
            root.path()
                .join(report.backup_relative_path.unwrap())
                .join("before/managed/workspace/session.json")
        )
        .unwrap(),
        bytes
    );
    assert_eq!(
        repository.migrate().unwrap().outcome,
        DataMigrationOutcome::AlreadyCurrent
    );
}

fn workspace_bytes_missing_legacy_defaults() -> Vec<u8> {
    let mut value: Value = serde_json::from_str(CURRENT_WORKSPACE_FIXTURE)
        .unwrap();
    let panes = value["terminalPanes"]
        .as_array_mut()
        .unwrap();
    for pane in panes {
        let object = pane.as_object_mut().unwrap();
        assert_eq!(object.remove("prompt"), Some(json!("PS>")));
        assert_eq!(object.remove("status"), Some(json!("offline")));
    }
    serde_json::to_vec(&value).unwrap()
}

#[tokio::test]
async fn workspace_migration_commits_journal_and_reads_back_current_document() {
    let root = tempfile::tempdir().unwrap();
    let session_path = root.path().join("workspace/session.json");
    fs::create_dir_all(session_path.parent().unwrap())
        .unwrap();
    let original = workspace_bytes_missing_legacy_defaults();
    fs::write(&session_path, &original).unwrap();

    let migration = FileDataMigrationRepository::new(root.path());
    let inspection = migration.inspect().unwrap();
    assert_eq!(inspection.readiness, DataMigrationReadiness::Legacy);
    assert!(inspection.blockers.is_empty());

    let report = migration.migrate().unwrap();
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
    assert_ne!(
        fs::read(&session_path).unwrap(),
        original
    );
    assert_eq!(
        fs::read(root.path().join(".kerminal-format.toml")).unwrap(),
        b"data_format = 4\nmigration_contract = 5\n"
    );
    assert_eq!(
        migration
            .inspect()
            .unwrap()
            .readiness,
        DataMigrationReadiness::Current
    );

    let backup_relative = report
        .backup_relative_path
        .unwrap();
    let backup = root
        .path()
        .join(backup_relative)
        .join("before/managed/workspace/session.json");
    assert_eq!(
        fs::read(backup).unwrap(),
        original
    );

    let workspace = WorkspaceSessionService::new(Arc::new(WorkspaceSessionStore::new(
        StorageCoordinator::new(root.path()),
        true,
    )));
    let loaded = workspace
        .load(CancellationToken::new())
        .await
        .unwrap();
    let WorkspaceSessionLoad::Loaded { document, .. } = loaded else {
        panic!("session workspace codec");
    };
    let migrated_value = document.as_value();
    for pane_id in ["pane-a", "pane-b"] {
        let pane = migrated_value["terminalPanes"]
            .as_array()
            .and_then(|panes| {
                panes
                    .iter()
                    .find(|pane| pane.get("id").and_then(Value::as_str) == Some(pane_id))
            })
            .unwrap_or_else(|| panic!("pane {pane_id}"));
        assert_eq!(pane["prompt"], json!("PS>"));
        assert_eq!(pane["status"], json!("offline"));
    }
    assert_eq!(migrated_value["futureRoot"]["keep"], json!(true));
    assert_eq!(
        migrated_value["terminalPanes"][0]["futurePane"]["value"],
        json!(true)
    );
}
