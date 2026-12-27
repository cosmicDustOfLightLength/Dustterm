
use super::*;
use dustterm_application::sessions::ShellEditingShell;
use dustterm_domain::{
    connections::RemoteShellDialect,
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};

fn ui_binding(session: &str, generation: u64) -> UiSessionBinding {
    UiSessionBinding {
        session_id: SessionId::parse(session).unwrap(),
        owner: SessionOwner::Ui {
            tab_id: TabId::parse("tab-main").unwrap(),
            pane_id: PaneId::parse("pane-main").unwrap(),
        },
        session_generation: generation,
    }
}

fn available_context(
    binding: &UiSessionBinding,
    prompt_epoch: u64,
    input_generation: u64,
) -> TerminalCommandContext {
    TerminalCommandContext {
        session_id: binding.session_id.clone(),
        owner: binding.owner.clone(),
        session_generation: binding.session_generation,
        prompt_epoch,
        input_generation,
        shell_dialect: RemoteShellDialect::Posix,
        prompt_ready: true,
        prompt_line_empty: true,
        alternate_screen: false,
        screen_epoch: 0,
        availability: TerminalCommandAvailability::Available,
    }
}

fn input_request(
    binding: &UiSessionBinding,
    event: TerminalInputEvent,
    projection: UiInputProjection,
) -> UiTerminalInputRequest {
    UiTerminalInputRequest {
        binding: binding.clone(),
        expected_context: None,
        projection,
        event,
    }
}

fn key_event(key: TerminalKey) -> TerminalInputEvent {
    TerminalInputEvent::Key(TerminalKeyEvent {
        key,
        phase: KeyPhase::Press,
        modifiers: InputModifiers::default(),
    })
}

fn enter_request(binding: &UiSessionBinding) -> UiTerminalInputRequest {
    input_request(
        binding,
        key_event(TerminalKey::Enter),
        UiInputProjection::Invalidates,
    )
}

fn acknowledge_edit(
    projection: &mut CommandLineProjection,
    binding: &UiSessionBinding,
    request: &UiTerminalInputRequest,
    ticket: &CommandLineInputTicket,
    mut context: TerminalCommandContext,
) -> TerminalCommandContext {
    context.input_generation = context.input_generation.saturating_add(1);
    context.prompt_line_empty = false;
    projection.apply_ack(ticket, request, &context);
    projection.observe_context(binding, &context);
    context
}

#[test]
fn shell_snapshot_does_not_overwrite_pending_input() {
    let binding = ui_binding("session-snapshot-pending", 4);
    let context = available_context(&binding, 2, 5);
    let mut projection = CommandLineProjection::default();
    let mut snapshot = ShellEditingSnapshot {
        binding: binding.clone(),
        context: context.version(),
        revision: 1,
        input: "git che".to_owned(),
        cursor: 7,
        cwd: None,
        shell: ShellEditingShell::Bash,
        shell_version: None,
        shell_prediction_visible: Some(false),
    };
    assert!(projection.seed_shell_snapshot(&snapshot, &context));
    let request = input_request(
        &binding,
        TerminalInputEvent::Text("c".to_owned()),
        UiInputProjection::Tracked,
    );
    let ticket = projection
        .register_input(&request)
        .expect("input has a FIFO ticket");
    snapshot.revision += 1;
    snapshot.input = "git checkout".to_owned();
    snapshot.cursor = snapshot.input.chars().count();
    assert!(!projection.seed_shell_snapshot(&snapshot, &context));
    let state = projection
        .sessions
        .get(&binding.session_id)
        .expect("session exists");
    assert_eq!(
        state.known_line.as_ref().map(|line| line.text.as_str()),
        Some("git che")
    );
    acknowledge_edit(&mut projection, &binding, &request, &ticket, context);
    let state = projection
        .sessions
        .get(&binding.session_id)
        .expect("session remains");
    assert_eq!(
        state.known_line.as_ref().map(|line| line.text.as_str()),
        Some("git chec")
    );
}

