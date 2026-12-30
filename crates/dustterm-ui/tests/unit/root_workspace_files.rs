//! Workspace file restore tests cover typed target mapping without real filesystem or network IO.

use std::{collections::BTreeMap, ffi::OsString, path::Path};

use gpui_kit::{App, Entity};
use dustterm_application::{
    AppError, AppResult,
    platform::external_launch::ExternalTargetLease,
    workspace::{
        WorkspaceContainerRuntime, WorkspaceFileAccess, WorkspaceFileSource, WorkspaceSessionPane,
        WorkspaceSessionSnapshot, WorkspaceSessionTab, WorkspaceTargetRef,
        WorkspaceTargetUnavailableReason,
    },
};
use dustterm_domain::{
    files::{ContainerRuntime, FileEndpoint, RemotePath},
    identity::{HostId, TabId},
};

use crate::features::{
    editor::{EditorTabProjection, EditorWorkspaceProjection, FileEditorWorkspace},
    workspace_controller::WorkspaceController,
};
use crate::root::workspace_files::{
    FilesWorkspaceSelection, WorkspaceFileRestoreIssue, WorkspaceFileRestoreState,
    WorkspaceFileRuntime, editor_projection_contains_endpoint, sftp_transfer_endpoints,
    sftp_transfer_tab_for_host, should_return_to_terminal_after_editor_close,
    update_sftp_transfer_descriptor, workspace_file_action_endpoint, workspace_file_endpoint_parts,
    workspace_file_full_path,
};
use crate::root::{
    CenterPanel, TerminalTargetRequest, is_generated_terminal_pane_title, terminal_tab_title,
};

impl WorkspaceFileRuntime {
    pub(in crate::root) fn register_pending_compose_yaml_tab(
        &mut self,
        tab: WorkspaceSessionTab,
    ) -> bool {
        if !matches!(
            &tab,
            WorkspaceSessionTab::WorkspaceFile {
                access: WorkspaceFileAccess::Readonly,
                source: WorkspaceFileSource::ComposeYaml,
                ..
            }
        ) {
            return false;
        }
        self.register_pending_file_tab(tab)
    }

    pub(in crate::root) fn register_open_file_tab(
        &mut self,
        tab: WorkspaceSessionTab,
        endpoint: FileEndpoint,
        external_target_lease: Option<ExternalTargetLease>,
        transient: bool,
    ) -> bool {
        let id = tab.id().clone();
        if !self.register_pending_file_tab(tab) {
            return false;
        }
        if let Some(runtime) = self.tabs.get_mut(&id) {
            runtime.endpoint = Some(endpoint);
            runtime.external_target_lease = external_target_lease;
            runtime.transient = transient;
        }
        true
    }

    pub(in crate::root) fn restrict_file_to_readonly(
        &mut self,
        controller: &mut WorkspaceController,
        editor: &Entity<FileEditorWorkspace>,
        tab_id: &TabId,
        endpoint: &FileEndpoint,
        cx: &mut App,
    ) -> AppResult<bool> {
        let runtime = self
            .tabs
            .get_mut(tab_id)
            .ok_or_else(|| AppError::not_found("The workspace file tab does not exist"))?;
        if !runtime.matches_file_endpoint(endpoint) {
            return Err(AppError::conflict("Test text"));
        }
        let WorkspaceSessionTab::WorkspaceFile {
            target: runtime_target,
            path: runtime_path,
            source: runtime_source,
            access: runtime_access,
            ..
        } = &mut runtime.tab
        else {
            return Err(AppError::conflict("Test text 2"));
        };
        let original = controller.snapshot().clone();
        let mut candidate = original.clone();
        let Some(WorkspaceSessionTab::WorkspaceFile {
            target,
            path,
            source,
            access,
            ..
        }) = candidate
            .terminal_tabs
            .iter_mut()
            .find(|tab| tab.id() == tab_id)
        else {
            return Err(AppError::conflict("Test text 3"));
        };
        if target != runtime_target
            || path != runtime_path
            || source != runtime_source
            || access != runtime_access
        {
            return Err(AppError::conflict("Test text 4"));
        }
        let changed = *access != WorkspaceFileAccess::Readonly;
        *access = WorkspaceFileAccess::Readonly;

        controller.synchronize_snapshot(original)?;
        editor.update(cx, |workspace, cx| {
            let old_policy = workspace.workspace_file_readonly_before_restriction(endpoint, cx)?;
            if old_policy == Some(false) {
                workspace.set_workspace_file_readonly(endpoint, true, cx)?;
            }
            if let Err(error) = controller.synchronize_snapshot(candidate) {
                if old_policy == Some(false) {
                    workspace
                        .set_workspace_file_readonly(endpoint, false, cx)
                        .map_err(|_| AppError::conflict("Test text 5"))?;
                }
                return Err(error);
            }
            *runtime_access = WorkspaceFileAccess::Readonly;
            Ok(changed)
        })
    }

