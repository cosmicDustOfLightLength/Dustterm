
#[path = "root_preferences_quit.rs"]
mod preferences_quit;

#[path = "root_quick_open_focus.rs"]
mod quick_open_focus;

#[path = "root_split_directory.rs"]
mod split_directory;

#[path = "root_split_lifecycle.rs"]
mod split_lifecycle;


#[path = "root_content_recovery.rs"]
mod plugin_content_recovery;


use super::*;

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult, ApplicationTaskExecutor,
    connections::{
        ConnectionIntent, RemoteConnectionLease, RemoteConnectionService,
        management::{
            HostAuthenticationMode, HostDocumentRevision, HostDraft, HostGroupDeletionReceipt,
            HostGroupDraft, HostGroupSnapshot, HostManagementRepository, HostManagementService,
            HostSftpOptions, HostTerminalOptions, ManagedHost,
           
        },
    },
    preferences::{
        ConfigurationRepository, DefaultLocalShellProvider, PreferencesService, ProfileDraft,
        ProfileRepository, ProfileRevision, ProfileService, SettingsRepository, SettingsSnapshot,
        ToolRailPanelPlacement, VersionedProfile, VersionedSettings,
    },
    sessions::{
        CreateSessionRequest, PlainTextSnapshot, PlainTextSnapshotRequest, RenderSnapshot,
        RenderSnapshotRequest, ScrollRequest, SessionDeadline, SessionFilter,
        SessionRuntimeMetadata, SessionService, SessionSubscription, ShellCommandOutcome,
        ShellCommandRequest, TerminalCommandContext, TerminalInputEvent, TerminalPalette,
        TerminalSearchRequest, TerminalSearchResult, TerminalSelection, UiCommandLineRequest,
        UiSessionBinding,
    },
    workspace::{
        WorkspaceService, WorkspaceSessionLoad, WorkspaceSessionPane, WorkspaceSessionSaveOutcome,
        WorkspaceSessionTab,
    },
};
use dustterm_domain::{
    connections::{HostEndpoint, RemoteProtocol},
    files::FileEndpoint,
    identity::{SessionId, TabId},
    preferences::{
        ConfigDocument, ConfigDocumentPath, ConfigRevision, ConfigurationMode,
        ConfigurationRecoveryState, TerminalProfile,
    },
    sessions::{LocalSessionTarget, SessionInfo, SessionOwner, SshSessionTarget, TerminalSize},
};
use gpui_kit::{Entity, TestAppContext, VisualTestContext};
use tokio::runtime::{Builder, Runtime};
use tokio_util::sync::CancellationToken;

use crate::features::connections::ConnectionsEvent;
use crate::features::files::{
    FilePaneSide, FileTargetNameLookup, FilesPane, action_test_support as file_support,
};
use crate::features::workspace_controller::WorkspaceController;
use crate::root::AppServices;
use crate::root::{
    connections::{
        FileSftpOrigin, FileSftpSelectionRequest, PendingSftpHostCreation, handle_connections_event,
    },
    workspace_files::{FilesWorkspaceSelection, WorkspaceFileRuntime, sftp_transfer_tab_for_host},
};

fn unavailable<T>() -> AppResult<T> {
    Err(AppError::unsupported("workspace test fixture"))
}

struct EmptyConfiguration;

#[async_trait]
impl SettingsRepository for EmptyConfiguration {
    async fn load_settings(&self) -> AppResult<VersionedSettings> {
        Ok(VersionedSettings {
            settings: SettingsSnapshot::default(),
            revision: None,
        })
    }
    async fn save_settings(
        &self,
        _: SettingsSnapshot,
        _: Option<ConfigRevision>,
    ) -> AppResult<VersionedSettings> {
        unavailable()
    }
}

#[async_trait]
impl ConfigurationRepository for EmptyConfiguration {
    fn recovery_state(&self) -> ConfigurationRecoveryState {
        ConfigurationRecoveryState {
            mode: ConfigurationMode::ReadWrite,
            issues: Vec::new(),
        }
    }
    async fn read(&self, _: ConfigDocumentPath) -> AppResult<Option<ConfigDocument>> {
        unavailable()
    }
    async fn write(
        &self,
        _: ConfigDocumentPath,
        _: String,
        _: Option<ConfigRevision>,
    ) -> AppResult<ConfigRevision> {
        unavailable()
    }
}

#[async_trait]
impl ProfileRepository for EmptyConfiguration {
    async fn list_profiles(&self) -> AppResult<Vec<TerminalProfile>> {
        Ok(Vec::new())
    }
    async fn list_versioned_profiles(&self) -> AppResult<Vec<VersionedProfile>> {
        Ok(Vec::new())
    }
    async fn get_profile(&self, _: &str) -> AppResult<Option<VersionedProfile>> {
        Ok(None)
    }
    async fn save_profile(
        &self,
        _: ProfileDraft,
        _: Option<ConfigRevision>,
    ) -> AppResult<VersionedProfile> {
        unavailable()
    }
    async fn delete_profile(&self, _: &str, _: ConfigRevision) -> AppResult<bool> {
        unavailable()
    }
    async fn set_default_profile(
        &self,
        _: &str,
        _: Vec<ProfileRevision>,
    ) -> AppResult<VersionedProfile> {
        unavailable()
    }
}

impl DefaultLocalShellProvider for EmptyConfiguration {
    fn resolve_default(&self) -> AppResult<LocalSessionTarget> {
        unavailable()
    }
}

#[derive(Default)]
struct EmptyHosts {
    saved: Vec<ManagedHost>,
}

#[async_trait]
impl HostManagementRepository for EmptyHosts {
    async fn ensure_host_writable(&self) -> AppResult<()> {
        unavailable()
    }
    async fn list_hosts(&self) -> AppResult<Vec<ManagedHost>> {
        Ok(self.saved.clone())
    }
    async fn load_host(&self, id: &HostId) -> AppResult<Option<ManagedHost>> {
        Ok(self.saved.iter().find(|host| &host.id == id).cloned())
    }
    async fn save_host(
        &self,
        _: HostId,
        _: HostDraft,
        _: Option<ConfigRevision>,
    ) -> AppResult<ManagedHost> {
        unavailable()
    }
    async fn delete_host(&self, _: &HostId, _: &ConfigRevision) -> AppResult<ManagedHost> {
        unavailable()
    }
    async fn load_groups(&self) -> AppResult<HostGroupSnapshot> {
        Ok(HostGroupSnapshot::default())
    }
    async fn save_group(
        &self,
        _: HostGroupDraft,
        _: Option<ConfigRevision>,
    ) -> AppResult<HostGroupSnapshot> {
        unavailable()
    }
    async fn delete_group_and_reassign(
        &self,
        _: String,
        _: Option<String>,
        _: ConfigRevision,
        _: Vec<HostDocumentRevision>,
    ) -> AppResult<HostGroupDeletionReceipt> {
        unavailable()
    }
}

struct NoRemote;

#[async_trait]
impl RemoteConnectionService for NoRemote {
    async fn connect(
        &self,
        _: HostId,
        _: ConnectionIntent,
        _: CancellationToken,
    ) -> AppResult<RemoteConnectionLease> {
        unavailable()
    }
}

#[derive(Default)]
struct CapturingSessions {
    creates: Mutex<Vec<CreateSessionRequest>>,
    live: Mutex<Option<split_lifecycle::LiveSession>>,
    closed: Mutex<Vec<SessionId>>,
    close_succeeds: AtomicBool,
    close_gate: Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}

