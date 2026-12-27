//! Events from the server tools to the workspace.

use std::{collections::HashMap, ffi::OsStr, time::Duration};

use gpui_kit::{Context, Entity, Window};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_application::workspace::{
    WorkspaceContainerRuntime, WorkspaceLocalMachineScope, WorkspaceMachineStatus,
    WorkspacePaneMode, WorkspaceSessionPane, WorkspaceTargetRef, WorkspaceTmuxBinding,
};
use dustterm_domain::{
    connections::RemoteShellDialect,
    files::{ContainerRuntime, FileEndpoint, FilePathError, RemotePath},
    identity::{PaneId, SessionId},
    operations::{ContainerTarget, TmuxSession, TmuxTarget},
    sessions::{SessionOwner, SessionTarget, TerminalSize},
};
use dustterm_terminal::input::TerminalKeyEvent;

use super::{
    CenterPanel, InputModifiers, KeyPhase, RootConfirmationOwner, RootView, SessionCommand,
    TerminalInputEvent, TerminalKey, UiInputProjection, UiTerminalInputRequest,
    WorkspaceTerminalOpenKind, workspace_runtime::RuntimePanePhase,
};
use crate::features::operations::{
    ContainerPanelContext, OperationsEvent, OperationsView, TmuxAttachTarget,
    TmuxAttachTerminalBinding, TmuxQuickrefKind, TmuxQuickrefTerminalBinding,
};

const TMUX_POST_ACTION_REFRESH_DELAY: Duration = Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RuntimeTmuxAttachment {
    pub(super) session_id: SessionId,
    pub(super) session_generation: u64,
    pub(super) observed_tmux_snapshot_generation: u64,
    pub(super) binding: WorkspaceTmuxBinding,
}

struct TmuxQuickrefRequest<'a> {
    pane_id: &'a dustterm_domain::identity::PaneId,
    binding: &'a UiSessionBinding,
    target: &'a TmuxTarget,
    session_id: &'a str,
    text: &'a str,
    kind: TmuxQuickrefKind,
}

struct WorkspaceTerminalIntent {
    pane: WorkspaceSessionPane,
    title: String,
    kind: WorkspaceTerminalOpenKind,
    transient: bool,
}

pub(super) fn handle_operations_event(
    root: &mut RootView,
    event: &OperationsEvent,
    operations_view: &Entity<crate::features::operations::OperationsView>,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    match event {
        OperationsEvent::RootConfirmationChanged => {}
        OperationsEvent::ForwardError { message } => {
            if operations_view.read(cx).is_forward_form_open()
                && (root.root_confirmation_owner != Some(RootConfirmationOwner::Operations)
                    || !root
                        .root_confirmation_operations_view
                        .as_ref()
                        .is_some_and(|owner| owner.entity_id() == operations_view.entity_id()))
            {
                return;
            }
            root.status = Some(message.clone().into());
            cx.notify();
        }
        OperationsEvent::ContainerRefreshRequested { context, runtime } => {
            if container_context_is_current(root, operations_view, Some(context), true, cx) {
                operations_view.update(cx, |view, cx| {
                    view.submit_container_refresh_for_context(context, *runtime, cx);
                });
            }
        }
        OperationsEvent::ContainerMutationRequested { context, request } => {
            if container_context_is_current(root, operations_view, Some(context), true, cx) {
                operations_view.update(cx, |view, cx| {
                    view.submit_container_mutation_for_context(context, request.clone(), cx);
                });
            }
        }
        OperationsEvent::ComposeMutationRequested {
            context,
            target,
            action,
        } => {
            if container_context_is_current(root, operations_view, Some(context), true, cx) {
                operations_view.update(cx, |view, cx| {
                    view.submit_compose_mutation_for_context(context, target.clone(), *action, cx);
                });
            }
        }
        OperationsEvent::ContainerReadRequested {
            context,
            target,
            kind,
        } => {
            if container_context_is_current(root, operations_view, Some(context), false, cx) {
                operations_view.update(cx, |view, cx| {
                    view.submit_container_read_for_context(context, target.clone(), *kind, cx);
                });
            }
        }
        OperationsEvent::OpenContainerFilesRequested {
            target,
            path,
            container_panel_context,
        } => {
            if container_context_is_current(
                root,
                operations_view,
                container_panel_context.as_ref(),
                true,
                cx,
            ) {
                open_container_files(root, target, path, window, cx);
            }
        }
        OperationsEvent::OpenComposeConfigRequested {
            endpoint,
            selection_name,
            root_path,
            container_panel_context,
        } => {
            if container_context_is_current(
                root,
                operations_view,
                container_panel_context.as_ref(),
                true,
                cx,
            ) {
                open_compose_config(
                    root,
                    endpoint.clone(),
                    selection_name,
                    root_path.as_deref(),
                    window,
                    cx,
                );
            }
        }
        OperationsEvent::ComposeYamlPreviewRequested {
            context,
            request_id,
            endpoint,
        } => {
            if container_context_is_current(root, operations_view, context.as_ref(), true, cx) {
                read_compose_yaml_preview(
                    root,
                    operations_view,
                    *request_id,
                    endpoint.clone(),
                    window,
                    cx,
                );
            }
        }
        OperationsEvent::SendTmuxQuickrefRequested {
            pane_id,
            binding,
            target,
            session_id,
            text,
            kind,
        } => send_tmux_quickref(
            root,
            TmuxQuickrefRequest {
                pane_id,
                binding,
                target,
                session_id,
                text,
                kind: *kind,
            },
            operations_view,
            cx,
        ),
        OperationsEvent::ContainerExecRequested {
            target,
            command,
            container_panel_context,
        } => {
            if container_context_is_current(
                root,
                operations_view,
                container_panel_context.as_ref(),
                true,
                cx,
            ) {
                open_operation_terminal(root, container_exec_intent(target, command), window, cx);
            }
        }
        OperationsEvent::ContainerLogsRequested {
            container_panel_context,
            target,
            name,
        } => {
            if container_context_is_current(
                root,
                operations_view,
                container_panel_context.as_ref(),
                true,
                cx,
            ) {
                open_operation_terminal(root, container_logs_intent(target, name), window, cx);
            }
        }
        OperationsEvent::ContainerPinRequested {
            context,
            target,
            container,
        } => {
            if container_context_is_current(root, operations_view, context.as_ref(), true, cx) {
                super::connections::pin_container_from_operations(
                    root,
                    context.as_ref(),
                    target,
                    container,
                    cx,
                );
            }
        }
        OperationsEvent::TmuxAttachRequested {
            target,
            session_id,
            session_name,
            terminal,
        } => {
            if let Some(binding) = attach_tmux_in_current_terminal(
                root,
                target,
                session_id,
                session_name,
                terminal.as_ref(),
                operations_view,
                cx,
            ) && let SessionOwner::Ui { tab_id, pane_id } = &binding.owner
            {
                root.request_workspace_pane_focus(tab_id.clone(), pane_id.clone(), window, cx);
            }
        }
        OperationsEvent::TmuxDetachCurrentRequested { target, terminal } => {
            detach_tmux_in_current_terminal(root, target, terminal, operations_view, window, cx);
        }
        OperationsEvent::TmuxSnapshotUpdated {
            target,
            snapshot_generation,
            sessions,
        } => {
            reconcile_runtime_tmux_attachments(root, target, *snapshot_generation, sessions, cx);
        }
    }
}