    pub(crate) fn pending_transfer_endpoints(
        &self,
        tab_id: &TabId,
    ) -> Option<(FileEndpoint, Option<FileEndpoint>)> {
        self.tabs.get(tab_id)?.pending_transfer_endpoints.clone()
    }
}

#[test]
fn closing_selected_transfer_follows_confirmed_surviving_tab() {
    let closed_id = TabId::new();
    let survivor_id = TabId::new();
    let host_id = HostId::new();
    let tab = sftp_transfer_tab_for_host(
        survivor_id.clone(),
        host_id,
        None,
        &RemotePath::parse("/srv").expect("valid path"),
        "transfer",
    );
    let mut selection = FilesWorkspaceSelection::TransferTab(closed_id.clone());
    selection.reconcile_removed_tab(&closed_id, Some(&snapshot_with_tabs(vec![tab])));
    assert_eq!(selection, FilesWorkspaceSelection::TransferTab(survivor_id));
}

#[test]
fn closing_selected_transfer_falls_back_to_workbench_without_transfer_successor() {
    let closed_id = TabId::new();
    for snapshot in [
        snapshot_with_tabs(vec![]),
        snapshot_with_tabs(vec![local_workspace_file(
            TabId::new(),
            WorkspaceFileAccess::Editable,
        )]),
    ] {
        let mut selection = FilesWorkspaceSelection::TransferTab(closed_id.clone());
        selection.reconcile_removed_tab(&closed_id, Some(&snapshot));
        assert_eq!(selection, FilesWorkspaceSelection::Workbench);
    }
}

#[test]
fn closing_background_transfer_preserves_explicit_files_surface() {
    let closed_id = TabId::new();
    for selected in [
        FilesWorkspaceSelection::Workbench,
        FilesWorkspaceSelection::TransferTab(TabId::new()),
    ] {
        let mut selection = selected.clone();
        selection.reconcile_removed_tab(&closed_id, Some(&snapshot_with_tabs(vec![])));
        assert_eq!(selection, selected);
    }
}

#[test]
fn workspace_file_action_requires_exact_ready_tab_endpoint() {
    let id = TabId::parse("file-tab-ready").expect("valid file tab id");
    let tab = local_workspace_file(id.clone(), WorkspaceFileAccess::Editable);
    let endpoint = FileEndpoint::Local {
        path: "C:/workspace/notes.txt".into(),
    };
    let mut runtime = WorkspaceFileRuntime::from_snapshot(&snapshot_with_tabs(vec![tab.clone()]));
    assert_eq!(
        workspace_file_action_endpoint(&id, Some(&tab), &runtime),
        None
    );

    runtime.set_result(&id, Ok(Some(endpoint.clone())));
    assert_eq!(
        workspace_file_action_endpoint(&id, Some(&tab), &runtime),
        Some(endpoint.clone())
    );

    let other_id = TabId::new();
    assert_eq!(
        workspace_file_action_endpoint(&other_id, Some(&tab), &runtime),
        None
    );
    let mut changed_tab = tab.clone();
    if let WorkspaceSessionTab::WorkspaceFile { path, .. } = &mut changed_tab {
        *path = "C:/workspace/renamed.txt".to_owned();
    }
    assert_eq!(
        workspace_file_action_endpoint(&id, Some(&changed_tab), &runtime),
        None
    );
}

