//! Restores the saved workspace and connects its terminals.

use std::{collections::BTreeMap, ffi::OsString, path::PathBuf};

use gpui_kit::{AppContext as _, Context, SharedString};
use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    connections::management::HostManagementService,
    preferences::ProfileService,
    workspace::{
        WorkspaceContainerRuntime, WorkspacePaneMode, WorkspaceSessionLoad, WorkspaceSessionPane,
        WorkspaceSessionTab, WorkspaceTargetRef, WorkspaceTargetUnavailableReason,
        WorkspaceTmuxBinding,
    },
};
use dustterm_domain::{
    connections::RemoteProtocol,
    files::ContainerRuntime,
    identity::{PaneId, TabId},
    operations::{ContainerTarget, TmuxTarget},
    sessions::{
        ContainerSessionTarget, LocalSessionTarget, SessionTarget, SshInitialCommand,
        SshSessionTarget, TelnetSessionTarget, TerminalSize,
    },
    workspace::TerminalLayoutNode,
};
use tokio_util::sync::CancellationToken;

use super::{
    CenterPanel, RootView, WorkspaceTerminalOpenKind,
    workspace_runtime::{RuntimePanePhase, WorkspaceRuntime},
};
use crate::features::workspace_controller::{
    WorkspaceController, WorkspaceControllerEffect, WorkspacePersistenceState,
    WorkspaceRestoreFailure, WorkspaceRestoreItemId,
};

pub(super) struct WorkspaceTerminalReservation {
    pub tab_id: TabId,
    pub pane_id: PaneId,
    pub pane: WorkspaceSessionPane,
    pub size: TerminalSize,
    pub generation: u64,
    pub cancellation: CancellationToken,
    pub transient: bool,
}

impl RootView {
    pub(super) fn reserve_new_workspace_terminal_tab(
        &mut self,
        mut pane: WorkspaceSessionPane,
        title: String,
        size: TerminalSize,
        transient: bool,
        cx: &mut Context<RootView>,
    ) -> Result<WorkspaceTerminalReservation, SharedString> {
        if self.workspace_load_pending {
            return Err(crate::locale::text(
                "The workspace is still loading. Try creating a terminal again shortly.",
            ));
        }
        self.discard_unresourced_failed_split_candidate(cx);
        let Some(controller) = self.workspace_controller.as_ref() else {
            return Err(crate::locale::text(
                "The workspace is in read-only recovery. Resolve or explicitly migrate it before creating a terminal.",
            ));
        };
        if controller.pending_resource_operation().is_some()
            || matches!(
                controller.persistence_state(),
                WorkspacePersistenceState::Conflict { .. }
                    | WorkspacePersistenceState::OutcomeUnknown { .. }
                    | WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. }
            )
        {
            return Err(crate::locale::text(
                "The workspace has a pending resource change or save conflict. Resolve it before creating a terminal.",
            ));
        }

        let tab_id = TabId::new();
        let pane_id = PaneId::new();
        pane.id = pane_id.clone();
        pane.title = title;
        let layout = self.services.workspace.new_terminal_layout(pane_id.clone());
        self.services
            .workspace
            .validate_layout(&layout)
            .map_err(|error| SharedString::from(crate::locale::static_text(error.public_message()).to_owned()))?;
        self.workspace_runtime
            .register_pending_pane(tab_id.clone(), pane.clone())
            .map_err(|_| SharedString::from("The terminal pane identity is already in use."))?;
        self.workspace_runtime
            .register_tab_layout(tab_id.clone(), layout.clone());
        let (generation, cancellation) = self.begin_workspace_restore(&pane_id);
        self.refresh_workspace_views(cx);
        Ok(WorkspaceTerminalReservation {
            tab_id,
            pane_id,
            pane,
            size,
            generation,
            cancellation,
            transient,
        })
    }
}

fn initial_workspace_file_center_panel(
    initial_install: bool,
    pane_focus_intent_generation: u64,
    current_center_panel: CenterPanel,
    active_tab: Option<&WorkspaceSessionTab>,
) -> Option<CenterPanel> {
    if !initial_install
        || pane_focus_intent_generation != 0
        || current_center_panel != CenterPanel::Terminal
    {
        return None;
    }

    match active_tab? {
        WorkspaceSessionTab::SftpTransfer { .. } => Some(CenterPanel::Files),
        WorkspaceSessionTab::FileWorkspace { .. } | WorkspaceSessionTab::WorkspaceFile { .. } => {
            Some(CenterPanel::Editor)
        }
        WorkspaceSessionTab::Extension { .. } => Some(CenterPanel::Contributed),
        WorkspaceSessionTab::Terminal { .. } | WorkspaceSessionTab::Unsupported { .. } => None,
    }
}