#[async_trait]
impl SessionService for CapturingSessions {
    async fn create(&self, _: CreateSessionRequest) -> AppResult<SessionInfo> {
        unavailable()
    }
    async fn create_cancellable(
        &self,
        request: CreateSessionRequest,
        _: CancellationToken,
    ) -> AppResult<SessionInfo> {
        self.creates.lock().unwrap().push(request.clone());
        if let Some(live) = self.live.lock().unwrap().as_mut() {
            live.info.target = request.target;
            live.info.owner = request.owner;
            live.info.size = request.size;
            return Ok(live.info.clone());
        }
        Err(AppError::authentication_failed())
    }
    async fn list(&self, filter: SessionFilter) -> AppResult<Vec<SessionInfo>> {
        let live = self.live.lock().unwrap();
        let Some(live) = live.as_ref() else {
            return unavailable();
        };
        Ok((filter
            .owner
            .as_ref()
            .is_none_or(|owner| owner == &live.info.owner)
            && filter
                .target
                .as_ref()
                .is_none_or(|target| target == &live.info.target))
        .then(|| live.info.clone())
        .into_iter()
        .collect())
    }
    async fn terminal_command_context(
        &self,
        session_id: SessionId,
    ) -> AppResult<TerminalCommandContext> {
        let live = self.live.lock().unwrap();
        let Some(live) = live
            .as_ref()
            .filter(|live| live.info.session_id == session_id)
        else {
            return unavailable();
        };
        Ok(live.command_context())
    }
    async fn runtime_metadata(&self, _: SessionId) -> AppResult<SessionRuntimeMetadata> {
        unavailable()
    }
    async fn write(&self, _: SessionId, _: Vec<u8>) -> AppResult<()> {
        unavailable()
    }
    async fn write_input(&self, _: SessionId, _: TerminalInputEvent) -> AppResult<()> {
        unavailable()
    }
    async fn submit_ui_command_line(
        &self,
        _: UiCommandLineRequest,
    ) -> AppResult<TerminalCommandContext> {
        unavailable()
    }
    async fn resize(&self, session_id: SessionId, size: TerminalSize) -> AppResult<()> {
        let mut live = self.live.lock().unwrap();
        let Some(live) = live
            .as_mut()
            .filter(|live| live.info.session_id == session_id)
        else {
            return unavailable();
        };
        live.engine
            .resize(size)
            .map_err(|_| AppError::infrastructure("fixture terminal resize"))?;
        live.info.size = size;
        live.changes
            .send_replace(dustterm_application::sessions::SessionChange {
                revision: live.engine.revision(),
                kind: dustterm_application::sessions::SessionChangeKind::Resized,
            });
        Ok(())
    }
    async fn render_snapshot(
        &self,
        session_id: SessionId,
        request: RenderSnapshotRequest,
    ) -> AppResult<RenderSnapshot> {
        let mut live = self.live.lock().unwrap();
        let Some(live) = live
            .as_mut()
            .filter(|live| live.info.session_id == session_id)
        else {
            return unavailable();
        };
        Ok(live.engine.render_snapshot(request))
    }
    async fn set_palette(&self, _: SessionId, _: TerminalPalette) -> AppResult<()> {
        if self.live.lock().unwrap().is_some() {
            Ok(())
        } else {
            unavailable()
        }
    }
    async fn set_scrollback_limit(&self, _: SessionId, lines: usize) -> AppResult<usize> {
        if self.live.lock().unwrap().is_some() {
            Ok(lines)
        } else {
            unavailable()
        }
    }
    async fn plaintext_snapshot(
        &self,
        _: SessionId,
        _: PlainTextSnapshotRequest,
    ) -> AppResult<PlainTextSnapshot> {
        unavailable()
    }
    async fn scroll(&self, _: SessionId, _: ScrollRequest) -> AppResult<()> {
        unavailable()
    }
    async fn scroll_ui(&self, _: UiSessionBinding, _: ScrollRequest) -> AppResult<()> {
        unavailable()
    }
    async fn set_selection(&self, _: SessionId, _: Option<TerminalSelection>) -> AppResult<()> {
        unavailable()
    }
    async fn selected_text(&self, _: SessionId) -> AppResult<Option<String>> {
        unavailable()
    }
    async fn search(
        &self,
        _: SessionId,
        _: TerminalSearchRequest,
    ) -> AppResult<TerminalSearchResult> {
        unavailable()
    }
    async fn reconnect_cancellable(
        &self,
        _: SessionId,
        _: CancellationToken,
    ) -> AppResult<SessionInfo> {
        unavailable()
    }
    async fn restart_cancellable(
        &self,
        session_id: SessionId,
        cancellation: CancellationToken,
    ) -> AppResult<SessionInfo> {
        let entered = self
            .live
            .lock()
            .unwrap()
            .as_ref()
            .filter(|live| live.info.session_id == session_id)
            .and_then(|live| live.restart_wait_for_cancellation.clone());
        if let Some(entered) = entered {
            entered.cancel();
            cancellation.cancelled().await;
            return Err(AppError::cancelled("Test text"));
        }
        unavailable()
    }
    async fn close(&self, session_id: SessionId) -> AppResult<()> {
        self.closed.lock().unwrap().push(session_id);
        if self.close_succeeds.load(Ordering::Relaxed) {
            Ok(())
        } else {
            unavailable()
        }
    }
    async fn close_until(&self, session_id: SessionId, _: SessionDeadline) -> AppResult<()> {
        self.closed.lock().unwrap().push(session_id);
        let gate = self.close_gate.lock().unwrap().clone();
        if let Some((entered, release)) = gate {
            entered.notify_one();
            release.notified().await;
        }
        if self.close_succeeds.load(Ordering::Relaxed) {
            Ok(())
        } else {
            unavailable()
        }
    }
    async fn close_all(&self) -> AppResult<()> {
        unavailable()
    }
    async fn subscribe(&self, session_id: SessionId) -> AppResult<SessionSubscription> {
        let live = self.live.lock().unwrap();
        let Some(live) = live
            .as_ref()
            .filter(|live| live.info.session_id == session_id)
        else {
            return unavailable();
        };
        Ok(SessionSubscription::from_receiver(live.changes.subscribe()))
    }
    async fn execute_shell_command(
        &self,
        _: ShellCommandRequest,
        _: CancellationToken,
    ) -> AppResult<ShellCommandOutcome> {
        unavailable()
    }
}

fn fixture(
    app: &mut TestAppContext,
) -> (
    Runtime,
    Entity<RootView>,
    Arc<CapturingSessions>,
    &mut VisualTestContext,
) {
    fixture_with_configuration(app, Arc::new(EmptyConfiguration))
}

fn fixture_with_configuration(
    app: &mut TestAppContext,
    preferences: Arc<dyn ConfigurationRepository>,
) -> (
    Runtime,
    Entity<RootView>,
    Arc<CapturingSessions>,
    &mut VisualTestContext,
) {
    fixture_with_configuration_and_services(app, preferences, |services| services)
}

fn fixture_with_configuration_and_services(
    app: &mut TestAppContext,
    preferences: Arc<dyn ConfigurationRepository>,
    configure: impl FnOnce(AppServices) -> AppServices,
) -> (
    Runtime,
    Entity<RootView>,
    Arc<CapturingSessions>,
    &mut VisualTestContext,
) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let sessions = Arc::new(CapturingSessions::default());
    let config = Arc::new(EmptyConfiguration);
    let services = AppServices::new(
        WorkspaceService::new(),
        sessions.clone(),
        ApplicationTaskExecutor::new(runtime.handle().clone()),
        PreferencesService::new(preferences),
        ProfileService::new(config.clone(), config),
    )
    .with_connections(
        HostManagementService::new(Arc::new(EmptyHosts::default())),
        Arc::new(NoRemote),
    );
    let services = configure(services);
    app.update(|app| {
        crate::init(app);
        app.set_reduce_motion(true);
    });
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let root = cx.new(|cx| RootView::new(services, window, cx));
        *mounted.borrow_mut() = Some(root.clone());
        gpui_kit::base::Root::new(root, window, cx)
    });
    let root = slot.borrow_mut().take().expect("Root fixture is mounted");
    (runtime, root, sessions, visual)
}

pub(in crate::root) fn host_file_workspace_fixture(
    app: &mut TestAppContext,
    configure: impl FnOnce(AppServices) -> AppServices,
) -> (Runtime, Entity<RootView>, &mut VisualTestContext) {
    let (runtime, root, _, visual) =
        fixture_with_configuration_and_services(app, Arc::new(EmptyConfiguration), configure);
    (runtime, root, visual)
}

fn settle(runtime: &Runtime, visual: &mut VisualTestContext) {
    for _ in 0..5 {
        visual.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
    }
}

fn file_queue_fixture(
    app: &mut TestAppContext,
) -> (
    Runtime,
    Runtime,
    Entity<RootView>,
    Entity<FilesPane>,
    &mut VisualTestContext,
) {
    let (file_runtime, files, transfers, executor, _) = file_support::services();
    let (runtime, root, _, visual) = fixture(app);
    let pane_slot = Rc::new(RefCell::new(None));
    let pane_slot_for_mount = pane_slot.clone();
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let initial = FileEndpoint::Local {
                path: "C:/fixture".into(),
            };
            root.services.files = Some(files.clone());
            root.services.transfers = Some(transfers.clone());
            let pane = cx.new(|_| {
                FilesPane::new(
                    files,
                    transfers,
                    executor,
                    FileTargetNameLookup::default(),
                    initial,
                )
            });
            pane.update(cx, |pane, cx| pane.set_host_picker_enabled(true, cx));
            root.files_pane = Some(pane.clone());
            root.center_panel = CenterPanel::Files;
            root.files_workspace_selection = FilesWorkspaceSelection::Workbench;
            root.sftp_workbench_tab_open = true;
            root._files_pane_subscriptions =
                Some(RootView::subscribe_files_pane_events(&pane, window, cx));
            root.active_file_sftp_selection = Some(FileSftpSelectionRequest {
                request_id: "fixture-busy".to_owned(),
                host_id: HostId::new(),
                origin: FileSftpOrigin {
                    source: FilesWorkspaceSelection::Workbench,
                    pane_id: 0,
                    side: FilePaneSide::Left,
                    generation: 0,
                    navigation_generation: root.surface_navigation_generation,
                },
            });
            *pane_slot_for_mount.borrow_mut() = Some(pane);
        });
    });
    let pane = pane_slot.borrow_mut().take().expect("files pane attached");
    (runtime, file_runtime, root, pane, visual)
}

fn compact_editor_fixture(
    app: &mut TestAppContext,
) -> (
    Runtime,
    Runtime,
    Entity<RootView>,
    Entity<FilesPane>,
    FileEndpoint,
    dustterm_domain::files::FileEntry,
    &mut VisualTestContext,
) {
    use crate::features::editor::FileEditorWorkspace;
    use gpui_kit::{px, size};
    use dustterm_application::{files::editor::FileEditorService, preferences::ToolRailToolId};
    use dustterm_domain::files::{FileEntry, FileEntryKind};

    let (runtime, file_runtime, root, pane, visual) = file_queue_fixture(app);
    let directory = FileEndpoint::Local {
        path: "C:/fixture".into(),
    };
    let initial = FileEndpoint::Local {
        path: "C:/fixture/initial.txt".into(),
    };
    let entry = FileEntry {
        endpoint: FileEndpoint::Local {
            path: "C:/fixture/next.txt".into(),
        },
        name: "next.txt".to_owned(),
        kind: FileEntryKind::File,
        size: None,
        modified: None,
        permissions: None,
        is_hidden: false,
        raw: None,
    };
    visual.simulate_resize(size(px(800.), px(700.)));
    visual.update(|window, _| window.activate_window());
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.active_file_sftp_selection = None;
            root.services.initial_file_endpoint = Some(directory.clone());
            let service = FileEditorService::new(root.services.files.clone().unwrap());
            let executor = root.services.executor.clone();
            root.file_editor_workspace = Some(cx.new(|cx| {
                FileEditorWorkspace::new(
                    service,
                    executor,
                    FileTargetNameLookup::default(),
                    window,
                    cx,
                )
            }));
            let controller = WorkspaceController::from_missing().unwrap();
            root.workspace_files = WorkspaceFileRuntime::from_snapshot(controller.snapshot());
            root.workspace_controller = Some(controller);
            assert!(root.open_file_endpoint_with_lease(initial, None, window, cx));
            root.reconcile_tab_tool_contents(window, cx);
            root.files_pane = None;
            root.sftp_panel = Some(pane.clone());
            root._sftp_panel_subscriptions = root._files_pane_subscriptions.take();
            root.sftp_workbench_tab_open = false;
        });
        pane.update(app, |pane, cx| {
            pane.set_host_picker_enabled(false, cx);
            pane.set_compact_layout(true, cx);
            file_support::seed_compact_listing(pane, directory.clone(), vec![entry.clone()]);
        });
        window.draw(app).clear(app);
        root.update(app, |root, cx| {
            root.show_compact_tool_panel(ToolRailToolId::Sftp, window, cx);
        });
        window.draw(app).clear(app);
    });
    (runtime, file_runtime, root, pane, directory, entry, visual)
}

fn click_root_button(visual: &mut VisualTestContext, selector: &str) {
    let id: gpui_kit::ElementId = selector.to_owned().into();
    let target = visual.update(|window, app| {
        window.draw(app).clear(app);
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .filter(|node| node.visible() && node.path().contains(&id))
            .min_by_key(|node| node.path().len())
            .unwrap_or_else(|| panic!("button {selector} is not visible"))
            .bounds()
            .center()
    });
    visual.simulate_click(target, Default::default());
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
}

