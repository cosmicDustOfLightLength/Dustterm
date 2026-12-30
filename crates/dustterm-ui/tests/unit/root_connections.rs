
use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use gpui_kit::{TestAppContext, VisualTestContext};
use dustterm_application::{
    AppError, AppResult,
    connections::management::{
        HostAuthenticationMode, HostDocumentRevision, HostDraft, HostGroupDeletionReceipt,
        HostGroupDraft, HostGroupSnapshot, HostManagementRepository, HostManagementService,
        HostSftpOptions, HostTerminalOptions, ManagedHost,
    },
    workspace::{
        WorkspaceContainerRuntime, WorkspaceMachineStatus, WorkspacePaneMode,
        WorkspacePinnedContainer, WorkspaceSessionDocument, WorkspaceSessionPane,
        WorkspaceSessionSnapshot, WorkspaceSessionTab, WorkspaceTargetRef,
    },
};
use dustterm_domain::{
    connections::{HostEndpoint, RemoteProtocol},
    identity::{HostId, PaneId, SessionId, TabId},
    operations::{ContainerRuntime, ContainerTarget},
    preferences::ConfigRevision,
    sessions::{ContainerSessionTarget, SessionTarget, TerminalSize},
    workspace::TerminalLayoutNode,
};
use tokio_util::sync::CancellationToken;

use crate::features::connections::HostSessionStatus;
use crate::features::files::FileTargetNameLookup;
use crate::features::workspace_controller::WorkspaceController;
use crate::root::{
    CenterPanel, RootView, TerminalTargetRequest,
    connections::{
        ExistingContainerSessionTarget, PendingSftpHostCreation, SftpNavigationReceiptDisposition,
        SftpNavigationRequest, consume_sftp_navigation_receipt, local_profile_target_request,
        open_pinned_container, remove_pinned_container_snapshot,
        select_existing_container_session_target, select_pinned_container_snapshot,
        session_status_for_phase, sftp_host_creation_source_is_current,
        sftp_transfer_tab_activation, upsert_pinned_container_snapshot,
    },
    workspace_runtime::{RuntimePanePhase, WorkspaceRuntime},
};

#[test]
fn sftp_preflight_receipt_requires_original_request_and_navigation() {
    let request = SftpNavigationRequest {
        request_id: "request-current".to_owned(),
        navigation_generation: 8,
    };
    assert!(request.accepts("request-current", 8));
    assert!(!request.accepts("request-old", 8));
    assert!(!request.accepts("request-current", 9));
}

#[test]
fn stale_sftp_receipt_preserves_newer_request_and_duplicates_are_ignored() {
    let mut pending = Some(SftpNavigationRequest {
        request_id: "request-new".to_owned(),
        navigation_generation: 9,
    });

    assert_eq!(
        consume_sftp_navigation_receipt(&mut pending, Some("request-new"), "request-old", 9,),
        SftpNavigationReceiptDisposition::Superseded
    );
    assert_eq!(
        pending.as_ref().map(|request| request.request_id.as_str()),
        Some("request-new")
    );
    assert_eq!(
        consume_sftp_navigation_receipt(&mut pending, Some("request-new"), "request-new", 9,),
        SftpNavigationReceiptDisposition::Accepted
    );
    assert_eq!(
        consume_sftp_navigation_receipt(&mut pending, Some("request-new"), "request-new", 9,),
        SftpNavigationReceiptDisposition::Missing
    );
}

#[test]
fn sftp_transfer_result_activates_only_when_navigation_is_unchanged() {
    assert_eq!(
        sftp_transfer_tab_activation(SftpNavigationReceiptDisposition::Accepted),
        Some(true)
    );
    assert_eq!(
        sftp_transfer_tab_activation(SftpNavigationReceiptDisposition::NavigationChanged),
        Some(false)
    );
    assert_eq!(
        sftp_transfer_tab_activation(SftpNavigationReceiptDisposition::Superseded),
        None
    );
    assert_eq!(
        sftp_transfer_tab_activation(SftpNavigationReceiptDisposition::Missing),
        None
    );
}

