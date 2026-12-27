
use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::storage::StorageCoordinator;
use dustterm_application::{AppError, data_migration::DataMigrationOutcome};
use rusqlite::{Connection, OpenFlags};
use uuid::Uuid;

use super::super::{DataMigrationRepository, FileDataMigrationRepository};
use super::*;

const OLD_GUIDE: &str = "<!-- kerminal-generated-config-guide revision=6 sha256=3a90084d134543b593563393d78cb7cfa6a049914434ed270dfd45bcfdd50315 -->\n# Old guide\nold text\n";
const LEGACY_V1_SCHEMA: &str = include_str!("../../../../tests/fixtures/command_history/v1.sql");
const LEGACY_V2_MIGRATION: &str =
    include_str!("../../../../tests/fixtures/command_history/v2-from-v1.sql");

fn create_schema_two_database(path: &Path) {
    fs::create_dir_all(path.parent().expect("database parent")).expect("create database parent");
    let connection = Connection::open(path).expect("create legacy database");
    connection
        .execute_batch(LEGACY_V1_SCHEMA)
        .expect("create schema 1");
    connection
        .execute_batch(LEGACY_V2_MIGRATION)
        .expect("migrate fixture to schema 2");
    connection
        .pragma_update(None, "user_version", 2_u32)
        .expect("mark schema 2");
}

fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn create_uncheckpointed_wal_database(root: &Path) {
    let live = root.join("live-writer/command.sqlite");
    create_schema_two_database(&live);
    let writer = Connection::open(&live).expect("open live WAL source");
    writer
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .expect("enable WAL");
    writer
        .execute(
            "INSERT INTO command_history(id, command, source, target) VALUES ('wal-only-row', 'printf wal-marker', 'user', 'local')",
            [],
        )
        .expect("insert WAL-only row");
    let target = root.join("data/command.sqlite");
    fs::create_dir_all(target.parent().expect("target parent")).expect("create target parent");
    fs::copy(&live, &target).expect("copy main database");
    for suffix in ["-wal", "-shm"] {
        fs::copy(sidecar_path(&live, suffix), sidecar_path(&target, suffix)).expect("copy sidecar");
    }
    drop(writer);
    fs::remove_dir_all(root.join("live-writer")).expect("remove live writer fixture");
}

fn prepared_transaction(root: &Path) -> MigrationJournal {
    fs::create_dir_all(root).unwrap();
    let before = b"theme = \"system\"\n".to_vec();
    fs::write(root.join("settings.toml"), &before).unwrap();
    let operation_id = Uuid::new_v4().to_string();
    let operation_dir = journal::operation_directory(root, &operation_id);
    journal::ensure_directory(root, &operation_dir).unwrap();
    let journal_value = prepare_file_journal(
        root,
        &operation_id,
        vec![
            FileEdit {
                relative_path: "settings.toml".into(),
                before: Some(before),
                after: b"theme = \"dark\"\n".to_vec(),
            },
            FileEdit {
                relative_path: marker::MARKER_FILE_NAME.into(),
                before: None,
                after: marker::current_marker_bytes(),
            },
        ],
        None,
    )
    .unwrap();
    journal::write_journal(root, &journal_value, true).unwrap();
    journal_value
}

struct RelativeRoot(PathBuf);

impl Drop for RelativeRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(windows)]
#[test]
fn migration_staging_protects_long_relative_paths() {
    let relative = RelativeRoot(PathBuf::from(format!(
        "./.kerminal-migration-acl-test-{}",
        Uuid::new_v4().simple()
    )));
    let path = relative
        .0
        .join(".kerminal-migration")
        .join(Uuid::new_v4().to_string())
        .join("staged/managed/profiles")
        .join(format!("standard-{}.toml", "a".repeat(64)));
    let absolute = std::env::current_dir()
        .unwrap()
        .join(&path);
    assert!(absolute.as_os_str().len() > 260);
    journal::write_new_file(Path::new("."), &path, b"isolated test data")
        .unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        b"isolated test data"
    );
}

