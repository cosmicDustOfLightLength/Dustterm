//! Records history after input was sent to a terminal. A record proves that the terminal accepted a
//! full line, not that the shell finished it.

use dustterm_domain::{
    commands::{
        CommandHistoryRecordRequest, CommandHistoryRecordResult, CommandHistorySource,
        NormalizedCommandHistory,
    },
    connections::RemoteShellDialect,
    sessions::{SessionInfo, SessionLifecycle, SessionOwner},
};
use dustterm_terminal::input::{KeyPhase, TerminalInputEvent, TerminalKey};
use tokio_util::sync::CancellationToken;

use crate::{
    AppError, AppResult, PublicErrorCode,
    sessions::{
        TerminalCommandAvailability, TerminalCommandContext, TerminalCommandContextVersion,
        UiInputProjection, UiSessionBinding, UiTerminalCommandSubmissionRequest,
        UiTerminalInputRequest,
    },
};

use super::{CommandsService, execution};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiTerminalSubmissionRequest {
    pub input: UiTerminalInputRequest,
    pub command: Option<String>,
    pub record_history: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalInputSubmissionReceipt {
    pub history_record: Option<CommandHistoryRecordResult>,
    pub history_error_code: Option<PublicErrorCode>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UiTerminalInputSubmissionResult {
    pub context: TerminalCommandContext,
    pub history: TerminalInputSubmissionReceipt,
}

impl CommandsService {
    pub async fn submit_ui_terminal_input(
        &self,
        request: UiTerminalSubmissionRequest,
        cancellation: CancellationToken,
    ) -> AppResult<UiTerminalInputSubmissionResult> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The terminal input was cancelled"));
        }
        submit_ui_terminal_input(self, request, cancellation).await
    }

    pub async fn submit_ui_terminal_command(
        &self,
        input: UiTerminalInputRequest,
        command: String,
        before: TerminalCommandContext,
        record_history: bool,
        cancellation: CancellationToken,
    ) -> AppResult<UiTerminalInputSubmissionResult> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Submitting the terminal command was cancelled"));
        }

        let capture = is_ui_history_candidate(&input, &command, record_history);
        let session = if capture {
            self.session_info(input.binding.session_id.clone())
                .await
                .ok()
        } else {
            None
        };
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Submitting the terminal command was cancelled"));
        }

        let acknowledgement = self
            .sessions
            .write_ui_command_submission_with_receipt(UiTerminalCommandSubmissionRequest {
                input: input.clone(),
                command: command.clone(),
            })
            .await?;
        let history = match (capture, session, acknowledgement.command_associated) {
            (true, Some(session), true) if !cancellation.is_cancelled() => {
                record_ui_terminal_submission_history_after_ack(
                    self,
                    input,
                    command,
                    before,
                    session,
                    acknowledgement.context.clone(),
                    acknowledgement.command_associated,
                )
                .await
            }
            _ => TerminalInputSubmissionReceipt::default(),
        };
        Ok(UiTerminalInputSubmissionResult {
            context: acknowledgement.context,
            history,
        })
    }
}

async fn submit_ui_terminal_input(
    commands: &CommandsService,
    request: UiTerminalSubmissionRequest,
    cancellation: CancellationToken,
) -> AppResult<UiTerminalInputSubmissionResult> {
    let capture = request.command.as_deref().and_then(|command| {
        is_ui_history_candidate(&request.input, command, request.record_history)
            .then_some(command.to_owned())
    });

    let before = if capture.is_some() {
        commands
            .sessions
            .terminal_command_context(request.input.binding.session_id.clone())
            .await
            .ok()
    } else {
        None
    };
    let session = if before.is_some() {
        commands
            .session_info(request.input.binding.session_id.clone())
            .await
            .ok()
    } else {
        None
    };
    if cancellation.is_cancelled() {
        return Err(AppError::cancelled("The terminal input was cancelled"));
    }

    let (acknowledgement, command_associated) = if let Some(command) = capture.as_ref() {
        let receipt = commands
            .sessions
            .write_ui_command_submission_with_receipt(UiTerminalCommandSubmissionRequest {
                input: request.input.clone(),
                command: command.clone(),
            })
            .await?;
        (receipt.context, receipt.command_associated)
    } else {
        (
            commands
                .sessions
                .write_ui_input(request.input.clone())
                .await?,
            false,
        )
    };
    if cancellation.is_cancelled() {
        return Ok(UiTerminalInputSubmissionResult {
            context: acknowledgement,
            history: TerminalInputSubmissionReceipt::default(),
        });
    }
    let Some(command) = capture else {
        return Ok(UiTerminalInputSubmissionResult {
            context: acknowledgement,
            history: TerminalInputSubmissionReceipt::default(),
        });
    };
    let (Some(before), Some(session)) = (before, session) else {
        return Ok(UiTerminalInputSubmissionResult {
            context: acknowledgement,
            history: TerminalInputSubmissionReceipt::default(),
        });
    };
    let history = record_ui_terminal_submission_history_after_ack(
        commands,
        request.input,
        command,
        before,
        session,
        acknowledgement.clone(),
        command_associated,
    )
    .await;
    Ok(UiTerminalInputSubmissionResult {
        context: acknowledgement,
        history,
    })
}

