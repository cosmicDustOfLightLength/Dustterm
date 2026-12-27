//! Sends input and commands to each session in order and updates the view after a real answer.

use super::{
    CachedTerminalCommandContext, CenterPanel, RootView, SessionCommand, command_line_projection,
    command_suggestions, session_queue,
    session_reconnect::SessionPanelObservation,
    workspace_runtime::{RuntimePanePhase, WorkspaceRuntime},
};
use gpui_kit::Context;
use dustterm_application::{
    AppResult,
    sessions::{
        ScrollRequest, ShellEditingSnapshot, TerminalCommandAvailability, TerminalCommandContext,
        TerminalCommandUnavailableReason, UiInputProjection, UiSessionBinding,
        UiTerminalCommandSubmissionRequest, UiTerminalInputRequest,
        command_blocks::is_plain_command_enter,
    },
};
use dustterm_domain::{
    commands::SuggestionQueryMode,
    identity::SessionId,
    sessions::{SessionOwner, SessionTarget, TerminalSize},
};
use dustterm_terminal::{input::TerminalInputEvent, snapshot::RenderSnapshotRequest};

struct UiInputAcknowledgement {
    request: UiTerminalInputRequest,
    context: TerminalCommandContext,
    acceptance: Option<session_queue::SuggestionAcceptanceWrite>,
    command_line_ticket: Option<command_line_projection::CommandLineInputTicket>,
    command_submitted: bool,
    shell_editing_receipt: Option<ShellEditingSnapshot>,
    has_later_batch_input: bool,
}

pub(super) fn allow_canvas_resize_after_failure(
    failures: &mut std::collections::HashMap<SessionId, TerminalSize>,
    session_id: &SessionId,
    size: TerminalSize,
) -> bool {
    match failures.get(session_id) {
        Some(failed_size) if *failed_size == size => false,
        Some(_) => {
            failures.remove(session_id);
            true
        }
        None => true,
    }
}

pub(super) fn observation_proves_session_not_running(
    binding: &UiSessionBinding,
    observation: Option<&SessionPanelObservation>,
) -> bool {
    observation.is_some_and(|observation| {
        observation.binding == *binding
            && observation.lifecycle != dustterm_domain::sessions::SessionLifecycle::Running
    })
}

pub(super) fn focus_failure_is_proven_ended(
    request: &UiTerminalInputRequest,
    receipt_binding: Option<&UiSessionBinding>,
    target: &SessionTarget,
    observation: Option<&SessionPanelObservation>,
) -> bool {
    let Some(receipt_binding) = receipt_binding else {
        return false;
    };
    request.binding == *receipt_binding
        && matches!(
            &request.event,
            dustterm_terminal::input::TerminalInputEvent::Focus(_)
        )
        && observation.is_some_and(|observation| observation.target == *target)
        && observation_proves_session_not_running(receipt_binding, observation)
}

fn panel_observation_for_receipt(
    root: &RootView,
    receipt: &SessionCommandReceipt,
) -> Option<(SessionTarget, SessionPanelObservation)> {
    let binding = receipt.binding.as_ref()?;
    let SessionOwner::Ui { tab_id, pane_id } = &receipt.owner else {
        return None;
    };
    let pane = root.workspace_runtime.pane(pane_id)?;
    if pane.tab_id != *tab_id || pane.session_id.as_ref() != Some(&receipt.session_id) {
        return None;
    }
    let target = pane.target.as_ref()?;
    let observation =
        root.session_reconnect
            .panel_observation(pane_id, tab_id, &receipt.session_id, target)?;
    (observation.binding == *binding && observation.target == *target)
        .then(|| (target.clone(), observation))
}

struct SessionCommandReceipt {
    session_id: SessionId,
    owner: SessionOwner,
    binding: Option<UiSessionBinding>,
    binding_source: SessionCommandBindingSource,
    selection_scroll: Option<SelectionScrollReceipt>,
}