#[test]
fn interrupted_profile_import_resumes_original_plan_and_is_idempotent() {
    let parent = tempfile::tempdir().unwrap();
    let source = parent.path().join("source");
    let target = parent.path().join("target");
    fs::create_dir_all(source.join("profiles")).unwrap();
    fs::create_dir_all(source.join("hosts")).unwrap();
    fs::create_dir_all(target.join("hosts")).unwrap();
    let marker_bytes = marker::current_marker_bytes();
    fs::write(target.join(marker::MARKER_FILE_NAME), &marker_bytes).unwrap();
    let original_groups = concat!(
        "schema_version = 1\n[[groups]]\nid = \"existing\"\nname = \"Existing\"\n",
        "sort_order = 0\ncreated_at = \"1\"\nupdated_at = \"2\"\n",
    );
    fs::write(target.join("hosts/groups.toml"), original_groups).unwrap();
    fs::write(
        source.join("hosts/groups.toml"),
        concat!(
            "schema_version = 1\n[[groups]]\nid = \"ops\"\nname = \"Ops\"\n",
            "sort_order = 1\ncreated_at = \"1\"\nupdated_at = \"2\"\n",
        ),
    )
    .unwrap();
    let original_profile = concat!(
        "schema_version = 1\nid = \"work\"\nname = \"Work\"\nshell = \"cmd.exe\"\n",
        "args = []\nenv = { PASSWORD = \"isolated-secret\" }\nis_default = true\n",
        "sidebar_group_id = \"ops\"\nsort_order = 0\ncreated_at = \"1\"\nupdated_at = \"2\"\n",
    );
    fs::write(source.join("profiles/work.toml"), original_profile).unwrap();
    let plan = super::super::profile_import::plan_profile_import(&source, &target)
        .unwrap();
    assert_eq!(plan.preview.new_profiles, 1);
    assert_eq!(plan.preview.new_hosts, 1);
    assert!(plan.preview.groups_changed && plan.preview.vault_changed);
    let mut edits = plan.edits;
    edits.push(FileEdit {
        relative_path: marker::MARKER_FILE_NAME.into(),
        before: Some(marker_bytes.clone()),
        after: marker_bytes.clone(),
    });
    let operation_id = Uuid::new_v4().to_string();
    let operation_dir = journal::operation_directory(&target, &operation_id);
    journal::ensure_directory(&target, &operation_dir).unwrap();
    secure_operation_directory(&target, &operation_dir).unwrap();
    let mut active =
        prepare_file_journal(&target, &operation_id, edits, None).unwrap();
    journal::write_journal(&target, &active, true).unwrap();
    let interrupted = resume_journal_with_hook(&target, &mut active, |point| {
        if point == FaultPoint::AfterManagedFile(0) {
            Err(AppError::conflict("Test text"))
        } else {
            Ok(())
        }
    });
    assert!(interrupted.is_err());
    let repository = FileDataMigrationRepository::new(&target);
    assert!(repository.inspect().unwrap().recovery_pending);
    assert!(repository.import_legacy_profiles(&source).is_err());

    let resumed = repository.migrate().unwrap();
    assert_eq!(resumed.outcome, DataMigrationOutcome::Resumed);
    assert!(resumed.resumed);
    assert_eq!(
        fs::read(target.join(marker::MARKER_FILE_NAME)).unwrap(),
        marker_bytes
    );
    assert_eq!(
        fs::read_to_string(operation_dir.join("before/managed/hosts/groups.toml")).unwrap(),
        original_groups
    );
    let groups: toml::Value =
        toml::from_str(&fs::read_to_string(target.join("hosts/groups.toml")).unwrap()).unwrap();
    let group_ids = groups["groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(group_ids, vec!["existing", "ops"]);
    assert_eq!(
        fs::read_to_string(source.join("profiles/work.toml")).unwrap(),
        original_profile
    );
    assert_eq!(
        repository.import_legacy_profiles(&source).unwrap().outcome,
        DataMigrationOutcome::AlreadyCurrent
    );
    assert_eq!(fs::read_dir(target.join("hosts")).unwrap().count(), 2);
}

#[test]
fn interrupted_after_pending_resumes_without_rebuilding_stage() {
    let root = tempfile::tempdir().unwrap();
    let mut journal_value = prepared_transaction(root.path());
    let result = resume_journal_with_hook(root.path(), &mut journal_value, |point| {
        if point == FaultPoint::AfterManagedPending(0) {
            Err(AppError::conflict("Test text 2"))
        } else {
            Ok(())
        }
    });

    assert!(matches!(result, Err(AppError::Conflict { .. })));
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        b"theme = \"system\"\n"
    );
    assert!(matches!(
        marker::read_marker(root.path()).unwrap(),
        marker::MarkerRead::Missing
    ));
    let recovered = journal::read_active_journal(root.path())
        .unwrap()
        .unwrap();
    let stage = staged_path(
        &journal::operation_directory(root.path(), &recovered.operation_id),
        "settings.toml",
    )
    .unwrap();
    assert!(!stage.exists());

    resume_journal(root.path(), recovered).unwrap();
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        b"theme = \"dark\"\n"
    );
    assert!(matches!(
        marker::read_marker(root.path()).unwrap(),
        marker::MarkerRead::Current
    ));
    assert_eq!(
        journal::read_active_journal(root.path())
            .unwrap()
            .unwrap()
            .state,
        JournalState::Committed
    );
}

#[test]
fn interrupted_after_managed_commit_resumes_marker_last() {
    let root = tempfile::tempdir().unwrap();
    let mut journal_value = prepared_transaction(root.path());
    let result = resume_journal_with_hook(root.path(), &mut journal_value, |point| {
        if point == FaultPoint::AfterManagedFile(0) {
            Err(AppError::conflict("Test text 2"))
        } else {
            Ok(())
        }
    });

    assert!(matches!(result, Err(AppError::Conflict { .. })));
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        b"theme = \"dark\"\n"
    );
    assert!(matches!(
        marker::read_marker(root.path()).unwrap(),
        marker::MarkerRead::Missing
    ));
    let recovered = journal::read_active_journal(root.path())
        .unwrap()
        .unwrap();
    resume_journal(root.path(), recovered).unwrap();

    assert!(matches!(
        marker::read_marker(root.path()).unwrap(),
        marker::MarkerRead::Current
    ));
    assert_eq!(
        journal::read_active_journal(root.path())
            .unwrap()
            .unwrap()
            .state,
        JournalState::Committed
    );
}

#[test]
fn third_value_blocks_resume_and_preserves_evidence() {
    let root = tempfile::tempdir().unwrap();
    let mut journal_value = prepared_transaction(root.path());
    let _ = resume_journal_with_hook(root.path(), &mut journal_value, |point| {
        if point == FaultPoint::AfterManagedPending(0) {
            Err(AppError::conflict("Test text 2"))
        } else {
            Ok(())
        }
    });
    fs::write(root.path().join("settings.toml"), b"theme = \"external\"\n")
        .unwrap();
    let recovered = journal::read_active_journal(root.path())
        .unwrap()
        .unwrap();
    let operation_id = recovered.operation_id.clone();

    assert!(matches!(
        resume_journal(root.path(), recovered),
        Err(AppError::Conflict { .. })
    ));
    assert!(matches!(
        marker::read_marker(root.path()).unwrap(),
        marker::MarkerRead::Missing
    ));
    let backup = backup_path(
        &journal::operation_directory(root.path(), &operation_id),
        "settings.toml",
    )
    .unwrap();
    assert_eq!(
        fs::read(backup).unwrap(),
        b"theme = \"system\"\n"
    );
}

