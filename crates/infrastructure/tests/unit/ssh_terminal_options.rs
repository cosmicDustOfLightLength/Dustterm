
use super::{SshPtyReaderEnd, ssh_terminal_open_request, ssh_terminal_reader_end_result};
use dustterm_application::AppError;
use dustterm_application::connections::management::HostTerminalOptions;
use dustterm_domain::{
    identity::HostId,
    sessions::{SshSessionTarget, TerminalSize},
};

#[test]
fn terminal_options_apply_only_when_target_has_no_explicit_directory() {
    let mut target = SshSessionTarget {
        host_id: HostId::new(),
        working_directory: None,
        command: None,
    };
    let options = HostTerminalOptions {
        term: Some("screen-256color".to_owned()),
        initial_working_directory: Some("/srv/default".to_owned()),
        ..HostTerminalOptions::default()
    };
    let request = ssh_terminal_open_request(&target, TerminalSize::default(), options.clone());
    assert_eq!(request.term, "screen-256color");
    assert_eq!(request.working_directory.as_deref(), Some("/srv/default"));
    target.working_directory = Some("/srv/restored".into());
    let request = ssh_terminal_open_request(&target, TerminalSize::default(), options);
    assert_eq!(request.working_directory.as_deref(), Some("/srv/restored"));
    let default = ssh_terminal_open_request(
        &SshSessionTarget {
            working_directory: None,
            ..target
        },
        TerminalSize::default(),
        Default::default(),
    );
    assert_eq!(default.term, "xterm-256color");
    assert!(default.working_directory.is_none());
}

#[test]
fn a_shell_started_by_the_server_has_no_directory_and_changes_no_command() {
    let options = HostTerminalOptions {
        plain_shell: true,
        initial_working_directory: Some("/srv/default".to_owned()),
        ..HostTerminalOptions::default()
    };
    let mut target = SshSessionTarget {
        host_id: HostId::new(),
        working_directory: Some("/srv/restored".into()),
        command: None,
    };
    let request = ssh_terminal_open_request(&target, TerminalSize::default(), options.clone());
    assert!(request.plain_shell);
    assert_eq!(request.working_directory, None);

    target.command = Some(dustterm_domain::sessions::SshInitialCommand::Shell("ls".to_owned()));
    let request = ssh_terminal_open_request(&target, TerminalSize::default(), options);
    assert!(!request.plain_shell);
    assert_eq!(request.working_directory.as_deref(), Some("/srv/restored"));
}

#[test]
fn reader_end_distinguishes_confirmed_local_close_from_cancellation_and_disconnect() {
    for end in [
        SshPtyReaderEnd::RemoteChannelClosed,
        SshPtyReaderEnd::RemoteTransportEnded,
    ] {
        let status = ssh_terminal_reader_end_result(end, true, false).expect("confirmed close");
        assert_eq!(status.code, None);
        assert_eq!(status.signal, None);
        assert!(!status.success);
        assert!(matches!(
            ssh_terminal_reader_end_result(end, true, true),
            Err(AppError::Cancelled { .. })
        ));
        assert!(matches!(
            ssh_terminal_reader_end_result(end, false, false),
            Err(AppError::RetryableRemoteDisconnect { .. })
        ));
    }
    for end in [
        SshPtyReaderEnd::Cancelled,
        SshPtyReaderEnd::OutputConsumerClosed,
    ] {
        assert!(matches!(
            ssh_terminal_reader_end_result(end, true, false),
            Err(AppError::Cancelled { .. })
        ));
        assert!(matches!(
            ssh_terminal_reader_end_result(end, false, false),
            Err(AppError::Cancelled { .. })
        ));
    }
}
