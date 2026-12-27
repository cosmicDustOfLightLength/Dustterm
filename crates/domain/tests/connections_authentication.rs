
use std::path::Path;

use dustterm_domain::connections::{
    SshAuthentication, is_valid_private_key_path,
    is_valid_private_key_path_str,
};

#[test]
fn no_auth_debug_is_distinct_and_does_not_leak_credentials() {
    assert_eq!(format!("{:?}", SshAuthentication::NoAuth), "NoAuth");
    assert_eq!(format!("{:?}", SshAuthentication::Agent), "Agent");
    let password = SshAuthentication::Password {
        secret: dustterm_domain::connections::CredentialRef::new(
            "credential:kerminal:ssh:host-1:target:password:v1",
        )
        .expect("valid credential reference"),
    };
    assert_eq!(format!("{password:?}"), "Password([redacted])");
}

#[test]
fn private_key_path_structure_validation_rejects_blank_and_control_characters() {
    assert!(is_valid_private_key_path_str(
        "/home/tester/.ssh/id_ed25519"
    ));
    assert!(is_valid_private_key_path_str("id_ed25519"));
    assert!(!is_valid_private_key_path_str(""));
    assert!(!is_valid_private_key_path_str("   "));
    assert!(!is_valid_private_key_path_str("/tmp/key\nvalue"));
    assert!(!is_valid_private_key_path_str("/tmp/\u{0007}key"));
    assert!(is_valid_private_key_path(Path::new("/tmp/key")));
    assert!(!is_valid_private_key_path(Path::new("   ")));
}

