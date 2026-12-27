//! Broadcast and recording actions of the window.

use super::RootView;
use crate::features::terminal_tools::TerminalToolsEvent;
use gpui_kit::{Context, Entity, Window};
use dustterm_application::{
    AppError,
    sessions::{
        SessionFilter, SessionService, TerminalCommandContext, UiSessionBinding,
        broadcast::{BroadcastTargetCheck, validate_broadcast_targets},
        logging::{SessionLogFormat, SessionLogStartRequest, SessionLogState},
    },
};
use dustterm_domain::{
    identity::SessionId,
    sessions::{
        ContainerSessionTarget, LocalSessionTarget, SerialSessionTarget, SessionInfo,
        SessionLifecycle, SessionOwner, SessionTarget, SshSessionTarget, TelnetSessionTarget,
    },
};

pub(super) use dustterm_application::sessions::broadcast::BroadcastTargetAvailability;

use crate::features::terminal_tools::TerminalToolsView;

use super::terminal_tools_runtime::{
    TerminalToolsOwner, TerminalToolsRequestKind, TerminalToolsRequestPolicy, owner_is_current,
    resolve_owner,
};

pub(super) fn handle_terminal_tools_event_from(
    root: &mut RootView,
    source: Entity<TerminalToolsView>,
    event: &TerminalToolsEvent,
    _window: &mut Window,
    cx: &mut Context<RootView>,
) {
    match event {
        TerminalToolsEvent::BroadcastStart { session_ids } => {
            start_broadcast(root, source, session_ids.clone(), cx);
        }
        TerminalToolsEvent::BroadcastStop => stop_broadcast(root, source, cx),
        TerminalToolsEvent::BroadcastCancel => cancel_broadcast_draft(root, source, cx),
        TerminalToolsEvent::LogStart { session_id, format } => {
            run_log_action(
                root,
                source,
                session_id.clone(),
                LogAction::Start(*format),
                cx,
            );
        }
        TerminalToolsEvent::LogStop { session_id } => {
            run_log_action(root, source, session_id.clone(), LogAction::Stop, cx);
        }
        TerminalToolsEvent::LogRefresh { session_id } => {
            run_log_action(root, source, session_id.clone(), LogAction::Refresh, cx);
        }
        _ => {}
    }
}