#[test]
fn submission_waits_for_prior_acks_and_ticket_hides_text() {
    let binding = ui_binding("session-line-a", 4);
    let mut context = available_context(&binding, 3, 0);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &context);

    let first = input_request(
        &binding,
        TerminalInputEvent::Text("echo ".to_owned()),
        UiInputProjection::Tracked,
    );
    let first_ticket = projection.register_input(&first).unwrap();
    let second = input_request(
        &binding,
        TerminalInputEvent::Text("\u{4f60}\u{597d}".to_owned()),
        UiInputProjection::Tracked,
    );
    let second_ticket = projection
        .register_input(&second)
        .unwrap();
    let enter = enter_request(&binding);
    let enter_ticket = projection
        .register_input(&enter)
        .unwrap();
    assert!(
        projection
            .prepare_submission(&enter_ticket, &enter, &context)
            .is_none()
    );
    assert!(!format!("{first_ticket:?}").contains("echo"));

    context = acknowledge_edit(&mut projection, &binding, &first, &first_ticket, context);
    assert!(
        projection
            .prepare_submission(&enter_ticket, &enter, &context)
            .is_none()
    );
    context = acknowledge_edit(&mut projection, &binding, &second, &second_ticket, context);
    projection.apply_failure(&second_ticket);

    let submission = projection
        .prepare_submission(&enter_ticket, &enter, &context)
        .unwrap();
    assert_eq!(submission.command, "echo \u{4f60}\u{597d}");
    assert_eq!(submission.expected_context, context.version());
}

#[test]
fn unicode_append_remains_trackable_without_cursor_edits() {
    let binding = ui_binding("session-line-b", 2);
    let mut context = available_context(&binding, 1, 0);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &context);

    let text = input_request(
        &binding,
        TerminalInputEvent::Text("echo \u{4e2d}🙂".to_owned()),
        UiInputProjection::Tracked,
    );
    let text_ticket = projection.register_input(&text).unwrap();
    context = acknowledge_edit(&mut projection, &binding, &text, &text_ticket, context);

    let enter = enter_request(&binding);
    let enter_ticket = projection.register_input(&enter).unwrap();
    let submission = projection
        .prepare_submission(&enter_ticket, &enter, &context)
        .unwrap();
    assert_eq!(submission.command, "echo \u{4e2d}🙂");
}

#[test]
fn grapheme_navigation_and_deletion_invalidate_non_ascii_lines() {
    for line in ["echo e\u{301}", "echo 👩‍💻"] {
        for key in [
            TerminalKey::Backspace,
            TerminalKey::Delete,
            TerminalKey::Left,
            TerminalKey::Right,
            TerminalKey::Home,
            TerminalKey::End,
        ] {
            let binding = ui_binding("session-line-grapheme", 3);
            let mut context = available_context(&binding, 1, 0);
            let mut projection = CommandLineProjection::default();
            projection.observe_context(&binding, &context);

            let text = input_request(
                &binding,
                TerminalInputEvent::Text(line.to_owned()),
                UiInputProjection::Tracked,
            );
            let text_ticket = projection
                .register_input(&text)
                .unwrap();
            context = acknowledge_edit(&mut projection, &binding, &text, &text_ticket, context);

            let edit = input_request(&binding, key_event(key), UiInputProjection::Tracked);
            let edit_ticket = projection
                .register_input(&edit)
                .unwrap();
            context = acknowledge_edit(&mut projection, &binding, &edit, &edit_ticket, context);

            let enter = enter_request(&binding);
            let enter_ticket = projection
                .register_input(&enter)
                .unwrap();
            assert!(
                projection
                    .prepare_submission(&enter_ticket, &enter, &context)
                    .is_none(),
            );
        }
    }
}

