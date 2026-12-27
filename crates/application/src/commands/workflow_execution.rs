//! Runs workflows through a terminal command port that reports results by OSC 133.

use std::{future::Future, pin::Pin, time::Duration};

use dustterm_domain::{
    commands::{
        CommandHistoryRecordRequest, CommandHistoryRecordResult, CommandHistorySource,
        CommandWorkflow, WorkflowRun, WorkflowRunState, WorkflowScope, WorkflowStepState,
    },
    sessions::{SessionLifecycle, SessionOwner, SessionTarget},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::{
    AppError, AppResult, CommandsService, PublicErrorCode,
    execution::{history_target, local_shell, owner_pane, owner_tab, target_cwd, target_host},
};
use crate::sessions::{SessionFilter, ShellCommandOutcome, ShellCommandRequest, UiSessionBinding};

const WORKFLOW_STEP_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Clone)]
pub struct WorkflowExecutionControl {
    cancellation: CancellationToken,
}

#[derive(Clone, Debug)]
pub struct WorkflowExecutionRequest {
    pub workflow: CommandWorkflow,
    pub expected_ui_binding: UiSessionBinding,
    pub run: WorkflowRun,
    pub confirmed_current_step: bool,
}

#[derive(Clone, Debug)]
pub struct WorkflowExecution {
    pub run: WorkflowRun,
    pub steps: Vec<WorkflowStepExecution>,
}

#[derive(Clone, Debug)]
pub struct WorkflowRunProgress {
    pub run_id: String,
    pub revision: u64,
    pub workflow_id: String,
    pub session_id: dustterm_domain::identity::SessionId,
    pub target: SessionTarget,
    pub state: WorkflowRunState,
    pub current_step_index: Option<usize>,
    pub steps: Vec<WorkflowStepProgress>,
}

pub struct WorkflowProgressPublisher {
    sender: watch::Sender<Option<WorkflowRunProgress>>,
}

pub struct WorkflowProgressSubscription {
    receiver: watch::Receiver<Option<WorkflowRunProgress>>,
    open: bool,
}

#[derive(Debug)]
pub enum WorkflowProgressEvent {
    Progress(WorkflowRunProgress),
    Finished {
        result: AppResult<WorkflowExecution>,
        progress: Option<WorkflowRunProgress>,
    },
}

impl WorkflowProgressPublisher {
    pub fn channel(initial: Option<WorkflowRunProgress>) -> (Self, WorkflowProgressSubscription) {
        let (sender, receiver) = watch::channel(initial);
        (
            Self { sender },
            WorkflowProgressSubscription {
                receiver,
                open: true,
            },
        )
    }
}

impl WorkflowProgressSubscription {
    pub fn snapshot(&self) -> Option<WorkflowRunProgress> {
        self.receiver.borrow().clone()
    }