#[test]
fn sftp_host_creation_return_requires_original_workbench_source() {
    let workbench_tab_id = TabId::new();
    let pending = PendingSftpHostCreation {
        request_id: "picker-flow".to_owned(),
        workbench_tab_id: workbench_tab_id.clone(),
        navigation_generation: 12,
        saved_host: Some((HostId::new(), true)),
        origin: None,
    };

    assert!(sftp_host_creation_source_is_current(
        &pending,
        "picker-flow",
        &workbench_tab_id,
        12,
        true,
    ));
    assert!(!sftp_host_creation_source_is_current(
        &pending,
        "other-flow",
        &workbench_tab_id,
        12,
        true,
    ));
    assert!(!sftp_host_creation_source_is_current(
        &pending,
        "picker-flow",
        &TabId::new(),
        12,
        true,
    ));
    assert!(!sftp_host_creation_source_is_current(
        &pending,
        "picker-flow",
        &workbench_tab_id,
        13,
        true,
    ));
    assert!(!sftp_host_creation_source_is_current(
        &pending,
        "picker-flow",
        &workbench_tab_id,
        12,
        false,
    ));
}

#[test]
fn local_profile_connect_preserves_stable_profile_identity() {
    let request = local_profile_target_request("local-profile-7");

    assert!(matches!(
        request,
        TerminalTargetRequest::ProfileLocal { profile_id } if profile_id == "local-profile-7"
    ));
}

#[test]
fn host_projection_does_not_report_closing_panes_as_ready() {
    assert_eq!(
        session_status_for_phase(RuntimePanePhase::RestorePending),
        Some(HostSessionStatus::Opening)
    );
    assert_eq!(
        session_status_for_phase(RuntimePanePhase::Ready),
        Some(HostSessionStatus::Ready)
    );
    assert_eq!(
        session_status_for_phase(RuntimePanePhase::RestoreFailed),
        Some(HostSessionStatus::Failed)
    );
    assert_eq!(
        session_status_for_phase(RuntimePanePhase::CloseFailed),
        Some(HostSessionStatus::Failed)
    );
    assert_eq!(session_status_for_phase(RuntimePanePhase::Closing), None);
}

#[test]
fn pinned_container_snapshot_updates_selection_without_switching_tabs() {
    let host_id = HostId::new();
    let target = ContainerTarget {
        host_id: Some(host_id),
        runtime: ContainerRuntime::Docker,
        container_id: "container-1".to_owned(),
    };
    let mut snapshot = WorkspaceSessionDocument::empty_v3()
        .workspace_snapshot()
        .unwrap();
    let pin = WorkspacePinnedContainer {
        target: target.clone(),
        name: "worker".to_owned(),
        description: "image · running".to_owned(),
        group_id: Some("production".to_owned()),
    };
    let stable_id = pin.stable_id();

    assert!(upsert_pinned_container_snapshot(&mut snapshot, pin.clone()));
    assert_eq!(snapshot.pinned_containers.len(), 1);
    assert_eq!(
        snapshot.selected_machine_id.as_deref(),
        Some(stable_id.as_str())
    );
    assert_eq!(snapshot.active_tab_id, None);
    assert_eq!(snapshot.focused_pane_id, None);

    let mut renamed = pin;
    renamed.name = "worker-new".to_owned();
    assert!(upsert_pinned_container_snapshot(&mut snapshot, renamed));
    assert_eq!(snapshot.pinned_containers.len(), 1);
    assert_eq!(snapshot.pinned_containers[0].name, "worker-new");
    assert!(!select_pinned_container_snapshot(&mut snapshot, &stable_id));

    assert!(remove_pinned_container_snapshot(&mut snapshot, &stable_id));
    assert!(snapshot.pinned_containers.is_empty());
    assert_eq!(snapshot.selected_machine_id, None);
    assert_eq!(snapshot.active_tab_id, None);
    assert_eq!(snapshot.focused_pane_id, None);
    assert!(!remove_pinned_container_snapshot(&mut snapshot, &stable_id));
}

