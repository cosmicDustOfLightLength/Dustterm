
use std::{
    cell::RefCell,
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    rc::Rc,
    sync::{Arc, Mutex},
};

use gpui_kit::{AppContext as _, Context, Entity, TestAppContext, VisualTestContext, Window};
use dustterm_application::{
    AppResult, ApplicationTaskExecutor, ProfileService,
    connections::{
        management::{
            HostAuthenticationMode, HostDocumentRevision, HostDraft, HostGroup,
            HostGroupDeletionReceipt, HostGroupDraft, HostGroupSnapshot, HostManagementRepository,
            HostManagementService, HostSftpOptions, HostTerminalOptions,
            ManagedHost,
        },
    },
    preferences::{
        DefaultLocalShellProvider, ProfileDraft, ProfileRepository, ProfileRevision,
        VersionedProfile,
    },
};
use dustterm_domain::{
    connections::{HostEndpoint, RemoteProtocol},
    identity::HostId,
    preferences::{ConfigRevision, ConfigurationMode, ConfigurationRecoveryState, TerminalProfile},
    sessions::LocalSessionTarget,
};
use tokio::{
    runtime::{Builder, Runtime},
    sync::Semaphore,
};

use super::{ConnectionsEditorKind, ConnectionsPanel, HostEditorSection};

type PortFuture<'a, T> = Pin<Box<dyn Future<Output = AppResult<T>> + Send + 'a>>;

struct ReadOnlyHostDirectory {
    rows: Vec<ManagedHost>,
    groups: Vec<HostGroup>,
}

impl HostManagementRepository for ReadOnlyHostDirectory {
    fn ensure_host_writable<'a, 'f>(&'a self) -> PortFuture<'f, ()>
    where
        'a: 'f,
        Self: 'f,
    {
        panic!("Test text")
    }

    fn list_hosts<'a, 'f>(&'a self) -> PortFuture<'f, Vec<ManagedHost>>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(async { Ok(self.rows.clone()) })
    }

    fn load_host<'a, 'b, 'f>(&'a self, id: &'b HostId) -> PortFuture<'f, Option<ManagedHost>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async move { Ok(self.rows.iter().find(|host| &host.id == id).cloned()) })
    }

    fn save_host<'a, 'f>(
        &'a self,
        _: HostId,
        _: HostDraft,
        _: Option<ConfigRevision>,
    ) -> PortFuture<'f, ManagedHost>
    where
        'a: 'f,
        Self: 'f,
    {
        panic!("Test text 2")
    }

    fn delete_host<'a, 'b, 'c, 'f>(
        &'a self,
        _: &'b HostId,
        _: &'c ConfigRevision,
    ) -> PortFuture<'f, ManagedHost>
    where
        'a: 'f,
        'b: 'f,
        'c: 'f,
        Self: 'f,
    {
        panic!("Test text 3")
    }

    fn load_groups<'a, 'f>(&'a self) -> PortFuture<'f, HostGroupSnapshot>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(async {
            Ok(HostGroupSnapshot {
                groups: self.groups.clone(),
                revision: None,
            })
        })
    }

    fn save_group<'a, 'f>(
        &'a self,
        _: HostGroupDraft,
        _: Option<ConfigRevision>,
    ) -> PortFuture<'f, HostGroupSnapshot>
    where
        'a: 'f,
        Self: 'f,
    {
        panic!("Test text 4")
    }

    fn delete_group_and_reassign<'a, 'f>(
        &'a self,
        _: String,
        _: Option<String>,
        _: ConfigRevision,
        _: Vec<HostDocumentRevision>,
    ) -> PortFuture<'f, HostGroupDeletionReceipt>
    where
        'a: 'f,
        Self: 'f,
    {
        panic!("Test text 5")
    }
}

struct DelayedProfileDirectory {
    release_default: Arc<Semaphore>,
    selected: Option<(Arc<Mutex<VersionedProfile>>, Arc<Semaphore>)>,
}

impl ProfileRepository for DelayedProfileDirectory {
    fn list_profiles<'a, 'f>(&'a self) -> PortFuture<'f, Vec<TerminalProfile>>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(async {
            self.release_default
                .acquire()
                .await
                .unwrap()
                .forget();
            Ok(vec![default_profile()])
        })
    }