fn container_context_is_current(
    root: &mut RootView,
    operations_view: &Entity<OperationsView>,
    expected: Option<&ContainerPanelContext>,
    require_host: bool,
    cx: &mut Context<RootView>,
) -> bool {
    let source_view = operations_view.read(cx);
    let source = source_view.container_panel_context().cloned();
    let active = source_view.container_panel_is_active();
    if source.is_none() && expected.is_none() {
        return true;
    }
    let fresh = root.current_container_panel_context();
    let allowed =
        active && container_context_allows_request(source.as_ref(), expected, &fresh, require_host);
    operations_view.update(cx, |view, cx| {
        view.set_container_panel_context(fresh, cx);
    });
    if !allowed {
        root.status = Some(crate::locale::text(
            "The current terminal target changed or cannot perform this action. Retry on the current target.",
        ));
        cx.notify();
    }
    allowed
}

fn container_context_allows_request(
    source: Option<&ContainerPanelContext>,
    expected: Option<&ContainerPanelContext>,
    fresh: &ContainerPanelContext,
    require_host: bool,
) -> bool {
    expected.is_some_and(|expected| {
        source == Some(expected)
            && expected == fresh
            && matches!(
                fresh,
                ContainerPanelContext::Host { .. }
                    | ContainerPanelContext::WorkspaceHost { .. }
                    | ContainerPanelContext::ContainerInfo { .. }
            )
            && (!require_host
                || matches!(
                    fresh,
                    ContainerPanelContext::Host { .. }
                        | ContainerPanelContext::WorkspaceHost { .. }
                ))
    })
}

fn read_compose_yaml_preview(
    root: &RootView,
    source: &Entity<OperationsView>,
    request_id: u64,
    endpoint: FileEndpoint,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let failure = if !is_host_file_endpoint(&endpoint) {
        Some(crate::locale::text(
            "Compose configuration must come from a local or SSH host file.",
        ))
    } else {
        match (source.read(cx).container_panel_context(), &endpoint) {
            (
                Some(ContainerPanelContext::Host { host_id: None, .. }),
                FileEndpoint::Local { .. },
            )
            | (None, _) => None,
            (
                Some(ContainerPanelContext::Host {
                    host_id: Some(expected),
                    ..
                }),
                FileEndpoint::Remote { host_id, .. },
            ) if expected == host_id => None,
            (
                Some(ContainerPanelContext::WorkspaceHost {
                    host_id: expected, ..
                }),
                FileEndpoint::Remote { host_id, .. },
            ) if expected == host_id => None,
            _ => Some(crate::locale::text(
                "The Compose configuration target changed. Select the project again.",
            )),
        }
    };
    if let Some(message) = failure {
        source.update(cx, |view, cx| {
            view.report_compose_yaml_preview(
                request_id,
                endpoint,
                Err(message.to_string()),
                window,
                cx,
            );
        });
        return;
    }
    let Some(files) = root.services.files.clone() else {
        source.update(cx, |view, cx| {
            view.report_compose_yaml_preview(
                request_id,
                endpoint,
                Err(
                    crate::locale::text("The file and transfer service is unavailable.")
                        .to_string(),
                ),
                window,
                cx,
            );
        });
        return;
    };
    let executor = root.services.executor.clone();
    let source = source.downgrade();
    let window_handle = window.window_handle();
    let read_endpoint = endpoint.clone();
    cx.spawn(async move |_, cx| {
        let result = executor
            .run(move |cancellation| async move {
                files
                    .preview_file(
                        cancellation,
                        read_endpoint,
                        crate::features::operations::COMPOSE_YAML_PREVIEW_MAX_BYTES,
                    )
                    .await
            })
            .await
            .map_err(|error| crate::locale::static_text(error.public_message()).to_owned());
        let _ = window_handle.update(cx, |_, window, app| {
            let _ = source.update(app, |view, cx| {
                view.report_compose_yaml_preview(request_id, endpoint, result, window, cx)
            });
        });
    })
    .detach();
}

