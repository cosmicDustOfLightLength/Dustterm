//! Read-only data for the context panel.

use std::path::Path;

use crate::features::context::{
    ContextConnectionKind, ContextConnectionStatus, ContextDiagnosticSeverity,
    ContextDiagnosticSummary, ContextLocationConfidence, ContextLocationSource,
    ContextLocationSummary, ContextPaneSummary, ContextProjectionStatus, ContextRuntimeSummary,
    ContextSourceStatus, ContextSourceSummary, ContextTabSummary, ContextTargetSummary,
    ContextTerminalLinkIndex, ContextWorkspaceProjection, terminal_link_identity_matches,
};
use dustterm_application::workspace::{
    FileWorkspaceItem, WorkspacePaneMode, WorkspaceSessionPane, WorkspaceSessionTab,
    WorkspaceTargetRef,
};
use dustterm_domain::{
    identity::{HostId, PaneId, TabId},
    sessions::SessionTarget,
};

use super::{RootView, workspace_runtime::RuntimePanePhase};

impl RootView {
    pub(crate) fn context_workspace_projection(&self) -> ContextWorkspaceProjection {
        let Some(controller) = self.workspace_controller.as_ref() else {
            let mut projection = ContextWorkspaceProjection::unavailable();
            projection.selected_host_id = self.selected_host_id.clone();
            projection.status = if self.workspace_load_pending {
                ContextProjectionStatus::Restoring
            } else if self.workspace_session_error.is_some() {
                ContextProjectionStatus::Unavailable
            } else {
                ContextProjectionStatus::NoWorkspace
            };
            projection.sources[0].status = if self.workspace_load_pending {
                ContextSourceStatus::Loading
            } else if self.workspace_session_error.is_some() {
                ContextSourceStatus::Error
            } else {
                ContextSourceStatus::Unavailable
            };
            projection.diagnostics = self.workspace_load_diagnostic();
            return projection;
        };

        let snapshot = controller.snapshot();
        let active_tab_id = snapshot.active_tab_id.clone();
        let active_tab = active_tab_id
            .as_ref()
            .and_then(|tab_id| snapshot.terminal_tabs.iter().find(|tab| tab.id() == tab_id));
        let active_tab_title = active_tab.map(|tab| safe_display_text(tab.title()));
        let tabs = snapshot
            .terminal_tabs
            .iter()
            .map(|tab| ContextTabSummary {
                tab_id: tab.id().clone(),
                title: safe_display_text(tab.title()),
                kind: tab_kind(tab),
                machine_id: tab_machine_id(tab).map(safe_display_text),
                active: active_tab_id.as_ref() == Some(tab.id()),
            })
            .collect::<Vec<_>>();

        let pane_id = active_tab
            .and_then(WorkspaceSessionTab::terminal_layout)
            .and_then(|layout| {
                snapshot
                    .focused_pane_id
                    .as_ref()
                    .filter(|focused| layout.contains_pane(focused))
                    .cloned()
                    .or_else(|| layout.pane_ids().into_iter().next())
            });
        let persisted_pane = pane_id.as_ref().and_then(|pane_id| {
            snapshot
                .terminal_panes
                .iter()
                .find(|pane| &pane.id == pane_id)
        });
        let runtime_pane = pane_id
            .as_ref()
            .and_then(|pane_id| self.workspace_runtime.pane(pane_id));

        let active_pane = persisted_pane
            .zip(active_tab.map(WorkspaceSessionTab::id))
            .map(|(persisted, tab_id)| project_pane(persisted, runtime_pane, tab_id));
        let active_target = runtime_pane
            .and_then(|runtime| runtime.target.as_ref())
            .map(session_target_summary)
            .or_else(|| {
                persisted_pane
                    .and_then(|pane| pane.target.as_ref())
                    .map(workspace_target_summary)
            })
            .or_else(|| {
                let tab = active_tab
                    .filter(|tab| matches!(tab, WorkspaceSessionTab::FileWorkspace { .. }))?;
                let dustterm_domain::files::FileEndpoint::Container {
                    host_id: None,
                    container_id,
                    ..
                } = self.workspace_files.host_workspace_anchor(tab.id())?
                else {
                    return None;
                };
                Some(target_summary(
                    ContextConnectionKind::Container,
                    "Local container",
                    None,
                    Some(container_id.clone()),
                    Some(format!("container:{container_id}")),
                ))
            })
            .or_else(|| active_tab.and_then(tab_target_summary));
        let location = match (persisted_pane, active_pane.as_ref()) {
            (Some(persisted), Some(pane)) => pane_location(persisted, pane),
            _ => active_tab_location(active_tab),
        };
        let runtime = runtime_summary(
            snapshot.terminal_panes.len(),
            tabs.len(),
            &self.workspace_runtime,
        );

        let mut diagnostics = self.workspace_load_diagnostic();
        if let (Some(persisted), Some(runtime_pane)) = (persisted_pane, runtime_pane) {
            match runtime_pane.phase {
                RuntimePanePhase::RestorePending => diagnostics.push(ContextDiagnosticSummary {
                    id: "active-pane-restoring".to_owned(),
                    code: "pane_restoring".to_owned(),
                    summary: "The current pane is reconnecting.".to_owned(),
                    severity: ContextDiagnosticSeverity::Info,
                }),
                RuntimePanePhase::RestoreFailed | RuntimePanePhase::CloseFailed => {
                    diagnostics.push(ContextDiagnosticSummary {
                        id: "active-pane-unavailable".to_owned(),
                        code: "pane_unavailable".to_owned(),
                        summary: "The current pane resource is unavailable; retry or reconnect from the workspace status.".to_owned(),
                        severity: ContextDiagnosticSeverity::Warning,
                    });
                }
                RuntimePanePhase::Closing => diagnostics.push(ContextDiagnosticSummary {
                    id: "active-pane-closing".to_owned(),
                    code: "pane_closing".to_owned(),
                    summary: "The current pane is closing.".to_owned(),
                    severity: ContextDiagnosticSeverity::Info,
                }),
                RuntimePanePhase::Ready if persisted.target.is_none() => {
                    diagnostics.push(ContextDiagnosticSummary {
                        id: "active-target-unresolved".to_owned(),
                        code: "target_unavailable".to_owned(),
                        summary: "The current pane has no persistent target to resolve.".to_owned(),
                        severity: ContextDiagnosticSeverity::Warning,
                    });
                }
                RuntimePanePhase::Ready => {}
            }
        } else if active_tab
            .and_then(WorkspaceSessionTab::terminal_layout)
            .is_some()
            && pane_id.is_some()
        {
            diagnostics.push(ContextDiagnosticSummary {
                id: "active-pane-state-missing".to_owned(),
                code: "pane_state_unavailable".to_owned(),
                summary: "The active pane's runtime state is not ready.".to_owned(),
                severity: ContextDiagnosticSeverity::Warning,
            });
        }

        let status = if self.workspace_load_pending {
            ContextProjectionStatus::Restoring
        } else if self.workspace_session_error.is_some()
            || diagnostics.iter().any(|diagnostic| {
                diagnostic.severity == ContextDiagnosticSeverity::Warning
                    || diagnostic.severity == ContextDiagnosticSeverity::Error
            })
        {
            ContextProjectionStatus::Partial
        } else {
            ContextProjectionStatus::Ready
        };
        let machine_id = active_pane
            .as_ref()
            .and(persisted_pane)
            .map(|persisted| persisted.machine_id.clone())
            .or_else(|| active_tab.and_then(tab_machine_id).map(str::to_owned))
            .or_else(|| snapshot.selected_machine_id.clone());
        let terminal_runtime_source_status = match active_pane.as_ref().map(|pane| pane.status) {
            Some(ContextConnectionStatus::Ready) => ContextSourceStatus::Available,
            Some(ContextConnectionStatus::Restoring | ContextConnectionStatus::Starting) => {
                ContextSourceStatus::Loading
            }
            Some(ContextConnectionStatus::Closing) => ContextSourceStatus::Stale,
            Some(ContextConnectionStatus::Failed | ContextConnectionStatus::Offline) => {
                ContextSourceStatus::Error
            }
            None => ContextSourceStatus::Unavailable,
        };

        ContextWorkspaceProjection {
            status,
            subject_title: active_pane
                .as_ref()
                .map(|pane| pane.title.clone())
                .or(active_tab_title)
                .unwrap_or_else(|| "Current workspace".to_owned()),
            machine_id,
            selected_host_id: self.selected_host_id.clone(),
            tabs,
            active_tab_id,
            active_target,
            location,
            active_pane,
            runtime,
            sources: vec![
                ContextSourceSummary {
                    source: "Workspace".to_owned(),
                    status: if self.workspace_load_pending {
                        ContextSourceStatus::Loading
                    } else if self.workspace_session_error.is_some() {
                        ContextSourceStatus::Error
                    } else {
                        ContextSourceStatus::Available
                    },
                    updated_at: None,
                },
                ContextSourceSummary {
                    source: "Terminal runtime".to_owned(),
                    status: terminal_runtime_source_status,
                    updated_at: None,
                },
            ],
            diagnostics,
            terminal_links: terminal_link_projection(self, pane_id.as_ref(), runtime_pane),
        }
    }

