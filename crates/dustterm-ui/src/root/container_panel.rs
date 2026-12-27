//! The container panel follows the active terminal.

use dustterm_application::{
    sessions::UiSessionBinding,
    workspace::{
        WorkspaceContainerRuntime, WorkspacePaneMode, WorkspaceSessionPane, WorkspaceSessionTab,
        WorkspaceTargetRef,
    },
};
use dustterm_domain::{
    files::ContainerRuntime,
    identity::{HostId, PaneId, SessionId, TabId},
    operations::ContainerTarget,
    sessions::{SessionLifecycle, SessionOwner, SessionTarget},
};

use crate::features::operations::{ContainerPanelContext, ContainerPanelUnavailableReason};

use super::{
    CenterPanel, RootView,
    session_reconnect::SessionPanelObservation,
    workspace_runtime::{RuntimePanePhase, RuntimeTerminalPane},
};

#[derive(Clone, Copy)]
struct ContainerPanelPane<'a> {
    tab_id: &'a TabId,
    pane_id: &'a PaneId,
    session_id: &'a SessionId,
    target: &'a SessionTarget,
    persisted: &'a WorkspaceSessionPane,
    snapshot_persisted: &'a WorkspaceSessionPane,
    phase: RuntimePanePhase,
    transient: bool,
    external_lease_host_id: Option<&'a HostId>,
}

struct ContainerPanelCandidate<'a> {
    center_panel: CenterPanel,
    active_tab_id: Option<&'a TabId>,
    active_tab: Option<&'a WorkspaceSessionTab>,
    focused_pane_id: Option<&'a PaneId>,
    pane: Option<ContainerPanelPane<'a>>,
    handler_binding: Option<&'a UiSessionBinding>,
    observation: Option<&'a SessionPanelObservation>,
}

impl RootView {
    pub(super) fn current_container_panel_context(&self) -> ContainerPanelContext {
        self.current_container_panel_projection().0
    }

    pub(super) fn current_container_panel_projection(
        &self,
    ) -> (ContainerPanelContext, Option<ContainerTarget>) {
        let Some(controller) = self.workspace_controller.as_ref() else {
            return (
                unavailable(ContainerPanelUnavailableReason::NoTerminal),
                None,
            );
        };
        let snapshot = controller.snapshot();
        let Some(active_tab_id) = snapshot.active_tab_id.as_ref() else {
            return (
                unavailable(ContainerPanelUnavailableReason::NoTerminal),
                None,
            );
        };
        let Some(active_tab) = snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == active_tab_id)
        else {
            return (
                unavailable(ContainerPanelUnavailableReason::NoTerminal),
                None,
            );
        };
        if let Some(context) = workspace_file_host_context(active_tab) {
            return (context, None);
        }
        let Some(layout) = active_tab.terminal_layout() else {
            return (
                unavailable(ContainerPanelUnavailableReason::NoTerminal),
                None,
            );
        };
        let Some(focused_pane_id) = snapshot.focused_pane_id.as_ref() else {
            return (
                unavailable(ContainerPanelUnavailableReason::NoTerminal),
                None,
            );
        };
        if !layout.contains_pane(focused_pane_id) {
            return (
                unavailable(ContainerPanelUnavailableReason::TargetMismatch),
                None,
            );
        }

        let Some(runtime_pane) = self.workspace_runtime.pane(focused_pane_id) else {
            return (unavailable(ContainerPanelUnavailableReason::NotReady), None);
        };
        let Some(snapshot_pane) = snapshot
            .terminal_panes
            .iter()
            .find(|pane| &pane.id == focused_pane_id)
        else {
            return (
                unavailable(ContainerPanelUnavailableReason::TargetMismatch),
                None,
            );
        };
        let Some(session_id) = runtime_pane.session_id.as_ref() else {
            return (unavailable(ContainerPanelUnavailableReason::NotReady), None);
        };
        let Some(target) = runtime_pane.target.as_ref() else {
            return (unavailable(ContainerPanelUnavailableReason::NotReady), None);
        };
        let observation = self.session_reconnect.panel_observation(
            focused_pane_id,
            active_tab_id,
            session_id,
            target,
        );
        let handler_binding = self
            .pane_input_handlers
            .get(session_id)
            .map(|registration| &registration.binding);

        let pane = panel_pane(
            runtime_pane,
            snapshot_pane,
            focused_pane_id,
            session_id,
            target,
        );
        let context = resolve_container_panel_context(ContainerPanelCandidate {
            center_panel: self.center_panel,
            active_tab_id: Some(active_tab_id),
            active_tab: Some(active_tab),
            focused_pane_id: Some(focused_pane_id),
            pane: Some(pane),
            handler_binding,
            observation: observation.as_ref(),
        });
        let ports_target = container_target_for_validated_host_context(&context, pane);
        (context, ports_target)
    }
}

