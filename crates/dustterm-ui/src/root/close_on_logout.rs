//! Closes the pane of an SSH session after `exit`, when the user turned that on in the settings.

use std::time::{Duration, Instant};

use dustterm_application::sessions::SessionFilter;
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::{SessionInfo, SessionLifecycle, SessionTarget},
};
use gpui_kit::{AppContext as _, Context, Window};

use super::{
    RootView,
    workspace_close::is_last_committed_workspace_pane,
    workspace_render::WorkspaceRenderEvent,
};
use crate::features::{workspace_panes::WorkspacePaneEvent, workspace_tabs::WorkspaceTabEvent};

/// A session that ends sooner, before the user pressed any key, did not start well, and its
/// message should stay on the screen.
const SHORTEST_SESSION: Duration = Duration::from_secs(2);

/// The shell ended by itself: a lost connection gives no exit code. `exit` repeats the code of the
/// command before it, so any code will do.
fn logged_out(session: &SessionInfo) -> bool {
    session.lifecycle == SessionLifecycle::Exited
        && matches!(&session.target, SessionTarget::Ssh(target) if target.command.is_none())
        && session
            .exit_status
            .as_ref()
            .is_some_and(|status| status.code.is_some() && status.signal.is_none())
}

impl RootView {
    pub(super) fn close_pane_after_logout(
        &self,
        tab_id: TabId,
        pane_id: PaneId,
        session_id: SessionId,
        opened: Instant,
        cx: &mut Context<Self>,
    ) {
        let wanted = self
            .settings_snapshot
            .as_ref()
            .is_some_and(|settings| settings.terminal.close_tab_on_logout);
        let started = opened.elapsed() >= SHORTEST_SESSION || self.typed_sessions.contains(&session_id);
        if !wanted || !started {
            return;
        }
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let ended = executor
                .run(move |_| async move {
                    sessions
                        .list(SessionFilter {
                            owner: None,
                            target: None,
                        })
                        .await
                })
                .await
                .is_ok_and(|sessions| {
                    sessions
                        .iter()
                        .any(|session| session.session_id == session_id && logged_out(session))
                });
            if !ended {
                return;
            }
            let _ = cx.update_window(window_handle, move |_, window, app| {
                let _ = this.update(app, |root, cx| {
                    root.close_ended_pane(tab_id, pane_id, window, cx);
                });
            });
        })
        .detach();
    }

    /// Nothing runs in this pane any more, so nobody is asked whether to close it.
    fn close_ended_pane(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let last = {
            let layout = self.workspace_controller.as_ref().and_then(|controller| {
                controller
                    .snapshot()
                    .terminal_tabs
                    .iter()
                    .find(|tab| tab.id() == &tab_id)
                    .and_then(|tab| tab.terminal_layout())
            });
            if layout.is_none() {
                return;
            }
            is_last_committed_workspace_pane(layout, &pane_id)
        };
        if last {
            self.handle_workspace_tab_event(&WorkspaceTabEvent::Close(tab_id), window, cx);
        } else {
            self.handle_workspace_render_event(
                WorkspaceRenderEvent::Pane {
                    tab_id,
                    event: WorkspacePaneEvent::Close(pane_id),
                },
                window,
                cx,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use dustterm_domain::{
        identity::HostId,
        sessions::{SessionExitStatus, SessionOwner, SshInitialCommand, SshSessionTarget, TerminalSize},
    };

    use super::*;

    #[test]
    fn only_the_end_of_a_remote_shell_counts_as_a_logout() {
        let target = SshSessionTarget {
            host_id: HostId::new(),
            working_directory: None,
            command: None,
        };
        let status = |code| {
            Some(SessionExitStatus {
                code,
                signal: None,
                success: code == Some(0),
            })
        };
        let mut session = SessionInfo {
            session_id: SessionId::new(),
            target: SessionTarget::Ssh(target.clone()),
            owner: SessionOwner::Ui {
                tab_id: TabId::new(),
                pane_id: PaneId::new(),
            },
            size: TerminalSize::default(),
            lifecycle: SessionLifecycle::Exited,
            exit_status: status(Some(0)),
        };
        assert!(logged_out(&session));
        session.exit_status = status(Some(127));
        assert!(logged_out(&session), "exit after a mistyped command");

        session.exit_status = status(None);
        assert!(!logged_out(&session), "the connection was lost");
        session.exit_status = status(Some(0));
        session.lifecycle = SessionLifecycle::Failed;
        assert!(!logged_out(&session));
        session.lifecycle = SessionLifecycle::Exited;
        session.target = SessionTarget::Ssh(SshSessionTarget {
            command: Some(SshInitialCommand::Shell("ls".to_owned())),
            ..target
        });
        assert!(!logged_out(&session), "the output of a command stays");
    }
}