    fn list_versioned_profiles<'a, 'f>(&'a self) -> PortFuture<'f, Vec<VersionedProfile>>
    where
        'a: 'f,
        Self: 'f,
    {
        Box::pin(async {
            Ok(self
                .selected
                .as_ref()
                .map(|(profile, _)| vec![profile.lock().unwrap().clone()])
                .unwrap_or_default())
        })
    }

    fn get_profile<'a, 'b, 'f>(&'a self, id: &'b str) -> PortFuture<'f, Option<VersionedProfile>>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        Box::pin(async move {
            let Some((profile, release)) = &self.selected else {
                panic!("Profile")
            };
            release.acquire().await.expect("Profile gate").forget();
            let current = profile.lock().unwrap().clone();
            Ok((current.profile.id == id).then_some(current))
        })
    }

    fn save_profile<'a, 'f>(
        &'a self,
        _: ProfileDraft,
        _: Option<ConfigRevision>,
    ) -> PortFuture<'f, VersionedProfile>
    where
        'a: 'f,
        Self: 'f,
    {
        panic!("Profile 2")
    }

    fn delete_profile<'a, 'b, 'f>(&'a self, _: &'b str, _: ConfigRevision) -> PortFuture<'f, bool>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        panic!("Profile 3")
    }

    fn set_default_profile<'a, 'b, 'f>(
        &'a self,
        _: &'b str,
        _: Vec<ProfileRevision>,
    ) -> PortFuture<'f, VersionedProfile>
    where
        'a: 'f,
        'b: 'f,
        Self: 'f,
    {
        panic!("Profile 4")
    }
}

struct NoPlatformShellFallback;

impl DefaultLocalShellProvider for NoPlatformShellFallback {
    fn resolve_default(&self) -> AppResult<LocalSessionTarget> {
        panic!("Profile Shell")
    }
}

fn default_profile() -> TerminalProfile {
    TerminalProfile {
        icon: None,
        id: "fixture-default".into(),
        name: "Default terminal".into(),
        shell: "C:\\fixture\\pwsh.exe".into(),
        args: vec!["-NoLogo".into()],
        cwd: Some("C:\\fixture".into()),
        env: BTreeMap::from([("FIXTURE".into(), "profile".into())]),
        is_default: true,
        sidebar_group_id: None,
        sort_order: 0,
        created_at: "1".into(),
        updated_at: "1".into(),
    }
}

fn delayed_profiles() -> (ProfileService, Arc<Semaphore>) {
    let release_default = Arc::new(Semaphore::new(0));
    let service = ProfileService::new(
        Arc::new(DelayedProfileDirectory {
            release_default: release_default.clone(),
            selected: None,
        }),
        Arc::new(NoPlatformShellFallback),
    );
    (service, release_default)
}

pub(in crate::features::connections) fn fixture(
    app: &mut TestAppContext,
    rows: Vec<ManagedHost>,
    groups: Vec<HostGroup>,
) -> (Runtime, Entity<ConnectionsPanel>, &mut VisualTestContext) {
    fixture_with_profiles(app, rows, groups, None)
}

fn fixture_with_profiles(
    app: &mut TestAppContext,
    rows: Vec<ManagedHost>,
    groups: Vec<HostGroup>,
    profiles: Option<ProfileService>,
) -> (Runtime, Entity<ConnectionsPanel>, &mut VisualTestContext) {
    fixture_with_services_and_profiles(app, rows, groups, profiles)
}

pub(in crate::features::connections) fn fixture_with_credential_resolver(
    app: &mut TestAppContext,
    rows: Vec<ManagedHost>,
    groups: Vec<HostGroup>,
    resolver: Arc<dyn dustterm_application::connections::CredentialResolver>,
) -> (Runtime, Entity<ConnectionsPanel>, &mut VisualTestContext) {
    fixture_with_services_profiles_and_resolver(app, rows, groups, None, Some(resolver))
}