#[test]
fn interrupted_after_marker_commit_is_confirmed_on_resume() {
    let root = tempfile::tempdir().unwrap();
    let mut journal_value = prepared_transaction(root.path());
    let result = resume_journal_with_hook(root.path(), &mut journal_value, |point| {
        if point == FaultPoint::AfterMarkerCommit {
            Err(AppError::conflict("Test text 2"))
        } else {
            Ok(())
        }
    });

    assert!(matches!(result, Err(AppError::Conflict { .. })));
    assert!(matches!(
        marker::read_marker(root.path()).unwrap(),
        marker::MarkerRead::Current
    ));
    let recovered = journal::read_active_journal(root.path())
        .unwrap()
        .unwrap();
    assert_eq!(recovered.state, JournalState::Committing);
    resume_journal(root.path(), recovered).unwrap();
    assert_eq!(
        journal::read_active_journal(root.path())
            .unwrap()
            .unwrap()
            .state,
        JournalState::Committed
    );
}

#[test]
fn uncertain_journal_publish_preserves_recovery_material() {
    let uncertain_root = tempfile::tempdir().unwrap();
    let journal_value = prepared_transaction(uncertain_root.path());
    let operation_dir =
        journal::operation_directory(uncertain_root.path(), &journal_value.operation_id);
    let stage = staged_path(&operation_dir, "settings.toml").unwrap();
    let backup = backup_path(&operation_dir, "settings.toml").unwrap();

    let error = handle_journal_publish_error(
        uncertain_root.path(),
        &journal_value.operation_id,
        AppError::outcome_unknown("journal"),
    );
    assert!(matches!(error, AppError::OutcomeUnknown { .. }));
    assert!(
        journal::read_active_journal(uncertain_root.path())
            .unwrap()
            .is_some()
    );
    assert_eq!(
        fs::read(stage).unwrap(),
        b"theme = \"dark\"\n"
    );
    assert_eq!(
        fs::read(backup).unwrap(),
        b"theme = \"system\"\n"
    );

    let unpublished_root = tempfile::tempdir().unwrap();
    let before = b"theme = \"system\"\n".to_vec();
    fs::write(unpublished_root.path().join("settings.toml"), &before).unwrap();
    let operation_id = Uuid::new_v4().to_string();
    let operation_dir = journal::operation_directory(unpublished_root.path(), &operation_id);
    journal::ensure_directory(unpublished_root.path(), &operation_dir)
        .unwrap();
    let _ = prepare_file_journal(
        unpublished_root.path(),
        &operation_id,
        vec![
            FileEdit {
                relative_path: "settings.toml".into(),
                before: Some(before),
                after: b"theme = \"dark\"\n".to_vec(),
            },
            FileEdit {
                relative_path: marker::MARKER_FILE_NAME.into(),
                before: None,
                after: marker::current_marker_bytes(),
            },
        ],
        None,
    )
    .unwrap();
    let error = handle_journal_publish_error(
        unpublished_root.path(),
        &operation_id,
        AppError::infrastructure("Test text 3"),
    );
    assert!(matches!(error, AppError::Infrastructure { .. }));
    assert!(!operation_dir.exists());
}

#[test]
fn fresh_root_migrates_and_then_is_idempotent() {
    let relative = RelativeRoot(PathBuf::from(format!(
        "./.kerminal-migration-test-{}",
        Uuid::new_v4().simple()
    )));
    fs::create_dir_all(&relative.0).unwrap();
    let repository = FileDataMigrationRepository::new(relative.0.as_path());

    let first = <FileDataMigrationRepository as DataMigrationRepository>::migrate(&repository)
        .unwrap();
    assert_eq!(first.outcome, DataMigrationOutcome::Initialized);
    let profiles_dir = relative.0.join("profiles");
    let mut default_count = 0;
    let mut profile_count = 0;
    if profiles_dir.exists() {
        for entry in fs::read_dir(profiles_dir).unwrap() {
            let entry = entry.unwrap();
            let value: toml::Value =
                toml::from_str(&fs::read_to_string(entry.path()).unwrap())
                    .unwrap();
            default_count +=
                usize::from(value.get("is_default").and_then(toml::Value::as_bool) == Some(true));
            profile_count += 1;
        }
    }
    assert_eq!(default_count, usize::from(profile_count > 0));
    assert_eq!(first.changed_file_count, 1 + profile_count);
    assert!(
        first
            .backup_relative_path
            .as_deref()
            .is_some_and(|path| { path.starts_with(journal::MIGRATION_DIRECTORY) })
    );
    assert!(matches!(
        marker::read_marker(&relative.0).unwrap(),
        marker::MarkerRead::Current
    ));

    let second = <FileDataMigrationRepository as DataMigrationRepository>::migrate(&repository)
        .unwrap();
    assert_eq!(second.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert_eq!(second.changed_file_count, 0);
}

#[test]
fn missing_operation_directory_is_not_recreated_by_resume() {
    let root = tempfile::tempdir().unwrap();
    let journal_value = prepared_transaction(root.path());
    let operation_id = journal_value.operation_id.clone();
    let operation_dir = journal::operation_directory(root.path(), &operation_id);
    fs::remove_dir_all(&operation_dir).unwrap();

    let scan = journal::inspect_journals(root.path()).unwrap();
    assert!(scan.blockers.is_empty());
    assert!(scan.has_root_protected());
    assert!(scan.quarantine_plans.is_empty());
    assert!(matches!(
        resume_journal(root.path(), journal_value),
        Err(AppError::Conflict { .. })
    ));
    assert!(!operation_dir.exists());
}

#[test]
fn current_marker_fast_path_does_not_require_a_storage_lock() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join(marker::MARKER_FILE_NAME),
        marker::current_marker_bytes(),
    )
    .unwrap();
    let storage = StorageCoordinator::new(root.path());
    let _held_lock = storage.lock().unwrap();
    let repository = FileDataMigrationRepository::new(root.path());
    let report = <FileDataMigrationRepository as DataMigrationRepository>::migrate(&repository)
        .unwrap();
    assert_eq!(report.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert_eq!(report.changed_file_count, 0);
}

