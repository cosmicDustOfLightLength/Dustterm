
use dustterm_application::{AppError, AuthenticationFailureDetail, AuthenticationFailureReason};

use crate::features::connections::panel::localized_error;

#[test]
fn ssh_key_errors_explain_recovery_without_exposing_source() {
    let cause = || std::io::Error::other("fixture-secret-path");
    let unreadable = localized_error(&AppError::infrastructure_with_source(
        "SSH private-key file could not be read",
        cause(),
    ));
    let invalid = localized_error(&AppError::infrastructure_with_source(
        "SSH private key could not be decoded",
        cause(),
    ));
    let refused = localized_error(&AppError::authentication_failed());

    assert!(unreadable.contains("readable"));
    assert!(invalid.contains("passphrase"));
    assert!(refused.contains("username and credentials"));
    assert!(!unreadable.contains("fixture-secret-path"));
    assert!(!invalid.contains("fixture-secret-path"));
}

#[test]
fn no_auth_and_partial_success_errors_explain_server_methods_without_credential_blame() {
    let rejected = localized_error(&AppError::authentication_failed_with_detail(
        AuthenticationFailureDetail::new(
            AuthenticationFailureReason::NoAuthRejected,
            vec!["publickey".to_owned()],
        ),
    ));
    assert!(rejected.contains("publickey"));
    assert!(!rejected.contains("username and credentials"));

    let empty_methods = localized_error(&AppError::authentication_failed_with_detail(
        AuthenticationFailureDetail::new(AuthenticationFailureReason::NoAuthRejected, Vec::new()),
    ));
    assert!(!empty_methods.contains("support any"));

    let partial = localized_error(&AppError::authentication_failed_with_detail(
        AuthenticationFailureDetail::new(
            AuthenticationFailureReason::AdditionalAuthenticationRequired,
            vec!["password".to_owned()],
        ),
    ));
    assert!(partial.contains("additional authentication"));
    assert!(!partial.contains("Check the username and credentials"));
}