fn start_broadcast(
    root: &mut RootView,
    source: Entity<TerminalToolsView>,
    session_ids: Vec<SessionId>,
    cx: &mut Context<RootView>,
) {
    let Some(owner) = source_owner(root, &source, cx) else {
        return;
    };
    root.terminal_tools_runtime
        .cancel(&owner, TerminalToolsRequestKind::Broadcast);
    let generation = root.begin_broadcast_start();
    let bindings = match capture_broadcast_bindings(root, &session_ids) {
        Ok(bindings) => bindings,
        Err(unavailable) => {
            let _ = root.stop_broadcast();
            let message = broadcast_binding_failure_message(&unavailable);
            source.update(cx, |tools, cx| {
                tools.set_broadcast_active(false, cx);
                tools.set_broadcast_pending(false, cx);
                tools.set_broadcast_error(message.clone(), cx);
            });
            root.status = Some(message.into());
            cx.notify();
            return;
        }
    };
    let Some(request) = root.terminal_tools_runtime.begin(
        owner,
        TerminalToolsRequestKind::Broadcast,
        Some(generation),
        TerminalToolsRequestPolicy::ReplaceCancellable,
    ) else {
        return;
    };
    let tools = source;
    tools.update(cx, |tools, cx| tools.set_broadcast_pending(true, cx));

    let sessions = root.services.sessions.clone();
    let executor = root.services.executor.clone();
    let callback_request = request.clone();
    let task = cx.spawn(async move |this, cx| {
        let result = executor
            .run(move |cancellation| async move {
                validate_broadcast_start(sessions.as_ref(), bindings, move || {
                    cancellation.is_cancelled()
                })
                .await
            })
            .await;
        let _ =
            this.update(cx, |root, cx| {
                if !root.terminal_tools_runtime.is_current(&callback_request) {
                    return;
                }
                root.terminal_tools_runtime.finish(&callback_request);
                if !owner_is_current(root, &callback_request.owner, cx) {
                    return;
                }
                if !root.broadcast_start_is_current(generation) {
                    tools.update(cx, |tools, cx| {
                        tools.set_broadcast_pending(false, cx);
                    });
                    cx.notify();
                    return;
                }
                match result {
                    Ok(validation)
                        if validation.checks.iter().all(|check| {
                            check.availability == BroadcastTargetAvailability::Ready
                        }) && validation.binding_failures.is_empty() =>
                    {
                        let stale = stale_registered_broadcast_targets(root, &validation.bindings);
                        if !stale.is_empty() {
                            let _ = root.stop_broadcast();
                            let message = broadcast_binding_failure_message(&stale);
                            tools.update(cx, |tools, cx| {
                                tools.set_broadcast_active(false, cx);
                                tools.set_broadcast_pending(false, cx);
                                tools.set_broadcast_error(message.clone(), cx);
                            });
                            root.status = Some(message.into());
                            cx.notify();
                            return;
                        }
                        if !root.activate_broadcast(generation, validation.bindings) {
                            let _ = root.stop_broadcast();
                            let message = crate::locale::text(
                                "Broadcast targets changed. Select them again and retry.",
                            )
                            .to_string();
                            tools.update(cx, |tools, cx| {
                                tools.set_broadcast_active(false, cx);
                                tools.set_broadcast_pending(false, cx);
                                tools.set_broadcast_error(message.clone(), cx);
                            });
                            root.status = Some(message.into());
                            cx.notify();
                            return;
                        }
                        tools.update(cx, |tools, cx| {
                            tools.set_broadcast_active(true, cx);
                        });
                    }
                    Ok(validation) => {
                        let _ = root.stop_broadcast();
                        let message = if validation.binding_failures.is_empty() {
                            broadcast_target_failure_message(&validation.checks)
                        } else {
                            broadcast_binding_failure_message(&validation.binding_failures)
                        };
                        tools.update(cx, |tools, cx| {
                            tools.set_broadcast_active(false, cx);
                            tools.set_broadcast_pending(false, cx);
                            tools.set_broadcast_error(message.clone(), cx);
                        });
                        root.status = Some(message.into());
                    }
                    Err(error) => {
                        let _ = root.stop_broadcast();
                        let message = crate::locale::static_text(error.public_message()).to_owned();
                        tools.update(cx, |tools, cx| {
                            tools.set_broadcast_active(false, cx);
                            tools.set_broadcast_pending(false, cx);
                            tools.set_broadcast_error(message.clone(), cx);
                        });
                        root.status = Some(message.into());
                    }
                }
                cx.notify();
            });
    });
    root.terminal_tools_runtime.install_task(&request, task);
}

pub(super) struct BroadcastStartValidation {
    pub(super) checks: Vec<BroadcastTargetCheck>,
    pub(super) bindings: Vec<UiSessionBinding>,
    pub(super) binding_failures: Vec<SessionId>,
}

pub(super) async fn validate_broadcast_start(
    sessions: &dyn SessionService,
    bindings: Vec<UiSessionBinding>,
    is_cancelled: impl Fn() -> bool + Send + Sync,
) -> dustterm_application::AppResult<BroadcastStartValidation> {
    if is_cancelled() {
        return Err(AppError::cancelled("Starting the broadcast was cancelled"));
    }
    let session_ids = bindings
        .iter()
        .map(|binding| binding.session_id.clone())
        .collect::<Vec<_>>();
    let checks = validate_broadcast_targets(sessions, &session_ids).await?;
    let mut binding_failures = Vec::new();
    for (binding, check) in bindings.iter().zip(&checks) {
        if check.availability != BroadcastTargetAvailability::Ready {
            continue;
        }
        if is_cancelled() {
            return Err(AppError::cancelled("Starting the broadcast was cancelled"));
        }
        let context = sessions
            .terminal_command_context(binding.session_id.clone())
            .await?;
        if !ui_binding_matches_context(binding, &context) {
            binding_failures.push(binding.session_id.clone());
        }
    }
    Ok(BroadcastStartValidation {
        checks,
        bindings,
        binding_failures,
    })
}

pub(super) fn capture_broadcast_bindings(
    root: &RootView,
    session_ids: &[SessionId],
) -> Result<Vec<UiSessionBinding>, Vec<SessionId>> {
    let mut bindings = Vec::with_capacity(session_ids.len());
    let mut unavailable = Vec::new();
    for session_id in session_ids {
        match root.pane_input_handlers.get(session_id) {
            Some(registration)
                if registration.binding.session_id == *session_id
                    && is_ui_owned_binding(&registration.binding) =>
            {
                bindings.push(registration.binding.clone());
            }
            _ => unavailable.push(session_id.clone()),
        }
    }
    if unavailable.is_empty() {
        Ok(bindings)
    } else {
        Err(unavailable)
    }
}