/// Current roots update only a frozen guide and keep their format marker and unrelated settings intact.
#[test]
fn current_contract_root_updates_frozen_guide_and_then_is_idempotent() {
    let root = tempfile::tempdir().unwrap();
    let marker_bytes = marker::current_marker_bytes();
    let settings = b"schema_version = 99\nuser_extension = \"untouched\"\n";
    fs::write(root.path().join(marker::MARKER_FILE_NAME), &marker_bytes)
        .unwrap();
    fs::write(root.path().join("dustterm-config.md"), OLD_GUIDE).unwrap();
    fs::write(root.path().join("settings.toml"), settings).unwrap();
    let repository = FileDataMigrationRepository::new(root.path());

    let updated = repository.migrate().unwrap();
    assert_eq!(updated.outcome, DataMigrationOutcome::Migrated);
    assert_eq!(updated.changed_file_count, 1);
    assert!(!updated.resumed);
    assert_eq!(
        fs::read(root.path().join("dustterm-config.md")).unwrap(),
        crate::configuration::managed_config_guide()
    );
    assert_eq!(
        fs::read(root.path().join(marker::MARKER_FILE_NAME)).unwrap(),
        marker_bytes
    );
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        settings
    );
    let backup = root.path().join(
        updated
            .backup_relative_path
            .as_deref()
            .unwrap(),
    );
    assert_eq!(
        fs::read(backup.join("before/managed/dustterm-config.md")).unwrap(),
        OLD_GUIDE.as_bytes()
    );

    let repeated = repository.migrate().unwrap();
    assert_eq!(repeated.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert_eq!(repeated.changed_file_count, 0);
    assert!(!repeated.resumed);
}