fn open_compose_config(
    root: &mut RootView,
    endpoint: FileEndpoint,
    selection_name: &str,
    configured_root_path: Option<&str>,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    if !is_host_file_endpoint(&endpoint) {
        root.status = Some(crate::locale::text(
            "Compose configuration must come from a local or SSH host file.",
        ));
        cx.notify();
        return;
    }
    let Some(_editor) = root.file_editor_workspace.clone() else {
        root.status = Some(crate::locale::text(
            "The file editor service is unavailable.",
        ));
        cx.notify();
        return;
    };
    let (target, path, machine_id, root_path) = match &endpoint {
        FileEndpoint::Remote { host_id, path } => (
            WorkspaceTargetRef::Ssh {
                host_id: host_id.clone(),
            },
            path.to_string(),
            host_id.as_str().to_owned(),
            path.parent().map(|parent| parent.to_string()),
        ),
        FileEndpoint::Local { path } => (
            WorkspaceTargetRef::Local { profile_id: None },
            path.to_string_lossy().into_owned(),
            "local".to_owned(),
            path.parent()
                .map(|parent| parent.to_string_lossy().into_owned()),
        ),
        FileEndpoint::Container { .. } => return,
    };
    let root_path = configured_root_path.map(str::to_owned).or(root_path);
    use dustterm_application::workspace::{
        WorkspaceFileAccess, WorkspaceFileSource, WorkspaceSessionTab,
    };
    let id = dustterm_domain::identity::TabId::new();
    let tab = WorkspaceSessionTab::WorkspaceFile {
        id: id.clone(),
        tab_group_id: None,
        title: selection_name.to_owned(),
        machine_id,
        target,
        path,
        root_path,
        access: WorkspaceFileAccess::Readonly,
        source: WorkspaceFileSource::ComposeYaml,
    };
    match root.open_host_document_descriptor(tab, endpoint, None, false, cx) {
        Ok(owner) => {
            root.refresh_workspace_views(cx);
            root.activate_workspace_tab(&owner, window, cx);
            root.persist_workspace_snapshot(cx);
        }
        Err(error) => {
            root.status = Some(crate::locale::static_text(error.public_message()).into());
            cx.notify();
        }
    }
}

fn is_host_file_endpoint(endpoint: &FileEndpoint) -> bool {
    matches!(
        endpoint,
        FileEndpoint::Local { .. } | FileEndpoint::Remote { .. }
    )
}

fn report_tmux_rejection(
    root: &mut RootView,
    operations_view: &Entity<OperationsView>,
    target: &TmuxTarget,
    message: gpui_kit::SharedString,
    cx: &mut Context<RootView>,
) {
    let feedback = message.to_string();
    root.status = Some(message);
    operations_view.update(cx, |view, view_cx| {
        view.report_tmux_action_rejected(target, feedback, view_cx);
    });
    cx.notify();
}

fn send_tmux_quickref(
    root: &mut RootView,
    request: TmuxQuickrefRequest<'_>,
    operations_view: &Entity<OperationsView>,
    cx: &mut Context<RootView>,
) {
    let TmuxQuickrefRequest {
        pane_id,
        binding,
        target,
        session_id,
        text,
        kind,
    } = request;
    if !tmux_quickref_is_current(root, pane_id, binding, target, session_id) {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text(
                "The tmux terminal target changed; nothing was sent. Select it again.",
            ),
            cx,
        );
        return;
    }
    if target.validate().is_err() || !valid_quickref_text(text, kind) {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text("The tmux quickref payload is invalid and was not sent."),
            cx,
        );
        return;
    }

    let first_event = match kind {
        TmuxQuickrefKind::Command => TerminalInputEvent::Paste(text.to_owned()),
        TmuxQuickrefKind::Shortcut => TerminalInputEvent::Key(TerminalKeyEvent {
            key: TerminalKey::Character('b'),
            phase: KeyPhase::Press,
            modifiers: InputModifiers {
                control: true,
                ..InputModifiers::default()
            },
        }),
    };
    if !enqueue_tmux_event(root, binding, first_event, cx) {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text(
                "The terminal input queue rejected this quickref; nothing was sent.",
            ),
            cx,
        );
        return;
    }

    match kind {
        TmuxQuickrefKind::Command => {
            if !enqueue_tmux_event(
                root,
                binding,
                TerminalInputEvent::Key(TerminalKeyEvent {
                    key: TerminalKey::Enter,
                    phase: KeyPhase::Press,
                    modifiers: InputModifiers::default(),
                }),
                cx,
            ) {
                report_tmux_rejection(
                    root,
                    operations_view,
                    target,
                    crate::locale::text(
                        "The command was pasted, but Enter could not be queued. Check the terminal before continuing.",
                    ),
                    cx,
                );
            }
        }
        TmuxQuickrefKind::Shortcut => {
            let Some(key) = text.chars().nth(1) else {
                return;
            };
            if !enqueue_tmux_event(root, binding, tmux_shortcut_key_event(key), cx) {
                report_tmux_rejection(
                    root,
                    operations_view,
                    target,
                    crate::locale::text(
                        "The tmux prefix was sent, but the following key could not be queued.",
                    ),
                    cx,
                );
            } else if key == 'd' {
                if root.runtime_tmux_attachments.remove(pane_id).is_some() {
                    root.refresh_operations_panel_targets(cx);
                }
                schedule_tmux_panel_refresh(operations_view, cx);
                cx.notify();
            }
        }
    }
}

fn tmux_shortcut_key_event(key: char) -> TerminalInputEvent {
    TerminalInputEvent::KeyWithText {
        event: TerminalKeyEvent {
            key: TerminalKey::Character(key),
            phase: KeyPhase::Press,
            modifiers: InputModifiers::default(),
        },
        text: key.to_string(),
        alternates: Default::default(),
    }
}

fn enqueue_tmux_event(
    root: &mut RootView,
    binding: &UiSessionBinding,
    event: TerminalInputEvent,
    cx: &mut Context<RootView>,
) -> bool {
    root.enqueue_session_command(
        SessionCommand::UiInput(Box::new(super::session_queue::UiInputWork::new(
            UiTerminalInputRequest {
                binding: binding.clone(),
                expected_context: None,
                projection: UiInputProjection::Invalidates,
                event,
            },
            None,
        ))),
        cx,
    )
}