fn workspace_file_host_context(tab: &WorkspaceSessionTab) -> Option<ContainerPanelContext> {
    let (id, target) = match tab {
        WorkspaceSessionTab::FileWorkspace { id, target, .. }
        | WorkspaceSessionTab::WorkspaceFile { id, target, .. } => (id, target),
        WorkspaceSessionTab::Terminal { .. }
        | WorkspaceSessionTab::SftpTransfer { .. }
        | WorkspaceSessionTab::Extension { .. }
        | WorkspaceSessionTab::Unsupported { .. } => return None,
    };
    let host_id = match target {
        WorkspaceTargetRef::Ssh { host_id }
        | WorkspaceTargetRef::DockerContainer { host_id, .. } => host_id.clone(),
        WorkspaceTargetRef::Local { .. }
        | WorkspaceTargetRef::Telnet { .. }
        | WorkspaceTargetRef::Serial { .. }
        | WorkspaceTargetRef::Unavailable { .. } => return None,
    };
    Some(ContainerPanelContext::WorkspaceHost {
        tab_id: id.clone(),
        host_id,
    })
}

fn container_target_for_validated_host_context(
    context: &ContainerPanelContext,
    pane: ContainerPanelPane<'_>,
) -> Option<ContainerTarget> {
    let ContainerPanelContext::Host {
        binding,
        host_id: Some(host_id),
    } = context
    else {
        return None;
    };
    let SessionOwner::Ui {
        tab_id: bound_tab_id,
        pane_id: bound_pane_id,
    } = &binding.owner
    else {
        return None;
    };
    if pane.phase != RuntimePanePhase::Ready
        || pane.tab_id != bound_tab_id
        || pane.pane_id != bound_pane_id
        || pane.session_id != &binding.session_id
        || !persisted_target_identity_matches(pane.persisted, pane.snapshot_persisted)
        || !persisted_target_matches(pane)
    {
        return None;
    }
    let SessionTarget::Container(target) = pane.target else {
        return None;
    };
    if target.host_id.as_ref() != Some(host_id) {
        return None;
    }
    Some(ContainerTarget {
        host_id: target.host_id.clone(),
        runtime: target.runtime,
        container_id: target.container_id.clone(),
    })
}

fn panel_pane<'a>(
    pane: &'a RuntimeTerminalPane,
    snapshot_persisted: &'a WorkspaceSessionPane,
    pane_id: &'a PaneId,
    session_id: &'a SessionId,
    target: &'a SessionTarget,
) -> ContainerPanelPane<'a> {
    ContainerPanelPane {
        tab_id: &pane.tab_id,
        pane_id,
        session_id,
        target,
        persisted: &pane.persisted,
        snapshot_persisted,
        phase: pane.phase,
        transient: pane.transient,
        external_lease_host_id: pane.external_lease.as_ref().map(|lease| lease.host_id()),
    }
}