#[test]
fn existing_container_session_activation_requires_a_unique_target() {
    let tab_id = TabId::new();
    let pane_id = PaneId::new();

    assert_eq!(
        select_existing_container_session_target(Vec::new()),
        ExistingContainerSessionTarget::Missing
    );
    assert_eq!(
        select_existing_container_session_target(vec![(tab_id.clone(), pane_id.clone())]),
        ExistingContainerSessionTarget::Unique {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        }
    );
    assert_eq!(
        select_existing_container_session_target(vec![
            (tab_id.clone(), pane_id),
            (tab_id, PaneId::new())
        ]),
        ExistingContainerSessionTarget::Multiple
    );
}

fn settle(runtime: &tokio::runtime::Runtime, visual: &mut VisualTestContext) {
    for _ in 0..8 {
        visual.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
    }
}

#[test]
fn group_rename_return_restores_only_while_connections_remain_active() {
    use crate::root::CenterPanel;

    assert_eq!(
        super::group_rename_return_target(CenterPanel::Connections, Some(CenterPanel::Terminal)),
        Some(CenterPanel::Terminal)
    );
    assert_eq!(
        super::group_rename_return_target(CenterPanel::Connections, Some(CenterPanel::Connections)),
        Some(CenterPanel::Connections)
    );
    assert_eq!(
        super::group_rename_return_target(CenterPanel::Files, Some(CenterPanel::Terminal)),
        None
    );
    assert_eq!(
        super::group_rename_return_target(CenterPanel::Connections, None),
        None
    );
}

struct PickerDirectory {
    rows: Vec<ManagedHost>,
}

#[async_trait]
impl HostManagementRepository for PickerDirectory {
    async fn ensure_host_writable(&self) -> AppResult<()> {
        Err(AppError::unsupported("Test text"))
    }

    async fn list_hosts(&self) -> AppResult<Vec<ManagedHost>> {
        Ok(self.rows.clone())
    }

    async fn load_host(&self, host_id: &HostId) -> AppResult<Option<ManagedHost>> {
        Ok(self.rows.iter().find(|host| &host.id == host_id).cloned())
    }

    async fn save_host(
        &self,
        _: HostId,
        _: HostDraft,
        _: Option<ConfigRevision>,
    ) -> AppResult<ManagedHost> {
        Err(AppError::unsupported("Test text 2"))
    }

    async fn delete_host(&self, _: &HostId, _: &ConfigRevision) -> AppResult<ManagedHost> {
        Err(AppError::unsupported("Test text 3"))
    }

    async fn load_groups(&self) -> AppResult<HostGroupSnapshot> {
        Ok(HostGroupSnapshot {
            groups: Vec::new(),
            revision: None,
        })
    }

    async fn save_group(
        &self,
        _: HostGroupDraft,
        _: Option<ConfigRevision>,
    ) -> AppResult<HostGroupSnapshot> {
        Err(AppError::unsupported("Test text 4"))
    }

    async fn delete_group_and_reassign(
        &self,
        _: String,
        _: Option<String>,
        _: ConfigRevision,
        _: Vec<HostDocumentRevision>,
    ) -> AppResult<HostGroupDeletionReceipt> {
        Err(AppError::unsupported("Test text 5"))
    }
}

fn picker_host(protocol: RemoteProtocol) -> ManagedHost {
    ManagedHost {
        icon: None,
        id: HostId::new(),
        group_id: None,
        name: format!("{protocol:?} fixture"),
        note: None,
        protocol,
        endpoint: HostEndpoint {
            host: "fixture.invalid".to_owned(),
            port: 22,
            username: "tester".to_owned(),
        },
        authentication: None,
        authentication_mode: HostAuthenticationMode::Agent,
        serial: None,
        tags: Vec::new(),
        sort_order: 0,
        alive_check: None,
        connect_timeout_ms: 30_000,
        keepalive_interval_ms: None,
        terminal_options: HostTerminalOptions::default(),
        sftp_options: HostSftpOptions::default(),
        created_at: "1".to_owned(),
        updated_at: "1".to_owned(),
        revision: ConfigRevision::from_sha256("picker-fixture".to_owned()),
    }
}

