
use std::{ffi::OsString, path::PathBuf};

use super::{parse_root_argument, run_from_args, run_validation};

#[test]
fn validator_command_preserves_a_root_path_with_spaces() {
    let root = PathBuf::from(r"C:\Users\Name With Spaces\.dustterm-dev");
    let parsed = parse_root_argument([
        OsString::from("--validate-config"),
        root.clone().into_os_string(),
    ]);

    assert_eq!(parsed, Some(Ok(root)));
}

#[test]
fn validator_command_ignores_other_first_arguments() {
    let parsed = parse_root_argument([OsString::from("--right-rail-acceptance")]);

    assert_eq!(parsed, None);
}

#[test]
fn validator_command_rejects_missing_empty_and_extra_arguments() {
    for arguments in [
        vec![OsString::from("--validate-config")],
        vec![OsString::from("--validate-config"), OsString::new()],
        vec![
            OsString::from("--validate-config"),
            OsString::from("config root"),
            OsString::from("unexpected"),
        ],
    ] {
        assert_eq!(parse_root_argument(arguments), Some(Err(())));
    }
}

#[test]
fn validator_command_returns_usage_error_for_missing_root() {
    let exit_code = run_from_args([OsString::from("--validate-config")]);

    assert_eq!(exit_code, Some(2));
}

#[test]
fn validator_command_returns_success_without_creating_a_missing_root() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("root with spaces");
    let arguments = [
        OsString::from("--validate-config"),
        root.clone().into_os_string(),
    ];

    let exit_code = run_from_args(arguments);

    assert_eq!(exit_code, Some(0));
    assert!(!root.exists());
}

#[test]
fn validator_command_returns_invalid_status_without_rewriting_the_document() {
    let parent = tempfile::tempdir().unwrap();
    let root = parent.path().join("invalid config");
    std::fs::create_dir(&root).unwrap();
    let settings = root.join("settings.toml");
    let source = b"schema_version = 99\n";
    std::fs::write(&settings, source).unwrap();
    let arguments = [OsString::from("--validate-config"), root.into_os_string()];

    let exit_code = run_from_args(arguments);

    assert_eq!(exit_code, Some(1));
    assert_eq!(std::fs::read(settings).unwrap(), source);
}

#[test]
fn validator_accepts_hosts_left_by_the_original_extensions() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join(".gitignore"), "secrets/vault-key.toml\n")
        .unwrap();
    let hosts = root.path().join("hosts");
    std::fs::create_dir(&hosts).unwrap();
    let path = hosts.join("validation-host.toml");
    let raw = "schema_version = 3\nid = \"validation-host\"\nprotocol = \"example-host\"\nprovider_id = \"example.plugin\"\nname = \"Validation\"\nsort_order = 0\nconfiguration_version = 1\ncreated_at = \"2026-01-01T00:00:00Z\"\nupdated_at = \"2026-01-01T00:00:00Z\"\n\n[configuration]\naddress = \"\"\n";
    std::fs::write(&path, raw).unwrap();
    assert_eq!(run_validation(root.path()), 0);
    assert_eq!(std::fs::read_to_string(path).unwrap(), raw);
}
