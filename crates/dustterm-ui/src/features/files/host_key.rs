//! The file tree and the root folder continue once after a host key question.

use super::*;
use crate::features::connections::host_key_dialog::host_key_issue_from_error;

#[derive(Clone, Copy)]
pub(super) enum DirectoryReadAttempt {
    Initial,
    AfterTrust,
}

impl DirectoryReadAttempt {
    pub(super) fn failure(
        self,
        endpoint: &FileEndpoint,
        error: &AppError,
    ) -> (String, Option<HostKeyIssue>) {
        let issue = matches!(endpoint, FileEndpoint::Remote { .. })
            .then(|| host_key_issue_from_error(error))
            .flatten();
        let message = match &issue {
            Some(HostKeyIssue::Changed(_)) => {
                locale::text("The server key changed. The directory was not opened.").to_string()
            }
            Some(HostKeyIssue::Unknown(_)) => {
                locale::text("The host key is unverified. The directory was not opened.")
                    .to_string()
            }
            None => localized_error(error),
        };
        (
            message,
            if matches!(self, Self::Initial) {
                issue
            } else {
                None
            },
        )
    }
}

impl FilesPane {
    pub(super) fn emit_host_key_challenge(
        &mut self,
        side: usize,
        generation: u64,
        endpoint: FileEndpoint,
        issue: HostKeyIssue,
        cx: &mut Context<Self>,
    ) {
        if let Some(side) = FilePaneSide::from_index(side) {
            self.panels[side.index()].host_key_endpoint = Some(endpoint.clone());
            cx.emit(FilesPaneEvent::HostKeyChallenge {
                side,
                generation,
                endpoint,
                issue,
            });
        }
    }

    pub(crate) fn host_key_challenge_is_current(
        &self,
        side: FilePaneSide,
        generation: u64,
        endpoint: &FileEndpoint,
    ) -> bool {
        let panel = &self.panels[side.index()];
        panel.generation == generation && panel.host_key_endpoint.as_ref() == Some(endpoint)
    }

    pub(crate) fn retry_after_host_trust(
        &mut self,
        side: FilePaneSide,
        generation: u64,
        endpoint: FileEndpoint,
        cx: &mut Context<Self>,
    ) {
        if !self.host_key_challenge_is_current(side, generation, &endpoint) {
            return;
        }
        let side = side.index();
        self.panels[side].host_key_endpoint = None;
        if self.panels[side].failed_directory.as_ref() == Some(&endpoint) {
            self.read_panel_directory(side, endpoint, DirectoryReadAttempt::AfterTrust, cx);
        } else {
            self.read_tree_directory(side, endpoint, DirectoryReadAttempt::AfterTrust, cx);
        }
    }
}
