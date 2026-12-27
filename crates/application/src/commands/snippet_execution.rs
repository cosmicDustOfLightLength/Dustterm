//! Sends and runs snippets on a fixed terminal, with tracking until they finish.

use std::{collections::BTreeMap, fmt, sync::Arc, time::Duration};

use dustterm_domain::{
    commands::{
        CommandHistoryRecordRequest, CommandHistoryRecordResult, CommandHistorySource,
        SnippetApplicabilityStatus, SnippetDefinition, SnippetPreferenceKey, SnippetRisk,
        SnippetUsageAction, SnippetUsageReceipt, SnippetUsageRecordRequest,
        assess_snippet_applicability,
    },
    preferences::ConfigRevision,
    sessions::{SessionInfo, SessionLifecycle, SessionOwner, SessionTarget},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::{
    AppError, AppResult, PublicErrorCode,
    commands::execution::{
        history_target, local_shell, owner_pane, owner_tab, target_cwd, target_host,
    },
    commands::{
        CommandsService, SnippetCatalogRevision, SnippetExecutionCatalogSnapshot,
        SnippetRenderDialect, SnippetRenderResult,
    },
    sessions::{
        SessionFilter, SessionService, ShellCommandOutcome, ShellCommandRequest,
        TerminalCommandAvailability, TerminalCommandContext, TerminalCommandContextVersion,
        TerminalCommandUnavailableReason, TerminalInputEvent, UiInputProjection, UiSessionBinding,
        UiSnippetCommandLineRequest, UiTerminalInputRequest,
    },
};

const SNIPPET_RUN_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnippetRunTargetSummary {
    Local,
    Ssh,
    Container,
    Telnet,
    Serial,
}

#[derive(Clone)]
pub struct SnippetRunConfirmationInfo {
    pub key: SnippetPreferenceKey,
    pub title: String,
    pub session_id: dustterm_domain::identity::SessionId,
    pub owner: SessionOwner,
    pub risk: SnippetRisk,
    pub sensitive: bool,
    pub requires_confirmation: bool,
    pub target: SnippetRunTargetSummary,
    pub command_preview: String,
}

impl fmt::Debug for SnippetRunConfirmationInfo {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SnippetRunConfirmationInfo")
            .field("key", &self.key)
            .field("title", &self.title)
            .field("session_id", &self.session_id)
            .field("owner", &self.owner)
            .field("risk", &self.risk)
            .field("sensitive", &self.sensitive)
            .field("requires_confirmation", &self.requires_confirmation)
            .field("target", &self.target)
            .field("command_preview_bytes", &self.command_preview.len())
            .finish()
    }
}

pub struct SnippetRunPreparation {
    pub key: SnippetPreferenceKey,
    pub binding: UiSessionBinding,
    pub variables: BTreeMap<String, String>,
    pub record_history: bool,
}

impl fmt::Debug for SnippetRunPreparation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SnippetRunPreparation")
            .field("key", &self.key)
            .field("binding", &self.binding)
            .field("variable_names", &self.variables.keys().collect::<Vec<_>>())
            .field("record_history", &self.record_history)
            .finish()
    }
}

pub struct SnippetRunPlan {
    plan_id: Uuid,
    snapshot: SnippetExecutionCatalogSnapshot,
    binding: UiSessionBinding,
    target: SessionTarget,
    dialect: SnippetRenderDialect,
    variables: BTreeMap<String, String>,
    command: String,
    record_history: bool,
    confirmation: SnippetRunConfirmationInfo,
}

impl fmt::Debug for SnippetRunPlan {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SnippetRunPlan")
            .field("key", &self.snapshot.key)
            .field("revision", &self.snapshot.revision)
            .field("binding", &self.binding)
            .field("risk", &self.confirmation.risk)
            .field("sensitive", &self.confirmation.sensitive)
            .field("command_bytes", &self.command.len())
            .field("record_history", &self.record_history)
            .finish_non_exhaustive()
    }
}