fn resolve_container_panel_context(
    candidate: ContainerPanelCandidate<'_>,
) -> ContainerPanelContext {
    let _center_presentation = candidate.center_panel;
    let (Some(active_tab_id), Some(active_tab), Some(focused_pane_id)) = (
        candidate.active_tab_id,
        candidate.active_tab,
        candidate.focused_pane_id,
    ) else {
        return unavailable(ContainerPanelUnavailableReason::NoTerminal);
    };
    if active_tab.id() != active_tab_id {
        return unavailable(ContainerPanelUnavailableReason::TargetMismatch);
    }
    let Some(layout) = active_tab.terminal_layout() else {
        return unavailable(ContainerPanelUnavailableReason::NoTerminal);
    };
    if !layout.contains_pane(focused_pane_id) {
        return unavailable(ContainerPanelUnavailableReason::TargetMismatch);
    }
    let Some(pane) = candidate.pane else {
        return unavailable(ContainerPanelUnavailableReason::NotReady);
    };
    if pane.pane_id != focused_pane_id || pane.tab_id != active_tab_id {
        return unavailable(ContainerPanelUnavailableReason::TargetMismatch);
    }
    if pane.phase != RuntimePanePhase::Ready {
        return unavailable(ContainerPanelUnavailableReason::NotReady);
    }
    if !persisted_target_identity_matches(pane.persisted, pane.snapshot_persisted) {
        return unavailable(ContainerPanelUnavailableReason::TargetMismatch);
    }
    let Some(observation) = candidate.observation else {
        return unavailable(ContainerPanelUnavailableReason::NotReady);
    };
    if observation.binding.session_id != *pane.session_id
        || observation.target != *pane.target
        || observation.binding.owner
            != (SessionOwner::Ui {
                tab_id: active_tab_id.clone(),
                pane_id: focused_pane_id.clone(),
            })
    {
        return unavailable(ContainerPanelUnavailableReason::TargetMismatch);
    }
    if !persisted_target_matches(pane) {
        return unavailable(ContainerPanelUnavailableReason::TargetMismatch);
    }

    match pane.target {
        SessionTarget::Local(_) | SessionTarget::Ssh(_) => {
            match observation.lifecycle {
                SessionLifecycle::Running => {}
                SessionLifecycle::Starting => {
                    return unavailable(ContainerPanelUnavailableReason::NotReady);
                }
                SessionLifecycle::Exited
                | SessionLifecycle::Failed
                | SessionLifecycle::Closing
                | SessionLifecycle::Closed => {
                    return unavailable(ContainerPanelUnavailableReason::TerminalEnded);
                }
            }
            if !binding_matches_running_handler(candidate.handler_binding, &observation.binding) {
                return unavailable(ContainerPanelUnavailableReason::TargetMismatch);
            }
            let host_id = match pane.target {
                SessionTarget::Local(_) => {
                    return unavailable(ContainerPanelUnavailableReason::UnsupportedProtocol);
                }
                SessionTarget::Ssh(ssh) => Some(ssh.host_id.clone()),
                _ => return unavailable(ContainerPanelUnavailableReason::TargetMismatch),
            };
            ContainerPanelContext::Host {
                binding: observation.binding.clone(),
                host_id,
            }
        }
        SessionTarget::Container(container) => {
            let running = match observation.lifecycle {
                SessionLifecycle::Running => {
                    if !binding_matches_running_handler(
                        candidate.handler_binding,
                        &observation.binding,
                    ) {
                        return unavailable(ContainerPanelUnavailableReason::TargetMismatch);
                    }
                    true
                }
                SessionLifecycle::Exited | SessionLifecycle::Failed => {
                    if candidate
                        .handler_binding
                        .is_some_and(|binding| binding != &observation.binding)
                    {
                        return unavailable(ContainerPanelUnavailableReason::TargetMismatch);
                    }
                    false
                }
                SessionLifecycle::Closed | SessionLifecycle::Closing => {
                    return unavailable(ContainerPanelUnavailableReason::TerminalEnded);
                }
                SessionLifecycle::Starting => {
                    return unavailable(ContainerPanelUnavailableReason::NotReady);
                }
            };
            let _terminal_running = running;
            let Some(host_id) = container.host_id.as_ref() else {
                return unavailable(ContainerPanelUnavailableReason::UnsupportedProtocol);
            };
            ContainerPanelContext::Host {
                binding: observation.binding.clone(),
                host_id: Some(host_id.clone()),
            }
        }
        SessionTarget::Telnet(_) | SessionTarget::Serial(_) => {
            if observation.lifecycle != SessionLifecycle::Running {
                return unavailable(ContainerPanelUnavailableReason::NotReady);
            }
            if !binding_matches_running_handler(candidate.handler_binding, &observation.binding) {
                return unavailable(ContainerPanelUnavailableReason::TargetMismatch);
            }
            unavailable(ContainerPanelUnavailableReason::UnsupportedProtocol)
        }
    }
}

