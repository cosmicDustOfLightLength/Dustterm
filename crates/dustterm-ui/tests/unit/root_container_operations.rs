
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{
    identity::{HostId, PaneId, SessionId, TabId},
    operations::{ContainerRuntime, ContainerTarget},
    sessions::SessionOwner,
};

use super::container_context_allows_request;
use crate::features::operations::{ContainerPanelContext, ContainerPanelUnavailableReason};

fn host_context() -> ContainerPanelContext {
    ContainerPanelContext::Host {
        binding: UiSessionBinding {
            session_id: SessionId::new(),
            owner: SessionOwner::Ui {
                tab_id: TabId::new(),
                pane_id: PaneId::new(),
            },
            session_generation: 4,
        },
        host_id: Some(HostId::new()),
    }
}

fn workspace_host_context(tab_id: TabId, host_id: HostId) -> ContainerPanelContext {
    ContainerPanelContext::WorkspaceHost { tab_id, host_id }
}

#[test]
fn stale_menu_cannot_cross_session_generation_or_owner() {
    let original = host_context();
    assert!(container_context_allows_request(
        Some(&original),
        Some(&original),
        &original,
        true
    ));
    let mut changed = original.clone();
    if let ContainerPanelContext::Host { binding, .. } = &mut changed {
        binding.session_generation += 1;
    }
    assert!(!container_context_allows_request(
        Some(&original),
        Some(&original),
        &changed,
        true
    ));
    assert!(!container_context_allows_request(
        Some(&changed),
        Some(&original),
        &changed,
        true
    ));
    let mut changed = original.clone();
    if let ContainerPanelContext::Host { binding, .. } = &mut changed {
        binding.owner = SessionOwner::Ui {
            tab_id: TabId::new(),
            pane_id: PaneId::new(),
        };
    }
    assert!(!container_context_allows_request(
        Some(&original),
        Some(&original),
        &changed,
        true
    ));
}

#[test]
fn container_info_can_read_but_cannot_execute_host_actions() {
    let ContainerPanelContext::Host { binding, host_id } = host_context() else {
        unreachable!()
    };
    let info = ContainerPanelContext::ContainerInfo {
        binding,
        target: ContainerTarget {
            host_id,
            runtime: ContainerRuntime::Podman,
            container_id: "original-container".into(),
        },
        terminal_running: false,
    };
    assert!(container_context_allows_request(
        Some(&info),
        Some(&info),
        &info,
        false
    ));
    assert!(!container_context_allows_request(
        Some(&info),
        Some(&info),
        &info,
        true
    ));
    let mut other = info.clone();
    if let ContainerPanelContext::ContainerInfo { target, .. } = &mut other {
        target.container_id = "another-container".into();
    }
    assert!(!container_context_allows_request(
        Some(&info),
        Some(&info),
        &other,
        false
    ));
}

#[test]
fn absent_or_unavailable_context_never_admits_panel_requests() {
    let unavailable = ContainerPanelContext::Unavailable {
        reason: ContainerPanelUnavailableReason::NotReady,
    };
    let host = host_context();
    assert!(!container_context_allows_request(
        Some(&unavailable),
        Some(&unavailable),
        &unavailable,
        false
    ));
    assert!(!container_context_allows_request(
        None,
        Some(&host),
        &host,
        true
    ));
    assert!(!container_context_allows_request(
        Some(&host),
        None,
        &host,
        true
    ));
    assert!(!container_context_allows_request(None, None, &host, true));
}

#[test]
fn workspace_host_request_gate_requires_exact_tab_and_host() {
    let tab_id = TabId::new();
    let host_id = HostId::new();
    let original = workspace_host_context(tab_id.clone(), host_id.clone());

    assert!(container_context_allows_request(
        Some(&original),
        Some(&original),
        &original,
        true
    ));
    let other_tab = workspace_host_context(TabId::new(), host_id.clone());
    assert!(!container_context_allows_request(
        Some(&original),
        Some(&original),
        &other_tab,
        true
    ));
    let other_host = workspace_host_context(tab_id, HostId::new());
    assert!(!container_context_allows_request(
        Some(&original),
        Some(&original),
        &other_host,
        true
    ));
}