fn install_pinned_container(root: &mut RootView, host_id: &HostId) -> String {
    let mut controller = WorkspaceController::from_missing().unwrap();
    let mut snapshot = controller.snapshot().clone();
    let pin = WorkspacePinnedContainer {
        target: ContainerTarget {
            host_id: Some(host_id.clone()),
            runtime: ContainerRuntime::Docker,
            container_id: "container-1".to_owned(),
        },
        name: "worker".to_owned(),
        description: String::new(),
        group_id: None,
    };
    let stable_id = pin.stable_id();
    assert!(upsert_pinned_container_snapshot(&mut snapshot, pin));
    snapshot.selected_machine_id = None;
    controller
        .synchronize_snapshot(snapshot)
        .unwrap();
    root.workspace_controller = Some(controller);
    stable_id
}

#[gpui_kit::test]
fn pinned_container_open_reuses_existing_session(app: &mut TestAppContext) {
    let host = picker_host(RemoteProtocol::Ssh);
    let host_id = host.id.clone();
    let (runtime, root, visual) =
        crate::root::workspace_ui_tests::host_file_workspace_fixture(app, move |mut services| {
            services.hosts = Some(HostManagementService::new(Arc::new(PickerDirectory {
                rows: vec![host],
            })));
            services
        });
    settle(&runtime, visual);

    let tab_id = TabId::new();
    let pane_id = PaneId::new();
    let container_id = "container-1".to_owned();
    let target = ContainerTarget {
        host_id: Some(host_id.clone()),
        runtime: ContainerRuntime::Docker,
        container_id: container_id.clone(),
    };
    let pin = WorkspacePinnedContainer {
        target: target.clone(),
        name: "worker".to_owned(),
        description: "image · running".to_owned(),
        group_id: None,
    };
    let stable_id = pin.stable_id();
    let snapshot = WorkspaceSessionSnapshot {
        text_zoom: Default::default(),
        pinned_containers: vec![pin],
        active_tab_id: Some(tab_id.clone()),
        focused_pane_id: Some(pane_id.clone()),
        selected_machine_id: None,
        terminal_tabs: vec![WorkspaceSessionTab::Terminal {
            id: tab_id.clone(),
            tab_group_id: None,
            title: "worker".to_owned(),
            machine_id: host_id.as_str().to_owned(),
            layout: TerminalLayoutNode::pane(pane_id.clone()),
        }],
        terminal_panes: vec![WorkspaceSessionPane {
            id: pane_id.clone(),
            title: "worker".to_owned(),
            machine_id: host_id.as_str().to_owned(),
            mode: WorkspacePaneMode::Container,
            target: Some(WorkspaceTargetRef::DockerContainer {
                host_id: host_id.clone(),
                container_id: container_id.clone(),
                runtime: WorkspaceContainerRuntime::Docker,
                container_name: None,
                user: None,
                workdir: None,
            }),
            remote_host_id: Some(host_id.clone()),
            container_id: Some(container_id.clone()),
            profile_id: None,
            shell: None,
            args: None,
            cwd: None,
            current_cwd: None,
            env: None,
            remote_command: None,
            tmux_binding: None,
            prompt: String::new(),
            status: WorkspaceMachineStatus::Online,
            latency_ms: None,
            local_machine_scope: None,
            output_history: None,
        }],
        tab_groups: BTreeMap::new(),
    };

    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let mut controller = WorkspaceController::from_missing().unwrap();
            controller
                .synchronize_snapshot(snapshot.clone())
                .unwrap();
            root.workspace_controller = Some(controller);
            root.workspace_runtime =
                WorkspaceRuntime::from_snapshot(&snapshot).unwrap();
            root.workspace_runtime
                .install_session(
                    &pane_id,
                    SessionId::new(),
                    SessionTarget::Container(ContainerSessionTarget {
                        host_id: Some(host_id.clone()),
                        runtime: ContainerRuntime::Docker,
                        container_id: container_id.clone(),
                        command: Vec::new(),
                    }),
                    TerminalSize::default(),
                )
                .unwrap();

            open_pinned_container(root, &stable_id, window, cx);

            assert_eq!(root.center_panel, CenterPanel::Terminal);
            assert_eq!(
                root.workspace_runtime.panes().count(),
                1,
            );
            let snapshot = root
                .workspace_controller
                .as_ref()
                .unwrap()
                .snapshot();
            assert_eq!(snapshot.active_tab_id.as_ref(), Some(&tab_id));
            assert_eq!(snapshot.focused_pane_id.as_ref(), Some(&pane_id));
        });
    });
}

