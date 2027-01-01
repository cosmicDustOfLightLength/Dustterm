//! Upgrade of a data folder in contract 4, including one that holds a `.git` folder.

use std::fs;

use dustterm_application::data_migration::{
    DataMigrationOutcome, DataMigrationReadiness, DataMigrationRepository,
};
use dustterm_infrastructure::data_migration::FileDataMigrationRepository;

const LEGACY_HOST: &str = r#"schema_version = 3
id = "legacy-1"
name = "Legacy Host"
protocol = "ssh"
host = "192.0.2.10"
port = 22
username = "ops"
auth_type = "agent"
sort_order = 1
created_at = "2026-11-30T00:00:00Z"
updated_at = "2026-11-30T00:00:00Z"
"#;

#[test]
fn contract_4_with_legacy_git_migrates_to_contract_5_and_preserves_git_dir() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let marker_v4 = "data_format = 4\nmigration_contract = 4\n";
    fs::write(root.join(".dustterm-format.toml"), marker_v4).unwrap();
    let op_id = "057bba40-17a5-4fb3-a16e-1f0aef6897a1";
    fs::create_dir_all(root.join(".dustterm-migration").join(op_id)).unwrap();
    let marker_v4_sha: String = {
        use sha2::{Digest, Sha256};
        Sha256::digest(marker_v4.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    let active_journal = serde_json::json!({
        "schema_version": 1,
        "operation_id": op_id,
        "state": "committed",
        "files": [
            {
                "relative_path": ".dustterm-format.toml",
                "before_sha256": null,
                "after_sha256": marker_v4_sha
            }
        ],
        "sqlite": null
    });
    fs::write(
        root.join(".dustterm-migration/active.json"),
        serde_json::to_vec(&active_journal).unwrap(),
    )
    .unwrap();
    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(root.join("hosts")).unwrap();
    fs::write(
        root.join("hosts/legacy-1.toml"),
        LEGACY_HOST,
    )
    .unwrap();

    let repo = FileDataMigrationRepository::new(root);

    let inspection = repo.inspect().unwrap();
    assert_eq!(inspection.readiness, DataMigrationReadiness::Legacy);
    assert_eq!(inspection.migration_contract, Some(4));

    let report = repo.migrate().unwrap();
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);

    assert!(
        root.join(".git/HEAD").exists(),
    );
    assert!(root.join("hosts/legacy-1.toml").exists());
    assert!(!root.join("sync").exists());
    let marker = fs::read_to_string(root.join(".dustterm-format.toml")).unwrap();
    assert!(marker.contains("migration_contract = 5"));
}
