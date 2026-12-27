
use std::{error::Error, io};

use dustterm_application::{AppError, PublicErrorCode};

#[test]
fn infrastructure_error_retains_source_without_displaying_it() {
    let error = AppError::infrastructure_with_source(
        "Test text",
        io::Error::other("secret=/private/path/token"),
    );

    assert_eq!(error.public_code(), PublicErrorCode::Infrastructure);
    assert_eq!(error.to_string(), "Test text");
    assert!(!format!("{error:?}").contains("/private/path/token"));
    assert!(error.source().is_some());
}

#[test]
fn corrupt_configuration_message_does_not_claim_recovery_state() {
    let error = AppError::configuration_corrupt("settings");

    assert_eq!(error.public_code(), PublicErrorCode::ConfigurationCorrupt);
    assert_eq!(error.public_message(), "The configuration file is damaged and needs recovery");
}

#[test]
fn unknown_commit_result_has_stable_code_and_retains_source() {
    let error = AppError::outcome_unknown_with_source(
        "Test text 2",
        io::Error::other("private staging detail"),
    );

    assert_eq!(error.public_code(), PublicErrorCode::OutcomeUnknown);
    assert_eq!(error.public_code().as_str(), "outcome_unknown");
    assert_eq!(error.to_string(), "Test text 2");
    assert!(error.source().is_some());
    assert!(!format!("{error:?}").contains("private staging detail"));
}

#[test]
fn retryable_remote_disconnect_is_typed_and_redacted() {
    let error = AppError::retryable_remote_disconnect(io::Error::other("private socket detail"));

    assert!(error.is_retryable_remote_disconnect());
    assert_eq!(error.public_code(), PublicErrorCode::Infrastructure);
    assert_eq!(error.to_string(), "The remote terminal connection was interrupted; you can retry");
    assert!(!format!("{error:?}").contains("private socket detail"));
    assert!(
        error
            .source()
            .and_then(|source| source.downcast_ref::<io::Error>())
            .is_some()
    );
}

#[test]
fn unrelated_or_wrapped_errors_are_not_retryable_disconnects() {
    let errors = [
        AppError::infrastructure("Test text 3"),
        AppError::cancelled("user cancelled"),
        AppError::timeout("Connect timeout"),
        AppError::authentication_failed(),
        AppError::remote_exit(Some(7)),
        AppError::retryable_remote_disconnect(io::Error::other("source"))
            .with_source(io::Error::other("wrapped")),
    ];

    assert!(
        errors
            .iter()
            .all(|error| !error.is_retryable_remote_disconnect())
    );
}