fn click_root_tab(visual: &mut VisualTestContext, tab_id: &TabId) {
    let selector = format!("workspace-tab-hitbox-{}", tab_id.as_str());
    let bounds = visual.update(|window, app| {
        window.draw(app).clear(app);
        window
            .debug_selector_bounds(&selector)
            .expect("workspace tab hitbox")
    });
    visual.simulate_click(bounds.center(), Default::default());
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
}

fn attach_fixture_shared_files(root: &Entity<RootView>, visual: &mut VisualTestContext) {
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let pane = RootView::new_files_panel(&root.services, cx).expect("shared files pane");
            pane.update(cx, |pane, cx| pane.set_host_picker_enabled(true, cx));
            root._files_pane_subscriptions =
                Some(RootView::subscribe_files_pane_events(&pane, window, cx));
            root.files_pane = Some(pane);
        });
    });
}

fn compact_transfer_fixture(
    app: &mut TestAppContext,
    files_available: bool,
) -> (
    Runtime,
    Runtime,
    Entity<RootView>,
    TabId,
    TabId,
    &mut VisualTestContext,
) {
    let (runtime, file_runtime, root, _, _, _, visual) = compact_editor_fixture(app);
    attach_fixture_shared_files(&root, visual);
    let transfer_id = TabId::new();
    let editor_id = visual.update(|_, app| {
        root.update(app, |root, cx| {
            if !files_available {
                root.services.files = None;
            }
            let host_id = HostId::new();
            root.services.hosts = Some(HostManagementService::new(Arc::new(EmptyHosts {
                saved: vec![saved_sftp_host(host_id.clone())],
            })));
            let tab = sftp_transfer_tab_for_host(
                transfer_id.clone(),
                host_id,
                None,
                &dustterm_domain::files::RemotePath::parse("/fixture").unwrap(),
                "Transfer",
            );
            assert!(
                root.workspace_files
                    .register_pending_sftp_transfer_tab(tab.clone())
            );
            let controller = root.workspace_controller.as_mut().unwrap();
            let mut snapshot = controller.snapshot().clone();
            let editor_id = snapshot.active_tab_id.clone().unwrap();
            snapshot.terminal_tabs.push(tab);
            controller.synchronize_snapshot(snapshot).unwrap();
            root.refresh_workspace_views(cx);
            editor_id
        })
    });
    (runtime, file_runtime, root, editor_id, transfer_id, visual)
}

fn assert_transfer_host_search_receives_input(visual: &mut VisualTestContext, value: &str) {
    let bounds = visual
        .debug_bounds("files-sftp-host-picker-toggle-0")
        .expect("central left host search is mounted");
    visual.simulate_mouse_move(bounds.center(), None, Default::default());
    visual.simulate_click(bounds.center(), Default::default());
    visual.update(|window, app| window.draw(app).clear(app));
    visual.simulate_keystrokes("secondary-a backspace");
    visual.simulate_input(value);
    visual.run_until_parked();
    visual.update(|window, app| {
        window.draw(app).clear(app);
        let id: gpui_kit::ElementId = "files-sftp-host-picker-input-0".into();
        let values = gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .filter(|node| node.path().contains(&id))
            .filter_map(|node| node.value().map(str::to_owned))
            .collect::<Vec<_>>();
        assert!(
            values.iter().any(|actual| actual == value),
            "values: {values:?}"
        );
    });
}

#[gpui_kit::test]
fn compact_transfer_tab_inherited_drawer_does_not_block_host_search(app: &mut TestAppContext) {
    let (_runtime, _file_runtime, root, _, transfer_id, visual) =
        compact_transfer_fixture(app, true);
    click_root_button(visual, "workbench-toggle-host-sidebar");
    click_root_button(visual, "workbench-sftp-workbench");
    assert!(root.read_with(visual, |root, _| !root.compact_tool_drawer_open));
    click_root_tab(visual, &transfer_id);
    visual.update(|_, app| {
        let root = root.read(app);
        assert_eq!(root.center_panel, CenterPanel::Files);
        assert_eq!(
            root.files_workspace_selection,
            FilesWorkspaceSelection::TransferTab(transfer_id.clone())
        );
        assert!(root.workspace_files.files_pane(&transfer_id).is_some());
    });
    assert_transfer_host_search_receives_input(visual, "fixture");
    assert!(root.read_with(visual, |root, _| !root.compact_tool_drawer_open));
}

#[gpui_kit::test]
fn compact_transfer_tab_cached_drawer_does_not_block_host_search(app: &mut TestAppContext) {
    let (_runtime, _file_runtime, root, editor_id, transfer_id, visual) =
        compact_transfer_fixture(app, true);
    click_root_tab(visual, &transfer_id);
    if !root.read_with(visual, |root, _| root.compact_tool_drawer_open) {
        click_root_button(visual, "workbench-tool-sftp");
    }
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));
    click_root_tab(visual, &editor_id);
    click_root_tab(visual, &transfer_id);
    assert_transfer_host_search_receives_input(visual, "cached");
    assert!(root.read_with(visual, |root, _| !root.compact_tool_drawer_open));
    click_root_button(visual, "workbench-tool-sftp");
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));
}

#[gpui_kit::test]
fn compact_transfer_tab_directory_failure_keeps_center_accessible(app: &mut TestAppContext) {
    let (runtime, _file_runtime, root, _, transfer_id, visual) =
        compact_transfer_fixture(app, true);
    click_root_tab(visual, &transfer_id);
    visual.update(|_, app| {
        let root = root.read(app);
        assert!(matches!(
            root.workspace_files.restore_state(&transfer_id),
            Some(crate::root::workspace_files::WorkspaceFileRestoreState::Ready)
        ));
        assert!(root.workspace_files.files_pane(&transfer_id).is_some());
        assert!(!root.compact_tool_drawer_open);
    });
    settle(&runtime, visual);
    visual.update(|window, app| window.draw(app).clear(app));
    assert_transfer_host_search_receives_input(visual, "retry");
    assert!(root.read_with(visual, |root, _| !root.compact_tool_drawer_open));
    visual.simulate_keystrokes("escape");
    visual.update(|window, app| window.draw(app).clear(app));
    click_root_button(visual, "files-refresh-0");
}

#[gpui_kit::test]
fn compact_transfer_tab_unavailable_keeps_drawer(app: &mut TestAppContext) {
    let (_runtime, _file_runtime, root, _, transfer_id, visual) =
        compact_transfer_fixture(app, false);
    click_root_tab(visual, &transfer_id);
    visual.update(|_, app| {
        let root = root.read(app);
        assert!(matches!(
            root.workspace_files.restore_state(&transfer_id),
            Some(crate::root::workspace_files::WorkspaceFileRestoreState::Failed { .. })
        ));
        assert!(root.workspace_files.files_pane(&transfer_id).is_none());
        assert!(root.compact_tool_drawer_open);
    });
}

#[gpui_kit::test]
fn wide_transfer_tab_keeps_docked_tool(app: &mut TestAppContext) {
    use gpui_kit::{px, size};
    use dustterm_application::preferences::ToolRailToolId;

    let (_runtime, _file_runtime, root, _, transfer_id, visual) =
        compact_transfer_fixture(app, true);
    visual.simulate_resize(size(px(1500.), px(700.)));
    let was_collapsed = visual.update(|window, app| {
        window.draw(app).clear(app);
        root.read(app).right_dock_collapsed
    });
    click_root_tab(visual, &transfer_id);
    visual.update(|_, app| {
        root.update(app, |root, _| {
            assert!(!root.tool_rail_rendered_compact.0);
            assert_eq!(root.right_dock_collapsed, was_collapsed);
            let settings = root.current_tool_rail_settings();
            assert_eq!(
                root.tool_rail_state.project(&settings).panels.attached,
                Some(ToolRailToolId::Sftp)
            );
        });
    });
}

#[gpui_kit::test]
fn compact_transfer_tab_modal_does_not_take_drawer_focus(app: &mut TestAppContext) {
    use crate::features::workspace_tabs::WorkspaceTabEvent;

    let (_runtime, _file_runtime, root, _, transfer_id, visual) =
        compact_transfer_fixture(app, true);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.connections_modal_open = true;
            window.focus(&root.connections_modal_focus_handle, cx);
            let event = WorkspaceTabEvent::Activate(transfer_id.clone());
            assert!(root.handle_workspace_tab_event(&event, window, cx));
            root.activate_workspace_tab_surface(&transfer_id, true, window, cx);
        });
        window.draw(app).clear(app);
        let root = root.read(app);
        assert!(root.connections_modal_open);
        assert!(root.compact_tool_drawer_open);
        assert!(
            root.connections_modal_focus_handle
                .contains_focused(window, app)
        );
    });
}

#[gpui_kit::test]
fn compact_transfer_tab_background_activation_does_not_steal_focus(app: &mut TestAppContext) {
    use crate::features::workspace_tabs::WorkspaceTabEvent;

    let (_runtime, _file_runtime, root, _, transfer_id, visual) =
        compact_transfer_fixture(app, true);
    click_root_button(visual, "workbench-toggle-host-sidebar");
    click_root_button(visual, "workbench-sftp-workbench");
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            window.focus(&root.focus_handle, cx);
            let event = WorkspaceTabEvent::Activate(transfer_id.clone());
            assert!(root.handle_workspace_tab_event(&event, window, cx));
            root.activate_workspace_tab_surface(&transfer_id, false, window, cx);
        });
        window.draw(app).clear(app);
        let root = root.read(app);
        assert!(root.focus_handle.is_focused(window));
        assert!(!root.compact_tool_drawer_open);
        assert_eq!(root.center_panel, CenterPanel::Files);
    });
}

#[gpui_kit::test]
fn compact_host_sftp_workbench_reveals_center_and_can_reopen_tool(app: &mut TestAppContext) {
    let (_runtime, _file_runtime, root, _, _, _, visual) = compact_editor_fixture(app);
    attach_fixture_shared_files(&root, visual);
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));
    click_root_button(visual, "workbench-toggle-host-sidebar");
    visual.update(|_, app| {
        let root = root.read(app);
        assert!(root.compact_host_drawer_open);
        assert!(!root.compact_tool_drawer_open);
    });
    click_root_button(visual, "workbench-sftp-workbench");
    visual.update(|window, app| {
        let root = root.read(app);
        assert!(root.shared_sftp_workbench_is_selected());
        assert!(!root.compact_host_drawer_open);
        assert!(!root.compact_tool_drawer_open, "old SFTP drawer returned");
        assert!(
            !root
                .compact_drawer_focus_handle
                .contains_focused(window, app)
        );
        assert!(root.focus_handle.is_focused(window));
    });
    click_root_button(visual, "workbench-tool-sftp");
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));
}