#[gpui_kit::test]
fn pinned_container_files_reach_shared_entry_when_enabled_and_host_present(
    app: &mut TestAppContext,
) {
    let host_id = HostId::new();
    let mut row = picker_host(RemoteProtocol::Ssh);
    row.id = host_id.clone();
    let (runtime, root, visual) =
        crate::root::workspace_ui_tests::host_file_workspace_fixture(app, move |mut services| {
            services.hosts = Some(HostManagementService::new(Arc::new(PickerDirectory {
                rows: vec![row],
            })));
            services
        });
    settle(&runtime, visual);

    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let stable_id = install_pinned_container(root, &host_id);
            root.files_pane = None;
            root.status = None;
            assert!(
                root.host_navigation
                    .as_ref()
                    .is_some_and(|navigation| navigation
                        .read(cx)
                        .ssh_host_group_id(&host_id)
                        .is_some()),
            );

            crate::root::sidebar_containers::open_pinned_files(root, &stable_id, window, cx);

            assert!(
                root.status.as_ref().is_some_and(|status| {
                    status.contains("Container file service is unavailable.")
                }),
            );
            assert!(root.files_pane.is_none());
            assert!(
                root.workspace_runtime.panes().next().is_none(),
            );
        });
    });
}

#[test]
fn sftp_picker_lists_ssh_and_sftp_hosts() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let hosts = HostManagementService::new(Arc::new(PickerDirectory {
        rows: vec![
            picker_host(RemoteProtocol::Ssh),
            picker_host(RemoteProtocol::Sftp),
        ],
    }));
    let directory = runtime
        .block_on(
            FileTargetNameLookup::new(Some(hosts), None).list_sftp_hosts(CancellationToken::new()),
        )
        .unwrap();
    assert_eq!(directory.hosts.len(), 2);
}

#[test]
fn an_open_tab_belongs_to_its_row_of_the_host_list() {
    let host_id = HostId::new();
    let row = super::host_list_row(&WorkspaceTargetRef::Ssh { host_id: host_id.clone() });
    assert_eq!(row.as_deref(), Some(host_id.as_str()));

    let profile_id = Some("bash".to_owned());
    let row = super::host_list_row(&WorkspaceTargetRef::Local { profile_id: profile_id.clone() });
    assert_eq!(row, profile_id);

    let container = WorkspacePinnedContainer {
        target: ContainerTarget {
            host_id: Some(host_id.clone()),
            container_id: "abc".to_owned(),
            runtime: ContainerRuntime::Podman,
        },
        name: "web".to_owned(),
        description: String::new(),
        group_id: None,
    };
    let row = super::host_list_row(&WorkspaceTargetRef::DockerContainer {
        host_id,
        container_id: "abc".to_owned(),
        runtime: WorkspaceContainerRuntime::Podman,
        container_name: None,
        user: None,
        workdir: None,
    });
    assert_eq!(row, Some(container.stable_id()));
}
