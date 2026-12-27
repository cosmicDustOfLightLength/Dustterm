
use std::{fs, io, path::Path};

use dustterm_application::AppError;
use uuid::Uuid;

use super::*;

fn valid_journal() -> MigrationJournal {
    let settings = FileEdit {
        relative_path: "settings.toml".into(),
        before: None,
        after: b"theme = \"dark\"\n".to_vec(),
    };
    let marker_edit = FileEdit {
        relative_path: marker::MARKER_FILE_NAME.into(),
        before: None,
        after: marker::current_marker_bytes(),
    };
    MigrationJournal {
        schema_version: JOURNAL_SCHEMA,
        operation_id: Uuid::new_v4().to_string(),
        state: JournalState::Prepared,
        files: vec![file_entry(&settings), file_entry(&marker_edit)],
        sqlite: None,
    }
}

fn temporary_names(directory: &Path) -> Vec<String> {
    fs::read_dir(directory)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".active-") && name.ends_with(".tmp"))
        .collect()
}

#[test]
fn not_committed_removes_only_owned_active_stage() {
    let root = tempfile::tempdir().unwrap();
    let journal = valid_journal();
    let migration_root = root.path().join(MIGRATION_DIRECTORY);
    ensure_directory(root.path(), &migration_root).unwrap();
    let unrelated_stage = migration_root.join(".active-preserve.tmp");
    fs::write(&unrelated_stage, b"another writer evidence").unwrap();

    let result = write_journal_with_commit(root.path(), &journal, true, |_, _, _| {
        Err(AtomicCommitError::NotCommitted(io::Error::other(
            "injected",
        )))
    });

    assert!(matches!(result, Err(AppError::Infrastructure { .. })));
    assert_eq!(
        temporary_names(&migration_root),
        vec![String::from(".active-preserve.tmp")]
    );
    assert_eq!(
        fs::read(unrelated_stage).unwrap(),
        b"another writer evidence"
    );
}

#[test]
fn unknown_without_matching_readback_preserves_active_stage() {
    let root = tempfile::tempdir().unwrap();
    let journal = valid_journal();

    let result = write_journal_with_commit(root.path(), &journal, true, |_, _, _| {
        Err(AtomicCommitError::CommitUnknown(io::Error::other(
            "injected",
        )))
    });

    assert!(matches!(result, Err(AppError::OutcomeUnknown { .. })));
    let names = temporary_names(&root.path().join(MIGRATION_DIRECTORY));
    assert_eq!(names.len(), 1);
    assert!(
        fs::read(root.path().join(MIGRATION_DIRECTORY).join(&names[0]))
            .unwrap()
            .starts_with(b"{\"schema_version\":1")
    );
}

#[test]
fn unknown_with_matching_readback_is_confirmed_committed() {
    let root = tempfile::tempdir().unwrap();
    let journal = valid_journal();

    let result = write_journal_with_commit(root.path(), &journal, true, |stage, target, _| {
        fs::rename(stage, target).map_err(AtomicCommitError::NotCommitted)?;
        Err(AtomicCommitError::CommitUnknown(io::Error::other(
            "injected",
        )))
    });

    assert!(result.is_ok());
    assert!(temporary_names(&root.path().join(MIGRATION_DIRECTORY)).is_empty());
    let actual = read_active_journal(root.path())
        .unwrap()
        .unwrap();
    assert!(same_journal(&actual, &journal));
}

#[test]
fn malformed_active_and_missing_operation_are_root_protected() {
    let root = tempfile::tempdir().unwrap();
    let migration_root = root.path().join(MIGRATION_DIRECTORY);
    ensure_directory(root.path(), &migration_root).unwrap();
    fs::create_dir(migration_root.join(ACTIVE_JOURNAL)).unwrap();
    let scan = inspect_journals(root.path()).unwrap();
    assert!(scan.has_root_protected());
    assert!(scan.quarantine_plans.is_empty());
    assert!(migration_root.join(ACTIVE_JOURNAL).is_dir());

    fs::remove_dir(migration_root.join(ACTIVE_JOURNAL)).unwrap();
    let journal = valid_journal();
    let bytes = serde_json::to_vec(&journal).unwrap();
    fs::write(migration_root.join(ACTIVE_JOURNAL), &bytes).unwrap();
    let scan = inspect_journals(root.path()).unwrap();
    assert!(scan.has_root_protected());
    assert!(scan.quarantine_plans.is_empty());
    assert_eq!(
        fs::read(migration_root.join(ACTIVE_JOURNAL)).unwrap(),
        bytes
    );
}

#[test]
fn current_root_with_unfinished_previous_contract_active_is_root_protected() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join(marker::MARKER_FILE_NAME),
        marker::current_marker_bytes(),
    )
    .unwrap();
    let mut journal = valid_journal();
    journal.files.last_mut().expect("marker entry").after_sha256 =
        sha256(&marker::previous_marker_bytes());
    assert!(validate_journal(&journal));
    ensure_directory(
        root.path(),
        &operation_directory(root.path(), &journal.operation_id),
    )
    .unwrap();
    let bytes = serde_json::to_vec(&journal).unwrap();
    fs::write(
        root.path().join(MIGRATION_DIRECTORY).join(ACTIVE_JOURNAL),
        &bytes,
    )
    .unwrap();
    let scan = inspect_active_journals(root.path()).expect("current journal scan");
    assert!(scan.has_root_protected());
    assert!(scan.quarantine_plans.is_empty());
    assert_eq!(
        fs::read(root.path().join(MIGRATION_DIRECTORY).join(ACTIVE_JOURNAL)).unwrap(),
        bytes
    );
}