async fn record_ui_terminal_submission_history_after_ack(
    commands: &CommandsService,
    input: UiTerminalInputRequest,
    command: String,
    before: TerminalCommandContext,
    session: SessionInfo,
    acknowledgement: TerminalCommandContext,
    command_associated: bool,
) -> TerminalInputSubmissionReceipt {
    let Some(expected) = input.expected_context else {
        return TerminalInputSubmissionReceipt::default();
    };
    if !command_associated
        || !is_ui_history_candidate(&input, &command, true)
        || !is_ui_history_context(&before, &input.binding)
        || expected != before.version()
        || !ui_submission_is_proven(&input, &before, &acknowledgement, &session, expected)
    {
        return TerminalInputSubmissionReceipt::default();
    }

    receipt_after_record(
        commands
            .record_history(history_request(
                command,
                CommandHistorySource::User,
                &session,
            ))
            .await,
    )
}

fn is_ui_history_candidate(
    input: &UiTerminalInputRequest,
    command: &str,
    record_history: bool,
) -> bool {
    record_history
        && input.expected_context.is_some()
        && input.projection == UiInputProjection::Tracked
        && is_prompt_submit_event(&input.event)
        && is_history_text(command)
}

fn ui_submission_is_proven(
    input: &UiTerminalInputRequest,
    before: &TerminalCommandContext,
    acknowledgement: &TerminalCommandContext,
    session: &SessionInfo,
    expected: TerminalCommandContextVersion,
) -> bool {
    let next_input_generation = expected.input_generation.checked_add(1);
    input.expected_context == Some(expected)
        && input.projection == UiInputProjection::Tracked
        && is_prompt_submit_event(&input.event)
        && is_ui_history_context(before, &input.binding)
        && expected == before.version()
        && session.lifecycle == SessionLifecycle::Running
        && session.session_id == input.binding.session_id
        && session.owner == input.binding.owner
        && acknowledgement.session_id == before.session_id
        && acknowledgement.owner == before.owner
        && acknowledgement.session_generation == expected.session_generation
        && acknowledgement.prompt_epoch >= expected.prompt_epoch
        && next_input_generation == Some(acknowledgement.input_generation)
}

fn is_ui_history_context(context: &TerminalCommandContext, binding: &UiSessionBinding) -> bool {
    matches!(&binding.owner, SessionOwner::Ui { .. })
        && context.session_id == binding.session_id
        && context.owner == binding.owner
        && context.session_generation == binding.session_generation
        && context.availability == TerminalCommandAvailability::Available
        && context.prompt_ready
        && !context.alternate_screen
        && context.shell_dialect != RemoteShellDialect::Unknown
        && !context.prompt_line_empty
}

fn is_history_text(command: &str) -> bool {
    !command.trim().is_empty()
        && !command
            .chars()
            .any(|character| character.is_control() && character != '\n')
        && NormalizedCommandHistory::new(command).is_ok()
}

fn is_prompt_submit_event(event: &TerminalInputEvent) -> bool {
    let is_enter = |key: &dustterm_terminal::input::TerminalKeyEvent| {
        key.key == TerminalKey::Enter
            && key.phase == KeyPhase::Press
            && key.modifiers == Default::default()
    };
    match event {
        TerminalInputEvent::Key(key) | TerminalInputEvent::KeyWithText { event: key, .. } => {
            is_enter(key)
        }
        TerminalInputEvent::Text(_)
        | TerminalInputEvent::Paste(_)
        | TerminalInputEvent::Mouse(_)
        | TerminalInputEvent::Wheel { .. }
        | TerminalInputEvent::Focus(_) => false,
    }
}

fn history_request(
    command: String,
    source: CommandHistorySource,
    session: &SessionInfo,
) -> CommandHistoryRecordRequest {
    CommandHistoryRecordRequest {
        command,
        source,
        target: execution::history_target(&session.target),
        record: Some(true),
        session_id: Some(session.session_id.clone()),
        pane_id: execution::owner_pane(&session.owner),
        tab_id: execution::owner_tab(&session.owner),
        profile_id: None,
        remote_host_id: execution::target_host(&session.target),
        cwd: execution::target_cwd(&session.target),
        shell: execution::local_shell(&session.target),
    }
}

fn receipt_after_record(
    result: AppResult<CommandHistoryRecordResult>,
) -> TerminalInputSubmissionReceipt {
    match result {
        Ok(history_record) => TerminalInputSubmissionReceipt {
            history_record: Some(history_record),
            history_error_code: None,
        },
        Err(error) => TerminalInputSubmissionReceipt {
            history_record: None,
            history_error_code: Some(error.public_code()),
        },
    }
}

impl Default for TerminalInputSubmissionReceipt {
    fn default() -> Self {
        Self {
            history_record: None,
            history_error_code: None,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/command_submission.rs"]
mod tests;