fn tmux_quickref_is_current(
    root: &RootView,
    pane_id: &dustterm_domain::identity::PaneId,
    binding: &UiSessionBinding,
    target: &TmuxTarget,
    _session_id: &str,
) -> bool {
    if root.center_panel != CenterPanel::Terminal {
        return false;
    }
    let Some(controller) = root.workspace_controller.as_ref() else {
        return false;
    };
    let snapshot = controller.snapshot();
    let Some(tab_id) = snapshot.active_tab_id.as_ref() else {
        return false;
    };
    if snapshot.focused_pane_id.as_ref() != Some(pane_id)
        || !snapshot.terminal_tabs.iter().any(|tab| {
            tab.id() == tab_id
                && tab
                    .terminal_layout()
                    .is_some_and(|layout| layout.contains_pane(pane_id))
        })
    {
        return false;
    }
    let Some(pane) = root.workspace_runtime.pane(pane_id) else {
        return false;
    };
    let expected_owner = SessionOwner::Ui {
        tab_id: tab_id.clone(),
        pane_id: pane_id.clone(),
    };
    let Some(session) = pane.session_id.as_ref() else {
        return false;
    };
    let Some(registration) = root.pane_input_handlers.get(session) else {
        return false;
    };
    let target_is_same_transport = matches!(
        (pane.target.as_ref(), pane.persisted.target.as_ref()),
        (Some(SessionTarget::Ssh(actual)), Some(WorkspaceTargetRef::Ssh { host_id }))
            if &actual.host_id == host_id
    ) || matches!(
        (pane.target.as_ref(), pane.persisted.target.as_ref()),
        (
            Some(SessionTarget::Local(_)),
            Some(WorkspaceTargetRef::Local { .. })
        )
    );
    pane.tab_id == *tab_id
        && pane.phase == RuntimePanePhase::Ready
        && session == &binding.session_id
        && binding.owner == expected_owner
        && registration.binding == *binding
        && target_is_same_transport
        && focused_tmux_attach_binding(root)
            .is_some_and(|terminal| terminal.target.matches_tmux_target(target))
}

fn tmux_binding_matches_request(
    binding: &WorkspaceTmuxBinding,
    target: &TmuxTarget,
    session_id: &str,
) -> bool {
    target.validate().is_ok()
        && binding.session_id == session_id
        && tmux_binding_target_ref(target).as_deref() == Some(binding.target_ref.as_str())
        && binding.socket_name == target.socket_name
        && binding.socket_path == target.socket_path
}

fn valid_quickref_text(text: &str, kind: TmuxQuickrefKind) -> bool {
    match kind {
        TmuxQuickrefKind::Command => {
            !text.is_empty()
                && text.len() <= 2_048
                && !text.chars().any(char::is_control)
                && !text
                    .chars()
                    .any(|character| matches!(character, '\r' | '\n'))
        }
        TmuxQuickrefKind::Shortcut => {
            let mut chars = text.chars();
            chars.next() == Some('\u{2}')
                && chars.next().is_some_and(|key| key.is_ascii_graphic())
                && chars.next().is_none()
        }
    }
}

pub(super) fn focused_tmux_quickref_binding(
    root: &RootView,
) -> Option<TmuxQuickrefTerminalBinding> {
    if root.center_panel != CenterPanel::Terminal {
        return None;
    }
    let snapshot = root.workspace_controller.as_ref()?.snapshot();
    let tab_id = snapshot.active_tab_id.as_ref()?;
    let pane_id = snapshot.focused_pane_id.as_ref()?;
    if !snapshot.terminal_tabs.iter().any(|tab| {
        tab.id() == tab_id
            && tab
                .terminal_layout()
                .is_some_and(|layout| layout.contains_pane(pane_id))
    }) {
        return None;
    }
    let pane = root.workspace_runtime.pane(pane_id)?;
    if pane.tab_id != *tab_id
        || pane.phase != RuntimePanePhase::Ready
        || !matches!(
            pane.target.as_ref(),
            Some(SessionTarget::Ssh(_) | SessionTarget::Local(_))
        )
    {
        return None;
    }
    let session_id = pane.session_id.as_ref()?;
    let binding = root.pane_input_handlers.get(session_id)?.binding.clone();
    if binding.session_id != *session_id
        || binding.owner
            != (SessionOwner::Ui {
                tab_id: tab_id.clone(),
                pane_id: pane_id.clone(),
            })
    {
        return None;
    }
    Some(TmuxQuickrefTerminalBinding {
        pane_id: pane_id.clone(),
        binding,
    })
}

fn active_tmux_binding_for_terminal<'a>(
    root: &'a RootView,
    terminal: &TmuxAttachTerminalBinding,
) -> Option<&'a WorkspaceTmuxBinding> {
    let pane = root.workspace_runtime.pane(&terminal.pane_id)?;
    if let Some(persisted) = pane.persisted.tmux_binding.as_ref() {
        return Some(persisted);
    }
    root.runtime_tmux_attachments
        .get(&terminal.pane_id)
        .filter(|entry| {
            entry.session_id == terminal.binding.session_id
                && entry.session_generation == terminal.binding.session_generation
        })
        .map(|entry| &entry.binding)
}

pub(super) fn focused_tmux_current_session_id(root: &RootView) -> Option<String> {
    let terminal = focused_tmux_attach_binding(root)?;
    let binding = active_tmux_binding_for_terminal(root, &terminal)?;
    tmux_binding_matches_request(
        binding,
        &terminal.target.to_tmux_target(),
        &binding.session_id,
    )
    .then(|| binding.session_id.clone())
}

