
use super::super::form_render::{
    endpoint_port_column_min_width_px, network_field_widths_px, protocol_options,
};
use super::{
    HostCredentialChange, HostCredentialSlot, HostEditorField, HostEditorSection,
    HostEditorValidationIssue, append_secret_credential_change, default_authentication,
    has_unsaved_protocol_draft, initial_host_editor_protocol, optional_option_text,
    parse_option_number, private_key_file_source_selected,
    serial_data_bits_options, serial_flow_options,
    serial_parity_options, serial_stop_bits_options,
    should_clear_saved_private_key_for_file_source,
};
use dustterm_application::{
    AppError,
    connections::management::{HostAuthenticationMode, HostSftpOptions},
};
use dustterm_domain::connections::{
    RemoteProtocol,
};
use dustterm_domain::sessions::{SerialDataBits, SerialFlowControl, SerialParity, SerialStopBits};
use zeroize::Zeroizing;

#[test]
fn protocol_options_keep_their_order() {
    let options = protocol_options();
    assert_eq!(
        options
            .iter()
            .map(|(protocol, label)| (*protocol, *label))
            .collect::<Vec<_>>(),
        vec![
            (Some(RemoteProtocol::Ssh), "SSH"),
            (Some(RemoteProtocol::Sftp), "SFTP"),
            (None, "Local host"),
            (Some(RemoteProtocol::Telnet), "Telnet"),
            (Some(RemoteProtocol::Serial), "Serial port"),
        ]
    );
}

#[test]
fn hidden_protocol_dirty_state_is_aggregated_with_active_draft() {
    assert!(has_unsaved_protocol_draft(false, [true, false].into_iter()));
    assert!(has_unsaved_protocol_draft(true, [false, false].into_iter()));
    assert!(!has_unsaved_protocol_draft(
        false,
        [false, false].into_iter()
    ));
}

#[test]
fn private_key_file_source_clears_only_an_existing_key_for_a_nonempty_path() {
    assert!(private_key_file_source_selected(
        "C:\\keys\\id_ed25519",
        true
    ));
    assert!(!private_key_file_source_selected("", true));
    assert!(!private_key_file_source_selected(
        "C:\\keys\\id_ed25519",
        false
    ));

    assert!(should_clear_saved_private_key_for_file_source(
        true,
        "C:\\keys\\id_ed25519",
        true,
    ));
    assert!(!should_clear_saved_private_key_for_file_source(
        true, "", true
    ));
    assert!(!should_clear_saved_private_key_for_file_source(
        true,
        "C:\\keys\\id_ed25519",
        false,
    ));
    assert!(!should_clear_saved_private_key_for_file_source(
        false,
        "C:\\keys\\id_ed25519",
        true,
    ));
}

#[test]
fn endpoint_port_column_reserves_readable_input_width() {
    assert!(endpoint_port_column_min_width_px() >= 184.0);
}

#[test]
fn network_numeric_fields_keep_readable_labels_and_bounded_controls() {
    let (label_width, control_max_width) = network_field_widths_px();

    assert_eq!(label_width, 128.0);
    assert!((144.0..=224.0).contains(&control_max_width));
}

#[test]
fn empty_unloaded_password_keeps_saved_reference() {
    let mut changes = Vec::new();
    append_secret_credential_change(
        &mut changes,
        HostCredentialSlot::TargetPassword,
        None,
        String::new(),
    );

    assert!(changes.is_empty());
}

#[test]
fn entered_password_replaces_its_slot() {
    let mut changes = Vec::new();
    append_secret_credential_change(
        &mut changes,
        HostCredentialSlot::TargetPassword,
        None,
        "one-time secret".to_owned(),
    );

    assert!(matches!(
        changes.as_slice(),
        [HostCredentialChange::Replace {
            slot: HostCredentialSlot::TargetPassword,
            ..
        }]
    ));
}

