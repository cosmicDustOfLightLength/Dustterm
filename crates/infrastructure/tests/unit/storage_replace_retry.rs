
use std::{cell::Cell, fs, io, path::PathBuf};

use windows_sys::Win32::Foundation::ERROR_UNABLE_TO_REMOVE_REPLACED;

use super::{AtomicCommitError, CommitMode, commit_staged_file_with_replace_retry_using};

struct Fixture {
    _root: tempfile::TempDir,
    staging: PathBuf,
    destination: PathBuf,
    pending: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("create isolated directory");
        let staging = root.path().join("session.json.tmp");
        let destination = root.path().join("session.json");
        let pending = b"{\"version\":3,\"candidate\":true}".to_vec();
        fs::write(&staging, &pending).expect("write staging");
        fs::write(&destination, b"{\"version\":3,\"candidate\":false}").expect("write target");
        Self {
            _root: root,
            staging,
            destination,
            pending,
        }
    }
}

fn replace_busy() -> AtomicCommitError {
    AtomicCommitError::CommitUnknown(io::Error::from_raw_os_error(
        ERROR_UNABLE_TO_REMOVE_REPLACED as i32,
    ))
}

fn assert_busy_unknown(result: Result<(), AtomicCommitError>) {
    let Err(AtomicCommitError::CommitUnknown(error)) = result else {
        panic!("expected the original commit-unknown result");
    };
    assert_eq!(
        error.raw_os_error(),
        Some(ERROR_UNABLE_TO_REMOVE_REPLACED as i32)
    );
}

#[test]
fn replace_1175_is_retried_once_after_revalidation() {
    let fixture = Fixture::new();
    let attempts = Cell::new(0);
    let waits = Cell::new(0);
    let revalidated = Cell::new(0);

    let result = commit_staged_file_with_replace_retry_using(
        &fixture.staging,
        &fixture.destination,
        CommitMode::ReplaceExisting,
        &fixture.pending,
        || {
            revalidated.set(revalidated.get() + 1);
            true
        },
        |_, _, _| {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                Err(replace_busy())
            } else {
                Ok(())
            }
        },
        || waits.set(waits.get() + 1),
    );

    assert!(result.is_ok());
    assert_eq!(attempts.get(), 2);
    assert_eq!(waits.get(), 1);
    assert_eq!(revalidated.get(), 1);
}

#[test]
fn repeated_1175_is_not_retried_again() {
    let fixture = Fixture::new();
    let attempts = Cell::new(0);
    let waits = Cell::new(0);

    let result = commit_staged_file_with_replace_retry_using(
        &fixture.staging,
        &fixture.destination,
        CommitMode::ReplaceExisting,
        &fixture.pending,
        || true,
        |_, _, _| {
            attempts.set(attempts.get() + 1);
            Err(replace_busy())
        },
        || waits.set(waits.get() + 1),
    );

    assert_busy_unknown(result);
    assert_eq!(attempts.get(), 2);
    assert_eq!(waits.get(), 1);
}

#[test]
fn rejected_revalidation_preserves_first_unknown() {
    let fixture = Fixture::new();
    let attempts = Cell::new(0);
    let revalidated = Cell::new(0);

    let result = commit_staged_file_with_replace_retry_using(
        &fixture.staging,
        &fixture.destination,
        CommitMode::ReplaceExisting,
        &fixture.pending,
        || {
            revalidated.set(revalidated.get() + 1);
            false
        },
        |_, _, _| {
            attempts.set(attempts.get() + 1);
            Err(replace_busy())
        },
        || {},
    );

    assert_busy_unknown(result);
    assert_eq!(attempts.get(), 1);
    assert_eq!(revalidated.get(), 1);
}

#[test]
fn second_not_committed_preserves_first_unknown() {
    let fixture = Fixture::new();
    let attempts = Cell::new(0);

    let result = commit_staged_file_with_replace_retry_using(
        &fixture.staging,
        &fixture.destination,
        CommitMode::ReplaceExisting,
        &fixture.pending,
        || true,
        |_, _, _| {
            attempts.set(attempts.get() + 1);
            if attempts.get() == 1 {
                Err(replace_busy())
            } else {
                Err(AtomicCommitError::NotCommitted(io::Error::other(
                    "second attempt failed before committing",
                )))
            }
        },
        || {},
    );

    assert_busy_unknown(result);
    assert_eq!(attempts.get(), 2);
}

#[test]
fn other_errors_and_modes_are_not_retried() {
    let fixture = Fixture::new();
    let attempts = Cell::new(0);
    let waits = Cell::new(0);
    let revalidated = Cell::new(0);

    let result = commit_staged_file_with_replace_retry_using(
        &fixture.staging,
        &fixture.destination,
        CommitMode::ReplaceExisting,
        &fixture.pending,
        || {
            revalidated.set(revalidated.get() + 1);
            true
        },
        |_, _, _| {
            attempts.set(attempts.get() + 1);
            Err(AtomicCommitError::CommitUnknown(
                io::Error::from_raw_os_error(5),
            ))
        },
        || waits.set(waits.get() + 1),
    );

    let Err(AtomicCommitError::CommitUnknown(error)) = result else {
        panic!("expected the original access-denied unknown");
    };
    assert_eq!(error.raw_os_error(), Some(5));
    assert_eq!(attempts.get(), 1);
    assert_eq!(waits.get(), 0);
    assert_eq!(revalidated.get(), 0);

    let attempts = Cell::new(0);
    let result = commit_staged_file_with_replace_retry_using(
        &fixture.staging,
        &fixture.destination,
        CommitMode::CreateNew,
        &fixture.pending,
        || panic!("create-new must not revalidate for a replace retry"),
        |_, _, _| {
            attempts.set(attempts.get() + 1);
            Err(replace_busy())
        },
        || panic!("create-new must not wait for a replace retry"),
    );

    assert_busy_unknown(result);
    assert_eq!(attempts.get(), 1);
}

#[test]
fn changed_staging_preserves_first_unknown() {
    let fixture = Fixture::new();
    let attempts = Cell::new(0);
    let revalidated = Cell::new(0);
    let staging = fixture.staging.clone();

    let result = commit_staged_file_with_replace_retry_using(
        &fixture.staging,
        &fixture.destination,
        CommitMode::ReplaceExisting,
        &fixture.pending,
        || {
            revalidated.set(revalidated.get() + 1);
            true
        },
        |_, _, _| {
            attempts.set(attempts.get() + 1);
            Err(replace_busy())
        },
        || {
            fs::write(&staging, b"tampered and much longer than expected")
                .expect("mutate staging during wait")
        },
    );

    assert_busy_unknown(result);
    assert_eq!(attempts.get(), 1);
    assert_eq!(revalidated.get(), 0);
}
