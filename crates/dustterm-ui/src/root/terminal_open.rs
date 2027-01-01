//! Opens every terminal pane: creation, first frame, cancelling and cleaning up.

use std::{future::Future, sync::Arc};

use gpui_kit::{
    AnyElement, AppContext as _, ClickEvent, Context, SharedString, Window,
    assets::IconName,
    component::{
        Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
    },
    div,
    prelude::*,
    px,
};
use dustterm_application::{
    AppError, PublicErrorCode,
    operations::OperationsService,
    platform::external_launch::ExternalTargetLease,
    sessions::{
        CreateSessionRequest, RenderSnapshotRequest, SessionChangeKind, SessionFilter,
        SessionService, SessionSubscription, TerminalPalette, UiSessionBinding,
    },
    workspace::{WorkspacePaneMode, WorkspaceSessionLoad, WorkspaceSessionSaveOutcome},
};
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::{SessionInfo, SessionLifecycle, SessionOwner, SessionTarget, TerminalSize},
};
use dustterm_terminal::snapshot::RenderSnapshot;
use tokio_util::sync::CancellationToken;

use super::{
    RootView, WorkspaceTerminalOpenKind,
    workspace_runtime::{OrphanCleanupInput, RuntimePanePhase, WorkspaceRuntime},
    workspace_sessions::workspace_restore_failure_for_code,
};
use crate::features::workspace_controller::{
    WorkspacePersistenceState, WorkspaceRestoreFailure, WorkspaceRestoreItemId,
};
use crate::features::workspace_tabs::{
    append_preferences_tab_projection, append_shared_sftp_workbench_projection,
};

pub(super) enum WorkspaceSnapshotSaveCompletion {
    NoChanges,
    Saved,
    Conflict,
    ReadbackConfirmedUncommitted,
    OutcomeUnknown,
    Busy,
    Failed(SharedString),
}

pub(super) fn normalize_workspace_save_result(
    result: Result<WorkspaceSessionSaveOutcome, AppError>,
) -> Result<WorkspaceSessionSaveOutcome, AppError> {
    match result {
        Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
            Ok(WorkspaceSessionSaveOutcome::OutcomeUnknown)
        }
        result => result,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorkspaceRecoveryAction {
    Readback,
    RetryUncommitted,
    ConfirmOverwrite,
    RetryFailed,
}

pub(super) fn workspace_recovery_actions(
    state: &WorkspacePersistenceState,
    has_error: bool,
) -> Vec<WorkspaceRecoveryAction> {
    match state {
        WorkspacePersistenceState::OutcomeUnknown { .. } => vec![WorkspaceRecoveryAction::Readback],
        WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. } => {
            vec![WorkspaceRecoveryAction::RetryUncommitted]
        }
        WorkspacePersistenceState::Conflict { latest } => {
            let mut actions = vec![WorkspaceRecoveryAction::Readback];
            if matches!(
                latest.as_ref(),
                WorkspaceSessionLoad::Loaded { .. } | WorkspaceSessionLoad::Missing
            ) {
                actions.push(WorkspaceRecoveryAction::ConfirmOverwrite);
            }
            actions
        }
        WorkspacePersistenceState::Failed => vec![WorkspaceRecoveryAction::RetryFailed],
        WorkspacePersistenceState::Clean | WorkspacePersistenceState::Dirty if has_error => {
            vec![WorkspaceRecoveryAction::RetryFailed]
        }
        _ => Vec::new(),
    }
}

struct PreparedWorkspaceSession {
    session: SessionInfo,
    snapshot: RenderSnapshot,
    subscription: SessionSubscription,
}

enum WorkspaceSessionOpenResult {
    Ready(PreparedWorkspaceSession),
    Failed {
        code: PublicErrorCode,
        message: SharedString,
        cleanup_pending: Option<(SessionInfo, Option<RenderSnapshot>)>,
        host_key: Option<super::host_key::HostKeyIssue>,
    },
}

pub(super) struct WorkspaceTerminalOpenRequest {
    pub(super) tab_id: TabId,
    pub(super) pane_id: PaneId,
    pub(super) kind: WorkspaceTerminalOpenKind,
    pub(super) size: TerminalSize,
    pub(super) lease: Option<ExternalTargetLease>,
    pub(super) transient: bool,
    pub(super) generation: u64,
    pub(super) cancellation: CancellationToken,
}

pub(super) struct WorkspaceTerminalWatchRequest {
    pub(super) tab_id: TabId,
    pub(super) pane_id: PaneId,
    pub(super) session_id: SessionId,
    pub(super) subscription: SessionSubscription,
    pub(super) cancellation: CancellationToken,
}

struct PendingLocalContainerCleanup<'a> {
    tab_id: &'a TabId,
    pane_id: &'a PaneId,
    target: &'a dustterm_domain::operations::ContainerTarget,
    session: &'a SessionInfo,
    snapshot: Option<&'a RenderSnapshot>,
    external_lease: Option<ExternalTargetLease>,
    transient: bool,
    status: SharedString,
}

struct TerminalSessionPresentation {
    palette: TerminalPalette,
    scrollback: usize,
}

fn next_lifecycle_context_request_generation(generation: &mut u64) -> u64 {
    *generation = generation.wrapping_add(1).max(1);
    *generation
}

pub(super) struct PaneInputBindingRequest {
    pub(super) generation: u64,
    pub(super) owner: SessionOwner,
    pub(super) output_during_lookup: Option<bool>,
}

fn register_lifecycle_context_request(
    generation: &mut u64,
    requests: &mut std::collections::HashMap<SessionId, PaneInputBindingRequest>,
    session_id: SessionId,
    owner: SessionOwner,
) -> u64 {
    let request_generation = next_lifecycle_context_request_generation(generation);
    requests.insert(
        session_id,
        PaneInputBindingRequest {
            generation: request_generation,
            owner,
            output_during_lookup: Some(false),
        },
    );
    request_generation
}

fn lifecycle_context_request_is_current(
    current: Option<&PaneInputBindingRequest>,
    request_generation: u64,
    owner: &SessionOwner,
) -> bool {
    current
        .is_some_and(|request| request.generation == request_generation && &request.owner == owner)
}

fn lifecycle_context_generation_is_current(
    context_generation: u64,
    observed_generation: Option<u64>,
) -> bool {
    observed_generation.is_none_or(|generation| context_generation >= generation)
}

pub(super) fn lifecycle_retains_terminal_history(lifecycle: SessionLifecycle) -> bool {
    matches!(
        lifecycle,
        SessionLifecycle::Exited | SessionLifecycle::Failed
    )
}

impl RootView {
    pub(super) fn restore_kept_workspace_pane_input(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        cx: &mut Context<RootView>,
    ) {
        let Some(session_id) = self.workspace_runtime.pane(pane_id).and_then(|pane| {
            (pane.phase == RuntimePanePhase::Ready && pane.tab_id == *tab_id)
                .then(|| pane.session_id.clone())
                .flatten()
        }) else {
            return;
        };
        let owner = SessionOwner::Ui {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        };
        let _ = self.ensure_pane_input_handler(session_id.clone(), owner, cx);
        self.request_terminal_input_context_reconcile(
            tab_id.clone(),
            pane_id.clone(),
            session_id,
            false,
            cx,
        );
        self.request_workspace_pane_snapshot(tab_id.clone(), pane_id.clone(), cx);
    }

    fn request_terminal_input_context_reconcile(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        session_id: SessionId,
        require_visible_tab: bool,
        cx: &mut Context<Self>,
    ) {
        let owner = SessionOwner::Ui {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        };
        let snapshot_tab_id = tab_id.clone();
        let snapshot_pane_id = pane_id.clone();
        if self.workspace_runtime.session_for_pane(&pane_id) != Some(&session_id)
            || self.session_command_owner(&session_id).as_ref() != Some(&owner)
        {
            return;
        }
        if require_visible_tab && !self.workspace_tab_is_visible(&tab_id) {
            return;
        }
        let request_generation = register_lifecycle_context_request(
            &mut self.pane_input_binding_request_generation,
            &mut self.pane_input_binding_requests,
            session_id.clone(),
            owner.clone(),
        );
        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        let window_handle = self.window_handle;
        let root_entity = cx.entity();
        cx.spawn(async move |_this, cx| {
            let lookup_session_id = session_id.clone();
            let lookup_owner = owner.clone();
            let input_context = executor
                .run(move |_| async move {
                    sessions
                        .terminal_view_context(lookup_session_id, lookup_owner)
                        .await
                })
                .await;
            let _ = cx.update_window(window_handle, move |_, window, app| {
                root_entity.update(app, |root, cx| {
                    if root.workspace_runtime.session_for_pane(&pane_id) != Some(&session_id)
                        || root.session_command_owner(&session_id).as_ref() != Some(&owner)
                        || !lifecycle_context_request_is_current(
                            root.pane_input_binding_requests.get(&session_id),
                            request_generation,
                            &owner,
                        )
                    {
                        return;
                    }
                    let output_during_lookup = root
                        .pane_input_binding_requests
                        .remove(&session_id)
                        .and_then(|request| request.output_during_lookup)
                        .unwrap_or(false);
                    if require_visible_tab && !root.workspace_tab_is_visible(&tab_id) {
                        return;
                    }
                    if root
                        .session_action_projection(&pane_id)
                        .is_some_and(|projection| projection.attempt_id.is_some())
                    {
                        root.retire_pane_input_handler_for_history(&session_id, None, window, cx);
                        return;
                    }
                    let stale_observation = matches!(
                        input_context.as_ref(),
                        Ok(Some((_, Some(context)))) if !lifecycle_context_generation_is_current(
                            context.session_generation,
                            root.session_action_projection(&pane_id)
                                .map(|projection| projection.binding.session_generation),
                        )
                    );
                    if output_during_lookup
                        && (stale_observation
                            || !matches!(
                                input_context.as_ref(),
                                Ok(Some((SessionLifecycle::Running, Some(_))))
                            ))
                    {
                        root.request_terminal_input_context_reconcile(
                            tab_id,
                            pane_id,
                            session_id,
                            require_visible_tab,
                            cx,
                        );
                        return;
                    }
                    if stale_observation {
                        return;
                    }
                    match input_context {
                        Ok(Some((SessionLifecycle::Starting, None))) => {
                            root.retire_pane_input_handler_for_history(
                                &session_id,
                                None,
                                window,
                                cx,
                            );
                        }
                        Ok(Some((lifecycle, Some(context))))
                            if lifecycle_retains_terminal_history(lifecycle)
                                && context.session_id == session_id
                                && context.owner == owner =>
                        {
                            let binding = UiSessionBinding {
                                session_id: context.session_id,
                                owner: context.owner,
                                session_generation: context.session_generation,
                            };
                            root.retire_pane_input_handler_for_history(
                                &session_id,
                                Some(binding),
                                window,
                                cx,
                            );
                        }
                        Ok(Some((SessionLifecycle::Running, Some(context))))
                            if context.session_id == session_id && context.owner == owner =>
                        {
                            let binding = UiSessionBinding {
                                session_id: context.session_id.clone(),
                                owner: context.owner.clone(),
                                session_generation: context.session_generation,
                            };
                            if root.workspace_tab_is_visible(&tab_id) {
                                root.install_pane_input_handler(
                                    binding.clone(),
                                    context,
                                    window,
                                    cx,
                                );
                            } else if root.terminal_view_bindings.get(&session_id).is_some_and(
                                |current| {
                                    current != &binding
                                        || !root.pane_input_handlers.contains_key(&session_id)
                                },
                            ) {
                                root.invalidate_pane_input_handler(&session_id, cx);
                            }
                        }
                        Ok(Some((_, Some(_)))) => {
                            root.invalidate_pane_input_handler(&session_id, cx);
                            root.status = Some("The input binding changed after the terminal reconnected; the old input was turned off.".into());
                            cx.notify();
                        }
                        Ok(Some(_)) | Ok(None) => {
                            root.invalidate_pane_input_handler(&session_id, cx);
                        }
                        Err(error) => {
                            root.invalidate_pane_input_handler(&session_id, cx);
                            root.status = Some(crate::locale::static_text(error.public_message()).into());
                            cx.notify();
                        }
                    }
                    root.refresh_session_reconnect_state(tab_id, pane_id, cx);
                    root.request_workspace_pane_snapshot(snapshot_tab_id, snapshot_pane_id, cx);
                });
            });
        })
        .detach();
    }

