//! Draws the content in the centre.

use super::*;

impl RootView {
    pub(super) fn content_state_changed(
        &mut self,
        action: &crate::panels::content::ContentStateChanged,
        cx: &mut Context<Self>,
    ) {
        if self.host_shutdown_requested || !self.content_host.matches_identity(&action.identity) {
            return;
        }
        let tab_id = action.identity.scope();
        let result = self
            .content_host
            .snapshot(action.identity.scope(), cx)
            .and_then(|state| {
                self.workspace_controller
                    .as_mut()
                    .ok_or_else(|| dustterm_application::AppError::conflict("The workspace is not ready"))?
                    .update_content_tab_state(tab_id, state.version, state.value)
            });
        match result {
            Ok(true) => self.persist_workspace_snapshot(cx),
            Ok(false) => {}
            Err(error) => {
                self.content_failures.insert(
                    action.identity.scope().clone(),
                    crate::locale::static_text(error.public_message()).to_owned().into(),
                );
                self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                cx.notify();
            }
        }
    }

    pub(super) fn restore_active_content_tab(&mut self, cx: &mut Context<Self>) {
        if self.center_panel != CenterPanel::Contributed {
            return;
        }
        let tab_id = self.workspace_controller.as_ref().and_then(|controller| {
            let snapshot = controller.snapshot();
            snapshot.active_tab_id.as_ref().and_then(|id| {
                snapshot
                    .terminal_tabs
                    .iter()
                    .find(|tab| tab.id() == id)
                    .filter(|tab| matches!(tab, WorkspaceSessionTab::Extension { .. }))
                    .map(|tab| tab.id().clone())
            })
        });
        let Some(tab_id) = tab_id else {
            return;
        };
        self.active_content_scope =
            Some(tab_id.clone());
        let generation = self.surface_navigation_generation;
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(window_handle, move |_, window, app| {
                let _ = this.update(app, |root, cx| {
                    if root.center_panel == CenterPanel::Contributed
                        && root.surface_navigation_generation == generation
                        && !root.host_shutdown_requested
                        && root
                            .workspace_controller
                            .as_ref()
                            .is_some_and(|controller| {
                                controller.snapshot().active_tab_id.as_ref() == Some(&tab_id)
                            })
                    {
                        root.activate_workspace_tab_surface(&tab_id, false, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    pub fn open_content_tab(
        &mut self,
        request: &crate::panels::actions::OpenContentTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> dustterm_application::AppResult<TabId> {
        if self.host_shutdown_requested || self.tool_panel_overlay_focus_is_blocked(window, cx) {
            return Err(dustterm_application::AppError::conflict(
                "Finish the current action before opening a tab",
            ));
        }
        self.capture_content_tab_states(cx)?;
        let controller = self
            .workspace_controller
            .as_mut()
            .ok_or_else(|| dustterm_application::AppError::conflict("The workspace is not ready"))?;
        let tab_id = TabId::new();
        let mut snapshot = controller.snapshot().clone();
        snapshot.terminal_tabs.push(WorkspaceSessionTab::Extension {
            id: tab_id.clone(),
            tab_group_id: None,
            title: request.title.clone(),
            content_id: request.content_id.clone(),
            state_version: request.state_version,
            state: request.state.clone(),
            extra_fields: serde_json::Map::new(),
        });
        snapshot.active_tab_id = Some(tab_id.clone());
        snapshot.focused_pane_id = None;
        snapshot.selected_machine_id = None;
        controller.synchronize_snapshot(snapshot)?;
        self.activate_workspace_tab_surface(&tab_id, true, window, cx);
        self.persist_workspace_snapshot(cx);
        Ok(tab_id)
    }

    pub(super) fn begin_content_tab_close(
        &mut self,
        operation_id: String,
        tab_id: TabId,
        cx: &mut Context<Self>,
    ) {
        use crate::panels::content::ContentPhase;
        let scope = tab_id.clone();
        match self.content_host.phase(&scope) {
            None | Some(ContentPhase::Closed) => {
                self.complete_nonterminal_workspace_tab_close(operation_id, tab_id, cx);
                return;
            }
            Some(ContentPhase::Closing) => {
                self.complete_workspace_resource_failure(
                    &operation_id,
                    "The content instance is still closing; wait for the original action to finish.".into(),
                    cx,
                );
                return;
            }
            Some(ContentPhase::Open | ContentPhase::CloseFailed) => {}
        }
        let deadline = self.tab_close_deadline(&tab_id);
        let (token, close) = match self.content_host.begin_close(&scope, deadline, cx) {
            Ok(close) => close,
            Err(error) => {
                self.complete_workspace_resource_failure(
                    &operation_id,
                    crate::locale::static_text(error.public_message()).to_owned().into(),
                    cx,
                );
                return;
            }
        };
        let executor = self.services.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor.run(move |_| async move {
                dustterm_application::executor::await_until(deadline, "Close content instance", close).await
            }).await;
            let _ = this.update(cx, |root, cx| {
                let result = root.content_host.complete_close(token, result);
                let current = root.workspace_controller.as_ref()
                    .and_then(|controller| controller.pending_resource_operation())
                    .is_some_and(|operation| matches!(operation,
                        crate::features::workspace_controller::WorkspaceResourceOperation::CloseTab {
                            operation_id: current, tab, ..
                        } if current == &operation_id && tab.id() == &tab_id));
                if current {
                    match result {
                        Ok(()) => root.complete_nonterminal_workspace_tab_close(operation_id, tab_id, cx),
                        Err(error) => root.complete_workspace_resource_failure(
                            &operation_id, crate::locale::static_text(error.public_message()).to_owned().into(), cx,
                        ),
                    }
                }
            });
        }).detach();
    }

    pub(super) fn capture_content_tab_states(
        &mut self,
        cx: &mut Context<Self>,
    ) -> dustterm_application::AppResult<()> {
        use crate::panels::content::ContentPhase;
        let mut states = Vec::new();
        for scope in self.content_host.scopes() {
            if let tab_id = &scope
                && matches!(
                    self.content_host.phase(&scope),
                    Some(ContentPhase::Open | ContentPhase::CloseFailed)
                )
            {
                states.push((tab_id.clone(), self.content_host.snapshot(&scope, cx)?));
            }
        }
        if let Some(controller) = self.workspace_controller.as_mut() {
            for (tab_id, state) in states {
                controller.update_content_tab_state(&tab_id, state.version, state.value)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn activate_content_tab(
        &mut self,
        scope: TabId,
        content_id: &str,
        state_version: u32,
        state: serde_json::Value,
        request_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> dustterm_application::AppResult<()> {
        let result = (|| {
            if self.content_host.phase(&scope).is_none() {
                let saved = crate::panels::content::ContentSavedState {
                    version: state_version,
                    value: state,
                };
                self.content_host
                    .open(scope.clone(), content_id, Some(&saved), window, cx)?;
            } else if self.content_host.content_id(&scope) != Some(content_id) {
                return Err(dustterm_application::AppError::conflict(
                    "The content identity changed; the original instance was kept",
                ));
            }
            self.content_host.activate(&scope, window, cx)?;
            self.content_host
                .visibility_changed(&scope, true, self.content_window_active, cx)?;
            if request_focus {
                self.content_host.focus(&scope, window, cx)?;
            }
            Ok(())
        })();
        match &result {
            Ok(()) => {
                self.content_failures.remove(&scope);
            }
            Err(error) => {
                self.content_failures
                    .insert(scope.clone(), crate::locale::static_text(error.public_message()).to_owned().into());
            }
        }
        if let tab_id = &scope
            && let Some(controller) = self.workspace_controller.as_mut()
        {
            let restore_result = result.as_ref().map(|_| ()).map_err(|_| {
                crate::features::workspace_controller::WorkspaceRestoreFailure::ResourceFailure
            });
            controller.record_restore_result(
                crate::features::workspace_controller::WorkspaceRestoreItemId::Tab(tab_id.clone()),
                restore_result,
            )?;
        }
        self.sync_content_visibility(cx);
        result
    }

    pub(super) fn content_is_ready(
        &self,
        scope: &TabId,
    ) -> bool {
        use crate::features::workspace_controller::{
            WorkspaceRestoreItemId, WorkspaceRestoreStatus,
        };
        self.workspace_controller.as_ref().and_then(|controller| {
            controller.restore_status(&WorkspaceRestoreItemId::Tab(scope.clone()))
        }) == Some(WorkspaceRestoreStatus::Ready)
    }

    pub(super) fn sync_content_visibility(&mut self, cx: &mut Context<Self>) {
        let visible_scope = (self.center_panel == CenterPanel::Contributed)
            .then(|| self.active_content_scope.clone())
            .flatten();
        for scope in self.content_host.scopes() {
            let visible =
                visible_scope.as_ref() == Some(&scope) && self.content_is_ready(&scope);
            if let Err(error) = self.content_host.visibility_changed(
                &scope,
                visible,
                self.content_window_active,
                cx,
            ) {
                self.content_failures
                    .insert(scope, crate::locale::static_text(error.public_message()).to_owned().into());
                self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
            }
        }
    }
}