#[test]
fn current_root_with_unverifiable_same_value_active_target_is_root_protected() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join(marker::MARKER_FILE_NAME),
        marker::current_marker_bytes(),
    )
    .unwrap();
    let mut journal = valid_journal();
    let unknown = sha256(b"unverifiable same-value marker");
    let marker_entry = journal.files.last_mut().expect("marker entry");
    marker_entry.before_sha256 = Some(unknown.clone());
    marker_entry.after_sha256 = unknown;
    assert!(validate_journal(&journal));
    ensure_directory(
        root.path(),
        &operation_directory(root.path(), &journal.operation_id),
    )
    .unwrap();
    let bytes = serde_json::to_vec(&journal).unwrap();
    fs::write(
        root.path().join(MIGRATION_DIRECTORY).join(ACTIVE_JOURNAL),
        &bytes,
    )
    .unwrap();
    let scan = inspect_active_journals(root.path()).expect("current journal scan");
    assert!(scan.has_root_protected());
    assert!(scan.quarantine_plans.is_empty());
    assert_eq!(
        fs::read(root.path().join(MIGRATION_DIRECTORY).join(ACTIVE_JOURNAL)).unwrap(),
        bytes
    );
}

#[test]
fn previous_marker_digest_is_accepted_only_as_the_original_contract() {
    let mut journal = valid_journal();
    let marker = journal.files.last_mut().unwrap();
    marker.after_sha256 = sha256(&marker::earliest_marker_bytes());
    assert!(validate_journal(&journal));
    journal
        .files
        .last_mut()
        .unwrap()
        .before_sha256 = Some(sha256(b"old"));
    assert!(!validate_journal(&journal));
    journal
        .files
        .last_mut()
        .unwrap()
        .before_sha256 = None;
    journal
        .files
        .last_mut()
        .unwrap()
        .after_sha256 = sha256(b"data_format = 4\nmigration_contract = 999\n");
    assert!(!validate_journal(&journal));
}

#[test]
fn archived_committed_operations_are_not_mistaken_for_orphans() {
    let root = tempfile::tempdir().unwrap();
    let mut previous = valid_journal();
    previous.state = JournalState::Committed;
    ensure_directory(
        root.path(),
        &operation_directory(root.path(), &previous.operation_id),
    )
    .unwrap();
    write_journal(root.path(), &previous, true).unwrap();
    archive_committed_journal(root.path(), &previous).unwrap();
    let next = valid_journal();
    ensure_directory(
        root.path(),
        &operation_directory(root.path(), &next.operation_id),
    )
    .unwrap();
    replace_archived_journal(root.path(), &previous, &next).unwrap();

    let scan = inspect_journals(root.path()).unwrap();
    assert!(scan.blockers.is_empty());
    assert!(scan.recovery_pending);
    let receipt = operation_directory(root.path(), &previous.operation_id).join(COMMITTED_RECEIPT);
    fs::write(&receipt, b"{}").unwrap();
    let scan = inspect_journals(root.path()).unwrap();
    assert!(scan.blockers.is_empty());
    assert!(scan.quarantine_plans.is_empty());
    assert_eq!(fs::read(receipt).unwrap(), b"{}");
}

#[test]
fn crlf_current_marker_same_value_sentinel_is_valid_journal() {
    let mut journal = valid_journal();
    let crlf_marker = b"data_format = 4\r\nmigration_contract = 5\r\n";
    let marker = journal.files.last_mut().unwrap();
    marker.before_sha256 = Some(sha256(crlf_marker));
    marker.after_sha256 = sha256(crlf_marker);
    assert!(validate_journal(&journal));
    let mut upgrade = journal.clone();
    upgrade
        .files
        .last_mut()
        .unwrap()
        .before_sha256 = None;
    assert!(!validate_journal(&upgrade));
}

#[test]
fn legacy_forward_source_must_be_a_noop_cas_entry() {
    let mut journal = valid_journal();
    journal.files.insert(
        0,
        FileJournalEntry {
            relative_path: "data/port-forwards/sessions.json".to_owned(),
            before_sha256: Some(sha256(b"old summary")),
            after_sha256: sha256(b"old summary"),
        },
    );
    assert!(validate_journal(&journal));
    journal.files[0].after_sha256 = sha256(b"rewritten summary");
    assert!(!validate_journal(&journal));
}

#[cfg(unix)]
#[test]
fn trusted_root_allows_links_above_it_but_rejects_links_inside_and_paths_outside() {
    use std::os::unix::fs::symlink;

    let container = tempfile::tempdir().unwrap();
    let real = container.path().join("real");
    fs::create_dir_all(real.join("root")).unwrap();
    let linked = container.path().join("linked");
    symlink(&real, &linked).unwrap();
    let root = linked.join("root");

    let file = root.join("staged").join("value.bin");
    write_new_file(&root, &file, b"migrated").unwrap();
    assert_eq!(
        fs::read(real.join("root/staged/value.bin")).unwrap(),
        b"migrated"
    );

    let outside = container.path().join("outside");
    fs::create_dir(&outside).unwrap();
    let escape = real.join("root").join("escape");
    symlink(&outside, &escape).unwrap();
    assert!(write_new_file(&root, &escape.join("value.bin"), b"escaped").is_err());
    assert!(!outside.join("value.bin").exists());

    assert!(write_new_file(&root, &outside.join("value.bin"), b"outside").is_err());
    assert!(!outside.join("value.bin").exists());
}