#[test]
fn paste_and_failed_write_invalidate_until_fresh_prompt() {
    let binding = ui_binding("session-line-c", 7);
    let mut context = available_context(&binding, 2, 0);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &context);

    let text = input_request(
        &binding,
        TerminalInputEvent::Text("stale".to_owned()),
        UiInputProjection::Tracked,
    );
    let text_ticket = projection.register_input(&text).unwrap();
    context = acknowledge_edit(&mut projection, &binding, &text, &text_ticket, context);

    let paste = input_request(
        &binding,
        TerminalInputEvent::Paste("replacement".to_owned()),
        UiInputProjection::Invalidates,
    );
    assert!(projection.register_input(&paste).is_none());
    let enter = enter_request(&binding);
    let enter_ticket = projection.register_input(&enter).unwrap();
    assert!(
        projection
            .prepare_submission(&enter_ticket, &enter, &context)
            .is_none()
    );

    projection.apply_failure(&enter_ticket);
    projection.apply_failure(&enter_ticket);
    context = available_context(&binding, 3, context.input_generation);
    projection.observe_context(&binding, &context);

    let fresh = input_request(
        &binding,
        TerminalInputEvent::Text("fresh".to_owned()),
        UiInputProjection::Tracked,
    );
    let fresh_ticket = projection
        .register_input(&fresh)
        .unwrap();
    context = acknowledge_edit(&mut projection, &binding, &fresh, &fresh_ticket, context);
    let fresh_enter = enter_request(&binding);
    let fresh_enter_ticket = projection
        .register_input(&fresh_enter)
        .unwrap();
    assert_eq!(
        projection
            .prepare_submission(&fresh_enter_ticket, &fresh_enter, &context)
            .unwrap()
            .command,
        "fresh"
    );
}

#[test]
fn failed_edit_keeps_buffer_unknown() {
    let binding = ui_binding("session-line-failed", 5);
    let mut context = available_context(&binding, 1, 0);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &context);

    let first = input_request(
        &binding,
        TerminalInputEvent::Text("base".to_owned()),
        UiInputProjection::Tracked,
    );
    let first_ticket = projection.register_input(&first).unwrap();
    context = acknowledge_edit(&mut projection, &binding, &first, &first_ticket, context);

    let failed = input_request(
        &binding,
        TerminalInputEvent::Text("!".to_owned()),
        UiInputProjection::Tracked,
    );
    let failed_ticket = projection
        .register_input(&failed)
        .unwrap();
    projection.apply_failure(&failed_ticket);
    let mut late_ack = context.clone();
    late_ack.input_generation += 1;
    late_ack.prompt_line_empty = false;
    projection.apply_ack(&failed_ticket, &failed, &late_ack);

    let enter = enter_request(&binding);
    let enter_ticket = projection
        .register_input(&enter)
        .unwrap();
    assert!(
        projection
            .prepare_submission(&enter_ticket, &enter, &context)
            .is_none()
    );
}

#[test]
fn successful_submission_closes_old_line_generation() {
    let binding = ui_binding("session-line-submit", 6);
    let mut context = available_context(&binding, 4, 0);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &context);

    let text = input_request(
        &binding,
        TerminalInputEvent::Text("first".to_owned()),
        UiInputProjection::Tracked,
    );
    let text_ticket = projection.register_input(&text).unwrap();
    context = acknowledge_edit(&mut projection, &binding, &text, &text_ticket, context);
    let enter = enter_request(&binding);
    let enter_ticket = projection
        .register_input(&enter)
        .unwrap();
    assert_eq!(
        projection
            .prepare_submission(&enter_ticket, &enter, &context)
            .unwrap()
            .command,
        "first"
    );

    let mut submit_ack = context.clone();
    submit_ack.input_generation += 1;
    submit_ack.prompt_line_empty = false;
    submit_ack.availability =
        TerminalCommandAvailability::Unavailable(TerminalCommandUnavailableReason::PromptNotReady);
    projection.apply_submission_ack(&enter_ticket, &enter, &submit_ack);
    let before_prompt = enter_request(&binding);
    let before_prompt_ticket = projection
        .register_input(&before_prompt)
        .unwrap();
    assert!(
        projection
            .prepare_submission(&before_prompt_ticket, &before_prompt, &submit_ack)
            .is_none()
    );

    let next_prompt = available_context(&binding, 5, submit_ack.input_generation);
    projection.observe_context(&binding, &next_prompt);
    let next_text = input_request(
        &binding,
        TerminalInputEvent::Text("second".to_owned()),
        UiInputProjection::Tracked,
    );
    let next_ticket = projection
        .register_input(&next_text)
        .unwrap();
    let next_ack = acknowledge_edit(
        &mut projection,
        &binding,
        &next_text,
        &next_ticket,
        next_prompt,
    );
    let next_enter = enter_request(&binding);
    let next_enter_ticket = projection
        .register_input(&next_enter)
        .unwrap();
    assert_eq!(
        projection
            .prepare_submission(&next_enter_ticket, &next_enter, &next_ack)
            .unwrap()
            .command,
        "second"
    );
}