fn fixture_with_services_and_profiles(
    app: &mut TestAppContext,
    rows: Vec<ManagedHost>,
    groups: Vec<HostGroup>,
    profiles: Option<ProfileService>,
) -> (Runtime, Entity<ConnectionsPanel>, &mut VisualTestContext) {
    fixture_with_services_profiles_and_resolver(app, rows, groups, profiles, None)
}

fn fixture_with_services_profiles_and_resolver(
    app: &mut TestAppContext,
    rows: Vec<ManagedHost>,
    groups: Vec<HostGroup>,
    profiles: Option<ProfileService>,
    resolver: Option<Arc<dyn dustterm_application::connections::CredentialResolver>>,
) -> (Runtime, Entity<ConnectionsPanel>, &mut VisualTestContext) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let hosts = HostManagementService::new(Arc::new(ReadOnlyHostDirectory { rows, groups }));
    let hosts = match resolver {
        Some(resolver) => hosts.with_local_environment_resolver(resolver),
        None => hosts,
    };
    app.update(|app| {
        crate::init(app);
        app.set_reduce_motion(true);
    });
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let panel = cx.new(|cx| {
            let panel = ConnectionsPanel::new(
                hosts,
                executor,
                ConfigurationRecoveryState {
                    mode: ConfigurationMode::ReadWrite,
                    issues: Vec::new(),
                },
                window,
                cx,
            );
            if let Some(profiles) = profiles {
                panel.with_profiles(profiles, cx)
            } else {
                panel
            }
        });
        *mounted.borrow_mut() = Some(panel.clone());
        gpui_kit::base::Root::new(panel, window, cx)
    });
    let panel = slot.borrow_mut().take().unwrap();
    pump_runtime(&runtime, visual);
    visual.update(|_, app| {
        assert!(!panel.read(app).loading);
        assert!(
            !panel.read(app).local_hosts.loading,
        );
        assert!(panel.read(app).status.is_none());
    });
    (runtime, panel, visual)
}

fn pump_runtime(runtime: &Runtime, visual: &mut VisualTestContext) {
    for _ in 0..3 {
        visual.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
    }
    draw(visual);
}

fn draw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    visual.update(|window, app| window.draw(app).clear(app));
    visual.run_until_parked();
}

pub(in crate::features::connections) fn update_panel(
    panel: &Entity<ConnectionsPanel>,
    visual: &mut VisualTestContext,
    action: impl FnOnce(&mut ConnectionsPanel, &mut Window, &mut Context<ConnectionsPanel>),
) {
    visual.update(|window, app| panel.update(app, |panel, cx| action(panel, window, cx)));
    draw(visual);
}

fn close_clean_editor(panel: &Entity<ConnectionsPanel>, visual: &mut VisualTestContext) {
    update_panel(panel, visual, |panel, window, cx| {
        panel.cancel_editor(window, cx)
    });
    visual.update(|_, app| {
        let panel = panel.read(app);
        assert!(panel.editor.is_none());
        assert!(panel.local_hosts.editor.is_none());
        assert!(!panel.pending_editor_discard);
        assert!(!panel.editor_open());
        assert_eq!(panel.active_editor_kind, None);
    });
}

#[gpui_kit::test]
fn duplicate_sftp_as_ssh_preserves_endpoint_without_modifying_source(app: &mut TestAppContext) {
    let mut source = existing_host();
    source.protocol = RemoteProtocol::Sftp;
    let id = source.id.clone();
    let (_runtime, panel, visual) = fixture(app, vec![source.clone()], Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.duplicate_saved_host_as_ssh(&id, window, cx);
    });
    visual.update(|_, app| {
        let panel = panel.read(app);
        let editor = panel.editor.as_ref().expect("SSH copy editor");
        assert_eq!(editor.protocol, RemoteProtocol::Ssh);
        assert!(
            editor.original.is_none(),
            "the copy must not own source credentials or revision"
        );
        assert_eq!(
            editor.inputs.host.read(app).value().as_str(),
            source.endpoint.host
        );
        assert_eq!(
            editor.inputs.port.read(app).value().as_str(),
            source.endpoint.port.to_string()
        );
        assert_eq!(panel.rows[0].protocol, RemoteProtocol::Sftp);
    });
    close_clean_editor(&panel, visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.duplicate_saved_host(&id, window, cx);
    });
    visual.update(|_, app| {
        assert_eq!(
            panel.read(app).editor.as_ref().unwrap().protocol,
            RemoteProtocol::Sftp
        )
    });
    close_clean_editor(&panel, visual);
}