#[test]
fn echoed_secret_keeps_clears_or_replaces_based_on_direct_input_edits() {
    let saved = Zeroizing::new("saved-secret".to_owned());
    for slot in [
        HostCredentialSlot::TargetPassword,
        HostCredentialSlot::TargetKeyPassphrase,
    ] {
        let mut unchanged = Vec::new();
        append_secret_credential_change(
            &mut unchanged,
            slot,
            Some(&saved),
            "saved-secret".to_owned(),
        );
        assert!(unchanged.is_empty());

        let mut cleared = Vec::new();
        append_secret_credential_change(&mut cleared, slot, Some(&saved), String::new());
        assert!(matches!(
            cleared.as_slice(),
            [HostCredentialChange::Clear { slot: actual }] if *actual == slot
        ));

        let mut replaced = Vec::new();
        append_secret_credential_change(
            &mut replaced,
            slot,
            Some(&saved),
            "replacement-secret".to_owned(),
        );
        assert!(matches!(
            replaced.as_slice(),
            [HostCredentialChange::Replace { slot: actual, .. }] if *actual == slot
        ));
    }
}

#[test]
fn editor_sections_follow_protocol_capabilities() {
    assert_eq!(
        HostEditorSection::for_protocol(RemoteProtocol::Ssh),
        &[
            HostEditorSection::Properties,
            HostEditorSection::Network,
            HostEditorSection::Terminal,
            HostEditorSection::Transfer,
        ]
    );
    assert!(
        !HostEditorSection::for_protocol(RemoteProtocol::Sftp)
            .contains(&HostEditorSection::Terminal)
    );
    assert!(
        HostEditorSection::for_protocol(RemoteProtocol::Sftp)
            .contains(&HostEditorSection::Transfer)
    );
    assert_eq!(
        HostEditorSection::for_protocol(RemoteProtocol::Telnet),
        &[HostEditorSection::Properties]
    );
    assert_eq!(
        HostEditorSection::for_protocol(RemoteProtocol::Serial),
        &[HostEditorSection::Properties, HostEditorSection::Terminal,]
    );
    assert_eq!(
        HostEditorSection::normalize(RemoteProtocol::Telnet, HostEditorSection::Network),
        HostEditorSection::Properties
    );
    assert_eq!(
        HostEditorSection::normalize(RemoteProtocol::Ssh, HostEditorSection::Network),
        HostEditorSection::Network
    );
}

#[test]
fn sftp_capability_uses_protocol_and_optional_ssh_flag() {
    assert!(HostSftpOptions::enabled_for(RemoteProtocol::Sftp, false));
    assert!(HostSftpOptions::enabled_for(RemoteProtocol::Ssh, true));
    assert!(!HostSftpOptions::enabled_for(RemoteProtocol::Ssh, false));
}

#[test]
fn serial_connection_errors_point_to_general_fields() {
    for (error, field) in [
        (
            AppError::invalid("The serial device path must be valid UTF-8"),
            HostEditorField::Host,
        ),
        (
            AppError::invalid("The serial baud rate must be greater than zero"),
            HostEditorField::SerialBaud,
        ),
    ] {
        let issue = HostEditorValidationIssue::from_error(&error, "test".to_owned())
            .expect("serial error should map to a visible field");
        assert_eq!(issue.field, field);
        assert_eq!(issue.section, HostEditorSection::Properties);
    }
}

#[test]
fn editor_validation_errors_project_to_local_fields_without_guessing_unknowns() {
    let name_error = AppError::invalid("The host name must be 1 to 128 visible characters");
    let name_issue = HostEditorValidationIssue::from_error(
        &name_error,
        "Host name must contain 1 to 128 visible characters".to_owned(),
    )
    .expect("known name validation is localizable");
    assert_eq!(name_issue.field, HostEditorField::Name);
    assert_eq!(name_issue.section, HostEditorSection::Properties);

    let timeout_error = AppError::invalid("SSH timeout must be 1 to 600 seconds");
    let timeout_issue = HostEditorValidationIssue::from_error(
        &timeout_error,
        "SSH timeout must be between 1 and 600 seconds".to_owned(),
    )
    .expect("known timeout validation is localizable");
    assert_eq!(timeout_issue.field, HostEditorField::Network);
    assert_eq!(timeout_issue.section, HostEditorSection::Network);

    let unknown_error = AppError::invalid("a validation not mapped by the editor");
    assert!(
        HostEditorValidationIssue::from_error(&unknown_error, "safe message".to_owned()).is_none()
    );
}

