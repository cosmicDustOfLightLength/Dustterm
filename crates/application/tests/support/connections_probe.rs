
use super::*;
use crate::connections::credentials::SecretValue;
use std::path::PathBuf;

fn ssh_draft(mode: HostAuthenticationMode) -> HostDraft {
    HostDraft {
        icon: None,
        id: None,
        group_id: None,
        name: "probe test".to_owned(),
        note: None,
        protocol: RemoteProtocol::Ssh,
        endpoint: HostEndpoint {
            host: "example.invalid".to_owned(),
            port: 22,
            username: "user".to_owned(),
        },
        authentication: match mode {
            HostAuthenticationMode::Agent => Some(SshAuthentication::Agent),
            HostAuthenticationMode::Password => None,
            HostAuthenticationMode::PrivateKey => Some(SshAuthentication::PrivateKey {
                path: Some(PathBuf::from("C:/keys/id_ed25519")),
                secret: None,
                passphrase: None,
            }),
            HostAuthenticationMode::NoAuth => Some(SshAuthentication::NoAuth),
        },
        authentication_mode: mode,
        serial: None,
        tags: Vec::new(),
        sort_order: 0,
        alive_check: None,
        connect_timeout_ms: 30_000,
        keepalive_interval_ms: Some(60_000),
        terminal_options: Default::default(),
        sftp_options: Default::default(),
    }
}

#[test]
fn probe_plan_supports_no_auth_and_rejects_secret_slots() {
    let built = build_probe_target(request(
        ssh_draft(HostAuthenticationMode::NoAuth),
        Vec::new(),
    ))
    .expect("explicit no-auth probe is valid without credential changes");
    assert_eq!(
        built.profile.authentication,
        Some(SshAuthentication::NoAuth)
    );

    assert!(
        build_probe_target(request(
            ssh_draft(HostAuthenticationMode::Password),
            Vec::new(),
        ))
        .is_err(),
        "ordinary password still requires a secret"
    );
    for change in [
        HostCredentialChange::Replace {
            slot: HostCredentialSlot::TargetPassword,
            secret: SecretValue::new("should-not-apply".to_owned()),
        },
        HostCredentialChange::Clear {
            slot: HostCredentialSlot::TargetPassword,
        },
        HostCredentialChange::Clear {
            slot: HostCredentialSlot::TargetPrivateKey,
        },
    ] {
        assert!(
            build_probe_target(request(
                ssh_draft(HostAuthenticationMode::NoAuth),
                vec![change],
            ))
            .is_err(),
            "no-auth must reject target secret slots"
        );
    }
}

fn request(draft: HostDraft, changes: Vec<HostCredentialChange>) -> ConnectionProbeRequest {
    ConnectionProbeRequest {
        draft,
        credential_changes: changes,
        timeout: Duration::from_secs(10),
    }
}

#[test]
fn probe_plan_uses_ephemeral_reference_for_new_password() {
    let built = build_probe_target(request(
        ssh_draft(HostAuthenticationMode::Password),
        vec![HostCredentialChange::Replace {
            slot: HostCredentialSlot::TargetPassword,
            secret: SecretValue::new("test secret".to_owned()),
        }],
    ))
    .expect("valid SSH probe draft");

    let SshAuthentication::Password { secret } = built
        .profile
        .authentication
        .as_ref()
        .expect("password auth")
    else {
        panic!("password mode must remain password auth");
    };
    assert_eq!(built.transient_credentials.len(), 1);
    assert_eq!(secret, &built.transient_credentials[0].reference);
    let ProbeCredentialMaterial::Password(value) = &built.transient_credentials[0].material else {
        panic!("target password must keep password material");
    };
    assert_eq!(value.as_str(), "test secret");
    assert!(!format!("{:?}", built.transient_credentials[0]).contains("test secret"));
}

#[test]
fn ssh_probe_plan_preserves_host_security_options() {
    let mut draft = ssh_draft(HostAuthenticationMode::Agent);
    draft.terminal_options.forward_agent = true;
    draft.terminal_options.host_key_policy = dustterm_domain::connections::SshHostKeyPolicy::Strict;
    let built = build_probe_target(request(draft, Vec::new())).unwrap();
    assert!(built.profile.forward_agent);
    assert_eq!(
        built.profile.host_key_policy,
        dustterm_domain::connections::SshHostKeyPolicy::Strict
    );
}

