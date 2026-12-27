//! Sends a single command and records it in the history.

use dustterm_domain::{
    commands::{CommandHistoryRecordRequest, CommandHistorySource, CommandHistoryTarget},
    sessions::{SessionLifecycle, SessionOwner, SessionTarget},
};
use tokio_util::sync::CancellationToken;

use crate::sessions::{UiCommandLineRequest, UiSessionBinding};

use super::{AppError, AppResult, CommandsService};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandExecutionReceipt {
    pub sent: bool,
    pub completion_tracked: bool,
    pub history_recorded: Option<bool>,
    pub history_skip_reason: Option<String>,
    pub history_error_code: Option<super::PublicErrorCode>,
}

impl CommandsService {
    pub async fn send_ui_command(
        &self,
        binding: UiSessionBinding,
        command: String,
        record: bool,
        cancellation: CancellationToken,
    ) -> AppResult<CommandExecutionReceipt> {
        validate_command_text(&command)?;
        if !matches!(&binding.owner, SessionOwner::Ui { .. }) {
            return Err(AppError::conflict("Command input must be bound to a visible pane"));
        }
        let session_id = binding.session_id.clone();
        let _command_guard = tokio::select! {
            _ = cancellation.cancelled() => return Err(AppError::cancelled("Sending the command was cancelled")),
            guard = self.command_coordinator.acquire(&session_id) => guard,
        };
        let session = self.session_info(session_id.clone()).await?;
        if session.lifecycle != SessionLifecycle::Running || session.owner != binding.owner {
            return Err(AppError::conflict("The chosen terminal session cannot run commands right now"));
        }
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Sending the command was cancelled; the terminal has not accepted this write"));
        }

        self.sessions
            .submit_ui_command_line(UiCommandLineRequest {
                binding,
                command: command.clone(),
            })
            .await?;

        let history = self
            .record_history(CommandHistoryRecordRequest {
                command,
                source: CommandHistorySource::User,
                target: history_target(&session.target),
                record: Some(record),
                session_id: Some(session.session_id),
                pane_id: owner_pane(&session.owner),
                tab_id: owner_tab(&session.owner),
                profile_id: None,
                remote_host_id: target_host(&session.target),
                cwd: target_cwd(&session.target),
                shell: local_shell(&session.target),
            })
            .await;
        Ok(match history {
            Ok(result) => CommandExecutionReceipt {
                sent: true,
                completion_tracked: false,
                history_recorded: Some(result.recorded),
                history_skip_reason: result.skip_reason,
                history_error_code: None,
            },
            Err(error) => CommandExecutionReceipt {
                sent: true,
                completion_tracked: false,
                history_recorded: None,
                history_skip_reason: None,
                history_error_code: Some(error.public_code()),
            },
        })
    }
}

fn validate_command_text(command: &str) -> AppResult<()> {
    if command.trim().is_empty() || command.chars().count() > 16_000 || command.contains('\0') {
        return Err(AppError::invalid("The command is empty or too long"));
    }
    Ok(())
}

pub(super) fn history_target(target: &SessionTarget) -> CommandHistoryTarget {
    match target {
        SessionTarget::Local(_) => CommandHistoryTarget::Local,
        SessionTarget::Ssh(_) => CommandHistoryTarget::Ssh,
        SessionTarget::Telnet(_) => CommandHistoryTarget::Telnet,
        SessionTarget::Serial(_) => CommandHistoryTarget::Serial,
        SessionTarget::Container(_) => CommandHistoryTarget::Container,
    }
}

pub(super) fn owner_pane(owner: &SessionOwner) -> Option<dustterm_domain::identity::PaneId> {
    match owner {
        SessionOwner::Ui { pane_id, .. } => Some(pane_id.clone()),
        SessionOwner::Service { .. } => None,
    }
}

pub(super) fn owner_tab(owner: &SessionOwner) -> Option<dustterm_domain::identity::TabId> {
    match owner {
        SessionOwner::Ui { tab_id, .. } => Some(tab_id.clone()),
        SessionOwner::Service { .. } => None,
    }
}

pub(super) fn target_host(target: &SessionTarget) -> Option<dustterm_domain::identity::HostId> {
    match target {
        SessionTarget::Ssh(target) => Some(target.host_id.clone()),
        SessionTarget::Container(target) => target.host_id.clone(),
        SessionTarget::Local(_) | SessionTarget::Telnet(_) | SessionTarget::Serial(_) => None,
    }
}

pub(super) fn target_cwd(target: &SessionTarget) -> Option<String> {
    match target {
        SessionTarget::Local(target) => target.working_directory.as_ref(),
        SessionTarget::Ssh(target) => target.working_directory.as_ref(),
        SessionTarget::Telnet(_) | SessionTarget::Serial(_) | SessionTarget::Container(_) => None,
    }
    .map(|path| path.to_string_lossy().into_owned())
}

pub(super) fn local_shell(target: &SessionTarget) -> Option<String> {
    let SessionTarget::Local(target) = target else {
        return None;
    };
    Some(
        std::path::Path::new(target.program.as_os_str())
            .file_name()
            .unwrap_or(target.program.as_os_str())
            .to_string_lossy()
            .into_owned(),
    )
}