    fn workspace_load_diagnostic(&self) -> Vec<ContextDiagnosticSummary> {
        if self.workspace_load_pending {
            return vec![ContextDiagnosticSummary {
                id: "workspace-loading".to_owned(),
                code: "workspace_loading".to_owned(),
                summary: "Reading and restoring the workspace.".to_owned(),
                severity: ContextDiagnosticSeverity::Info,
            }];
        }
        if self.workspace_session_error.is_some() {
            return vec![ContextDiagnosticSummary {
                id: "workspace-read-failed".to_owned(),
                code: "workspace_unavailable".to_owned(),
                summary: "Reading the workspace did not finish; the original data is unchanged.".to_owned(),
                severity: ContextDiagnosticSeverity::Error,
            }];
        }
        Vec::new()
    }
}

fn terminal_link_projection(
    root: &RootView,
    pane_id: Option<&PaneId>,
    runtime_pane: Option<&super::workspace_runtime::RuntimeTerminalPane>,
) -> ContextTerminalLinkIndex {
    let (Some(pane_id), Some(runtime_pane)) = (pane_id, runtime_pane) else {
        return ContextTerminalLinkIndex::unavailable();
    };
    let Some(snapshot) = root.terminal_link_snapshot_for_context(pane_id) else {
        return if matches!(runtime_pane.phase, RuntimePanePhase::Ready)
            && !runtime_pane.last_snapshot_error
        {
            ContextTerminalLinkIndex::loading()
        } else {
            ContextTerminalLinkIndex::unavailable()
        };
    };

    let is_current = root.center_panel == super::CenterPanel::Terminal
        && matches!(runtime_pane.phase, RuntimePanePhase::Ready)
        && runtime_pane
            .session_id
            .as_ref()
            .and_then(|session_id| {
                let current = runtime_pane.snapshot.as_ref()?;
                let registration = root.pane_input_handlers.get(session_id)?;
                Some(
                    terminal_link_identity_matches(
                        &snapshot.identity,
                        &registration.binding,
                        session_id,
                        current.revision,
                        current.scrollback_offset,
                        current.size,
                    ) && current.session_id.as_str() == session_id.as_str(),
                )
            })
            .unwrap_or(false);

    ContextTerminalLinkIndex::from_snapshot(&snapshot, is_current)
}

