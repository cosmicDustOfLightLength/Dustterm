
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use dustterm_application::{
    AppResult, platform::external_launch::ExternalTargetLeaseOwner,
    workspace::WorkspaceSessionSnapshot,
};
use dustterm_domain::{files::RemotePath, identity::HostId};

use super::*;
use crate::root::workspace_files::WorkspaceFileRuntime;

#[derive(Default)]
struct LeaseOwner {
    scopes: AtomicUsize,
}

impl ExternalTargetLeaseOwner for LeaseOwner {
    fn retain_scope(&self, _: &HostId) -> AppResult<()> {
        self.scopes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn release_scope(&self, _: &HostId) {
        self.scopes.fetch_sub(1, Ordering::SeqCst);
    }
}

fn empty_snapshot() -> WorkspaceSessionSnapshot {
    WorkspaceSessionSnapshot {
        text_zoom: Default::default(),
        pinned_containers: Vec::new(),
        active_tab_id: None,
        focused_pane_id: None,
        selected_machine_id: None,
        terminal_tabs: Vec::new(),
        terminal_panes: Vec::new(),
        tab_groups: BTreeMap::new(),
    }
}

#[test]
fn same_filename_on_distinct_hosts_has_distinct_navigation_target() {
    let first = FileEndpoint::Remote {
        host_id: HostId::parse("host-a").unwrap(),
        path: RemotePath::parse("/srv/app.txt").unwrap(),
    };
    let second = FileEndpoint::Remote {
        host_id: HostId::parse("host-b").unwrap(),
        path: RemotePath::parse("/srv/app.txt").unwrap(),
    };
    let (first_tab, _) = file_navigation_descriptor(&first, None).unwrap();
    let (second_tab, _) = file_navigation_descriptor(&second, None).unwrap();
    let id = first_tab.id().clone();
    let mut runtime = WorkspaceFileRuntime::from_snapshot(&empty_snapshot());
    assert!(runtime.register_open_file_tab(first_tab, first.clone(), None, false));
    assert_eq!(runtime.tab_for_endpoint(&first), Some(id.clone()));
    assert_eq!(runtime.tab_for_endpoint(&second), None);
    assert!(runtime.register_open_file_tab(second_tab, second.clone(), None, false));
    assert_ne!(
        runtime.tab_for_endpoint(&first),
        runtime.tab_for_endpoint(&second)
    );
    assert!(
        runtime.ready_file_endpoints().is_empty(),
    );
    let (directory, lease) = runtime.file_browser_target(&id).unwrap();
    assert_eq!(
        directory,
        FileEndpoint::Remote {
            host_id: HostId::parse("host-a").unwrap(),
            path: RemotePath::parse("/srv").unwrap(),
        },
    );
    assert!(lease.is_none());
}

#[test]
fn local_file_keeps_its_parent_available_for_continuous_browsing() {
    let parent = std::env::temp_dir().join("dustterm-file-navigation");
    let endpoint = FileEndpoint::Local {
        path: parent.join("document.txt"),
    };
    let (tab, transient) = file_navigation_descriptor(&endpoint, None).unwrap();
    let id = tab.id().clone();
    let mut runtime = WorkspaceFileRuntime::from_snapshot(&empty_snapshot());
    assert!(runtime.register_open_file_tab(tab, endpoint, None, transient));
    let (directory, lease) = runtime.file_browser_target(&id).unwrap();
    assert_eq!(directory, FileEndpoint::Local { path: parent });
    assert!(lease.is_none());
    assert!(runtime.file_browser_target(&TabId::new()).is_none());
}

#[test]
fn posix_file_navigation_preserves_backslash_in_title() {
    let path = RemotePath::parse(r"/srv/backup\2026.txt").unwrap();
    let endpoints = [
        FileEndpoint::Remote {
            host_id: HostId::parse("host-a").unwrap(),
            path: path.clone(),
        },
        FileEndpoint::Container {
            host_id: None,
            runtime: ContainerRuntime::Docker,
            container_id: "container-a".into(),
            path,
        },
    ];
    for endpoint in endpoints {
        let (tab, _) = file_navigation_descriptor(&endpoint, None).unwrap();
        assert_eq!(tab.title(), r"backup\2026.txt");
        let WorkspaceSessionTab::WorkspaceFile { path, .. } = tab else {
            panic!("expected file tab");
        };
        assert_eq!(path, r"/srv/backup\2026.txt");
    }
}

#[test]
fn external_file_requires_its_exact_target_lease() {
    let endpoint = FileEndpoint::Remote {
        host_id: HostId::parse("external:one").unwrap(),
        path: RemotePath::parse("/tmp/a.txt").unwrap(),
    };
    assert!(file_navigation_descriptor(&endpoint, None).is_err());
    let owner = Arc::new(LeaseOwner {
        scopes: AtomicUsize::new(1),
    });
    let wrong =
        ExternalTargetLease::new_registered(HostId::parse("external:two").unwrap(), owner).unwrap();
    assert!(file_navigation_descriptor(&endpoint, Some(&wrong)).is_err());
}

#[test]
fn transient_file_owns_a_scope_after_source_terminal_closes() {
    let owner = Arc::new(LeaseOwner {
        scopes: AtomicUsize::new(1),
    });
    let host_id = HostId::parse("external:one").unwrap();
    let terminal = ExternalTargetLease::new_registered(host_id.clone(), owner.clone()).unwrap();
    let file_lease = terminal.retain().unwrap();
    let endpoint = FileEndpoint::Remote {
        host_id,
        path: RemotePath::parse("/tmp/a.txt").unwrap(),
    };
    let (tab, transient) = file_navigation_descriptor(&endpoint, Some(&file_lease)).unwrap();
    assert!(transient);
    let id = tab.id().clone();
    let mut runtime = WorkspaceFileRuntime::from_snapshot(&empty_snapshot());
    assert!(runtime.register_open_file_tab(tab, endpoint, Some(file_lease), transient));
    drop(terminal);
    assert_eq!(owner.scopes.load(Ordering::SeqCst), 1);
    assert!(runtime.transient_tab_ids().contains(&id));
    let (directory, browser_lease) = runtime.file_browser_target(&id).unwrap();
    assert_eq!(
        directory,
        FileEndpoint::Remote {
            host_id: HostId::parse("external:one").unwrap(),
            path: RemotePath::parse("/tmp").unwrap(),
        }
    );
    let browser_lease = browser_lease.unwrap().retain().unwrap();
    assert_eq!(owner.scopes.load(Ordering::SeqCst), 2);
    drop(runtime);
    assert_eq!(owner.scopes.load(Ordering::SeqCst), 1);
    drop(browser_lease);
    assert_eq!(owner.scopes.load(Ordering::SeqCst), 0);
}

#[test]
fn local_container_file_is_transient_and_cannot_be_restored_as_local_disk() {
    let endpoint = FileEndpoint::Container {
        host_id: None,
        runtime: ContainerRuntime::Docker,
        container_id: "container-a".into(),
        path: RemotePath::parse("/etc/app.txt").unwrap(),
    };
    let (tab, transient) = file_navigation_descriptor(&endpoint, None).unwrap();
    assert!(transient);
    let mut snapshot = empty_snapshot();
    snapshot.active_tab_id = Some(tab.id().clone());
    snapshot.terminal_tabs.push(tab.clone());
    let mut runtime = WorkspaceFileRuntime::from_snapshot(&empty_snapshot());
    let id = tab.id().clone();
    assert!(runtime.register_open_file_tab(tab, endpoint, None, transient));
    assert!(
        runtime.file_browser_target(&id).is_none(),
    );
    let persisted = crate::root::workspace_transient::without_transient_resources(
        &snapshot,
        &runtime.transient_tab_ids(),
        &Default::default(),
    )
    .unwrap();
    assert!(persisted.terminal_tabs.is_empty());
    assert_eq!(persisted.active_tab_id, None);
}
