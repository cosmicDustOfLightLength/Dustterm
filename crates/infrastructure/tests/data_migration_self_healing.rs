
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use dustterm_application::data_migration::{
    DataMigrationOutcome, DataMigrationReadiness, DataMigrationRepository, DataMigrationSubsystem,
    RecoveryImpact,
};
use dustterm_domain::preferences::ConfigurationMode;
use dustterm_infrastructure::{
    configuration::ConfigurationStore, data_migration::FileDataMigrationRepository,
};
use rusqlite::Connection;

fn write_bytes(root: &Path, relative: &str, bytes: &[u8]) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create fixture parent");
    }
    fs::write(path, bytes).expect("write fixture file");
}

fn write_previous_marker(root: &Path, contract: u32) {
    write_bytes(
        root,
        ".kerminal-format.toml",
        format!("data_format = 4\nmigration_contract = {contract}\n").as_bytes(),
    );
}

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn visit(root: &Path, directory: &Path, entries: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(directory).expect("read fixture directory") {
            let entry = entry.expect("read fixture entry");
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .expect("fixture path must stay under root")
                .to_path_buf();
            if entry.file_type().expect("read fixture type").is_dir() {
                entries.insert(relative, None);
                visit(root, &path, entries);
            } else {
                entries.insert(relative, Some(fs::read(path).expect("read fixture bytes")));
            }
        }
    }

    let mut entries = BTreeMap::new();
    if root.exists() {
        visit(root, root, &mut entries);
    }
    entries
}

fn recovery_originals(
    root: &Path,
    report: &dustterm_application::data_migration::DataMigrationReport,
) -> PathBuf {
    let summary = report
        .recovery_summary
        .as_ref()
        .expect("self-healing report should include recovery summary");
    root.join(
        summary
            .recovery_dir_relative_path
            .as_deref()
            .expect("recovery directory path"),
    )
    .join("originals")
}

fn assert_quarantined(
    root: &Path,
    report: &dustterm_application::data_migration::DataMigrationReport,
    relative: &str,
    original: &[u8],
) {
    let backup = recovery_originals(root, report).join(relative);
    assert_eq!(
        fs::read(&backup).unwrap_or_else(|_| panic!("missing verified backup {relative}")),
        original
    );
    assert!(
        !root.join(relative).exists(),
        "quarantined live file must be removed: {relative}"
    );
}

fn legacy_session(id: &str) -> String {
    format!(
        r#"schema_version = 1
agent_session_id = "{id}"
agent_id = "codex"
launcher_key = "builtin:codex"
title = "Migration fixture"
created_at = "100"
updated_at = "101"
status = "archived"
workspace_root = "C:/fixture/.dustterm"
session_root = "C:/fixture/.dustterm/agents/sessions/{id}"
scope = {{ kind = "global" }}

[launch]
command_label = "Codex"
shell = "codex"
args = ["--fixture"]
cwd = "C:/fixture/.dustterm/agents/sessions/{id}"

[target]
binding_id = "binding-fixture"
binding_generation = 7
pane_id = "pane-fixture"
tab_id = "tab-fixture"
target_terminal_session_id = "target-terminal-fixture"
target_ref = "local"
target_kind = "local"
cwd = "C:/fixture/workspace"
shell = "pwsh"
live_status = "closed"
last_seen_at = "102"
"#
    )
}

fn legacy_profile(id: &str, group: Option<&str>) -> String {
    let group_line = group
        .map(|group| format!("sidebar_group_id = \"{group}\"\n"))
        .unwrap_or_default();
    format!(
        "schema_version = 1\nid = \"{id}\"\nname = \"Legacy Shell\"\nshell = \"powershell.exe\"\nargs = [\"-NoLogo\"]\ncwd = \"C:/work\"\nenv = {{}}\nis_default = true\n{group_line}sort_order = 2\ncreated_at = \"1\"\nupdated_at = \"2\"\n"
    )
}