fn project_pane(
    persisted: &WorkspaceSessionPane,
    runtime: Option<&super::workspace_runtime::RuntimeTerminalPane>,
    tab_id: &TabId,
) -> ContextPaneSummary {
    let phase = runtime.map(|runtime| runtime.phase);
    let target = runtime
        .and_then(|runtime| runtime.target.as_ref())
        .map(session_target_summary)
        .or_else(|| persisted.target.as_ref().map(workspace_target_summary));
    let session_id = runtime.and_then(|runtime| {
        (runtime.phase == RuntimePanePhase::Ready)
            .then(|| runtime.session_id.clone())
            .flatten()
    });
    let (cwd, shell) = runtime
        .and_then(|runtime| runtime.target.as_ref())
        .map(|target| target_live_metadata(target, persisted))
        .unwrap_or_else(|| (persisted_cwd(persisted), persisted_shell(persisted)));
    ContextPaneSummary {
        pane_id: persisted.id.clone(),
        tab_id: tab_id.clone(),
        session_id,
        title: safe_display_text(&persisted.title),
        kind: target
            .as_ref()
            .map(|target| target.kind)
            .unwrap_or_else(|| pane_mode_kind(persisted.mode)),
        host_id: target.as_ref().and_then(|target| target.host_id.clone()),
        target_ref: target.and_then(|target| target.reference),
        status: phase
            .map(pane_phase_status)
            .unwrap_or_else(|| match persisted.status {
                dustterm_application::workspace::WorkspaceMachineStatus::Online => {
                    ContextConnectionStatus::Restoring
                }
                dustterm_application::workspace::WorkspaceMachineStatus::Offline => {
                    ContextConnectionStatus::Offline
                }
                dustterm_application::workspace::WorkspaceMachineStatus::Warning => {
                    ContextConnectionStatus::Failed
                }
            }),
        cwd,
        shell,
        columns: runtime.map(|runtime| runtime.size.columns()).unwrap_or(0),
        rows: runtime.map(|runtime| runtime.size.rows()).unwrap_or(0),
    }
}