#[gpui_kit::test]
fn compact_existing_sftp_workbench_tab_reveals_center(app: &mut TestAppContext) {
    let (_runtime, _file_runtime, root, _, _, _, visual) = compact_editor_fixture(app);
    attach_fixture_shared_files(&root, visual);
    let editor_tab = root.read_with(visual, |root, _| {
        root.workspace_controller
            .as_ref()
            .unwrap()
            .snapshot()
            .active_tab_id
            .clone()
            .unwrap()
    });
    click_root_button(visual, "workbench-toggle-host-sidebar");
    click_root_button(visual, "workbench-sftp-workbench");
    let workbench_tab = root.read_with(visual, |root, _| root.sftp_workbench_tab_id.clone());
    click_root_tab(visual, &editor_tab);
    assert!(root.read_with(visual, |root, _| root.center_panel == CenterPanel::Editor));
    click_root_button(visual, "workbench-tool-sftp");
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));

    click_root_tab(visual, &workbench_tab);
    visual.update(|window, app| {
        let root = root.read(app);
        assert!(root.shared_sftp_workbench_is_selected());
        assert!(!root.compact_host_drawer_open);
        assert!(!root.compact_tool_drawer_open);
        assert!(window.focused(app).is_some());
        assert!(!root.focus_handle.is_focused(window));
        assert!(
            !root
                .compact_drawer_focus_handle
                .contains_focused(window, app)
        );
    });
    click_root_button(visual, "workbench-tool-sftp");
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));
}

fn assert_compact_host_workbench_without_active_tab(app: &mut TestAppContext, controller: bool) {
    use gpui_kit::{px, size};
    use dustterm_application::preferences::ToolRailToolId;

    let (_runtime, _file_runtime, root, _, visual) = file_queue_fixture(app);
    visual.simulate_resize(size(px(800.), px(700.)));
    visual.update(|window, _| window.activate_window());
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.active_file_sftp_selection = None;
            root.services.initial_file_endpoint = Some(FileEndpoint::Local {
                path: "C:/fixture".into(),
            });
            root.center_panel = CenterPanel::Terminal;
            root.sftp_workbench_tab_open = false;
            if controller {
                let workspace = WorkspaceController::from_missing().unwrap();
                root.workspace_files = WorkspaceFileRuntime::from_snapshot(workspace.snapshot());
                root.workspace_controller = Some(workspace);
            } else {
                root.workspace_controller = None;
            }
            let pane = RootView::new_files_panel(&root.services, cx).expect("SFTP pane");
            pane.update(cx, |pane, cx| pane.set_compact_layout(true, cx));
            root._sftp_panel_subscriptions =
                Some(RootView::subscribe_files_pane_events(&pane, window, cx));
            root.sftp_panel = Some(pane);
            root.show_compact_tool_panel(ToolRailToolId::Sftp, window, cx);
        });
        window.draw(app).clear(app);
    });
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));
    click_root_button(visual, "workbench-toggle-host-sidebar");
    assert!(root.read_with(visual, |root, _| root.compact_host_drawer_open));
    click_root_button(visual, "workbench-sftp-workbench");
    visual.update(|window, app| {
        let root = root.read(app);
        assert!(root.shared_sftp_workbench_is_selected());
        assert!(!root.compact_host_drawer_open);
        assert!(!root.compact_tool_drawer_open);
        assert!(root.focus_handle.is_focused(window));
        assert!(
            root.workspace_controller
                .as_ref()
                .is_none_or(|controller| { controller.snapshot().active_tab_id.is_none() })
        );
    });
    click_root_button(visual, "workbench-tool-sftp");
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));
    let workbench_tab = root.read_with(visual, |root, _| root.sftp_workbench_tab_id.clone());
    click_root_tab(visual, &workbench_tab);
    visual.update(|window, app| {
        let root = root.read(app);
        assert!(root.shared_sftp_workbench_is_selected());
        assert!(!root.compact_tool_drawer_open);
        assert!(
            !root
                .compact_drawer_focus_handle
                .contains_focused(window, app)
        );
    });
    click_root_button(visual, "workbench-tool-sftp");
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));
}

#[gpui_kit::test]
fn compact_sftp_workbench_tab_unavailable_keeps_tool_drawer(app: &mut TestAppContext) {
    let (_runtime, _file_runtime, root, _, _, _, visual) = compact_editor_fixture(app);
    let workbench_tab = visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.sftp_workbench_tab_open = true;
            root.refresh_workspace_views(cx);
        });
        window.draw(app).clear(app);
        root.read(app).sftp_workbench_tab_id.clone()
    });
    click_root_tab(visual, &workbench_tab);
    visual.update(|_, app| {
        let root = root.read(app);
        assert_eq!(root.center_panel, CenterPanel::Editor);
        assert!(root.status.is_some());
        assert!(root.compact_tool_drawer_open);
        assert!(!root.compact_host_drawer_open);
    });
}

#[gpui_kit::test]
fn compact_host_sftp_workbench_without_controller(app: &mut TestAppContext) {
    assert_compact_host_workbench_without_active_tab(app, false);
}

#[gpui_kit::test]
fn compact_host_sftp_workbench_with_empty_controller(app: &mut TestAppContext) {
    assert_compact_host_workbench_without_active_tab(app, true);
}

#[gpui_kit::test]
fn compact_host_sftp_workbench_unavailable_keeps_host_drawer(app: &mut TestAppContext) {
    let (_runtime, _file_runtime, root, _, _, _, visual) = compact_editor_fixture(app);
    click_root_button(visual, "workbench-toggle-host-sidebar");
    visual.update(|window, app| {
        window.draw(app).clear(app);
        assert!(
            window
                .debug_selector_bounds("workbench-sftp-workbench")
                .is_none(),
        );
        assert!(!root.update(app, |root, cx| root.open_shared_sftp_workbench(window, cx)));
        let root = root.read(app);
        assert_eq!(root.center_panel, CenterPanel::Editor);
        assert!(root.status.is_some());
        assert!(root.compact_host_drawer_open);
        assert!(!root.compact_tool_drawer_open);
        assert!(
            root.compact_drawer_focus_handle
                .contains_focused(window, app)
        );
    });
}

#[gpui_kit::test]
fn compact_host_sftp_workbench_modal_rejection_keeps_host_drawer(app: &mut TestAppContext) {
    use crate::features::connections::HostNavigationEvent;

    let (_runtime, _file_runtime, root, _, _, _, visual) = compact_editor_fixture(app);
    attach_fixture_shared_files(&root, visual);
    click_root_button(visual, "workbench-toggle-host-sidebar");
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.connections_modal_open = true;
            window.focus(&root.connections_modal_focus_handle, cx);
        });
        let navigation = root.read(app).host_navigation.clone().unwrap();
        navigation.update(app, |_, cx| {
            cx.emit(HostNavigationEvent::OpenSftpWorkbenchRequested);
        });
    });
    visual.run_until_parked();
    visual.update(|window, app| {
        window.draw(app).clear(app);
        let root = root.read(app);
        assert_eq!(root.center_panel, CenterPanel::Editor);
        assert!(root.connections_modal_open);
        assert!(root.compact_host_drawer_open);
        assert!(!root.compact_tool_drawer_open);
        assert!(
            root.connections_modal_focus_handle
                .contains_focused(window, app)
        );
    });
}

#[gpui_kit::test]
fn wide_host_sftp_workbench_preserves_docked_tool(app: &mut TestAppContext) {
    use gpui_kit::{px, size};
    use dustterm_application::preferences::ToolRailToolId;

    let (_runtime, _file_runtime, root, _, _, _, visual) = compact_editor_fixture(app);
    attach_fixture_shared_files(&root, visual);
    visual.simulate_resize(size(px(1500.), px(700.)));
    let was_collapsed = visual.update(|window, app| {
        root.update(app, |root, _| root.host_sidebar_collapsed = false);
        window.draw(app).clear(app);
        root.read(app).right_dock_collapsed
    });
    click_root_button(visual, "workbench-sftp-workbench");
    visual.update(|_, app| {
        root.update(app, |root, _| {
            assert!(root.shared_sftp_workbench_is_selected());
            assert!(!root.tool_rail_rendered_compact.0);
            assert_eq!(root.right_dock_collapsed, was_collapsed);
            let settings = root.current_tool_rail_settings();
            assert_eq!(
                root.tool_rail_state.project(&settings).panels.attached,
                Some(ToolRailToolId::Sftp)
            );
        });
    });
}

