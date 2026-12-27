
use dustterm_application::PublicErrorCode;

use super::{SftpError, map_sftp_error};

#[test]
fn sftp_limit_failure_keeps_a_specific_safe_reason() {
    let error = map_sftp_error(SftpError::Limited("private-host/private-file".into()));

    assert_eq!(error.public_code(), PublicErrorCode::Infrastructure);
    assert_eq!(error.public_message(), "The SFTP resource quota is too low or the request exceeds a limit");
    assert!(!error.public_message().contains("private-host"));
    assert!(!error.public_message().contains("private-file"));
}