fn session_target_summary(target: &SessionTarget) -> ContextTargetSummary {
    match target {
        SessionTarget::Local(_) => {
            target_summary(ContextConnectionKind::Local, "Local terminal", None, None, None)
        }
        SessionTarget::Ssh(target) => target_summary(
            ContextConnectionKind::Ssh,
            "SSH host",
            Some(target.host_id.clone()),
            None,
            Some(format!("ssh:{}", target.host_id.as_str())),
        ),
        SessionTarget::Telnet(target) => target_summary(
            ContextConnectionKind::Telnet,
            "Telnet target",
            None,
            None,
            Some(format!(
                "{}:{}",
                safe_display_text(&target.host),
                target.port
            )),
        ),
        SessionTarget::Serial(_) => {
            target_summary(ContextConnectionKind::Serial, "Serial target", None, None, None)
        }
        SessionTarget::Container(target) => target_summary(
            ContextConnectionKind::Container,
            "Container terminal",
            target.host_id.clone(),
            Some(safe_display_text(&target.container_id)),
            Some(format!("container:{}", target.container_id)),
        ),
    }
}

fn workspace_target_summary(target: &WorkspaceTargetRef) -> ContextTargetSummary {
    match target {
        WorkspaceTargetRef::Local { profile_id } => target_summary(
            ContextConnectionKind::Local,
            "Local terminal",
            None,
            None,
            profile_id
                .as_ref()
                .map(|profile| format!("profile:{profile}")),
        ),
        WorkspaceTargetRef::Ssh { host_id } => target_summary(
            ContextConnectionKind::Ssh,
            "SSH host",
            Some(host_id.clone()),
            None,
            Some(format!("ssh:{}", host_id.as_str())),
        ),
        WorkspaceTargetRef::Telnet { host_id } => target_summary(
            ContextConnectionKind::Telnet,
            "Telnet host",
            Some(host_id.clone()),
            None,
            Some(format!("telnet:{}", host_id.as_str())),
        ),
        WorkspaceTargetRef::Serial { host_id } => target_summary(
            ContextConnectionKind::Serial,
            "Serial configuration",
            Some(host_id.clone()),
            None,
            Some(format!("serial:{}", host_id.as_str())),
        ),
        WorkspaceTargetRef::DockerContainer {
            host_id,
            container_id,
            container_name,
            ..
        } => target_summary(
            ContextConnectionKind::Container,
            container_name
                .as_deref()
                .filter(|name| !name.trim().is_empty())
                .map(safe_display_text)
                .unwrap_or_else(|| "container".to_owned()),
            Some(host_id.clone()),
            Some(safe_display_text(container_id)),
            Some(format!("container:{}", container_id)),
        ),
        WorkspaceTargetRef::Unavailable { .. } => target_summary(
            ContextConnectionKind::Unsupported,
            "Target unavailable",
            None,
            None,
            None,
        ),
    }
}