#[gpui_kit::test]
fn compact_sftp_file_navigation_reveals_editor_and_can_reopen(app: &mut TestAppContext) {
    use gpui_kit::{Modifiers, MouseButton};
    use dustterm_application::preferences::ToolRailToolId;

    let (_runtime, _file_runtime, root, source, directory, entry, visual) =
        compact_editor_fixture(app);
    let initial_tab = root.read_with(visual, |root, _| {
        root.workspace_controller
            .as_ref()
            .unwrap()
            .snapshot()
            .active_tab_id
            .clone()
            .unwrap()
    });
    let row = visual
        .debug_bounds("files-row-1-next.txt")
        .expect("file row");
    visual.simulate_mouse_move(row.center(), None, Modifiers::none());
    visual.simulate_click(row.center(), Modifiers::none());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    let target_tab = visual.update(|window, app| {
        let root = root.read(app);
        assert_eq!(root.center_panel, CenterPanel::Editor);
        assert!(!root.compact_tool_drawer_open);
        assert!(
            !root
                .compact_drawer_focus_handle
                .contains_focused(window, app)
        );
        let controller = root.workspace_controller.as_ref().expect("controller");
        let id = controller
            .snapshot()
            .active_tab_id
            .clone()
            .expect("file tab");
        assert_eq!(
            root.workspace_files.file_endpoint(&id),
            Some(entry.endpoint.clone())
        );
        assert_eq!(controller.snapshot().terminal_tabs.len(), 1);
        assert_eq!(id, initial_tab);
        let dustterm_application::workspace::WorkspaceSessionTab::FileWorkspace { state, .. } =
            &controller.snapshot().terminal_tabs[0]
        else {
            panic!("expected file workspace")
        };
        assert_eq!(
            state
                .items
                .iter()
                .filter(|item| matches!(
                    item,
                    dustterm_application::workspace::FileWorkspaceItem::Document { .. }
                ))
                .count(),
            2
        );
        id
    });
    visual.update(|_, app| {
        source.update(app, |pane, cx| {
            file_support::request_fixture_open(
                pane,
                entry.endpoint.clone(),
                cx,
            );
        });
    });
    visual.run_until_parked();
    visual.update(|window, app| {
        window.draw(app).clear(app);
        let root = root.read(app);
        let snapshot = root.workspace_controller.as_ref().unwrap().snapshot();
        assert_eq!(snapshot.active_tab_id.as_ref(), Some(&target_tab));
        assert_eq!(snapshot.terminal_tabs.len(), 1);
        assert!(!root.compact_tool_drawer_open);
    });
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.show_compact_tool_panel(ToolRailToolId::Sftp, window, cx);
        });
        window.draw(app).clear(app);
    });
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));
    let target_pane = root
        .read_with(visual, |root, _| root.sftp_panel.clone())
        .expect("target tab owns its SFTP pane");
    visual.update(|window, app| {
        target_pane.update(app, |pane, cx| {
            file_support::seed_compact_listing(pane, directory.clone(), vec![entry.clone()]);
            cx.notify();
        });
        window.draw(app).clear(app);
    });
    let row = visual
        .debug_bounds("files-row-1-next.txt")
        .expect("reopened file row");
    visual.simulate_mouse_move(row.center(), None, Modifiers::none());
    visual.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    assert!(crate::focus_trap_tests::popup_menu_open(visual));
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    visual.update(|window, app| {
        let root = root.read(app);
        let snapshot = root.workspace_controller.as_ref().unwrap().snapshot();
        assert_eq!(snapshot.active_tab_id.as_ref(), Some(&target_tab));
        assert_eq!(snapshot.terminal_tabs.len(), 1);
        assert_eq!(root.center_panel, CenterPanel::Editor);
        assert!(!root.compact_tool_drawer_open);
        assert!(
            !root
                .compact_drawer_focus_handle
                .contains_focused(window, app)
        );
    });
    assert!(!crate::focus_trap_tests::popup_menu_open(visual));

    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.show_compact_tool_panel(ToolRailToolId::Sftp, window, cx);
        });
        let mut initial_entry = entry.clone();
        initial_entry.name = "initial.txt".to_owned();
        initial_entry.endpoint = FileEndpoint::Local {
            path: "C:/fixture/initial.txt".into(),
        };
        target_pane.update(app, |pane, cx| {
            file_support::seed_compact_listing(pane, directory, vec![initial_entry]);
            cx.notify();
        });
        window.draw(app).clear(app);
    });
    let row = visual
        .debug_bounds("files-row-1-initial.txt")
        .expect("existing file row");
    visual.simulate_mouse_move(row.center(), None, Modifiers::none());
    visual.simulate_click(row.center(), Modifiers::none());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    visual.update(|_, app| {
        let root = root.read(app);
        let snapshot = root.workspace_controller.as_ref().unwrap().snapshot();
        assert_eq!(snapshot.active_tab_id.as_ref(), Some(&initial_tab));
        assert_eq!(snapshot.terminal_tabs.len(), 1);
        assert_eq!(
            root.workspace_files.file_endpoint(&initial_tab),
            Some(FileEndpoint::Local {
                path: "C:/fixture/initial.txt".into()
            })
        );
        assert!(!root.compact_tool_drawer_open);
    });
}

#[gpui_kit::test]
fn compact_sftp_failed_file_navigation_keeps_drawer(app: &mut TestAppContext) {
    use gpui_kit::Modifiers;

    let (_runtime, _file_runtime, root, _, _, _, visual) = compact_editor_fixture(app);
    visual.update(|_, app| {
        root.update(app, |root, _| root.file_editor_workspace = None);
    });
    let row = visual
        .debug_bounds("files-row-1-next.txt")
        .expect("file row");
    visual.simulate_mouse_move(row.center(), None, Modifiers::none());
    visual.simulate_click(row.center(), Modifiers::none());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    visual.update(|_, app| {
        let root = root.read(app);
        assert!(root.compact_tool_drawer_open);
        assert!(root.status.is_some());
        assert_eq!(
            root.workspace_controller
                .as_ref()
                .unwrap()
                .snapshot()
                .terminal_tabs
                .len(),
            1
        );
    });
}

#[gpui_kit::test]
fn compact_sftp_directory_navigation_keeps_drawer(app: &mut TestAppContext) {
    use gpui_kit::Modifiers;
    use dustterm_domain::files::FileEntryKind;

    let (_runtime, _file_runtime, root, pane, directory, mut entry, visual) =
        compact_editor_fixture(app);
    entry.name = "folder".to_owned();
    entry.endpoint = FileEndpoint::Local {
        path: "C:/fixture/folder".into(),
    };
    entry.kind = FileEntryKind::Directory;
    visual.update(|window, app| {
        pane.update(app, |pane, cx| {
            file_support::seed_compact_listing(pane, directory, vec![entry]);
            cx.notify();
        });
        window.draw(app).clear(app);
    });
    let row = visual
        .debug_bounds("files-row-1-folder")
        .expect("directory row");
    visual.simulate_mouse_move(row.center(), None, Modifiers::none());
    visual.simulate_click(row.center(), Modifiers::none());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    visual.update(|_, app| {
        let root = root.read(app);
        assert!(root.compact_tool_drawer_open);
        assert_eq!(
            root.workspace_controller
                .as_ref()
                .unwrap()
                .snapshot()
                .terminal_tabs
                .len(),
            1
        );
    });
}

#[gpui_kit::test]
fn wide_sftp_file_navigation_keeps_the_docked_tool(app: &mut TestAppContext) {
    use gpui_kit::{Modifiers, px, size};
    use dustterm_application::preferences::ToolRailToolId;

    let (_runtime, _file_runtime, root, _, _, entry, visual) = compact_editor_fixture(app);
    visual.simulate_resize(size(px(1500.), px(700.)));
    visual.update(|window, app| window.draw(app).clear(app));
    let row = visual
        .debug_bounds("files-row-1-next.txt")
        .expect("wide file row");
    visual.simulate_mouse_move(row.center(), None, Modifiers::none());
    visual.simulate_click(row.center(), Modifiers::none());
    visual.simulate_keystrokes("enter");
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    visual.update(|_, app| {
        root.update(app, |root, _| {
            assert!(!root.tool_rail_rendered_compact.0);
            assert_eq!(root.center_panel, CenterPanel::Editor);
            let settings = root.current_tool_rail_settings();
            assert_eq!(
                root.tool_rail_state.project(&settings).panels.attached,
                Some(ToolRailToolId::Sftp)
            );
            let active = root
                .workspace_controller
                .as_ref()
                .unwrap()
                .snapshot()
                .active_tab_id
                .as_ref()
                .unwrap();
            assert_eq!(
                root.workspace_files.file_endpoint(active),
                Some(entry.endpoint)
            );
        })
    });
}

#[gpui_kit::test]
fn compact_sftp_context_menu_escape_preserves_drawer_until_second_press(app: &mut TestAppContext) {
    use crate::features::editor::FileEditorWorkspace;
    use gpui_kit::{Modifiers, MouseButton, px, size};
    use dustterm_application::{files::editor::FileEditorService, preferences::ToolRailToolId};
    use dustterm_domain::files::FileEntryKind;

    let (runtime, _file_runtime, root, pane, visual) = file_queue_fixture(app);
    settle(&runtime, visual);
    let endpoint = file_support::remote_endpoint(&HostId::new(), "/fixture");
    let entry = file_support::remote_entry(&endpoint, "fixture.txt", FileEntryKind::File);
    let opened = file_support::remote_entry(&endpoint, "open.txt", FileEntryKind::File).endpoint;
    visual.simulate_resize(size(px(800.), px(700.)));
    visual.update(|window, _| window.activate_window());
    visual.run_until_parked();
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            assert!(!root.workspace_load_pending);
            root.active_file_sftp_selection = None;
            let service = FileEditorService::new(root.services.files.clone().unwrap());
            let executor = root.services.executor.clone();
            root.file_editor_workspace = Some(cx.new(|cx| {
                FileEditorWorkspace::new(
                    service,
                    executor,
                    FileTargetNameLookup::default(),
                    window,
                    cx,
                )
            }));
            let controller = WorkspaceController::from_missing().unwrap();
            root.workspace_files = WorkspaceFileRuntime::from_snapshot(controller.snapshot());
            root.workspace_controller = Some(controller);
            assert!(root.open_file_endpoint_with_lease(opened, None, window, cx));
            root.reconcile_tab_tool_contents(window, cx);
            root.files_pane = None;
            root.sftp_panel = Some(pane.clone());
            root._sftp_panel_subscriptions = root._files_pane_subscriptions.take();
            root.sftp_workbench_tab_open = false;
            assert_eq!(
                root.active_file_browser_target().map(|(target, _)| target),
                Some(endpoint.clone()),
                "the active remote file must own the seeded directory"
            );
        });
        pane.update(app, |pane, cx| {
            pane.set_host_picker_enabled(false, cx);
            pane.set_compact_layout(true, cx);
            file_support::seed_compact_listing(pane, endpoint.clone(), vec![entry]);
        });
        root.update(app, |root, cx| {
            root.show_compact_tool_panel(ToolRailToolId::Sftp, window, cx);
        });
    });
    settle(&runtime, visual);
    visual.update(|window, app| window.draw(app).clear(app));
    visual.update(|window, app| {
        let root = root.read(app);
        assert_eq!(
            root.tool_rail_rendered_compact,
            (true, Some(ToolRailToolId::Sftp))
        );
        assert!(root.compact_tool_drawer_open);
        assert!(root.compact_drawer_focus_handle.is_focused(window));
    });
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.show_compact_tool_panel(ToolRailToolId::System, window, cx);
        });
        window.draw(app).clear(app);
        let root = root.read(app);
        assert_eq!(
            root.tool_rail_rendered_compact,
            (true, Some(ToolRailToolId::System))
        );
        assert!(root.compact_drawer_focus_handle.is_focused(window));
    });
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.show_compact_tool_panel(ToolRailToolId::Sftp, window, cx);
        });
        window.draw(app).clear(app);
        let root = root.read(app);
        assert_eq!(
            root.tool_rail_rendered_compact,
            (true, Some(ToolRailToolId::Sftp))
        );
        assert!(root.compact_drawer_focus_handle.is_focused(window));
    });
    file_support::draw(visual);
    let row = visual
        .debug_bounds("files-row-1-fixture.txt")
        .expect("fixture file row is rendered in the SFTP drawer");
    visual.simulate_mouse_move(row.center(), None, Modifiers::none());
    visual.simulate_mouse_down(row.center(), MouseButton::Right, Modifiers::none());
    visual.simulate_mouse_up(row.center(), MouseButton::Right, Modifiers::none());
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    let (drawer_open, contexts, focused) = visual.update(|window, app| {
        (
            root.read(app).compact_tool_drawer_open,
            window.context_stack(),
            window.focused(app),
        )
    });
    assert!(drawer_open, "right-click must not close the drawer");
    assert!(
        crate::focus_trap_tests::popup_menu_open(visual),
        "menu must be visible"
    );
    assert!(
        contexts.iter().any(|context| context.contains("PopupMenu")),
        "the visible menu must own focus before Escape; focused={focused:?}, contexts={contexts:?}"
    );

    visual.simulate_keystrokes("escape");
    visual.update(|window, app| window.draw(app).clear(app));
    assert!(!crate::focus_trap_tests::popup_menu_open(visual));
    assert!(root.read_with(visual, |root, _| root.compact_tool_drawer_open));
    visual.simulate_keystrokes("escape");
    visual.update(|window, app| window.draw(app).clear(app));
    assert!(!root.read_with(visual, |root, _| root.compact_tool_drawer_open));

    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.show_compact_tool_panel(ToolRailToolId::Sftp, window, cx);
        });
        window.draw(app).clear(app);
    });
    visual.simulate_resize(size(px(1500.), px(700.)));
    visual.update(|window, app| window.draw(app).clear(app));
    visual.update(|window, app| {
        let root = root.read(app);
        assert!(!root.tool_rail_rendered_compact.0);
        assert!(!root.compact_tool_drawer_open);
        assert!(!root.compact_drawer_focus_handle.is_focused(window));
    });
    visual.simulate_resize(size(px(800.), px(700.)));
    visual.update(|window, app| window.draw(app).clear(app));
    visual.update(|window, app| {
        let root = root.read(app);
        assert_eq!(
            root.tool_rail_rendered_compact,
            (true, Some(ToolRailToolId::Sftp))
        );
        assert!(root.compact_tool_drawer_open);
        assert!(root.compact_drawer_focus_handle.is_focused(window));
    });
}