pub(super) fn stale_registered_broadcast_targets(
    root: &RootView,
    bindings: &[UiSessionBinding],
) -> Vec<SessionId> {
    bindings
        .iter()
        .filter(|binding| {
            !root
                .pane_input_handlers
                .get(&binding.session_id)
                .is_some_and(|registration| {
                    broadcast_binding_is_current(binding, Some(&registration.binding))
                })
        })
        .map(|binding| binding.session_id.clone())
        .collect()
}

fn broadcast_binding_is_current(
    expected: &UiSessionBinding,
    registered: Option<&UiSessionBinding>,
) -> bool {
    is_ui_owned_binding(expected) && registered == Some(expected)
}

fn is_ui_owned_binding(binding: &UiSessionBinding) -> bool {
    matches!(&binding.owner, SessionOwner::Ui { .. })
}

fn ui_binding_matches_context(
    expected: &UiSessionBinding,
    context: &TerminalCommandContext,
) -> bool {
    is_ui_owned_binding(expected)
        && context.session_id == expected.session_id
        && context.owner == expected.owner
        && context.session_generation == expected.session_generation
}

fn broadcast_binding_failure_message(session_ids: &[SessionId]) -> String {
    let targets = session_ids
        .iter()
        .map(|session_id| session_id.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    crate::locale::text(
        format!("Broadcast was not started because these targets exited, reconnected, or are no longer bound to a UI pane: {targets}. Select them again."),
    )
    .to_string()
}

fn stop_broadcast(
    root: &mut RootView,
    source: Entity<TerminalToolsView>,
    cx: &mut Context<RootView>,
) {
    let Some(owner) = source_owner(root, &source, cx) else {
        return;
    };
    root.terminal_tools_runtime
        .cancel(&owner, TerminalToolsRequestKind::Broadcast);
    let dropped = root.stop_broadcast();
    let message = broadcast_stop_summary(dropped.broadcast_events);
    let tools = source;
    tools.update(cx, |tools, cx| {
        tools.set_broadcast_active(false, cx);
        tools.set_broadcast_pending(false, cx);
    });
    root.status = Some(message.into());
    cx.notify();
}

fn cancel_broadcast_draft(
    root: &mut RootView,
    source: Entity<TerminalToolsView>,
    cx: &mut Context<RootView>,
) {
    let Some(owner) = source_owner(root, &source, cx) else {
        return;
    };
    if root.broadcast_session_ids.is_some() {
        let message = crate::locale::text("Broadcast input is active. Stop it before cancelling.")
            .to_string();
        let tools = source.clone();
        tools.update(cx, |tools, cx| {
            tools.set_broadcast_error(message.clone(), cx)
        });
        root.status = Some(message.into());
    } else {
        root.terminal_tools_runtime
            .cancel(&owner, TerminalToolsRequestKind::Broadcast);
        let dropped = root.stop_broadcast();
        let tools = source;
        tools.update(cx, |tools, cx| {
            tools.set_broadcast_active(false, cx);
            tools.set_broadcast_pending(false, cx);
        });
        root.status = Some(broadcast_stop_summary(dropped.broadcast_events).into());
    }
    cx.notify();
}

fn broadcast_stop_summary(cancelled_events: usize) -> String {
    if cancelled_events == 0 {
        crate::locale::text("Broadcast input has stopped; no queued events needed cancellation.")
            .to_string()
    } else {
        crate::locale::text(format!(
            "Broadcast input has stopped; cancelled {cancelled_events} queued events."
        ))
        .to_string()
    }
}

fn broadcast_target_failure_message(checks: &[BroadcastTargetCheck]) -> String {
    let failures = checks
        .iter()
        .filter_map(|check| {
            let reason = match check.availability {
                BroadcastTargetAvailability::Ready => return None,
                BroadcastTargetAvailability::Missing => {
                    crate::locale::text("session no longer exists").to_string()
                }
                BroadcastTargetAvailability::NotRunning(lifecycle) => {
                    let lifecycle_en = match lifecycle {
                        SessionLifecycle::Starting => "starting",
                        SessionLifecycle::Running => "running",
                        SessionLifecycle::Closing => "closing",
                        SessionLifecycle::Exited => "exited",
                        SessionLifecycle::Closed => "closed",
                        SessionLifecycle::Failed => "failed",
                    };
                    crate::locale::text(format!("session state: {lifecycle_en}")).to_string()
                }
            };
            Some(format!("{}: {reason}", check.session_id.as_str()))
        })
        .collect::<Vec<_>>();
    let prefix = crate::locale::text("Broadcast was not started. These targets are unavailable:");
    format!("{}\n{}", prefix, failures.join("\n"))
}

#[derive(Clone, Copy)]
pub(super) enum LogAction {
    Start(SessionLogFormat),
    Stop,
    Refresh,
}

struct LogActionResult {
    state: Option<SessionLogState>,
    error: Option<String>,
}

pub(super) fn run_log_action(
    root: &mut RootView,
    source: Entity<TerminalToolsView>,
    session_id: SessionId,
    action: LogAction,
    cx: &mut Context<RootView>,
) {
    let Some(owner) = resolve_owner(root, &source, &session_id, cx) else {
        return;
    };
    let Some(logs) = root.services.session_logs.clone() else {
        let message =
            crate::locale::text("Terminal logging is unavailable in this build.").to_string();
        let tools = source;
        tools.update(cx, |tools, cx| {
            tools.set_log_pending(&session_id, false, cx);
            tools.set_log_error(&session_id, message.clone(), cx);
        });
        root.status = Some(message.into());
        cx.notify();
        return;
    };

    let (request_kind, policy) = match action {
        LogAction::Start(_) | LogAction::Stop => (
            TerminalToolsRequestKind::LogMutation,
            TerminalToolsRequestPolicy::RejectWhileRunning,
        ),
        LogAction::Refresh => (
            TerminalToolsRequestKind::LogRead,
            TerminalToolsRequestPolicy::ReplaceCancellable,
        ),
    };
    if request_kind == TerminalToolsRequestKind::LogMutation {
        root.terminal_tools_runtime
            .cancel(&owner, TerminalToolsRequestKind::LogRead);
    } else if root
        .terminal_tools_runtime
        .is_running(&owner, TerminalToolsRequestKind::LogMutation)
    {
        let message =
            crate::locale::text("Log state is changing. Refresh after the operation completes.")
                .to_string();
        source.update(cx, |tools, cx| {
            tools.set_log_pending(&session_id, false, cx);
            tools.set_log_error(&session_id, message.clone(), cx);
        });
        root.status = Some(message.into());
        cx.notify();
        return;
    }
    let Some(request) = root
        .terminal_tools_runtime
        .begin(owner, request_kind, None, policy)
    else {
        let message =
            crate::locale::text("A log operation is still running. Check its status shortly.")
                .to_string();
        source.update(cx, |tools, cx| {
            tools.set_log_pending(&session_id, false, cx);
            tools.set_log_error(&session_id, message.clone(), cx);
        });
        root.status = Some(message.into());
        cx.notify();
        return;
    };

    let tools = source;
    tools.update(cx, |tools, cx| tools.set_log_pending(&session_id, true, cx));
    cx.notify();
    let sessions = root.services.sessions.clone();
    let executor = root.services.executor.clone();
    let request_session_id = session_id.clone();
    let recording_title = root
        .workspace_runtime
        .pane_for_session(&session_id)
        .cloned()
        .map(|pane_id| root.workspace_pane_title(&pane_id, cx).to_string())
        .filter(|title| !title.trim().is_empty());
    let expected_binding = root.terminal_view_bindings.get(&session_id).cloned();
    let callback_binding = expected_binding.clone();

    let callback_request = request.clone();
    let task = cx.spawn(async move |this, cx| {
        let result = executor
            .run(move |cancellation| async move {
                if matches!(action, LogAction::Start(_) | LogAction::Stop)
                    && let Some(binding) = expected_binding.as_ref()
                {
                    let context = sessions
                        .terminal_command_context(request_session_id.clone())
                        .await?;
                    if context.session_id != binding.session_id
                        || context.owner != binding.owner
                        || context.session_generation != binding.session_generation
                    {
                        return Err(AppError::conflict("The terminal reconnected; run the recording action again"));
                    }
                }
                let operation_result = match action {
                    LogAction::Start(format) => {
                        let session =
                            find_running_session(sessions.as_ref(), &request_session_id).await?;
                        let (shell, cwd) = session_log_metadata(&session);
                        logs.start(
                            cancellation.clone(),
                            SessionLogStartRequest {
                                session_id: request_session_id.clone(),
                                title: recording_title,
                                shell,
                                cwd,
                                format,
                                initial_size: Some(session.size),
                            },
                        )
                        .await
                    }
                    LogAction::Stop => {
                        logs.stop(cancellation.clone(), request_session_id.clone())
                            .await
                    }
                    LogAction::Refresh => {
                        logs.state(cancellation.clone(), request_session_id.clone())
                            .await
                    }
                };

                match operation_result {
                    Ok(state) => Ok(LogActionResult {
                        state: Some(state),
                        error: None,
                    }),
                    Err(error) => {
                        let message = crate::locale::static_text(error.public_message()).to_owned();
                        let state = if matches!(action, LogAction::Start(_) | LogAction::Stop)
                            && !cancellation.is_cancelled()
                        {
                            logs.state(cancellation, request_session_id).await.ok()
                        } else {
                            None
                        };
                        Ok(LogActionResult {
                            state,
                            error: Some(message),
                        })
                    }
                }
            })
            .await;

        let _ = this.update(cx, |root, cx| {
            if !root.terminal_tools_runtime.is_current(&callback_request) {
                return;
            }
            root.terminal_tools_runtime.finish(&callback_request);
            if !owner_is_current(root, &callback_request.owner, cx)
                || callback_binding.as_ref().is_some_and(|binding| {
                    root.terminal_view_bindings.get(&session_id) != Some(binding)
                })
            {
                return;
            }
            let mut should_refresh_recordings = false;
            tools.update(cx, |tools, cx| match result {
                Ok(outcome) => {
                    if let Some(state) = outcome.state {
                        if outcome.error.is_none() {
                            match action {
                                LogAction::Start(format) if state.active => {
                                    let ext = match format {
                                        SessionLogFormat::PlainText => ".log",
                                        SessionLogFormat::AsciicastV2 => ".cast",
                                    };
                                    root.status = Some(crate::locale::text(
                                        format!("Recording started ({ext}). Click the red indicator in the header to stop."),
                                    ));
                                    should_refresh_recordings = true;
                                }
                                LogAction::Stop if !state.active => {
                                    let file_label = state
                                        .path
                                        .as_deref()
                                        .and_then(|path| std::path::Path::new(path).file_name())
                                        .and_then(|name| name.to_str())
                                        .unwrap_or("session.log");
                                    let size_label = crate::features::commands::format_byte_size_label(
                                        state.bytes_written,
                                    );
                                    root.status = Some(crate::locale::text(
                                        format!("Recording saved: {file_label} ({size_label})"),
                                    ));
                                    should_refresh_recordings = true;
                                }
                                _ => {}
                            }
                        }
                        tools.set_log_state(&session_id, state, cx);
                    } else {
                        tools.set_log_pending(&session_id, false, cx);
                    }
                    if let Some(message) = outcome.error {
                        tools.set_log_error(&session_id, message.clone(), cx);
                        root.status = Some(message.into());
                    }
                }
                Err(error) => {
                    let message = crate::locale::static_text(error.public_message()).to_owned();
                    tools.set_log_pending(&session_id, false, cx);
                    tools.set_log_error(&session_id, message.clone(), cx);
                    root.status = Some(message.into());
                }
            });
            if should_refresh_recordings {
                root.refresh_recordings_panel(cx);
            }
            cx.notify();
        });
    });
    root.terminal_tools_runtime.install_task(&request, task);
}

fn source_owner(
    root: &RootView,
    source: &Entity<TerminalToolsView>,
    cx: &Context<RootView>,
) -> Option<TerminalToolsOwner> {
    let session_id = source.read(cx).session_id()?.clone();
    resolve_owner(root, source, &session_id, cx)
}

async fn find_running_session(
    sessions: &dyn SessionService,
    session_id: &SessionId,
) -> dustterm_application::AppResult<SessionInfo> {
    let session = sessions
        .list(SessionFilter::default())
        .await?
        .into_iter()
        .find(|session| &session.session_id == session_id)
        .ok_or_else(|| AppError::not_found("The terminal session does not exist"))?;
    if session.lifecycle != SessionLifecycle::Running {
        return Err(AppError::conflict("The terminal session is not running; the log cannot be started"));
    }
    Ok(session)
}

fn session_log_metadata(session: &SessionInfo) -> (String, Option<String>) {
    match &session.target {
        SessionTarget::Local(LocalSessionTarget {
            program,
            working_directory,
            ..
        }) => (
            program.to_string_lossy().into_owned(),
            working_directory
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
        ),
        SessionTarget::Ssh(SshSessionTarget {
            working_directory, ..
        }) => (
            "ssh".to_owned(),
            working_directory
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
        ),
        SessionTarget::Telnet(TelnetSessionTarget { .. }) => ("telnet".to_owned(), None),
        SessionTarget::Serial(SerialSessionTarget { .. }) => ("serial".to_owned(), None),
        SessionTarget::Container(ContainerSessionTarget { .. }) => ("container".to_owned(), None),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/terminal_tool_actions.rs"]
mod tests;
