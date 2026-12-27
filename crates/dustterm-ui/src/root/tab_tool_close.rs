//! Closes tools and content of a tab within one time limit.

use super::workspace_close::{CloseSurvivorFocusIntent, CloseTabFocusIntent};
use super::*;
use crate::features::workspace_controller::WorkspaceResourceOperation;
use crate::panels::tools::{ToolContext, ToolPhase};
use std::{cell::RefCell, rc::Rc};

struct TabToolCloseBatch {
    remaining: usize,
    first_error: Option<String>,
}

impl RootView {
    pub(super) fn tab_close_deadline(&mut self, tab_id: &TabId) -> std::time::Instant {
        *self
            .tab_close_deadlines
            .entry(tab_id.clone())
            .or_insert_with(|| {
                std::time::Instant::now()
                    + dustterm_application::sessions::DEFAULT_SESSION_CLOSE_BUDGET
            })
    }

    pub(super) fn defer_tab_tool_close(
        &mut self,
        operation: &WorkspaceResourceOperation,
        close_focus: Option<CloseSurvivorFocusIntent>,
        close_tab_focus: Option<CloseTabFocusIntent>,
        cx: &mut Context<Self>,
    ) -> bool {
        let WorkspaceResourceOperation::CloseTab {
            operation_id,
            tab_id,
            ..
        } = operation
        else {
            return false;
        };
        let context = ToolContext::new(Some(tab_id.clone()), None);
        let tools = self.tool_instances.tools_for_tab(tab_id);
        let deadline = self.tab_close_deadline(tab_id);
        let mut jobs = Vec::new();
        let mut first_error = None;
        for tool in tools {
            match self.tool_instances.phase(tool, &context) {
                Some(ToolPhase::Closed) | None => continue,
                Some(ToolPhase::Closing) => {
                    first_error
                        .get_or_insert_with(|| "The tool is still closing; wait for the original action to finish.".to_owned());
                }
                Some(ToolPhase::Open | ToolPhase::CloseFailed) => {
                    match self.tool_instances.begin_close(tool, &context, deadline, cx) {
                        Ok(job) => jobs.push(job),
                        Err(error) => {
                            first_error.get_or_insert_with(|| crate::locale::static_text(error.public_message()).to_owned());
                        }
                    }
                }
            }
        }
        if jobs.is_empty() {
            if let Some(message) = first_error {
                self.complete_workspace_resource_failure(operation_id, message.into(), cx);
                return true;
            }
            return false;
        }
        let operation = operation.clone();
        let batch = Rc::new(RefCell::new(TabToolCloseBatch {
            remaining: jobs.len(),
            first_error,
        }));
        for (token, future) in jobs {
            let batch = Rc::clone(&batch);
            let operation = operation.clone();
            let close_focus = close_focus.clone();
            let close_tab_focus = close_tab_focus.clone();
            let executor = self.services.executor.clone();
            cx.spawn(async move |this, cx| {
                let result = executor
                    .run(move |_| {
                        dustterm_application::executor::await_until(
                            deadline,
                            "Close tab tools",
                            future,
                        )
                    })
                    .await;
                let _ = this.update(cx, |root, cx| {
                    let finished = {
                        let mut batch = batch.borrow_mut();
                        if let Err(error) = root.tool_instances.complete_close(token, result) {
                            batch
                                .first_error
                                .get_or_insert_with(|| crate::locale::static_text(error.public_message()).to_owned());
                        }
                        batch.remaining -= 1;
                        (batch.remaining == 0).then(|| batch.first_error.take())
                    };
                    let Some(first_error) = finished else {
                        return;
                    };
                    let current = root
                        .workspace_controller
                        .as_ref()
                        .and_then(|controller| controller.pending_resource_operation())
                        .is_some_and(|current| current.operation_id() == operation.operation_id());
                    if !current {
                        return;
                    }
                    if let Some(message) = first_error {
                        root.complete_workspace_resource_failure(
                            operation.operation_id(),
                            message.into(),
                            cx,
                        );
                    } else if let WorkspaceResourceOperation::CloseTab {
                        operation_id, tab, ..
                    } = &operation
                        && !matches!(
                            tab.as_ref(),
                            WorkspaceSessionTab::Terminal { .. }
                                | WorkspaceSessionTab::Extension { .. }
                        )
                    {
                        let prepared_group =
                            root.file_editor_workspace.as_ref().is_some_and(|editor| {
                                editor
                                    .read(cx)
                                    .has_prepared_workspace_group_close(operation_id)
                            });
                        if prepared_group {
                            root.finish_prepared_file_workspace_group_close(
                                operation_id.clone(),
                                tab.id().clone(),
                                cx,
                            );
                        } else {
                            root.complete_nonterminal_workspace_tab_close(
                                operation_id.clone(),
                                tab.id().clone(),
                                cx,
                            );
                        }
                    } else {
                        root.apply_workspace_resource_operation_with_focus(
                            operation,
                            close_focus,
                            close_tab_focus,
                            cx,
                        );
                    }
                });
            })
            .detach();
        }
        true
    }