#[gpui_kit::test]
fn transfer_enqueue_blocks_only_targeted_close_and_batch(app: &mut TestAppContext) {
    use crate::features::workspace_tabs::{WorkspaceCloseBatchIntent, WorkspaceTabEvent};

    let (runtime, _file_runtime, root, shared, visual) = file_queue_fixture(app);
    let first_id = TabId::new();
    let second_id = TabId::new();
    let host_id = HostId::new();
    let pane_slot = Rc::new(RefCell::new(None));
    let pane_slot_for_mount = pane_slot.clone();
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.active_file_sftp_selection = None;
            root.services.hosts = Some(HostManagementService::new(Arc::new(EmptyHosts {
                saved: vec![saved_sftp_host(host_id.clone())],
            })));
            let make_tab = |id| {
                sftp_transfer_tab_for_host(
                    id,
                    host_id.clone(),
                    None,
                    &dustterm_domain::files::RemotePath::parse("/fixture").unwrap(),
                    "Transfer",
                )
            };
            let mut controller = WorkspaceController::from_missing().unwrap();
            let mut snapshot = controller.snapshot().clone();
            snapshot.active_tab_id = Some(first_id.clone());
            snapshot.terminal_tabs = vec![make_tab(first_id.clone()), make_tab(second_id.clone())];
            controller.synchronize_snapshot(snapshot).unwrap();
            root.workspace_files = WorkspaceFileRuntime::from_snapshot(controller.snapshot());
            root.workspace_controller = Some(controller);
            root.ensure_workspace_file_tab(&first_id, window, cx);
            root.ensure_workspace_file_tab(&second_id, window, cx);
            *pane_slot_for_mount.borrow_mut() = root.workspace_files.files_pane(&first_id);
        });
    });
    let first = pane_slot.borrow_mut().take().expect("first transfer pane");
    visual.update(|window, app| {
        first.update(app, file_support::begin_enqueue_barrier);
        root.update(app, |root, cx| {
            let workbench_id = root.sftp_workbench_tab_id.clone();
            let batch = WorkspaceCloseBatchIntent::ToRight {
                anchor_tab_id: TabId::new(),
                tab_ids: vec![first_id.clone(), second_id.clone(), workbench_id.clone()],
            };
            root.handle_workspace_tab_event(&WorkspaceTabEvent::CloseBatch(batch), window, cx);
            assert!(root.sftp_workbench_tab_open);
            assert_eq!(
                root.workspace_controller
                    .as_ref()
                    .unwrap()
                    .snapshot()
                    .terminal_tabs
                    .len(),
                2
            );

            root.handle_workspace_tab_event(
                &WorkspaceTabEvent::Close(first_id.clone()),
                window,
                cx,
            );
            assert!(root.workspace_files.files_pane(&first_id).is_some());
            root.handle_workspace_tab_event(
                &WorkspaceTabEvent::Close(second_id.clone()),
                window,
                cx,
            );
            assert!(root.pending_transfer_close_guard.is_some());
            assert!(root.workspace_files.files_pane(&first_id).is_some());
        });
    });
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        assert!(root.workspace_files.files_pane(&second_id).is_none());
        assert!(root.workspace_files.files_pane(&first_id).is_some());
    });
    visual.update(|window, app| {
        first.update(app, |pane, _| file_support::finish_enqueue_barrier(pane));
        root.update(app, |root, cx| {
            root.handle_workspace_tab_event(
                &WorkspaceTabEvent::Close(first_id.clone()),
                window,
                cx,
            );
        });
    });
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        assert!(root.workspace_files.files_pane(&first_id).is_none());
    });
    visual.update(|window, app| {
        shared.update(app, file_support::begin_enqueue_barrier);
        root.update(app, |root, cx| {
            root.close_shared_sftp_workbench(window, cx);
            assert!(root.sftp_workbench_tab_open);
        });
        shared.update(app, |pane, _| file_support::finish_enqueue_barrier(pane));
        root.update(app, |root, cx| {
            root.close_shared_sftp_workbench(window, cx);
            assert!(!root.sftp_workbench_tab_open);
        });
    });
}

