//! Following the terminal's folder uses only what the session already reports; startup files on the
//! server are not changed.

use gpui_kit::Context;
use dustterm_domain::files::FileEndpoint;

use super::FilesPane;

impl FilesPane {
    pub(crate) fn set_follow_terminal_directory(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if enabled
            && (self.current_terminal_binding.is_none()
                || !self.compact_layout
                || !matches!(
                    self.current_terminal_endpoint.as_ref(),
                    Some(FileEndpoint::Remote { .. })
                ))
        {
            return;
        }
        if self.follow_terminal_directory == enabled {
            return;
        }
        self.follow_terminal_directory = enabled;
        if enabled {
            if let Some(endpoint) = self.current_terminal_endpoint.clone() {
                let panel = &self.panels[1];
                if panel.endpoint != endpoint
                    || panel
                        .requested_endpoint
                        .as_ref()
                        .is_some_and(|pending| pending != &endpoint)
                    || panel.failed_directory.is_some()
                    || panel.listing.is_none()
                {
                    self.follow_terminal_directory_to(endpoint, false, cx);
                }
            }
        } else {
            self.cancel_terminal_directory_follow_request(cx);
        }
        cx.notify();
    }

    pub(super) fn follow_terminal_directory_to(
        &mut self,
        endpoint: FileEndpoint,
        arm_entrance: bool,
        cx: &mut Context<Self>,
    ) {
        if self.panels[1].loading && self.panels[1].requested_endpoint.as_ref() == Some(&endpoint) {
            return;
        }
        if arm_entrance {
            self.begin_target_data_entrance(endpoint.clone(), cx);
        }
        self.open_endpoint_on_side(1, endpoint, cx);
        self.terminal_directory_follow_generation = Some(self.panels[1].generation);
    }

    pub(super) fn cancel_terminal_directory_follow_request(&mut self, cx: &mut Context<Self>) {
        self.disarm_target_data_entrance(cx);
        let Some(generation) = self.terminal_directory_follow_generation.take() else {
            return;
        };
        let panel = &mut self.panels[1];
        if panel.generation != generation || !panel.loading {
            return;
        }
        panel.cancel_root_request_cancellation();
        panel.generation = panel.generation.wrapping_add(1);
        panel.loading = false;
        panel.requested_endpoint = None;
        panel.pending_selection = None;
        panel.tree.rebind_generation(panel.generation);
        panel.keyboard_focus.reset_for_directory(&panel.endpoint);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/files_directory_follow.rs"]
mod tests;