impl Drop for SnippetRunPlan {
    fn drop(&mut self) {
        for value in self.variables.values_mut() {
            value.zeroize();
        }
        self.command.zeroize();
        self.snapshot.definition.command.zeroize();
        self.confirmation.command_preview.zeroize();
    }
}

impl SnippetRunPlan {
    pub fn confirmation(&self) -> &SnippetRunConfirmationInfo {
        &self.confirmation
    }

    pub fn confirm(&self) -> SnippetRunConfirmation {
        SnippetRunConfirmation {
            plan_id: self.plan_id,
        }
    }
}

#[derive(Debug)]
pub struct SnippetFillPlan {
    plan: SnippetRunPlan,
    context: TerminalCommandContextVersion,
}

pub struct SnippetRunConfirmation {
    plan_id: Uuid,
}

impl fmt::Debug for SnippetRunConfirmation {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SnippetRunConfirmation([redacted])")
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SnippetRunUsage {
    Recorded(SnippetUsageReceipt),
    NotRecorded { error_code: PublicErrorCode },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SnippetRunHistory {
    NotRequested,
    SkippedSensitive,
    Evaluated(Arc<CommandHistoryRecordResult>),
    Failed { error_code: PublicErrorCode },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SnippetRunResult {
    Finished {
        command_id: String,
        exit_code: i32,
        usage: SnippetRunUsage,
        history: SnippetRunHistory,
    },
    Unknown {
        command_id: String,
        reason: crate::sessions::ShellCommandUnknownReason,
    },
}

pub struct SnippetExecutionService {
    commands: Arc<CommandsService>,
    sessions: Arc<dyn SessionService>,
}

impl SnippetExecutionService {
    pub fn new(commands: Arc<CommandsService>, sessions: Arc<dyn SessionService>) -> Self {
        Self { commands, sessions }
    }

    pub async fn fill_direct(
        &self,
        rendered: SnippetRenderResult,
        binding: UiSessionBinding,
        cancellation: CancellationToken,
    ) -> AppResult<TerminalCommandContext> {
        let command = Zeroizing::new(rendered.command);
        let command = command.trim();
        if command.is_empty() || command.contains(['\r', '\n']) {
            return Err(AppError::invalid("Fill-in supports only a non-empty single-line command"));
        }
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Filling in the snippet was cancelled"));
        }
        if !matches!(&binding.owner, SessionOwner::Ui { .. }) {
            return Err(AppError::conflict("The snippet target is not a visible terminal"));
        }
        let session = self
            .sessions
            .list(SessionFilter::default())
            .await?
            .into_iter()
            .find(|session| session.session_id == binding.session_id)
            .ok_or_else(|| AppError::not_found("The chosen terminal session does not exist"))?;
        if session.lifecycle != SessionLifecycle::Running || session.owner != binding.owner {
            return Err(AppError::conflict("The snippet's target session changed or was closed"));
        }
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Filling in the snippet was cancelled"));
        }
        self.sessions
            .write_ui_input(UiTerminalInputRequest {
                binding,
                expected_context: None,
                projection: UiInputProjection::Tracked,
                event: TerminalInputEvent::Paste(command.to_string()),
            })
            .await
    }

    pub async fn send_direct(
        &self,
        rendered: SnippetRenderResult,
        binding: UiSessionBinding,
        record_history: bool,
        cancellation: CancellationToken,
    ) -> AppResult<SnippetRunHistory> {
        let SnippetRenderResult { command, sensitive } = rendered;
        let command = Zeroizing::new(command);
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Sending the snippet was cancelled"));
        }
        if !matches!(&binding.owner, SessionOwner::Ui { .. }) {
            return Err(AppError::conflict("The snippet target is not a visible terminal"));
        }
        let session = self
            .sessions
            .list(SessionFilter::default())
            .await?
            .into_iter()
            .find(|session| session.session_id == binding.session_id)
            .ok_or_else(|| AppError::not_found("The chosen terminal session does not exist"))?;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Sending the snippet was cancelled"));
        }
        if session.lifecycle != SessionLifecycle::Running || session.owner != binding.owner {
            return Err(AppError::conflict("The snippet's target session changed or was closed"));
        }