pub(super) fn focused_tmux_current_session_name(root: &RootView) -> Option<String> {
    let terminal = focused_tmux_attach_binding(root)?;
    let binding = active_tmux_binding_for_terminal(root, &terminal)?;
    let name = binding.session_name.trim();
    (tmux_binding_matches_request(
        binding,
        &terminal.target.to_tmux_target(),
        &binding.session_id,
    ) && !name.is_empty())
    .then(|| binding.session_name.clone())
}

/// Project only the focused, Ready host-local or SSH pane; typed target and owner prevent cross-pane fallback.
pub(super) fn focused_tmux_attach_binding(root: &RootView) -> Option<TmuxAttachTerminalBinding> {
    if root.center_panel != CenterPanel::Terminal {
        return None;
    }
    let snapshot = root.workspace_controller.as_ref()?.snapshot();
    let tab_id = snapshot.active_tab_id.as_ref()?;
    let pane_id = snapshot.focused_pane_id.as_ref()?;
    if !snapshot.terminal_tabs.iter().any(|tab| {
        tab.id() == tab_id
            && tab
                .terminal_layout()
                .is_some_and(|layout| layout.contains_pane(pane_id))
    }) {
        return None;
    }
    let pane = root.workspace_runtime.pane(pane_id)?;
    let target = match (pane.target.as_ref()?, pane.persisted.target.as_ref()?) {
        (SessionTarget::Ssh(actual), WorkspaceTargetRef::Ssh { host_id })
            if &actual.host_id == host_id
                && pane
                    .persisted
                    .remote_host_id
                    .as_ref()
                    .is_none_or(|persisted| persisted == host_id)
                && pane.persisted.profile_id.is_none() =>
        {
            TmuxAttachTarget::Ssh {
                host_id: actual.host_id.clone(),
            }
        }
        (SessionTarget::Local(actual), WorkspaceTargetRef::Local { profile_id })
            if pane.persisted.remote_host_id.is_none()
                && !tmux_local_shell_is_wsl(&actual.program)
                && pane.persisted.profile_id.as_ref() == profile_id.as_ref() =>
        {
            TmuxAttachTarget::Local {
                profile_id: profile_id.clone(),
            }
        }
        _ => return None,
    };
    if pane.phase != RuntimePanePhase::Ready || pane.tab_id != *tab_id {
        return None;
    }
    let session_id = pane.session_id.as_ref()?;
    let binding = root.pane_input_handlers.get(session_id)?.binding.clone();
    if binding.session_id != *session_id
        || binding.owner
            != (SessionOwner::Ui {
                tab_id: tab_id.clone(),
                pane_id: pane_id.clone(),
            })
    {
        return None;
    }
    Some(TmuxAttachTerminalBinding {
        pane_id: pane_id.clone(),
        target,
        binding,
        working_directory: pane
            .persisted
            .current_cwd
            .clone()
            .or_else(|| pane.persisted.cwd.clone()),
    })
}

fn tmux_local_shell_is_wsl(program: &OsStr) -> bool {
    let Some(program) = program.to_str() else {
        return false;
    };
    program.rsplit(['\\', '/']).next().is_some_and(|name| {
        name.eq_ignore_ascii_case("wsl.exe") || name.eq_ignore_ascii_case("wsl")
    })
}

fn container_file_endpoint(
    target: &ContainerTarget,
    path: &str,
) -> Result<FileEndpoint, FilePathError> {
    Ok(FileEndpoint::Container {
        host_id: target.host_id.clone(),
        runtime: target.runtime,
        container_id: target.container_id.clone(),
        path: RemotePath::parse(path)?,
    })
}

pub(super) fn open_container_files(
    root: &mut RootView,
    target: &ContainerTarget,
    path: &str,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    if let Some(host_id) = target.host_id.as_ref() {
        let host_available = root
            .host_navigation
            .as_ref()
            .is_some_and(|navigation| navigation.read(cx).ssh_host_group_id(host_id).is_some());
        if !host_available {
            root.status = Some(crate::locale::text(
                "The SSH host no longer exists or its protocol changed; container files cannot be opened.",
            ));
            cx.notify();
            return;
        }
    }
    let endpoint = match container_file_endpoint(target, path) {
        Ok(endpoint) => endpoint,
        Err(_) => {
            root.status = Some(crate::locale::text("Invalid container path."));
            cx.notify();
            return;
        }
    };
    let Some(files_pane) = root.files_pane.clone() else {
        root.status = Some(crate::locale::text(
            "Container file service is unavailable.",
        ));
        cx.notify();
        return;
    };

    files_pane.update(cx, |pane, cx| pane.open_endpoint(endpoint, cx));
    root.open_shared_sftp_workbench(window, cx);
}

fn container_exec_intent(target: &ContainerTarget, command: &[String]) -> WorkspaceTerminalIntent {
    let workspace_target =
        target
            .host_id
            .as_ref()
            .map(|host_id| WorkspaceTargetRef::DockerContainer {
                host_id: host_id.clone(),
                container_id: target.container_id.clone(),
                runtime: match target.runtime {
                    ContainerRuntime::Docker => WorkspaceContainerRuntime::Docker,
                    ContainerRuntime::Podman => WorkspaceContainerRuntime::Podman,
                },
                container_name: None,
                user: None,
                workdir: None,
            });
    let machine_id = target.host_id.as_ref().map_or_else(
        || "machine-local-container".to_owned(),
        |host| host.as_str().to_owned(),
    );
    let shell = command.first().cloned();
    let args = Some(command.iter().skip(1).cloned().collect());
    let pane = workspace_pane(
        machine_id,
        WorkspacePaneMode::Container,
        workspace_target,
        target.host_id.clone(),
        Some(target.container_id.clone()),
        None,
        shell,
        args,
        None,
        None,
        None,
        None,
    );
    let title = crate::locale::text(format!("Container {} exec", short_id(&target.container_id)))
        .to_string();
    WorkspaceTerminalIntent {
        pane,
        title,
        kind: WorkspaceTerminalOpenKind::ContainerExec {
            target: target.clone(),
            command: command.to_vec(),
        },
        transient: true,
    }
}