    pub(super) fn close_guarded_nonterminal_tab(
        &mut self,
        operation_id: String,
        tab_id: TabId,
        cx: &mut Context<Self>,
    ) {
        let operation = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .filter(|operation| {
                matches!(operation, WorkspaceResourceOperation::CloseTab {
                operation_id: current, tab_id: current_tab, ..
            } if current == &operation_id && current_tab == &tab_id)
            })
            .cloned();
        let Some(operation) = operation else {
            return;
        };
        if !self.defer_tab_tool_close(&operation, None, None, cx) {
            self.complete_nonterminal_workspace_tab_close(operation_id, tab_id, cx);
        }
    }

    pub(super) fn handle_workspace_file_group_prepared(
        &mut self,
        operation_id: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let operation = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .filter(|operation| {
                matches!(
                    operation,
                    WorkspaceResourceOperation::CloseTab {
                        operation_id: current,
                        tab,
                        ..
                    } if current == &operation_id
                        && matches!(tab.as_ref(), WorkspaceSessionTab::FileWorkspace { .. })
                )
            })
            .cloned();
        let Some(operation) = operation else {
            return;
        };
        if !self.defer_tab_tool_close(&operation, None, None, cx)
            && let WorkspaceResourceOperation::CloseTab {
                operation_id,
                tab_id,
                ..
            } = operation
        {
            self.finish_prepared_file_workspace_group_close(operation_id, tab_id, cx);
        }
    }

    pub(super) fn finish_prepared_file_workspace_group_close(
        &mut self,
        operation_id: String,
        tab_id: TabId,
        cx: &mut Context<Self>,
    ) {
        let editor = self.file_editor_workspace.clone();
        if let Some(editor) = &editor
            && !editor
                .read(cx)
                .revalidate_workspace_group_close(&operation_id, cx)
        {
            editor.update(cx, |editor, cx| {
                editor.abort_prepared_workspace_group_close(&operation_id, cx);
            });
            self.complete_workspace_resource_failure(
                &operation_id,
                crate::locale::text(
                    "A document changed after the close check; nothing was closed.",
                ),
                cx,
            );
            return;
        }
        self.complete_nonterminal_workspace_tab_close(operation_id.clone(), tab_id, cx);
        let still_pending = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .is_some_and(|current| current.operation_id() == operation_id);
        if still_pending {
            return;
        }
        if let Some(editor) = editor {
            editor.update(cx, |editor, cx| {
                editor.release_workspace_group_close(&operation_id, cx);
            });
        }
    }

    pub(super) fn finalize_tab_tools(&mut self, tab_id: &TabId) {
        let context = ToolContext::new(Some(tab_id.clone()), None);
        for tool in self.tool_instances.tools_for_tab(tab_id) {
            if let Err(error) = self.tool_instances.finalize_close(tool, &context) {
                self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
            }
        }
        self.tab_close_deadlines.remove(tab_id);
    }
}
