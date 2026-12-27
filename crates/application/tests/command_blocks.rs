
use dustterm_application::sessions::{
    CommandBlockText, CommandBlockTextUnknownReason, MAX_COMMAND_BLOCK_TEXT_BYTES,
    UiInputProjection, UiSessionBinding, UiTerminalCommandSubmissionRequest,
    UiTerminalInputRequest, classify_command_block_text, is_plain_command_enter,
};
use dustterm_domain::identity::{PaneId, SessionId, TabId};
use dustterm_domain::sessions::SessionOwner;
use dustterm_terminal::input::{
    InputModifiers, KeyPhase, TerminalInputEvent, TerminalKey, TerminalKeyAlternates,
    TerminalKeyEvent,
};

#[test]
fn command_text_is_bounded_and_uses_history_sensitive_filter() {
    assert_eq!(
        classify_command_block_text("  echo safe  "),
        CommandBlockText::Known("echo safe".to_owned())
    );
    let known = classify_command_block_text("echo synthetic-secret");
    assert!(!format!("{known:?}").contains("synthetic-secret"));
    assert_eq!(
        classify_command_block_text("curl -H 'Authorization: Bearer abc'"),
        CommandBlockText::Unknown(CommandBlockTextUnknownReason::SensitiveOrUnsafe)
    );
    assert_eq!(
        classify_command_block_text("echo one\necho two"),
        CommandBlockText::Unknown(CommandBlockTextUnknownReason::SensitiveOrUnsafe)
    );
    assert_eq!(
        classify_command_block_text(&"x".repeat(MAX_COMMAND_BLOCK_TEXT_BYTES + 1)),
        CommandBlockText::Unknown(CommandBlockTextUnknownReason::SensitiveOrUnsafe)
    );
    assert_eq!(
        classify_command_block_text("  \t  "),
        CommandBlockText::Unknown(CommandBlockTextUnknownReason::SensitiveOrUnsafe)
    );
}

#[test]
fn plain_enter_predicate_rejects_ambiguous_input_events() {
    assert!(is_plain_command_enter(&TerminalInputEvent::Key(
        TerminalKeyEvent {
            key: TerminalKey::Enter,
            phase: KeyPhase::Press,
            modifiers: InputModifiers::default(),
        }
    )));
    assert!(is_plain_command_enter(&TerminalInputEvent::Text(
        "\r".to_owned()
    )));
    assert!(!is_plain_command_enter(&TerminalInputEvent::Paste(
        "echo run\n".to_owned()
    )));
    assert!(!is_plain_command_enter(&TerminalInputEvent::Key(
        TerminalKeyEvent {
            key: TerminalKey::Enter,
            phase: KeyPhase::Press,
            modifiers: InputModifiers {
                control: true,
                ..InputModifiers::default()
            },
        }
    )));
    assert!(!is_plain_command_enter(&TerminalInputEvent::KeyWithText {
        event: TerminalKeyEvent {
            key: TerminalKey::Enter,
            phase: KeyPhase::Press,
            modifiers: InputModifiers::default(),
        },
        text: "\r".to_owned(),
        alternates: TerminalKeyAlternates {
            shifted: Some('c'),
            ..TerminalKeyAlternates::default()
        },
    }));
}

#[test]
fn submission_debug_redacts_command_and_input() {
    let secret = "synthetic-secret-marker";
    let submission = UiTerminalCommandSubmissionRequest {
        input: UiTerminalInputRequest {
            binding: UiSessionBinding {
                session_id: SessionId::new(),
                owner: SessionOwner::Ui {
                    tab_id: TabId::new(),
                    pane_id: PaneId::new(),
                },
                session_generation: 1,
            },
            expected_context: None,
            projection: UiInputProjection::Tracked,
            event: TerminalInputEvent::Text(secret.to_owned()),
        },
        command: secret.to_owned(),
    };

    let debug = format!("{submission:?}");
    assert!(!debug.contains(secret));
}