fn tab_target_summary(tab: &WorkspaceSessionTab) -> Option<ContextTargetSummary> {
    match tab {
        WorkspaceSessionTab::FileWorkspace { target, .. }
        | WorkspaceSessionTab::WorkspaceFile { target, .. } => {
            Some(workspace_target_summary(target))
        }
        WorkspaceSessionTab::SftpTransfer {
            left_host_id,
            locked_left_host_id,
            right_host_id,
            ..
        } => {
            let host = locked_left_host_id
                .as_ref()
                .or(left_host_id.as_ref())
                .or(right_host_id.as_ref())?;
            Some(target_summary(
                ContextConnectionKind::FileWorkspace,
                "SFTP workspace",
                Some(host.clone()),
                None,
                Some(format!("sftp:{}", host.as_str())),
            ))
        }
        WorkspaceSessionTab::Terminal { .. }
        | WorkspaceSessionTab::Extension { .. }
        | WorkspaceSessionTab::Unsupported { .. } => None,
    }
}

fn tab_kind(tab: &WorkspaceSessionTab) -> ContextConnectionKind {
    match tab {
        WorkspaceSessionTab::Terminal { .. } => ContextConnectionKind::Terminal,
        WorkspaceSessionTab::SftpTransfer { .. }
        | WorkspaceSessionTab::FileWorkspace { .. }
        | WorkspaceSessionTab::WorkspaceFile { .. } => ContextConnectionKind::FileWorkspace,
        WorkspaceSessionTab::Extension { .. } | WorkspaceSessionTab::Unsupported { .. } => {
            ContextConnectionKind::Unsupported
        }
    }
}

fn pane_mode_kind(mode: WorkspacePaneMode) -> ContextConnectionKind {
    match mode {
        WorkspacePaneMode::Local => ContextConnectionKind::Local,
        WorkspacePaneMode::Ssh => ContextConnectionKind::Ssh,
        WorkspacePaneMode::Telnet => ContextConnectionKind::Telnet,
        WorkspacePaneMode::Serial => ContextConnectionKind::Serial,
        WorkspacePaneMode::Container => ContextConnectionKind::Container,
        WorkspacePaneMode::Preview => ContextConnectionKind::FileWorkspace,
    }
}

fn tab_machine_id(tab: &WorkspaceSessionTab) -> Option<&str> {
    match tab {
        WorkspaceSessionTab::Terminal { machine_id, .. }
        | WorkspaceSessionTab::SftpTransfer { machine_id, .. }
        | WorkspaceSessionTab::FileWorkspace { machine_id, .. }
        | WorkspaceSessionTab::WorkspaceFile { machine_id, .. } => Some(machine_id),
        WorkspaceSessionTab::Extension { .. } | WorkspaceSessionTab::Unsupported { .. } => None,
    }
}

fn target_live_metadata(
    target: &SessionTarget,
    persisted: &WorkspaceSessionPane,
) -> (Option<String>, Option<String>) {
    let cwd = match target {
        SessionTarget::Local(target) => target
            .working_directory
            .as_deref()
            .map(|path| safe_display_text(&path.to_string_lossy())),
        SessionTarget::Ssh(target) => target
            .working_directory
            .as_deref()
            .map(|path| safe_display_text(&path.to_string_lossy())),
        SessionTarget::Telnet(_) | SessionTarget::Serial(_) | SessionTarget::Container(_) => None,
    }
    .or_else(|| persisted_cwd(persisted));
    let shell = match target {
        SessionTarget::Local(target) => Path::new(&target.program)
            .file_name()
            .map(|name| safe_display_text(&name.to_string_lossy())),
        SessionTarget::Ssh(_) => persisted_shell(persisted),
        SessionTarget::Telnet(_) | SessionTarget::Serial(_) | SessionTarget::Container(_) => {
            persisted_shell(persisted)
        }
    };
    (cwd, shell)
}

fn persisted_cwd(pane: &WorkspaceSessionPane) -> Option<String> {
    pane.current_cwd
        .as_deref()
        .or(pane.cwd.as_deref())
        .filter(|path| !path.trim().is_empty())
        .map(safe_display_text)
}

fn persisted_shell(pane: &WorkspaceSessionPane) -> Option<String> {
    pane.shell
        .as_deref()
        .filter(|shell| !shell.trim().is_empty())
        .map(|shell| {
            Path::new(shell)
                .file_name()
                .map(|name| safe_display_text(&name.to_string_lossy()))
                .unwrap_or_else(|| safe_display_text(shell))
        })
}