#[derive(Clone)]
struct SelectionScrollReceipt {
    binding: UiSessionBinding,
    gesture_id: u64,
    request_id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SessionCommandBindingSource {
    InputHandler,
    InputHandlerAndView,
    ReadOnlyView,
}

impl SessionCommandReceipt {
    fn capture(
        ready: &session_queue::ReadySessionWork,
        owner: SessionOwner,
        current_binding: Option<&UiSessionBinding>,
    ) -> Self {
        let (binding, binding_source, selection_scroll) = match &ready.work {
            session_queue::SessionWork::UiInput(work) => (
                Some(work.request.binding.clone()),
                SessionCommandBindingSource::InputHandler,
                None,
            ),
            session_queue::SessionWork::WheelInputBatch(batch) => (
                Some(batch.binding.clone()),
                SessionCommandBindingSource::InputHandler,
                None,
            ),
            session_queue::SessionWork::Scroll { binding, .. }
            | session_queue::SessionWork::ScrollTo { binding, .. }
            | session_queue::SessionWork::HistoryResize { binding, .. } => (
                Some(binding.clone()),
                SessionCommandBindingSource::ReadOnlyView,
                None,
            ),
            session_queue::SessionWork::SelectionScroll {
                binding,
                gesture_id,
                request_id,
                ..
            } => (
                Some(binding.clone()),
                SessionCommandBindingSource::ReadOnlyView,
                Some(SelectionScrollReceipt {
                    binding: binding.clone(),
                    gesture_id: *gesture_id,
                    request_id: *request_id,
                }),
            ),
            session_queue::SessionWork::Resize { binding, .. } => (
                Some(binding.clone()),
                SessionCommandBindingSource::InputHandlerAndView,
                None,
            ),
            session_queue::SessionWork::Input { .. } => (
                current_binding.cloned(),
                SessionCommandBindingSource::InputHandler,
                None,
            ),
        };
        Self {
            session_id: ready.session_id.clone(),
            owner,
            binding,
            binding_source,
            selection_scroll,
        }
    }
}

fn session_command_owner(
    runtime: &WorkspaceRuntime,
    session_id: &SessionId,
) -> Option<SessionOwner> {
    if let Some(pane_id) = runtime.pane_for_session(session_id) {
        let pane = runtime.pane(pane_id)?;
        return (pane.phase == RuntimePanePhase::Ready
            && pane.session_id.as_ref() == Some(session_id))
        .then(|| SessionOwner::Ui {
            tab_id: pane.tab_id.clone(),
            pane_id: pane_id.clone(),
        });
    }
    None
}

/// Extends owner lookup for view-only work while requiring a naturally retired CloseFailed ticket.
fn session_command_view_owner(
    runtime: &WorkspaceRuntime,
    session_id: &SessionId,
) -> Option<SessionOwner> {
    if let Some(pane_id) = runtime.pane_for_session(session_id) {
        let pane = runtime.pane(pane_id)?;
        if pane.phase == RuntimePanePhase::CloseFailed {
            let binding = pane.retired_history_binding.as_ref()?;
            return runtime
                .close_failed_history_binding_matches(pane_id, binding)
                .then(|| binding.owner.clone());
        }
    }
    session_command_owner(runtime, session_id)
}

fn session_work_binding_is_current(
    work: &session_queue::SessionWork,
    input_binding: Option<&UiSessionBinding>,
    view_binding: Option<&UiSessionBinding>,
) -> bool {
    match work {
        session_queue::SessionWork::Scroll { binding, .. }
        | session_queue::SessionWork::ScrollTo { binding, .. }
        | session_queue::SessionWork::SelectionScroll { binding, .. }
        | session_queue::SessionWork::HistoryResize { binding, .. } => {
            view_binding == Some(binding)
        }
        session_queue::SessionWork::Resize { binding, .. } => {
            input_binding == Some(binding) && view_binding == Some(binding)
        }
        session_queue::SessionWork::UiInput(work) => input_binding == Some(&work.request.binding),
        session_queue::SessionWork::WheelInputBatch(batch) => input_binding == Some(&batch.binding),
        session_queue::SessionWork::Input { .. } => input_binding.is_some(),
    }
}

fn accept_session_command_result(
    receipt: &SessionCommandReceipt,
    current_owner: Option<SessionOwner>,
    current_binding: Option<&UiSessionBinding>,
    result: AppResult<Option<TerminalCommandContext>>,
) -> Option<AppResult<Option<TerminalCommandContext>>> {
    if current_owner.as_ref() != Some(&receipt.owner)
        || receipt
            .binding
            .as_ref()
            .is_some_and(|binding| current_binding != Some(binding))
    {
        return None;
    }
    Some(result)
}

fn terminal_command_unavailable_reason_code(context: Option<&TerminalCommandContext>) -> i64 {
    let Some(context) = context else {
        return 255;
    };
    match context.availability {
        TerminalCommandAvailability::Available => 0,
        TerminalCommandAvailability::Unavailable(reason) => match reason {
            TerminalCommandUnavailableReason::NonUiOwner => 1,
            TerminalCommandUnavailableReason::SessionNotRunning => 2,
            TerminalCommandUnavailableReason::ShellIntegrationDisabled => 3,
            TerminalCommandUnavailableReason::ShellIntegrationNotObserved => 4,
            TerminalCommandUnavailableReason::PromptNotReady => 5,
            TerminalCommandUnavailableReason::AlternateScreen => 6,
            TerminalCommandUnavailableReason::UnsupportedShellDialect => 7,
            TerminalCommandUnavailableReason::ExternalInputObserved => 8,
            TerminalCommandUnavailableReason::InputWritePending => 9,
            TerminalCommandUnavailableReason::UiInputProjectionInvalidated => 10,
            TerminalCommandUnavailableReason::ManagedCommandActive => 11,
        },
    }
}

fn input_returns_viewport_to_bottom(event: &TerminalInputEvent) -> bool {
    matches!(
        event,
        TerminalInputEvent::Key(_)
            | TerminalInputEvent::KeyWithText { .. }
            | TerminalInputEvent::Text(_)
            | TerminalInputEvent::Paste(_)
    )
}

fn invalidate_workspace_snapshot_for_scroll(
    root: &mut RootView,
    binding: &UiSessionBinding,
) -> bool {
    let SessionOwner::Ui { tab_id, pane_id } = &binding.owner else {
        return false;
    };
    let binding_is_current = root.terminal_view_bindings.get(&binding.session_id) == Some(binding);
    let pane_is_current = root.workspace_runtime.pane(pane_id).is_some_and(|pane| {
        pane.tab_id == *tab_id
            && pane.session_id.as_ref() == Some(&binding.session_id)
            && (pane.phase == RuntimePanePhase::Ready
                || root
                    .workspace_runtime
                    .close_failed_history_binding_matches(pane_id, binding))
    });
    if !binding_is_current || !pane_is_current {
        return false;
    }
    root.workspace_runtime
        .invalidate_snapshot_for_viewport_change(pane_id, &binding.session_id)
        .unwrap_or(false)
}

impl RootView {
    pub(super) fn session_command_owner(&self, session_id: &SessionId) -> Option<SessionOwner> {
        session_command_owner(&self.workspace_runtime, session_id)
    }

    pub(super) fn session_command_view_owner(
        &self,
        session_id: &SessionId,
    ) -> Option<SessionOwner> {
        session_command_view_owner(&self.workspace_runtime, session_id)
    }