#[test]
fn workspace_file_full_path_copies_path_without_target_identity() {
    let local = FileEndpoint::Local {
        path: "C:/workspace/notes.txt".into(),
    };
    assert_eq!(
        workspace_file_full_path(&local).as_deref(),
        Some("C:/workspace/notes.txt")
    );
    let remote = FileEndpoint::Remote {
        host_id: HostId::parse("ssh-host-1").expect("valid test host id"),
        path: RemotePath::parse("/srv/app/notes.txt").expect("valid remote path"),
    };
    assert_eq!(
        workspace_file_full_path(&remote).as_deref(),
        Some("/srv/app/notes.txt")
    );
}

#[test]
fn terminal_tab_title_uses_localized_default_and_explicit_host_alias() {
    assert_eq!(
        terminal_tab_title(&TerminalTargetRequest::ProfileDefaultLocal, None),
        crate::locale::text("Local terminal")
    );

    let profile_title = terminal_tab_title(
        &TerminalTargetRequest::ProfileDefaultLocal,
        Some(gpui_kit::SharedString::from("PowerShell 7")),
    );
    assert_eq!(profile_title.to_string(), "PowerShell 7");

    let host_id = HostId::parse("ssh-host-1").expect("valid test host id");
    let target = TerminalTargetRequest::ExplicitHost {
        host_id: host_id.clone(),
        target: dustterm_domain::sessions::SessionTarget::Ssh(
            dustterm_domain::sessions::SshSessionTarget {
                host_id,
                working_directory: None,
                command: None,
            },
        ),
    };
    assert_eq!(
        terminal_tab_title(&target, Some(gpui_kit::SharedString::from("Fixture host"))).to_string(),
        "Fixture host"
    );
}

#[test]
fn localized_local_tab_title_keeps_shell_pane_title() {
    let target = dustterm_domain::sessions::SessionTarget::Local(
        dustterm_domain::sessions::LocalSessionTarget {
            program: OsString::from("pwsh.exe"),
            args: Vec::new(),
            working_directory: None,
            environment: BTreeMap::new(),
        },
    );

    assert!(is_generated_terminal_pane_title("Local terminal", Some(&target)));
    assert!(is_generated_terminal_pane_title(
        "Local terminal",
        Some(&target)
    ));
    assert!(!is_generated_terminal_pane_title(
        "Shell tools",
        Some(&target)
    ));
}

fn snapshot_with_tabs(tabs: Vec<WorkspaceSessionTab>) -> WorkspaceSessionSnapshot {
    WorkspaceSessionSnapshot {
        text_zoom: Default::default(),
        pinned_containers: Vec::new(),
        active_tab_id: tabs.first().map(|tab| tab.id().clone()),
        focused_pane_id: None,
        selected_machine_id: None,
        terminal_tabs: tabs,
        terminal_panes: Vec::<WorkspaceSessionPane>::new(),
        tab_groups: BTreeMap::new(),
    }
}

fn local_workspace_file(id: TabId, access: WorkspaceFileAccess) -> WorkspaceSessionTab {
    WorkspaceSessionTab::WorkspaceFile {
        id,
        tab_group_id: None,
        title: "notes".to_owned(),
        machine_id: "local".to_owned(),
        target: WorkspaceTargetRef::Local { profile_id: None },
        path: "C:/workspace/notes.txt".to_owned(),
        root_path: None,
        access,
        source: WorkspaceFileSource::Local,
    }
}