/// User-edited or unrecognized guide bytes remain caller-owned even when the root marker is current.
#[test]
fn current_contract_root_preserves_user_edited_guide() {
    let root = tempfile::tempdir().unwrap();
    let marker_bytes = marker::current_marker_bytes();
    let custom = format!("{OLD_GUIDE}\n## My notes\nkeep this text\n");
    fs::write(root.path().join(marker::MARKER_FILE_NAME), &marker_bytes)
        .unwrap();
    fs::write(root.path().join("dustterm-config.md"), &custom).unwrap();
    let repository = FileDataMigrationRepository::new(root.path());

    let report = repository.migrate().unwrap();
    assert_eq!(report.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert_eq!(report.changed_file_count, 0);
    assert_eq!(
        fs::read(root.path().join("dustterm-config.md")).unwrap(),
        custom.as_bytes()
    );
    assert_eq!(
        fs::read(root.path().join(marker::MARKER_FILE_NAME)).unwrap(),
        marker_bytes
    );
    assert!(!root.path().join(journal::MIGRATION_DIRECTORY).exists());
}

/// Noncanonical current markers (CRLF/comments) are preserved while the frozen guide updates.
#[test]
fn current_guide_update_preserves_noncanonical_marker_exact_bytes() {
    for suffix in [
        b"# keep user marker formatting\n".as_slice(),
        b"\r\n# crlf comment\r\n".as_slice(),
    ] {
        let root = tempfile::tempdir().unwrap();
        let mut marker_bytes = b"migration_contract = 5\r\ndata_format = 4\r\n".to_vec();
        marker_bytes.extend_from_slice(suffix);
        fs::write(root.path().join(marker::MARKER_FILE_NAME), &marker_bytes)
            .unwrap();
        fs::write(root.path().join("dustterm-config.md"), OLD_GUIDE)
            .unwrap();
        let repository = FileDataMigrationRepository::new(root.path());

        let report = repository
            .migrate()
            .unwrap();
        assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
        assert_eq!(report.changed_file_count, 1);
        assert_eq!(
            fs::read(root.path().join(marker::MARKER_FILE_NAME)).unwrap(),
            marker_bytes
        );
        assert_eq!(
            fs::read(root.path().join("dustterm-config.md")).unwrap(),
            crate::configuration::managed_config_guide()
        );
        let repeated = repository.migrate().unwrap();
        assert_eq!(repeated.outcome, DataMigrationOutcome::AlreadyCurrent);
        assert_eq!(
            fs::read(root.path().join(marker::MARKER_FILE_NAME)).unwrap(),
            marker_bytes
        );
    }
}

/// A current-marker guide journal interrupted after publishing its pending sibling resumes in place.
#[test]
fn current_guide_transaction_recovers_after_pending_publish_interruption() {
    let root = tempfile::tempdir().unwrap();
    let marker_bytes = marker::current_marker_bytes();
    fs::write(root.path().join(marker::MARKER_FILE_NAME), &marker_bytes)
        .unwrap();
    fs::write(root.path().join("dustterm-config.md"), OLD_GUIDE).unwrap();
    let guide_edit = super::super::configuration::plan_current_config_guide_edit(root.path())
        .unwrap()
        .unwrap();
    let operation_id = Uuid::new_v4().to_string();
    let operation_dir = journal::operation_directory(root.path(), &operation_id);
    journal::ensure_directory(root.path(), &operation_dir).unwrap();
    let journal_value = prepare_file_journal(
        root.path(),
        &operation_id,
        vec![
            guide_edit,
            FileEdit {
                relative_path: marker::MARKER_FILE_NAME.into(),
                before: Some(marker_bytes.clone()),
                after: marker_bytes.clone(),
            },
        ],
        None,
    )
    .unwrap();
    let mut unrelated_file = journal_value.clone();
    unrelated_file.files[0].relative_path = "settings.toml".to_owned();
    assert!(verify_marker_before(root.path(), &operation_dir, &unrelated_file).is_err());
    let mut missing_guide_before = journal_value.clone();
    missing_guide_before.files[0].before_sha256 = None;
    assert!(verify_marker_before(root.path(), &operation_dir, &missing_guide_before).is_err());
    journal::write_journal(root.path(), &journal_value, true).unwrap();
    let mut interrupted_journal = journal_value.clone();
    let interrupted = resume_journal_with_hook(root.path(), &mut interrupted_journal, |point| {
        if point == FaultPoint::AfterManagedPending(0) {
            Err(AppError::conflict("pending"))
        } else {
            Ok(())
        }
    });
    assert!(matches!(interrupted, Err(AppError::Conflict { .. })));

    let repository = FileDataMigrationRepository::new(root.path());
    let resumed = repository.migrate().unwrap();
    assert_eq!(resumed.outcome, DataMigrationOutcome::Resumed);
    assert_eq!(resumed.changed_file_count, 1);
    assert!(resumed.resumed);
    assert_eq!(
        fs::read(root.path().join("dustterm-config.md")).unwrap(),
        crate::configuration::managed_config_guide()
    );
    assert_eq!(
        fs::read(root.path().join(marker::MARKER_FILE_NAME)).unwrap(),
        marker_bytes
    );
}

#[test]
fn interrupted_file_tabs_contract_resumes_then_aggregates_with_both_backups() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("workspace")).unwrap();
    let before = serde_json::to_vec(&serde_json::json!({
        "version":3,"sidebarMachines":[],"terminalPanes":[],"activeTabId":"b","focusedPaneId":"",
        "terminalTabs":[
            {"kind":"workspaceFile","id":"a","title":"A","machineId":"host:server","target":{"kind":"ssh","hostId":"server"},"path":"/etc/a","access":"editable","source":"sftp"},
            {"kind":"workspaceFile","id":"b","title":"B","machineId":"host:server","target":{"kind":"ssh","hostId":"server"},"path":"/etc/b","access":"readonly","source":"composeYaml"}
        ]
    })).unwrap();
    fs::write(root.path().join("workspace/session.json"), &before).unwrap();
    let mut original_after: serde_json::Value = serde_json::from_slice(&before).unwrap();
    original_after["oldJournalEvidence"] = serde_json::json!({"keep":true});
    let after = serde_json::to_vec(&original_after).unwrap();
    let operation_id = Uuid::new_v4().to_string();
    journal::ensure_directory(
        root.path(),
        &journal::operation_directory(root.path(), &operation_id),
    )
    .unwrap();
    let mut previous = prepare_file_journal(
        root.path(),
        &operation_id,
        vec![
            FileEdit {
                relative_path: "workspace/session.json".into(),
                before: Some(before.clone()),
                after: after.clone(),
            },
            FileEdit {
                relative_path: marker::MARKER_FILE_NAME.into(),
                before: None,
                after: marker::file_tabs_marker_bytes(),
            },
        ],
        None,
    )
    .unwrap();
    journal::write_journal(root.path(), &previous, true).unwrap();
    assert!(
        resume_journal_with_hook(root.path(), &mut previous, |point| {
            if point == FaultPoint::AfterManagedPending(0) {
                Err(AppError::conflict("Test text 3 2"))
            } else {
                Ok(())
            }
        })
        .is_err()
    );
    assert_eq!(
        journal::inspect_journals(root.path())
            .unwrap()
            .target_migration_contract,
        Some(3)
    );
    let repository = FileDataMigrationRepository::new(root.path());
    let report = repository.migrate().unwrap();
    assert!(report.resumed);
    assert_eq!(report.backup_relative_paths.len(), 2);
    assert_eq!(
        fs::read(
            root.path()
                .join(&report.backup_relative_paths[0])
                .join("before/managed/workspace/session.json")
        )
        .unwrap(),
        before
    );
    assert_eq!(
        fs::read(
            root.path()
                .join(&report.backup_relative_paths[1])
                .join("before/managed/workspace/session.json")
        )
        .unwrap(),
        after
    );
    let current: serde_json::Value =
        serde_json::from_slice(&fs::read(root.path().join("workspace/session.json")).unwrap())
            .unwrap();
    assert_eq!(current["terminalTabs"].as_array().unwrap().len(), 1);
    assert_eq!(current["terminalTabs"][0]["id"], "b");
    assert_eq!(
        current["terminalTabs"][0]["state"]["sourceTabIds"],
        serde_json::json!(["a", "b"])
    );
    assert_eq!(current["oldJournalEvidence"]["keep"], true);
    assert_eq!(
        repository.inspect().unwrap().readiness,
        DataMigrationReadiness::Current
    );
    assert_eq!(
        repository.migrate().unwrap().outcome,
        DataMigrationOutcome::AlreadyCurrent
    );
}