    fn complete_ui_input_ack(
        &mut self,
        acknowledgement: UiInputAcknowledgement,
        cx: &mut Context<Self>,
    ) {
        let UiInputAcknowledgement {
            request,
            context,
            acceptance,
            command_line_ticket,
            command_submitted,
            shell_editing_receipt,
            has_later_batch_input,
        } = acknowledgement;
        if context.session_id != request.binding.session_id
            || context.owner != request.binding.owner
            || context.session_generation != request.binding.session_generation
            || !self
                .pane_input_handlers
                .get(&request.binding.session_id)
                .is_some_and(|registration| registration.binding == request.binding)
        {
            if let Some(ticket) = command_line_ticket.as_ref() {
                self.command_line_projection.apply_failure(ticket);
            }
            if let Some(write) = acceptance {
                self.terminal_command_suggestions
                    .acceptance_input_failed(&write.acceptance, write.event_index);
            }
            if self
                .suggestion_menu_binding
                .as_ref()
                .is_some_and(|binding| binding == &request.binding)
            {
                self.terminal_command_suggestions.clear();
                self.suggestion_menu_binding = None;
                self.sync_suggestion_menu(cx);
            }
            return;
        }

        if let Some(ticket) = command_line_ticket.as_ref() {
            if command_submitted {
                self.command_line_projection
                    .apply_submission_ack(ticket, &request, &context);
            } else {
                self.command_line_projection
                    .apply_ack(ticket, &request, &context);
            }
        } else if acceptance.is_some() {
            self.command_line_projection
                .invalidate_binding(&request.binding);
        }
        self.command_line_projection
            .observe_context(&request.binding, &context);

        self.terminal_command_contexts.insert(
            request.binding.session_id.clone(),
            CachedTerminalCommandContext {
                binding: request.binding.clone(),
                context: context.clone(),
            },
        );

        if matches!(
            request.event,
            dustterm_terminal::input::TerminalInputEvent::Focus(_)
        ) {
            return;
        }

        if let Some(write) = acceptance {
            if !self.is_active_suggestion_binding(&request.binding) {
                self.terminal_command_suggestions
                    .acceptance_input_failed(&write.acceptance, write.event_index);
                self.suggestion_menu_binding = None;
                self.sync_suggestion_menu(cx);
                return;
            }
            if write.acceptance.shell_snapshot.is_some() {
                let confirmed = shell_editing_receipt.as_ref().is_some_and(|snapshot| {
                    self.terminal_command_suggestions.confirm_shell_acceptance(
                        &write.acceptance,
                        snapshot,
                        &context,
                    )
                });
                if confirmed {
                    self.record_confirmed_suggestion_feedback(&write.acceptance, cx);
                }
                if confirmed
                    && !self
                        .session_commands
                        .has_pending_edit_input(&request.binding.session_id)
                {
                    if let Some(snapshot) = shell_editing_receipt.as_ref() {
                        self.command_line_projection
                            .seed_shell_snapshot(snapshot, &context);
                    }
                    self.request_suggestion_snapshot(
                        request.binding.clone(),
                        SuggestionQueryMode::Inline,
                        false,
                        cx,
                    );
                } else if !confirmed {
                    self.terminal_command_suggestions.clear();
                }
                self.suggestion_menu_binding = None;
                self.sync_suggestion_menu(cx);
                return;
            }
            match self.terminal_command_suggestions.acceptance_input_written(
                &write.acceptance,
                write.event_index,
                &context,
                write.mode,
            ) {
                command_suggestions::AcceptanceInputProgress::Next { event_index } => {
                    let next = self.terminal_command_suggestions.acceptance_input_request(
                        &write.acceptance,
                        event_index,
                        &context,
                    );
                    match next {
                        Some(request) => {
                            let work = session_queue::SessionWork::UiInput(Box::new(
                                session_queue::UiInputWork::new(
                                    request,
                                    Some(session_queue::SuggestionAcceptanceWrite {
                                        acceptance: write.acceptance.clone(),
                                        event_index,
                                        mode: write.mode,
                                    }),
                                ),
                            ));
                            self.command_line_projection
                                .invalidate_binding(&write.acceptance.binding);
                            if self
                                .session_commands
                                .enqueue_front(write.acceptance.binding.session_id.clone(), work)
                                .is_err()
                            {
                                self.terminal_command_suggestions
                                    .acceptance_input_failed(&write.acceptance, event_index);
                                self.status = Some(
                                    "The terminal input queue is full; the suggestion was stopped and the remaining edits were not sent.".into(),
                                );
                            }
                        }
                        None => {
                            self.terminal_command_suggestions
                                .acceptance_input_failed(&write.acceptance, event_index);
                        }
                    }
                }
                command_suggestions::AcceptanceInputProgress::Complete { follow_up } => {
                    if let Some(job) = follow_up {
                        self.run_terminal_suggestion_job(*job, cx);
                    }
                }
                command_suggestions::AcceptanceInputProgress::Invalidated => {}
            }
            self.sync_suggestion_menu(cx);
            return;
        }

        if !has_later_batch_input && self.is_active_suggestion_binding(&request.binding) {
            if self
                .session_commands
                .has_pending_edit_input(&request.binding.session_id)
            {
                self.terminal_command_suggestions
                    .suspend_for_pending_input();
                self.sync_suggestion_menu(cx);
            } else {
                let mode = self.terminal_command_suggestions.active_mode();
                self.request_suggestion_snapshot(request.binding.clone(), mode, false, cx);
            }
        }
    }