#[test]
fn new_compose_yaml_tab_retains_readonly_policy_and_rejects_duplicate_registration() {
    let mut runtime = WorkspaceFileRuntime::from_snapshot(&snapshot_with_tabs(Vec::new()));
    let id = TabId::new();
    let mut tab = local_workspace_file(id.clone(), WorkspaceFileAccess::Readonly);
    if let WorkspaceSessionTab::WorkspaceFile { source, .. } = &mut tab {
        *source = WorkspaceFileSource::ComposeYaml;
    }
    assert!(runtime.register_pending_compose_yaml_tab(tab.clone()));
    assert!(!runtime.register_pending_compose_yaml_tab(tab));
    assert_eq!(
        runtime.restore_state(&id),
        Some(&WorkspaceFileRestoreState::Pending)
    );
    assert!(
        runtime.workspace_file_requires_readonly(&FileEndpoint::Local {
            path: "C:/workspace/notes.txt".into(),
        })
    );
}

#[test]
fn compose_yaml_registration_rejects_editable_or_non_compose_descriptors() {
    let mut runtime = WorkspaceFileRuntime::from_snapshot(&snapshot_with_tabs(Vec::new()));
    let mut editable = local_workspace_file(TabId::new(), WorkspaceFileAccess::Editable);
    if let WorkspaceSessionTab::WorkspaceFile { source, .. } = &mut editable {
        *source = WorkspaceFileSource::ComposeYaml;
    }
    assert!(!runtime.register_pending_compose_yaml_tab(editable));
    assert!(
        !runtime.register_pending_compose_yaml_tab(local_workspace_file(
            TabId::new(),
            WorkspaceFileAccess::Readonly,
        ))
    );
    assert!(runtime.pending_tab_ids().is_empty());
}

#[test]
fn workspace_file_ssh_target_maps_to_remote_endpoint() {
    let host_id = HostId::parse("ssh-host-1").expect("valid test host id");
    let endpoint = workspace_file_endpoint_parts(
        &WorkspaceTargetRef::Ssh {
            host_id: host_id.clone(),
        },
        "/srv/app/config.toml",
        WorkspaceFileSource::Sftp,
    )
    .expect("valid SSH file target");

    assert_eq!(
        endpoint,
        FileEndpoint::Remote {
            host_id,
            path: RemotePath::parse("/srv/app/config.toml").expect("valid remote path"),
        }
    );
}

#[test]
fn workspace_file_container_target_preserves_podman_runtime() {
    let host_id = HostId::parse("ssh-host-1").expect("valid test host id");
    let endpoint = workspace_file_endpoint_parts(
        &WorkspaceTargetRef::DockerContainer {
            host_id: host_id.clone(),
            container_id: "container-7".to_owned(),
            runtime: WorkspaceContainerRuntime::Podman,
            container_name: Some("api".to_owned()),
            user: None,
            workdir: None,
        },
        "/etc/app/config.toml",
        WorkspaceFileSource::Container,
    )
    .expect("valid container file target");

    assert_eq!(
        endpoint,
        FileEndpoint::Container {
            host_id: Some(host_id),
            runtime: ContainerRuntime::Podman,
            container_id: "container-7".to_owned(),
            path: RemotePath::parse("/etc/app/config.toml").expect("valid container path"),
        }
    );
}

#[test]
fn unavailable_and_external_targets_are_rejected() {
    let unavailable = WorkspaceTargetRef::Unavailable {
        raw: serde_json::json!({ "kind": "ssh" }),
        reason: WorkspaceTargetUnavailableReason::InvalidHostId,
    };
    assert_eq!(
        workspace_file_endpoint_parts(&unavailable, "/tmp/notes.txt", WorkspaceFileSource::Sftp,),
        Err(WorkspaceFileRestoreIssue::Unavailable(
            WorkspaceTargetUnavailableReason::InvalidHostId
        ))
    );

    assert_eq!(
        workspace_file_endpoint_parts(
            &WorkspaceTargetRef::Telnet {
                host_id: HostId::parse("telnet-host-1").expect("valid test host id"),
            },
            "/tmp/notes.txt",
            WorkspaceFileSource::Sftp,
        ),
        Err(WorkspaceFileRestoreIssue::UnsupportedTarget)
    );

    let external_id = HostId::parse("external:session-1").expect("valid opaque test id");
    assert_eq!(
        workspace_file_endpoint_parts(
            &WorkspaceTargetRef::Ssh {
                host_id: external_id,
            },
            "/tmp/notes.txt",
            WorkspaceFileSource::Sftp,
        ),
        Err(WorkspaceFileRestoreIssue::ExternalTarget)
    );
}