#[gpui_kit::test]
fn untouched_remote_editors_close_without_discard_after_frames(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    for protocol in [
        RemoteProtocol::Ssh,
        RemoteProtocol::Sftp,
        RemoteProtocol::Telnet,
        RemoteProtocol::Serial,
    ] {
        update_panel(&panel, visual, |panel, window, cx| {
            panel.create_host_with_protocol(protocol, window, cx);
        });
        visual.update(|_, app| {
            assert_eq!(panel.read(app).editor.as_ref().unwrap().protocol, protocol)
        });
        close_clean_editor(&panel, visual);
    }
}

#[gpui_kit::test]
fn untouched_protocol_navigation_and_group_preselection_stay_clean(app: &mut TestAppContext) {
    let group = HostGroup {
        icon: None,
        id: "fixture-group".into(),
        name: "Test group".into(),
        sort_order: 0,
        created_at: "1".into(),
        updated_at: "1".into(),
    };
    let (_runtime, panel, visual) = fixture(app, Vec::new(), vec![group]);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host_in_group(Some("fixture-group"), window, cx);
    });
    for protocol in [
        RemoteProtocol::Sftp,
        RemoteProtocol::Serial,
        RemoteProtocol::Telnet,
        RemoteProtocol::Ssh,
    ] {
        update_panel(&panel, visual, |panel, window, cx| {
            panel.activate_remote_protocol(protocol, window, cx);
        });
        for section in HostEditorSection::for_protocol(protocol) {
            update_panel(&panel, visual, |panel, window, cx| {
                panel.select_editor_section(*section, window, cx)
            });
        }
    }
    visual.update(|_, app| {
        assert_eq!(
            panel
                .read(app)
                .editor
                .as_ref()
                .unwrap()
                .selected_group
                .as_deref(),
            Some("fixture-group")
        );
    });
    close_clean_editor(&panel, visual);
}

#[gpui_kit::test]
fn new_host_defaults_to_last_explicitly_selected_group(app: &mut TestAppContext) {
    let group = HostGroup {
        icon: None,
        id: "fixture-group".into(),
        name: "Test group".into(),
        sort_order: 0,
        created_at: "1".into(),
        updated_at: "1".into(),
    };
    let (_runtime, panel, visual) = fixture(app, Vec::new(), vec![group]);

    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
    });
    visual.update(|_, app| {
        assert_eq!(
            panel.read(app).editor.as_ref().unwrap().selected_group,
            None
        );
    });
    close_clean_editor(&panel, visual);

    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host_in_group(Some("fixture-group"), window, cx);
    });
    close_clean_editor(&panel, visual);

    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
    });
    visual.update(|_, app| {
        assert_eq!(
            panel
                .read(app)
                .editor
                .as_ref()
                .unwrap()
                .selected_group
                .as_deref(),
            Some("fixture-group")
        );
    });
    close_clean_editor(&panel, visual);

    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host_in_group(None, window, cx);
    });
    visual.update(|_, app| {
        assert_eq!(
            panel.read(app).editor.as_ref().unwrap().selected_group,
            None
        );
    });
    close_clean_editor(&panel, visual);

    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
    });
    visual.update(|_, app| {
        assert_eq!(
            panel.read(app).editor.as_ref().unwrap().selected_group,
            None
        );
    });
    close_clean_editor(&panel, visual);
}