impl RootView {
    pub(super) fn install_workspace_load(
        &mut self,
        load: WorkspaceSessionLoad,
        restore_tabs: bool,
        cx: &mut Context<RootView>,
    ) {
        let previous_load = self.workspace_session_state.clone();
        self.workspace_session_error = None;
        self.workspace_session_state = Some(load.clone());

        let controller = match load {
            WorkspaceSessionLoad::Missing => WorkspaceController::from_missing(),
            WorkspaceSessionLoad::Loaded { document, revision } => {
                WorkspaceController::from_loaded(document, revision)
            }
            WorkspaceSessionLoad::Invalid { .. } | WorkspaceSessionLoad::Unsupported { .. } => {
                self.workspace_controller = None;
                self.workspace_runtime = WorkspaceRuntime::default();
                self.refresh_workspace_views(cx);
                return;
            }
        };

        let controller = match controller {
            Ok(mut controller) => {
                if !restore_tabs {
                    controller.forget_tabs();
                }
                controller
            }
            Err(error) => {
                self.workspace_controller = None;
                self.workspace_runtime = WorkspaceRuntime::default();
                self.workspace_session_error = Some(crate::locale::static_text(error.public_message()).into());
                self.refresh_workspace_views(cx);
                return;
            }
        };
        let runtime = match WorkspaceRuntime::from_snapshot(controller.snapshot()) {
            Ok(runtime) => runtime,
            Err(_) => {
                self.workspace_controller = None;
                self.workspace_runtime = WorkspaceRuntime::default();
                self.workspace_session_error =
                    Some("The workspace snapshot could not be loaded; the original file was not changed.".into());
                self.refresh_workspace_views(cx);
                return;
            }
        };

        if let Err(error) = self.install_workspace_file_snapshot(controller.snapshot()) {
            self.workspace_session_state = previous_load;
            self.workspace_session_error = Some(crate::locale::static_text(error.public_message()).into());
            self.refresh_workspace_views(cx);
            return;
        }

        let restored_file_center_panel = controller
            .snapshot()
            .active_tab_id
            .as_ref()
            .and_then(|active_id| {
                controller
                    .snapshot()
                    .terminal_tabs
                    .iter()
                    .find(|tab| tab.id() == active_id)
            })
            .and_then(|tab| {
                initial_workspace_file_center_panel(
                    self.workspace_load_pending,
                    self.pane_focus_intent_generation,
                    self.center_panel,
                    Some(tab),
                )
            });

        self.workspace_controller = Some(controller);
        self.workspace_runtime = runtime;
        if let Some(panel) = restored_file_center_panel {
            self.center_panel = panel;
            if panel == CenterPanel::Files
                && let Some(tab_id) = self
                    .workspace_controller
                    .as_ref()
                    .and_then(|controller| controller.snapshot().active_tab_id.clone())
            {
                self.files_workspace_selection =
                    super::workspace_files::FilesWorkspaceSelection::TransferTab(tab_id);
            }
        }
        self.refresh_workspace_views(cx);

        self.restore_active_content_tab(cx);
    }

