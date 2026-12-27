//! Target of the container tool in the right panel.

use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{
    identity::{HostId, TabId},
    operations::{ContainerRuntime, ContainerTarget},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerPanelUnavailableReason {
    NoTerminal,
    NotReady,
    TerminalEnded,
    TargetMismatch,
    UnsupportedProtocol,
}

impl ContainerPanelUnavailableReason {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::NoTerminal => "No SSH host is available for container management.",
            Self::NotReady => "The current terminal is not ready.",
            Self::TerminalEnded => "The SSH host connection has ended.",
            Self::TargetMismatch => "The active terminal does not match the container SSH host.",
            Self::UnsupportedProtocol => {
                "Containers are supported only on SSH hosts using Docker and Podman."
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContainerPanelContext {
    Unavailable {
        reason: ContainerPanelUnavailableReason,
    },
    Host {
        binding: UiSessionBinding,
        host_id: Option<HostId>,
    },
    WorkspaceHost {
        tab_id: TabId,
        host_id: HostId,
    },
    ContainerInfo {
        binding: UiSessionBinding,
        target: ContainerTarget,
        terminal_running: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContainerReadKind {
    Inspect,
    Stats,
    Logs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContainerPanelActionTicket {
    pub(super) context: Option<ContainerPanelContext>,
    pub(super) runtime: ContainerRuntime,
    pub(super) generation: u64,
    pub(super) target: Option<ContainerTarget>,
}

pub(super) fn same_container_info_identity(
    current: &ContainerPanelContext,
    next: &ContainerPanelContext,
) -> bool {
    matches!(
        (current, next),
        (
            ContainerPanelContext::ContainerInfo {
                binding: current_binding,
                target: current_target,
                ..
            },
            ContainerPanelContext::ContainerInfo {
                binding: next_binding,
                target: next_target,
                ..
            }
        ) if current_binding == next_binding && current_target == next_target
    )
}

pub(super) fn same_read_context_scope(
    current: Option<&ContainerPanelContext>,
    expected: Option<&ContainerPanelContext>,
) -> bool {
    match (current, expected) {
        (None, None) => true,
        (Some(current), Some(expected)) => {
            current == expected
                || same_container_info_identity(current, expected)
                || same_host_context_scope(current, expected)
        }
        _ => false,
    }
}

pub(super) fn same_host_context_scope(
    current: &ContainerPanelContext,
    expected: &ContainerPanelContext,
) -> bool {
    match (current, expected) {
        (
            ContainerPanelContext::Host {
                host_id: current, ..
            },
            ContainerPanelContext::Host {
                host_id: expected, ..
            },
        ) => current == expected,
        (
            ContainerPanelContext::Host {
                host_id: Some(current),
                ..
            },
            ContainerPanelContext::WorkspaceHost {
                host_id: expected, ..
            },
        )
        | (
            ContainerPanelContext::WorkspaceHost {
                host_id: current, ..
            },
            ContainerPanelContext::Host {
                host_id: Some(expected),
                ..
            },
        ) => current == expected,
        (
            ContainerPanelContext::WorkspaceHost {
                host_id: current, ..
            },
            ContainerPanelContext::WorkspaceHost {
                host_id: expected, ..
            },
        ) => current == expected,
        _ => false,
    }
}

pub(super) fn host_context_matches_target(
    context: &ContainerPanelContext,
    host_id: Option<&HostId>,
    runtime: ContainerRuntime,
    target: &ContainerTarget,
) -> bool {
    let context_matches = match context {
        ContainerPanelContext::Host { host_id: bound, .. } => bound.as_ref() == host_id,
        ContainerPanelContext::WorkspaceHost { host_id: bound, .. } => Some(bound) == host_id,
        _ => false,
    };
    context_matches && target.host_id.as_ref() == host_id && target.runtime == runtime
}

#[cfg(test)]
#[path = "../../../tests/unit/operations_container_panel.rs"]
mod tests;
