//! Host key questions keep the original handshake; only a new unknown key may be saved and retried.

use gpui_kit::{AppContext as _, Context, Window};
use dustterm_application::AppError;
use dustterm_domain::{
    identity::{PaneId, TabId},
    sessions::{SessionTarget, SshSessionTarget},
};

use super::{
    RootView, RuntimePanePhase, TerminalTargetRequest, workspace_render::WorkspaceRenderEvent,
};
use crate::features::connections::host_key_dialog::{
    HostKeyDecision, open_host_key_dialog, record_and_verify_host_key,
};

pub(super) use crate::features::connections::host_key_dialog::{
    HostKeyIssue, host_key_issue_from_error as issue_from_error,
};

/// Only an explicit confirmation may store a key; closing the dialog never does.
fn confirmed_issue(issue: &HostKeyIssue, decision: HostKeyDecision) -> Option<&HostKeyIssue> {
    (decision == HostKeyDecision::TrustAndContinue).then_some(issue)
}

#[cfg(test)]
#[path = "../../tests/unit/root_host_key_wp3b.rs"]
mod tests;

#[derive(Clone)]
pub(super) struct HostKeyRetry {
    pub tab_id: TabId,
    pub pane_id: PaneId,
    pub generation: u64,
    pub target: SshSessionTarget,
    pub new_tab: bool,
    pub lease: Option<dustterm_application::platform::external_launch::ExternalTargetLease>,
    pub reconnect_binding: Option<dustterm_application::sessions::UiSessionBinding>,
}

pub(super) trait HostKeyRetryTarget: Clone + 'static {
    fn is_current(&self, root: &RootView, cx: &Context<RootView>) -> bool;
    fn resume(self, root: &mut RootView, window: &mut Window, cx: &mut Context<RootView>);
}

impl HostKeyRetryTarget for HostKeyRetry {
    fn is_current(&self, root: &RootView, _: &Context<RootView>) -> bool {
        host_key_retry_is_current(root, self)
    }

    fn resume(self, root: &mut RootView, window: &mut Window, cx: &mut Context<RootView>) {
        if let Some(binding) = self.reconnect_binding {
            root.resume_reconnect_after_host_trust(self.tab_id, self.pane_id, binding, window, cx);
        } else if root.workspace_runtime.pane(&self.pane_id).is_some() {
            root.handle_workspace_render_event(
                WorkspaceRenderEvent::RetryPane {
                    tab_id: self.tab_id,
                    pane_id: self.pane_id,
                },
                window,
                cx,
            );
        } else if self.new_tab {
            root.create_terminal_for_target(
                TerminalTargetRequest::RetryHost {
                    host_id: self.target.host_id.clone(),
                    target: SessionTarget::Ssh(self.target),
                    lease: self.lease,
                },
                window,
                cx,
            );
        }
    }
}

impl RootView {
    pub(super) fn present_host_key_issue(
        &mut self,
        issue: HostKeyIssue,
        retry: impl HostKeyRetryTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !retry.is_current(self, cx) {
            return;
        }
        self.host_key_generation = self.host_key_generation.wrapping_add(1).max(1);
        let generation = self.host_key_generation;
        if matches!(issue, HostKeyIssue::Changed(_)) {
            self.status = Some(crate::locale::text(
                "The server key changed. The connection is waiting for your decision.",
            ));
            cx.notify();
        }
        let challenge = issue.challenge();
        let root = cx.entity().downgrade();
        open_host_key_dialog(challenge, window, cx, move |decision, window, app| {
            let Some(root) = root.upgrade() else {
                return;
            };
            root.update(app, |root, cx| {
                if root.host_key_generation != generation {
                    return;
                }
                if let Some(issue) = confirmed_issue(&issue, decision) {
                    root.trust_host_key(issue.clone(), retry.clone(), generation, window, cx);
                } else {
                    root.host_key_generation = root.host_key_generation.wrapping_add(1).max(1);
                }
            });
        });
    }

    fn trust_host_key(
        &mut self,
        issue: HostKeyIssue,
        retry: impl HostKeyRetryTarget,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(known_hosts) = self.services.known_hosts.clone() else {
            self.status = Some(crate::locale::text(
                "Known-hosts storage is unavailable; the connection was not resumed.",
            ));
            cx.notify();
            return;
        };
        if !retry.is_current(self, cx) {
            self.status = Some(crate::locale::text(
                "The connection target changed; the host key was not stored.",
            ));
            cx.notify();
            return;
        }
        let executor = self.services.executor.clone();
        let window_handle = window.window_handle();
        cx.spawn(async move |root, cx| {
            let result = executor
                .run(move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled("Host fingerprint confirmation was cancelled"));
                    }
                    record_and_verify_host_key(known_hosts.as_ref(), &issue).await
                })
                .await;
            let _ = cx.update_window(window_handle, |_, window, app| {
                let _ = root.update(app, |root, cx| {
                    if root.host_key_generation != generation { return; }
                    if !retry.is_current(root, cx) {
                        root.status = Some(match &result {
                            Ok(()) => crate::locale::text("The host key was stored, but the connection target changed and was not resumed."),
                            Err(error) => crate::locale::static_text(error.public_message()).to_owned().into(),
                        });
                        cx.notify();
                        return;
                    }
                    root.host_key_generation = root.host_key_generation.wrapping_add(1).max(1);
                    match result {
                        Ok(()) => retry.resume(root, window, cx),
                        Err(error) => {
                            root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
    }
}

fn host_key_retry_is_current(root: &RootView, retry: &HostKeyRetry) -> bool {
    if root.host_shutdown_requested
        || root.pending_quit_intent.is_some()
        || root.quit_ready_intent.is_some()
    {
        return false;
    }
    match root.workspace_runtime.pane(&retry.pane_id) {
        Some(pane) if retry.reconnect_binding.is_some() => {
            let Some(binding) = retry.reconnect_binding.as_ref() else {
                return false;
            };
            pane.tab_id == retry.tab_id
                && pane.phase == RuntimePanePhase::Ready
                && pane.session_id.as_ref() == Some(&binding.session_id)
                && pane.target.as_ref() == Some(&SessionTarget::Ssh(retry.target.clone()))
                && root
                    .terminal_view_bindings
                    .get(&binding.session_id)
                    .is_none_or(|current| current == binding)
        }
        Some(pane) => {
            pane.tab_id == retry.tab_id
                && pane.phase == RuntimePanePhase::RestoreFailed
                && root.workspace_restore_generations.get(&retry.pane_id) == Some(&retry.generation)
        }
        None => retry.new_tab && !root.is_creating_session,
    }
}
