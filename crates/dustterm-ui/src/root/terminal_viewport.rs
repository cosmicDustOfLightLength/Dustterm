//! Scrolling of the terminal view.

use gpui_kit::{Context, Window};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::sessions::SessionOwner;
use dustterm_terminal::snapshot::RenderSnapshot;

use super::{CenterPanel, RootView, RuntimePanePhase, SessionCommand};

pub(super) fn copy_frame_matches(captured: &RenderSnapshot, current: &RenderSnapshot) -> bool {
    captured.session_id == current.session_id
        && captured.revision == current.revision
        && captured.grid_epoch == current.grid_epoch
        && captured.size == current.size
        && captured.scroll_origin == current.scroll_origin
        && captured.scrollback_offset == current.scrollback_offset
}

pub(super) async fn verify_live_copy_frame(
    sessions: &dyn dustterm_application::SessionService,
    binding: &UiSessionBinding,
    captured: &RenderSnapshot,
) -> dustterm_application::AppResult<()> {
    match sessions
        .render_snapshot_ui(binding.clone(), Default::default())
        .await
    {
        Ok(current) if copy_frame_matches(captured, &current) => return Ok(()),
        Err(error) if error.public_code() != dustterm_application::PublicErrorCode::Cancelled => {
            return Err(error);
        }
        _ => {}
    }
    Err(dustterm_application::AppError::conflict(
        "The terminal content or viewport changed; copying was cancelled.",
    ))
}

impl RootView {
    pub(crate) fn focus_terminal_history_target(
        &mut self,
        binding: &UiSessionBinding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.terminal_snapshot_for_binding(binding).is_none()
            || self.pane_input_handlers.contains_key(&binding.session_id)
        {
            return false;
        }
        match &binding.owner {
            SessionOwner::Ui { tab_id, pane_id } => {
                self.focus_workspace_pane(tab_id.clone(), pane_id.clone(), window, cx);
            }
            SessionOwner::Service { .. } => return false,
        }
        window.focus(&self.focus_handle, cx);
        self.set_reported_focus_session(None, cx);
        self.cancel_unfocused_pane_compositions(window, cx);
        true
    }

    pub(crate) fn handle_terminal_viewport_scroll(
        &mut self,
        binding: UiSessionBinding,
        offset: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        self.terminal_snapshot_for_binding(&binding).is_some()
            && self.enqueue_session_command(SessionCommand::ScrollTo { binding, offset }, cx)
    }

    pub(crate) fn terminal_snapshot_for_binding(
        &self,
        binding: &UiSessionBinding,
    ) -> Option<&RenderSnapshot> {
        if self.terminal_view_bindings.get(&binding.session_id) != Some(binding) {
            return None;
        }
        let snapshot = match &binding.owner {
            SessionOwner::Ui { tab_id, pane_id } => {
                let active = self.center_panel == CenterPanel::Terminal
                    && self
                        .workspace_controller
                        .as_ref()
                        .is_some_and(|controller| {
                            controller.snapshot().active_tab_id.as_ref() == Some(tab_id)
                        });
                if !active {
                    return None;
                }
                let pane = self.workspace_runtime.pane(pane_id)?;
                if (pane.phase != RuntimePanePhase::Ready
                    && !self
                        .workspace_runtime
                        .close_failed_history_binding_matches(pane_id, binding))
                    || pane.tab_id != *tab_id
                    || pane.session_id.as_ref() != Some(&binding.session_id)
                {
                    return None;
                }
                pane.snapshot.as_ref()
            }
            SessionOwner::Service { .. } => None,
        };
        snapshot.filter(|snapshot| snapshot.session_id == binding.session_id)
    }
}