#[gpui_kit::test]
fn shared_inputs_reverted_after_protocol_switch_close_without_discard(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    for change_tags in [false, true] {
        update_panel(&panel, visual, |panel, window, cx| {
            panel.begin_create_host(window, cx);
            let inputs = &panel.editor.as_ref().unwrap().inputs;
            let input = if change_tags {
                &inputs.tags
            } else {
                &inputs.name
            };
            input.update(cx, |input, cx| input.replace_all("Temporary value", window, cx));
        });
        update_panel(&panel, visual, |panel, window, cx| {
            panel.activate_remote_protocol(RemoteProtocol::Telnet, window, cx);
        });
        update_panel(&panel, visual, |panel, window, cx| {
            let inputs = &panel.editor.as_ref().unwrap().inputs;
            let input = if change_tags {
                &inputs.tags
            } else {
                &inputs.name
            };
            input.update(cx, |input, cx| input.replace_all("", window, cx));
        });
        close_clean_editor(&panel, visual);
    }
}

#[gpui_kit::test]
fn reverted_authentication_and_group_close_without_discard(app: &mut TestAppContext) {
    let group = HostGroup {
        icon: None,
        id: "fixture-group".into(),
        name: "Test group".into(),
        sort_order: 0,
        created_at: "1".into(),
        updated_at: "1".into(),
    };
    let (_runtime, panel, visual) = fixture(app, Vec::new(), vec![group]);
    for field in 0..2 {
        update_panel(&panel, visual, |panel, window, cx| {
            panel.begin_create_host(window, cx)
        });
        update_panel(&panel, visual, |panel, window, cx| match field {
            0 => panel.set_authentication_mode(HostAuthenticationMode::Agent, window, cx),
            _ => panel.select_editor_group(Some("fixture-group".into()), cx),
        });
        update_panel(&panel, visual, |panel, window, cx| match field {
            0 => panel.set_authentication_mode(HostAuthenticationMode::Password, window, cx),
            _ => panel.select_editor_group(None, cx),
        });
        close_clean_editor(&panel, visual);
    }
}

#[test]
fn only_a_saved_ssh_host_starts_with_the_extras() {
    use super::super::form::starts_plain_shell;
    assert!(starts_plain_shell(None));
    let mut host = existing_host();
    host.protocol = RemoteProtocol::Ssh;
    host.terminal_options.plain_shell = false;
    assert!(!starts_plain_shell(Some(&host)));
    host.protocol = RemoteProtocol::Sftp;
    assert!(starts_plain_shell(Some(&host)));
}

fn existing_host() -> ManagedHost {
    ManagedHost {
        icon: None,
        id: HostId::new(),
        group_id: None,
        name: "Test text 6".into(),
        note: Some("Test text \n".into()),
        protocol: RemoteProtocol::Ssh,
        endpoint: HostEndpoint {
            host: "fixture.example.test".into(),
            port: 2222,
            username: "tester".into(),
        },
        authentication: None,
        authentication_mode: HostAuthenticationMode::Agent,
        serial: None,
        tags: vec!["fixture".into()],
        sort_order: 10,
        alive_check: None,
        connect_timeout_ms: 12_000,
        keepalive_interval_ms: Some(30_000),
        terminal_options: HostTerminalOptions::default(),
        sftp_options: HostSftpOptions::default(),
        created_at: "1".into(),
        updated_at: "2".into(),
        revision: ConfigRevision::from_sha256("fixture-revision".into()),
    }
}

#[gpui_kit::test]
fn saved_host_and_reverted_input_close_without_discard(app: &mut TestAppContext) {
    let host = existing_host();
    let id = host.id.clone();
    let (_runtime, panel, visual) = fixture(app, vec![host], Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.edit_host(&id, window, cx)
    });
    close_clean_editor(&panel, visual);
    update_panel(&panel, visual, |panel, window, cx| {
        panel.edit_host(&id, window, cx)
    });
    for value in ["Temporary change", "Test text 6"] {
        update_panel(&panel, visual, |panel, window, cx| {
            panel
                .editor
                .as_ref()
                .unwrap()
                .inputs
                .name
                .update(cx, |input, cx| {
                    input.replace_all(value, window, cx);
                });
        });
    }
    close_clean_editor(&panel, visual);
}