fn active_tab_location(tab: Option<&WorkspaceSessionTab>) -> ContextLocationSummary {
    let path = match tab {
        Some(WorkspaceSessionTab::FileWorkspace { state, .. }) => {
            state.active_path().or_else(|| {
                state.items.iter().find_map(|item| match item {
                    FileWorkspaceItem::Directory { path, .. } => Some(path.as_str()),
                    FileWorkspaceItem::Document { .. } => None,
                })
            })
        }
        Some(WorkspaceSessionTab::WorkspaceFile { path, .. }) => Some(path.as_str()),
        Some(
            WorkspaceSessionTab::Terminal { .. }
            | WorkspaceSessionTab::SftpTransfer { .. }
            | WorkspaceSessionTab::Extension { .. }
            | WorkspaceSessionTab::Unsupported { .. },
        )
        | None => None,
    };
    if let Some(path) = path {
        return ContextLocationSummary {
            path: Some(safe_display_text(path)),
            source: ContextLocationSource::WorkspaceFile,
            confidence: ContextLocationConfidence::High,
        };
    }
    ContextLocationSummary {
        path: None,
        source: ContextLocationSource::Unavailable,
        confidence: ContextLocationConfidence::Unknown,
    }
}

fn pane_location(
    persisted: &WorkspaceSessionPane,
    pane: &ContextPaneSummary,
) -> ContextLocationSummary {
    if let Some(path) = pane.cwd.as_ref() {
        let source = if persisted
            .current_cwd
            .as_deref()
            .is_some_and(|current| current == path)
        {
            ContextLocationSource::PersistedCurrentDirectory
        } else {
            ContextLocationSource::ConfiguredStartDirectory
        };
        let confidence = match source {
            ContextLocationSource::PersistedCurrentDirectory => ContextLocationConfidence::Medium,
            ContextLocationSource::ConfiguredStartDirectory => ContextLocationConfidence::Low,
            _ => ContextLocationConfidence::Unknown,
        };
        return ContextLocationSummary {
            path: Some(path.clone()),
            source,
            confidence,
        };
    }
    ContextLocationSummary {
        path: None,
        source: ContextLocationSource::Unavailable,
        confidence: ContextLocationConfidence::Unknown,
    }
}

fn pane_phase_status(phase: RuntimePanePhase) -> ContextConnectionStatus {
    match phase {
        RuntimePanePhase::RestorePending => ContextConnectionStatus::Restoring,
        RuntimePanePhase::Ready => ContextConnectionStatus::Ready,
        RuntimePanePhase::RestoreFailed | RuntimePanePhase::CloseFailed => {
            ContextConnectionStatus::Failed
        }
        RuntimePanePhase::Closing => ContextConnectionStatus::Closing,
    }
}

fn runtime_summary(
    pane_count: usize,
    tab_count: usize,
    runtime: &super::workspace_runtime::WorkspaceRuntime,
) -> ContextRuntimeSummary {
    let mut summary = ContextRuntimeSummary {
        tab_count,
        pane_count,
        ..ContextRuntimeSummary::default()
    };
    for (_, pane) in runtime.panes() {
        match pane.phase {
            RuntimePanePhase::Ready => summary.ready_pane_count += 1,
            RuntimePanePhase::RestorePending | RuntimePanePhase::Closing => {
                summary.pending_pane_count += 1
            }
            RuntimePanePhase::RestoreFailed | RuntimePanePhase::CloseFailed => {
                summary.failed_pane_count += 1
            }
        }
    }
    summary
}

fn target_summary(
    kind: ContextConnectionKind,
    label: impl Into<String>,
    host_id: Option<HostId>,
    container_id: Option<String>,
    reference: Option<String>,
) -> ContextTargetSummary {
    ContextTargetSummary {
        kind,
        label: safe_display_text(&label.into()),
        host_id,
        container_id,
        reference: reference.map(|value| safe_display_text(&value)),
    }
}

fn safe_display_text(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .take(512)
        .collect()
}

#[cfg(test)]
#[path = "../../tests/unit/root_context_projection.rs"]
mod tests;