fn container_logs_intent(target: &ContainerTarget, name: &str) -> WorkspaceTerminalIntent {
    let workspace_target = target
        .host_id
        .as_ref()
        .map(|host_id| WorkspaceTargetRef::Ssh {
            host_id: host_id.clone(),
        });
    let pane = workspace_pane(
        target
            .host_id
            .as_ref()
            .map_or_else(|| "machine-local".to_owned(), |id| id.as_str().to_owned()),
        if target.host_id.is_some() {
            WorkspacePaneMode::Ssh
        } else {
            WorkspacePaneMode::Local
        },
        workspace_target.or(Some(WorkspaceTargetRef::Local { profile_id: None })),
        target.host_id.clone(),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    );
    WorkspaceTerminalIntent {
        pane,
        title: format!("{name} logs"),
        kind: WorkspaceTerminalOpenKind::ContainerLogs {
            target: target.clone(),
        },
        transient: true,
    }
}

fn attach_tmux_in_current_terminal(
    root: &mut RootView,
    target: &TmuxTarget,
    session_id: &str,
    session_name: &str,
    terminal: Option<&TmuxAttachTerminalBinding>,
    operations_view: &Entity<crate::features::operations::OperationsView>,
    cx: &mut Context<RootView>,
) -> Option<UiSessionBinding> {
    if !operations_view
        .read(cx)
        .tmux_session_attach_allowed(target, session_id)
    {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text(
                "The tmux session state changed; refresh the session list and retry.",
            ),
            cx,
        );
        return None;
    }
    if target.validate().is_err() || !valid_tmux_session_id(session_id) {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text("Invalid tmux session target; no command was sent."),
            cx,
        );
        return None;
    }
    let Some(terminal) = terminal else {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text(
                "Focus a ready local or SSH terminal before attaching to a tmux session.",
            ),
            cx,
        );
        return None;
    };
    let Some(binding) = current_tmux_terminal_binding(root, target, terminal) else {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text(
                "The focused terminal or target changed; tmux was not sent. Return to the matching terminal and retry.",
            ),
            cx,
        );
        return None;
    };
    let Some(shell_dialect) = tmux_shell_dialect_for_binding(root, &binding) else {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text(
                "The focused terminal shell is not confirmed, so no tmux command was sent.",
            ),
            cx,
        );
        return None;
    };
    if shell_dialect == RemoteShellDialect::Unknown {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text(
                "The focused terminal shell is not confirmed, so no tmux command was sent.",
            ),
            cx,
        );
        return None;
    }
    let Some(command) = tmux_attach_command(target, session_id, shell_dialect) else {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text(
                "The tmux command could not be encoded safely for this terminal; nothing was sent.",
            ),
            cx,
        );
        return None;
    };
    if let Some(current_tmux) = active_tmux_binding_for_terminal(root, terminal) {
        let message = if tmux_binding_matches_request(current_tmux, target, session_id) {
            crate::locale::text(
                "This terminal is already attached to that tmux session; use the Exit/Detach button to leave.",
            )
        } else {
            crate::locale::text(
                "This terminal is attached to another tmux session. Exit or detach before switching.",
            )
        };
        report_tmux_rejection(root, operations_view, target, message, cx);
        return None;
    }
    if !enqueue_tmux_event(root, &binding, TerminalInputEvent::Paste(command), cx) {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text(
                "The focused terminal cannot accept input; the attach command was not sent.",
            ),
            cx,
        );
        return None;
    }
    if !enqueue_tmux_event(
        root,
        &binding,
        TerminalInputEvent::Key(TerminalKeyEvent {
            key: TerminalKey::Enter,
            phase: KeyPhase::Press,
            modifiers: InputModifiers::default(),
        }),
        cx,
    ) {
        report_tmux_rejection(
            root,
            operations_view,
            target,
            crate::locale::text(
                "The attach command was written, but Enter could not be queued. Check the terminal before continuing.",
            ),
            cx,
        );
        return None;
    }
    if let Some(target_ref) = tmux_binding_target_ref(target) {
        let observed_tmux_snapshot_generation = operations_view.read(cx).tmux_snapshot_generation();
        root.runtime_tmux_attachments.insert(
            terminal.pane_id.clone(),
            RuntimeTmuxAttachment {
                session_id: binding.session_id.clone(),
                session_generation: binding.session_generation,
                observed_tmux_snapshot_generation,
                binding: WorkspaceTmuxBinding {
                    target_ref,
                    session_id: session_id.to_owned(),
                    session_name: session_name.to_owned(),
                    attached_at: String::new(),
                    socket_name: target.socket_name.clone(),
                    socket_path: target.socket_path.clone(),
                },
            },
        );
    }
    operations_view.update(cx, |view, view_cx| {
        view.report_tmux_attach_queued(target, session_id, session_name, terminal, view_cx);
    });
    root.refresh_operations_panel_targets(cx);
    schedule_tmux_panel_refresh(operations_view, cx);
    cx.notify();
    Some(binding)
}