#[test]
fn sftp_transfer_restores_both_endpoints_and_selection() {
    let previous_left = HostId::parse("previous-left").expect("valid test host id");
    let locked_left = HostId::parse("locked-left").expect("valid test host id");
    let right_host = HostId::parse("right-host").expect("valid test host id");
    let tab = WorkspaceSessionTab::SftpTransfer {
        id: TabId::new(),
        tab_group_id: None,
        title: "SFTP".to_owned(),
        machine_id: "legacy-machine".to_owned(),
        left_host_id: Some(previous_left),
        locked_left_host_id: Some(locked_left.clone()),
        right_host_id: Some(right_host.clone()),
        external_launch_id: None,
        initial_left_path: None,
        initial_right_path: Some("/srv/releases".to_owned()),
        initial_right_selection: Some("release.tar".to_owned()),
    };

    let endpoints =
        sftp_transfer_endpoints(&tab, Path::new("C:/workspace")).expect("persisted SFTP endpoints");

    assert_eq!(
        endpoints.left,
        FileEndpoint::Remote {
            host_id: locked_left.clone(),
            path: RemotePath::parse("/").expect("root path"),
        }
    );
    assert_eq!(
        endpoints.right,
        Some(FileEndpoint::Remote {
            host_id: right_host,
            path: RemotePath::parse("/srv/releases").expect("right path"),
        })
    );
    assert_eq!(endpoints.locked_left_host_id, Some(locked_left));
    assert_eq!(
        endpoints.initial_right_selection.as_deref(),
        Some("release.tar")
    );
}

#[test]
fn new_host_transfer_tab_preserves_exact_host_path_and_pending_tab_identity() {
    let tab_id = TabId::parse("new-transfer-tab").expect("valid tab id");
    let host_id = HostId::parse("requested-ssh-host").expect("valid host id");
    let remote_path = RemotePath::parse("/srv/releases").expect("valid remote path");
    let tab = sftp_transfer_tab_for_host(
        tab_id.clone(),
        host_id.clone(),
        Some("C:/Users/example/Downloads".to_owned()),
        &remote_path,
        "Transfer · Build host",
    );
    let WorkspaceSessionTab::SftpTransfer {
        right_host_id,
        initial_left_path,
        initial_right_path,
        left_host_id,
        locked_left_host_id,
        external_launch_id,
        ..
    } = &tab
    else {
        panic!("new host transfer must use the existing SftpTransfer descriptor");
    };
    assert_eq!(right_host_id.as_ref(), Some(&host_id));
    assert_eq!(
        initial_left_path.as_deref(),
        Some("C:/Users/example/Downloads")
    );
    assert_eq!(initial_right_path.as_deref(), Some("/srv/releases"));
    assert!(left_host_id.is_none());
    assert!(locked_left_host_id.is_none());
    assert!(external_launch_id.is_none());

    let existing_id = TabId::parse("existing-transfer-tab").expect("valid existing tab id");
    let existing = sftp_transfer_tab_for_host(
        existing_id.clone(),
        HostId::parse("existing-ssh-host").expect("valid existing host id"),
        None,
        &RemotePath::parse("/").expect("valid root path"),
        "Existing transfer",
    );
    let mut runtime = WorkspaceFileRuntime::from_snapshot(&snapshot_with_tabs(vec![existing]));
    assert!(runtime.register_pending_sftp_transfer_tab(tab.clone()));
    assert_eq!(
        runtime.pending_tab_ids(),
        vec![existing_id.clone(), tab_id.clone()]
    );
    assert_eq!(
        runtime.restore_state(&tab_id),
        Some(&WorkspaceFileRestoreState::Pending)
    );
    assert!(!runtime.register_pending_sftp_transfer_tab(tab));
    assert_eq!(runtime.pending_tab_ids(), vec![existing_id, tab_id]);
}

