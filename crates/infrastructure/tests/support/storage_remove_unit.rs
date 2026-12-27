
use std::io;

use super::{AtomicCommitError, remove_file_with_parent_sync_using};

#[test]
fn missing_delete_target_is_not_committed() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("missing.toml");
    let sync_called = std::cell::Cell::new(false);

    let error = remove_file_with_parent_sync_using(&target, |_| {
        sync_called.set(true);
        Ok(())
    })
    .unwrap_err();

    assert!(matches!(error, AtomicCommitError::NotCommitted(_)));
    assert!(!sync_called.get());
}

#[test]
fn parent_sync_failure_after_unlink_is_commit_unknown() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("host.toml");
    std::fs::write(&target, "schema_version = 2\n").unwrap();

    let error = remove_file_with_parent_sync_using(&target, |_| {
        Err(io::Error::other("synthetic sync failure"))
    })
    .unwrap_err();

    assert!(matches!(error, AtomicCommitError::CommitUnknown(_)));
    assert!(!target.exists());
}