fn saved_sftp_host(id: HostId) -> ManagedHost {
    ManagedHost {
        icon: None,
        name: id.as_str().to_owned(),
        id,
        group_id: None,
        note: None,
        protocol: RemoteProtocol::Ssh,
        endpoint: HostEndpoint {
            host: "fixture.invalid".to_owned(),
            port: 22,
            username: "fixture".to_owned(),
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
        revision: ConfigRevision::from_sha256("fixture".to_owned()),
    }
}

#[gpui_kit::test]
fn remote_host_deletion_confirmation_is_root_modal_and_cancellable(app: &mut TestAppContext) {
    let host_id = HostId::new();
    let saved = saved_sftp_host(host_id.clone());
    let (runtime, root, _, visual) = fixture_with_configuration_and_services(
        app,
        Arc::new(EmptyConfiguration),
        move |services| {
            services.with_connections(
                HostManagementService::new(Arc::new(EmptyHosts { saved: vec![saved] })),
                Arc::new(NoRemote),
            )
        },
    );
    settle(&runtime, visual);
    visual.update(|window, app| {
        window.activate_window();
        root.update(app, |root, cx| {
            let panel = root.connections_panel.as_ref().unwrap().clone();
            panel.update(cx, |panel, cx| {
                panel.request_delete_host(&host_id, cx);
            });
        });
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        assert!(root.read(app).connection_prompt_modal_open);
        assert!(
            root.read(app)
                .connections_panel
                .as_ref()
                .unwrap()
                .read(app)
                .root_confirmation_active()
        );
        window.draw(app).clear(app);
        let id: gpui_kit::ElementId = "workbench-connections-confirmation-layer".into();
        assert!(
            gpui_kit::base::test_support::snapshots(window)
                .into_iter()
                .any(|node| node.visible() && node.path().contains(&id)),
            "deletion confirmation must be mounted in the root overlay"
        );
        root.update(app, |root, cx| {
            root.center_panel = CenterPanel::Terminal;
            cx.notify();
        });
        window.draw(app).clear(app);
        assert!(
            gpui_kit::base::test_support::snapshots(window)
                .into_iter()
                .any(|node| node.visible() && node.path().contains(&id)),
            "confirmation remains visible after switching pages"
        );
    });
    visual.simulate_keystrokes("escape");
    settle(&runtime, visual);
    visual.update(|_, cx| {
        let root = root.read(cx);
        assert!(!root.connection_prompt_modal_open);
        let panel = root.connections_panel.as_ref().unwrap().read(cx);
        assert!(!panel.root_confirmation_active());
        assert!(!panel.has_pending_deletion_confirmation());
    });
}

#[gpui_kit::test]
fn sidebar_host_and_group_deletion_keep_active_terminal_workspace(app: &mut TestAppContext) {
    use crate::features::connections::HostNavigationEvent;

    struct HostsWithGroup {
        saved: Vec<ManagedHost>,
        groups: HostGroupSnapshot,
    }

    #[async_trait]
    impl HostManagementRepository for HostsWithGroup {
        async fn ensure_host_writable(&self) -> AppResult<()> {
            Ok(())
        }
        async fn list_hosts(&self) -> AppResult<Vec<ManagedHost>> {
            Ok(self.saved.clone())
        }
        async fn load_host(&self, id: &HostId) -> AppResult<Option<ManagedHost>> {
            Ok(self.saved.iter().find(|host| &host.id == id).cloned())
        }
        async fn save_host(
            &self,
            _: HostId,
            _: HostDraft,
            _: Option<ConfigRevision>,
        ) -> AppResult<ManagedHost> {
            unavailable()
        }
        async fn delete_host(&self, _: &HostId, _: &ConfigRevision) -> AppResult<ManagedHost> {
            unavailable()
        }
        async fn load_groups(&self) -> AppResult<HostGroupSnapshot> {
            Ok(self.groups.clone())
        }
        async fn save_group(
            &self,
            _: HostGroupDraft,
            _: Option<ConfigRevision>,
        ) -> AppResult<HostGroupSnapshot> {
            unavailable()
        }
        async fn delete_group_and_reassign(
            &self,
            _: String,
            _: Option<String>,
            _: ConfigRevision,
            _: Vec<HostDocumentRevision>,
        ) -> AppResult<HostGroupDeletionReceipt> {
            unavailable()
        }
    }

    let host_id = HostId::new();
    let mut saved = saved_sftp_host(host_id.clone());
    saved.group_id = Some("group-a".to_owned());
    let groups = HostGroupSnapshot {
        groups: vec![dustterm_application::connections::management::HostGroup {
            icon: None,
            id: "group-a".into(),
            name: "Test group".into(),
            sort_order: 0,
            created_at: "1".into(),
            updated_at: "1".into(),
        }],
        revision: Some(ConfigRevision::from_sha256("group-rev".into())),
    };
    let (runtime, root, _, visual) = fixture_with_configuration_and_services(
        app,
        Arc::new(EmptyConfiguration),
        move |services| {
            services.with_connections(
                HostManagementService::new(Arc::new(HostsWithGroup {
                    saved: vec![saved],
                    groups,
                })),
                Arc::new(NoRemote),
            )
        },
    );
    settle(&runtime, visual);

    visual.update(|window, app| {
        window.activate_window();
        root.update(app, |root, cx| {
            root.center_panel = CenterPanel::Terminal;
            crate::root::connections::handle_host_navigation_event(
                root,
                &HostNavigationEvent::DeleteHostRequested {
                    host_id: host_id.clone(),
                },
                window,
                cx,
            );
            assert_eq!(
                root.center_panel,
                CenterPanel::Terminal,
            );
        });
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        assert_eq!(root.read(app).center_panel, CenterPanel::Terminal);
        assert!(root.read(app).connection_prompt_modal_open);
        window.draw(app).clear(app);
        let empty_id: gpui_kit::ElementId = "connections-empty-state".into();
        let confirm_id: gpui_kit::ElementId = "connections-delete-host-confirmation".into();
        let nodes = gpui_kit::base::test_support::snapshots(window);
        assert!(
            nodes
                .iter()
                .any(|node| node.visible() && node.path().contains(&confirm_id)),
        );
        assert!(
            !nodes
                .iter()
                .any(|node| node.visible() && node.path().contains(&empty_id)),
        );
    });
    visual.simulate_keystrokes("escape");
    settle(&runtime, visual);
    visual.update(|window, app| {
        assert_eq!(root.read(app).center_panel, CenterPanel::Terminal);
        assert!(!root.read(app).connection_prompt_modal_open);

        root.update(app, |root, cx| {
            crate::root::connections::handle_host_navigation_event(
                root,
                &HostNavigationEvent::DeleteGroupRequested {
                    group_id: "group-a".into(),
                },
                window,
                cx,
            );
            assert_eq!(
                root.center_panel,
                CenterPanel::Terminal,
            );
        });
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        assert_eq!(root.read(app).center_panel, CenterPanel::Terminal);
        assert!(root.read(app).connection_prompt_modal_open);
        window.draw(app).clear(app);
        let empty_id: gpui_kit::ElementId = "connections-empty-state".into();
        let confirm_id: gpui_kit::ElementId = "connections-delete-group-confirmation".into();
        let checkbox_id: gpui_kit::ElementId = "connections-delete-group-include-hosts".into();
        let nodes = gpui_kit::base::test_support::snapshots(window);
        assert!(
            nodes
                .iter()
                .any(|node| node.visible() && node.path().contains(&confirm_id)),
        );
        assert!(
            nodes
                .iter()
                .any(|node| node.visible() && node.path().contains(&checkbox_id)),
        );
        assert!(
            !nodes
                .iter()
                .any(|node| node.visible() && node.path().contains(&empty_id)),
        );
    });
    visual.simulate_keystrokes("escape");
    settle(&runtime, visual);
    visual.update(|window, app| {
        assert_eq!(root.read(app).center_panel, CenterPanel::Terminal);
        assert!(!root.read(app).connection_prompt_modal_open);

        root.update(app, |root, cx| {
            let deleted_id = HostId::new();
            root.selected_host_id = Some(deleted_id);
            handle_connections_event(
                root,
                &ConnectionsEvent::HostDeletionFinished {
                    message: "Test text 2".into(),
                },
                window,
                cx,
            );
            assert!(
                root.selected_host_id.is_none(),
                "deleted host must be cleared from Root selection"
            );
            assert_eq!(root.center_panel, CenterPanel::Terminal);
        });
    });

    // A group form that the user left by going to another page.
    let rename = HostNavigationEvent::RenameGroupRequested {
        group_id: "group-a".into(),
    };
    let delete = HostNavigationEvent::DeleteGroupRequested {
        group_id: "group-a".into(),
    };
    let send = |visual: &mut gpui_kit::VisualTestContext, event: &HostNavigationEvent| {
        visual.update(|window, app| {
            root.update(app, |root, cx| {
                crate::root::connections::handle_host_navigation_event(root, event, window, cx);
            });
        });
        settle(&runtime, visual);
        visual.update(|window, app| window.draw(app).clear(app));
    };
    let leave = |visual: &mut gpui_kit::VisualTestContext| {
        visual.update(|window, app| {
            root.update(app, |root, cx| {
                root.set_center_panel(CenterPanel::Terminal, window, cx);
            });
        });
        settle(&runtime, visual);
    };
    let state = |visual: &mut gpui_kit::VisualTestContext| {
        root.read_with(visual, |root, _| {
            (root.center_panel, root.connection_prompt_modal_open)
        })
    };

    send(visual, &rename);
    assert_eq!(state(visual), (CenterPanel::Connections, false));
    leave(visual);
    send(visual, &rename);
    assert_eq!(
        state(visual),
        (CenterPanel::Connections, false),
        "a form left without changes must not block opening it again"
    );
    send(visual, &delete);
    assert_eq!(
        state(visual),
        (CenterPanel::Terminal, true),
        "a form without changes closes and the question appears"
    );
    visual.simulate_keystrokes("escape");
    settle(&runtime, visual);

    send(visual, &rename);
    leave(visual);
    send(visual, &delete);
    assert_eq!(state(visual), (CenterPanel::Terminal, true));
    visual.simulate_keystrokes("escape");
    settle(&runtime, visual);

    send(visual, &rename);
    visual.simulate_input("changed");
    settle(&runtime, visual);
    leave(visual);
    send(visual, &delete);
    assert_eq!(
        state(visual),
        (CenterPanel::Connections, false),
        "a form with changes comes back instead of being lost"
    );
    visual.update(|window, app| {
        let panel = root.read(app).connections_panel.clone().unwrap();
        panel.update(app, |panel, cx| panel.cancel_group_rename(window, cx));
    });
    settle(&runtime, visual);
    assert_eq!(state(visual), (CenterPanel::Terminal, false));
    send(visual, &delete);
    assert_eq!(state(visual), (CenterPanel::Terminal, true));
}

#[gpui_kit::test]
fn file_selection_queue_keeps_other_side_when_replaced_or_cancelled(app: &mut TestAppContext) {
    let (runtime, _file_runtime, root, pane, visual) = file_queue_fixture(app);
    let old_left = HostId::new();
    let right = HostId::new();
    let new_left = HostId::new();
    visual.update(|_, app| {
        pane.update(app, |pane, cx| {
            file_support::request_saved_host(pane, FilePaneSide::Left, old_left.clone(), cx)
        });
        pane.update(app, |pane, cx| {
            file_support::request_saved_host(pane, FilePaneSide::Right, right.clone(), cx)
        });
    });
    settle(&runtime, visual);
    visual.update(|_, app| {
        root.update(app, |root, _| {
            assert_eq!(root.pending_file_sftp_selections.len(), 2);
        });
        pane.update(app, |pane, cx| {
            file_support::request_saved_host(pane, FilePaneSide::Left, new_left.clone(), cx)
        });
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let hosts = root
                .pending_file_sftp_selections
                .iter()
                .map(|request| request.host_id.clone())
                .collect::<Vec<_>>();
            assert_eq!(hosts, vec![right.clone(), new_left.clone()]);
            root.active_file_sftp_selection = root.pending_file_sftp_selections.pop_front();
            let request = root
                .active_file_sftp_selection
                .as_ref()
                .expect("first request")
                .clone();
            handle_connections_event(
                root,
                &ConnectionsEvent::SftpSelectionFinished {
                    request_id: request.request_id,
                    message: None,
                    interrupted: false,
                },
                window,
                cx,
            );
            assert_eq!(
                root.active_file_sftp_selection
                    .as_ref()
                    .map(|request| &request.host_id),
                Some(&new_left)
            );
        });
    });
    settle(&runtime, visual);
    visual.update(|_, app| {
        root.update(app, |root, _| {
            assert!(root.active_file_sftp_selection.is_none());
            assert!(root.pending_file_sftp_selections.is_empty());
        })
    });
}

#[gpui_kit::test]
fn late_file_selection_receipt_after_navigation_does_not_rebind(app: &mut TestAppContext) {
    let (runtime, _file_runtime, root, pane, visual) = file_queue_fixture(app);
    let host_id = HostId::new();
    visual.update(|_, app| {
        pane.update(app, |pane, cx| {
            file_support::request_saved_host(pane, FilePaneSide::Left, host_id.clone(), cx)
        })
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let before = file_support::panel_endpoint(pane.read(cx), FilePaneSide::Left);
            root.active_file_sftp_selection = root.pending_file_sftp_selections.pop_front();
            let request = root
                .active_file_sftp_selection
                .as_ref()
                .expect("pending selection")
                .clone();
            root.set_center_panel(CenterPanel::Terminal, window, cx);
            handle_connections_event(
                root,
                &ConnectionsEvent::SftpSelectionReady {
                    request_id: request.request_id,
                    endpoint: FileEndpoint::remote(host_id, "/after").expect("remote target"),
                    initial_local_directory: None,
                },
                window,
                cx,
            );
            assert_eq!(root.center_panel, CenterPanel::Terminal);
            assert_eq!(
                file_support::panel_endpoint(pane.read(cx), FilePaneSide::Left),
                before
            );
            assert!(root.active_file_sftp_selection.is_none());
        })
    });
}