#[test]
fn sftp_transfer_local_path_and_ephemeral_target_are_handled_explicitly() {
    let local_tab = WorkspaceSessionTab::SftpTransfer {
        id: TabId::new(),
        tab_group_id: None,
        title: "Local transfer".to_owned(),
        machine_id: "legacy-machine".to_owned(),
        left_host_id: None,
        locked_left_host_id: None,
        right_host_id: Some(HostId::parse("right-host").expect("valid test host id")),
        external_launch_id: None,
        initial_left_path: Some("C:/Users/alice/Downloads".to_owned()),
        initial_right_path: Some("C:/downloads".to_owned()),
        initial_right_selection: None,
    };
    let local = sftp_transfer_endpoints(&local_tab, Path::new("C:/workspace"))
        .expect("local left endpoint and remote right endpoint");
    assert_eq!(
        local.left,
        FileEndpoint::Local {
            path: "C:/Users/alice/Downloads".into()
        }
    );

    let local_pair_tab = WorkspaceSessionTab::SftpTransfer {
        id: TabId::new(),
        tab_group_id: None,
        title: "Local transfer".to_owned(),
        machine_id: "sftp-transfer".to_owned(),
        left_host_id: None,
        locked_left_host_id: None,
        right_host_id: None,
        external_launch_id: None,
        initial_left_path: None,
        initial_right_path: None,
        initial_right_selection: None,
    };
    let local_pair = sftp_transfer_endpoints(&local_pair_tab, Path::new("C:/workspace"))
        .expect("hostless transfer workspace keeps an unselected right side");
    assert_eq!(
        local_pair.left,
        FileEndpoint::Local {
            path: "C:/workspace".into()
        }
    );
    assert_eq!(local_pair.right, None);

    let external_tab = WorkspaceSessionTab::SftpTransfer {
        id: TabId::new(),
        tab_group_id: None,
        title: "Transient".to_owned(),
        machine_id: "external:session-1".to_owned(),
        left_host_id: None,
        locked_left_host_id: None,
        right_host_id: None,
        external_launch_id: Some("launch-1".to_owned()),
        initial_left_path: None,
        initial_right_path: None,
        initial_right_selection: None,
    };
    assert_eq!(
        sftp_transfer_endpoints(&external_tab, Path::new("C:/workspace")),
        Err(WorkspaceFileRestoreIssue::ExternalTarget)
    );
}

#[test]
fn transfer_descriptor_roundtrips_local_remote_and_unselected_targets() {
    let left_host = HostId::parse("new-left").expect("valid host");
    let old_host = HostId::parse("old-left").expect("valid host");
    let right_host = HostId::parse("new-right").expect("valid host");
    let mut tab = WorkspaceSessionTab::SftpTransfer {
        id: TabId::new(),
        tab_group_id: None,
        title: "My transfer".to_owned(),
        machine_id: "old-left".to_owned(),
        left_host_id: None,
        locked_left_host_id: Some(old_host),
        right_host_id: Some(right_host.clone()),
        external_launch_id: None,
        initial_left_path: Some("/old".to_owned()),
        initial_right_path: Some("/old-right".to_owned()),
        initial_right_selection: Some("stale-file".to_owned()),
    };
    let left = FileEndpoint::Remote {
        host_id: left_host,
        path: RemotePath::parse("/srv/source").expect("valid path"),
    };
    let remote_right = FileEndpoint::Remote {
        host_id: right_host,
        path: RemotePath::parse("/srv/destination").expect("valid path"),
    };
    let local_right = FileEndpoint::Local {
        path: "C:/destination".into(),
    };

    for right in [Some(remote_right), Some(local_right), None] {
        update_sftp_transfer_descriptor(&mut tab, &left, &right).expect("persistable endpoints");
        let restored = sftp_transfer_endpoints(&tab, Path::new("C:/workspace"))
            .expect("updated descriptor restores");
        assert_eq!(restored.left, left);
        assert_eq!(restored.right, right);
        assert!(restored.locked_left_host_id.is_none());
        assert!(restored.initial_right_selection.is_none());
        assert_eq!(tab.title(), "My transfer");
    }
}