    pub async fn next<F>(&mut self, mut execution: Pin<&mut F>) -> WorkflowProgressEvent
    where
        F: Future<Output = AppResult<WorkflowExecution>> + ?Sized,
    {
        loop {
            if !self.open {
                return WorkflowProgressEvent::Finished {
                    result: execution.await,
                    progress: self.receiver.borrow_and_update().clone(),
                };
            }
            tokio::select! {
                biased;
                result = &mut execution => {
                    return WorkflowProgressEvent::Finished {
                        result,
                        progress: self.receiver.borrow_and_update().clone(),
                    };
                }
                changed = self.receiver.changed() => {
                    match changed {
                        Ok(()) => {
                            if let Some(progress) = self.receiver.borrow_and_update().clone() {
                                return WorkflowProgressEvent::Progress(progress);
                            }
                        }
                        Err(_) => self.open = false,
                    }
                }
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct WorkflowStepProgress {
    pub step_id: String,
    pub title: String,
    pub state: WorkflowStepState,
    pub exit_code: Option<i32>,
    pub message: Option<String>,
    pub command_id: Option<String>,
    pub error_code: Option<PublicErrorCode>,
}

#[derive(Clone, Debug)]
pub struct WorkflowStepExecution {
    pub step_id: String,
    pub command_id: String,
    pub outcome: Option<ShellCommandOutcome>,
    pub error_code: Option<PublicErrorCode>,
    pub history: Option<CommandHistoryRecordResult>,
    pub history_error_code: Option<PublicErrorCode>,
}

impl WorkflowExecutionControl {
    pub fn new() -> Self {
        Self {
            cancellation: CancellationToken::new(),
        }
    }

    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancellation.is_cancelled()
    }
}

impl Default for WorkflowExecutionControl {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandsService {
    pub fn start_workflow_run(&self, workflow: &CommandWorkflow) -> AppResult<WorkflowRun> {
        WorkflowRun::start(uuid::Uuid::new_v4().to_string(), workflow)
            .map_err(|_| AppError::invalid("The workflow has no steps to run"))
    }

    pub fn retry_workflow_step(&self, run: &mut WorkflowRun) -> AppResult<()> {
        run.retry_failed_current_step()
            .map_err(|_| AppError::conflict("Only workflow steps that clearly failed or were not injected can be retried"))
    }

    pub async fn execute_workflow(
        &self,
        workflow: CommandWorkflow,
        expected_ui_binding: UiSessionBinding,
        run: WorkflowRun,
        confirmed_current_step: bool,
        control: WorkflowExecutionControl,
        cancellation: CancellationToken,
    ) -> AppResult<WorkflowExecution> {
        self.execute_workflow_inner(
            WorkflowExecutionRequest {
                workflow,
                expected_ui_binding,
                run,
                confirmed_current_step,
            },
            control,
            cancellation,
            None,
        )
        .await
    }

    pub async fn execute_workflow_with_progress(
        &self,
        request: WorkflowExecutionRequest,
        control: WorkflowExecutionControl,
        cancellation: CancellationToken,
        progress: WorkflowProgressPublisher,
    ) -> AppResult<WorkflowExecution> {
        self.execute_workflow_inner(request, control, cancellation, Some(progress))
            .await
    }

    async fn execute_workflow_inner(
        &self,
        request: WorkflowExecutionRequest,
        control: WorkflowExecutionControl,
        cancellation: CancellationToken,
        progress: Option<WorkflowProgressPublisher>,
    ) -> AppResult<WorkflowExecution> {
        let WorkflowExecutionRequest {
            workflow,
            expected_ui_binding,
            run,
            confirmed_current_step,
        } = request;
        if run.workflow_id() != workflow.id
            || run.results().len() != workflow.steps.len()
            || run
                .results()
                .iter()
                .zip(&workflow.steps)
                .any(|(result, step)| result.step_id != step.id)
        {
            return Err(AppError::conflict("The workflow run does not match its definition"));
        }
        let session_id = expected_ui_binding.session_id.clone();
        let session = self
            .sessions
            .list(SessionFilter::default())
            .await?
            .into_iter()
            .find(|session| session.session_id == session_id)
            .ok_or_else(|| AppError::not_found("The chosen terminal session does not exist"))?;
        if session.lifecycle != SessionLifecycle::Running {
            return Err(AppError::conflict("The chosen terminal session cannot run workflows right now"));
        }
        if expected_ui_binding.owner != session.owner
            || !matches!(&expected_ui_binding.owner, SessionOwner::Ui { .. })
        {
            return Err(AppError::conflict(
                "The workflow target changed; select a terminal again and start a new run",
            ));
        }
        validate_workflow_target(&workflow, &session.target)?;

        let mut result = WorkflowExecution {
            run,
            steps: Vec::new(),
        };
        let previous_progress = progress
            .as_ref()
            .and_then(|publisher| publisher.sender.borrow().clone())
            .filter(|snapshot| {
                snapshot.run_id == result.run.id()
                    && snapshot.workflow_id == workflow.id
                    && snapshot.session_id == session_id
                    && snapshot.target == session.target
                    && snapshot.steps.len() == workflow.steps.len()
                    && snapshot
                        .steps
                        .iter()
                        .zip(&workflow.steps)
                        .all(|(previous, step)| previous.step_id == step.id)
            });
        let mut progress_revision = previous_progress
            .as_ref()
            .map(|snapshot| snapshot.revision)
            .unwrap_or(0);
        let mut command_ids = workflow
            .steps
            .iter()
            .enumerate()
            .map(|(index, _)| {
                previous_progress
                    .as_ref()
                    .and_then(|snapshot| snapshot.steps.get(index))
                    .and_then(|step| step.command_id.clone())
            })
            .collect::<Vec<_>>();
        let mut error_codes = workflow
            .steps
            .iter()
            .enumerate()
            .map(|(index, _)| {
                previous_progress
                    .as_ref()
                    .and_then(|snapshot| snapshot.steps.get(index))
                    .and_then(|step| step.error_code)
            })
            .collect::<Vec<_>>();
        publish_workflow_progress(
            progress.as_ref(),
            &mut progress_revision,
            &result.run,
            &workflow,
            &session,
            &command_ids,
            &error_codes,
        );
        if is_cancelled(&control, &cancellation) {
            cancel_active_run(&mut result.run);
            publish_workflow_progress(
                progress.as_ref(),
                &mut progress_revision,
                &result.run,
                &workflow,
                &session,
                &command_ids,
                &error_codes,
            );
            return Ok(result);
        }

        if result.run.state() == WorkflowRunState::AwaitingConfirmation {
            if !confirmed_current_step {
                return Ok(result);
            }
            result
                .run
                .confirm_current_step()
                .map_err(|_| AppError::conflict("The workflow confirmation state already changed"))?;
            publish_workflow_progress(
                progress.as_ref(),
                &mut progress_revision,
                &result.run,
                &workflow,
                &session,
                &command_ids,
                &error_codes,
            );
        } else if result.run.state() == WorkflowRunState::Failed
            || result.run.state() == WorkflowRunState::Cancelled
            || result.run.state() == WorkflowRunState::Completed
        {
            return Ok(result);
        }

        loop {
            if is_cancelled(&control, &cancellation) {
                cancel_active_run(&mut result.run);
                publish_workflow_progress(
                    progress.as_ref(),
                    &mut progress_revision,
                    &result.run,
                    &workflow,
                    &session,
                    &command_ids,
                    &error_codes,
                );
                return Ok(result);
            }
            let index = result.run.current_step();
            let step = workflow
                .steps
                .get(index)
                .ok_or_else(|| AppError::conflict("The current workflow step does not exist"))?;
            let current_state = result
                .run
                .current_result()
                .map(|step| step.state)
                .ok_or_else(|| AppError::conflict("The workflow step state does not exist"))?;

            if step.requires_confirmation && current_state == WorkflowStepState::Pending {
                result
                    .run
                    .await_confirmation()
                    .map_err(|_| AppError::conflict("The workflow confirmation state could not advance"))?;
                publish_workflow_progress(
                    progress.as_ref(),
                    &mut progress_revision,
                    &result.run,
                    &workflow,
                    &session,
                    &command_ids,
                    &error_codes,
                );
                return Ok(result);
            }
            if current_state == WorkflowStepState::Pending {
                result
                    .run
                    .begin_current_step()
                    .map_err(|_| AppError::conflict("The current workflow step could not start"))?;
            } else if current_state != WorkflowStepState::Running {
                return Err(AppError::conflict("The current workflow step cannot run in its state"));
            }

            let command_id = uuid::Uuid::new_v4().to_string();
            command_ids[index] = Some(command_id.clone());
            error_codes[index] = None;
            publish_workflow_progress(
                progress.as_ref(),
                &mut progress_revision,
                &result.run,
                &workflow,
                &session,
                &command_ids,
                &error_codes,
            );
            let request = ShellCommandRequest {
                session_id: session_id.clone(),
                expected_ui_binding: Some(expected_ui_binding.clone()),
                command_id: command_id.clone(),
                command: step.command.clone(),
                timeout: WORKFLOW_STEP_TIMEOUT,
            };
            let shell_cancellation = CancellationToken::new();
            let shell_execution = self
                .sessions
                .execute_shell_command(request, shell_cancellation.clone());
            tokio::pin!(shell_execution);
            let execution_result = tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    shell_cancellation.cancel();
                    (&mut shell_execution).await
                }
                _ = control.cancellation.cancelled() => {
                    shell_cancellation.cancel();
                    (&mut shell_execution).await
                }
                outcome = &mut shell_execution => outcome,
            };

            let execution_result = execution_result
                .and_then(|outcome| validate_workflow_receipt(outcome, &command_id));
            match execution_result {
                Ok(outcome @ ShellCommandOutcome::Finished { exit_code, .. }) => {
                    result
                        .run
                        .complete_current_step(exit_code)
                        .map_err(|_| AppError::conflict("The workflow command result could not be applied"))?;
                    publish_workflow_progress(
                        progress.as_ref(),
                        &mut progress_revision,
                        &result.run,
                        &workflow,
                        &session,
                        &command_ids,
                        &error_codes,
                    );
                    result.steps.push(
                        self.record_step_result(
                            &session,
                            &step.id,
                            &command_id,
                            step.command.clone(),
                            Some(outcome),
                            None,
                        )
                        .await,
                    );
                    if exit_code != 0 || result.run.state() == WorkflowRunState::Completed {
                        return Ok(result);
                    }
                }
                Ok(outcome @ ShellCommandOutcome::Unknown { .. }) => {
                    let was_cancelled = matches!(
                        &outcome,
                        ShellCommandOutcome::Unknown {
                            reason: crate::sessions::ShellCommandUnknownReason::Cancelled,
                            ..
                        }
                    ) && is_cancelled(&control, &cancellation);
                    if was_cancelled {
                        cancel_active_run(&mut result.run);
                    } else {
                        result
                            .run
                            .mark_current_step_unknown()
                            .map_err(|_| AppError::conflict("The unknown workflow result could not be applied"))?;
                    }
                    publish_workflow_progress(
                        progress.as_ref(),
                        &mut progress_revision,
                        &result.run,
                        &workflow,
                        &session,
                        &command_ids,
                        &error_codes,
                    );
                    result.steps.push(
                        self.record_step_result(
                            &session,
                            &step.id,
                            &command_id,
                            step.command.clone(),
                            Some(outcome),
                            None,
                        )
                        .await,
                    );
                    return Ok(result);
                }
                Err(error)
                    if matches!(
                        error.public_code(),
                        PublicErrorCode::CapabilityNotSupported | PublicErrorCode::Conflict
                    ) =>
                {
                    result
                        .run
                        .mark_current_step_not_started()
                        .map_err(|_| AppError::conflict("A workflow step that was not injected could not be marked"))?;
                    error_codes[index] = Some(error.public_code());
                    publish_workflow_progress(
                        progress.as_ref(),
                        &mut progress_revision,
                        &result.run,
                        &workflow,
                        &session,
                        &command_ids,
                        &error_codes,
                    );
                    result.steps.push(WorkflowStepExecution {
                        step_id: step.id.clone(),
                        command_id,
                        outcome: None,
                        error_code: Some(error.public_code()),
                        history: None,
                        history_error_code: None,
                    });
                    return Ok(result);
                }
                Err(error) => {
                    result
                        .run
                        .mark_current_step_unknown()
                        .map_err(|_| AppError::conflict("The workflow run error could not be recorded"))?;
                    error_codes[index] = Some(error.public_code());
                    publish_workflow_progress(
                        progress.as_ref(),
                        &mut progress_revision,
                        &result.run,
                        &workflow,
                        &session,
                        &command_ids,
                        &error_codes,
                    );
                    result.steps.push(
                        self.record_step_result(
                            &session,
                            &step.id,
                            &command_id,
                            step.command.clone(),
                            None,
                            Some(error.public_code()),
                        )
                        .await,
                    );
                    return Ok(result);
                }
            }
        }
    }

    async fn record_step_result(
        &self,
        session: &dustterm_domain::sessions::SessionInfo,
        step_id: &str,
        command_id: &str,
        command: String,
        outcome: Option<ShellCommandOutcome>,
        error_code: Option<PublicErrorCode>,
    ) -> WorkflowStepExecution {
        let history = self
            .record_history(CommandHistoryRecordRequest {
                command,
                source: CommandHistorySource::Workflow,
                target: history_target(&session.target),
                record: Some(true),
                session_id: Some(session.session_id.clone()),
                pane_id: owner_pane(&session.owner),
                tab_id: owner_tab(&session.owner),
                profile_id: None,
                remote_host_id: target_host(&session.target),
                cwd: target_cwd(&session.target),
                shell: local_shell(&session.target),
            })
            .await;
        match history {
            Ok(history) => WorkflowStepExecution {
                step_id: step_id.to_owned(),
                command_id: command_id.to_owned(),
                outcome,
                error_code,
                history: Some(history),
                history_error_code: None,
            },
            Err(error) => WorkflowStepExecution {
                step_id: step_id.to_owned(),
                command_id: command_id.to_owned(),
                outcome,
                error_code,
                history: None,
                history_error_code: Some(error.public_code()),
            },
        }
    }
}

fn validate_workflow_receipt(
    outcome: ShellCommandOutcome,
    expected_command_id: &str,
) -> AppResult<ShellCommandOutcome> {
    let reported_command_id = match &outcome {
        ShellCommandOutcome::Finished { command_id, .. }
        | ShellCommandOutcome::Unknown { command_id, .. } => command_id,
    };
    if reported_command_id != expected_command_id {
        return Err(AppError::outcome_unknown(
            "The workflow command receipt does not match; check the original terminal result",
        ));
    }
    Ok(outcome)
}

fn publish_workflow_progress(
    sender: Option<&WorkflowProgressPublisher>,
    revision: &mut u64,
    run: &WorkflowRun,
    workflow: &CommandWorkflow,
    session: &dustterm_domain::sessions::SessionInfo,
    command_ids: &[Option<String>],
    error_codes: &[Option<PublicErrorCode>],
) {
    let Some(sender) = sender else {
        return;
    };
    *revision = (*revision).saturating_add(1);
    let steps = run
        .results()
        .iter()
        .enumerate()
        .map(|(index, result)| {
            let title = workflow
                .steps
                .get(index)
                .filter(|step| step.id == result.step_id)
                .map(|step| step.title.clone())
                .unwrap_or_else(|| result.step_id.clone());
            WorkflowStepProgress {
                step_id: result.step_id.clone(),
                title,
                state: result.state,
                exit_code: result.exit_code,
                message: result.message.clone(),
                command_id: command_ids.get(index).cloned().flatten(),
                error_code: error_codes.get(index).cloned().flatten(),
            }
        })
        .collect();
    sender.sender.send_replace(Some(WorkflowRunProgress {
        run_id: run.id().to_owned(),
        revision: *revision,
        workflow_id: run.workflow_id().to_owned(),
        session_id: session.session_id.clone(),
        target: session.target.clone(),
        state: run.state(),
        current_step_index: run.current_result().map(|_| run.current_step()),
        steps,
    }));
}

fn validate_workflow_target(workflow: &CommandWorkflow, target: &SessionTarget) -> AppResult<()> {
    let supported_scope = match target {
        SessionTarget::Local(_) => Some(WorkflowScope::Local),
        SessionTarget::Ssh(_) => Some(WorkflowScope::Ssh),
        SessionTarget::Telnet(_) | SessionTarget::Serial(_) | SessionTarget::Container(_) => None,
    };
    if !scope_matches(workflow.scope, supported_scope) {
        return Err(AppError::capability_not_supported("workflow target scope"));
    }
    if workflow
        .steps
        .iter()
        .filter_map(|step| step.scope)
        .any(|scope| !scope_matches(scope, supported_scope))
    {
        return Err(AppError::capability_not_supported(
            "workflow step target scope",
        ));
    }
    Ok(())
}

fn scope_matches(scope: WorkflowScope, target_scope: Option<WorkflowScope>) -> bool {
    match scope {
        WorkflowScope::Any => true,
        WorkflowScope::Local | WorkflowScope::Ssh => target_scope == Some(scope),
    }
}

fn is_cancelled(control: &WorkflowExecutionControl, cancellation: &CancellationToken) -> bool {
    control.cancellation.is_cancelled() || cancellation.is_cancelled()
}

fn cancel_active_run(run: &mut WorkflowRun) {
    if !matches!(
        run.state(),
        WorkflowRunState::Completed | WorkflowRunState::Failed | WorkflowRunState::Cancelled
    ) {
        let _ = run.cancel();
    }
}