#[gpui_kit::test]
fn hidden_dirty_protocol_requires_discard_and_preserves_cancelled_draft(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_host(window, cx);
        let inputs = &panel.editor.as_ref().unwrap().inputs;
        inputs
            .name
            .update(cx, |input, cx| input.replace_all("Unsaved SSH", window, cx));
        inputs.secret.update(cx, |input, cx| {
            input.replace_all("fixture-secret", window, cx)
        });
    });
    let (name, secret) = visual.update(|_, app| {
        let editor = panel.read(app).editor.as_ref().unwrap();
        (editor.inputs.name.clone(), editor.inputs.secret.clone())
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_remote_protocol(RemoteProtocol::Telnet, window, cx);
        panel.cancel_editor(window, cx);
    });
    visual.update(|_, app| {
        assert!(panel.read(app).pending_editor_discard);
        assert!(panel.read(app).editor.is_some());
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.keep_editor_open(window, cx)
    });
    visual.update(|_, app| {
        assert!(!panel.read(app).pending_editor_discard);
        assert_eq!(
            panel.read(app).active_editor_kind,
            Some(ConnectionsEditorKind::Remote)
        );
        assert_eq!(name.read(app).value().as_str(), "Unsaved SSH");
        assert!(!secret.read(app).value().is_empty());
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.cancel_editor(window, cx)
    });
    visual.update(|_, app| assert!(panel.read(app).pending_editor_discard));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.confirm_discard_editor(window, cx)
    });
    visual.update(|_, app| {
        assert!(panel.read(app).editor.is_none());
        assert!(!panel.read(app).pending_editor_discard);
        assert!(!panel.read(app).editor_open());
        assert!(
            secret.read(app).value().is_empty(),
        );
    });
}

#[gpui_kit::test]
fn untouched_local_and_local_remote_roundtrip_close_without_discard(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx);
    });
    close_clean_editor(&panel, visual);

    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx);
    });
    let profile_id = visual.update(|_, app| {
        panel
            .read(app)
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .profile_id
            .clone()
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_remote_protocol(RemoteProtocol::Sftp, window, cx);
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.activate_local_host_editor(window, cx);
    });
    visual.update(|_, app| {
        let panel = panel.read(app);
        assert_eq!(panel.active_editor_kind, Some(ConnectionsEditorKind::Local));
        assert_eq!(
            panel.local_hosts.editor.as_ref().unwrap().profile_id,
            profile_id
        );
        assert!(!panel.local_host_is_dirty(app));
    });
    close_clean_editor(&panel, visual);
}

#[gpui_kit::test]
fn reverted_local_name_closes_without_discard(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx);
    });
    let original_name = visual.update(|_, app| {
        panel
            .read(app)
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .name
            .read(app)
            .value()
            .to_string()
    });
    for value in ["Test text 7".to_owned(), original_name] {
        update_panel(&panel, visual, |panel, window, cx| {
            panel
                .local_hosts
                .editor
                .as_ref()
                .unwrap()
                .name
                .update(cx, |input, cx| {
                    input.replace_all(value, window, cx);
                });
        });
    }
    close_clean_editor(&panel, visual);
}

#[gpui_kit::test]
fn dirty_local_discard_keeps_then_clears_environment(app: &mut TestAppContext) {
    let (_runtime, panel, visual) = fixture(app, Vec::new(), Vec::new());
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx);
        panel
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .env
            .update(cx, |input, cx| {
                input.replace_all("FIXTURE_ENV=manual", window, cx);
            });
    });
    let env = visual.update(|_, app| {
        panel
            .read(app)
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .env
            .clone()
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.cancel_editor(window, cx)
    });
    visual.update(|_, app| {
        assert!(panel.read(app).pending_editor_discard);
        assert!(panel.read(app).local_hosts.editor.is_some());
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.keep_editor_open(window, cx)
    });
    visual.update(|_, app| {
        assert!(!panel.read(app).pending_editor_discard);
        assert!(panel.read(app).local_host_is_dirty(app));
        assert!(!env.read(app).value().is_empty());
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.cancel_editor(window, cx)
    });
    visual.update(|_, app| assert!(panel.read(app).pending_editor_discard));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.confirm_discard_editor(window, cx)
    });
    visual.update(|_, app| {
        let panel = panel.read(app);
        assert!(panel.local_hosts.editor.is_none());
        assert!(panel.local_hosts.pending_action.is_none());
        assert!(!panel.pending_editor_discard);
        assert!(!panel.editor_open());
        assert!(env.read(app).value().is_empty());
    });
}