#[test]
fn transfer_descriptor_rejects_temporary_target_without_mutating_tab() {
    let host = HostId::parse("saved-host").expect("valid host");
    let mut tab = sftp_transfer_tab_for_host(
        TabId::new(),
        host,
        None,
        &RemotePath::parse("/").expect("root"),
        "Transfer",
    );
    let original = tab.clone();
    let left = FileEndpoint::Local {
        path: "C:/source".into(),
    };
    let right = Some(FileEndpoint::Remote {
        host_id: HostId::parse("external:temporary").expect("external identity"),
        path: RemotePath::parse("/tmp").expect("valid path"),
    });
    assert!(update_sftp_transfer_descriptor(&mut tab, &left, &right).is_err());
    assert_eq!(tab, original);
}

#[test]
fn duplicate_workspace_file_endpoint_keeps_readonly_alias() {
    let editable_id = TabId::new();
    let readonly_id = TabId::new();
    let snapshot = snapshot_with_tabs(vec![
        local_workspace_file(editable_id, WorkspaceFileAccess::Editable),
        local_workspace_file(readonly_id, WorkspaceFileAccess::Readonly),
    ]);
    let runtime = WorkspaceFileRuntime::from_snapshot(&snapshot);
    let endpoint = FileEndpoint::Local {
        path: "C:/workspace/notes.txt".into(),
    };

    assert!(runtime.workspace_file_requires_readonly(&endpoint));
}

#[test]
fn pending_and_failed_file_descriptors_match_endpoint_across_sources() {
    let host = HostId::parse("host-a").unwrap();
    let endpoint = FileEndpoint::Remote {
        host_id: host.clone(),
        path: RemotePath::parse("/srv/compose.yaml").unwrap(),
    };
    let other_host = FileEndpoint::Remote {
        host_id: HostId::parse("host-b").unwrap(),
        path: RemotePath::parse("/srv/compose.yaml").unwrap(),
    };
    for (source, access) in [
        (WorkspaceFileSource::Sftp, WorkspaceFileAccess::Editable),
        (
            WorkspaceFileSource::ComposeYaml,
            WorkspaceFileAccess::Readonly,
        ),
    ] {
        let id = TabId::new();
        let tab = WorkspaceSessionTab::WorkspaceFile {
            id: id.clone(),
            tab_group_id: None,
            title: "compose.yaml".to_owned(),
            machine_id: host.as_str().to_owned(),
            target: WorkspaceTargetRef::Ssh {
                host_id: host.clone(),
            },
            path: "/srv/compose.yaml".to_owned(),
            root_path: None,
            access,
            source,
        };
        let mut runtime = WorkspaceFileRuntime::from_snapshot(&snapshot_with_tabs(vec![tab]));
        assert_eq!(runtime.tab_for_endpoint(&endpoint), Some(id.clone()));
        assert_eq!(runtime.tab_for_endpoint(&other_host), None);
        runtime.set_result(
            &id,
            Err((
                crate::features::workspace_controller::WorkspaceRestoreFailure::ResourceFailure,
                "fixture restore failure".into(),
            )),
        );
        assert_eq!(runtime.tab_for_endpoint(&endpoint), Some(id));
        assert_eq!(runtime.tab_for_endpoint(&other_host), None);
    }
}

#[test]
fn snapshot_replacement_is_rejected_without_close_gate() {
    let first_id = TabId::new();
    let second_id = TabId::new();
    let first_snapshot = snapshot_with_tabs(vec![local_workspace_file(
        first_id.clone(),
        WorkspaceFileAccess::Editable,
    )]);
    let second_snapshot = snapshot_with_tabs(vec![local_workspace_file(
        second_id,
        WorkspaceFileAccess::Editable,
    )]);
    let mut runtime = WorkspaceFileRuntime::default();

    runtime
        .install_snapshot(&first_snapshot)
        .expect("initial load may install the snapshot");
    assert!(runtime.install_snapshot(&second_snapshot).is_err());
    assert_eq!(runtime.pending_tab_ids(), vec![first_id]);
}