#[test]
fn file_workspace_transaction_cas_conflict_preserves_external_bytes_and_journal() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir_all(root.path().join("workspace")).unwrap();
    let before =
        br#"{"version":3,"sidebarMachines":[],"terminalPanes":[],"terminalTabs":[]}"#.to_vec();
    fs::write(root.path().join("workspace/session.json"), &before).unwrap();
    let operation_id = Uuid::new_v4().to_string();
    journal::ensure_directory(
        root.path(),
        &journal::operation_directory(root.path(), &operation_id),
    )
    .unwrap();
    let active = prepare_file_journal(root.path(), &operation_id, vec![
        FileEdit { relative_path:"workspace/session.json".into(), before:Some(before), after:br#"{"version":3,"sidebarMachines":[],"terminalPanes":[],"terminalTabs":[],"planned":true}"#.to_vec() },
        FileEdit { relative_path:marker::MARKER_FILE_NAME.into(), before:None, after:marker::current_marker_bytes() },
    ], None).unwrap();
    journal::write_journal(root.path(), &active, true).unwrap();
    let third = b"third-party workspace bytes";
    fs::write(root.path().join("workspace/session.json"), third).unwrap();
    assert!(resume_journal(root.path(), active).is_err());
    assert_eq!(
        fs::read(root.path().join("workspace/session.json")).unwrap(),
        third
    );
    assert!(!root.path().join(marker::MARKER_FILE_NAME).exists());
    assert!(journal::read_active_journal(root.path()).unwrap().is_some());
}

fn previous_contract_transaction(root: &Path) -> MigrationJournal {
    fs::create_dir_all(root).unwrap();
    let before = b"schema_version = 1\n# before previous migration\n".to_vec();
    fs::write(root.join("settings.toml"), &before).unwrap();
    let operation_id = Uuid::new_v4().to_string();
    journal::ensure_directory(root, &journal::operation_directory(root, &operation_id))
        .unwrap();
    let journal_value = prepare_file_journal(
        root,
        &operation_id,
        vec![
            FileEdit {
                relative_path: "settings.toml".into(),
                before: Some(before),
                after: b"schema_version = 1\n# original contract one after\n".to_vec(),
            },
            FileEdit {
                relative_path: marker::MARKER_FILE_NAME.into(),
                before: None,
                after: marker::previous_marker_bytes(),
            },
        ],
        None,
    )
    .unwrap();
    journal::write_journal(root, &journal_value, true).unwrap();
    journal_value
}

#[test]
fn previous_pending_journal_resumes_then_upgrades_before_returning() {
    let root = tempfile::tempdir().unwrap();
    let mut previous = previous_contract_transaction(root.path());
    let interrupted = resume_journal_with_hook(root.path(), &mut previous, |point| {
        if point == FaultPoint::AfterManagedPending(0) {
            Err(AppError::conflict("Test text 4"))
        } else {
            Ok(())
        }
    });
    assert!(interrupted.is_err());
    let repository = FileDataMigrationRepository::new(root.path());
    let report = repository.migrate().unwrap();

    assert!(report.resumed);
    assert_eq!(report.outcome, DataMigrationOutcome::Resumed);
    assert_eq!(report.changed_file_count, 3);
    assert_eq!(report.backup_relative_paths.len(), 2);
    assert_eq!(
        report.backup_relative_path.as_ref(),
        report.backup_relative_paths.last()
    );
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        b"schema_version = 1\n# original contract one after\n",
    );
    let first_backup = root.path().join(&report.backup_relative_paths[0]);
    assert_eq!(
        fs::read(first_backup.join("before/managed/settings.toml")).unwrap(),
        b"schema_version = 1\n# before previous migration\n",
    );
    assert!(first_backup.join("committed.json").is_file());
    let second_backup = root.path().join(&report.backup_relative_paths[1]);
    assert_eq!(
        fs::read(second_backup.join("before/managed/.kerminal-format.toml"))
            .unwrap(),
        marker::previous_marker_bytes(),
    );
    assert!(matches!(
        marker::read_marker(root.path()).unwrap(),
        marker::MarkerRead::Current
    ));
    assert_eq!(
        repository.inspect().unwrap().readiness,
        DataMigrationReadiness::Current
    );
}

#[test]
fn previous_marker_upgrade_backs_up_exact_source_and_is_idempotent() {
    let root = tempfile::tempdir().unwrap();
    let original = b"# previous candidate\r\nmigration_contract = 1\r\ndata_format = 4\r\n";
    fs::write(root.path().join(marker::MARKER_FILE_NAME), original).unwrap();
    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().unwrap();
    assert_eq!(inspection.readiness, DataMigrationReadiness::Legacy);
    assert_eq!(inspection.migration_contract, Some(1));
    let report = repository.migrate().unwrap();
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
    assert_eq!(report.changed_file_count, 1);
    assert_eq!(report.backup_relative_paths.len(), 1);
    assert_eq!(
        fs::read(
            root.path()
                .join(&report.backup_relative_paths[0])
                .join("before/managed/.kerminal-format.toml")
        )
        .unwrap(),
        original,
    );
    let repeated = repository.migrate().unwrap();
    assert_eq!(repeated.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert!(repeated.backup_relative_paths.is_empty());
}

#[test]
fn completed_previous_journal_does_not_overwrite_later_user_edits() {
    let root = tempfile::tempdir().unwrap();
    let previous = previous_contract_transaction(root.path());
    resume_journal(root.path(), previous).unwrap();
    let user_value = b"schema_version = 1\n# user edited after contract one\n";
    fs::write(root.path().join("settings.toml"), user_value).unwrap();
    let repository = FileDataMigrationRepository::new(root.path());
    let report = repository
        .migrate()
        .unwrap();
    assert!(!report.resumed);
    assert_eq!(report.changed_file_count, 1);
    assert_eq!(report.backup_relative_paths.len(), 2);
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        user_value
    );
    assert_eq!(
        repository.inspect().unwrap().readiness,
        DataMigrationReadiness::Current
    );
}

