
use super::*;
use dustterm_domain::{
    connections::RemoteShellDialect,
    identity::{PaneId, SessionId, TabId},
    sessions::{LocalSessionTarget, SessionTarget, TerminalSize},
};
use std::{collections::BTreeMap, ffi::OsString};

#[path = "command_submission_runtime.rs"]
mod runtime;

#[test]
fn ui_submission_accepts_a_new_prompt_epoch_after_exact_writer_ack() {
    let session_id = session_id();
    let owner = ui_owner();
    let expected = TerminalCommandContextVersion {
        session_generation: 3,
        prompt_epoch: 8,
        input_generation: 21,
    };
    let before = context(
        session_id.clone(),
        owner.clone(),
        expected,
        TerminalCommandAvailability::Available,
        false,
    );
    let mut acknowledgement = before.clone();
    acknowledgement.prompt_epoch += 1;
    acknowledgement.input_generation += 1;
    acknowledgement.prompt_ready = true;
    acknowledgement.prompt_line_empty = true;
    let binding = UiSessionBinding {
        session_id: session_id.clone(),
        owner: owner.clone(),
        session_generation: expected.session_generation,
    };
    let input = UiTerminalInputRequest {
        binding,
        expected_context: Some(expected),
        projection: UiInputProjection::Tracked,
        event: enter_event(),
    };

    assert!(ui_submission_is_proven(
        &input,
        &before,
        &acknowledgement,
        &session(session_id, owner),
        expected,
    ));

    let mut empty_prompt_before = before.clone();
    empty_prompt_before.prompt_line_empty = true;
    assert!(!ui_submission_is_proven(
        &input,
        &empty_prompt_before,
        &acknowledgement,
        &session(
            input.binding.session_id.clone(),
            input.binding.owner.clone()
        ),
        expected,
    ));
}

#[test]
fn ui_submission_rejects_stale_or_ambiguous_acknowledgements() {
    let session_id = session_id();
    let owner = ui_owner();
    let expected = TerminalCommandContextVersion {
        session_generation: 3,
        prompt_epoch: 8,
        input_generation: 21,
    };
    let before = context(
        session_id.clone(),
        owner.clone(),
        expected,
        TerminalCommandAvailability::Available,
        false,
    );
    let binding = UiSessionBinding {
        session_id: session_id.clone(),
        owner: owner.clone(),
        session_generation: expected.session_generation,
    };
    let input = UiTerminalInputRequest {
        binding,
        expected_context: Some(expected),
        projection: UiInputProjection::Tracked,
        event: enter_event(),
    };
    let mut acknowledgement = before.clone();
    acknowledgement.input_generation += 2;
    assert!(!ui_submission_is_proven(
        &input,
        &before,
        &acknowledgement,
        &session(session_id.clone(), owner.clone()),
        expected,
    ));

    acknowledgement = before.clone();
    acknowledgement.session_generation += 1;
    assert!(!ui_submission_is_proven(
        &input,
        &before,
        &acknowledgement,
        &session(session_id.clone(), owner.clone()),
        expected,
    ));

    acknowledgement = before.clone();
    acknowledgement.input_generation += 1;
    acknowledgement.owner = SessionOwner::Service {
        name: "test".to_owned(),
    };
    assert!(!ui_submission_is_proven(
        &input,
        &before,
        &acknowledgement,
        &session(session_id, owner),
        expected,
    ));
}

#[test]
fn modified_enter_is_not_history_submission_evidence() {
    let modifiers = [
        dustterm_terminal::input::InputModifiers {
            shift: true,
            ..Default::default()
        },
        dustterm_terminal::input::InputModifiers {
            alt: true,
            ..Default::default()
        },
        dustterm_terminal::input::InputModifiers {
            control: true,
            ..Default::default()
        },
        dustterm_terminal::input::InputModifiers {
            super_key: true,
            ..Default::default()
        },
    ];

    for modifiers in modifiers {
        let event = TerminalInputEvent::Key(dustterm_terminal::input::TerminalKeyEvent {
            key: TerminalKey::Enter,
            phase: KeyPhase::Press,
            modifiers,
        });
        assert!(!is_prompt_submit_event(&event));
    }
    assert!(is_prompt_submit_event(&enter_event()));
}

#[test]
fn history_text_allows_multiline_scripts_without_terminal_controls() {
    assert!(is_history_text("cd /tmp\nprintf 'ready'"));
    assert!(!is_history_text("echo \u{1b}[31mred"));
    assert!(!is_history_text("echo\0bad"));
    assert!(!is_history_text("  \n  "));
    let sensitive = NormalizedCommandHistory::new("curl -H 'Authorization: Bearer fixture-token'")
        .expect("sensitive fixture is still syntactically valid history text");
    assert!(sensitive.sensitive_skip_reason().is_some());
}

fn enter_event() -> TerminalInputEvent {
    TerminalInputEvent::Key(dustterm_terminal::input::TerminalKeyEvent {
        key: TerminalKey::Enter,
        phase: KeyPhase::Press,
        modifiers: Default::default(),
    })
}

fn context(
    session_id: SessionId,
    owner: SessionOwner,
    version: TerminalCommandContextVersion,
    availability: TerminalCommandAvailability,
    prompt_line_empty: bool,
) -> TerminalCommandContext {
    TerminalCommandContext {
        session_id,
        owner,
        session_generation: version.session_generation,
        prompt_epoch: version.prompt_epoch,
        input_generation: version.input_generation,
        shell_dialect: RemoteShellDialect::Posix,
        prompt_ready: true,
        prompt_line_empty,
        alternate_screen: false,
        screen_epoch: 0,
        availability,
    }
}

fn session_id() -> SessionId {
    SessionId::parse("session-submission").expect("fixture session ID is valid")
}

fn ui_owner() -> SessionOwner {
    SessionOwner::Ui {
        tab_id: TabId::parse("tab-submission").expect("fixture tab ID is valid"),
        pane_id: PaneId::parse("pane-submission").expect("fixture pane ID is valid"),
    }
}

fn session(session_id: SessionId, owner: SessionOwner) -> SessionInfo {
    SessionInfo {
        session_id,
        target: SessionTarget::Local(LocalSessionTarget {
            program: OsString::from("bash"),
            args: Vec::new(),
            working_directory: None,
            environment: BTreeMap::new(),
        }),
        owner,
        size: TerminalSize::default(),
        lifecycle: SessionLifecycle::Running,
        exit_status: None,
    }
}