#[test]
fn retry_changes_failed_tab_back_to_pending() {
    let tab_id = TabId::new();
    let snapshot = snapshot_with_tabs(vec![local_workspace_file(
        tab_id.clone(),
        WorkspaceFileAccess::Editable,
    )]);
    let mut runtime = WorkspaceFileRuntime::from_snapshot(&snapshot);
    runtime.set_result(
        &tab_id,
        Err((
            crate::features::workspace_controller::WorkspaceRestoreFailure::ResourceFailure,
            "temporarily unavailable".into(),
        )),
    );

    assert!(runtime.retry_failed_tab(&tab_id));
    assert_eq!(
        runtime.restore_state(&tab_id),
        Some(&WorkspaceFileRestoreState::Pending)
    );
}

#[test]
fn transient_file_retry_keeps_the_original_endpoint() {
    let tab_id = TabId::new();
    let mut tab = local_workspace_file(tab_id.clone(), WorkspaceFileAccess::Editable);
    if let WorkspaceSessionTab::WorkspaceFile { source, .. } = &mut tab {
        *source = dustterm_application::workspace::WorkspaceFileSource::Container;
    }
    let endpoint = FileEndpoint::Container {
        host_id: None,
        runtime: dustterm_domain::files::ContainerRuntime::Docker,
        container_id: "ephemeral-container".to_owned(),
        path: RemotePath::parse("/etc/app.txt").expect("fixture path"),
    };
    let mut runtime = WorkspaceFileRuntime::from_snapshot(&snapshot_with_tabs(Vec::new()));
    assert!(runtime.register_open_file_tab(tab, endpoint.clone(), None, true));
    runtime.set_result(
        &tab_id,
        Err((
            crate::features::workspace_controller::WorkspaceRestoreFailure::ResourceFailure,
            "temporarily unavailable".into(),
        )),
    );
    assert!(runtime.retry_failed_tab(&tab_id));
    assert_eq!(runtime.file_endpoint(&tab_id), Some(endpoint));
    assert!(runtime.transient_tab_ids().contains(&tab_id));
}

#[test]
fn editor_activation_projection_rejects_closed_endpoint() {
    let open_endpoint = FileEndpoint::Local {
        path: "C:/workspace/open.txt".into(),
    };
    let closed_endpoint = FileEndpoint::Local {
        path: "C:/workspace/closed.txt".into(),
    };
    let projection = EditorWorkspaceProjection {
        revision: 1,
        tabs: vec![EditorTabProjection {
            endpoint: open_endpoint.clone(),
            title: "open.txt".to_owned(),
            dirty: false,
            readonly: false,
            loading: false,
            active: true,
        }],
        active_endpoint: Some(open_endpoint.clone()),
    };

    assert!(editor_projection_contains_endpoint(
        &projection,
        &open_endpoint
    ));
    assert!(!editor_projection_contains_endpoint(
        &projection,
        &closed_endpoint
    ));
    assert!(!should_return_to_terminal_after_editor_close(
        CenterPanel::Editor,
        &projection,
        true,
    ));
}

#[test]
fn empty_editor_projection_returns_only_to_the_existing_selected_terminal() {
    let projection = EditorWorkspaceProjection {
        revision: 2,
        tabs: Vec::new(),
        active_endpoint: None,
    };
    assert!(should_return_to_terminal_after_editor_close(
        CenterPanel::Editor,
        &projection,
        true,
    ));
    assert!(!should_return_to_terminal_after_editor_close(
        CenterPanel::Connections,
        &projection,
        true,
    ));
    assert!(!should_return_to_terminal_after_editor_close(
        CenterPanel::Editor,
        &projection,
        false,
    ));
}