#[test]
fn group_and_tag_validation_errors_point_to_visible_properties() {
    let group_error = AppError::not_found("The selected host group no longer exists; refresh and select again");
    let group_issue = HostEditorValidationIssue::from_error(
        &group_error,
        "The selected host group no longer exists".to_owned(),
    )
    .expect("known group validation is localizable");
    assert_eq!(group_issue.field, HostEditorField::Group);
    assert_eq!(group_issue.section, HostEditorSection::Properties);

    let tags_error = AppError::invalid("Host tags cannot contain control characters");
    let tags_issue = HostEditorValidationIssue::from_error(
        &tags_error,
        "Host tags cannot contain control characters".to_owned(),
    )
    .expect("known tag validation is localizable");
    assert_eq!(tags_issue.field, HostEditorField::Tags);
    assert_eq!(tags_issue.section, HostEditorSection::Properties);
}

#[test]
fn requested_initial_protocol_only_applies_to_new_hosts() {
    assert_eq!(
        initial_host_editor_protocol(None, RemoteProtocol::Sftp),
        RemoteProtocol::Sftp
    );
    assert_eq!(
        initial_host_editor_protocol(Some(RemoteProtocol::Ssh), RemoteProtocol::Sftp),
        RemoteProtocol::Ssh
    );
}

#[test]
fn serial_selectors_keep_typed_values_and_compact_labels() {
    assert_eq!(
        serial_data_bits_options()
            .into_iter()
            .map(|option| (option.value, option.label.to_string()))
            .collect::<Vec<_>>(),
        vec![
            (SerialDataBits::Five, "5".to_owned()),
            (SerialDataBits::Six, "6".to_owned()),
            (SerialDataBits::Seven, "7".to_owned()),
            (SerialDataBits::Eight, "8".to_owned()),
        ]
    );
    assert_eq!(
        serial_stop_bits_options()
            .into_iter()
            .map(|option| (option.value, option.label.to_string()))
            .collect::<Vec<_>>(),
        vec![
            (SerialStopBits::One, "1".to_owned()),
            (SerialStopBits::Two, "2".to_owned()),
        ]
    );
    assert_eq!(
        serial_parity_options()
            .into_iter()
            .map(|option| option.value)
            .collect::<Vec<_>>(),
        vec![SerialParity::None, SerialParity::Even, SerialParity::Odd]
    );
    assert_eq!(
        serial_flow_options()
            .into_iter()
            .map(|option| option.value)
            .collect::<Vec<_>>(),
        vec![
            SerialFlowControl::None,
            SerialFlowControl::Software,
            SerialFlowControl::Hardware,
        ]
    );
}

#[test]
fn optional_host_numbers_reject_invalid_values_without_coercion() {
    assert_eq!(
        parse_option_number("", 1, 8, "invalid").expect("empty inherits"),
        None
    );
    assert_eq!(
        parse_option_number("0", 0, 600, "invalid").expect("zero disables"),
        Some(0)
    );
    assert!(parse_option_number("0", 1, 8, "invalid").is_err());
    assert!(parse_option_number("1.5", 1, 8, "invalid").is_err());
    assert!(parse_option_number("9", 1, 8, "invalid").is_err());
    assert_eq!(optional_option_text("  "), None);
    assert_eq!(
        optional_option_text(" xterm-256color ").as_deref(),
        Some("xterm-256color")
    );
}

#[test]
fn new_ssh_and_sftp_default_to_password_authentication() {
    for protocol in [RemoteProtocol::Ssh, RemoteProtocol::Sftp] {
        assert_eq!(
            default_authentication(protocol),
            HostAuthenticationMode::Password
        );
    }
}

#[test]
fn serial_device_validation_targets_general_section() {
    let issue = HostEditorValidationIssue::from_error(
        &AppError::invalid("The serial device path must be valid UTF-8"),
        "Test text".to_owned(),
    )
    .expect("serial device errors are mapped locally");

    assert_eq!(issue.field, HostEditorField::Host);
    assert_eq!(issue.section, HostEditorSection::Properties);
}