#[gpui_kit::test]
fn local_default_receipt_keeps_pristine_and_cannot_reopen_closed_editor(app: &mut TestAppContext) {
    let (profiles, release) = delayed_profiles();
    let (runtime, panel, visual) =
        fixture_with_profiles(app, Vec::new(), Vec::new(), Some(profiles));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx);
    });
    pump_runtime(&runtime, visual);
    visual.update(|_, app| {
        let panel = panel.read(app);
        assert!(
            panel
                .local_hosts
                .editor
                .as_ref()
                .unwrap()
                .shell
                .read(app)
                .value()
                .is_empty()
        );
        assert!(!panel.local_host_is_dirty(app));
    });
    close_clean_editor(&panel, visual);
    release.add_permits(1);
    pump_runtime(&runtime, visual);
    visual.update(|_, app| {
        assert!(
            panel.read(app).local_hosts.editor.is_none(),
        );
        assert!(!panel.read(app).editor_open());
    });

    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx);
    });
    release.add_permits(1);
    pump_runtime(&runtime, visual);
    visual.update(|_, app| {
        let panel = panel.read(app);
        let editor = panel.local_hosts.editor.as_ref().unwrap();
        assert_eq!(
            editor.shell.read(app).value().as_str(),
            default_profile().shell
        );
        assert_eq!(editor.cwd.read(app).value().as_str(), "C:\\fixture");
        assert_eq!(editor.args.read(app).value().as_str(), "-NoLogo");
        assert!(!editor.env.read(app).value().is_empty());
        assert!(
            !panel.local_host_is_dirty(app),
        );
    });
    close_clean_editor(&panel, visual);
}

#[gpui_kit::test]
fn late_local_defaults_preserve_user_inputs_and_dirty_close_guard(app: &mut TestAppContext) {
    let (profiles, release) = delayed_profiles();
    let (runtime, panel, visual) =
        fixture_with_profiles(app, Vec::new(), Vec::new(), Some(profiles));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx);
    });
    pump_runtime(&runtime, visual);
    update_panel(&panel, visual, |panel, window, cx| {
        let editor = panel.local_hosts.editor.as_ref().unwrap();
        editor
            .name
            .update(cx, |input, cx| input.replace_all("Manual name", window, cx));
        editor.shell.update(cx, |input, cx| {
            input.replace_all("C:\\manual\\shell.exe", window, cx)
        });
        editor
            .args
            .update(cx, |input, cx| input.replace_all("--manual", window, cx));
        editor.env.update(cx, |input, cx| {
            input.replace_all("FIXTURE_ENV=manual", window, cx)
        });
    });
    release.add_permits(1);
    pump_runtime(&runtime, visual);
    visual.update(|_, app| {
        let panel = panel.read(app);
        let editor = panel.local_hosts.editor.as_ref().unwrap();
        assert_eq!(editor.name.read(app).value().as_str(), "Manual name");
        assert_eq!(
            editor.shell.read(app).value().as_str(),
            "C:\\manual\\shell.exe"
        );
        assert_eq!(editor.args.read(app).value().as_str(), "--manual");
        assert!(editor.env.read(app).value().as_str() == "FIXTURE_ENV=manual");
        assert_eq!(editor.cwd.read(app).value().as_str(), "C:\\fixture");
        assert!(panel.local_host_is_dirty(app));
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.cancel_editor(window, cx)
    });
    visual.update(|_, app| {
        assert!(panel.read(app).pending_editor_discard);
        assert!(panel.read(app).local_hosts.editor.is_some());
    });
    update_panel(&panel, visual, |panel, window, cx| {
        panel.confirm_discard_editor(window, cx)
    });
    visual.update(|_, app| {
        assert!(panel.read(app).local_hosts.editor.is_none());
        assert!(!panel.read(app).pending_editor_discard);
        assert!(!panel.read(app).editor_open());
    });
}