        if command.trim().is_empty() {
            return Err(AppError::invalid("Snippet command is empty"));
        }
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Sending the snippet was cancelled"));
        }
        self.sessions
            .submit_ui_snippet_command_line(UiSnippetCommandLineRequest {
                binding,
                command: command.to_string(),
            })
            .await?;

        let history = if !record_history {
            SnippetRunHistory::NotRequested
        } else if sensitive {
            SnippetRunHistory::SkippedSensitive
        } else {
            match self
                .commands
                .record_history(CommandHistoryRecordRequest {
                    command: command.to_string(),
                    source: CommandHistorySource::Snippet,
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
                .await
            {
                Ok(result) => SnippetRunHistory::Evaluated(Arc::new(result)),
                Err(error) => SnippetRunHistory::Failed {
                    error_code: error.public_code(),
                },
            }
        };
        Ok(history)
    }

    pub async fn prepare_run(&self, request: SnippetRunPreparation) -> AppResult<SnippetRunPlan> {
        if !matches!(&request.binding.owner, SessionOwner::Ui { .. }) {
            return Err(AppError::conflict("A snippet can run only in an explicitly bound, visible terminal"));
        }
        let snapshot = self
            .commands
            .get_snippet_execution_snapshot(request.key.clone())
            .await?
            .ok_or_else(|| AppError::not_found("The snippet catalog item does not exist"))?;
        if snapshot.key != request.key {
            return Err(AppError::conflict("The snippet catalog identity does not match the request"));
        }

        let (session, context, dialect) = self
            .resolve_ui_binding(&request.binding, None, None)
            .await?;
        ensure_snippet_applicability(&snapshot, Some(context.shell_dialect))?;
        let rendered = self
            .commands
            .render_snippet_for_binding(&snapshot.definition, &request.binding, &request.variables)
            .await?;
        let sensitive = rendered.sensitive;
        let risk = snapshot.definition.risk;
        let requires_confirmation = requires_confirmation(risk, sensitive);
        let preview = if sensitive {
            snapshot.definition.command.clone()
        } else {
            rendered.command.clone()
        };
        let confirmation = SnippetRunConfirmationInfo {
            key: snapshot.key.clone(),
            title: snapshot.definition.title.clone(),
            session_id: session.session_id.clone(),
            owner: session.owner.clone(),
            risk,
            sensitive,
            requires_confirmation,
            target: target_summary(&session.target),
            command_preview: preview,
        };
        let SnippetRunPreparation {
            key: _,
            binding,
            variables,
            record_history,
        } = request;
        let plan = SnippetRunPlan {
            plan_id: Uuid::new_v4(),
            snapshot,
            binding,
            target: session.target,
            dialect,
            variables,
            command: rendered.command,
            record_history,
            confirmation,
        };
        Ok(plan)
    }

    pub async fn prepare_fill(
        &self,
        request: SnippetRunPreparation,
        expected_definition: SnippetDefinition,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<SnippetFillPlan> {
        let plan = self.prepare_run(request).await?;
        let revision_matches = match (&plan.snapshot.revision, expected_revision) {
            (SnippetCatalogRevision::User(actual), Some(expected)) => *actual == expected,
            (SnippetCatalogRevision::Builtin { .. }, None) => true,
            _ => false,
        };
        if plan.snapshot.definition != expected_definition || !revision_matches {
            return Err(AppError::conflict(
                "The snippet changed before it was filled in; select it again and check",
            ));
        }
        if plan.command.is_empty() || plan.command.chars().any(char::is_control) {
            return Err(AppError::invalid(
                "Fill-in supports only single-line commands; use the run preview for multi-line content",
            ));
        }
        let (_, context, _) = self
            .resolve_ui_binding(&plan.binding, Some(&plan.target), Some(plan.dialect))
            .await?;
        Ok(SnippetFillPlan {
            plan,
            context: context.version(),
        })
    }

    pub async fn fill(
        &self,
        fill: SnippetFillPlan,
        cancellation: CancellationToken,
    ) -> AppResult<TerminalCommandContext> {
        let plan = &fill.plan;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Filling in the snippet was cancelled"));
        }
        let current = self
            .commands
            .get_snippet_execution_snapshot(plan.snapshot.key.clone())
            .await?
            .ok_or_else(|| AppError::not_found("The snippet no longer exists"))?;
        if !same_catalog_snapshot(&plan.snapshot, &current) {
            return Err(AppError::conflict("The snippet changed while it was being filled in; check it again"));
        }
        let (_, context, _) = self
            .resolve_ui_binding(&plan.binding, Some(&plan.target), Some(plan.dialect))
            .await?;
        if context.version() != fill.context {
            return Err(AppError::conflict(
                "The terminal input changed while filling in; check the terminal and fill in again",
            ));
        }
        let mut rendered = self
            .commands
            .render_snippet_for_binding(&plan.snapshot.definition, &plan.binding, &plan.variables)
            .await?;
        let matches =
            rendered.command == plan.command && rendered.sensitive == plan.confirmation.sensitive;
        rendered.command.zeroize();
        if !matches {
            return Err(AppError::conflict("The resolved snippet changed; check it again"));
        }
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Filling in the snippet was cancelled"));
        }
        self.sessions
            .write_ui_input(UiTerminalInputRequest {
                binding: plan.binding.clone(),
                expected_context: Some(fill.context),
                projection: UiInputProjection::Tracked,
                event: TerminalInputEvent::Paste(plan.command.clone()),
            })
            .await
    }

    pub async fn run(
        &self,
        plan: SnippetRunPlan,
        confirmation: Option<SnippetRunConfirmation>,
        cancellation: CancellationToken,
    ) -> AppResult<SnippetRunResult> {
        validate_confirmation(&plan, confirmation.as_ref())?;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Running the snippet was cancelled"));
        }

        let current = self
            .commands
            .get_snippet_execution_snapshot(plan.snapshot.key.clone())
            .await?
            .ok_or_else(|| AppError::not_found("The snippet no longer exists"))?;
        if !same_catalog_snapshot(&plan.snapshot, &current) {
            return Err(AppError::conflict("The snippet changed after confirmation; preview it again"));
        }

        let (_, before_context, current_dialect) = self
            .resolve_ui_binding(&plan.binding, Some(&plan.target), Some(plan.dialect))
            .await?;
        ensure_snippet_applicability(&plan.snapshot, Some(before_context.shell_dialect))?;
        let mut rendered = self
            .commands
            .render_snippet_for_binding(&plan.snapshot.definition, &plan.binding, &plan.variables)
            .await?;
        let rendered_matches = rendered.sensitive == plan.confirmation.sensitive
            && rendered.command == plan.command
            && current_dialect == plan.dialect;
        rendered.command.zeroize();
        if !rendered_matches {
            return Err(AppError::conflict(
                "The snippet target or shell dialect changed; preview it again",
            ));
        }
        let (session, after_context, after_dialect) = self
            .resolve_ui_binding(&plan.binding, Some(&plan.target), Some(plan.dialect))
            .await?;
        if before_context != after_context || after_dialect != plan.dialect {
            return Err(AppError::conflict("The snippet target state changed before the commit"));
        }
        ensure_snippet_applicability(&plan.snapshot, Some(after_context.shell_dialect))?;

        let command_id = Uuid::new_v4().to_string();
        let request = ShellCommandRequest {
            session_id: plan.binding.session_id.clone(),
            expected_ui_binding: Some(plan.binding.clone()),
            command_id: command_id.clone(),
            command: plan.command.clone(),
            timeout: SNIPPET_RUN_TIMEOUT,
        };
        let outcome = self
            .sessions
            .execute_shell_command(request, cancellation)
            .await?;
        match outcome {
            ShellCommandOutcome::Finished {
                command_id: reported_command_id,
                exit_code,
            } => {
                if reported_command_id != command_id {
                    return Err(AppError::outcome_unknown(
                        "The terminal command receipt does not match this snippet request",
                    ));
                }
                let history = self.record_finished_history(&plan, &session).await;
                let usage = match self
                    .commands
                    .record_snippet_usage(SnippetUsageRecordRequest {
                        receipt_id: command_id.clone(),
                        key: plan.snapshot.key.clone(),
                        action: SnippetUsageAction::Run,
                    })
                    .await
                {
                    Ok(receipt) => SnippetRunUsage::Recorded(receipt),
                    Err(error) => SnippetRunUsage::NotRecorded {
                        error_code: error.public_code(),
                    },
                };
                Ok(SnippetRunResult::Finished {
                    command_id,
                    exit_code,
                    usage,
                    history,
                })
            }
            ShellCommandOutcome::Unknown {
                command_id: reported_command_id,
                reason,
            } => {
                if reported_command_id != command_id {
                    return Err(AppError::outcome_unknown(
                        "The unknown terminal result does not match this snippet request",
                    ));
                }
                Ok(SnippetRunResult::Unknown { command_id, reason })
            }
        }
    }

    async fn record_finished_history(
        &self,
        plan: &SnippetRunPlan,
        session: &SessionInfo,
    ) -> SnippetRunHistory {
        if !plan.record_history {
            return SnippetRunHistory::NotRequested;
        }
        if plan.confirmation.sensitive {
            return SnippetRunHistory::SkippedSensitive;
        }
        match self
            .commands
            .record_history(CommandHistoryRecordRequest {
                command: plan.command.clone(),
                source: CommandHistorySource::Snippet,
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
            .await
        {
            Ok(result) => SnippetRunHistory::Evaluated(Arc::new(result)),
            Err(error) => SnippetRunHistory::Failed {
                error_code: error.public_code(),
            },
        }
    }

    async fn resolve_ui_binding(
        &self,
        binding: &UiSessionBinding,
        expected_target: Option<&SessionTarget>,
        expected_dialect: Option<SnippetRenderDialect>,
    ) -> AppResult<(
        SessionInfo,
        crate::sessions::TerminalCommandContext,
        SnippetRenderDialect,
    )> {
        if !matches!(&binding.owner, SessionOwner::Ui { .. }) {
            return Err(AppError::conflict("The snippet target is not a visible terminal"));
        }
        let session = self
            .sessions
            .list(SessionFilter::default())
            .await?
            .into_iter()
            .find(|session| session.session_id == binding.session_id)
            .ok_or_else(|| AppError::not_found("The chosen terminal session does not exist"))?;
        if session.lifecycle != SessionLifecycle::Running
            || session.owner != binding.owner
            || expected_target.is_some_and(|target| target != &session.target)
        {
            return Err(AppError::conflict("The snippet's target session changed or was closed"));
        }
        let context = self
            .sessions
            .terminal_command_context(binding.session_id.clone())
            .await?;
        if context.session_id != binding.session_id
            || context.owner != binding.owner
            || context.session_generation != binding.session_generation
        {
            return Err(AppError::conflict("The snippet target binding or session generation changed"));
        }
        if let TerminalCommandAvailability::Unavailable(reason) = context.availability {
            let message = match reason {
                TerminalCommandUnavailableReason::NonUiOwner => "The snippet target is not a visible terminal",
                TerminalCommandUnavailableReason::SessionNotRunning => "The snippet's target session is not running",
                TerminalCommandUnavailableReason::ShellIntegrationDisabled => {
                    "Terminal shell integration is off; the command prompt cannot be confirmed safely"
                }
                TerminalCommandUnavailableReason::ShellIntegrationNotObserved => {
                    "The terminal's shell integration is not confirmed yet; wait for the prompt state"
                }
                TerminalCommandUnavailableReason::PromptNotReady => {
                    "The terminal has no confirmed idle prompt; wait for the prompt and try again"
                }
                TerminalCommandUnavailableReason::AlternateScreen => {
                    "The terminal shows the alternate screen; the command prompt cannot be confirmed"
                }
                TerminalCommandUnavailableReason::UnsupportedShellDialect => {
                    "The command prompt of the current shell dialect cannot be confirmed safely"
                }
                TerminalCommandUnavailableReason::ExternalInputObserved => {
                    "External terminal input was detected; the command line state cannot be confirmed"
                }
                TerminalCommandUnavailableReason::InputWritePending => {
                    "The terminal input has no receipt yet; the command line state cannot be confirmed"
                }
                TerminalCommandUnavailableReason::UiInputProjectionInvalidated => {
                    "The terminal input state cannot be checked now; go to a new prompt and try again"
                }
                TerminalCommandUnavailableReason::ManagedCommandActive => {
                    "The terminal is running another managed command; wait until it ends and try again"
                }
            };
            return Err(AppError::conflict(message));
        }
        let dialect = SnippetRenderDialect::from_trusted_shell(context.shell_dialect)?;
        if expected_dialect.is_some_and(|expected| expected != dialect) {
            return Err(AppError::conflict("The snippet's shell dialect changed"));
        }
        Ok((session, context, dialect))
    }
}

fn requires_confirmation(risk: SnippetRisk, sensitive: bool) -> bool {
    sensitive || risk != SnippetRisk::Inspect
}

fn same_catalog_snapshot(
    expected: &SnippetExecutionCatalogSnapshot,
    actual: &SnippetExecutionCatalogSnapshot,
) -> bool {
    expected.key == actual.key
        && expected.revision == actual.revision
        && expected.definition == actual.definition
        && expected.platforms == actual.platforms
        && expected.shells == actual.shells
}

fn ensure_snippet_applicability(
    snapshot: &SnippetExecutionCatalogSnapshot,
    shell_dialect: Option<dustterm_domain::connections::RemoteShellDialect>,
) -> AppResult<()> {
    let assessment = assess_snippet_applicability(
        snapshot.key.origin,
        &snapshot.platforms,
        &snapshot.shells,
        shell_dialect,
    );
    if assessment.status == SnippetApplicabilityStatus::Incompatible {
        return Err(AppError::capability_not_supported(
            "The current shell is outside the shell range of this built-in snippet",
        ));
    }
    Ok(())
}

fn target_summary(target: &SessionTarget) -> SnippetRunTargetSummary {
    match target {
        SessionTarget::Local(_) => SnippetRunTargetSummary::Local,
        SessionTarget::Ssh(_) => SnippetRunTargetSummary::Ssh,
        SessionTarget::Container(_) => SnippetRunTargetSummary::Container,
        SessionTarget::Telnet(_) => SnippetRunTargetSummary::Telnet,
        SessionTarget::Serial(_) => SnippetRunTargetSummary::Serial,
    }
}

fn validate_confirmation(
    plan: &SnippetRunPlan,
    confirmation: Option<&SnippetRunConfirmation>,
) -> AppResult<()> {
    match (plan.confirmation.requires_confirmation, confirmation) {
        (true, None) => Err(AppError::conflict("Running this snippet needs explicit confirmation")),
        (true, Some(token)) | (false, Some(token)) if token.plan_id != plan.plan_id => {
            Err(AppError::conflict("The snippet confirmation does not belong to the current run plan"))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/snippet_execution.rs"]
mod tests;