#[test]
fn sftp_probe_plan_carries_normalized_start_directory_and_root_default() {
    let mut draft = ssh_draft(HostAuthenticationMode::Agent);
    draft.protocol = RemoteProtocol::Sftp;
    draft.sftp_options.remote_start_directory = Some("/srv//workspace/./project".to_owned());
    let configured = build_probe_target(request(draft, Vec::new())).expect("valid SFTP path");
    assert_eq!(
        configured
            .sftp_remote_start_directory
            .as_ref()
            .map(|path| path.as_str()),
        Some("/srv/workspace/project")
    );

    let mut draft = ssh_draft(HostAuthenticationMode::Agent);
    draft.protocol = RemoteProtocol::Sftp;
    let defaulted = build_probe_target(request(draft, Vec::new())).expect("root directory");
    assert_eq!(
        defaulted
            .sftp_remote_start_directory
            .as_ref()
            .map(|path| path.as_str()),
        Some("/")
    );
}

#[test]
fn ssh_probe_plan_records_optional_sftp_check_and_directory() {
    let mut draft = ssh_draft(HostAuthenticationMode::Agent);
    draft.sftp_options.remote_start_directory = Some("/srv/files".to_owned());
    let enabled = build_probe_target(request(draft.clone(), Vec::new())).expect("SSH draft");
    assert!(enabled.check_optional_sftp);
    assert_eq!(
        enabled
            .sftp_remote_start_directory
            .as_ref()
            .map(|path| path.as_str()),
        Some("/srv/files")
    );

    draft.sftp_options.enabled = false;
    let disabled = build_probe_target(request(draft, Vec::new())).expect("SSH draft");
    assert!(!disabled.check_optional_sftp);
    assert!(disabled.sftp_remote_start_directory.is_none());
}

#[test]
fn serial_probe_input_issues_identify_the_invalid_field() {
    let mut draft = ssh_draft(HostAuthenticationMode::Agent);
    draft.protocol = RemoteProtocol::Serial;
    draft.serial = Some(SerialSessionTarget::new(PathBuf::new()));
    assert_eq!(
        serial_probe_input_issue(&draft),
        Some((ProbeField::SerialDevice, "The serial device path cannot be empty"))
    );

    let mut serial = SerialSessionTarget::new(PathBuf::from("/dev/ttyUSB0"));
    serial.baud_rate = 0;
    draft.serial = Some(serial);
    assert_eq!(
        serial_probe_input_issue(&draft),
        Some((ProbeField::SerialBaud, "The serial baud rate must be greater than zero"))
    );
}

#[test]
fn sftp_probe_plan_rejects_relative_and_parent_start_directories() {
    for path in ["relative/path", "/srv/../etc"] {
        let mut draft = ssh_draft(HostAuthenticationMode::Agent);
        draft.protocol = RemoteProtocol::Sftp;
        draft.sftp_options.remote_start_directory = Some(path.to_owned());
        assert!(
            build_probe_target(request(draft, Vec::new())).is_err(),
            "{path}"
        );
    }
}

#[test]
fn probe_plan_rejects_wrong_protocol_credential_slot_and_missing_password() {
    let telnet_draft = HostDraft {
        protocol: RemoteProtocol::Telnet,
        endpoint: HostEndpoint {
            host: "example.invalid".to_owned(),
            port: 23,
            username: String::new(),
        },
        authentication: None,
        serial: None,
        ..ssh_draft(HostAuthenticationMode::Agent)
    };
    assert!(
        build_probe_target(request(
            telnet_draft,
            vec![HostCredentialChange::Clear {
                slot: HostCredentialSlot::TargetPassword,
            }],
        ))
        .is_err()
    );

    assert!(
        build_probe_target(request(
            ssh_draft(HostAuthenticationMode::Password),
            vec![HostCredentialChange::Clear {
                slot: HostCredentialSlot::TargetPassword,
            }],
        ))
        .is_err()
    );
}

#[test]
fn duplicate_credential_slot_is_rejected_before_probe() {
    let changes = vec![
        HostCredentialChange::Clear {
            slot: HostCredentialSlot::TargetPassword,
        },
        HostCredentialChange::Clear {
            slot: HostCredentialSlot::TargetPassword,
        },
    ];
    assert!(
        build_probe_target(request(
            ssh_draft(HostAuthenticationMode::Password),
            changes,
        ))
        .is_err()
    );
}