#[test]
fn data_migration_window_state_legacy_is_skipped_and_corrupt_current_is_quarantined() {
    let fixture = tempfile::tempdir().unwrap();
    let legacy_path = fixture.path().join("legacy-window.json");
    fs::write(&legacy_path, b"{broken").unwrap();
    let root = fixture.path().join("root");
    fs::create_dir_all(&root).unwrap();
    write_previous_marker(&root, 2);
    let repository = FileDataMigrationRepository::new(&root).with_legacy_window_state(&legacy_path);
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    assert!(inspection.issues.iter().any(|issue| {
        issue.code == "window_state_legacy_skipped"
            && issue.subsystem == DataMigrationSubsystem::WindowState
            && issue.impact == RecoveryImpact::Notice
    }));
    let report = repository
        .migrate()
        .expect("corrupt legacy window state must not block");
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
    assert_eq!(fs::read(&legacy_path).unwrap(), b"{broken");
    assert!(!root.join("window-state.json").exists());

    let corrupt_root = tempfile::tempdir().unwrap();
    write_previous_marker(corrupt_root.path(), 2);
    let original = b"{broken current";
    write_bytes(corrupt_root.path(), "window-state.json", original);
    let repository = FileDataMigrationRepository::new(corrupt_root.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    assert!(
        inspection
            .issues
            .iter()
            .any(|issue| issue.code == "corrupt_window_state")
    );
    let report = repository
        .migrate()
        .expect("corrupt current window state self heals");
    assert_quarantined(corrupt_root.path(), &report, "window-state.json", original);
}

#[test]
fn data_migration_workspace_corrupt_and_future_versions_self_heal() {
    for (name, bytes) in [
        ("corrupt", b"{broken".as_slice()),
        (
            "future",
            br#"{"version":4,"terminalPanes":[],"terminalTabs":[]}"#.as_slice(),
        ),
        ("old", br#"{"version":1,"terminalPanes":[]}"#.as_slice()),
        (
            "missing-panes",
            br#"{"version":3,"terminalTabs":[]}"#.as_slice(),
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        write_previous_marker(root.path(), 2);
        write_bytes(root.path(), "workspace/session.json", bytes);
        let repository = FileDataMigrationRepository::new(root.path());
        let inspection = repository.inspect().unwrap();
        assert!(inspection.blockers.is_empty(), "{name}");
        assert!(
            inspection.issues.iter().any(|issue| {
                issue.subsystem == DataMigrationSubsystem::Workspace
                    && issue.impact == RecoveryImpact::Notice
            }),
            "{name}"
        );
        let report = repository.migrate().expect("corrupt workspace self heals");
        assert_quarantined(root.path(), &report, "workspace/session.json", bytes);
    }
}

#[test]
fn data_migration_operational_corrupt_documents_are_quarantined() {
    for relative in [
        "data/transfer-recovery.json",
        "data/port-forwards/definitions.json",
        "data/port-forwards/sessions.json",
    ] {
        let root = tempfile::tempdir().unwrap();
        write_previous_marker(root.path(), 2);
        let original = b"{not valid json";
        write_bytes(root.path(), relative, original);
        let repository = FileDataMigrationRepository::new(root.path());
        let inspection = repository.inspect().unwrap();
        assert!(inspection.blockers.is_empty(), "{relative}");
        assert!(
            inspection
                .issues
                .iter()
                .any(|issue| { issue.subsystem == DataMigrationSubsystem::OperationalState })
        );
        let report = repository
            .migrate()
            .expect("corrupt operational state self heals");
        assert_quarantined(root.path(), &report, relative, original);
    }
}

#[test]
fn data_migration_legacy_port_forwards_salvage_supported_entries_and_skip_http() {
    let root = tempfile::tempdir().unwrap();
    write_previous_marker(root.path(), 2);
    let sessions = serde_json::json!({
        "schema_version": 1,
        "sessions": [
            {
                "id": "supported",
                "hostId": "host-a",
                "hostName": "Test host",
                "name": "Database",
                "kind": "local",
                "bindHost": "127.0.0.1",
                "sourcePort": 15432,
                "targetHost": "127.0.0.1",
                "targetPort": 5432,
                "proxyProtocol": "socks5",
                "status": "running",
                "createdAt": "123"
            },
            {
                "id": "legacy-http",
                "hostId": "host-a",
                "hostName": "Test host",
                "name": "HTTP proxy",
                "kind": "local",
                "bindHost": "127.0.0.1",
                "sourcePort": 18080,
                "targetHost": "127.0.0.1",
                "targetPort": 8080,
                "proxyProtocol": "http",
                "status": "running",
                "createdAt": "123"
            }
        ]
    });
    let original = serde_json::to_vec(&sessions).unwrap();
    write_bytes(root.path(), "data/port-forwards/sessions.json", &original);
    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    assert!(inspection.issues.iter().any(|issue| {
        issue.code == "legacy_port_forwards_skipped"
            && issue.subsystem == DataMigrationSubsystem::OperationalState
    }));
    let report = repository
        .migrate()
        .expect("partial legacy forwards must not block");
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
    let definitions: serde_json::Value = serde_json::from_slice(
        &fs::read(root.path().join("data/port-forwards/definitions.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(definitions["definitions"].as_array().unwrap().len(), 1);
    assert_eq!(definitions["definitions"][0]["id"], "supported");
    assert_eq!(
        fs::read(root.path().join("data/port-forwards/sessions.json")).unwrap(),
        original
    );
}

#[test]
fn data_migration_command_history_corrupt_unit_and_future_schema_self_heal() {
    let root = tempfile::tempdir().unwrap();
    write_previous_marker(root.path(), 2);
    let database = b"not a sqlite database";
    let wal = b"wal-only-data";
    let shm = b"shm-only-data";
    write_bytes(root.path(), "data/command.sqlite", database);
    write_bytes(root.path(), "data/command.sqlite-wal", wal);
    write_bytes(root.path(), "data/command.sqlite-shm", shm);
    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    assert!(
        inspection
            .issues
            .iter()
            .any(|issue| { issue.subsystem == DataMigrationSubsystem::CommandHistory })
    );
    let report = repository
        .migrate()
        .expect("corrupt history unit self heals");
    assert_quarantined(root.path(), &report, "data/command.sqlite", database);
    assert_quarantined(root.path(), &report, "data/command.sqlite-wal", wal);
    assert_quarantined(root.path(), &report, "data/command.sqlite-shm", shm);

    let future = tempfile::tempdir().unwrap();
    write_previous_marker(future.path(), 2);
    let mut header = vec![0u8; 100];
    header[..16].copy_from_slice(b"SQLite format 3\0");
    header[60..64].copy_from_slice(&9u32.to_be_bytes());
    write_bytes(future.path(), "data/command.sqlite", &header);
    let repository = FileDataMigrationRepository::new(future.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    assert!(inspection.issues.iter().any(|issue| {
        issue.code == "unsupported_command_history_schema"
            && issue.subsystem == DataMigrationSubsystem::CommandHistory
    }));
    let report = repository
        .migrate()
        .expect("future history schema is quarantined");
    assert_quarantined(future.path(), &report, "data/command.sqlite", &header);

    let orphan = tempfile::tempdir().unwrap();
    write_previous_marker(orphan.path(), 2);
    write_bytes(orphan.path(), "data/command.sqlite-wal", b"orphan-wal");
    let report = FileDataMigrationRepository::new(orphan.path())
        .migrate()
        .expect("orphan wal self heals");
    assert_quarantined(
        orphan.path(),
        &report,
        "data/command.sqlite-wal",
        b"orphan-wal",
    );
}

#[test]
fn data_migration_sqlite_symlink_is_classified_without_inspect_error() {
    let root = tempfile::tempdir().unwrap();
    write_previous_marker(root.path(), 2);
    write_bytes(root.path(), "data/.target.sqlite", b"external");
    let link = root.path().join("data/command.sqlite");
    #[cfg(windows)]
    let linked =
        std::os::windows::fs::symlink_file(root.path().join("data/.target.sqlite"), &link).is_ok();
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(root.path().join("data/.target.sqlite"), &link).is_ok();
    if !linked {
        fs::create_dir_all(&link).unwrap();
    }
    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository
        .inspect()
        .expect("symlink path must not crash inspect");
    assert!(inspection.blockers.is_empty());
    assert!(
        inspection
            .issues
            .iter()
            .any(|issue| issue.subsystem == DataMigrationSubsystem::CommandHistory)
    );
    repository
        .migrate()
        .expect("unsafe history path must not block migration");
}

#[test]
fn data_migration_profile_dangling_group_and_corrupt_groups_self_heal() {
    let root = tempfile::tempdir().unwrap();
    write_previous_marker(root.path(), 2);
    write_bytes(
        root.path(),
        "hosts/groups.toml",
        b"schema_version = 1\n[[groups]]\nid = \"other\"\nname = \"Other\"\nsort_order = 0\ncreated_at = \"1\"\nupdated_at = \"2\"\n",
    );
    let profile = legacy_profile("legacy-shell", Some("ghost-group"));
    write_bytes(
        root.path(),
        "profiles/legacy-shell.toml",
        profile.as_bytes(),
    );
    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    assert!(inspection.issues.iter().any(|issue| {
        issue.code == "dangling_profile_group_cleared"
            && issue.subsystem == DataMigrationSubsystem::Configuration
    }));
    let report = repository.migrate().expect("dangling group must not block");
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
    let template = fs::read_to_string(root.path().join("profiles/legacy-shell.toml")).unwrap();
    assert!(!template.contains("sidebar_group_id"));
    let host_id = format!("local-{}", sha256_for_test(b"legacy-shell"));
    let host: toml::Value = toml::from_str(
        &fs::read_to_string(root.path().join("hosts").join(format!("{host_id}.toml"))).unwrap(),
    )
    .unwrap();
    assert!(host.get("group_id").is_none());

    let corrupt = tempfile::tempdir().unwrap();
    write_previous_marker(corrupt.path(), 2);
    let groups_original = b"{broken groups";
    write_bytes(corrupt.path(), "hosts/groups.toml", groups_original);
    write_bytes(
        corrupt.path(),
        "profiles/legacy-shell.toml",
        legacy_profile("legacy-shell", Some("ops")).as_bytes(),
    );
    let repository = FileDataMigrationRepository::new(corrupt.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    let report = repository.migrate().expect("corrupt groups must not block");
    assert_quarantined(
        corrupt.path(),
        &report,
        "hosts/groups.toml",
        groups_original,
    );
    let template = fs::read_to_string(corrupt.path().join("profiles/legacy-shell.toml")).unwrap();
    assert!(!template.contains("sidebar_group_id"));
}

#[test]
fn data_migration_corrupt_configuration_files_are_quarantined_per_file() {
    for relative in [
        "settings.toml",
        "profiles/bad.toml",
        "hosts/bad.toml",
        "snippets/bad.toml",
        "workflows/bad.toml",
    ] {
        let root = tempfile::tempdir().unwrap();
        write_previous_marker(root.path(), 4);
        let original = b"schema_version = [BROKEN_TOKEN";
        write_bytes(root.path(), relative, original);
        let repository = FileDataMigrationRepository::new(root.path());
        let inspection = repository.inspect().unwrap();
        assert!(inspection.blockers.is_empty(), "{relative}");
        assert!(
            inspection.issues.iter().any(|issue| {
                issue.subsystem == DataMigrationSubsystem::Configuration
                    && issue.relative_path.as_deref() == Some(relative)
            }),
            "{relative}"
        );
        let report = repository
            .migrate()
            .expect("corrupt config file must not block");
        assert_quarantined(root.path(), &report, relative, original);
    }

    let root = tempfile::tempdir().unwrap();
    write_previous_marker(root.path(), 2);
    write_bytes(
        root.path(),
        "profiles/good.toml",
        legacy_profile("good", None).as_bytes(),
    );
    let bad = b"schema_version = 1\nid = \"bad\"\nname = [broken";
    write_bytes(root.path(), "profiles/bad.toml", bad);
    let repository = FileDataMigrationRepository::new(root.path());
    let report = repository
        .migrate()
        .expect("mixed valid and corrupt profiles migrate");
    assert_quarantined(root.path(), &report, "profiles/bad.toml", bad);
    assert!(root.path().join("profiles/good.toml").exists());
    let host_id = format!("local-{}", sha256_for_test(b"good"));
    assert!(
        root.path()
            .join("hosts")
            .join(format!("{host_id}.toml"))
            .exists()
    );
}

#[test]
fn data_migration_deep_sqlite_btree_corruption_quarantines_whole_unit() {
    let root = tempfile::tempdir().unwrap();
    write_previous_marker(root.path(), 2);
    let database_path = root.path().join("data/command.sqlite");
    let database = create_corrupt_btree_database(&database_path);
    let wal = b"wal-sidecar-fixture";
    let shm = b"shm-sidecar-fixture";
    write_bytes(root.path(), "data/command.sqlite-wal", wal);
    write_bytes(root.path(), "data/command.sqlite-shm", shm);

    let repository = FileDataMigrationRepository::new(root.path());
    let before_inspect = snapshot_tree(root.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    assert!(!inspection.issues.iter().any(|issue| {
        issue.subsystem == DataMigrationSubsystem::CommandHistory
            && matches!(
                issue.code.as_str(),
                "corrupt_command_history_database" | "unsupported_command_history_schema"
            )
    }));
    assert_eq!(
        snapshot_tree(root.path()),
        before_inspect,
        "inspect must perform zero root writes before apply-time deep validation"
    );
    let report = repository
        .migrate()
        .expect("deep B-tree corruption must quarantine the whole unit");
    assert_quarantined(root.path(), &report, "data/command.sqlite", &database);
    assert_quarantined(root.path(), &report, "data/command.sqlite-wal", wal);
    assert_quarantined(root.path(), &report, "data/command.sqlite-shm", shm);
}

#[test]
fn data_migration_future_schema_only_in_wal_is_quarantined() {
    let root = tempfile::tempdir().unwrap();
    write_previous_marker(root.path(), 2);
    let (database, wal) = create_wal_future_schema_database();
    write_bytes(root.path(), "data/command.sqlite", &database);
    write_bytes(root.path(), "data/command.sqlite-wal", &wal);

    let repository = FileDataMigrationRepository::new(root.path());
    let before_inspect = snapshot_tree(root.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    assert!(!inspection.issues.iter().any(|issue| {
        issue.code == "unsupported_command_history_schema"
            && issue.subsystem == DataMigrationSubsystem::CommandHistory
    }));
    assert_eq!(
        snapshot_tree(root.path()),
        before_inspect,
        "WAL schema validation must be deferred to migrate"
    );
    let report = repository
        .migrate()
        .expect("future schema in WAL must quarantine the whole unit");
    assert_quarantined(root.path(), &report, "data/command.sqlite", &database);
    assert_quarantined(root.path(), &report, "data/command.sqlite-wal", &wal);
}

#[test]
fn current_format_healthy_sqlite_is_untouched_and_already_current() {
    let root = create_current_root();
    let database_path = root.path().join("data/command.sqlite");
    let database = create_healthy_current_database(&database_path);
    let data_directory = root.path().join("data");
    let before_migrate = snapshot_tree(&data_directory);
    let repository = FileDataMigrationRepository::new(root.path());
    assert_eq!(
        repository.inspect().unwrap().readiness,
        DataMigrationReadiness::Current
    );

    let report = repository.migrate().expect("healthy current root migrates");
    assert_eq!(report.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert!(report.recovery_summary.is_none());
    assert_eq!(fs::read(&database_path).unwrap(), database);
    assert_eq!(
        snapshot_tree(&data_directory),
        before_migrate,
        "healthy immutable validation must not write root/data"
    );
}

#[test]
fn current_format_deep_sqlite_btree_corruption_quarantines_whole_unit() {
    let root = create_current_root();
    let database_path = root.path().join("data/command.sqlite");
    let database = create_corrupt_btree_database(&database_path);
    let wal = b"current-wal-sidecar-fixture";
    let shm = b"current-shm-sidecar-fixture";
    write_bytes(root.path(), "data/command.sqlite-wal", wal);
    write_bytes(root.path(), "data/command.sqlite-shm", shm);
    let repository = FileDataMigrationRepository::new(root.path());
    let before_inspect = snapshot_tree(root.path());
    assert_eq!(
        repository.inspect().unwrap().readiness,
        DataMigrationReadiness::Current
    );
    assert_eq!(snapshot_tree(root.path()), before_inspect);

    let report = repository
        .migrate()
        .expect("current deep B-tree corruption must self-heal");
    assert!(
        report
            .recovery_summary
            .as_ref()
            .is_some_and(|summary| !summary.items.is_empty())
    );
    assert_quarantined(root.path(), &report, "data/command.sqlite", &database);
    assert_quarantined(root.path(), &report, "data/command.sqlite-wal", wal);
    assert_quarantined(root.path(), &report, "data/command.sqlite-shm", shm);
}

#[test]
fn current_format_future_schema_only_in_wal_quarantines_whole_unit() {
    let root = create_current_root();
    let (database, wal) = create_wal_future_schema_database();
    write_bytes(root.path(), "data/command.sqlite", &database);
    write_bytes(root.path(), "data/command.sqlite-wal", &wal);
    let repository = FileDataMigrationRepository::new(root.path());
    let before_inspect = snapshot_tree(root.path());
    assert_eq!(
        repository.inspect().unwrap().readiness,
        DataMigrationReadiness::Current
    );
    assert_eq!(snapshot_tree(root.path()), before_inspect);

    let report = repository
        .migrate()
        .expect("current WAL-only future schema must self-heal");
    assert!(
        report
            .recovery_summary
            .as_ref()
            .is_some_and(|summary| !summary.items.is_empty())
    );
    assert_quarantined(root.path(), &report, "data/command.sqlite", &database);
    assert_quarantined(root.path(), &report, "data/command.sqlite-wal", &wal);
}

#[test]
fn data_migration_corrupt_local_host_does_not_block_valid_profile() {
    let root = tempfile::tempdir().unwrap();
    write_previous_marker(root.path(), 2);
    write_bytes(
        root.path(),
        "profiles/good.toml",
        legacy_profile("good", None).as_bytes(),
    );
    let invalid_host = [0xff, 0xfe, 0x00, 0x41, 0x80, 0x81];
    write_bytes(root.path(), "hosts/local-broken.toml", &invalid_host);

    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    assert!(
        inspection
            .issues
            .iter()
            .any(|issue| { issue.subsystem == DataMigrationSubsystem::Configuration })
    );
    let report = repository
        .migrate()
        .expect("corrupt local host must not block a valid profile");
    assert_quarantined(
        root.path(),
        &report,
        "hosts/local-broken.toml",
        &invalid_host,
    );
    assert!(root.path().join("profiles/good.toml").exists());
    let host_id = format!("local-{}", sha256_for_test(b"good"));
    assert!(
        root.path()
            .join("hosts")
            .join(format!("{host_id}.toml"))
            .exists()
    );
}

#[test]
fn data_migration_corrupt_vault_pair_is_archived_atomically_and_startup_continues() {
    let root = tempfile::tempdir().unwrap();
    write_previous_marker(root.path(), 2);
    let vault = b"schema_version = [broken vault";
    let key = b"schema_version = 1\nkey_id = \"fixture\"\nkey = \"secret-key-bytes\"\n";
    write_bytes(root.path(), "secrets/vault.toml", vault);
    write_bytes(root.path(), "secrets/vault-key.toml", key);
    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.blockers.is_empty());
    assert!(
        inspection
            .issues
            .iter()
            .any(|issue| issue.subsystem == DataMigrationSubsystem::Vault)
    );
    let report = repository
        .migrate()
        .expect("corrupt vault must not block startup");
    let originals = recovery_originals(root.path(), &report);
    assert_eq!(
        fs::read(originals.join("secrets/vault.toml")).unwrap(),
        vault
    );
    assert_eq!(
        fs::read(originals.join("secrets/vault-key.toml")).unwrap(),
        key
    );
    assert!(!root.path().join("secrets/vault.toml").exists());
    assert_eq!(
        fs::read(root.path().join("secrets/vault-key.toml")).unwrap(),
        key
    );
    let summary = report.recovery_summary.as_ref().unwrap();
    assert!(!summary.items.is_empty());
    assert_eq!(
        repository.inspect().unwrap().readiness,
        DataMigrationReadiness::Current
    );
}

fn create_current_root() -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("create current root");
    let report = FileDataMigrationRepository::new(root.path())
        .migrate()
        .expect("initialize current root");
    assert_eq!(report.outcome, DataMigrationOutcome::Initialized);
    assert_eq!(
        fs::read(root.path().join(".kerminal-format.toml")).expect("read current marker"),
        b"data_format = 4\nmigration_contract = 5\n"
    );
    root
}

fn create_healthy_current_database(path: &Path) -> Vec<u8> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create healthy sqlite parent");
    }
    let source = path.with_file_name("healthy-source.sqlite");
    drop(Connection::open(&source).expect("create empty healthy source"));
    dustterm_infrastructure::command_history::migrate_legacy_command_history(&source, path)
        .expect("create current command history");
    fs::remove_file(source).expect("remove healthy source");
    let bytes = fs::read(path).expect("read healthy current database");
    assert_eq!(u32::from_be_bytes(bytes[60..64].try_into().unwrap()), 3);
    bytes
}

#[test]
fn data_migration_mixed_anomalies_single_upgrade_self_heals_and_is_idempotent() {
    let root = tempfile::tempdir().unwrap();
    write_previous_marker(root.path(), 2);

    write_bytes(
        root.path(),
        "profiles/good-profile.toml",
        legacy_profile("good-profile", None).as_bytes(),
    );
    let bad_host = b"schema_version = [BROKEN";
    write_bytes(root.path(), "hosts/bad-host.toml", bad_host);

    let valid_session = legacy_session("mixed-valid-session");
    write_bytes(
        root.path(),
        "agents/sessions/mixed-valid-session/session.toml",
        valid_session.as_bytes(),
    );
    write_bytes(
        root.path(),
        "agents/sessions/mixed-valid-session/transcript.jsonl",
        b"{\"role\":\"user\",\"text\":\"keep me\"}\n",
    );

    write_bytes(
        root.path(),
        "agents/sessions/mixed-valid-session/context/mcp-endpoint.json",
        b"{broken context",
    );

    write_bytes(
        root.path(),
        "agents/sessions/mixed-valid-session/.agent-workspace-transaction.json",
        b"{\"pending\":true}",
    );

    write_bytes(
        root.path(),
        "agents/sessions/mixed-bad-session/session.toml",
        b"{broken session",
    );

    let bad_window = b"{broken window";
    write_bytes(root.path(), "window-state.json", bad_window);

    let bad_workspace = b"{broken workspace";
    write_bytes(root.path(), "workspace/session.json", bad_workspace);

    fs::create_dir_all(root.path().join("plugins/.migration")).unwrap();
    write_bytes(root.path(), "plugins/.migration/stale.txt", b"stale");

    let bad_snippet = b"schema_version = [BROKEN";
    write_bytes(root.path(), "snippets/bad-snippet.toml", bad_snippet);

    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().unwrap();
    assert!(
        inspection.blockers.is_empty(),
        "mixed anomalies must not produce blockers: {:?}",
        inspection.blockers
    );

    let report = repository
        .migrate()
        .expect("mixed anomalies must not block migration");
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);

    let host_id = format!("local-{}", sha256_for_test(b"good-profile"));
    let good_host_path = root.path().join("hosts").join(format!("{host_id}.toml"));
    assert!(
        good_host_path.exists(),
        "valid profile must generate host snapshot"
    );
    let good_host_bytes = fs::read(&good_host_path).unwrap();

    let summary = report.recovery_summary.as_ref().unwrap();
    let find_backup = |relative: &str| -> PathBuf {
        summary
            .items
            .iter()
            .find(|item| {
                item.original_relative_path == relative
                    || relative.starts_with(&format!("{}/", item.original_relative_path))
            })
            .map(|item| {
                let backup = root.path().join(&item.backup_relative_path);
                if item.original_relative_path == relative {
                    backup
                } else {
                    backup.join(
                        relative
                            .strip_prefix(&format!("{}/", item.original_relative_path))
                            .unwrap(),
                    )
                }
            })
            .unwrap_or_else(|| panic!("missing recovery item for {relative}"))
    };

    assert!(!root.path().join("hosts/bad-host.toml").exists());
    assert_eq!(
        fs::read(find_backup("hosts/bad-host.toml")).unwrap(),
        bad_host
    );

    // Agent files left by the original Kerminal are neither migrated nor archived.
    for (relative, contents) in [
        (
            "agents/sessions/mixed-valid-session/session.toml",
            valid_session.as_bytes(),
        ),
        (
            "agents/sessions/mixed-valid-session/context/mcp-endpoint.json",
            b"{broken context".as_slice(),
        ),
        (
            "agents/sessions/mixed-valid-session/.agent-workspace-transaction.json",
            b"{\"pending\":true}".as_slice(),
        ),
        (
            "agents/sessions/mixed-bad-session/session.toml",
            b"{broken session".as_slice(),
        ),
    ] {
        assert_eq!(fs::read(root.path().join(relative)).unwrap(), contents);
    }

    assert!(!root.path().join("window-state.json").exists());
    assert_eq!(
        fs::read(find_backup("window-state.json")).unwrap(),
        bad_window
    );

    assert!(!root.path().join("workspace/session.json").exists());
    assert_eq!(
        fs::read(find_backup("workspace/session.json")).unwrap(),
        bad_workspace
    );

    assert!(!root.path().join("snippets/bad-snippet.toml").exists());
    assert_eq!(
        fs::read(find_backup("snippets/bad-snippet.toml")).unwrap(),
        bad_snippet
    );

    assert_eq!(
        fs::read(root.path().join("plugins/.migration/stale.txt")).unwrap(),
        b"stale"
    );

    let first_item_count = report
        .recovery_summary
        .as_ref()
        .map(|summary| summary.items.len())
        .unwrap_or(0);
    assert!(
        first_item_count > 0,
        "first migration must quarantine items"
    );

    let second_report = repository
        .migrate()
        .expect("second migration must be idempotent");
    assert_eq!(second_report.outcome, DataMigrationOutcome::AlreadyCurrent);
    let second_item_count = second_report
        .recovery_summary
        .as_ref()
        .map(|summary| summary.items.len())
        .unwrap_or(0);
    assert_eq!(
        second_item_count, 0,
        "idempotent re-run must not quarantine again"
    );

    assert_eq!(
        fs::read(root.path().join("hosts").join(format!("{host_id}.toml"))).unwrap(),
        good_host_bytes
    );
    assert!(
        root.path()
            .join("agents/sessions/mixed-valid-session/session.toml")
            .exists()
    );
}

fn create_corrupt_btree_database(path: &Path) -> Vec<u8> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create sqlite fixture parent");
    }
    {
        let connection = Connection::open(path).expect("create sqlite fixture");
        connection
            .execute_batch(
                "PRAGMA page_size = 4096;\
                 PRAGMA user_version = 3;\
                 CREATE TABLE history(id INTEGER PRIMARY KEY, value TEXT);\
                 WITH RECURSIVE cnt(x) AS (\
                   SELECT 1 UNION ALL SELECT x + 1 FROM cnt WHERE x < 500\
                 )\
                 INSERT INTO history(value) SELECT 'row-' || x FROM cnt;",
            )
            .expect("create sqlite fixture schema");
    }
    let mut bytes = fs::read(path).expect("read sqlite fixture");
    assert!(bytes.len() > 8192, "fixture must span at least two pages");
    assert_eq!(&bytes[..16], b"SQLite format 3\0");
    bytes[4096..4196].fill(0xa5);
    fs::write(path, &bytes).expect("write corrupted sqlite fixture");
    bytes
}

fn create_wal_future_schema_database() -> (Vec<u8>, Vec<u8>) {
    let source = tempfile::tempdir().expect("create wal fixture root");
    let database_path = source.path().join("command.sqlite");
    {
        let connection = Connection::open(&database_path).expect("create wal fixture");
        connection
            .execute_batch(
                "PRAGMA page_size = 4096;\
                 PRAGMA journal_mode = WAL;\
                 PRAGMA user_version = 3;\
                 CREATE TABLE history(id INTEGER PRIMARY KEY, value TEXT);\
                 INSERT INTO history(value) VALUES ('base');\
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )
            .expect("checkpoint base schema");
    }
    let connection = Connection::open(&database_path).expect("reopen wal fixture");
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0; PRAGMA user_version = 99;",
        )
        .expect("write future schema only to wal");
    let database = fs::read(&database_path).expect("read wal fixture main");
    let wal = fs::read(database_path.with_file_name("command.sqlite-wal"))
        .expect("read wal fixture sidecar");
    assert_eq!(u32::from_be_bytes(database[60..64].try_into().unwrap()), 3);
    (database, wal)
}

fn sha256_for_test(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn current_root_configuration_and_window_self_heal_and_leave_agent_files_alone() {
    let root = tempfile::tempdir().unwrap();
    write_bytes(
        root.path(),
        ".kerminal-format.toml",
        b"data_format = 4\nmigration_contract = 5\n",
    );
    let good_profile = legacy_profile("good", None);
    write_bytes(root.path(), "profiles/good.toml", good_profile.as_bytes());
    let bad_settings = b"schema_version = [broken";
    let bad_host = b"schema_version = [broken";
    let bad_window = b"{broken window";
    write_bytes(root.path(), "settings.toml", bad_settings);
    write_bytes(root.path(), "hosts/bad.toml", bad_host);
    write_bytes(root.path(), "window-state.json", bad_window);
    write_bytes(
        root.path(),
        "agents/sessions/good/session.toml",
        legacy_session("good").as_bytes(),
    );
    write_bytes(
        root.path(),
        "agents/sessions/good/context/mcp-endpoint.json",
        b"{broken context",
    );
    write_bytes(
        root.path(),
        "agents/sessions/bad/session.toml",
        b"{broken session",
    );

    let repository = FileDataMigrationRepository::new(root.path());
    let report = repository
        .migrate()
        .expect("current root local damage must self heal");
    assert_eq!(report.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert!(!root.path().join("settings.toml").exists());
    assert!(!root.path().join("hosts/bad.toml").exists());
    assert!(!root.path().join("window-state.json").exists());
    // This build has no agents: files left by the original Kerminal are never touched.
    assert_eq!(
        fs::read(root.path().join("agents/sessions/bad/session.toml")).unwrap(),
        b"{broken session"
    );
    assert_eq!(
        fs::read(
            root.path()
                .join("agents/sessions/good/context/mcp-endpoint.json")
        )
        .unwrap(),
        b"{broken context"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("profiles/good.toml")).unwrap(),
        good_profile
    );
    assert!(
        root.path()
            .join("agents/sessions/good/session.toml")
            .exists()
    );
    let configuration = ConfigurationStore::initialize(root.path())
        .expect("healed configuration must initialize normally");
    assert_eq!(
        configuration.recovery_state().mode,
        ConfigurationMode::ReadWrite
    );

    let second = repository
        .migrate()
        .expect("healed current root is idempotent");
    assert_eq!(second.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert!(second.recovery_summary.is_none());
}

#[test]
fn current_root_configuration_directories_are_archived_and_configuration_becomes_writable() {
    let root = tempfile::tempdir().unwrap();
    write_bytes(
        root.path(),
        ".kerminal-format.toml",
        b"data_format = 4\nmigration_contract = 5\n",
    );
    for (relative, nested) in [
        ("settings.toml", "settings-nested.txt"),
        ("hosts/groups.toml", "groups-nested.txt"),
        ("hosts/legacy.toml", "host-nested.txt"),
    ] {
        let directory = root.path().join(relative);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(nested), format!("evidence:{relative}")).unwrap();
    }

    let report = FileDataMigrationRepository::new(root.path())
        .migrate()
        .expect("ordinary configuration directories must be recoverable");
    assert_eq!(report.outcome, DataMigrationOutcome::AlreadyCurrent);
    let summary = report.recovery_summary.as_ref().expect("recovery summary");
    for relative in ["settings.toml", "hosts/groups.toml", "hosts/legacy.toml"] {
        assert!(!root.path().join(relative).exists(), "{relative}");
        let item = summary
            .items
            .iter()
            .find(|item| item.original_relative_path == relative)
            .unwrap_or_else(|| panic!("missing recovery item for {relative}"));
        let backup = root.path().join(&item.backup_relative_path);
        assert!(
            backup.is_dir(),
            "{relative} should be archived as a directory"
        );
        let nested_name = match relative {
            "settings.toml" => "settings-nested.txt",
            "hosts/groups.toml" => "groups-nested.txt",
            _ => "host-nested.txt",
        };
        assert_eq!(
            fs::read(backup.join(nested_name)).unwrap(),
            format!("evidence:{relative}").as_bytes()
        );
    }

    let configuration = ConfigurationStore::initialize(root.path())
        .expect("healed configuration must initialize normally");
    assert_eq!(
        configuration.recovery_state().mode,
        ConfigurationMode::ReadWrite
    );
}

#[test]
fn current_root_agent_transaction_evidence_is_not_quarantined() {
    let root = tempfile::tempdir().unwrap();
    write_bytes(
        root.path(),
        ".kerminal-format.toml",
        b"data_format = 4\nmigration_contract = 5\n",
    );
    let evidence = b"{\"schemaVersion\":1,\"phase\":\"prepared\"}";
    write_bytes(
        root.path(),
        "agents/sessions/live/.agent-workspace-transaction.json",
        evidence,
    );
    let report = FileDataMigrationRepository::new(root.path())
        .migrate()
        .expect("Agent runtime evidence must not block or be archived by data migration");
    assert_eq!(report.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert_eq!(
        fs::read(
            root.path()
                .join("agents/sessions/live/.agent-workspace-transaction.json")
        )
        .unwrap(),
        evidence
    );
    assert!(report.recovery_summary.is_none());
}

#[test]
fn historical_recovery_symlink_is_skipped_when_no_transaction_is_active() {
    let root = tempfile::tempdir().unwrap();
    write_bytes(
        root.path(),
        ".kerminal-format.toml",
        b"data_format = 4\nmigration_contract = 5\n",
    );
    let archive = root.path().join(".kerminal-recovery/archive");
    let outside = root.path().join("outside");
    fs::create_dir_all(&archive).unwrap();
    fs::create_dir_all(&outside).unwrap();
    let link = archive.join("illegal-link");
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_dir(&outside, &link).is_ok();
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&outside, &link).is_ok();
    if !linked {
        return;
    }
    let report = FileDataMigrationRepository::new(root.path())
        .migrate()
        .expect("historical recovery damage must not block current root");
    assert_eq!(report.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert!(fs::symlink_metadata(link).unwrap().file_type().is_symlink());
}

#[test]
fn current_root_nonregular_sqlite_and_recovery_file_do_not_block_startup() {
    let root = tempfile::tempdir().unwrap();
    write_bytes(
        root.path(),
        ".kerminal-format.toml",
        b"data_format = 4\nmigration_contract = 5\n",
    );
    fs::create_dir_all(root.path().join("data/command.sqlite")).unwrap();
    fs::write(root.path().join(".kerminal-recovery"), b"historical file").unwrap();
    let report = FileDataMigrationRepository::new(root.path())
        .migrate()
        .expect("optional local state must not block current root");
    assert_eq!(report.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert!(root.path().join("data/command.sqlite").is_dir());
    assert_eq!(
        fs::read(root.path().join(".kerminal-recovery")).unwrap(),
        b"historical file"
    );
}
