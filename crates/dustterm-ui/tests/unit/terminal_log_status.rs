
use super::{
    LogStatusSummary, TerminalLogControls, log_status_label, log_status_summary,
    resolve_state_log_format,
};
use gpui_kit::{AppContext as _, TestAppContext};
use dustterm_application::sessions::logging::{
    SessionLogFailureReason, SessionLogFormat, SessionLogState,
};
use dustterm_domain::identity::SessionId;

#[test]
fn active_recording_keeps_the_live_byte_count() {
    assert_eq!(
        log_status_summary(&state(true, Some("private/path.log"), 42, false, None)),
        LogStatusSummary::Recording { bytes_written: 42 }
    );
}

#[test]
fn completed_recording_projects_saved_summary() {
    assert_eq!(
        log_status_summary(&state(false, Some("private/path.log"), 128, false, None)),
        LogStatusSummary::Saved { bytes_written: 128 }
    );
}

#[test]
fn completed_empty_recording_projects_saved_summary() {
    assert_eq!(
        log_status_summary(&state(false, Some("private/path.log"), 0, false, None)),
        LogStatusSummary::Saved { bytes_written: 0 }
    );
}

#[test]
fn truncated_recording_keeps_partial_byte_count() {
    assert_eq!(
        log_status_summary(&state(
            false,
            Some("private/path.log"),
            64,
            true,
            Some(SessionLogFailureReason::SequenceGap),
        )),
        LogStatusSummary::Truncated { bytes_written: 64 }
    );
}

#[test]
fn active_truncated_recording_remains_distinct_from_stopped_truncation() {
    assert_eq!(
        log_status_summary(&state(
            true,
            Some("private/path.log"),
            64,
            true,
            Some(SessionLogFailureReason::QueueFull),
        )),
        LogStatusSummary::RecordingTruncated { bytes_written: 64 }
    );
}

#[test]
fn non_truncated_failure_does_not_look_saved() {
    assert_eq!(
        log_status_summary(&state(
            false,
            Some("private/path.log"),
            12,
            false,
            Some(SessionLogFailureReason::WriterIo),
        )),
        LogStatusSummary::Failed { bytes_written: 12 }
    );
}

#[test]
fn inactive_without_a_log_file_stays_not_recording() {
    assert_eq!(
        log_status_summary(&SessionLogState::inactive()),
        LogStatusSummary::NotRecording
    );
}

#[test]
fn state_log_format_prefers_explicit_format_and_falls_back_to_cast_suffix() {
    let mut explicit_cast = state(true, Some("private/session.bin"), 128, false, None);
    explicit_cast.format = SessionLogFormat::AsciicastV2;
    assert_eq!(
        resolve_state_log_format(&explicit_cast),
        SessionLogFormat::AsciicastV2
    );

    let suffix_cast = state(true, Some("private/session.cast"), 256, false, None);
    assert_eq!(
        resolve_state_log_format(&suffix_cast),
        SessionLogFormat::AsciicastV2
    );

    let plain = state(true, Some("private/session.log"), 512, false, None);
    assert_eq!(
        resolve_state_log_format(&plain),
        SessionLogFormat::PlainText
    );
}

#[test]
fn status_label_distinguishes_asciicast_from_plain_text() {
    let cast_recording = log_status_label(
        LogStatusSummary::Recording {
            bytes_written: 1024,
        },
        SessionLogFormat::AsciicastV2,
    );
    let plain_recording = log_status_label(
        LogStatusSummary::Recording {
            bytes_written: 1024,
        },
        SessionLogFormat::PlainText,
    );
    assert!(cast_recording.contains("(.cast)"));
    assert!(cast_recording.contains("1024 B"));
    assert!(!plain_recording.contains("(.cast)"));
    assert!(plain_recording.contains("1024 B"));

    let cast_saved = log_status_label(
        LogStatusSummary::Saved { bytes_written: 64 },
        SessionLogFormat::AsciicastV2,
    );
    assert!(cast_saved.contains("(.cast)"));
    assert!(cast_saved.contains("64 B"));

    let not_recording = log_status_label(
        LogStatusSummary::NotRecording,
        SessionLogFormat::AsciicastV2,
    );
    assert!(!not_recording.contains("(.cast)"));
}

#[gpui_kit::test]
fn set_session_resets_selected_format_to_plain_text(app: &mut TestAppContext) {
    let session_a = SessionId::parse("session-a").expect("valid fixture session id");
    let session_b = SessionId::parse("session-b").expect("valid fixture session id");
    let controls = app.new(|_| TerminalLogControls::new(Some(session_a)));

    app.update_entity(&controls, |controls, cx| {
        controls.set_selected_format(SessionLogFormat::AsciicastV2, cx);
        assert_eq!(controls.selected_format, SessionLogFormat::AsciicastV2);
        controls.set_session(Some(session_b), cx);
        assert_eq!(controls.selected_format, SessionLogFormat::PlainText);
    });

    app.update_entity(&controls, |controls, cx| {
        controls.set_session(None, cx);
        controls.set_selected_format(SessionLogFormat::AsciicastV2, cx);
        assert_eq!(controls.selected_format, SessionLogFormat::PlainText);
    });
}

fn state(
    active: bool,
    path: Option<&str>,
    bytes_written: u64,
    truncated: bool,
    failure_reason: Option<SessionLogFailureReason>,
) -> SessionLogState {
    SessionLogState {
        active,
        path: path.map(str::to_owned),
        started_at: Some("2026-01-01T00:00:00Z".to_owned()),
        bytes_written,
        format: Default::default(),
        truncated,
        first_missing_sequence: None,
        failure_reason,
    }
}
