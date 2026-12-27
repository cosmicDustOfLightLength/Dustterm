//! Workflows with ordered steps and their state.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkflowScope {
    #[default]
    Any,
    Local,
    Ssh,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandWorkflowStep {
    pub id: String,
    pub title: String,
    pub command: String,
    pub description: Option<String>,
    pub scope: Option<WorkflowScope>,
    pub requires_confirmation: bool,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandWorkflow {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub scope: WorkflowScope,
    pub steps: Vec<CommandWorkflowStep>,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowStepInput {
    pub id: Option<String>,
    pub title: String,
    pub command: String,
    pub description: Option<String>,
    pub scope: Option<WorkflowScope>,
    #[serde(default)]
    pub requires_confirmation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowUpdateRequest {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub scope: WorkflowScope,
    pub sort_order: i64,
    pub steps: Vec<WorkflowStepInput>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowListRequest {
    pub query: Option<String>,
    pub scope: Option<WorkflowScope>,
    pub tag: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkflowRunState {
    Ready,
    Running,
    AwaitingConfirmation,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowStepResult {
    pub step_id: String,
    pub state: WorkflowStepState,
    pub exit_code: Option<i32>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkflowStepState {
    Pending,
    AwaitingConfirmation,
    Running,
    Succeeded,
    Failed,
    NotStarted,
    Unknown,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowRun {
    id: String,
    workflow_id: String,
    state: WorkflowRunState,
    current_step: usize,
    results: Vec<WorkflowStepResult>,
}

impl WorkflowRun {
    pub fn start(
        id: impl Into<String>,
        workflow: &CommandWorkflow,
    ) -> Result<Self, WorkflowTransitionError> {
        if workflow.steps.is_empty() {
            return Err(WorkflowTransitionError::EmptyWorkflow);
        }
        Ok(Self {
            id: id.into(),
            workflow_id: workflow.id.clone(),
            state: WorkflowRunState::Ready,
            current_step: 0,
            results: workflow
                .steps
                .iter()
                .map(|step| WorkflowStepResult {
                    step_id: step.id.clone(),
                    state: WorkflowStepState::Pending,
                    exit_code: None,
                    message: None,
                })
                .collect(),
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn workflow_id(&self) -> &str {
        &self.workflow_id
    }

    pub const fn state(&self) -> WorkflowRunState {
        self.state
    }

    pub const fn current_step(&self) -> usize {
        self.current_step
    }

    pub fn results(&self) -> &[WorkflowStepResult] {
        &self.results
    }

    pub fn current_result(&self) -> Option<&WorkflowStepResult> {
        self.results.get(self.current_step)
    }

    pub fn begin_current_step(&mut self) -> Result<(), WorkflowTransitionError> {
        if !matches!(
            self.state,
            WorkflowRunState::Ready | WorkflowRunState::Running
        ) {
            return Err(WorkflowTransitionError::InvalidState);
        }
        let result = self
            .results
            .get_mut(self.current_step)
            .ok_or(WorkflowTransitionError::NoCurrentStep)?;
        if result.state != WorkflowStepState::Pending {
            return Err(WorkflowTransitionError::InvalidState);
        }
        result.state = WorkflowStepState::Running;
        self.state = WorkflowRunState::Running;
        Ok(())
    }

    pub fn await_confirmation(&mut self) -> Result<(), WorkflowTransitionError> {
        if !matches!(
            self.state,
            WorkflowRunState::Ready | WorkflowRunState::Running
        ) {
            return Err(WorkflowTransitionError::InvalidState);
        }
        let result = self
            .results
            .get_mut(self.current_step)
            .ok_or(WorkflowTransitionError::NoCurrentStep)?;
        if result.state != WorkflowStepState::Pending {
            return Err(WorkflowTransitionError::InvalidState);
        }
        result.state = WorkflowStepState::AwaitingConfirmation;
        self.state = WorkflowRunState::AwaitingConfirmation;
        Ok(())
    }

    pub fn confirm_current_step(&mut self) -> Result<(), WorkflowTransitionError> {
        if self.state != WorkflowRunState::AwaitingConfirmation {
            return Err(WorkflowTransitionError::InvalidState);
        }
        let result = self
            .results
            .get_mut(self.current_step)
            .ok_or(WorkflowTransitionError::NoCurrentStep)?;
        if result.state != WorkflowStepState::AwaitingConfirmation {
            return Err(WorkflowTransitionError::InvalidState);
        }
        result.state = WorkflowStepState::Running;
        self.state = WorkflowRunState::Running;
        Ok(())
    }

    pub fn complete_current_step(&mut self, exit_code: i32) -> Result<(), WorkflowTransitionError> {
        if self.state != WorkflowRunState::Running {
            return Err(WorkflowTransitionError::InvalidState);
        }
        let result = self
            .results
            .get_mut(self.current_step)
            .ok_or(WorkflowTransitionError::NoCurrentStep)?;
        if result.state != WorkflowStepState::Running {
            return Err(WorkflowTransitionError::InvalidState);
        }
        result.exit_code = Some(exit_code);
        result.state = if exit_code == 0 {
            WorkflowStepState::Succeeded
        } else {
            WorkflowStepState::Failed
        };
        if exit_code != 0 {
            self.state = WorkflowRunState::Failed;
        } else if self.current_step + 1 == self.results.len() {
            self.state = WorkflowRunState::Completed;
        } else {
            self.current_step += 1;
        }
        Ok(())
    }

    pub fn mark_current_step_unknown(&mut self) -> Result<(), WorkflowTransitionError> {
        if self.state != WorkflowRunState::Running {
            return Err(WorkflowTransitionError::InvalidState);
        }
        let result = self
            .results
            .get_mut(self.current_step)
            .ok_or(WorkflowTransitionError::NoCurrentStep)?;
        if result.state != WorkflowStepState::Running {
            return Err(WorkflowTransitionError::InvalidState);
        }
        result.state = WorkflowStepState::Unknown;
        result.exit_code = None;
        result.message = Some("The terminal gave no reliable command completion result".to_owned());
        self.state = WorkflowRunState::Failed;
        Ok(())
    }

    pub fn mark_current_step_not_started(&mut self) -> Result<(), WorkflowTransitionError> {
        if self.state != WorkflowRunState::Running {
            return Err(WorkflowTransitionError::InvalidState);
        }
        let result = self
            .results
            .get_mut(self.current_step)
            .ok_or(WorkflowTransitionError::NoCurrentStep)?;
        if result.state != WorkflowStepState::Running {
            return Err(WorkflowTransitionError::InvalidState);
        }
        result.state = WorkflowStepState::NotStarted;
        result.exit_code = None;
        result.message = Some("The terminal refused to run it before the command was injected".to_owned());
        self.state = WorkflowRunState::Failed;
        Ok(())
    }

    pub fn retry_failed_current_step(&mut self) -> Result<(), WorkflowTransitionError> {
        if self.state != WorkflowRunState::Failed {
            return Err(WorkflowTransitionError::InvalidState);
        }
        let result = self
            .results
            .get_mut(self.current_step)
            .ok_or(WorkflowTransitionError::NoCurrentStep)?;
        let retryable = match result.state {
            WorkflowStepState::Failed => result.exit_code.is_some_and(|code| code != 0),
            WorkflowStepState::NotStarted => result.exit_code.is_none(),
            _ => false,
        };
        if !retryable {
            return Err(WorkflowTransitionError::InvalidState);
        }
        result.state = WorkflowStepState::Running;
        result.exit_code = None;
        result.message = None;
        self.state = WorkflowRunState::Running;
        Ok(())
    }

    pub fn cancel(&mut self) -> Result<(), WorkflowTransitionError> {
        if matches!(
            self.state,
            WorkflowRunState::Completed | WorkflowRunState::Failed | WorkflowRunState::Cancelled
        ) {
            return Err(WorkflowTransitionError::InvalidState);
        }
        self.state = WorkflowRunState::Cancelled;
        if let Some(result) = self.results.get_mut(self.current_step) {
            match result.state {
                WorkflowStepState::Running => {
                    result.state = WorkflowStepState::Unknown;
                    result.message = Some("The command's exit result could not be confirmed when cancelling".to_owned());
                }
                WorkflowStepState::Pending | WorkflowStepState::AwaitingConfirmation => {
                    result.state = WorkflowStepState::Skipped;
                }
                WorkflowStepState::Succeeded
                | WorkflowStepState::Failed
                | WorkflowStepState::NotStarted
                | WorkflowStepState::Unknown
                | WorkflowStepState::Skipped => {}
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowValidationError {
    EmptyTitle,
    TitleTooLong,
    DescriptionTooLong,
    TooManyTags,
    TagTooLong,
    EmptySteps,
    TooManySteps,
    EmptyStepCommand,
    StepCommandTooLong,
    StepCommandBytesTooLong,
    StepCommandControlCharacter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkflowTransitionError {
    InvalidState,
    NoCurrentStep,
    EmptyWorkflow,
}

pub fn validate_workflow(
    title: &str,
    description: Option<&str>,
    tags: &[String],
    steps: &[WorkflowStepInput],
) -> Result<(), WorkflowValidationError> {
    if title.trim().is_empty() {
        return Err(WorkflowValidationError::EmptyTitle);
    }
    if title.chars().count() > 80 {
        return Err(WorkflowValidationError::TitleTooLong);
    }
    if description.is_some_and(|text| text.chars().count() > 500) {
        return Err(WorkflowValidationError::DescriptionTooLong);
    }
    if tags.len() > 12 {
        return Err(WorkflowValidationError::TooManyTags);
    }
    if tags.iter().any(|tag| tag.chars().count() > 32) {
        return Err(WorkflowValidationError::TagTooLong);
    }
    if steps.is_empty() {
        return Err(WorkflowValidationError::EmptySteps);
    }
    if steps.len() > 40 {
        return Err(WorkflowValidationError::TooManySteps);
    }
    for step in steps {
        if step.command.trim().is_empty() {
            return Err(WorkflowValidationError::EmptyStepCommand);
        }
        if step.command.chars().count() > 8_000 {
            return Err(WorkflowValidationError::StepCommandTooLong);
        }
        if step.command.len() > 32_000 {
            return Err(WorkflowValidationError::StepCommandBytesTooLong);
        }
        if step
            .command
            .chars()
            .any(|character| matches!(character, '\r' | '\0' | '\u{1b}'))
        {
            return Err(WorkflowValidationError::StepCommandControlCharacter);
        }
    }
    Ok(())
}