#[gpui_kit::test]
fn file_host_creation_waits_for_modal_close_and_preserves_original_side(app: &mut TestAppContext) {
    let (runtime, _file_runtime, root, pane, visual) = file_queue_fixture(app);
    let host_id = HostId::new();
    visual.update(|_, app| {
        pane.update(app, |pane, cx| {
            file_support::request_saved_host(pane, FilePaneSide::Right, host_id.clone(), cx)
        })
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let request = root
                .pending_file_sftp_selections
                .pop_front()
                .expect("source request");
            root.active_file_sftp_selection = None;
            root.pending_sftp_host_creation = Some(PendingSftpHostCreation {
                request_id: "creation".to_owned(),
                workbench_tab_id: root.sftp_workbench_tab_id.clone(),
                navigation_generation: root.surface_navigation_generation,
                saved_host: Some((host_id.clone(), true)),
                origin: Some(request.origin.clone()),
            });
            root.connections_modal_open = true;
            root.resume_sftp_host_creation(window, cx);
            assert!(root.pending_sftp_host_creation.is_some());
            assert!(root.active_file_sftp_selection.is_none());
            root.connections_modal_open = false;
            root.resume_sftp_host_creation(window, cx);
            assert!(root.pending_sftp_host_creation.is_none());
            let resumed = root
                .active_file_sftp_selection
                .as_ref()
                .expect("selection resumed");
            assert_eq!(resumed.host_id, host_id);
            assert_eq!(resumed.origin.side, FilePaneSide::Right);
            assert_eq!(resumed.origin.generation, request.origin.generation);
        })
    });
}

#[gpui_kit::test]
fn transfer_endpoint_changes_wait_for_cas_and_cannot_revive_closed_tab(app: &mut TestAppContext) {
    let (runtime, _file_runtime, root, _, visual) = file_queue_fixture(app);
    let tab_id = TabId::new();
    let original_host = HostId::new();
    let new_host = HostId::new();
    let pane_slot = Rc::new(RefCell::new(None));
    let pane_slot_for_mount = pane_slot.clone();
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.active_file_sftp_selection = None;
            root.services.hosts = Some(HostManagementService::new(Arc::new(EmptyHosts {
                saved: vec![
                    saved_sftp_host(original_host.clone()),
                    saved_sftp_host(new_host.clone()),
                ],
            })));
            let tab = sftp_transfer_tab_for_host(
                tab_id.clone(),
                original_host.clone(),
                None,
                &dustterm_domain::files::RemotePath::parse("/old").expect("valid path"),
                "Transfer",
            );
            let mut controller = WorkspaceController::from_missing().expect("workspace controller");
            let mut snapshot = controller.snapshot().clone();
            snapshot.active_tab_id = Some(tab_id.clone());
            snapshot.terminal_tabs.push(tab);
            controller
                .synchronize_snapshot(snapshot)
                .expect("transfer descriptor");
            root.workspace_files = WorkspaceFileRuntime::from_snapshot(controller.snapshot());
            root.workspace_controller = Some(controller);
            root.center_panel = CenterPanel::Files;
            root.files_workspace_selection = FilesWorkspaceSelection::TransferTab(tab_id.clone());
            root.ensure_workspace_file_tab(&tab_id, window, cx);
            *pane_slot_for_mount.borrow_mut() = root.workspace_files.files_pane(&tab_id);
            let controller = root.workspace_controller.as_mut().expect("controller");
            let request = controller
                .begin_save()
                .expect("begin save")
                .expect("dirty workspace");
            controller
                .finish_save(
                    &request.request_id,
                    WorkspaceSessionSaveOutcome::Conflict {
                        latest: WorkspaceSessionLoad::Missing,
                    },
                )
                .expect("conflict receipt");
        })
    });
    let pane = pane_slot
        .borrow_mut()
        .take()
        .expect("transfer pane restored");
    let left = FileEndpoint::remote(new_host.clone(), "/new-left").expect("remote target");
    visual.update(|_, app| {
        pane.update(app, |pane, cx| {
            file_support::bind_host_target(pane, FilePaneSide::Left, left.clone(), cx);
            file_support::close_active_host_tab(pane, FilePaneSide::Right, cx);
        })
    });
    settle(&runtime, visual);
    visual.update(|_, app| root.update(app, |root, cx| {
        assert_eq!(
            root.workspace_files.pending_transfer_endpoints(&tab_id),
            Some((left.clone(), None)),
            "actual panel endpoints: left={:?}, right={:?}; root status={:?}",
            file_support::panel_endpoint(pane.read(cx), FilePaneSide::Left),
            file_support::panel_endpoint(pane.read(cx), FilePaneSide::Right),
            root.status,
        );
        let controller = root.workspace_controller.as_mut().expect("controller");
        assert!(matches!(controller.snapshot().terminal_tabs.first(), Some(WorkspaceSessionTab::SftpTransfer {
            left_host_id: None, right_host_id: Some(host), ..
        }) if host == &original_host));
        controller.confirm_overwrite_latest().expect("user resolves conflict");
        root.refresh_workspace_views(cx);
        let controller = root.workspace_controller.as_mut().expect("controller");
        assert!(matches!(controller.snapshot().terminal_tabs.first(), Some(WorkspaceSessionTab::SftpTransfer {
            left_host_id: Some(host), right_host_id: None, initial_right_path: None, ..
        }) if host == &new_host), "snapshot={:?}", controller.snapshot());
        let request = controller.begin_save().expect("begin save").expect("dirty workspace");
        controller.finish_save(&request.request_id, WorkspaceSessionSaveOutcome::Conflict {
            latest: WorkspaceSessionLoad::Missing,
        }).expect("conflict receipt");
    }));
    visual.update(|_, app| {
        pane.update(app, |pane, cx| {
            file_support::bind_host_target(
                pane,
                FilePaneSide::Right,
                FileEndpoint::Local {
                    path: "C:/new-right".into(),
                },
                cx,
            );
        })
    });
    settle(&runtime, visual);
    let closing_host = HostId::new();
    visual.update(|_, app| {
        root.update(app, |root, _| {
            root.active_file_sftp_selection = Some(FileSftpSelectionRequest {
                request_id: "fixture-busy-close".to_owned(),
                host_id: HostId::new(),
                origin: FileSftpOrigin {
                    source: FilesWorkspaceSelection::Workbench,
                    pane_id: 0,
                    side: FilePaneSide::Left,
                    generation: 0,
                    navigation_generation: root.surface_navigation_generation,
                },
            });
        });
        pane.update(app, |pane, cx| {
            file_support::request_saved_host(pane, FilePaneSide::Left, closing_host.clone(), cx)
        });
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let request = root
                .pending_file_sftp_selections
                .pop_front()
                .expect("closing tab request");
            assert_eq!(request.host_id, closing_host);
            root.active_file_sftp_selection = Some(request.clone());
            let controller = root.workspace_controller.as_mut().expect("controller");
            controller
                .confirm_overwrite_latest()
                .expect("user resolves conflict");
            let mut snapshot = controller.snapshot().clone();
            snapshot.terminal_tabs.retain(|tab| tab.id() != &tab_id);
            snapshot.active_tab_id = None;
            controller
                .synchronize_snapshot(snapshot)
                .expect("close descriptor");
            root.cancel_file_sftp_selections_for_tab(&tab_id, cx);
            root.remove_workspace_file_tab_after_close(&tab_id);
            root.refresh_workspace_views(cx);
            assert!(
                !root
                    .workspace_controller
                    .as_ref()
                    .expect("controller")
                    .snapshot()
                    .terminal_tabs
                    .iter()
                    .any(|tab| tab.id() == &tab_id)
            );
            assert!(
                !pane
                    .read(cx)
                    .host_selection_is_current(request.origin.side, request.origin.generation)
            );
            handle_connections_event(
                root,
                &ConnectionsEvent::SftpSelectionReady {
                    request_id: request.request_id,
                    endpoint: FileEndpoint::remote(closing_host, "/late").expect("remote target"),
                    initial_local_directory: None,
                },
                window,
                cx,
            );
            assert!(root.active_file_sftp_selection.is_none());
            assert!(
                !root
                    .workspace_controller
                    .as_ref()
                    .expect("controller")
                    .snapshot()
                    .terminal_tabs
                    .iter()
                    .any(|tab| tab.id() == &tab_id)
            );
        })
    });
    settle(&runtime, visual);
}

fn assert_compact_files_placement_keeps_rows(
    app: &mut TestAppContext,
    placement: ToolRailPanelPlacement,
    minimum_list_height: f32,
) {
    use gpui_kit::{px, size};
    use dustterm_application::preferences::ToolRailToolId;

    let (runtime, _file_runtime, root, _pane, _directory, _entry, visual) =
        compact_editor_fixture(app);
    visual.simulate_resize(size(px(1440.), px(900.)));
    file_support::draw(visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let mut settings = SettingsSnapshot::default();
            settings
                .tool_rail
                .panel_placements
                .insert(ToolRailToolId::Sftp, placement);
            root.settings_snapshot = Some(settings);
            root.remap_tool_rail_settings(window, cx);
        });
        window.draw(app).clear(app);
    });
    file_support::draw(visual);

    let list = visual
        .debug_bounds("files-browser-list-1")
        .unwrap_or_else(|| panic!("{placement:?} did not mount the file list"));
    assert!(
        list.size.height > px(minimum_list_height),
        "{placement:?} collapsed the file browser: {list:?}"
    );
    let row = visual
        .debug_bounds("files-row-1-next.txt")
        .unwrap_or_else(|| panic!("{placement:?} did not lay out file rows"));
    assert!(
        row.origin.y >= list.origin.y && row.bottom() <= list.bottom(),
        "file row escaped the list in {placement:?}: row={row:?}, list={list:?}"
    );
    assert!(
        visual.debug_bounds("rr-files-transfer-history").is_none(),
        "empty local files browser should hide the idle transfer bar in {placement:?}"
    );
    let _runtime = runtime;
}

#[gpui_kit::test]
fn left_tool_panel_host_preserves_compact_files_browser_height(app: &mut TestAppContext) {
    assert_compact_files_placement_keeps_rows(app, ToolRailPanelPlacement::Left, 240.);
}

#[gpui_kit::test]
fn bottom_tool_panel_host_preserves_compact_files_browser_height(app: &mut TestAppContext) {
    assert_compact_files_placement_keeps_rows(app, ToolRailPanelPlacement::Bottom, 100.);
}

#[gpui_kit::test]
fn floating_tool_panel_host_preserves_compact_files_browser_height(app: &mut TestAppContext) {
    assert_compact_files_placement_keeps_rows(app, ToolRailPanelPlacement::Center, 240.);
}