#[gpui_kit::test]
fn local_host_picker_applies_latest_shared_profile_without_losing_edits(app: &mut TestAppContext) {
    let release_default = Arc::new(Semaphore::new(0));
    let release_selected = Arc::new(Semaphore::new(0));
    let mut profile = default_profile();
    profile.id = "stored-profile".into();
    profile.name = "Stored Profile".into();
    profile.is_default = false;
    let row = Arc::new(Mutex::new(VersionedProfile {
        profile,
        revision: ConfigRevision::from_sha256("stored-revision".into()),
    }));
    let profiles = ProfileService::new(
        Arc::new(DelayedProfileDirectory {
            release_default: release_default.clone(),
            selected: Some((row.clone(), release_selected.clone())),
        }),
        Arc::new(NoPlatformShellFallback),
    );
    let (runtime, panel, visual) =
        fixture_with_profiles(app, Vec::new(), Vec::new(), Some(profiles));
    update_panel(&panel, visual, |panel, window, cx| {
        panel.begin_create_local_host(None, window, cx)
    });
    pump_runtime(&runtime, visual);
    let picker = visual.update(|window, _| {
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .find(|node| {
                node.path()
                    .iter()
                    .any(|id| id == &gpui_kit::ElementId::from("connections-local-profile-picker"))
            })
            .expect("local Profile picker")
            .bounds()
            .center()
    });
    visual.simulate_click(picker, Default::default());
    draw(visual);
    let item = visual.update(|window, _| {
        let items = gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .filter(|node| node.visible() && node.role() == Some(gpui_kit::Role::MenuItem))
            .collect::<Vec<_>>();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label(), Some("Stored Profile"));
        items[0].bounds().center()
    });
    visual.simulate_click(item, Default::default());
    draw(visual);
    row.lock().unwrap().profile.shell = "C:\\updated\\pwsh.exe".into();
    update_panel(&panel, visual, |panel, window, cx| {
        panel
            .local_hosts
            .editor
            .as_ref()
            .unwrap()
            .cwd
            .update(cx, |input, cx| {
                input.replace_all("C:\\user-change", window, cx)
            });
    });
    release_selected.add_permits(1);
    pump_runtime(&runtime, visual);
    visual.update(|_, app| {
        let editor = panel.read(app).local_hosts.editor.as_ref().unwrap();
        assert_eq!(
            editor.shell.read(app).value().as_str(),
            "C:\\updated\\pwsh.exe"
        );
        assert_eq!(editor.cwd.read(app).value().as_str(), "C:\\user-change");
        assert_eq!(editor.args.read(app).value().as_str(), "-NoLogo");
        assert_eq!(editor.env.read(app).value().as_str(), "FIXTURE=profile");
    });
    release_default.add_permits(1);
    pump_runtime(&runtime, visual);
    visual.update(|_, app| {
        assert_eq!(
            panel
                .read(app)
                .local_hosts
                .editor
                .as_ref()
                .unwrap()
                .shell
                .read(app)
                .value()
                .as_str(),
            "C:\\updated\\pwsh.exe"
        )
    });
}

#[path = "connections_editor_interactions.rs"]
mod interaction_tests;

#[gpui_kit::test]
fn sidebar_container_cancel_releases_intent(app: &mut TestAppContext) {
    let host = existing_host();
    let (runtime, panel, visual) = fixture(app, vec![host.clone()], Vec::new());
    update_panel(&panel, visual, |panel, _, cx| {
        assert!(panel.request_connect_host_for_container(&host.id, "container-a".into(), cx));
        assert!(panel.sidebar_container_intent_is_current("container-a"));
        panel.cancel_connection_request(cx);
        assert!(!panel.sidebar_container_intent_is_current("container-a"));
        assert!(!panel.request_connect_host_for_container(&HostId::new(), "missing".into(), cx));
    });
    pump_runtime(&runtime, visual);
    visual.update(|_, app| {
        let panel = panel.read(app);
        assert!(!panel.sidebar_container_intent_is_current("container-a"));
    });
}

#[path = "connections_probe_lifecycle.rs"]
mod probe_lifecycle_tests;

#[path = "connections_editor_scroll.rs"]
mod scroll_tests;
