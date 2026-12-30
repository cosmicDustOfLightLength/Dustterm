use std::{io, time::Duration};

use super::{AtomicCommitError, classify_replace_failure, replace_when_free};

/// "The replaced file could not be deleted": another program has it open.
const BUSY: i32 = 1175;

fn run(results: &[Option<i32>]) -> (io::Result<()>, usize, Duration) {
    let mut calls = 0;
    let mut waited = Duration::ZERO;
    let result = replace_when_free(
        || {
            let code = results[calls.min(results.len() - 1)];
            calls += 1;
            code.map_or(Ok(()), |code| Err(io::Error::from_raw_os_error(code)))
        },
        |pause| waited += pause,
    );
    (result, calls, waited)
}

#[test]
fn a_file_that_is_busy_for_a_moment_is_replaced_after_all() {
    let (result, calls, waited) = run(&[Some(BUSY), Some(32), Some(5), None]);
    assert!(result.is_ok());
    assert_eq!(calls, 4);
    assert_eq!(waited, Duration::from_millis(170));
}

#[test]
fn a_file_that_stays_busy_is_given_up_and_was_not_saved() {
    let (result, calls, waited) = run(&[Some(BUSY)]);
    let error = result.unwrap_err();
    assert_eq!(error.raw_os_error(), Some(BUSY));
    assert_eq!(calls, 7);
    assert_eq!(waited, Duration::from_millis(1500));
    assert!(matches!(
        classify_replace_failure(error),
        AtomicCommitError::NotCommitted(_)
    ));
}

#[test]
fn another_error_is_not_tried_again() {
    let (result, calls, _) = run(&[Some(1176)]);
    let error = result.unwrap_err();
    assert_eq!(calls, 1);
    assert_eq!(
        matches!(
            classify_replace_failure(error),
            AtomicCommitError::CommitUnknown(_)
        ),
        cfg!(windows)
    );
}