#[test]
fn prompt_not_ready_can_seed_after_prompt_end_same_epoch() {
    let binding = ui_binding("session-line-prompt", 8);
    let mut context = available_context(&binding, 9, 0);
    context.prompt_ready = false;
    context.prompt_line_empty = false;
    context.availability =
        TerminalCommandAvailability::Unavailable(TerminalCommandUnavailableReason::PromptNotReady);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &context);

    context.prompt_ready = true;
    context.prompt_line_empty = true;
    context.availability = TerminalCommandAvailability::Available;
    projection.observe_context(&binding, &context);
    let text = input_request(
        &binding,
        TerminalInputEvent::Text("ready".to_owned()),
        UiInputProjection::Tracked,
    );
    let ticket = projection
        .register_input(&text)
        .unwrap();
    let ack = acknowledge_edit(&mut projection, &binding, &text, &ticket, context);
    let enter = enter_request(&binding);
    let enter_ticket = projection.register_input(&enter).unwrap();
    assert_eq!(
        projection
            .prepare_submission(&enter_ticket, &enter, &ack)
            .unwrap()
            .command,
        "ready"
    );
}

#[test]
fn first_tracked_input_ack_can_seed_after_initial_prompt_becomes_ready() {
    let binding = ui_binding("session-line-first-prompt-input", 3);
    let mut initial = available_context(&binding, 8, 0);
    initial.prompt_ready = false;
    initial.prompt_line_empty = false;
    initial.availability =
        TerminalCommandAvailability::Unavailable(TerminalCommandUnavailableReason::PromptNotReady);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &initial);

    let first = input_request(
        &binding,
        TerminalInputEvent::Text("p".to_owned()),
        UiInputProjection::Tracked,
    );
    let first_ticket = projection
        .register_input(&first)
        .unwrap();

    let mut first_ack = available_context(&binding, 9, 1);
    first_ack.prompt_line_empty = false;
    projection.apply_ack(&first_ticket, &first, &first_ack);
    projection.observe_context(&binding, &first_ack);

    for character in ["w", "d"] {
        let remaining = input_request(
            &binding,
            TerminalInputEvent::Text(character.to_owned()),
            UiInputProjection::Tracked,
        );
        let remaining_ticket = projection
            .register_input(&remaining)
            .unwrap();
        first_ack = acknowledge_edit(
            &mut projection,
            &binding,
            &remaining,
            &remaining_ticket,
            first_ack,
        );
    }

    let enter = enter_request(&binding);
    let enter_ticket = projection.register_input(&enter).unwrap();
    assert_eq!(
        projection
            .prepare_submission(&enter_ticket, &enter, &first_ack)
            .unwrap()
            .command,
        "pwd"
    );
}

#[test]
fn same_epoch_unknown_line_stays_unknown_after_tracked_ack() {
    let binding = ui_binding("session-line-same-epoch-unknown", 2);
    let mut dirty_context = available_context(&binding, 4, 3);
    dirty_context.prompt_line_empty = false;
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &dirty_context);

    let guessed = input_request(
        &binding,
        TerminalInputEvent::Text("guessed".to_owned()),
        UiInputProjection::Tracked,
    );
    let guessed_ticket = projection
        .register_input(&guessed)
        .unwrap();
    let mut ack = dirty_context.clone();
    ack.input_generation += 1;
    projection.apply_ack(&guessed_ticket, &guessed, &ack);
    projection.observe_context(&binding, &ack);

    let enter = enter_request(&binding);
    let enter_ticket = projection
        .register_input(&enter)
        .unwrap();
    assert!(
        projection
            .prepare_submission(&enter_ticket, &enter, &ack)
            .is_none(),
    );
}