    fn dispatch_plain_text_batch(
        &mut self,
        first: session_queue::UiInputWork,
        batch: session_queue::PlainTextBatch,
        cx: &mut Context<Self>,
    ) {
        let binding = first.request.binding.clone();
        let items = std::iter::once(first)
            .chain(batch.following)
            .collect::<Vec<_>>();
        let requests = items
            .iter()
            .map(|work| work.request.clone())
            .collect::<Vec<_>>();
        let executor = self.services.executor.clone();
        let sessions = self.services.sessions.clone();
        let dispatch = batch.dispatch.clone();
        let close_gate = batch.dispatch;
        cx.spawn(async move |this, cx| {
            let results = executor
                .run(move |cancellation| async move {
                    let mut results = Vec::with_capacity(requests.len());
                    for request in requests {
                        if cancellation.is_cancelled() || !dispatch.begin_next() {
                            break;
                        }
                        let result = match sessions
                            .scroll_ui_to_offset(request.binding.clone(), 0)
                            .await
                        {
                            Ok(()) => sessions.write_ui_input(request).await,
                            Err(error) => Err(error),
                        };
                        results.push(result);
                    }
                    Ok(results)
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                let current = !close_gate.is_stopped()
                    && root.session_command_owner(&binding.session_id).as_ref()
                        == Some(&binding.owner)
                    && root
                        .pane_input_handlers
                        .get(&binding.session_id)
                        .is_some_and(|registration| registration.binding == binding);
                if current {
                    let (mut receipts, executor_error) = match results {
                        Ok(receipts) => (receipts.into_iter(), None),
                        Err(error) => (Vec::new().into_iter(), Some(error)),
                    };
                    let mut items = items.into_iter().peekable();
                    while let Some(work) = items.next() {
                        let receipt = receipts.next().or_else(|| executor_error.clone().map(Err));
                        match receipt {
                            Some(Ok(context)) => root.complete_ui_input_ack(
                                UiInputAcknowledgement {
                                    request: work.request,
                                    context,
                                    acceptance: None,
                                    command_line_ticket: work.command_line_ticket,
                                    command_submitted: false,
                                    shell_editing_receipt: None,
                                    has_later_batch_input: items.peek().is_some(),
                                },
                                cx,
                            ),
                            failure => {
                                if let Some(ticket) = work.command_line_ticket.as_ref() {
                                    root.command_line_projection.apply_failure(ticket);
                                }
                                if let Some(Err(error)) = failure
                                    && !super::terminal_keyboard::is_silent_write_disconnect_race(
                                        crate::locale::static_text(error.public_message()),
                                    )
                                {
                                    root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                                }
                                if root.is_active_suggestion_binding(&binding) {
                                    root.terminal_command_suggestions.clear();
                                    root.suggestion_menu_binding = None;
                                    root.sync_suggestion_menu(cx);
                                }
                            }
                        }
                    }
                    if invalidate_workspace_snapshot_for_scroll(root, &binding)
                        && let SessionOwner::Ui { tab_id, pane_id } = &binding.owner
                        && root
                            .workspace_runtime
                            .snapshot_session_is_current(pane_id, &binding.session_id)
                    {
                        root.request_workspace_pane_snapshot(tab_id.clone(), pane_id.clone(), cx);
                    }
                }
                root.session_commands.complete(&binding.session_id);
                if current {
                    root.start_pending_suggestion_snapshot(cx);
                }
                root.start_session_command_pump(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn record_confirmed_suggestion_feedback(
        &self,
        acceptance: &command_suggestions::TerminalSuggestionAcceptance,
        cx: &mut Context<Self>,
    ) {
        let SessionOwner::Ui { pane_id, .. } = &acceptance.binding.owner else {
            return;
        };
        let Some(pane) = self.workspace_runtime.pane(pane_id) else {
            return;
        };
        if pane.session_id.as_ref() != Some(&acceptance.binding.session_id) {
            return;
        }
        let Some(request) = pane
            .target
            .as_ref()
            .and_then(|target| command_suggestions::accepted_feedback_request(acceptance, target))
        else {
            return;
        };
        let Some(commands) = self.services.commands.clone() else {
            return;
        };
        let executor = self.services.executor.clone();
        cx.spawn(async move |_, _| {
            let result = executor
                .run(move |_| async move { commands.record_suggestion_feedback(request).await })
                .await;
            if let Err(error) = result {
                tracing::warn!(code = ?error.public_code(), "terminal suggestion feedback unavailable");
            }
        })
        .detach();
    }

    fn fail_broadcast_input(&mut self, generation: u64, message: String, cx: &mut Context<Self>) {
        if self.broadcast_generation != generation || self.broadcast_session_ids.is_none() {
            return;
        }
        let dropped = self.stop_broadcast();
        let message = crate::locale::text(
            format!(
                "A broadcast target rejected its captured binding. Broadcast stopped and {} queued events were cancelled. {}",
                dropped.broadcast_events, message
            ),
        )
        .to_string();
        self.status = Some(message.clone().into());
        let tools = self.workspace_tools.values().cloned().collect::<Vec<_>>();
        for tools in tools {
            let message = message.clone();
            tools.update(cx, |tools, cx| {
                tools.set_broadcast_active(false, cx);
                tools.set_broadcast_pending(false, cx);
                tools.set_broadcast_error(message, cx);
            });
        }
        cx.notify();
    }

    fn start_session_command_pump(&mut self, cx: &mut Context<Self>) {
        while let Some(ready) = self.session_commands.take_ready() {
            let input_binding = self
                .pane_input_handlers
                .get(&ready.session_id)
                .map(|registration| &registration.binding);
            let view_binding = self.terminal_view_bindings.get(&ready.session_id);
            let is_read_only_view_work = matches!(
                &ready.work,
                session_queue::SessionWork::Scroll { .. }
                    | session_queue::SessionWork::ScrollTo { .. }
                    | session_queue::SessionWork::SelectionScroll { .. }
                    | session_queue::SessionWork::HistoryResize { .. }
            );
            let owner = if is_read_only_view_work {
                self.session_command_view_owner(&ready.session_id)
            } else {
                self.session_command_owner(&ready.session_id)
            };
            let receipt = owner
                .filter(|_| {
                    session_work_binding_is_current(&ready.work, input_binding, view_binding)
                })
                .map(|owner| SessionCommandReceipt::capture(&ready, owner, input_binding));
            let Some(receipt) = receipt else {
                if let session_queue::SessionWork::UiInput(work) = &ready.work
                    && let session_queue::InputOrigin::Broadcast(generation) = work.origin
                {
                    self.fail_broadcast_input(
                        generation,
                        "The fixed broadcast target is no longer valid; this input was not sent.".to_owned(),
                        cx,
                    );
                }
                self.session_commands.complete(&ready.session_id);
                continue;
            };
            if let session_queue::SessionWork::UiInput(work) = &ready.work
                && let Some(batch) = self.session_commands.take_plain_text_following(work)
            {
                invalidate_workspace_snapshot_for_scroll(self, &work.request.binding);
                if let session_queue::SessionWork::UiInput(work) = ready.work {
                    self.dispatch_plain_text_batch(*work, batch, cx);
                    continue;
                }
            }
            let receipt = Some(receipt);
            let session_input_binding =
                receipt.as_ref().and_then(|receipt| receipt.binding.clone());
            let viewport_binding = match &ready.work {
                session_queue::SessionWork::Scroll { binding, .. }
                | session_queue::SessionWork::ScrollTo { binding, .. }
                | session_queue::SessionWork::SelectionScroll { binding, .. } => Some(binding),
                session_queue::SessionWork::Input { event, .. }
                    if input_returns_viewport_to_bottom(event) =>
                {
                    session_input_binding.as_ref()
                }
                session_queue::SessionWork::UiInput(work)
                    if input_returns_viewport_to_bottom(&work.request.event) =>
                {
                    Some(&work.request.binding)
                }
                session_queue::SessionWork::WheelInputBatch(batch)
                    if batch.events.iter().any(input_returns_viewport_to_bottom) =>
                {
                    Some(&batch.binding)
                }
                _ => None,
            };
            let viewport_refresh_binding = viewport_binding.cloned();
            if let Some(binding) = viewport_binding {
                invalidate_workspace_snapshot_for_scroll(self, binding);
            }
            let executor = self.services.executor.clone();
            let sessions = self.services.sessions.clone();
            let commands = self.services.commands.clone();
            let session_id = ready.session_id.clone();
            let completion_session_id = session_id.clone();
            let ui_input_completion = match &ready.work {
                session_queue::SessionWork::UiInput(work) => Some((
                    work.request.clone(),
                    work.acceptance.clone(),
                    work.command_line_ticket.clone(),
                    work.origin,
                )),
                session_queue::SessionWork::WheelInputBatch(batch) => {
                    batch.events.last().cloned().map(|event| {
                        (
                            UiTerminalInputRequest {
                                binding: batch.binding.clone(),
                                expected_context: None,
                                projection: UiInputProjection::Invalidates,
                                event,
                            },
                            None,
                            None,
                            session_queue::InputOrigin::Direct,
                        )
                    })
                }
                _ => None,
            };
            let is_direct_enter = matches!(
                &ready.work,
                session_queue::SessionWork::UiInput(work)
                    if work.acceptance.is_none()
                        && work.origin == session_queue::InputOrigin::Direct
                        && is_plain_command_enter(&work.request.event)
            );
            let direct_enter_context = if is_direct_enter {
                match &ready.work {
                    session_queue::SessionWork::UiInput(work) => self
                        .terminal_command_contexts
                        .get(&work.request.binding.session_id)
                        .filter(|cached| cached.binding == work.request.binding)
                        .map(|cached| cached.context.clone()),
                    _ => None,
                }
            } else {
                None
            };
            let ui_input_submission = match &ready.work {
                session_queue::SessionWork::UiInput(work)
                    if work.acceptance.is_none()
                        && work.origin == session_queue::InputOrigin::Direct =>
                {
                    work.command_line_ticket
                        .as_ref()
                        .and_then(|ticket| {
                            direct_enter_context.as_ref().and_then(|context| {
                                self.command_line_projection
                                    .prepare_submission(ticket, &work.request, context)
                                    .map(|submission| (context.clone(), submission))
                            })
                        })
                        .map(|(before, submission)| {
                            let mut input = work.request.clone();
                            input.expected_context = Some(submission.expected_context);
                            input.projection = UiInputProjection::Tracked;
                            (input, submission.command, before)
                        })
                }
                _ => None,
            };
            if is_direct_enter {
                let ticket_present = matches!(
                    &ready.work,
                    session_queue::SessionWork::UiInput(work)
                        if work.command_line_ticket.is_some()
                );
                let context_available = direct_enter_context.as_ref().is_some_and(|context| {
                    context.availability == TerminalCommandAvailability::Available
                });
                let kitty_keyboard_flags = self
                    .snapshot_for_session(&ready.session_id)
                    .map_or(255_u64, |snapshot| {
                        u64::from(snapshot.modes.kitty_keyboard_flags)
                    });
                tracing::debug!(
                    event = "TERMINAL_TYPED_HISTORY_DIAGNOSTIC",
                    ticket_present = if ticket_present { 1_i64 } else { 0_i64 },
                    context_present = if direct_enter_context.is_some() {
                        1_i64
                    } else {
                        0_i64
                    },
                    context_available = if context_available { 1_i64 } else { 0_i64 },
                    unavailable_reason =
                        terminal_command_unavailable_reason_code(direct_enter_context.as_ref(),),
                    candidate_present = if ui_input_submission.is_some() {
                        1_i64
                    } else {
                        0_i64
                    },
                    kitty_keyboard_flags,
                );
            }
            let command_submitted = ui_input_submission.is_some();
            let resize_size = match &ready.work {
                session_queue::SessionWork::Resize { size, .. } => Some(*size),
                _ => None,
            };
            let history_resize_size = match &ready.work {
                session_queue::SessionWork::HistoryResize { size, .. } => Some(*size),
                _ => None,
            };
            cx.spawn(async move |this, cx| {
                let mut selection_scroll_min_revision = None;
                let mut shell_editing_receipt = None;
                let (work_result, history_receipt) = match ready.work {
                    session_queue::SessionWork::Input { event, .. } => {
                        let scroll_binding = session_input_binding.clone();
                        (
                            executor
                                .run(move |_| async move {
                                if input_returns_viewport_to_bottom(&event)
                                    && let Some(binding) = scroll_binding
                                {
                                    sessions.scroll_ui_to_offset(binding, 0).await?;
                                }
                                sessions.write_input(session_id.clone(), event).await
                            })
                            .await
                            .map(|()| None),
                            None,
                        )
                    }
                    session_queue::SessionWork::UiInput(work) => {
                        let session_queue::UiInputWork { request, acceptance, .. } = *work;
                        let shell_acceptance = acceptance.and_then(|write| {
                            write.acceptance.shell_snapshot.clone().map(|before| (write.acceptance, before))
                        });
                        if let Some((acceptance, before)) = shell_acceptance {
                            let suffix = match &request.event {
                                TerminalInputEvent::Paste(text)
                                    if acceptance.events.len() == 1
                                        && request.binding == before.binding
                                        && request.expected_context == Some(before.context)
                                        && acceptance.input_before == before.input
                                        && acceptance.input_after.strip_prefix(&before.input) == Some(text.as_str())
                                        && !text.is_empty() => Some(text.clone()),
                                _ => None,
                            };
                            match suffix {
                                Some(suffix) => match executor.run(move |cancellation| async move {
                                    let after = sessions.append_shell_editing_suffix(before, suffix, cancellation).await?;
                                    let context = sessions.terminal_command_context(after.binding.session_id.clone()).await?;
                                    Ok((after, context))
                                }).await {
                                    Ok((after, context)) => {
                                        shell_editing_receipt = Some(after);
                                        (Ok(Some(context)), None)
                                    }
                                    Err(error) => (Err(error), None),
                                },
                                None => (Err(dustterm_application::AppError::invalid("The terminal suggestion append context is invalid")), None),
                            }
                        } else if let Some((input, command, before)) = ui_input_submission {
                            let commands_for_write = commands.clone();
                            let should_return_to_bottom =
                                input_returns_viewport_to_bottom(&input.event);
                            let viewport_binding = input.binding.clone();
                            match executor
                                .run(move |cancellation| async move {
                                    if should_return_to_bottom {
                                        sessions
                                            .scroll_ui_to_offset(viewport_binding, 0)
                                            .await?;
                                    }
                                    match commands_for_write {
                                        Some(commands) => {
                                            let submission = commands
                                                .submit_ui_terminal_command(
                                                    input,
                                                    command,
                                                    before,
                                                    true,
                                                    cancellation,
                                                )
                                                .await?;
                                            Ok((submission.context, Some(submission.history)))
                                        }
                                        None => {
                                            let acknowledgement = sessions
                                                .write_ui_command_submission(
                                                    UiTerminalCommandSubmissionRequest {
                                                        input,
                                                        command,
                                                    },
                                                )
                                                .await?;
                                            Ok((acknowledgement, None))
                                        }
                                    }
                                })
                                .await
                            {
                                Ok((context, history)) => (Ok(Some(context)), history),
                                Err(error) => (Err(error), None),
                            }
                        } else {
                            let should_return_to_bottom =
                                input_returns_viewport_to_bottom(&request.event);
                            let viewport_binding = request.binding.clone();
                            let write_result = executor
                                .run(move |_| async move {
                                    if should_return_to_bottom {
                                        sessions
                                            .scroll_ui_to_offset(viewport_binding, 0)
                                            .await?;
                                    }
                                    let result = sessions.write_ui_input(request).await;
                                    result.map(Some)
                                })
                                .await;
                            (write_result, None)
                        }
                    }
                    session_queue::SessionWork::WheelInputBatch(batch) => {
                        let binding = batch.binding;
                        let events = batch.events;
                        let write_result = executor
                            .run(move |_| async move {
                                let mut context = None;
                                for event in events {
                                    if input_returns_viewport_to_bottom(&event) {
                                        sessions
                                            .scroll_ui_to_offset(binding.clone(), 0)
                                            .await?;
                                    }
                                    context = Some(sessions
                                        .write_ui_input(UiTerminalInputRequest {
                                            binding: binding.clone(),
                                            expected_context: None,
                                            projection: UiInputProjection::Invalidates,
                                            event,
                                        })
                                        .await?);
                                }
                                Ok(context)
                            })
                            .await;
                        (write_result, None)
                    }
                    session_queue::SessionWork::Scroll { binding, lines } => (
                        executor
                            .run(move |_| async move {
                                sessions.scroll_ui(binding, ScrollRequest { lines }).await
                            })
                            .await
                            .map(|()| None),
                        None,
                    ),
                    session_queue::SessionWork::ScrollTo { binding, offset } => (
                        executor
                            .run(move |_| async move {
                                sessions.scroll_ui_to_offset(binding, offset).await
                            })
                            .await
                            .map(|()| None),
                        None,
                    ),
                    session_queue::SessionWork::SelectionScroll {
                        binding,
                        offset,
                        ..
                    } => {
                        let snapshot_binding = binding.clone();
                        match executor
                            .run(move |_| async move {
                                sessions.scroll_ui_to_offset(binding, offset).await?;
                                let snapshot = sessions
                                    .render_snapshot_ui(
                                        snapshot_binding,
                                        RenderSnapshotRequest::default(),
                                    )
                                    .await?;
                                Ok(snapshot.revision)
                            })
                            .await
                        {
                            Ok(revision) => {
                                selection_scroll_min_revision = Some(revision);
                                (Ok(None), None)
                            }
                            Err(error) => (Err(error), None),
                        }
                    }
                    session_queue::SessionWork::Resize { size, .. } => (
                        executor
                            .run(move |_| async move { sessions.resize(session_id, size).await })
                            .await
                            .map(|()| None),
                        None,
                    ),
                    session_queue::SessionWork::HistoryResize { binding, size } => (
                        executor
                            .run(move |_| async move {
                                sessions.resize_ui_view(binding, size).await
                            })
                            .await
                            .map(|()| None),
                        None,
                    ),
                };
                let _ = this.update(cx, |root, cx| {
                    let result = receipt.as_ref().and_then(|receipt| {
                        let current_owner = match receipt.binding_source {
                            SessionCommandBindingSource::InputHandler => {
                                root.session_command_owner(&receipt.session_id)
                            }
                            SessionCommandBindingSource::InputHandlerAndView => {
                                root.session_command_owner(&receipt.session_id)
                            }
                            SessionCommandBindingSource::ReadOnlyView => {
                                root.session_command_view_owner(&receipt.session_id)
                            }
                        };
                        let current_binding = match receipt.binding_source {
                            SessionCommandBindingSource::InputHandler => root
                                .pane_input_handlers
                                .get(&receipt.session_id)
                                .map(|registration| &registration.binding),
                            SessionCommandBindingSource::InputHandlerAndView => root
                                .pane_input_handlers
                                .get(&receipt.session_id)
                                .filter(|registration| {
                                    root.terminal_view_bindings.get(&receipt.session_id)
                                        == Some(&registration.binding)
                                })
                                .map(|registration| &registration.binding),
                            SessionCommandBindingSource::ReadOnlyView => root
                                .terminal_view_bindings
                                .get(&receipt.session_id),
                        };
                        accept_session_command_result(
                            receipt,
                            current_owner,
                            current_binding,
                            work_result,
                        )
                    });
                    let Some(result) = result else {
                        root.session_commands.complete(&completion_session_id);
                        root.start_session_command_pump(cx);
                        cx.notify();
                        return;
                    };
                    if result.is_ok()
                        && let Some(min_snapshot_revision) = selection_scroll_min_revision
                        && let Some(selection_scroll) = receipt
                            .as_ref()
                            .and_then(|receipt| receipt.selection_scroll.as_ref())
                        && root
                            .terminal_view_bindings
                            .get(&selection_scroll.binding.session_id)
                            == Some(&selection_scroll.binding)
                        && root
                            .session_command_view_owner(&selection_scroll.binding.session_id)
                            .as_ref()
                            == Some(&selection_scroll.binding.owner)
                    {
                        let tools = match &selection_scroll.binding.owner {
                            SessionOwner::Ui { tab_id, pane_id } => root
                                .workspace_runtime
                                .pane(pane_id)
                                .filter(|pane| {
                                    pane.tab_id == *tab_id
                                        && pane.session_id.as_ref()
                                            == Some(&selection_scroll.binding.session_id)
                                })
                                .and_then(|_| {
                                    root.workspace_tools
                                        .get(&selection_scroll.binding.session_id)
                                        .cloned()
                                }),
                            SessionOwner::Service { .. } => None,
                        };
                        if let Some(tools) = tools {
                            let binding = selection_scroll.binding.clone();
                            let gesture_id = selection_scroll.gesture_id;
                            let request_id = selection_scroll.request_id;
                            tools.update(cx, |tools, cx| {
                                tools.acknowledge_canvas_selection_scroll(
                                    &binding,
                                    gesture_id,
                                    request_id,
                                    min_snapshot_revision,
                                    cx,
                                );
                            });
                        }
                    }
                    let viewport_operation_failed =
                        result.is_err() && viewport_refresh_binding.is_some();
                    let focus_report = ui_input_completion
                        .as_ref()
                        .is_some_and(|(request, ..)| {
                            matches!(
                                &request.event,
                                dustterm_terminal::input::TerminalInputEvent::Focus(_)
                            )
                        });
                    let ended_panel_observation =
                        (resize_size.is_some() || (result.is_err() && focus_report))
                        .then(|| {
                            receipt.as_ref().and_then(|receipt| {
                                panel_observation_for_receipt(root, receipt)
                            })
                        })
                        .flatten();
                    let ended_resize_is_observed = resize_size.is_some()
                        && receipt
                            .as_ref()
                            .zip(ended_panel_observation.as_ref())
                            .is_some_and(|(receipt, (_, observation))| {
                                receipt.binding.as_ref().is_some_and(|binding| {
                                    observation_proves_session_not_running(
                                        binding,
                                        Some(observation),
                                    )
                                })
                            });
                    let ended_focus_report_is_observed = ui_input_completion
                        .as_ref()
                        .zip(receipt.as_ref())
                        .zip(ended_panel_observation.as_ref())
                        .is_some_and(|(((request, ..), receipt), (target, observation))| {
                            focus_failure_is_proven_ended(
                                request,
                                receipt.binding.as_ref(),
                                target,
                                Some(observation),
                            )
                        });
                    if history_receipt
                        .as_ref()
                        .is_some_and(|history| history.history_error_code.is_some())
                    {
                        root.status = Some(
                            crate::locale::text(
                                "The command was sent, but its history could not be saved. It will not be resent.",
                            )
                            .to_string()
                            .into(),
                        );
                    }
                    let succeeded = match result {
                        Ok(context) => {
                            if let (Some(context), Some((request, acceptance, ticket, _origin))) =
                                (context, ui_input_completion)
                            {
                                root.complete_ui_input_ack(
                                    UiInputAcknowledgement {
                                        request,
                                        context,
                                        acceptance,
                                        command_line_ticket: ticket,
                                        command_submitted,
                                        shell_editing_receipt,
                                        has_later_batch_input: false,
                                    },
                                    cx,
                                );
                            }
                            true
                        }
                        Err(error) => {
                            let mut direct_failure = true;
                            if let Some((request, acceptance, ticket, origin)) = ui_input_completion
                            {
                                if let Some(ticket) = ticket.as_ref() {
                                    root.command_line_projection.apply_failure(ticket);
                                }
                                if let Some(write) = acceptance {
                                    root.terminal_command_suggestions.acceptance_input_failed(
                                        &write.acceptance,
                                        write.event_index,
                                    );
                                }
                                if root.is_active_suggestion_binding(&request.binding) {
                                    root.terminal_command_suggestions.clear();
                                    root.suggestion_menu_binding = None;
                                    root.sync_suggestion_menu(cx);
                                }
                                match origin {
                                    session_queue::InputOrigin::Broadcast(generation) => {
                                        direct_failure = false;
                                        root.fail_broadcast_input(
                                            generation,
                                            crate::locale::static_text(error.public_message()).to_owned(),
                                            cx,
                                        );
                                    }
                                    session_queue::InputOrigin::Direct => {}
                                }
                            }
                            if direct_failure
                                && !ended_resize_is_observed
                                && !ended_focus_report_is_observed
                            {
                                root.status = Some(if resize_size.is_some()
                                        || history_resize_size.is_some()
                                    {
                                        crate::locale::text(
                                            format!("Terminal resize was not confirmed: {}. Resize the window or reconnect to retry.", crate::locale::static_text(error.public_message())),
                                        )
                                    } else {
                                        crate::locale::static_text(error.public_message()).to_owned().into()
                                    });
                            }
                            false
                        }
                    };
                    root.session_commands.complete(&completion_session_id);
                    root.start_pending_suggestion_snapshot(cx);
                    if !succeeded {
                        cx.notify();
                    }
                    if succeeded && let Some(size) = resize_size {
                        root.failed_session_resizes.remove(&completion_session_id);
                        if let Some(pane_id) = root
                            .workspace_runtime
                            .pane_for_session(&completion_session_id)
                            .cloned()
                        {
                            let committed = root
                                .workspace_runtime
                                .complete_resize(&pane_id, &completion_session_id, size, true)
                                .unwrap_or(false);
                            if committed
                                && let Some(tab_id) = root
                                    .workspace_runtime
                                    .pane(&pane_id)
                                    .map(|pane| pane.tab_id.clone())
                            {
                                root.request_workspace_pane_snapshot(tab_id, pane_id, cx);
                            }
                        }
                    } else if succeeded && let Some(size) = history_resize_size {
                        root.failed_session_resizes.remove(&completion_session_id);
                        if let Some(pane_id) = root
                            .workspace_runtime
                            .pane_for_session(&completion_session_id)
                            .cloned()
                        {
                            let committed = root
                                .workspace_runtime
                                .complete_history_view_resize(
                                    &pane_id,
                                    &completion_session_id,
                                    size,
                                    true,
                                )
                                .unwrap_or(false);
                            if committed
                                && let Some(tab_id) = root
                                    .workspace_runtime
                                    .pane(&pane_id)
                                    .map(|pane| pane.tab_id.clone())
                            {
                                root.request_workspace_pane_snapshot(tab_id, pane_id, cx);
                            }
                        }
                    } else if let Some(size) = resize_size {
                        if ended_resize_is_observed {
                            root.failed_session_resizes.remove(&completion_session_id);
                        } else {
                            root.failed_session_resizes
                                .insert(completion_session_id.clone(), size);
                        }
                        if let Some(pane_id) = root
                            .workspace_runtime
                            .pane_for_session(&completion_session_id)
                            .cloned()
                        {
                            let _ = root.workspace_runtime.complete_resize(
                                &pane_id,
                                &completion_session_id,
                                size,
                                false,
                            );
                        }
                    } else if let Some(size) = history_resize_size {
                        root.failed_session_resizes
                            .insert(completion_session_id.clone(), size);
                        if let Some(pane_id) = root
                            .workspace_runtime
                            .pane_for_session(&completion_session_id)
                            .cloned()
                        {
                            let _ = root.workspace_runtime.complete_history_view_resize(
                                &pane_id,
                                &completion_session_id,
                                size,
                                false,
                            );
                        }
                    }
                    if (resize_size.is_some() || history_resize_size.is_some())
                        && !succeeded
                    {
                        root.refresh_open_terminal_search_for_view_revision(
                            &completion_session_id,
                            cx,
                        );
                    }
                    if viewport_operation_failed
                        && let Some(binding) = viewport_refresh_binding.as_ref()
                        && let SessionOwner::Ui { tab_id, pane_id } = &binding.owner
                        && root
                            .workspace_runtime
                            .snapshot_session_is_current(pane_id, &binding.session_id)
                    {
                        root.request_workspace_pane_snapshot(tab_id.clone(), pane_id.clone(), cx);
                    }
                    root.start_session_command_pump(cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    pub(super) fn enqueue_history_view_resize(
        &mut self,
        binding: UiSessionBinding,
        size: TerminalSize,
        cx: &mut Context<Self>,
    ) -> bool {
        let SessionOwner::Ui { tab_id, pane_id } = &binding.owner else {
            return false;
        };
        let pane_is_current = self.workspace_runtime.pane(pane_id).is_some_and(|pane| {
            (pane.phase == RuntimePanePhase::Ready
                || self
                    .workspace_runtime
                    .close_failed_history_binding_matches(pane_id, &binding))
                && pane.tab_id == *tab_id
                && pane.session_id.as_ref() == Some(&binding.session_id)
        });
        if self.terminal_view_bindings.get(&binding.session_id) != Some(&binding)
            || self
                .session_command_view_owner(&binding.session_id)
                .as_ref()
                != Some(&binding.owner)
            || !pane_is_current
            || !allow_canvas_resize_after_failure(
                &mut self.failed_session_resizes,
                &binding.session_id,
                size,
            )
        {
            return false;
        }
        let needs_enqueue = self
            .workspace_runtime
            .history_view_resize_needs_enqueue(pane_id, size)
            .unwrap_or(false);
        if !needs_enqueue {
            return false;
        }
        if self
            .workspace_runtime
            .mark_history_view_resize_pending(pane_id, size)
            .is_err()
        {
            return false;
        }
        let result = self.session_commands.enqueue(
            binding.session_id.clone(),
            session_queue::SessionWork::HistoryResize {
                binding: binding.clone(),
                size,
            },
        );
        if result.is_err() {
            let _ = self.workspace_runtime.complete_history_view_resize(
                pane_id,
                &binding.session_id,
                size,
                false,
            );
            self.failed_session_resizes
                .insert(binding.session_id.clone(), size);
            self.status = Some(
                crate::locale::text(
                    "The history view resize could not be queued. Resize the window to retry.",
                )
                .to_string()
                .into(),
            );
            cx.notify();
            return false;
        }
        self.start_session_command_pump(cx);
        true
    }

    pub(crate) fn handle_terminal_selection_scroll(
        &mut self,
        binding: UiSessionBinding,
        offset: usize,
        gesture_id: u64,
        request_id: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.terminal_view_bindings.get(&binding.session_id) != Some(&binding)
            || self
                .session_command_view_owner(&binding.session_id)
                .as_ref()
                != Some(&binding.owner)
        {
            return false;
        }
        self.enqueue_session_command(
            SessionCommand::SelectionScroll {
                binding,
                offset,
                gesture_id,
                request_id,
            },
            cx,
        )
    }

    pub(super) fn enqueue_session_command(
        &mut self,
        command: SessionCommand,
        cx: &mut Context<Self>,
    ) -> bool {
        let resize_target = match &command {
            SessionCommand::Resize { session_id, size } => Some((session_id.clone(), *size)),
            _ => None,
        };
        let resize_binding = match &command {
            SessionCommand::Resize { session_id, .. } => self
                .pane_input_handlers
                .get(session_id)
                .map(|registration| registration.binding.clone()),
            _ => None,
        };
        let broadcast_input = matches!(
            &command,
            SessionCommand::Input { session_id, event }
                if session_queue::is_broadcastable_input(event)
                    && self.center_panel == CenterPanel::Terminal
                    && self.focused_terminal_session_id().as_ref() == Some(session_id)
                    && self.broadcast_session_ids.is_some()
        );
        let target_ids = if broadcast_input {
            self.broadcast_session_ids
                .as_ref()
                .map(|targets| {
                    targets
                        .iter()
                        .map(|target| target.session_id.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        } else {
            match &command {
                SessionCommand::Input { session_id, .. }
                | SessionCommand::Resize { session_id, .. } => vec![session_id.clone()],
                SessionCommand::Scroll { binding, .. }
                | SessionCommand::ScrollTo { binding, .. }
                | SessionCommand::SelectionScroll { binding, .. } => {
                    vec![binding.session_id.clone()]
                }
                SessionCommand::UiInput(work) => {
                    let request = &work.request;
                    vec![request.binding.session_id.clone()]
                }
            }
        };
        let owner_unavailable = target_ids.iter().any(|session_id| {
            if matches!(
                &command,
                SessionCommand::Scroll { .. }
                    | SessionCommand::ScrollTo { .. }
                    | SessionCommand::SelectionScroll { .. }
            ) {
                self.session_command_view_owner(session_id).is_none()
            } else {
                self.session_command_owner(session_id).is_none()
            }
        });
        let binding_unavailable = match &command {
            SessionCommand::Scroll { binding, .. }
            | SessionCommand::ScrollTo { binding, .. }
            | SessionCommand::SelectionScroll { binding, .. } => {
                self.terminal_view_bindings.get(&binding.session_id) != Some(binding)
            }
            SessionCommand::UiInput(work) => self
                .pane_input_handlers
                .get(&work.request.binding.session_id)
                .is_none_or(|registration| registration.binding != work.request.binding),
            SessionCommand::Input { .. } => target_ids
                .iter()
                .any(|session_id| !self.pane_input_handlers.contains_key(session_id)),
            SessionCommand::Resize { .. } => target_ids.iter().any(|session_id| {
                let Some(binding) = resize_binding.as_ref() else {
                    return true;
                };
                self.pane_input_handlers
                    .get(session_id)
                    .is_none_or(|registration| registration.binding != *binding)
                    || self.terminal_view_bindings.get(session_id) != Some(binding)
            }),
        };
        let unavailable = owner_unavailable || binding_unavailable;
        if broadcast_input {
            if let Some(targets) = self.broadcast_session_ids.as_ref() {
                for target in targets {
                    self.command_line_projection.invalidate_binding(target);
                }
            }
        } else if let SessionCommand::Input { session_id, .. } = &command
            && let Some(registration) = self.pane_input_handlers.get(session_id)
        {
            self.command_line_projection
                .invalidate_binding(&registration.binding);
        }
        let mut command_line_ticket = None;
        let result = if unavailable {
            Err(session_queue::SessionQueueError::SessionUnavailable)
        } else {
            match command {
                SessionCommand::Input { event, .. } if broadcast_input => self
                    .session_commands
                    .enqueue_broadcast_event(self.broadcast_generation, event)
                    .map(|_| ()),
                SessionCommand::Input { session_id, event } => self.session_commands.enqueue(
                    session_id,
                    session_queue::SessionWork::Input {
                        event,
                        origin: session_queue::InputOrigin::Direct,
                    },
                ),
                SessionCommand::UiInput(mut work) => {
                    let ticket = if work.acceptance.is_some() || work.wheel_input {
                        self.command_line_projection
                            .invalidate_binding(&work.request.binding);
                        None
                    } else if matches!(
                        work.request.event,
                        dustterm_terminal::input::TerminalInputEvent::Focus(_)
                    ) {
                        None
                    } else {
                        self.command_line_projection.register_input(&work.request)
                    };
                    self.command_line_projection
                        .promote_registered_committed_text(&mut work.request, ticket.as_ref());
                    command_line_ticket = ticket.clone();
                    work.command_line_ticket = ticket;
                    work.origin = session_queue::InputOrigin::Direct;
                    let session_id = work.request.binding.session_id.clone();
                    if work.wheel_input {
                        self.session_commands.enqueue_wheel_input(session_id, *work)
                    } else {
                        self.session_commands
                            .enqueue(session_id, session_queue::SessionWork::UiInput(work))
                    }
                }
                SessionCommand::Scroll { binding, lines } => self.session_commands.enqueue(
                    binding.session_id.clone(),
                    session_queue::SessionWork::Scroll { binding, lines },
                ),
                SessionCommand::ScrollTo { binding, offset } => self.session_commands.enqueue(
                    binding.session_id.clone(),
                    session_queue::SessionWork::ScrollTo { binding, offset },
                ),
                SessionCommand::SelectionScroll {
                    binding,
                    offset,
                    gesture_id,
                    request_id,
                } => self.session_commands.enqueue(
                    binding.session_id.clone(),
                    session_queue::SessionWork::SelectionScroll {
                        binding,
                        offset,
                        gesture_id,
                        request_id,
                    },
                ),
                SessionCommand::Resize { session_id, size } => {
                    let Some(binding) = resize_binding else {
                        return false;
                    };
                    self.session_commands.enqueue(
                        session_id,
                        session_queue::SessionWork::Resize { binding, size },
                    )
                }
            }
        };

        if let Err(error) = result {
            if let Some((session_id, size)) = resize_target.as_ref() {
                self.failed_session_resizes
                    .insert(session_id.clone(), *size);
            }
            if let Some(ticket) = command_line_ticket.as_ref() {
                self.command_line_projection.apply_failure(ticket);
            }
            if broadcast_input && error == session_queue::SessionQueueError::SessionUnavailable {
                self.fail_broadcast_input(
                    self.broadcast_generation,
                    "A broadcast target is closing, so the broadcast stopped; check the targets and start again.".to_owned(),
                    cx,
                );
                return false;
            }
            self.status = Some(match error {
                session_queue::SessionQueueError::SessionUnavailable => {
                    "The terminal is closing or waiting for cleanup; new input was refused".into()
                }
                session_queue::SessionQueueError::QueueFull => {
                    if resize_target.is_some() {
                        "The terminal size is not synchronized: the input queue is full. Resize the window and try again.".into()
                    } else {
                        "The terminal input queue is full; try again later".into()
                    }
                }
                session_queue::SessionQueueError::BroadcastInactive => {
                    "The broadcast state changed; this input was not sent".into()
                }
                session_queue::SessionQueueError::BroadcastInputNotSupported => {
                    "This terminal event applies only to the current session and is not broadcast".into()
                }
            });
            cx.notify();
            return false;
        }
        if let Some((session_id, size)) = resize_target {
            if let Some(pane_id) = self
                .workspace_runtime
                .pane_for_session(&session_id)
                .cloned()
            {
                let _ = self.workspace_runtime.mark_resize_pending(&pane_id, size);
            }
        }
        self.start_session_command_pump(cx);
        true
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_session_command_pump.rs"]
mod tests;