#[test]
fn current_marker_with_invalid_transfer_recovery_is_quarantined_and_migrates() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join(marker::MARKER_FILE_NAME),
        marker::current_marker_bytes(),
    )
    .unwrap();
    fs::create_dir(root.path().join("data")).unwrap();
    let original = b"{\"schemaVersion\":999,\"records\":[]}";
    fs::write(root.path().join("data/transfer-recovery.json"), original).unwrap();
    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().unwrap();
    assert_eq!(inspection.readiness, DataMigrationReadiness::Current);
    assert!(inspection.blockers.is_empty());
    assert!(!inspection.issues.is_empty());
    assert!(!inspection.requires_recovery());
    let report = repository.migrate().unwrap();
    let summary = report.recovery_summary.unwrap();
    assert_eq!(summary.items.len(), 1);
    assert_eq!(
        summary.items[0].original_relative_path,
        "data/transfer-recovery.json"
    );
    let backup = root.path().join(&summary.items[0].backup_relative_path);
    assert_eq!(fs::read(backup).unwrap(), original);
    assert!(!root.path().join("data/transfer-recovery.json").exists());
    assert!(!root.path().join(journal::MIGRATION_DIRECTORY).exists());
}

#[test]
fn migration_report_backup_collection_is_backward_compatible() {
    let old = r#"{"outcome":"alreadyCurrent","changedFileCount":0,"resumed":false,"backupRelativePath":null}"#;
    let decoded: DataMigrationReport = serde_json::from_str(old).unwrap();
    assert!(decoded.backup_relative_paths.is_empty());
    let encoded = serde_json::to_value(decoded).unwrap();
    assert!(encoded.get("backupRelativePaths").is_none());
    let report = report(
        DataMigrationOutcome::Migrated,
        1,
        false,
        Some(".kerminal-migration/example".to_owned()),
    );
    let encoded = serde_json::to_value(report).unwrap();
    assert_eq!(encoded["backupRelativePath"], ".kerminal-migration/example");
    assert_eq!(
        encoded["backupRelativePaths"][0],
        ".kerminal-migration/example"
    );
}

#[test]
fn current_marker_with_committed_previous_active_journal_stays_current() {
    let root = tempfile::tempdir().unwrap();
    let previous = previous_contract_transaction(root.path());
    resume_journal(root.path(), previous.clone()).unwrap();
    fs::write(
        root.path().join(marker::MARKER_FILE_NAME),
        marker::current_marker_bytes(),
    )
    .unwrap();
    let repository = FileDataMigrationRepository::new(root.path());
    assert_eq!(
        repository.inspect().unwrap().readiness,
        DataMigrationReadiness::Current
    );
    assert_eq!(
        repository.migrate().unwrap().outcome,
        DataMigrationOutcome::AlreadyCurrent
    );
    assert_eq!(
        journal::read_active_journal(root.path())
            .unwrap()
            .unwrap()
            .operation_id,
        previous.operation_id
    );
}

#[test]
fn interrupted_second_contract_keeps_the_first_backup_in_the_recovery_report() {
    let root = tempfile::tempdir().unwrap();
    let mut previous = previous_contract_transaction(root.path());
    resume_journal(root.path(), previous.clone()).unwrap();
    previous.state = JournalState::Committed;
    journal::archive_committed_journal(root.path(), &previous).unwrap();
    let next_id = Uuid::new_v4().to_string();
    journal::ensure_directory(
        root.path(),
        &journal::operation_directory(root.path(), &next_id),
    )
    .unwrap();
    let mut next = prepare_file_journal(
        root.path(),
        &next_id,
        vec![FileEdit {
            relative_path: marker::MARKER_FILE_NAME.into(),
            before: Some(marker::previous_marker_bytes()),
            after: marker::current_marker_bytes(),
        }],
        None,
    )
    .unwrap();
    journal::replace_archived_journal(root.path(), &previous, &next).unwrap();
    let result = resume_journal_with_hook(root.path(), &mut next, |point| {
        if point == FaultPoint::AfterMarkerCommit {
            Err(AppError::conflict("Test text 5"))
        } else {
            Ok(())
        }
    });
    assert!(result.is_err());
    let report = FileDataMigrationRepository::new(root.path())
        .migrate()
        .unwrap();
    assert!(report.resumed);
    assert_eq!(report.changed_file_count, 1);
    assert_eq!(report.backup_relative_paths.len(), 2);
    assert!(
        report
            .backup_relative_paths
            .contains(&backup_relative_path(&previous.operation_id))
    );
    assert_eq!(
        report.backup_relative_path,
        Some(backup_relative_path(&next_id))
    );
}