#[test]
fn untracked_or_external_input_cannot_recover_unknown_line_in_same_epoch() {
    for (session_id, invalidation) in [
        ("session-line-unknown-paste", "paste"),
        ("session-line-unknown-external", "external"),
    ] {
        let binding = ui_binding(session_id, 5);
        let context = available_context(&binding, 6, 0);
        let mut projection = CommandLineProjection::default();
        projection.observe_context(&binding, &context);

        let existing = input_request(
            &binding,
            TerminalInputEvent::Text("base".to_owned()),
            UiInputProjection::Tracked,
        );
        let existing_ticket = projection
            .register_input(&existing)
            .unwrap();
        let context = acknowledge_edit(
            &mut projection,
            &binding,
            &existing,
            &existing_ticket,
            context,
        );

        match invalidation {
            "paste" => {
                let paste = input_request(
                    &binding,
                    TerminalInputEvent::Paste("replacement".to_owned()),
                    UiInputProjection::Invalidates,
                );
                assert!(projection.register_input(&paste).is_none());
            }
            "external" => projection.invalidate_binding(&binding),
            _ => unreachable!("Test text"),
        }

        let later = input_request(
            &binding,
            TerminalInputEvent::Text("later".to_owned()),
            UiInputProjection::Tracked,
        );
        let later_ticket = projection
            .register_input(&later)
            .unwrap();
        let mut later_ack = context.clone();
        later_ack.input_generation += 1;
        later_ack.prompt_line_empty = false;
        projection.apply_ack(&later_ticket, &later, &later_ack);
        projection.observe_context(&binding, &later_ack);

        let enter = enter_request(&binding);
        let enter_ticket = projection.register_input(&enter).unwrap();
        assert!(
            projection
                .prepare_submission(&enter_ticket, &enter, &later_ack)
                .is_none(),
        );
    }
}

#[test]
fn committed_composition_on_known_line_requires_ack() {
    let binding = ui_binding("session-line-ime-known", 5);
    let context = available_context(&binding, 6, 0);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &context);

    let base = input_request(
        &binding,
        TerminalInputEvent::Text("base".to_owned()),
        UiInputProjection::Tracked,
    );
    let base_ticket = projection.register_input(&base).expect("base ticket");
    let context = acknowledge_edit(&mut projection, &binding, &base, &base_ticket, context);

    let mut composition = input_request(
        &binding,
        TerminalInputEvent::Text("composition".to_owned()),
        UiInputProjection::Invalidates,
    );
    let composition_ticket = projection
        .register_input(&composition)
        .expect("known line may register committed UI Text");
    let mut wrong_binding = composition.clone();
    wrong_binding.binding = ui_binding("session-line-ime-other", 5);
    projection.promote_registered_committed_text(&mut wrong_binding, Some(&composition_ticket));
    assert_eq!(wrong_binding.projection, UiInputProjection::Invalidates);
    projection.promote_registered_committed_text(&mut composition, Some(&composition_ticket));
    assert_eq!(composition.projection, UiInputProjection::Tracked);
    let context = acknowledge_edit(
        &mut projection,
        &binding,
        &composition,
        &composition_ticket,
        context,
    );

    let enter = enter_request(&binding);
    let enter_ticket = projection.register_input(&enter).expect("Enter ticket");
    let submission = projection
        .prepare_submission(&enter_ticket, &enter, &context)
        .expect("only the acknowledged text is eligible");
    assert_eq!(submission.command, "basecomposition");
}

#[test]
fn committed_composition_does_not_recover_an_unknown_line() {
    let binding = ui_binding("session-line-ime-unknown", 5);
    let mut context = available_context(&binding, 6, 0);
    context.prompt_line_empty = false;
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &context);

    let mut composition = input_request(
        &binding,
        TerminalInputEvent::Text("pwd".to_owned()),
        UiInputProjection::Invalidates,
    );
    let ticket = projection.register_input(&composition);
    assert!(ticket.is_none());
    projection.promote_registered_committed_text(&mut composition, ticket.as_ref());
    assert_eq!(composition.projection, UiInputProjection::Invalidates);

    let enter = enter_request(&binding);
    let enter_ticket = projection
        .register_input(&enter)
        .expect("Enter still reaches the shell");
    assert!(
        projection
            .prepare_submission(&enter_ticket, &enter, &context)
            .is_none()
    );
}