    pub(super) fn request_startup_workspace_focus(
        &mut self,
        initial_install: bool,
        cx: &mut Context<RootView>,
    ) {
        if !initial_install {
            return;
        }
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(window_handle, move |_, window, _app| {
                window.on_next_frame(move |window, app| {
                    let _ = this.update(app, |root, cx| {
                        let focus = window.focused(cx);
                        let modal_open = root.connections_modal_is_active()
                            || root.connection_prompt_modal_open
                            || root.snippet_editor_modal_open
                            || root.root_confirmation_owner.is_some()
                            || root.split_target_picker.read(cx).is_open()
                            || window.has_active_prompt()
                            || root.pending_quit_intent.is_some()
                            || root.quit_ready_intent.is_some()
                            || root.host_shutdown_requested
                            || root.host_lifecycle != super::RootHostLifecycle::Running;
                        let gate = StartupWorkspaceFocusGate {
                            initial_install,
                            window_active: window.is_window_active(),
                            terminal_center: root.center_panel == super::CenterPanel::Terminal,
                            startup_focus_owned: root.pane_focus_intent_generation == 0
                                && focus
                                    .as_ref()
                                    .is_none_or(|focused| focused == &root.focus_handle),
                            modal_open,
                            focus_intent_pending: root.pending_pane_focus_intent.is_some(),
                        };
                        let target = root.workspace_controller.as_ref().and_then(|controller| {
                            let snapshot = controller.snapshot();
                            let active_tab_id = snapshot.active_tab_id.as_ref()?;
                            let active_tab = snapshot
                                .terminal_tabs
                                .iter()
                                .find(|tab| tab.id() == active_tab_id)?;
                            let WorkspaceSessionTab::Terminal { id, layout, .. } = active_tab
                            else {
                                return None;
                            };
                            startup_workspace_terminal_focus_target(
                                gate,
                                Some((id, layout)),
                                snapshot.focused_pane_id.as_ref(),
                            )
                        });
                        if let Some((tab_id, pane_id)) = target {
                            root.request_workspace_pane_focus(tab_id, pane_id, window, cx);
                        }
                    });
                });
            });
        })
        .detach();
    }

    pub(super) fn restore_workspace_pane(
        &mut self,
        tab_id: TabId,
        pane: WorkspaceSessionPane,
        cx: &mut Context<RootView>,
    ) {
        if self.host_shutdown_requested {
            return;
        }
        let pane_id = pane.id.clone();
        let is_registered = self
            .workspace_runtime
            .pane(&pane_id)
            .is_some_and(|runtime| runtime.tab_id == tab_id && runtime.persisted == pane);
        if !is_registered {
            return;
        }

        let reserved_generation = self
            .workspace_restore_generations
            .get(&pane_id)
            .copied()
            .filter(|generation| self.workspace_restore_is_current(&pane_id, *generation))
            .filter(|_| {
                self.workspace_controller
                    .as_ref()
                    .is_some_and(|controller| {
                        !controller
                            .snapshot()
                            .terminal_tabs
                            .iter()
                            .any(|tab| tab.id() == &tab_id)
                    })
            });
        let (generation, cancellation) = self.begin_workspace_restore(&pane_id);
        if let Some(reserved_generation) = reserved_generation {
            super::pane_input_runtime::advance_new_workspace_pane_focus_restore_generation(
                self.pending_pane_focus_intent.as_mut(),
                &tab_id,
                &pane_id,
                reserved_generation,
                generation,
            );
        }
        let services = self.services.clone();
        let executor = services.executor.clone();
        let resolve_cancellation = cancellation.clone();

        cx.spawn(async move |this, cx| {
            let profiles = services.profiles.clone();
            let hosts = services.hosts.clone();
            let pane_for_task = pane.clone();
            let resolved = executor
                .run(move |application_cancellation| async move {
                    let resolve =
                        resolve_cancellation.run_until_cancelled(resolve_workspace_open_target(
                            &profiles,
                            hosts.as_ref(),
                            &pane_for_task,
                            &resolve_cancellation,
                        ));
                    Ok::<_, AppError>(
                        match application_cancellation.run_until_cancelled(resolve).await {
                            Some(Some(result)) => result,
                            Some(None) | None => Err((
                                WorkspaceRestoreFailure::Cancelled,
                                AppError::cancelled("Resolving the workspace target was cancelled"),
                            )),
                        },
                    )
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if !root.workspace_restore_is_current(&pane_id, generation) {
                    root.complete_pending_workspace_close_after_restore_ack(&pane_id, cx);
                    return;
                }
                let resolved = if root.host_shutdown_requested && matches!(&resolved, Ok(Ok(_))) {
                    Ok(Err((
                        WorkspaceRestoreFailure::Cancelled,
                        AppError::cancelled("The application is shutting down; workspace targets will not be started"),
                    )))
                } else {
                    resolved
                };
                match resolved {
                    Ok(Ok((kind, runtime_target))) => {
                        if root
                            .workspace_runtime
                            .set_restore_target(&pane_id, runtime_target.clone())
                            .is_err()
                        {
                            root.mark_workspace_pane_restore_failed(
                                &pane_id,
                                generation,
                                WorkspaceRestoreFailure::ResourceFailure,
                                Some(runtime_target),
                                "The pane restore state changed".into(),
                                cx,
                            );
                            return;
                        }
                        let Some(initial_size) = root
                            .workspace_runtime
                            .pane(&pane_id)
                            .map(|runtime| runtime.size)
                        else {
                            return;
                        };
                        if let Err(error) = root.open_workspace_terminal_pane(
                            super::terminal_open::WorkspaceTerminalOpenRequest {
                                tab_id,
                                pane_id: pane_id.clone(),
                                kind,
                                size: initial_size,
                                lease: None,
                                transient: false,
                                generation,
                                cancellation: cancellation.clone(),
                            },
                            cx,
                        ) {
                            let restore_target = root
                                .workspace_runtime
                                .pane(&pane_id)
                                .and_then(|runtime| runtime.target.clone());
                            root.mark_workspace_pane_restore_failed(
                                &pane_id,
                                generation,
                                WorkspaceRestoreFailure::ResourceFailure,
                                restore_target,
                                error,
                                cx,
                            );
                        }
                    }
                    Ok(Err((failure, error))) => {
                        root.mark_workspace_pane_restore_failed(
                            &pane_id,
                            generation,
                            failure,
                            None,
                            crate::locale::static_text(error.public_message()).to_owned().into(),
                            cx,
                        );
                    }
                    Err(error) => {
                        root.mark_workspace_pane_restore_failed(
                            &pane_id,
                            generation,
                            workspace_restore_failure_for_code(error.public_code()),
                            None,
                            crate::locale::static_text(error.public_message()).to_owned().into(),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn workspace_tab_is_visible(&self, tab_id: &TabId) -> bool {
        self.center_panel == CenterPanel::Terminal
            && self
                .workspace_controller
                .as_ref()
                .and_then(|controller| controller.snapshot().active_tab_id.as_ref())
                == Some(tab_id)
    }

    pub(super) fn request_visible_workspace_snapshots(&mut self, cx: &mut Context<RootView>) {
        if self.center_panel != CenterPanel::Terminal {
            return;
        }
        let Some((tab_id, pane_ids)) = self.workspace_controller.as_ref().and_then(|controller| {
            let snapshot = controller.snapshot();
            let tab_id = snapshot.active_tab_id.clone()?;
            let tab = snapshot
                .terminal_tabs
                .iter()
                .find(|tab| tab.id() == &tab_id)?;
            Some((tab_id, tab.terminal_layout()?.pane_ids()))
        }) else {
            return;
        };

        for pane_id in pane_ids {
            if !self.workspace_runtime.snapshot_needs_refresh(&pane_id) {
                continue;
            }
            self.request_workspace_pane_snapshot(tab_id.clone(), pane_id, cx);
        }
    }

    pub(super) fn request_workspace_pane_snapshot(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        cx: &mut Context<RootView>,
    ) {
        let binding = self
            .workspace_runtime
            .pane(&pane_id)
            .and_then(|pane| pane.session_id.as_ref())
            .and_then(|session_id| self.terminal_view_bindings.get(session_id))
            .cloned();
        if !self
            .workspace_runtime
            .prepare_bound_snapshot(&tab_id, &pane_id, binding.as_ref())
        {
            return;
        }
        let Some(binding) = binding else {
            return;
        };
        if !self.workspace_tab_is_visible(&tab_id) {
            let _ = self.workspace_runtime.defer_snapshot(&pane_id);
            return;
        }
        let (session_id, token, request) = match self.workspace_runtime.begin_snapshot(&pane_id) {
            Ok(Some(request)) => request,
            Ok(None) => return,
            Err(_) => return,
        };
        let selection_target = super::terminal_tools_runtime::selection_reconcile_target(
            self,
            self.workspace_tools.get(&session_id),
            &session_id,
            cx,
        );
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let callback_binding = binding.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    sessions.render_snapshot_ui(binding, request).await
                })
                .await;
            let _ = this.update(cx, |root, cx| match result {
                Ok(snapshot) => {
                    if !root.workspace_tab_is_visible(&tab_id) {
                        let _ = root.workspace_runtime.finish_snapshot_request(
                            &pane_id,
                            &session_id,
                            token,
                            false,
                            false,
                        );
                        return;
                    }
                    let changes_grid_topology =
                        root.workspace_runtime.pane(&pane_id).is_some_and(|pane| {
                            pane.snapshot.as_ref().is_none_or(|current| {
                                current.size != snapshot.size
                                    || current.grid_epoch != snapshot.grid_epoch
                            })
                        });
                    let snapshot_has_selection = snapshot.selection.is_some();
                    let accepted = root
                        .workspace_runtime
                        .accept_snapshot(&pane_id, &session_id, token, snapshot)
                        .unwrap_or(false);
                    let follow_up = root
                        .workspace_runtime
                        .finish_snapshot_request(&pane_id, &session_id, token, accepted, true)
                        .unwrap_or(false);
                    if accepted {
                        let binding_is_current =
                            root.terminal_view_bindings.get(&session_id) == Some(&callback_binding);
                        if binding_is_current {
                            root.resume_keyboard_copy_after_snapshot(&callback_binding, cx);
                        }
                        super::terminal_tools_runtime::reconcile_confirmed_selection_after_snapshot(
                            root,
                            selection_target.as_ref(),
                            binding_is_current,
                            snapshot_has_selection,
                            cx,
                        );
                        root.refresh_workspace_views(cx);
                        if changes_grid_topology {
                            root.refresh_open_terminal_search_for_view_revision(&session_id, cx);
                        }
                    }
                    if follow_up {
                        root.request_workspace_pane_snapshot(tab_id.clone(), pane_id.clone(), cx);
                    }
                }
                Err(_) if !root.workspace_tab_is_visible(&tab_id) => {
                    let _ = root.workspace_runtime.finish_snapshot_request(
                        &pane_id,
                        &session_id,
                        token,
                        false,
                        false,
                    );
                }
                Err(error) if error.public_code() == PublicErrorCode::Cancelled => {
                    let follow_up = root
                        .workspace_runtime
                        .finish_snapshot_request(&pane_id, &session_id, token, false, true)
                        .unwrap_or(false);
                    if follow_up {
                        root.request_workspace_pane_snapshot(tab_id.clone(), pane_id.clone(), cx);
                    }
                }
                Err(error) => {
                    let recoverable_conflict = should_recover_snapshot_conflict(
                        error.public_code(),
                        root.workspace_runtime
                            .pane(&pane_id)
                            .is_some_and(|pane| pane.last_snapshot_error),
                    );
                    if !root
                        .workspace_runtime
                        .mark_snapshot_failed(&pane_id, &session_id, token)
                        .unwrap_or(false)
                    {
                        return;
                    }
                    let binding_replaced = root
                        .terminal_view_bindings
                        .get(&session_id)
                        .is_some_and(|current| {
                            current.session_id == callback_binding.session_id
                                && current.owner == callback_binding.owner
                                && current.session_generation != callback_binding.session_generation
                        });
                    let follow_up = root
                        .workspace_runtime
                        .finish_snapshot_request(
                            &pane_id,
                            &session_id,
                            token,
                            false,
                            binding_replaced,
                        )
                        .unwrap_or(false);
                    if follow_up {
                        root.request_workspace_pane_snapshot(tab_id.clone(), pane_id.clone(), cx);
                    } else if recoverable_conflict {
                        root.request_snapshot_binding_reconcile(
                            tab_id.clone(),
                            pane_id.clone(),
                            session_id.clone(),
                            cx,
                        );
                        root.refresh_workspace_views(cx);
                    } else {
                        root.status = Some(crate::locale::static_text(error.public_message()).into());
                        root.refresh_workspace_views(cx);
                    }
                }
            });
        })
        .detach();
    }

    pub(super) fn persist_ready_workspace_pane(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        activate_new_tab: bool,
        cleanup_new_tab_on_sync_failure: bool,
        cx: &mut Context<RootView>,
    ) {
        if self.workspace_controller.is_none() {
            self.status = Some(crate::locale::text(
                "The terminal is ready, but the workspace is in read-only recovery; the runtime still owns the resource.",
            ));
            self.refresh_workspace_views(cx);
            cx.notify();
            return;
        }

        let Some(runtime_pane) = self.workspace_runtime.pane(pane_id) else {
            self.status = Some(crate::locale::text(
                "The terminal started without a matching workspace pane runtime.",
            ));
            self.refresh_workspace_views(cx);
            cx.notify();
            return;
        };
        let Some(layout) = self.workspace_runtime.tab_layout(tab_id).cloned() else {
            self.status = Some(crate::locale::text(
                "The terminal started, but its complete workspace layout is missing.",
            ));
            self.refresh_workspace_views(cx);
            cx.notify();
            return;
        };
        let pane = runtime_pane.persisted.clone();
        let Some(session_id) = runtime_pane.session_id.clone() else {
            self.status = Some(crate::locale::text(
                "The terminal is not bound to a ready session yet.",
            ));
            self.refresh_workspace_views(cx);
            cx.notify();
            return;
        };
        let runtime_is_ready = &runtime_pane.tab_id == tab_id
            && &pane.id == pane_id
            && runtime_pane.phase == RuntimePanePhase::Ready
            && runtime_pane.session_id.as_ref() == Some(&session_id)
            && runtime_pane.target.is_some()
            && runtime_pane
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.session_id == session_id);
        if !runtime_is_ready
            || !layout.contains_pane(pane_id)
            || self.services.workspace.validate_layout(&layout).is_err()
        {
            self.status = Some(crate::locale::text(
                "The terminal pane has not completed resource installation or layout validation.",
            ));
            self.refresh_workspace_views(cx);
            cx.notify();
            return;
        }

        let transient_local_container_id = if runtime_pane.transient
            && pane.mode == WorkspacePaneMode::Container
            && pane.target.is_none()
            && pane.remote_host_id.is_none()
        {
            runtime_pane
                .target
                .as_ref()
                .and_then(|target| match target {
                    SessionTarget::Container(container)
                        if container.host_id.is_none()
                            && pane.container_id.as_deref()
                                == Some(container.container_id.as_str()) =>
                    {
                        Some(container.container_id.clone())
                    }
                    _ => None,
                })
        } else {
            None
        };

        let workspace_tab = WorkspaceSessionTab::Terminal {
            id: tab_id.clone(),
            tab_group_id: None,
            title: pane.title.clone(),
            machine_id: pane.machine_id.clone(),
            layout: layout.clone(),
        };
        let sync_result = {
            let Some(controller) = self.workspace_controller.as_mut() else {
                self.status = Some(crate::locale::text(
                    "The workspace state changed; the runtime still owns the terminal resource.",
                ));
                self.refresh_workspace_views(cx);
                cx.notify();
                return;
            };
            let mut snapshot = controller.snapshot().clone();
            let existing_tab = snapshot
                .terminal_tabs
                .iter()
                .find(|existing| existing.id() == tab_id)
                .cloned();
            let existing_pane = snapshot
                .terminal_panes
                .iter()
                .find(|existing| &existing.id == pane_id)
                .cloned();
            match (existing_tab, existing_pane) {
                (Some(existing_tab), Some(existing_pane))
                    if ready_workspace_pane_matches_snapshot(
                        tab_id,
                        pane_id,
                        &pane,
                        &existing_tab,
                        &existing_pane,
                        &layout,
                    ) =>
                {
                    Ok(WorkspaceControllerEffect::Unchanged)
                }
                (Some(_), _) | (_, Some(_)) => Err(AppError::conflict(
                    "The workspace already has a different tab or pane with this ID.",
                )),
                (None, None) => {
                    let active_tab_before_insert = snapshot.active_tab_id.clone();
                    snapshot.terminal_tabs.push(workspace_tab);
                    snapshot.terminal_panes.push(pane.clone());
                    let selected_tab_id = activate_new_tab
                        .then(|| tab_id.clone())
                        .or(active_tab_before_insert)
                        .filter(|active_id| {
                            snapshot
                                .terminal_tabs
                                .iter()
                                .any(|candidate| candidate.id() == active_id)
                        })
                        .or_else(|| Some(tab_id.clone()));
                    snapshot.active_tab_id = selected_tab_id.clone();
                    if selected_tab_id.as_ref() == Some(tab_id) {
                        snapshot.focused_pane_id = Some(pane.id.clone());
                        snapshot.selected_machine_id = Some(pane.machine_id.clone());
                    } else {
                        let active_layout = selected_tab_id.as_ref().and_then(|active_id| {
                            snapshot
                                .terminal_tabs
                                .iter()
                                .find(|candidate| candidate.id() == active_id)
                                .and_then(WorkspaceSessionTab::terminal_layout)
                        });
                        if !snapshot.focused_pane_id.as_ref().is_some_and(|focused| {
                            active_layout.is_some_and(|layout| layout.contains_pane(focused))
                        }) {
                            snapshot.focused_pane_id = None;
                        }
                    }
                    if let Some(container_id) = transient_local_container_id.as_deref() {
                        controller.synchronize_snapshot_for_transient_local_container(
                            snapshot,
                            tab_id,
                            pane_id,
                            container_id,
                        )
                    } else {
                        controller.synchronize_snapshot(snapshot)
                    }
                }
            }
        };
        let should_persist = matches!(&sync_result, Ok(WorkspaceControllerEffect::Changed { .. }));
        match sync_result {
            Ok(WorkspaceControllerEffect::Changed { .. }) => {
                if activate_new_tab {
                    self.cancel_visible_transfer_preparation(cx);
                    self.center_panel = super::CenterPanel::Terminal;
                }
                self.refresh_workspace_views(cx);
            }
            Ok(WorkspaceControllerEffect::Unchanged) => {
                self.refresh_workspace_views(cx);
            }
            Ok(WorkspaceControllerEffect::ResourceOperation(_)) => {
                self.status = Some(crate::locale::text(
                    "The workspace is processing another resource change. The terminal remains owned by the runtime until synchronization can continue.",
                ));
                self.refresh_workspace_views(cx);
            }
            Err(error) => {
                if cleanup_new_tab_on_sync_failure {
                    let failure_status = crate::locale::text(format!(
                        "The terminal could not be written to the workspace: {}. Its session is being closed.",
                        crate::locale::static_text(error.public_message())
                    ));
                    match self.workspace_runtime.move_ready_pane_to_orphan_cleanup(
                        pane_id,
                        crate::locale::text(
                            "Workspace persistence failed; waiting for close confirmation.",
                        ),
                    ) {
                        Ok(session_id) => {
                            self.handle_workspace_orphan_cleanup_event(
                                super::workspace_orphan_cleanup::WorkspaceOrphanCleanupEvent::Retry(
                                    session_id,
                                ),
                                cx,
                            );
                            self.status = Some(failure_status);
                        }
                        Err(_) => {
                            self.status = Some(crate::locale::text(format!(
                                "{} The session remains runtime-owned; automatic cleanup could not safely start.",
                                crate::locale::static_text(error.public_message())
                            )));
                        }
                    }
                } else {
                    self.status = Some(crate::locale::static_text(error.public_message()).into());
                }
                self.refresh_workspace_views(cx);
            }
        }
        if should_persist && self.services.workspace_sessions.is_some() {
            self.persist_workspace_snapshot(cx);
        }
        cx.notify();
    }
}

fn ready_workspace_pane_matches_snapshot(
    tab_id: &TabId,
    pane_id: &PaneId,
    pane: &WorkspaceSessionPane,
    existing_tab: &WorkspaceSessionTab,
    existing_pane: &WorkspaceSessionPane,
    layout: &TerminalLayoutNode,
) -> bool {
    pane.id == *pane_id
        && existing_pane == pane
        && matches!(
            existing_tab,
            WorkspaceSessionTab::Terminal {
                id: existing_tab_id,
                layout: existing_layout,
                ..
            } if existing_tab_id == tab_id
                && existing_layout == layout
                && existing_layout.contains_pane(pane_id)
        )
}

impl RootView {
    fn mark_workspace_pane_restore_failed(
        &mut self,
        pane_id: &PaneId,
        generation: u64,
        failure: WorkspaceRestoreFailure,
        target: Option<SessionTarget>,
        message: SharedString,
        cx: &mut Context<RootView>,
    ) {
        if !self.workspace_restore_is_current(pane_id, generation) {
            return;
        }
        let visible_message = record_workspace_restore_failure(
            &mut self.workspace_runtime,
            self.workspace_controller.as_mut(),
            pane_id,
            failure,
            target,
            message,
        );
        if self.host_shutdown_requested {
            cx.notify();
        } else {
            self.status = Some(visible_message);
            let tab_id = self
                .workspace_runtime
                .pane(pane_id)
                .map(|pane| pane.tab_id.clone());
            let rolled_back = tab_id.as_ref().is_some_and(|tab_id| {
                self.rollback_unpublished_terminal_creation(tab_id, pane_id, generation)
            });
            if rolled_back {
                self.refresh_workspace_views(cx);
                cx.notify();
            } else {
                self.finish_workspace_restore(pane_id, generation, cx);
            }
        }
    }
}

fn record_workspace_restore_failure(
    runtime: &mut WorkspaceRuntime,
    mut controller: Option<&mut WorkspaceController>,
    pane_id: &PaneId,
    failure: WorkspaceRestoreFailure,
    target: Option<SessionTarget>,
    message: SharedString,
) -> SharedString {
    let mut visible_message = message;
    if let Some(target) = target
        && runtime.set_restore_target(pane_id, target).is_err()
    {
        visible_message = SharedString::from(format!(
            "{} {}",
            visible_message,
            crate::locale::text("The original target could not be retained for retry.",)
        ));
    }
    let restore_marked = if runtime.mark_restore_failed(pane_id).is_err() {
        visible_message = SharedString::from(format!(
            "{} {}",
            visible_message,
            crate::locale::text(
                "The pane changed state before the restore failure could be recorded.",
            )
        ));
        false
    } else {
        true
    };
    if let Some(controller) = controller.as_deref_mut()
        && let Some(tab_id) = runtime.pane(pane_id).map(|pane| pane.tab_id.clone())
    {
        controller.fail_pending_create_pane(&tab_id, pane_id, failure);
    }
    if let Some(controller) = controller
        && let Err(error) = controller
            .record_restore_result(WorkspaceRestoreItemId::Pane(pane_id.clone()), Err(failure))
    {
        visible_message =
            SharedString::from(format!("{} {}", visible_message, crate::locale::static_text(error.public_message())));
    }
    if restore_marked {
        let _ = runtime.set_status(pane_id, Some(visible_message.clone()));
    }
    visible_message
}

pub(super) fn workspace_restore_failure_for_code(code: PublicErrorCode) -> WorkspaceRestoreFailure {
    if code == PublicErrorCode::Cancelled {
        WorkspaceRestoreFailure::Cancelled
    } else {
        WorkspaceRestoreFailure::ResourceFailure
    }
}

async fn resolve_workspace_open_target(
    profiles: &ProfileService,
    hosts: Option<&HostManagementService>,
    pane: &WorkspaceSessionPane,
    cancel: &CancellationToken,
) -> Result<(WorkspaceTerminalOpenKind, SessionTarget), (WorkspaceRestoreFailure, AppError)> {
    if pane.mode == WorkspacePaneMode::Preview {
        return Err((
            WorkspaceRestoreFailure::UnavailableTarget(
                WorkspaceTargetUnavailableReason::UnknownKind,
            ),
            AppError::unsupported("A preview pane cannot be restored as an interactive terminal"),
        ));
    }

    if let Some(WorkspaceTargetRef::DockerContainer {
        host_id,
        container_id,
        runtime,
        workdir,
        ..
    }) = pane.target.as_ref()
    {
        if pane.tmux_binding.is_some() {
            return Err((
                WorkspaceRestoreFailure::UnavailableTarget(
                    WorkspaceTargetUnavailableReason::UnknownKind,
                ),
                AppError::unsupported("A container terminal cannot be restored as a tmux attach"),
            ));
        }
        let runtime = match runtime {
            WorkspaceContainerRuntime::Docker => ContainerRuntime::Docker,
            WorkspaceContainerRuntime::Podman => ContainerRuntime::Podman,
        };
        let command = container_exec_command(pane, workdir.as_deref()).map_err(|error| {
            (
                workspace_restore_failure_for_code(error.public_code()),
                error,
            )
        })?;
        let target = ContainerTarget {
            host_id: Some(host_id.clone()),
            runtime,
            container_id: container_id.clone(),
        };
        let runtime_target = SessionTarget::Container(ContainerSessionTarget {
            host_id: Some(host_id.clone()),
            runtime,
            container_id: container_id.clone(),
            command: command.iter().map(OsString::from).collect(),
        });
        return Ok((
            WorkspaceTerminalOpenKind::ContainerExec { target, command },
            runtime_target,
        ));
    }

    let target = resolve_workspace_target(profiles, hosts, pane, cancel).await?;
    if let Some(binding) = pane.tmux_binding.as_ref() {
        let (host_id, profile_id) = match pane.target.as_ref() {
            Some(WorkspaceTargetRef::Local { profile_id }) => (
                None,
                profile_id.as_ref().or(pane.profile_id.as_ref()).cloned(),
            ),
            Some(WorkspaceTargetRef::Ssh { host_id }) => (Some(host_id.clone()), None),
            _ => {
                return Err((
                    WorkspaceRestoreFailure::UnavailableTarget(
                        WorkspaceTargetUnavailableReason::UnknownKind,
                    ),
                    AppError::unsupported("tmux can attach only to a saved local or SSH target"),
                ));
            }
        };
        let tmux_target = TmuxTarget {
            host_id,
            profile_id,
            socket_name: binding.socket_name.clone(),
            socket_path: binding.socket_path.clone(),
            tmux_path: None,
        };
        if !tmux_binding_matches_target(pane, binding, &tmux_target) {
            return Err((
                WorkspaceRestoreFailure::UnavailableTarget(
                    WorkspaceTargetUnavailableReason::Malformed,
                ),
                AppError::invalid("The tmux workspace binding does not match the terminal target"),
            ));
        }
        return Ok((
            WorkspaceTerminalOpenKind::TmuxAttach {
                target: tmux_target,
                session_id: binding.session_id.clone(),
            },
            target,
        ));
    }

    Ok((WorkspaceTerminalOpenKind::Direct(target.clone()), target))
}

fn tmux_binding_matches_target(
    pane: &WorkspaceSessionPane,
    binding: &WorkspaceTmuxBinding,
    target: &TmuxTarget,
) -> bool {
    if target.validate().is_err() {
        return false;
    }
    let base_matches = match pane.target.as_ref() {
        Some(WorkspaceTargetRef::Local { profile_id }) => {
            target.host_id.is_none()
                && target.profile_id.as_deref()
                    == profile_id.as_deref().or(pane.profile_id.as_deref())
        }
        Some(WorkspaceTargetRef::Ssh { host_id }) => {
            target.host_id.as_ref() == Some(host_id) && target.profile_id.is_none()
        }
        _ => false,
    };
    base_matches
        && binding.socket_name.as_deref() == target.socket_name.as_deref()
        && binding.socket_path.as_deref() == target.socket_path.as_deref()
}

fn container_exec_command(
    pane: &WorkspaceSessionPane,
    workdir: Option<&str>,
) -> AppResult<Vec<String>> {
    let mut command = pane
        .shell
        .iter()
        .chain(pane.args.iter().flatten())
        .cloned()
        .collect::<Vec<_>>();
    if let Some(workdir) = workdir {
        let command_line = if command.is_empty() {
            "exec sh".to_owned()
        } else {
            let quoted = command
                .iter()
                .map(|part| shell_quote(part))
                .collect::<Vec<_>>()
                .join(" ");
            format!("exec {quoted}")
        };
        command = vec![
            "sh".to_owned(),
            "-lc".to_owned(),
            format!("cd -- {} && {command_line}", shell_quote(workdir)),
        ];
    }
    if command.is_empty() {
        command.push("sh".to_owned());
    }
    if command
        .iter()
        .any(|argument| argument.chars().any(char::is_control))
    {
        return Err(AppError::invalid("The container start arguments contain control characters"));
    }
    Ok(command)
}

async fn resolve_workspace_target(
    profiles: &ProfileService,
    hosts: Option<&HostManagementService>,
    pane: &WorkspaceSessionPane,
    cancel: &CancellationToken,
) -> Result<SessionTarget, (WorkspaceRestoreFailure, AppError)> {
    let Some(target_ref) = pane.target.as_ref() else {
        return Err((
            WorkspaceRestoreFailure::MissingTarget,
            AppError::not_found("Workspace terminal target"),
        ));
    };
    match target_ref {
        WorkspaceTargetRef::Unavailable { reason, .. } => Err((
            WorkspaceRestoreFailure::UnavailableTarget(*reason),
            AppError::unsupported("The saved terminal target cannot be restored right now"),
        )),
        WorkspaceTargetRef::Local { profile_id } => {
            let profile_id = profile_id.as_deref().or(pane.profile_id.as_deref());
            let mut target = if let Some(profile_id) = profile_id {
                let host_id =
                    dustterm_domain::identity::HostId::parse(profile_id).map_err(|_| {
                        (
                            WorkspaceRestoreFailure::MissingTarget,
                            AppError::invalid("The local profile ID is invalid"),
                        )
                    })?;
                hosts
                    .ok_or_else(|| {
                        (
                            WorkspaceRestoreFailure::MissingTarget,
                            AppError::unsupported("The local host directory service is not configured"),
                        )
                    })?
                    .local_session_target(&host_id, cancel)
                    .await
                    .map_err(|error| {
                        (
                            workspace_restore_failure_for_code(error.public_code()),
                            error,
                        )
                    })?
                    .ok_or_else(|| {
                        (
                            WorkspaceRestoreFailure::MissingTarget,
                            AppError::not_found("Local host used by the workspace"),
                        )
                    })?
            } else if let Some(shell) = pane.shell.as_deref() {
                local_target_from_pane(pane, shell).map_err(|error| {
                    (
                        workspace_restore_failure_for_code(error.public_code()),
                        error,
                    )
                })?
            } else {
                profiles
                    .default_local_session_target()
                    .await
                    .map_err(|error| {
                        (
                            workspace_restore_failure_for_code(error.public_code()),
                            error,
                        )
                    })?
            };
            if let Some(working_directory) = pane.current_cwd.as_ref().or(pane.cwd.as_ref()) {
                target.working_directory = Some(PathBuf::from(working_directory));
            }
            Ok(SessionTarget::Local(target))
        }
        WorkspaceTargetRef::Ssh { host_id } => {
            Ok(SessionTarget::Ssh(SshSessionTarget {
                host_id: host_id.clone(),
                working_directory: pane
                    .current_cwd
                    .as_ref()
                    .or(pane.cwd.as_ref())
                    .map(PathBuf::from),
                command: pane.remote_command.clone().map(SshInitialCommand::Shell),
            }))
        }
        WorkspaceTargetRef::Telnet { host_id } => {
            let host = load_workspace_host(hosts, host_id).await?;
            if host.protocol != RemoteProtocol::Telnet {
                return Err((
                    WorkspaceRestoreFailure::UnavailableTarget(
                        WorkspaceTargetUnavailableReason::UnknownKind,
                    ),
                    AppError::invalid("The workspace Telnet target does not match the host protocol"),
                ));
            }
            Ok(SessionTarget::Telnet(TelnetSessionTarget {
                host: host.endpoint.host,
                port: host.endpoint.port,
            }))
        }
        WorkspaceTargetRef::Serial { host_id } => {
            let host = load_workspace_host(hosts, host_id).await?;
            if host.protocol != RemoteProtocol::Serial {
                return Err((
                    WorkspaceRestoreFailure::UnavailableTarget(
                        WorkspaceTargetUnavailableReason::UnknownKind,
                    ),
                    AppError::invalid("The workspace serial target does not match the host protocol"),
                ));
            }
            let serial = host.serial.ok_or_else(|| {
                (
                    WorkspaceRestoreFailure::MissingTarget,
                    AppError::not_found("Serial configuration used by the workspace"),
                )
            })?;
            Ok(SessionTarget::Serial(serial))
        }
        WorkspaceTargetRef::DockerContainer { .. } => Err((
            WorkspaceRestoreFailure::UnavailableTarget(
                WorkspaceTargetUnavailableReason::UnknownKind,
            ),
            AppError::unsupported("A container terminal must be restored through container exec"),
        )),
    }
}

async fn load_workspace_host(
    hosts: Option<&HostManagementService>,
    host_id: &dustterm_domain::identity::HostId,
) -> Result<
    dustterm_application::connections::management::ManagedHost,
    (WorkspaceRestoreFailure, AppError),
> {
    let Some(hosts) = hosts else {
        return Err((
            WorkspaceRestoreFailure::MissingTarget,
            AppError::unsupported("The host directory service is not configured"),
        ));
    };
    hosts
        .load_host(host_id)
        .await
        .map_err(|error| {
            (
                workspace_restore_failure_for_code(error.public_code()),
                error,
            )
        })?
        .ok_or_else(|| {
            (
                WorkspaceRestoreFailure::MissingTarget,
                AppError::not_found("Host used by the workspace"),
            )
        })
}

fn local_target_from_pane(
    pane: &WorkspaceSessionPane,
    shell: &str,
) -> AppResult<LocalSessionTarget> {
    let program = OsString::from(shell);
    let args = pane
        .args
        .as_ref()
        .into_iter()
        .flatten()
        .map(OsString::from)
        .collect();
    let environment = pane
        .env
        .as_ref()
        .map(|values| {
            values
                .iter()
                .map(|(key, value)| (OsString::from(key), OsString::from(value)))
                .collect::<BTreeMap<_, _>>()
        })
        .unwrap_or_default();
    let working_directory = pane
        .current_cwd
        .as_ref()
        .or(pane.cwd.as_ref())
        .map(PathBuf::from);
    Ok(LocalSessionTarget {
        program,
        args,
        working_directory,
        environment,
    })
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct StartupWorkspaceFocusGate {
    pub(super) initial_install: bool,
    pub(super) window_active: bool,
    pub(super) terminal_center: bool,
    pub(super) startup_focus_owned: bool,
    pub(super) modal_open: bool,
    pub(super) focus_intent_pending: bool,
}

pub(super) fn startup_workspace_terminal_focus_target(
    gate: StartupWorkspaceFocusGate,
    active_terminal: Option<(&TabId, &TerminalLayoutNode)>,
    focused_pane: Option<&PaneId>,
) -> Option<(TabId, PaneId)> {
    if !gate.initial_install
        || !gate.window_active
        || !gate.terminal_center
        || !gate.startup_focus_owned
        || gate.modal_open
        || gate.focus_intent_pending
    {
        return None;
    }

    let (tab_id, layout) = active_terminal?;
    let pane_id = focused_pane
        .cloned()
        .filter(|pane_id| layout.contains_pane(pane_id))
        .or_else(|| layout.pane_ids().into_iter().next())?;
    Some((tab_id.clone(), pane_id))
}

fn should_recover_snapshot_conflict(
    error_code: PublicErrorCode,
    last_snapshot_error: bool,
) -> bool {
    error_code == PublicErrorCode::Conflict && !last_snapshot_error
}

#[cfg(test)]
#[path = "../../tests/unit/root_workspace_sessions.rs"]
mod tests;