#[test]
fn recovery_pending_sqlite_journal_skips_standalone_scan_and_resumes_after_wal_move() {
    let root = tempfile::tempdir().unwrap();
    create_uncheckpointed_wal_database(root.path());
    let operation_id = Uuid::new_v4().to_string();
    let operation_dir = journal::operation_directory(root.path(), &operation_id);
    journal::ensure_directory(root.path(), &operation_dir).unwrap();
    let prepared = sqlite::prepare(root.path(), &operation_dir).unwrap();
    let sqlite_entry = prepared.journal.unwrap();
    let journal_value = prepare_file_journal(
        root.path(),
        &operation_id,
        vec![FileEdit {
            relative_path: marker::MARKER_FILE_NAME.into(),
            before: None,
            after: marker::current_marker_bytes(),
        }],
        Some(sqlite_entry),
    )
    .unwrap();
    journal::write_journal(root.path(), &journal_value, true).unwrap();

    let raw_wal = operation_dir.join("sqlite/before/raw-sidecars/command.sqlite-wal");
    let root_wal = root.path().join("data/command.sqlite-wal");
    commit_staged_file(&root_wal, &raw_wal, CommitMode::MoveNoReplace)
        .unwrap();
    assert!(!root_wal.exists());
    assert!(raw_wal.exists());
    assert!(root.path().join("data/command.sqlite-shm").exists());

    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().unwrap();
    assert!(inspection.recovery_pending);
    assert!(inspection.blockers.is_empty());
    let report = repository.migrate().unwrap();
    assert!(report.recovery_summary.is_none());
    assert_eq!(
        marker::read_marker(root.path()).unwrap(),
        marker::MarkerRead::Current
    );
    assert!(!root_wal.exists());
    assert!(!root.path().join("data/command.sqlite-shm").exists());

    let connection = Connection::open_with_flags(
        root.path().join("data/command.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let version: u32 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    let command: String = connection
        .query_row(
            "SELECT command FROM command_history WHERE id='wal-only-row'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(version, 3);
    assert_eq!(command, "printf wal-marker");
}

#[test]
fn invalid_associated_edit_set_is_rejected_before_any_journal_or_file_write() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join(marker::MARKER_FILE_NAME),
        marker::previous_marker_bytes(),
    )
    .unwrap();
    fs::write(root.path().join("settings.toml"), b"schema_version = 1\n").unwrap();
    let original_settings = fs::read(root.path().join("settings.toml")).unwrap();
    let inspection_result = inspection::inspect_root(root.path(), None).unwrap();
    let plan = PlannerOutcome {
        edits: vec![
            FileEdit {
                relative_path: "settings.toml".into(),
                before: Some(b"external-change".to_vec()),
                after: b"schema_version = 1\n# migrated\n".to_vec(),
            },
            FileEdit {
                relative_path: "profiles/good.toml".into(),
                before: None,
                after: b"schema_version = 1\nid = \"good\"\n".to_vec(),
            },
        ],
        ..PlannerOutcome::default()
    };
    assert!(apply_new_transaction_with_plan(root.path(), inspection_result, plan, None).is_err());
    assert_eq!(
        fs::read(root.path().join("settings.toml")).unwrap(),
        original_settings
    );
    assert!(!root.path().join("profiles/good.toml").exists());
    assert!(!root.path().join(journal::MIGRATION_DIRECTORY).exists());
}

#[test]
fn guide_failure_after_publish_is_not_disguised_and_preserves_active_evidence() {
    let root = tempfile::tempdir().unwrap();
    let marker_bytes = marker::current_marker_bytes();
    fs::write(root.path().join(marker::MARKER_FILE_NAME), &marker_bytes).unwrap();
    fs::write(root.path().join("dustterm-config.md"), OLD_GUIDE).unwrap();
    let guide_edit = super::super::configuration::plan_current_config_guide_edit(root.path())
        .unwrap()
        .expect("frozen guide plan");
    let result = apply_current_guide_locked_inner_with_fault(root.path(), guide_edit, || {
        Err(AppError::infrastructure("injected post-publish failure"))
    });
    assert!(matches!(result, Err(GuideApplyError::Published(_))));
    let active = journal::read_active_journal(root.path())
        .unwrap()
        .expect("published guide journal must remain");
    assert_ne!(active.state, JournalState::Committed);
    assert!(journal::operation_directory(root.path(), &active.operation_id).is_dir());
    assert_eq!(
        fs::read(root.path().join("dustterm-config.md")).unwrap(),
        OLD_GUIDE.as_bytes()
    );
    assert_eq!(
        fs::read(root.path().join(marker::MARKER_FILE_NAME)).unwrap(),
        marker_bytes
    );
}

#[test]
fn planner_failure_defers_marker_and_retry_converges() {
    for stage in [
        "configuration",
        "workspace",
        "window_state",
        "operational_state",
    ] {
        let root = tempfile::tempdir().unwrap();
        let marker_path = root.path().join(marker::MARKER_FILE_NAME);
        fs::write(&marker_path, marker::previous_marker_bytes()).unwrap();
        let fault = |candidate: &'static str| {
            if candidate == stage {
                Some(AppError::infrastructure(
                    "injected critical planner failure",
                ))
            } else {
                None
            }
        };

        let first = apply_locked_with_planner_fault(root.path(), &None, &fault);
        assert!(first.is_err(), "{stage} should defer migration");
        assert_eq!(
            fs::read(&marker_path).unwrap(),
            marker::previous_marker_bytes(),
            "{stage} must not advance the marker"
        );
        assert!(
            journal::read_active_journal(root.path()).unwrap().is_none(),
            "{stage} must not publish a transaction"
        );

        let report = FileDataMigrationRepository::new(root.path())
            .migrate()
            .unwrap_or_else(|error| panic!("{stage} retry failed: {error:?}"));
        assert_eq!(report.outcome, DataMigrationOutcome::Migrated, "{stage}");
        assert_eq!(
            fs::read(&marker_path).unwrap(),
            marker::current_marker_bytes(),
            "{stage} retry should converge"
        );
    }
}