#[test]
fn multiple_pending_inputs_with_noncontiguous_fresh_prompt_delta_stay_unknown() {
    let binding = ui_binding("session-line-noncontiguous-first-ack", 4);
    let mut initial = available_context(&binding, 2, 0);
    initial.prompt_ready = false;
    initial.prompt_line_empty = false;
    initial.availability =
        TerminalCommandAvailability::Unavailable(TerminalCommandUnavailableReason::PromptNotReady);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &initial);

    let first = input_request(
        &binding,
        TerminalInputEvent::Text("p".to_owned()),
        UiInputProjection::Tracked,
    );
    let first_ticket = projection
        .register_input(&first)
        .unwrap();
    let second = input_request(
        &binding,
        TerminalInputEvent::Text("w".to_owned()),
        UiInputProjection::Tracked,
    );
    let second_ticket = projection
        .register_input(&second)
        .unwrap();

    let mut skipped_ack = available_context(&binding, 3, 2);
    skipped_ack.prompt_line_empty = false;
    projection.apply_ack(&first_ticket, &first, &skipped_ack);
    projection.apply_ack(&second_ticket, &second, &skipped_ack);
    projection.observe_context(&binding, &skipped_ack);

    let enter = enter_request(&binding);
    let enter_ticket = projection
        .register_input(&enter)
        .unwrap();
    assert!(
        projection
            .prepare_submission(&enter_ticket, &enter, &skipped_ack)
            .is_none(),
    );
}

#[test]
fn first_ack_in_new_prompt_preserves_later_fifo_edits() {
    let binding = ui_binding("session-line-d", 1);
    let context = available_context(&binding, 1, 0);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &context);

    let first = input_request(
        &binding,
        TerminalInputEvent::Text("a".to_owned()),
        UiInputProjection::Tracked,
    );
    let first_ticket = projection.register_input(&first).unwrap();
    let second = input_request(
        &binding,
        TerminalInputEvent::Text("b".to_owned()),
        UiInputProjection::Tracked,
    );
    let second_ticket = projection.register_input(&second).unwrap();

    let mut new_prompt_ack = available_context(&binding, 2, 1);
    new_prompt_ack.prompt_line_empty = false;
    projection.apply_ack(&first_ticket, &first, &new_prompt_ack);
    let second_ack = available_context(&binding, 2, 2);
    let mut second_ack = second_ack;
    second_ack.prompt_line_empty = false;
    projection.apply_ack(&second_ticket, &second, &second_ack);

    let enter = enter_request(&binding);
    let enter_ticket = projection
        .register_input(&enter)
        .unwrap();
    assert_eq!(
        projection
            .prepare_submission(&enter_ticket, &enter, &second_ack)
            .unwrap()
            .command,
        "ab"
    );
}

#[test]
fn reconnect_generation_rejects_old_ack() {
    let old_binding = ui_binding("session-line-e", 1);
    let mut old_context = available_context(&old_binding, 2, 0);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&old_binding, &old_context);
    let old_request = input_request(
        &old_binding,
        TerminalInputEvent::Text("old".to_owned()),
        UiInputProjection::Tracked,
    );
    let old_ticket = projection
        .register_input(&old_request)
        .unwrap();

    let new_binding = ui_binding("session-line-e", 2);
    let new_context = available_context(&new_binding, 1, 0);
    projection.observe_context(&new_binding, &new_context);
    old_context.input_generation = 1;
    old_context.prompt_line_empty = false;
    projection.apply_ack(&old_ticket, &old_request, &old_context);

    let enter = enter_request(&new_binding);
    let enter_ticket = projection
        .register_input(&enter)
        .unwrap();
    assert!(
        projection
            .prepare_submission(&enter_ticket, &enter, &new_context)
            .is_none()
    );
}

#[test]
fn oversized_input_cannot_become_a_submission() {
    let binding = ui_binding("session-line-f", 3);
    let context = available_context(&binding, 1, 0);
    let mut projection = CommandLineProjection::default();
    projection.observe_context(&binding, &context);
    let request = input_request(
        &binding,
        TerminalInputEvent::Text("x".repeat(MAX_COMMAND_BLOCK_TEXT_BYTES + 1)),
        UiInputProjection::Tracked,
    );
    let ticket = projection
        .register_input(&request)
        .unwrap();
    let mut ack = available_context(&binding, 1, 1);
    ack.prompt_line_empty = false;
    projection.apply_ack(&ticket, &request, &ack);

    let enter = enter_request(&binding);
    let enter_ticket = projection
        .register_input(&enter)
        .unwrap();
    assert!(
        projection
            .prepare_submission(&enter_ticket, &enter, &ack)
            .is_none()
    );
}