fn persisted_target_matches(pane: ContainerPanelPane<'_>) -> bool {
    let persisted = pane.persisted;
    match pane.target {
        SessionTarget::Local(_) => {
            persisted.mode == WorkspacePaneMode::Local
                && matches!(
                    persisted.target.as_ref(),
                    Some(WorkspaceTargetRef::Local { .. })
                )
                && persisted.remote_host_id.is_none()
                && persisted.container_id.is_none()
                && pane.external_lease_host_id.is_none()
        }
        SessionTarget::Ssh(ssh) => {
            persisted.mode == WorkspacePaneMode::Ssh
                && matches!(
                    persisted.target.as_ref(),
                    Some(WorkspaceTargetRef::Ssh { host_id }) if host_id == &ssh.host_id
                )
                && persisted.remote_host_id.as_ref() == Some(&ssh.host_id)
                && persisted.container_id.is_none()
                && external_lease_matches(pane.external_lease_host_id, &ssh.host_id)
        }
        SessionTarget::Container(container) => match container.host_id.as_ref() {
            None => {
                persisted.mode == WorkspacePaneMode::Container
                    && persisted.target.is_none()
                    && persisted.remote_host_id.is_none()
                    && persisted.container_id.as_deref() == Some(container.container_id.as_str())
                    && pane.transient
                    && pane.external_lease_host_id.is_none()
            }
            Some(host_id) => {
                persisted.mode == WorkspacePaneMode::Container
                    && matches!(
                        persisted.target.as_ref(),
                        Some(WorkspaceTargetRef::DockerContainer {
                            host_id: persisted_host_id,
                            container_id,
                            runtime,
                            ..
                        }) if persisted_host_id == host_id
                            && container_id == &container.container_id
                            && workspace_runtime(*runtime) == container.runtime
                    )
                    && persisted.remote_host_id.as_ref() == Some(host_id)
                    && persisted.container_id.as_deref() == Some(container.container_id.as_str())
                    && external_lease_matches(pane.external_lease_host_id, host_id)
            }
        },
        SessionTarget::Telnet(_) => {
            persisted.mode == WorkspacePaneMode::Telnet
                && persisted.target.is_none()
                && persisted.remote_host_id.is_none()
                && pane.transient
                && pane.external_lease_host_id.is_none()
        }
        SessionTarget::Serial(_) => {
            persisted.mode == WorkspacePaneMode::Serial
                && persisted.target.is_none()
                && persisted.remote_host_id.is_none()
                && pane.transient
                && pane.external_lease_host_id.is_none()
        }
    }
}

fn persisted_target_identity_matches(
    runtime: &WorkspaceSessionPane,
    snapshot: &WorkspaceSessionPane,
) -> bool {
    if runtime.id != snapshot.id
        || runtime.mode != snapshot.mode
        || runtime.remote_host_id != snapshot.remote_host_id
        || runtime.container_id != snapshot.container_id
    {
        return false;
    }
    match (runtime.target.as_ref(), snapshot.target.as_ref()) {
        (
            Some(WorkspaceTargetRef::Local {
                profile_id: runtime_profile,
            }),
            Some(WorkspaceTargetRef::Local {
                profile_id: snapshot_profile,
            }),
        ) => runtime_profile == snapshot_profile,
        (
            Some(WorkspaceTargetRef::Ssh {
                host_id: runtime_host,
            }),
            Some(WorkspaceTargetRef::Ssh {
                host_id: snapshot_host,
            }),
        )
        | (
            Some(WorkspaceTargetRef::Telnet {
                host_id: runtime_host,
            }),
            Some(WorkspaceTargetRef::Telnet {
                host_id: snapshot_host,
            }),
        )
        | (
            Some(WorkspaceTargetRef::Serial {
                host_id: runtime_host,
            }),
            Some(WorkspaceTargetRef::Serial {
                host_id: snapshot_host,
            }),
        ) => runtime_host == snapshot_host,
        (
            Some(WorkspaceTargetRef::DockerContainer {
                host_id: runtime_host,
                container_id: runtime_container,
                runtime: runtime_kind,
                ..
            }),
            Some(WorkspaceTargetRef::DockerContainer {
                host_id: snapshot_host,
                container_id: snapshot_container,
                runtime: snapshot_kind,
                ..
            }),
        ) => {
            runtime_host == snapshot_host
                && runtime_container == snapshot_container
                && runtime_kind == snapshot_kind
        }
        (
            Some(WorkspaceTargetRef::Unavailable {
                raw: runtime_raw,
                reason: runtime_reason,
            }),
            Some(WorkspaceTargetRef::Unavailable {
                raw: snapshot_raw,
                reason: snapshot_reason,
            }),
        ) => runtime_raw == snapshot_raw && runtime_reason == snapshot_reason,
        (None, None) => true,
        _ => false,
    }
}

fn external_lease_matches(lease_host_id: Option<&HostId>, host_id: &HostId) -> bool {
    match lease_host_id {
        Some(lease_host_id) => lease_host_id == host_id,
        None => !host_id.as_str().starts_with("external:"),
    }
}

fn workspace_runtime(runtime: WorkspaceContainerRuntime) -> ContainerRuntime {
    match runtime {
        WorkspaceContainerRuntime::Docker => ContainerRuntime::Docker,
        WorkspaceContainerRuntime::Podman => ContainerRuntime::Podman,
    }
}

fn binding_matches_running_handler(
    handler_binding: Option<&UiSessionBinding>,
    observation_binding: &UiSessionBinding,
) -> bool {
    handler_binding == Some(observation_binding)
}

fn unavailable(reason: ContainerPanelUnavailableReason) -> ContainerPanelContext {
    ContainerPanelContext::Unavailable { reason }
}

#[cfg(test)]
#[path = "../../tests/unit/root_container_panel.rs"]
mod tests;