    pub(super) fn request_snapshot_binding_reconcile(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        session_id: SessionId,
        cx: &mut Context<Self>,
    ) {
        let _ = self
            .workspace_runtime
            .invalidate_session_snapshot(&pane_id, &session_id);
        self.request_terminal_input_context_reconcile(tab_id, pane_id, session_id, false, cx);
    }

    pub(super) fn open_workspace_terminal_pane(
        &mut self,
        request: WorkspaceTerminalOpenRequest,
        cx: &mut Context<RootView>,
    ) -> Result<(), SharedString> {
        let WorkspaceTerminalOpenRequest {
            tab_id,
            pane_id,
            kind,
            size,
            lease,
            transient,
            generation,
            cancellation,
        } = request;
        if !self.workspace_restore_is_current(&pane_id, generation) {
            return Err(crate::locale::text(
                "The terminal pane restore request is no longer current.",
            ));
        }
        let runtime = self
            .workspace_runtime
            .pane(&pane_id)
            .ok_or_else(|| SharedString::from("The terminal pane reservation expired."))?;
        if runtime.tab_id != tab_id
            || !matches!(
                runtime.phase,
                RuntimePanePhase::RestorePending | RuntimePanePhase::RestoreFailed
            )
        {
            return Err(crate::locale::text(
                "This terminal pane cannot start another session in its current state.",
            ));
        }
        let split_operation_id = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .and_then(|operation| match operation {
                crate::features::workspace_controller::WorkspaceResourceOperation::CreatePane {
                    operation_id,
                    tab_id: pending_tab_id,
                    pane,
                    ..
                } if pending_tab_id == &tab_id && pane.id == pane_id => Some(operation_id.clone()),
                crate::features::workspace_controller::WorkspaceResourceOperation::CreatePane {
                    ..
                }
                | crate::features::workspace_controller::WorkspaceResourceOperation::ClosePane {
                    ..
                }
                | crate::features::workspace_controller::WorkspaceResourceOperation::CloseTab {
                    ..
                } => None,
            })
            .filter(|operation_id| {
                self.workspace_resource_operations
                    .get(&pane_id)
                    .is_some_and(|entry| entry.operation_id() == operation_id.as_str())
            });

        let orphan_lease = lease.clone();
        self.workspace_runtime
            .set_resource_owner(&pane_id, lease, transient)
            .map_err(|_| SharedString::from("The terminal pane's resource owner could not be registered."))?;
        self.status = Some(crate::locale::text("Starting terminal session…"));
        self.refresh_workspace_views(cx);
        cx.notify();

        let services = self.services.clone();
        let executor = services.executor.clone();
        let sessions = services.sessions.clone();
        let operations = services.operations.clone();
        let host_key_target = match &kind {
            WorkspaceTerminalOpenKind::Direct(SessionTarget::Ssh(target)) => Some(target.clone()),
            _ => None,
        };
        let palette = self.current_terminal_palette();
        let scrollback = self.terminal_scrollback;
        let restore_cancel = cancellation.clone();
        let is_new_tab_creation = self
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| {
                !controller
                    .snapshot()
                    .terminal_tabs
                    .iter()
                    .any(|tab| tab.id() == &tab_id)
            });
        let unpublished_transient_local_container_target =
            unpublished_transient_local_container_target(&kind, transient, is_new_tab_creation);
        let active_tab_at_open = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.snapshot().active_tab_id.clone());
        let center_panel_at_open = self.center_panel;
        let window_handle = self.window_handle;
        let create_tab_id = tab_id.clone();
        let create_pane_id = pane_id.clone();

        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |task_cancellation| async move {
                    if task_cancellation.is_cancelled() || restore_cancel.is_cancelled() {
                        return Ok(WorkspaceSessionOpenResult::Failed {
                            code: PublicErrorCode::Cancelled,
                            message: crate::locale::text(
                                "Terminal pane restore was cancelled.",
                            ),
                            cleanup_pending: None,
                            host_key: None,
                        });
                    }
                    let create_cancellation = task_cancellation.child_token();
                    let cancellation_for_prepare = create_cancellation.clone();
                    let mut prepare = Box::pin(prepare_workspace_session(
                        sessions,
                        operations,
                        kind,
                        SessionOwner::Ui {
                            tab_id: create_tab_id,
                            pane_id: create_pane_id,
                        },
                        size,
                        TerminalSessionPresentation { palette, scrollback },
                        cancellation_for_prepare,
                    ));
                    let mut restore_cancelled = Box::pin(restore_cancel.cancelled());
                    let mut restore_cancel_applied = false;
                    let result = std::future::poll_fn(move |task_context| {
                        if !restore_cancel_applied
                            && restore_cancelled.as_mut().poll(task_context).is_ready()
                        {
                            restore_cancel_applied = true;
                            create_cancellation.cancel();
                        }
                        prepare.as_mut().poll(task_context)
                    })
                    .await;
                    Ok(result)
                })
                .await;

            let result = match result {
                Ok(result) => result,
                Err(error) => WorkspaceSessionOpenResult::Failed {
                    code: error.public_code(),
                    message: crate::locale::static_text(error.public_message()).to_owned().into(),
                    cleanup_pending: None,
                    host_key: super::host_key::issue_from_error(&error),
                },
            };

            let mut completion = Some(result);
            let mut subscription = None;
            let mut cleanup_pending = None;
            let mut host_key_prompt = None;
            let mut split_batch_aborted = false;
            let accepted = this.update(cx, |root, cx| {
                if !root.workspace_restore_is_current(&pane_id, generation) {
                    return false;
                }

                let Some(open_result) = completion.take() else {
                    if root.workspace_runtime.mark_restore_failed(&pane_id).is_err() {
                        root.status = Some(crate::locale::text(
                            "The terminal startup result is missing and the workspace pane changed state.",
                        ));
                    }
                    if let Some(controller) = root.workspace_controller.as_mut()
                        && controller
                            .restore_status(&WorkspaceRestoreItemId::Pane(pane_id.clone()))
                            .is_some()
                        && let Err(error) = controller.record_restore_result(
                            WorkspaceRestoreItemId::Pane(pane_id.clone()),
                            Err(WorkspaceRestoreFailure::ResourceFailure),
                        )
                    {
                        root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                    }
                    let rolled_back = root.rollback_unpublished_terminal_creation(
                        &tab_id,
                        &pane_id,
                        generation,
                    );
                    if !rolled_back {
                        root.finish_pending_terminal_creation(&tab_id, &pane_id, generation);
                    }
                    root.status = Some(crate::locale::text(
                        "The terminal startup result is missing. This connection was not confirmed; start it again.",
                    ));
                    root.refresh_workspace_views(cx);
                    return true;
                };
                match open_result {
                    WorkspaceSessionOpenResult::Ready(prepared) => {
                        root.finish_pending_terminal_creation(&tab_id, &pane_id, generation);
                        let session_id = prepared.session.session_id.clone();
                        let target = prepared.session.target.clone();
                        let session_size = prepared.session.size;
                        if prepared.snapshot.session_id != session_id
                            || prepared.snapshot.size != session_size
                        {
                            let message = crate::locale::text(
                                "The terminal's first frame does not match its session identity or size; the resource is retained for cleanup.",
                            );
                            cleanup_pending = Some((
                                prepared.session,
                                Some(prepared.snapshot),
                                message.clone(),
                            ));
                            split_batch_aborted |= root.fail_workspace_split_after_ready(
                                &tab_id,
                                &pane_id,
                                message,
                                cx,
                            );
                            return true;
                        }
                        if root.workspace_runtime.install_session(
                            &pane_id,
                            session_id.clone(),
                            target.clone(),
                            session_size,
                        ).is_err() {
                            let message = crate::locale::text(
                                "The terminal started, but the pane is occupied by another session.",
                            );
                            cleanup_pending = Some((
                                prepared.session,
                                Some(prepared.snapshot),
                                message.clone(),
                            ));
                            split_batch_aborted |= root.fail_workspace_split_after_ready(
                                &tab_id,
                                &pane_id,
                                message,
                                cx,
                            );
                            return true;
                        }
                        let accepted_snapshot = root.workspace_runtime.accept_initial_snapshot(
                            &pane_id,
                            &session_id,
                            prepared.snapshot.clone(),
                        );
                        if !matches!(accepted_snapshot, Ok(true)) {
                            let base_message = crate::locale::text(
                                "The terminal started, but its first frame did not match the pane; retry closing it.",
                            );
                            let phase_error = match root.workspace_runtime.begin_close(&pane_id) {
                                Ok(closing)
                                    if matches!(
                                        root.workspace_runtime
                                            .mark_close_failed(&pane_id, &closing),
                                        Ok(true)
                                    ) => None,
                                Ok(_) | Err(_) => Some(crate::locale::text(
                                    "The pane could not be returned to a retryable close state.",
                                )),
                            };
                            let message = phase_error.map_or_else(
                                || base_message.clone(),
                                |error| SharedString::from(format!("{base_message} {error}")),
                            );
                            let abort_reason = message.clone();
                            if root
                                .workspace_runtime
                                .set_status(&pane_id, Some(message.clone()))
                                .is_err()
                            {
                                root.status = Some(crate::locale::text(
                                    "The terminal started but its first-frame failure could not be attached to the pane.",
                                ));
                            } else {
                                root.status = Some(message);
                            }
                            split_batch_aborted |= root.fail_workspace_split_after_ready(
                                &tab_id,
                                &pane_id,
                                abort_reason,
                                cx,
                            );
                            return true;
                        }

                        root.seed_keyword_trigger_snapshot(&session_id, &prepared.snapshot, cx);
                        if root.workspace_runtime.set_status(&pane_id, None).is_err() {
                            let message = crate::locale::text(
                                "The terminal is ready, but pane state could not be updated.",
                            );
                            root.status = Some(message.clone());
                            split_batch_aborted |= root.fail_workspace_split_after_ready(
                                &tab_id,
                                &pane_id,
                                message,
                                cx,
                            );
                            return true;
                        }
                        let Some(_layout) = root.workspace_runtime.tab_layout(&tab_id).cloned() else {
                            let message = crate::locale::text(
                                "The workspace has no layout for this tab; the terminal remains available for cleanup.",
                            );
                            let close_state = match root.workspace_runtime.begin_close(&pane_id) {
                                Ok(closing)
                                    if matches!(
                                        root.workspace_runtime
                                            .mark_close_failed(&pane_id, &closing),
                                        Ok(true)
                                    ) => None,
                                Ok(_) | Err(_) => Some(crate::locale::text(
                                    "The pane could not be returned to a retryable close state.",
                                )),
                            };
                            let message = close_state.map_or_else(
                                || message.clone(),
                                |error| SharedString::from(format!("{message} {error}")),
                            );
                            let abort_reason = message.clone();
                            if root
                                .workspace_runtime
                                .set_status(&pane_id, Some(message.clone()))
                                .is_err()
                            {
                                root.status = Some(crate::locale::text(
                                    "The terminal has no layout and its pane error state could not be recorded.",
                                ));
                            } else {
                                root.status = Some(message);
                            }
                            split_batch_aborted |= root.fail_workspace_split_after_ready(
                                &tab_id,
                                &pane_id,
                                abort_reason,
                                cx,
                            );
                            return true;
                        };

                        if let Some(controller) = root.workspace_controller.as_mut()
                            && controller
                                .restore_status(&WorkspaceRestoreItemId::Pane(pane_id.clone()))
                                .is_some()
                            && let Err(error) = controller.record_restore_result(
                                WorkspaceRestoreItemId::Pane(pane_id.clone()),
                                Ok(()),
                            )
                        {
                            root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                        }
                        if root.host_shutdown_requested {
                            cx.notify();
                            return true;
                        }
                        let tab_already_persisted = root
                            .workspace_controller
                            .as_ref()
                            .is_some_and(|controller| {
                                controller
                                    .snapshot()
                                    .terminal_tabs
                                    .iter()
                                    .any(|tab| tab.id() == &tab_id)
                            });
                        let is_split_completion = root
                            .workspace_controller
                            .as_ref()
                            .and_then(|controller| controller.pending_resource_operation())
                            .is_some_and(|operation| {
                                matches!(operation,
                                    crate::features::workspace_controller::WorkspaceResourceOperation::CreatePane {
                                        tab_id: operation_tab,
                                        pane,
                                        ..
                                    } if operation_tab == &tab_id && pane.id == pane_id
                                )
                            });
                        let is_new_tab = !tab_already_persisted && !is_split_completion;
                        let activate_new_tab = is_new_tab
                            && root
                                .workspace_controller
                                .as_ref()
                                .and_then(|controller| controller.snapshot().active_tab_id.clone())
                                == active_tab_at_open
                            && root.center_panel == center_panel_at_open;
                        if let Some(previous) = root
                            .session_watch_cancellations
                            .insert(session_id.clone(), cancellation.clone())
                        {
                            previous.cancel();
                        }
                        if is_split_completion {
                            root.complete_workspace_split_after_open_ack(
                                &tab_id,
                                &pane_id,
                                generation,
                                cx,
                            );
                        } else {
                            root.persist_ready_workspace_pane(
                                &tab_id,
                                &pane_id,
                                activate_new_tab,
                                is_new_tab,
                                cx,
                            );
                        }
                        if root.status.as_ref().is_some_and(|status| {
                            crate::locale::is_text(status, &["Starting terminal session…"])
                        }) {
                            root.status = None;
                        }
                        root.finish_workspace_restore(&pane_id, generation, cx);
                        root.refresh_session_reconnect_state(tab_id.clone(), pane_id.clone(), cx);
                        root.request_keyword_trigger_snapshot(tab_id.clone(), pane_id.clone(), session_id.clone(), cx);
                        root.request_terminal_input_context_reconcile(
                            tab_id.clone(),
                            pane_id.clone(),
                            session_id.clone(),
                            true,
                            cx,
                        );
                        subscription = Some(prepared.subscription);
                        true
                    }
                    WorkspaceSessionOpenResult::Failed {
                        code,
                        message,
                        cleanup_pending,
                        host_key,
                    } => {
                        if cleanup_pending.is_none()
                            && let Some(issue) = host_key
                            && let Some(target) = host_key_target.clone()
                        {
                            host_key_prompt = Some((issue, super::host_key::HostKeyRetry {
                                tab_id: tab_id.clone(), pane_id: pane_id.clone(), generation,
                                target, new_tab: is_new_tab_creation, lease: orphan_lease.clone(), reconnect_binding: None,
                            }));
                        }
                        if let Some(controller) = root.workspace_controller.as_mut() {
                            controller.fail_pending_create_pane(
                                &tab_id,
                                &pane_id,
                                workspace_restore_failure_for_code(code),
                            );
                        }
                        if let Some((session, snapshot)) = cleanup_pending {
                            root.finish_pending_terminal_creation(&tab_id, &pane_id, generation);
                            let safe = crate::locale::text(
                                "Terminal initialization failed and cleanup is still pending; retry closing it.",
                            );
                            let message = SharedString::from(format!("{safe} {message}"));
                            if let Some(target) = unpublished_transient_local_container_target
                                .as_ref()
                                && retain_unpublished_transient_local_container_cleanup(
                                    root,
                                    PendingLocalContainerCleanup {
                                        tab_id: &tab_id,
                                        pane_id: &pane_id,
                                        target,
                                        session: &session,
                                        snapshot: snapshot.as_ref(),
                                        external_lease: orphan_lease.clone(),
                                        transient,
                                        status: message.clone(),
                                    },
                                    cx,
                                )
                            {
                                return true;
                            }
                            let session_id = session.session_id.clone();
                            let target = session.target.clone();
                            let session_size = session.size;
                            if root.workspace_runtime.retain_cleanup_session(
                                &pane_id,
                                session_id.clone(),
                                target.clone(),
                                session_size,
                                snapshot.clone(),
                                message.clone(),
                            ).is_err() {
                                let retained = root.workspace_runtime.retain_orphan_cleanup(
                                    OrphanCleanupInput {
                                        tab_id: tab_id.clone(),
                                        pane_id: pane_id.clone(),
                                        session_id,
                                        target,
                                        size: session_size,
                                        snapshot,
                                        status: message.clone(),
                                        external_lease: orphan_lease.clone(),
                                        transient,
                                    },
                                );
                                root.refresh_workspace_orphan_cleanup(cx);
                                root.status = Some(if retained.is_ok() {
                                    message.clone()
                                } else {
                                    crate::locale::text(
                                        "Terminal initialization failed and its cleanup owner could not be retained; workspace close will not commit.",
                                    )
                                });
                            } else {
                                root.status = Some(message.clone());
                            }
                            root.refresh_workspace_views(cx);
                        } else {
                            if let Some(target) = unpublished_transient_local_container_target
                                .as_ref()
                                .filter(|target| {
                                    can_discard_unpublished_transient_local_container_reservation(
                                        &root.workspace_runtime,
                                        &tab_id,
                                        &pane_id,
                                        target,
                                    )
                                })
                                && discard_unpublished_transient_local_container_reservation(
                                    &mut root.workspace_runtime,
                                    &tab_id,
                                    &pane_id,
                                    target,
                                )
                            {
                                root.cancel_workspace_restore(&pane_id);
                                root.status = Some(message);
                                root.refresh_workspace_views(cx);
                                cx.notify();
                                return true;
                            }
                            if root.workspace_runtime.mark_restore_failed(&pane_id).is_err()
                                || root.workspace_runtime.set_status(&pane_id, Some(message.clone())).is_err()
                            {
                                root.status = Some(crate::locale::text(
                                    "Terminal startup failed and the pane state could not be updated.",
                                ));
                            }
                            // Many hosts can be connecting at once, so the message names the host.
                            root.status = Some(
                                root.pending_terminal_creations
                                    .iter()
                                    .find(|creation| {
                                        creation.target.is_some()
                                            && creation.owner.matches(&tab_id, &pane_id, generation)
                                    })
                                    .map_or_else(
                                        || message.clone(),
                                        |creation| format!("{}: {message}", creation.title).into(),
                                    ),
                            );
                            if let Some(controller) = root.workspace_controller.as_mut()
                                && controller
                                    .restore_status(&WorkspaceRestoreItemId::Pane(pane_id.clone()))
                                    .is_some()
                                && let Err(error) = controller.record_restore_result(
                                    WorkspaceRestoreItemId::Pane(pane_id.clone()),
                                    Err(WorkspaceRestoreFailure::ResourceFailure),
                                )
                            {
                                root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                            }
                            let rolled_back = root.rollback_unpublished_terminal_creation(
                                &tab_id,
                                &pane_id,
                                generation,
                            );
                            if !rolled_back {
                                root.finish_pending_terminal_creation(
                                    &tab_id,
                                    &pane_id,
                                    generation,
                                );
                            }
                            root.refresh_workspace_views(cx);
                        }
                        let failure_reason = root.status.clone();
                        root.abort_split_batch_for_pane(&pane_id, failure_reason, cx);
                        root.finish_workspace_restore(&pane_id, generation, cx);
                        false
                    }
                }
            });

            if let Some((issue, retry)) = host_key_prompt.take() {
                let root = this.clone();
                let _ = cx.update_window(window_handle, move |_, window, app| {
                    let _ = root.update(app, |root, cx| root.present_host_key_issue(issue, retry, window, cx));
                });
            }
            if let Some(stale_result) = completion.take() {
                let stale_session = match stale_result {
                    WorkspaceSessionOpenResult::Ready(prepared) => Some((
                        prepared.session,
                        Some(prepared.snapshot),
                        crate::locale::text(
                            "The restore request expired; this terminal requires cleanup.",
                        ),
                    )),
                    WorkspaceSessionOpenResult::Failed {
                        cleanup_pending: Some((session, snapshot)),
                        message,
                        ..
                    } => Some((session, snapshot, message)),
                    WorkspaceSessionOpenResult::Failed { cleanup_pending: None, .. } => None,
                };
                if let Some((session, snapshot, message)) = stale_session {
                    let close_port = services.sessions.clone();
                    let close_id = session.session_id.clone();
                    let close_result = executor
                        .run(move |_| async move { close_port.close(close_id).await })
                        .await;
                    let cleanup_confirmed = close_result.is_ok();
                    let close_error = close_result.err();
                    let split_operation_id = split_operation_id.clone();
                    let split_tab_id = tab_id.clone();
                    let split_pane_id = pane_id.clone();
                    let _ = this.update(cx, |root, cx| {
                        if let Some(close_error) = close_error {
                            let full_message = SharedString::from(format!(
                                "{} {}: {}",
                                crate::locale::text(
                                    "Session cleanup failed; the pane retains this resource:",
                                ),
                                message,
                                crate::locale::static_text(close_error.public_message()),
                            ));
                            let session_id = session.session_id.clone();
                            let target = session.target.clone();
                            let session_size = session.size;
                            let retained = root.workspace_runtime.retain_orphan_cleanup(
                                OrphanCleanupInput {
                                    tab_id: tab_id.clone(),
                                    pane_id: pane_id.clone(),
                                    session_id: session_id.clone(),
                                    target,
                                    size: session_size,
                                    snapshot: snapshot.clone(),
                                    status: full_message.clone(),
                                    external_lease: orphan_lease.clone(),
                                    transient,
                                },
                            );
                            root.refresh_workspace_orphan_cleanup(cx);
                            root.status = Some(if retained.is_ok() {
                                full_message.clone()
                            } else {
                                crate::locale::text(
                                    "A stale session could not be closed or retained for cleanup.",
                                )
                            });
                            root.refresh_workspace_views(cx);
                            cx.notify();
                        }
                        if let Some(operation_id) = split_operation_id.as_deref() {
                            if cleanup_confirmed {
                                root.schedule_cancelled_workspace_split_finalize(
                                    &split_tab_id,
                                    &split_pane_id,
                                    operation_id,
                                    cx,
                                );
                            }
                        } else {
                            root.complete_pending_workspace_close_after_restore_ack(&pane_id, cx);
                        }
                    });
                } else {
                    let split_operation_id = split_operation_id.clone();
                    let split_tab_id = tab_id.clone();
                    let split_pane_id = pane_id.clone();
                    let _ = this.update(cx, |root, cx| {
                        if let Some(operation_id) = split_operation_id.as_deref() {
                            root.schedule_cancelled_workspace_split_finalize(
                                &split_tab_id,
                                &split_pane_id,
                                operation_id,
                                cx,
                            );
                        } else {
                            root.complete_pending_workspace_close_after_restore_ack(&pane_id, cx);
                        }
                    });
                }
                return;
            }
            if !matches!(accepted, Ok(true)) || cleanup_pending.is_some() {
                if let Some((session, snapshot, message)) = cleanup_pending {
                    let _ = this.update(cx, |root, cx| {
                        if let Some(target) = unpublished_transient_local_container_target
                            .as_ref()
                            && retain_unpublished_transient_local_container_cleanup(
                                root,
                                PendingLocalContainerCleanup {
                                    tab_id: &tab_id,
                                    pane_id: &pane_id,
                                    target,
                                    session: &session,
                                    snapshot: snapshot.as_ref(),
                                    external_lease: orphan_lease.clone(),
                                    transient,
                                    status: message.clone(),
                                },
                                cx,
                            )
                        {
                            return;
                        }
                        root.retain_failed_terminal_open_cleanup(
                            FailedOpenCleanup {
                                tab_id: tab_id.clone(),
                                pane_id: pane_id.clone(),
                                session_id: session.session_id.clone(),
                                target: session.target.clone(),
                                size: session.size,
                                snapshot,
                                status: message,
                                external_lease: orphan_lease.clone(),
                                transient,
                            },
                            split_batch_aborted,
                            cx,
                        );
                        root.refresh_workspace_views(cx);
                        cx.notify();
                    });
                }
                return;
            }

            let Some(updates) = subscription else {
                return;
            };
            let _ = this.update(cx, |root, cx| {
                let Some(session_id) = root.workspace_runtime.session_for_pane(&pane_id).cloned() else {
                    return;
                };
                root.watch_workspace_terminal_session(
                    WorkspaceTerminalWatchRequest {
                        tab_id,
                        pane_id,
                        session_id,
                        subscription: updates,
                        cancellation,
                    },
                    cx,
                );
            });
        })
        .detach();
        Ok(())
    }

    pub(super) fn watch_workspace_terminal_session(
        &mut self,
        request: WorkspaceTerminalWatchRequest,
        cx: &mut Context<Self>,
    ) {
        let WorkspaceTerminalWatchRequest {
            tab_id,
            pane_id,
            session_id: watch_session_id,
            subscription: mut updates,
            cancellation,
        } = request;
        let lifecycle_sessions = self.services.sessions.clone();
        let lifecycle_executor = self.services.executor.clone();
        let opened = std::time::Instant::now();
        let ended_session_id = watch_session_id.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let change = match updates.recv(&cancellation).await {
                    Ok(Some(change)) => change,
                    Ok(None) | Err(_) => break,
                };
                if matches!(
                    change.kind,
                    SessionChangeKind::Lifecycle | SessionChangeKind::Closed
                ) {
                    if change.kind == SessionChangeKind::Closed {
                        let pane_owner_request = this
                            .update(cx, |root, _| {
                                if root.workspace_runtime.session_for_pane(&pane_id)
                                    != Some(&watch_session_id)
                                {
                                    return None;
                                }
                                let owner = SessionOwner::Ui {
                                    tab_id: tab_id.clone(),
                                    pane_id: pane_id.clone(),
                                };
                                let request_generation = next_lifecycle_context_request_generation(
                                    &mut root.pane_input_binding_request_generation,
                                );
                                root.pane_input_binding_requests.insert(
                                    watch_session_id.clone(),
                                    PaneInputBindingRequest {
                                        generation: request_generation,
                                        owner,
                                        output_during_lookup: None,
                                    },
                                );
                                Some(())
                            })
                            .ok()
                            .flatten();
                        if pane_owner_request.is_some() {
                            let _ = this.update(cx, |root, cx| {
                                if root.workspace_runtime.session_for_pane(&pane_id)
                                    == Some(&watch_session_id)
                                {
                                    root.invalidate_pane_input_handler(&watch_session_id, cx);
                                    root.record_closed_session_for_container_panel(
                                        &tab_id,
                                        &pane_id,
                                        &watch_session_id,
                                    );
                                    root.refresh_operations_panel_targets(cx);
                                    cx.notify();
                                }
                            });
                        }
                    } else {
                        let _ = this.update(cx, |root, cx| {
                            if !root
                                .workspace_runtime
                                .snapshot_session_is_current(&pane_id, &watch_session_id)
                            {
                                return;
                            }
                            let _ = root
                                .workspace_runtime
                                .invalidate_session_snapshot(&pane_id, &watch_session_id);
                            root.request_terminal_input_context_reconcile(
                                tab_id.clone(),
                                pane_id.clone(),
                                watch_session_id.clone(),
                                false,
                                cx,
                            );
                            root.refresh_workspace_views(cx);
                            cx.notify();
                        });
                    }
                    let owner = this
                        .update(cx, |root, _| {
                            root.container_exec_refresh_targets
                                .contains_key(&pane_id)
                                .then(|| SessionOwner::Ui {
                                    tab_id: tab_id.clone(),
                                    pane_id: pane_id.clone(),
                                })
                        })
                        .ok()
                        .flatten();
                    if let Some(owner) = owner {
                        let terminal_ended = if change.kind == SessionChangeKind::Closed {
                            true
                        } else {
                            let sessions = lifecycle_sessions.clone();
                            let filter = SessionFilter {
                                owner: Some(owner),
                                target: None,
                            };
                            let current = lifecycle_executor
                                .run(move |_task_cancellation| async move {
                                    sessions.list(filter).await
                                })
                                .await
                                .ok()
                                .and_then(|sessions| {
                                    sessions
                                        .into_iter()
                                        .find(|session| session.session_id == watch_session_id)
                                });
                            current.is_some_and(|session| {
                                matches!(
                                    session.lifecycle,
                                    SessionLifecycle::Exited
                                        | SessionLifecycle::Closed
                                        | SessionLifecycle::Failed
                                )
                            })
                        };
                        if terminal_ended {
                            let _ = this.update(cx, |root, cx| {
                                if root.workspace_runtime.session_for_pane(&pane_id)
                                    == Some(&watch_session_id)
                                {
                                    root.mark_container_exec_target_dirty(&pane_id, cx);
                                }
                            });
                        }
                    }
                }
                if matches!(
                    change.kind,
                    SessionChangeKind::Output | SessionChangeKind::Lifecycle
                ) {
                    let source = this
                        .update(cx, |root, _| {
                            let visible = root.center_panel == super::CenterPanel::Terminal
                                && root
                                    .workspace_controller
                                    .as_ref()
                                    .is_some_and(|controller| {
                                        controller.snapshot().active_tab_id.as_ref()
                                            == Some(&tab_id)
                                    })
                                && super::preferences::interaction_policy(root)
                                    .is_some_and(|policy| policy.command_block_rail_visible(true));
                            (visible
                                && root.workspace_runtime.session_for_pane(&pane_id)
                                    == Some(&watch_session_id))
                            .then(|| root.workspace_tools.get(&watch_session_id).cloned())
                            .flatten()
                        })
                        .ok()
                        .flatten();
                    if let Some(source) = source {
                        let _ = this.update(cx, |root, cx| {
                            if root.workspace_runtime.session_for_pane(&pane_id)
                                == Some(&watch_session_id)
                            {
                                super::command_blocks::refresh_from_event(
                                    root,
                                    source,
                                    watch_session_id.clone(),
                                    cx,
                                );
                            }
                        });
                    }
                }
                let session_is_current = this
                    .update(cx, |root, _| {
                        root.workspace_runtime
                            .snapshot_session_is_current(&pane_id, &watch_session_id)
                    })
                    .unwrap_or(false);
                if !session_is_current || change.kind == SessionChangeKind::Closed {
                    break;
                }
                if change.kind == SessionChangeKind::Lifecycle {
                    let _ = this.update(cx, |root, cx| {
                        root.close_pane_after_logout(
                            tab_id.clone(),
                            pane_id.clone(),
                            watch_session_id.clone(),
                            opened,
                            cx,
                        );
                    });
                }
                if change.kind == SessionChangeKind::Output {
                    let _ = this.update(cx, |root, cx| {
                        root.request_keyword_trigger_snapshot(
                            tab_id.clone(),
                            pane_id.clone(),
                            watch_session_id.clone(),
                            cx,
                        );
                    });
                }
                if change.kind != SessionChangeKind::Lifecycle {
                    let _ = this.update(cx, |root, cx| {
                        if let Some(request) =
                            root.pane_input_binding_requests.get_mut(&watch_session_id)
                        {
                            if let Some(pending) = request.output_during_lookup.as_mut() {
                                *pending = true;
                                let _ = root.workspace_runtime.defer_snapshot(&pane_id);
                                return;
                            }
                            root.request_workspace_pane_snapshot(
                                tab_id.clone(),
                                pane_id.clone(),
                                cx,
                            );
                            return;
                        }
                        if root
                            .session_action_projection(&pane_id)
                            .is_some_and(|action| action.is_automatic_connecting())
                            || (change.kind == SessionChangeKind::Output
                                && root.workspace_tab_is_visible(&tab_id)
                                && !root.pane_input_handlers.contains_key(&watch_session_id))
                        {
                            root.request_snapshot_binding_reconcile(
                                tab_id.clone(),
                                pane_id.clone(),
                                watch_session_id.clone(),
                                cx,
                            );
                            return;
                        }
                        root.request_workspace_pane_snapshot(tab_id.clone(), pane_id.clone(), cx);
                    });
                }
            }
            let _ = this.update(cx, |root, _| root.typed_sessions.remove(&ended_session_id));
        })
        .detach();
    }

    pub(super) fn refresh_workspace_views(&mut self, cx: &mut Context<RootView>) {
        self.sync_content_visibility(cx);
        if self.flush_pending_sftp_transfer_endpoints(cx) {
            self.persist_workspace_snapshot(cx);
        }
        self.resume_editor_navigation_sync(cx);
        self.reconcile_workspace_search_visibility(cx);
        let Some(controller) = self.workspace_controller.as_ref() else {
            if let Some(navigation) = self.host_navigation.clone() {
                navigation.update(cx, |navigation, cx| {
                    navigation.set_pinned_container_projection(Vec::new(), None, cx)
                });
            }
            let mut tab_projections = Vec::new();
            if self.sftp_workbench_tab_open {
                append_shared_sftp_workbench_projection(
                    &mut tab_projections,
                    &self.sftp_workbench_tab_id,
                    self.shared_sftp_workbench_is_selected(),
                );
            }
            if self.preferences_tab_open {
                while tab_projections
                    .iter()
                    .any(|tab| tab.id == self.preferences_tab_id)
                {
                    self.preferences_tab_id = TabId::new();
                }
                append_preferences_tab_projection(
                    &mut tab_projections,
                    &self.preferences_tab_id,
                    self.preferences_tab_is_selected(),
                );
            }
            self.workspace_tabs_view.update(cx, |tabs, cx| {
                tabs.set_groups(Vec::new(), cx);
                tabs.set_projection(tab_projections, cx);
            });
            self.refresh_context_panel_projection(cx);
            cx.notify();
            return;
        };

        let snapshot = controller.snapshot().clone();
        if let Some(navigation) = self.host_navigation.clone() {
            navigation.update(cx, |navigation, cx| {
                navigation.set_pinned_container_projection(
                    snapshot.pinned_containers.clone(),
                    snapshot.selected_machine_id.clone(),
                    cx,
                )
            });
        }
        let pending_split = self.pending_workspace_split_preview(cx);
        let mut tab_projections = controller.tab_projections();
        self.project_file_dirty_titles(&mut tab_projections, cx);
        if self.sftp_workbench_tab_open {
            while tab_projections
                .iter()
                .any(|tab| tab.id == self.sftp_workbench_tab_id)
            {
                self.sftp_workbench_tab_id = TabId::new();
            }
            append_shared_sftp_workbench_projection(
                &mut tab_projections,
                &self.sftp_workbench_tab_id,
                self.shared_sftp_workbench_is_selected(),
            );
        }
        if self.preferences_tab_open {
            while tab_projections
                .iter()
                .any(|tab| tab.id == self.preferences_tab_id)
            {
                self.preferences_tab_id = TabId::new();
            }
            append_preferences_tab_projection(
                &mut tab_projections,
                &self.preferences_tab_id,
                self.preferences_tab_is_selected(),
            );
        }
        let group_projections = controller.tab_group_projections();
        let mut connections = std::collections::HashMap::new();
        for (pane_id, pane) in self.workspace_runtime.panes() {
            if let Some(connected) = self.pane_connected(pane_id) {
                *connections.entry(pane.tab_id.clone()).or_insert(false) |= connected;
            }
        }
        self.workspace_tabs_view.update(cx, |tabs, cx| {
            tabs.set_connections(connections);
            tabs.set_groups(group_projections, cx);
            tabs.set_projection(tab_projections, cx);
        });

        for tab in snapshot.terminal_tabs.iter() {
            let dustterm_application::workspace::WorkspaceSessionTab::Terminal {
                id: tab_id,
                layout,
                ..
            } = tab
            else {
                continue;
            };
            let Some((view_layout, focused, preview)) = Self::workspace_render_layout_projection(
                &snapshot,
                tab_id,
                layout,
                pending_split.as_ref(),
            ) else {
                continue;
            };
            if !view_layout.contains_pane(&focused) {
                continue;
            }
            let projections = self.workspace_pane_projections(&view_layout, cx);
            let candidate_interaction_locked = preview
                .as_ref()
                .is_some_and(|preview| self.workspace_split_candidate_interaction_locked(preview));
            let host_picker = self.split_target_picker_projection(tab_id, cx);
            if let Some(render) = self.workspace_renders.get(tab_id) {
                let source_bounds = preview.as_ref().and_then(|preview| {
                    render
                        .read(cx)
                        .measured_pane_bounds(&preview.source_pane_id, cx)
                });
                render.update(cx, |render, cx| {
                    render.set_projection(
                        super::workspace_render::WorkspaceRenderProjection {
                            layout: view_layout,
                            focused_pane: focused,
                            panes: projections,
                            candidate: super::workspace_render::SplitCandidateRenderContext {
                                preview,
                                source_bounds,
                                interaction_locked: candidate_interaction_locked,
                            },
                            host_picker,
                        },
                        cx,
                    );
                });
            }
        }
        self.refresh_context_panel_projection(cx);
        cx.notify();
    }

    fn readback_workspace_persistence(&mut self, cx: &mut Context<RootView>) {
        if self.workspace_persistence_readback_in_flight || self.pending_quit_intent.is_some() {
            return;
        }
        let Some(state) = self
            .workspace_controller
            .as_ref()
            .map(|controller| controller.persistence_state().clone())
        else {
            return;
        };
        if !matches!(
            &state,
            WorkspacePersistenceState::OutcomeUnknown { .. }
                | WorkspacePersistenceState::Conflict { .. }
        ) {
            return;
        }
        let Some(service) = self.services.workspace_sessions.clone() else {
            self.workspace_persistence_error = Some(crate::locale::text(
                "Workspace persistence is unavailable; the result cannot be verified.",
            ));
            cx.notify();
            return;
        };
        self.workspace_persistence_readback_in_flight = true;
        self.workspace_persistence_error = None;
        self.workspace_persistence_notice_dismissed = false;
        let executor = self.services.executor.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |task_cancel| async move { service.load(task_cancel).await })
                .await;
            let _ = this.update(cx, |root, cx| {
                root.workspace_persistence_readback_in_flight = false;
                let Some(controller) = root.workspace_controller.as_mut() else {
                    root.workspace_persistence_error = Some(crate::locale::text(
                        "Workspace state is unavailable; the readback was not applied.",
                    ));
                    cx.notify();
                    return;
                };
                if controller.persistence_state() != &state {
                    cx.notify();
                    return;
                }
                let latest = match result {
                    Ok(latest) => latest,
                    Err(error) => {
                        root.workspace_persistence_error =
                            Some(crate::locale::static_text(error.public_message()).to_owned().into());
                        cx.notify();
                        return;
                    }
                };
                let was_unknown = matches!(state, WorkspacePersistenceState::OutcomeUnknown { .. });
                let applied = if was_unknown {
                    controller.resolve_unknown_readback(latest.clone())
                } else {
                    controller.refresh_conflicting_readback(latest.clone())
                };
                if let Err(error) = applied {
                    root.workspace_persistence_error =
                        Some(crate::locale::static_text(error.public_message()).to_owned().into());
                    cx.notify();
                    return;
                }
                let confirmed = was_unknown
                    && matches!(
                        controller.persistence_state(),
                        WorkspacePersistenceState::Clean | WorkspacePersistenceState::Dirty
                    );
                root.workspace_session_state = Some(latest);
                root.workspace_persistence_error = None;
                root.refresh_workspace_views(cx);
                if confirmed
                    && root
                        .workspace_controller
                        .as_ref()
                        .is_some_and(|controller| {
                            matches!(
                                controller.persistence_state(),
                                WorkspacePersistenceState::Dirty
                            ) && controller.pending_resource_operation().is_none()
                        })
                {
                    root.persist_workspace_snapshot(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn retry_workspace_persistence(&mut self, after_readback: bool, cx: &mut Context<RootView>) {
        if self.workspace_persistence_readback_in_flight || self.pending_quit_intent.is_some() {
            return;
        }
        let Some(controller) = self.workspace_controller.as_mut() else {
            self.persist_workspace_snapshot(cx);
            return;
        };
        if controller.pending_resource_operation().is_some()
            || controller.pending_close_batch_remaining_count().is_some()
        {
            self.workspace_persistence_error = Some(crate::locale::text(
                "Finish the current workspace resource operation before retrying the save.",
            ));
            cx.notify();
            return;
        }
        let result = if after_readback {
            controller.retry_after_readback()
        } else if matches!(
            controller.persistence_state(),
            WorkspacePersistenceState::Clean
                | WorkspacePersistenceState::Dirty
                | WorkspacePersistenceState::Failed
        ) {
            Ok(())
        } else {
            Err(AppError::conflict("The workspace state changed; check again"))
        };
        if let Err(error) = result {
            self.workspace_persistence_error = Some(crate::locale::static_text(error.public_message()).to_owned().into());
            self.workspace_persistence_notice_dismissed = false;
            cx.notify();
            return;
        }
        self.workspace_persistence_notice_dismissed = false;
        self.persist_workspace_snapshot(cx);
    }

    fn confirm_workspace_persistence_overwrite(
        &mut self,
        window: &mut Window,
        cx: &mut Context<RootView>,
    ) {
        if self.workspace_persistence_readback_in_flight
            || self.pending_quit_intent.is_some()
            || window.has_active_dialog(cx)
            || window.has_active_prompt()
        {
            return;
        }
        let Some(controller) = self.workspace_controller.as_ref() else {
            return;
        };
        if controller.pending_resource_operation().is_some()
            || controller.pending_close_batch_remaining_count().is_some()
        {
            return;
        }
        let WorkspacePersistenceState::Conflict { latest } = controller.persistence_state() else {
            return;
        };
        if !matches!(
            latest.as_ref(),
            WorkspaceSessionLoad::Loaded { .. } | WorkspaceSessionLoad::Missing
        ) {
            return;
        }
        let expected_latest = latest.clone();
        let expected_snapshot = controller.snapshot().clone();
        let entity = cx.entity().downgrade();
        let buttons = crate::dialog_focus::DangerButtons::new(cx);
        window.open_alert_dialog(cx, move |alert, _, _| {
            let entity = entity.clone();
            let expected_latest = expected_latest.clone();
            let expected_snapshot = expected_snapshot.clone();
            alert
                .confirm()
                .title(crate::locale::text("Overwrite the saved workspace?"))
                .description(crate::locale::text(
                    "The current window's workspace layout will replace the saved layout, discarding the other changes. Open terminals, files, and editor drafts will not be reloaded.",
                ))
                .footer(buttons.footer(crate::locale::text("Overwrite workspace"), IconName::Save))
                .on_ok(move |_, _, app| {
                    if let Some(entity) = entity.upgrade() {
                        entity.update(app, |root, cx| {
                            let Some(controller) = root.workspace_controller.as_mut() else {
                                root.workspace_persistence_error = Some(crate::locale::text(
                                    "Workspace state is unavailable; nothing was overwritten.",
                                ));
                                cx.notify();
                                return;
                            };
                            let same_conflict = matches!(
                                controller.persistence_state(),
                                WorkspacePersistenceState::Conflict { latest } if latest == &expected_latest
                            );
                            if !same_conflict
                                || controller.snapshot() != &expected_snapshot
                                || controller.pending_resource_operation().is_some()
                                || controller.pending_close_batch_remaining_count().is_some()
                                || root.workspace_persistence_readback_in_flight
                                || root.pending_quit_intent.is_some()
                            {
                                root.workspace_persistence_error = Some(crate::locale::text(
                                    "The workspace conflict changed; nothing was overwritten. Verify it again.",
                                ));
                                cx.notify();
                                return;
                            }
                            if let Err(error) = controller.confirm_overwrite_latest() {
                                root.workspace_persistence_error = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                                cx.notify();
                                return;
                            }
                            root.workspace_persistence_error = None;
                            root.persist_workspace_snapshot(cx);
                        });
                    }
                    true
                })
        });
    }

    fn dismiss_workspace_persistence_notice(&mut self, cx: &mut Context<RootView>) {
        if self.workspace_persistence_readback_in_flight {
            return;
        }
        let controller_clean_or_missing = self
            .workspace_controller
            .as_ref()
            .is_none_or(|c| matches!(c.persistence_state(), WorkspacePersistenceState::Clean));
        if controller_clean_or_missing {
            self.workspace_persistence_error = None;
            self.workspace_persistence_notice_dismissed = false;
        } else {
            self.workspace_persistence_notice_dismissed = true;
        }
        cx.notify();
    }

    pub(super) fn render_workspace_persistence_recovery(
        &self,
        window: &Window,
        cx: &mut Context<RootView>,
    ) -> Option<AnyElement> {
        if self.workspace_persistence_notice_dismissed {
            return None;
        }
        let state = self
            .workspace_controller
            .as_ref()
            .map(|controller| controller.persistence_state());
        let actions = match state {
            Some(state) => {
                workspace_recovery_actions(state, self.workspace_persistence_error.is_some())
            }
            None if self.workspace_persistence_error.is_some() => {
                vec![WorkspaceRecoveryAction::RetryFailed]
            }
            None => Vec::new(),
        };
        if actions.is_empty() {
            return None;
        }
        let message = match state {
            Some(WorkspacePersistenceState::OutcomeUnknown { .. }) => crate::locale::text(
                "The workspace save result is unknown. Read the saved workspace to verify it; the current layout and drafts are retained.",
            ),
            Some(WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. }) => {
                crate::locale::text(
                    "Verified: the previous workspace change was not committed. You can explicitly retry; the current layout and drafts are retained.",
                )
            }
            Some(WorkspacePersistenceState::Conflict { latest }) => match latest.as_ref() {
                WorkspaceSessionLoad::Loaded { .. } => crate::locale::text(
                    "The saved workspace changed elsewhere. The current layout and drafts are retained; verify or confirm an overwrite before continuing persistent navigation.",
                ),
                WorkspaceSessionLoad::Missing => crate::locale::text(
                    "The saved workspace was removed. The current layout and drafts are retained; verify it or confirm saving again.",
                ),
                WorkspaceSessionLoad::Invalid { .. } => crate::locale::text(
                    "The saved workspace is invalid. Its file, the current layout, and drafts are retained; repair the file and verify again.",
                ),
                WorkspaceSessionLoad::Unsupported { .. } => crate::locale::text(
                    "The saved workspace version is unsupported. Its file, the current layout, and drafts are retained; resolve the version and verify again.",
                ),
            },
            _ => crate::locale::text(
                "The workspace was not saved. The current layout and drafts are retained; you can retry saving.",
            ),
        };
        let theme = crate::theme::ThemeTokens::current(window, cx);
        const TOP_OFFSET: f32 = 48.0;
        const RIGHT_OFFSET: f32 = 56.0;
        const MAX_CARD_WIDTH: f32 = 420.0;
        let width = (window.viewport_size().width.as_f32() - 72.0).clamp(1.0, MAX_CARD_WIDTH);
        let mut buttons = div().flex().flex_wrap().gap(theme.metrics.gap);
        let disabled =
            self.workspace_persistence_readback_in_flight || self.pending_quit_intent.is_some();
        let resource_pending = self
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| {
                controller.pending_resource_operation().is_some()
                    || controller.pending_close_batch_remaining_count().is_some()
            });
        for action in actions {
            let icon = match action {
                WorkspaceRecoveryAction::ConfirmOverwrite => IconName::Save,
                WorkspaceRecoveryAction::Readback
                | WorkspaceRecoveryAction::RetryUncommitted
                | WorkspaceRecoveryAction::RetryFailed => IconName::RefreshCw,
            };
            let (id, label) = match action {
                WorkspaceRecoveryAction::Readback => (
                    "workspace-persistence-readback",
                    crate::locale::text("Verify again"),
                ),
                WorkspaceRecoveryAction::RetryUncommitted => (
                    "workspace-persistence-retry-uncommitted",
                    crate::locale::text("Retry saving"),
                ),
                WorkspaceRecoveryAction::ConfirmOverwrite => (
                    "workspace-persistence-overwrite",
                    crate::locale::text("Overwrite workspace…"),
                ),
                WorkspaceRecoveryAction::RetryFailed => (
                    "workspace-persistence-retry-failed",
                    crate::locale::text("Retry saving"),
                ),
            };
            buttons = buttons.child(
                Button::new(id)
                    .compact()
                    .icon(icon)
                    .label(label)
                    .disabled(
                        disabled
                            || (resource_pending && action != WorkspaceRecoveryAction::Readback),
                    )
                    .on_click(
                        cx.listener(move |root, _: &ClickEvent, window, cx| match action {
                            WorkspaceRecoveryAction::Readback => {
                                root.readback_workspace_persistence(cx)
                            }
                            WorkspaceRecoveryAction::RetryUncommitted => {
                                root.retry_workspace_persistence(true, cx)
                            }
                            WorkspaceRecoveryAction::RetryFailed => {
                                root.retry_workspace_persistence(false, cx)
                            }
                            WorkspaceRecoveryAction::ConfirmOverwrite => {
                                root.confirm_workspace_persistence_overwrite(window, cx)
                            }
                        }),
                    ),
            );
        }
        let dismiss_label = crate::locale::text("Dismiss");
        let header = div()
            .w_full()
            .flex()
            .items_start()
            .gap(theme.metrics.gap)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(theme.text_sm)
                    .text_color(theme.error)
                    .child(crate::locale::text(message)),
            )
            .child(
                Button::new("workspace-persistence-dismiss")
                    .compact()
                    .ghost()
                    .with_size(px(24.))
                    .icon(IconName::X)
                    .disabled(self.workspace_persistence_readback_in_flight)
                    .accessibility_label(dismiss_label.clone())
                    .tooltip(dismiss_label)
                    .on_click(cx.listener(|root, _: &ClickEvent, _, cx| {
                        root.dismiss_workspace_persistence_notice(cx);
                    })),
            );
        let mut panel = div()
            .id("workspace-persistence-recovery")
            .absolute()
            .top(px(TOP_OFFSET))
            .right(px(RIGHT_OFFSET))
            .w(px(width))
            .flex()
            .flex_col()
            .gap(theme.metrics.gap)
            .p(theme.metrics.panel_padding)
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.floating_surface)
            .shadow_md()
            .text_color(theme.foreground)
            .child(header);
        if let Some(error) = &self.workspace_persistence_error {
            panel = panel.child(
                div()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(crate::locale::text(error.clone())),
            );
        }
        if resource_pending {
            panel = panel.child(
                div()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(crate::locale::text(
                        "Finish the current workspace resource operation first.",
                    )),
            );
        }
        if self.workspace_persistence_readback_in_flight {
            panel = panel.child(
                div()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(crate::locale::text("Verifying…")),
            );
        }
        Some((panel.child(buttons)).into_any_element())
    }

    pub(super) fn persist_workspace_snapshot(&mut self, cx: &mut Context<RootView>) {
        self.persist_workspace_snapshot_with_completion(|_, _, _| {}, cx);
    }

    pub(super) fn persist_workspace_snapshot_with_completion(
        &mut self,
        completion: impl FnOnce(&mut RootView, WorkspaceSnapshotSaveCompletion, &mut Context<RootView>)
        + 'static,
        cx: &mut Context<RootView>,
    ) {
        if let Err(error) = self.capture_content_tab_states(cx) {
            let message: SharedString = crate::locale::static_text(error.public_message()).to_owned().into();
            self.workspace_persistence_error = Some(message.clone());
            cx.notify();
            completion(self, WorkspaceSnapshotSaveCompletion::Failed(message), cx);
            return;
        }
        if matches!(self.window_role, super::WindowRole::Secondary { .. }) {
            let Some(controller) = self.workspace_controller.as_ref() else {
                let message = crate::locale::text("Workspace state has not been initialized.");
                self.workspace_persistence_error = Some(message.clone());
                completion(self, WorkspaceSnapshotSaveCompletion::Failed(message), cx);
                return;
            };
            let busy = controller.has_unsaved_or_pending_work();
            if !busy {
                self.workspace_persistence_error = None;
            }
            completion(
                self,
                if busy {
                    WorkspaceSnapshotSaveCompletion::Busy
                } else {
                    WorkspaceSnapshotSaveCompletion::NoChanges
                },
                cx,
            );
            return;
        }
        let Some(workspace_service) = self.services.workspace_sessions.clone() else {
            let message = crate::locale::text("Workspace persistence is unavailable.");
            self.workspace_persistence_error = Some(message.clone());
            cx.notify();
            completion(self, WorkspaceSnapshotSaveCompletion::Failed(message), cx);
            return;
        };
        let Some(controller) = self.workspace_controller.as_ref() else {
            let message = crate::locale::text("Workspace state has not been initialized.");
            self.workspace_persistence_error = Some(message.clone());
            cx.notify();
            completion(self, WorkspaceSnapshotSaveCompletion::Failed(message), cx);
            return;
        };
        let snapshot = controller.snapshot().clone();
        let (mut transient_tabs, transient_panes) = self.workspace_runtime.transient_ids();
        transient_tabs.extend(self.workspace_files.transient_tab_ids());
        let persisted_snapshot = match super::workspace_transient::without_transient_resources(
            &snapshot,
            &transient_tabs,
            &transient_panes,
        ) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.status = Some(crate::locale::static_text(error.public_message()).into());
                self.workspace_persistence_error = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                self.workspace_persistence_notice_dismissed = false;
                cx.notify();
                completion(
                    self,
                    WorkspaceSnapshotSaveCompletion::Failed(
                        crate::locale::static_text(error.public_message()).to_owned().into(),
                    ),
                    cx,
                );
                return;
            }
        };
        let remembers_tabs = self
            .settings_snapshot
            .as_ref()
            .is_none_or(|settings| settings.startup.restore_tabs);
        let persisted_snapshot = if remembers_tabs {
            persisted_snapshot
        } else {
            persisted_snapshot.without_tabs()
        };
        let request = match self
            .workspace_controller
            .as_mut()
            .map(|controller| controller.begin_save_projected(persisted_snapshot))
        {
            Some(Ok(Some(request))) => request,
            Some(Ok(None)) => {
                let completion_result = match self
                    .workspace_controller
                    .as_ref()
                    .map(|controller| controller.persistence_state())
                {
                    Some(WorkspacePersistenceState::Conflict { .. }) => {
                        WorkspaceSnapshotSaveCompletion::Conflict
                    }
                    Some(WorkspacePersistenceState::OutcomeUnknown { .. }) => {
                        WorkspaceSnapshotSaveCompletion::OutcomeUnknown
                    }
                    Some(WorkspacePersistenceState::ReadbackConfirmedUncommitted { .. }) => {
                        WorkspaceSnapshotSaveCompletion::ReadbackConfirmedUncommitted
                    }
                    _ if self
                        .workspace_controller
                        .as_ref()
                        .is_some_and(|controller| controller.has_unsaved_or_pending_work()) =>
                    {
                        WorkspaceSnapshotSaveCompletion::Busy
                    }
                    _ => {
                        self.workspace_persistence_error = None;
                        self.workspace_persistence_notice_dismissed = false;
                        cx.notify();
                        WorkspaceSnapshotSaveCompletion::NoChanges
                    }
                };
                completion(self, completion_result, cx);
                return;
            }
            None => {
                let message =
                    crate::locale::text("Workspace state became unavailable before saving.");
                self.workspace_persistence_error = Some(message.clone());
                self.workspace_persistence_notice_dismissed = false;
                cx.notify();
                completion(self, WorkspaceSnapshotSaveCompletion::Failed(message), cx);
                return;
            }
            Some(Err(error)) => {
                self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                self.workspace_persistence_error = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                self.workspace_persistence_notice_dismissed = false;
                cx.notify();
                completion(
                    self,
                    WorkspaceSnapshotSaveCompletion::Failed(
                        crate::locale::static_text(error.public_message()).to_owned().into(),
                    ),
                    cx,
                );
                return;
            }
        };
        self.workspace_persistence_error = None;
        let executor = self.services.executor.clone();
        let request_id = request.request_id.clone();
        let base_document = request.base_document.clone();
        let expected_revision = request.expected_revision.clone();
        let base_snapshot = request.base_snapshot.clone();
        let desired_snapshot = request.desired_snapshot.clone();
        let current_desired = desired_snapshot.clone();
        cx.spawn(async move |this, cx| {
            let save_service = workspace_service.clone();
            let result = normalize_workspace_save_result(
                executor
                    .run(move |task_cancel| async move {
                        save_service
                            .save_workspace_snapshot(
                                task_cancel,
                                &base_document,
                                expected_revision,
                                &base_snapshot,
                                &desired_snapshot,
                            )
                            .await
                    })
                    .await,
            );
            let mut reread = None;
            if matches!(&result, Ok(WorkspaceSessionSaveOutcome::OutcomeUnknown)) {
                let reload = workspace_service.clone();
                let read = executor
                    .run(move |task_cancel| async move { reload.load(task_cancel).await })
                    .await;
                reread = Some(read);
            }
            let _ = this.update(cx, |root, cx| {
                let Some(controller) = root.workspace_controller.as_mut() else {
                    completion(
                        root,
                        WorkspaceSnapshotSaveCompletion::Failed(crate::locale::text(
                            "Workspace state was unloaded while its save was running.",
                        )),
                        cx,
                    );
                    return;
                };
                let completion_result = match result {
                    Ok(WorkspaceSessionSaveOutcome::OutcomeUnknown) => match reread {
                        Some(Ok(WorkspaceSessionLoad::Loaded { document, revision }))
                            if document.workspace_snapshot().ok().as_ref()
                                == Some(&current_desired) =>
                        {
                            let latest = WorkspaceSessionLoad::Loaded { document, revision };
                            let finish_result = controller.finish_save(
                                &request_id,
                                WorkspaceSessionSaveOutcome::OutcomeUnknown,
                            );
                            if let Err(error) = finish_result {
                                WorkspaceSnapshotSaveCompletion::Failed(
                                    crate::locale::static_text(error.public_message()).to_owned().into(),
                                )
                            } else if let Err(error) =
                                controller.resolve_unknown_readback(latest.clone())
                            {
                                WorkspaceSnapshotSaveCompletion::Failed(
                                    crate::locale::static_text(error.public_message()).to_owned().into(),
                                )
                            } else {
                                root.workspace_session_state = Some(latest);
                                if controller.has_unsaved_or_pending_work() {
                                    WorkspaceSnapshotSaveCompletion::Busy
                                } else {
                                    WorkspaceSnapshotSaveCompletion::Saved
                                }
                            }
                        }
                        Some(Ok(latest)) => {
                            let finish_result = controller.finish_save(
                                &request_id,
                                WorkspaceSessionSaveOutcome::OutcomeUnknown,
                            );
                            if let Err(error) = finish_result {
                                WorkspaceSnapshotSaveCompletion::Failed(
                                    crate::locale::static_text(error.public_message()).to_owned().into(),
                                )
                            } else if let Err(error) =
                                controller.resolve_unknown_readback(latest.clone())
                            {
                                WorkspaceSnapshotSaveCompletion::Failed(
                                    crate::locale::static_text(error.public_message()).to_owned().into(),
                                )
                            } else {
                                root.workspace_session_state = Some(latest);
                                match controller.persistence_state() {
                                    WorkspacePersistenceState::Conflict { .. } => {
                                        WorkspaceSnapshotSaveCompletion::Conflict
                                    }
                                    WorkspacePersistenceState::ReadbackConfirmedUncommitted {
                                        ..
                                    } => {
                                        WorkspaceSnapshotSaveCompletion::ReadbackConfirmedUncommitted
                                    }
                                    _ => WorkspaceSnapshotSaveCompletion::OutcomeUnknown,
                                }
                            }
                        }
                        Some(Err(error)) => {
                            let finish_result = controller.finish_save(
                                &request_id,
                                WorkspaceSessionSaveOutcome::OutcomeUnknown,
                            );
                            root.workspace_persistence_error =
                                Some(crate::locale::static_text(error.public_message()).to_owned().into());
                            root.status = Some(crate::locale::text(
                                "Workspace save status is unknown and could not be read back.",
                            ));
                            match finish_result {
                                Ok(()) => WorkspaceSnapshotSaveCompletion::OutcomeUnknown,
                                Err(finish_error) => WorkspaceSnapshotSaveCompletion::Failed(
                                    crate::locale::static_text(finish_error.public_message()).to_owned().into(),
                                ),
                            }
                        }
                        None => match controller.finish_save(
                            &request_id,
                            WorkspaceSessionSaveOutcome::OutcomeUnknown,
                        ) {
                            Ok(()) => WorkspaceSnapshotSaveCompletion::OutcomeUnknown,
                            Err(error) => WorkspaceSnapshotSaveCompletion::Failed(
                                crate::locale::static_text(error.public_message()).to_owned().into(),
                            ),
                        },
                    },
                    Ok(outcome) => {
                        let saved = matches!(&outcome, WorkspaceSessionSaveOutcome::Saved { .. });
                        let conflict =
                            matches!(&outcome, WorkspaceSessionSaveOutcome::Conflict { .. });
                        let latest = match &outcome {
                            WorkspaceSessionSaveOutcome::Conflict { latest } => Some(latest.clone()),
                            _ => None,
                        };
                        match controller.finish_save(&request_id, outcome) {
                            Ok(()) if saved => {
                                if controller.has_unsaved_or_pending_work() {
                                    WorkspaceSnapshotSaveCompletion::Busy
                                } else {
                                    WorkspaceSnapshotSaveCompletion::Saved
                                }
                            }
                            Ok(()) if conflict => {
                                root.workspace_session_state = latest;
                                WorkspaceSnapshotSaveCompletion::Conflict
                            }
                            Ok(()) => WorkspaceSnapshotSaveCompletion::OutcomeUnknown,
                            Err(error) => {
                                root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                                WorkspaceSnapshotSaveCompletion::Failed(
                                    crate::locale::static_text(error.public_message()).to_owned().into(),
                                )
                            }
                        }
                    }
                    Err(error) => {
                        match controller.finish_save_failure(&request_id) {
                            Ok(()) => {
                                root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                                WorkspaceSnapshotSaveCompletion::Failed(
                                    crate::locale::static_text(error.public_message()).to_owned().into(),
                                )
                            }
                            Err(finish_error) => {
                                root.status = Some(crate::locale::static_text(finish_error.public_message()).to_owned().into());
                                WorkspaceSnapshotSaveCompletion::Failed(
                                    crate::locale::static_text(finish_error.public_message()).to_owned().into(),
                                )
                            }
                        }
                    }
                };

                if let WorkspaceSnapshotSaveCompletion::Failed(message) = &completion_result {
                    root.workspace_persistence_error = Some(message.clone());
                }
                match &completion_result {
                    WorkspaceSnapshotSaveCompletion::Saved
                    | WorkspaceSnapshotSaveCompletion::NoChanges
                    | WorkspaceSnapshotSaveCompletion::Conflict
                    | WorkspaceSnapshotSaveCompletion::ReadbackConfirmedUncommitted
                    | WorkspaceSnapshotSaveCompletion::OutcomeUnknown
                    | WorkspaceSnapshotSaveCompletion::Failed(_) => {
                        root.workspace_persistence_notice_dismissed = false;
                    }
                    WorkspaceSnapshotSaveCompletion::Busy => {}
                }

                // finish_save compares the full source snapshot and leaves later UI edits dirty.
                let retry_changed_snapshot = matches!(
                    &completion_result,
                    WorkspaceSnapshotSaveCompletion::Busy
                ) && root.workspace_controller.as_ref().is_some_and(|controller| {
                    matches!(
                        controller.persistence_state(),
                        WorkspacePersistenceState::Dirty
                    ) && controller.pending_resource_operation().is_none()
                });
                root.refresh_workspace_views(cx);
                cx.notify();
                completion(root, completion_result, cx);
                if retry_changed_snapshot
                    && root.workspace_controller.as_ref().is_some_and(|controller| {
                        matches!(
                            controller.persistence_state(),
                            WorkspacePersistenceState::Dirty
                        ) && controller.pending_resource_operation().is_none()
                    })
                {
                    root.persist_workspace_snapshot(cx);
                }
            });
        })
        .detach();
    }

    pub(super) fn finish_workspace_restore(
        &mut self,
        pane_id: &PaneId,
        generation: u64,
        cx: &mut Context<RootView>,
    ) {
        if !self.workspace_restore_is_current(pane_id, generation) {
            return;
        }
        if let Some(tab_id) = self
            .workspace_runtime
            .pane(pane_id)
            .map(|pane| pane.tab_id.clone())
        {
            self.finish_pending_terminal_creation(&tab_id, pane_id, generation);
        }
        self.refresh_workspace_views(cx);
        if self
            .workspace_runtime
            .pane(pane_id)
            .is_some_and(|pane| pane.phase == RuntimePanePhase::Ready)
            && self.status.as_ref().is_some_and(|status| {
                crate::locale::is_text(status, &["Starting terminal session…"])
            })
        {
            self.status = None;
        }
        cx.notify();
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_terminal_open_lifecycle.rs"]
mod lifecycle_context_tests;

pub(super) fn unpublished_transient_local_container_target(
    kind: &WorkspaceTerminalOpenKind,
    transient: bool,
    is_new_tab_creation: bool,
) -> Option<dustterm_domain::operations::ContainerTarget> {
    if !transient || !is_new_tab_creation {
        return None;
    }
    match kind {
        WorkspaceTerminalOpenKind::ContainerExec { target, .. } if target.host_id.is_none() => {
            Some(target.clone())
        }
        WorkspaceTerminalOpenKind::Direct(_)
        | WorkspaceTerminalOpenKind::ContainerExec { .. }
        | WorkspaceTerminalOpenKind::ContainerLogs { .. }
        | WorkspaceTerminalOpenKind::TmuxAttach { .. } => None,
    }
}

fn retain_unpublished_transient_local_container_cleanup(
    root: &mut RootView,
    cleanup: PendingLocalContainerCleanup<'_>,
    cx: &mut Context<RootView>,
) -> bool {
    if !failed_local_container_session_matches(
        cleanup.session,
        cleanup.tab_id,
        cleanup.pane_id,
        cleanup.target,
    ) || !can_discard_unpublished_transient_local_container_reservation(
        &root.workspace_runtime,
        cleanup.tab_id,
        cleanup.pane_id,
        cleanup.target,
    ) {
        return false;
    }

    let retained = root
        .workspace_runtime
        .retain_orphan_cleanup(OrphanCleanupInput {
            tab_id: cleanup.tab_id.clone(),
            pane_id: cleanup.pane_id.clone(),
            session_id: cleanup.session.session_id.clone(),
            target: cleanup.session.target.clone(),
            size: cleanup.session.size,
            snapshot: cleanup.snapshot.cloned(),
            status: cleanup.status.clone(),
            external_lease: cleanup.external_lease,
            transient: cleanup.transient,
        });
    if retained.is_err() {
        return false;
    }

    let reservation_removed = discard_unpublished_transient_local_container_reservation(
        &mut root.workspace_runtime,
        cleanup.tab_id,
        cleanup.pane_id,
        cleanup.target,
    );
    root.cancel_workspace_restore(cleanup.pane_id);
    root.refresh_workspace_orphan_cleanup(cx);
    root.status = Some(if reservation_removed {
        cleanup.status
    } else {
        crate::locale::text(
            "The cleanup owner was retained, but the local container pane reservation could not be safely removed.",
        )
    });
    root.refresh_workspace_views(cx);
    cx.notify();
    true
}

pub(super) fn can_discard_unpublished_transient_local_container_reservation(
    runtime: &WorkspaceRuntime,
    tab_id: &TabId,
    pane_id: &PaneId,
    target: &dustterm_domain::operations::ContainerTarget,
) -> bool {
    let Some(pane) = runtime.pane(pane_id) else {
        return false;
    };
    let Some(layout) = runtime.tab_layout(tab_id) else {
        return false;
    };
    let layout_panes = layout.pane_ids();
    &pane.tab_id == tab_id
        && pane.transient
        && pane.persisted.mode == WorkspacePaneMode::Container
        && pane.persisted.target.is_none()
        && pane.persisted.remote_host_id.is_none()
        && target.host_id.is_none()
        && pane.persisted.container_id.as_deref() == Some(target.container_id.as_str())
        && pane.session_id.is_none()
        && pane.target.is_none()
        && matches!(
            pane.phase,
            RuntimePanePhase::RestorePending | RuntimePanePhase::RestoreFailed
        )
        && layout_panes.len() == 1
        && layout_panes.first() == Some(pane_id)
}

pub(super) fn discard_unpublished_transient_local_container_reservation(
    runtime: &mut WorkspaceRuntime,
    tab_id: &TabId,
    pane_id: &PaneId,
    target: &dustterm_domain::operations::ContainerTarget,
) -> bool {
    if !can_discard_unpublished_transient_local_container_reservation(
        runtime, tab_id, pane_id, target,
    ) || !matches!(runtime.remove_empty_pane(pane_id), Ok(true))
    {
        return false;
    }
    runtime.remove_tab_layout(tab_id);
    true
}

pub(super) fn failed_local_container_session_matches(
    session: &SessionInfo,
    tab_id: &TabId,
    pane_id: &PaneId,
    target: &dustterm_domain::operations::ContainerTarget,
) -> bool {
    session.owner
        == (SessionOwner::Ui {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        })
        && matches!(
            &session.target,
            SessionTarget::Container(session_target)
                if session_target.host_id.as_ref() == target.host_id.as_ref()
                    && session_target.runtime == target.runtime
                    && session_target.container_id.as_str() == target.container_id.as_str()
        )
}

async fn prepare_workspace_session(
    sessions: Arc<dyn SessionService>,
    operations: Option<Arc<OperationsService>>,
    kind: WorkspaceTerminalOpenKind,
    owner: SessionOwner,
    size: TerminalSize,
    presentation: TerminalSessionPresentation,
    cancellation: CancellationToken,
) -> WorkspaceSessionOpenResult {
    let session = match kind {
        WorkspaceTerminalOpenKind::Direct(target) => {
            sessions
                .create_cancellable(
                    CreateSessionRequest {
                        target,
                        owner,
                        size,
                        initial_palette: Some(presentation.palette),
                    },
                    cancellation.clone(),
                )
                .await
        }
        WorkspaceTerminalOpenKind::ContainerExec { target, command } => {
            let Some(operations) = operations else {
                return WorkspaceSessionOpenResult::Failed {
                    code: PublicErrorCode::Unsupported,
                    message: crate::locale::text("Container terminal service is unavailable."),
                    cleanup_pending: None,
                    host_key: None,
                };
            };
            operations
                .containers
                .open_exec(target, command, owner, size, cancellation.clone())
                .await
        }
        WorkspaceTerminalOpenKind::ContainerLogs { target } => {
            let Some(operations) = operations else {
                return WorkspaceSessionOpenResult::Failed {
                    code: PublicErrorCode::Unsupported,
                    message: crate::locale::text("Container logs service is unavailable."),
                    cleanup_pending: None,
                    host_key: None,
                };
            };
            operations
                .containers
                .open_logs(target, owner, size, cancellation.clone())
                .await
        }
        WorkspaceTerminalOpenKind::TmuxAttach {
            target, session_id, ..
        } => {
            let Some(operations) = operations else {
                return WorkspaceSessionOpenResult::Failed {
                    code: PublicErrorCode::Unsupported,
                    message: crate::locale::text("tmux terminal service is unavailable."),
                    cleanup_pending: None,
                    host_key: None,
                };
            };
            operations
                .tmux
                .attach_session(target, session_id, owner, size, cancellation.clone())
                .await
        }
    };
    let session = match session {
        Ok(session) => session,
        Err(error) => {
            return WorkspaceSessionOpenResult::Failed {
                code: error.public_code(),
                message: crate::locale::static_text(error.public_message()).to_owned().into(),
                cleanup_pending: None,
                host_key: super::host_key::issue_from_error(&error),
            };
        }
    };

    let session_id = session.session_id.clone();
    let setup = async {
        sessions
            .set_palette(session_id.clone(), presentation.palette)
            .await?;
        sessions
            .set_scrollback_limit(session_id.clone(), presentation.scrollback)
            .await?;
        let subscription = sessions.subscribe(session_id.clone()).await?;
        let snapshot = sessions
            .render_snapshot(session_id.clone(), RenderSnapshotRequest::default())
            .await?;
        Ok::<_, AppError>((subscription, snapshot))
    }
    .await;
    match setup {
        Ok((subscription, snapshot)) => {
            WorkspaceSessionOpenResult::Ready(PreparedWorkspaceSession {
                session,
                snapshot,
                subscription,
            })
        }
        Err(error) => {
            let message = SharedString::from(crate::locale::static_text(error.public_message()));
            match sessions.close(session_id).await {
                Ok(()) => WorkspaceSessionOpenResult::Failed {
                    code: error.public_code(),
                    message,
                    cleanup_pending: None,
                    host_key: None,
                },
                Err(cleanup_error) => {
                    let snapshot = sessions
                        .render_snapshot(
                            session.session_id.clone(),
                            RenderSnapshotRequest::default(),
                        )
                        .await
                        .ok();
                    let safe = crate::locale::text(
                        "Terminal initialization failed; resource cleanup still needs retry.",
                    );
                    WorkspaceSessionOpenResult::Failed {
                        code: error.public_code(),
                        message: SharedString::from(format!(
                            "{safe} {}",
                            crate::locale::static_text(cleanup_error.public_message())
                        )),
                        cleanup_pending: Some((session, snapshot)),
                        host_key: None,
                    }
                }
            }
        }
    }
}

pub(super) struct FailedOpenCleanup {
    pub(super) tab_id: TabId,
    pub(super) pane_id: PaneId,
    pub(super) session_id: SessionId,
    pub(super) target: SessionTarget,
    pub(super) size: TerminalSize,
    pub(super) snapshot: Option<RenderSnapshot>,
    pub(super) status: SharedString,
    pub(super) external_lease: Option<ExternalTargetLease>,
    pub(super) transient: bool,
}

impl RootView {
    pub(super) fn retain_failed_terminal_open_cleanup(
        &mut self,
        cleanup: FailedOpenCleanup,
        split_batch_aborted: bool,
        cx: &mut Context<RootView>,
    ) {
        let FailedOpenCleanup {
            tab_id,
            pane_id,
            session_id,
            target,
            size,
            snapshot,
            status,
            external_lease,
            transient,
        } = cleanup;
        let retained_cleanup = self.workspace_runtime.retain_cleanup_session(
            &pane_id,
            session_id.clone(),
            target.clone(),
            size,
            snapshot.clone(),
            status.clone(),
        );
        let (owner_status, owner_registered) = match retained_cleanup {
            Ok(()) => (status, true),
            Err(_) => {
                let retained_orphan =
                    self.workspace_runtime
                        .retain_orphan_cleanup(OrphanCleanupInput {
                            tab_id,
                            pane_id,
                            session_id,
                            target,
                            size,
                            snapshot,
                            status: status.clone(),
                            external_lease,
                            transient,
                        });
                self.refresh_workspace_orphan_cleanup(cx);
                if retained_orphan.is_ok() {
                    (status, true)
                } else {
                    (
                        crate::locale::text(
                            "The terminal was created, but its cleanup owner could not be retained; close will not commit.",
                        ),
                        false,
                    )
                }
            }
        };
        if split_batch_aborted {
            if !owner_registered {
                self.append_split_batch_abort_status(owner_status, cx);
            }
        } else {
            self.status = Some(owner_status);
        }
    }
}