fn detach_tmux_in_current_terminal(
    root: &mut RootView,
    target: &TmuxTarget,
    terminal: &TmuxAttachTerminalBinding,
    operations_view: &Entity<OperationsView>,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let binding = current_tmux_terminal_binding(root, target, terminal);
    if root.tool_panel_overlay_focus_is_blocked(window, cx)
        || binding.is_none()
        || !operations_view
            .read(cx)
            .tmux_detach_request_is_current(target, terminal)
    {
        operations_view.update(cx, |view, cx| {
            view.report_tmux_detach_current_result(target, terminal, false, cx);
        });
        root.status = Some(crate::locale::text(
            "The terminal or target changed; no tmux detach keys were sent. Review the target again.",
        ));
        cx.notify();
        return;
    }
    let binding = binding.expect("validated current terminal binding");
    for event in tmux_detach_key_events() {
        if !enqueue_tmux_event(root, &binding, event, cx) {
            operations_view.update(cx, |view, cx| {
                view.report_tmux_detach_current_result(target, terminal, false, cx);
            });
            root.status = Some(crate::locale::text(
                "The detach sequence could not be fully queued. Inspect the original terminal; it will not be replayed.",
            ));
            cx.notify();
            return;
        }
    }
    root.runtime_tmux_attachments.remove(&terminal.pane_id);
    operations_view.update(cx, |view, cx| {
        view.report_tmux_detach_current_result(target, terminal, true, cx);
    });
    root.refresh_operations_panel_targets(cx);
    schedule_tmux_panel_refresh(operations_view, cx);
    if let SessionOwner::Ui { tab_id, pane_id } = &binding.owner {
        root.request_workspace_pane_focus(tab_id.clone(), pane_id.clone(), window, cx);
    }
    cx.notify();
}

fn schedule_tmux_panel_refresh(
    operations_view: &Entity<OperationsView>,
    cx: &mut Context<RootView>,
) {
    let view = operations_view.downgrade();
    cx.spawn(async move |_, cx| {
        cx.background_executor()
            .timer(TMUX_POST_ACTION_REFRESH_DELAY)
            .await;
        let _ = view.update(cx, |view, cx| {
            view.refresh_tmux_if_idle(cx);
        });
    })
    .detach();
}

fn reconcile_runtime_tmux_attachments(
    root: &mut RootView,
    target: &TmuxTarget,
    snapshot_generation: u64,
    sessions: &[TmuxSession],
    cx: &mut Context<RootView>,
) {
    let before_len = root.runtime_tmux_attachments.len();
    root.runtime_tmux_attachments
        .retain(|pane_id, _| root.workspace_runtime.pane(pane_id).is_some());
    let pruned = root.runtime_tmux_attachments.len() != before_len;
    let reconciled = reconcile_runtime_tmux_attachments_map(
        &mut root.runtime_tmux_attachments,
        target,
        snapshot_generation,
        sessions,
    );
    if pruned || reconciled {
        root.refresh_operations_panel_targets(cx);
        cx.notify();
    }
}

fn reconcile_runtime_tmux_attachments_map(
    attachments: &mut HashMap<PaneId, RuntimeTmuxAttachment>,
    target: &TmuxTarget,
    snapshot_generation: u64,
    sessions: &[TmuxSession],
) -> bool {
    let Some(target_ref) = tmux_binding_target_ref(target) else {
        return false;
    };
    let mut changed = false;
    attachments.retain(|_, entry| {
        if snapshot_generation <= entry.observed_tmux_snapshot_generation
            || entry.binding.target_ref != target_ref
            || entry.binding.socket_name != target.socket_name
            || entry.binding.socket_path != target.socket_path
        {
            return true;
        }
        let Some(live) = sessions
            .iter()
            .find(|session| session.id == entry.binding.session_id)
        else {
            changed = true;
            return false;
        };
        if !live.attached || live.clients == 0 {
            changed = true;
            return false;
        }
        if entry.binding.session_name != live.name {
            entry.binding.session_name = live.name.clone();
            changed = true;
        }
        true
    });
    changed
}

fn tmux_detach_key_events() -> [TerminalInputEvent; 2] {
    [
        TerminalInputEvent::Key(TerminalKeyEvent {
            key: TerminalKey::Character('b'),
            phase: KeyPhase::Press,
            modifiers: InputModifiers {
                control: true,
                ..InputModifiers::default()
            },
        }),
        tmux_shortcut_key_event('d'),
    ]
}

fn tmux_shell_dialect_for_binding(
    root: &RootView,
    binding: &UiSessionBinding,
) -> Option<RemoteShellDialect> {
    let cached = root.terminal_command_contexts.get(&binding.session_id)?;
    (cached.binding == *binding
        && cached.context.session_id == binding.session_id
        && cached.context.owner == binding.owner
        && cached.context.session_generation == binding.session_generation)
        .then_some(cached.context.shell_dialect)
}

fn current_tmux_terminal_binding(
    root: &RootView,
    target: &TmuxTarget,
    expected: &TmuxAttachTerminalBinding,
) -> Option<UiSessionBinding> {
    if target.validate().is_err()
        || !expected.target.matches_tmux_target(target)
        || root.center_panel != CenterPanel::Terminal
    {
        return None;
    }
    let snapshot = root.workspace_controller.as_ref()?.snapshot();
    let tab_id = snapshot.active_tab_id.as_ref()?;
    let pane_id = snapshot.focused_pane_id.as_ref()?;
    if pane_id != &expected.pane_id
        || !snapshot.terminal_tabs.iter().any(|tab| {
            tab.id() == tab_id
                && tab
                    .terminal_layout()
                    .is_some_and(|layout| layout.contains_pane(pane_id))
        })
    {
        return None;
    }
    let pane = root.workspace_runtime.pane(pane_id)?;
    let session_id = pane.session_id.as_ref()?;
    let registration = root.pane_input_handlers.get(session_id)?;
    let owner = SessionOwner::Ui {
        tab_id: tab_id.clone(),
        pane_id: pane_id.clone(),
    };
    let persisted_host_matches = match expected.target.host_id() {
        Some(host_id) => pane
            .persisted
            .remote_host_id
            .as_ref()
            .is_none_or(|persisted| persisted == host_id),
        None => pane.persisted.remote_host_id.is_none(),
    };
    if pane.tab_id != *tab_id
        || pane.phase != RuntimePanePhase::Ready
        || !persisted_host_matches
        || !tmux_target_matches_terminal(
            target,
            pane.target.as_ref()?,
            pane.persisted.target.as_ref()?,
        )
        || session_id != &expected.binding.session_id
        || expected.binding.owner != owner
        || registration.binding != expected.binding
    {
        return None;
    }
    Some(registration.binding.clone())
}

/// Exact host/profile and persisted workspace target must agree with the runtime transport.
fn tmux_target_matches_terminal(
    target: &TmuxTarget,
    session_target: &SessionTarget,
    workspace_target: &WorkspaceTargetRef,
) -> bool {
    if target.validate().is_err() {
        return false;
    }
    match (target.host_id.as_ref(), session_target, workspace_target) {
        (Some(requested), SessionTarget::Ssh(actual), WorkspaceTargetRef::Ssh { host_id }) => {
            target.profile_id.is_none() && requested == &actual.host_id && requested == host_id
        }
        (None, SessionTarget::Local(_), WorkspaceTargetRef::Local { profile_id }) => {
            target.profile_id.as_ref() == profile_id.as_ref()
        }
        _ => false,
    }
}

fn tmux_attach_command(
    target: &TmuxTarget,
    session_id: &str,
    shell_dialect: RemoteShellDialect,
) -> Option<String> {
    if target.validate().is_err()
        || !valid_tmux_session_id(session_id)
        || shell_dialect == RemoteShellDialect::Unknown
    {
        return None;
    }
    let mut arguments = vec![
        target
            .tmux_path
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .unwrap_or("tmux")
            .to_owned(),
    ];
    if let Some(socket_name) = target.socket_name.as_deref() {
        arguments.extend(["-L".to_owned(), socket_name.to_owned()]);
    } else if let Some(socket_path) = target.socket_path.as_deref() {
        arguments.extend(["-S".to_owned(), socket_path.to_owned()]);
    }
    arguments.extend([
        "attach-session".to_owned(),
        "-t".to_owned(),
        session_id.to_owned(),
    ]);
    let arguments = arguments
        .iter()
        .map(|argument| crate::shell_arguments::quote_shell_argument(argument, shell_dialect))
        .collect::<Option<Vec<_>>>()?;
    let command = arguments.join(" ");
    Some(match shell_dialect {
        RemoteShellDialect::PowerShell => format!("& {command}"),
        RemoteShellDialect::Posix | RemoteShellDialect::Fish => command,
        RemoteShellDialect::Unknown => return None,
    })
}

/// Only accept tmux's stable `$N` session ID form so shell input cannot become an arbitrary command.
fn valid_tmux_session_id(value: &str) -> bool {
    value.strip_prefix('$').is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[allow(clippy::too_many_arguments)]
fn workspace_pane(
    machine_id: String,
    mode: WorkspacePaneMode,
    target: Option<WorkspaceTargetRef>,
    remote_host_id: Option<dustterm_domain::identity::HostId>,
    container_id: Option<String>,
    profile_id: Option<String>,
    shell: Option<String>,
    args: Option<Vec<String>>,
    cwd: Option<String>,
    remote_command: Option<String>,
    tmux_binding: Option<WorkspaceTmuxBinding>,
    local_machine_scope: Option<WorkspaceLocalMachineScope>,
) -> WorkspaceSessionPane {
    WorkspaceSessionPane {
        id: dustterm_domain::identity::PaneId::new(),
        title: String::new(),
        machine_id,
        mode,
        target,
        remote_host_id,
        container_id,
        profile_id,
        shell,
        args,
        cwd,
        current_cwd: None,
        env: None,
        remote_command,
        tmux_binding,
        prompt: String::new(),
        status: WorkspaceMachineStatus::Online,
        latency_ms: None,
        local_machine_scope,
        output_history: None,
    }
}

fn tmux_binding_target_ref(target: &TmuxTarget) -> Option<String> {
    let base = match (&target.host_id, &target.profile_id) {
        (Some(host_id), None) => format!("ssh:{host_id}"),
        (None, Some(profile_id)) => format!("local:{profile_id}"),
        (None, None) => "local".to_owned(),
        (Some(_), Some(_)) => return None,
    };
    let socket = match (&target.socket_name, &target.socket_path) {
        (Some(name), None) => format!("|L:{name}"),
        (None, Some(path)) => format!("|S:{path}"),
        (None, None) => String::new(),
        (Some(_), Some(_)) => return None,
    };
    Some(format!("{base}{socket}"))
}

fn short_id(value: &str) -> String {
    value.chars().take(8).collect()
}

fn open_operation_terminal(
    root: &mut RootView,
    intent: WorkspaceTerminalIntent,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    let size: TerminalSize = super::terminal_size_for_window(
        window,
        super::recovery_banner_height(&root.configuration_recovery),
        &root.terminal_metrics,
    );
    let reservation = match root.reserve_new_workspace_terminal_tab(
        intent.pane,
        intent.title,
        size,
        intent.transient,
        cx,
    ) {
        Ok(reservation) => reservation,
        Err(error) => {
            root.status = Some(error);
            cx.notify();
            return;
        }
    };
    let pane_id = reservation.pane_id.clone();
    if let Err(error) = root.open_workspace_terminal_pane(
        super::terminal_open::WorkspaceTerminalOpenRequest {
            tab_id: reservation.tab_id,
            pane_id: pane_id.clone(),
            kind: intent.kind,
            size: reservation.size,
            lease: None,
            transient: reservation.transient,
            generation: reservation.generation,
            cancellation: reservation.cancellation,
        },
        cx,
    ) {
        root.cancel_workspace_restore(&pane_id);
        let _ = root.workspace_runtime.remove_empty_pane(&pane_id);
        root.status = Some(error);
        cx.notify();
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_operations.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/root_container_operations.rs"]
mod container_operation_tests;
