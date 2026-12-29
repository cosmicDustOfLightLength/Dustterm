
use std::{cell::RefCell, rc::Rc, sync::Arc};

use async_trait::async_trait;
use gpui_kit::{
    AppContext as _, Entity, Focusable as _, MouseButton, Role, Subscription, TestAppContext,
    VisualTestContext, Window,
};
use dustterm_application::{
    AppResult, ApplicationTaskExecutor,
    connections::{
        management::{
            HostDocumentRevision, HostDraft, HostGroupDeletionReceipt, HostGroupDraft,
            HostGroupSnapshot, HostManagementRepository, HostManagementService,
        },
    },
};
use dustterm_domain::preferences::{ConfigurationMode, ConfigurationRecoveryState};
use tokio::runtime::{Builder, Runtime};

use super::super::HostNavigation;
use super::{ConfigRevision, HostGroup, HostId, HostNavigationEvent, ManagedHost, RemoteProtocol};

struct MenuDirectory {
    rows: Vec<ManagedHost>,
    groups: Vec<HostGroup>,
}

#[async_trait]
impl HostManagementRepository for MenuDirectory {
    async fn ensure_host_writable(&self) -> AppResult<()> {
        panic!("Test text")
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
        panic!("Test text 2")
    }

    async fn delete_host(&self, _: &HostId, _: &ConfigRevision) -> AppResult<ManagedHost> {
        panic!("Test text 3")
    }

    async fn load_groups(&self) -> AppResult<HostGroupSnapshot> {
        Ok(HostGroupSnapshot {
            groups: self.groups.clone(),
            revision: None,
        })
    }

    async fn save_group(
        &self,
        _: HostGroupDraft,
        _: Option<ConfigRevision>,
    ) -> AppResult<HostGroupSnapshot> {
        panic!("Test text 4")
    }

    async fn delete_group_and_reassign(
        &self,
        _: String,
        _: Option<String>,
        _: ConfigRevision,
        _: Vec<HostDocumentRevision>,
    ) -> AppResult<HostGroupDeletionReceipt> {
        panic!("Test text 5")
    }
}

fn fixture(
    app: &mut TestAppContext,
    rows: Vec<ManagedHost>,
    groups: Vec<HostGroup>,
    mode: ConfigurationMode,
    events: Rc<RefCell<Vec<HostNavigationEvent>>>,
) -> (
    Runtime,
    Entity<HostNavigation>,
    Subscription,
    &mut VisualTestContext,
) {
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let hosts = HostManagementService::new(Arc::new(MenuDirectory {
        rows,
        groups,
    }));
    let slot = Rc::new(RefCell::new(None));
    let mounted = slot.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let navigation = cx.new(|cx| {
            HostNavigation::new(
                hosts,
                None,
                executor,
                ConfigurationRecoveryState {
                    mode,
                    issues: Vec::new(),
                },
                window,
                cx,
            )
        });
        *mounted.borrow_mut() = Some(navigation.clone());
        gpui_kit::base::Root::new(navigation, window, cx)
    });
    let navigation = slot.borrow_mut().take().unwrap();
    let subscription = visual.update(|_, app| {
        app.subscribe(&navigation, move |_, event: &HostNavigationEvent, _| {
            events.borrow_mut().push(event.clone());
        })
    });
    for _ in 0..4 {
        visual.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
    }
    draw(visual);
    visual.update(|_, app| {
        let navigation = navigation.read(app);
        assert!(!navigation.loading);
        assert!(navigation.status.is_none());
    });
    (runtime, navigation, subscription, visual)
}

fn init(app: &mut TestAppContext) {
    app.update(|app| {
        crate::init(app);
        app.set_reduce_motion(true);
    });
}

fn draw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
}

fn open_menu(visual: &mut VisualTestContext, selector: &str) -> Vec<String> {
    draw(visual);
    let target = visual.update(|window, _| {
        let id = selector.to_owned().into();
        gpui_kit::base::test_support::find(window, &[], &id)
            .unwrap()
            .bounds()
            .center()
    });
    visual.simulate_mouse_down(target, MouseButton::Right, Default::default());
    visual.simulate_mouse_up(target, MouseButton::Right, Default::default());
    draw(visual);
    visual.update(|window, _| {
        let nodes = gpui_kit::base::test_support::snapshots(window);
        assert_eq!(
            nodes
                .iter()
                .filter(|node| node.visible() && node.role() == Some(Role::Menu))
                .count(),
            1,
        );
        nodes
            .into_iter()
            .filter(|node| node.visible() && node.role() == Some(Role::MenuItem))
            .filter_map(|node| node.label().map(str::to_owned))
            .collect()
    })
}

fn click_menu_item(visual: &mut VisualTestContext, label: &str) {
    let target = visual.update(|window, _| {
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .find(|node| {
                node.visible() && node.role() == Some(Role::MenuItem) && node.label() == Some(label)
            })
            .unwrap_or_else(|| panic!("Test text {label}"))
            .bounds()
            .center()
    });
    visual.simulate_mouse_move(target, None, Default::default());
    visual.simulate_click(target, Default::default());
    draw(visual);
}

#[gpui_kit::test]
fn clear_search_restores_directory_and_focus(app: &mut TestAppContext) {
    init(app);
    let row = super::host("fixture", "fixture.invalid", None, &[]);
    let selector = format!("host-navigation-host-{}", row.id.as_str()).into();
    let (_runtime, navigation, _subscription, visual) = fixture(
        app,
        vec![row],
        Vec::new(),
        ConfigurationMode::ReadWrite,
        Rc::new(RefCell::new(Vec::new())),
    );
    let label = crate::locale::text("Clear search");
    let clear_button = |window: &Window| {
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .find(|node| node.visible() && node.label() == Some(label.as_ref()))
    };

    visual.update(|window, app| {
        assert!(clear_button(window).is_none());
        navigation
            .read(app)
            .search_input
            .read(app)
            .focus_handle(app)
            .focus(window, app);
    });
    draw(visual);
    visual.simulate_input("unmatched");
    draw(visual);
    let target = visual.update(|window, app| {
        assert_eq!(navigation.read(app).search, "unmatched");
        assert!(gpui_kit::base::test_support::find(window, &[], &selector).is_none());
        let frame =
            gpui_kit::base::test_support::find(window, &[], &"host-navigation-search-frame".into())
                .unwrap()
                .bounds();
        let icon =
            gpui_kit::base::test_support::find(window, &[], &"host-navigation-search-icon".into())
                .unwrap()
                .bounds();
        let clear = clear_button(window).unwrap().bounds();
        assert_eq!(icon.left() - frame.left(), frame.right() - clear.right());
        clear.center()
    });
    visual.simulate_click(target, Default::default());
    draw(visual);

    visual.update(|window, app| {
        let navigation = navigation.read(app);
        let input = navigation.search_input.read(app);
        assert!(input.value().is_empty());
        assert!(navigation.search.is_empty());
        assert!(input.focus_handle(app).is_focused(window));
        assert!(clear_button(window).is_none());
        assert!(gpui_kit::base::test_support::find(window, &[], &selector).is_some());
    });
}

fn group(id: &str) -> HostGroup {
    HostGroup {
        icon: None,
        id: id.to_owned(),
        name: "Fixture group".to_owned(),
        sort_order: 0,
        created_at: "1".to_owned(),
        updated_at: "1".to_owned(),
    }
}

#[gpui_kit::test]
fn remote_menu_new_connection_uses_clicked_group(app: &mut TestAppContext) {
    init(app);
    for (source_group, saved_groups, expected_group) in [
        (None, Vec::new(), None),
        (Some("group:deleted"), Vec::new(), None),
        (
            Some("group:valid"),
            vec![group("group:valid")],
            Some("group:valid"),
        ),
    ] {
        let row = super::host("fixture", "fixture.invalid", source_group, &[]);
        let selector = format!("host-navigation-host-{}", row.id.as_str());
        let events = Rc::new(RefCell::new(Vec::new()));
        let (_runtime, _navigation, _subscription, visual) = fixture(
            app,
            vec![row],
            saved_groups,
            ConfigurationMode::ReadWrite,
            events.clone(),
        );
        let labels = open_menu(visual, &selector);
        assert!(!labels.contains(&crate::locale::text("Refresh hosts").to_string()));
        assert!(labels.contains(&crate::locale::text("Add connection to this group…").to_string()));
        if expected_group.is_none() {
            assert!(!labels.contains(&crate::locale::text("Move to group").to_string()));
        }
        click_menu_item(
            visual,
            &crate::locale::text("Add connection to this group…"),
        );
        assert_eq!(
            &*events.borrow(),
            &[HostNavigationEvent::CreateHostRequested {
                group_id: expected_group.map(str::to_owned),
                group_explicit: true,
            }],
        );
    }
}

#[gpui_kit::test]
fn background_menu_marks_group_not_explicit(app: &mut TestAppContext) {
    init(app);
    let events = Rc::new(RefCell::new(Vec::new()));
    let row = super::host("fixture", "fixture.invalid", None, &[]);
    let (_runtime, _navigation, _subscription, visual) = fixture(
        app,
        vec![row],
        Vec::new(),
        ConfigurationMode::ReadWrite,
        events.clone(),
    );
    draw(visual);
    let import_button_id: gpui_kit::ElementId = "host-navigation-import-ssh-config".into();
    let header_has_import = visual.update(|window, _| {
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .any(|node| node.visible() && node.path().contains(&import_button_id))
    });
    assert!(
        !header_has_import,
    );
    let target = visual.update(|window, _| {
        let viewport = window.visual_viewport_bounds();
        gpui_kit::point(
            viewport.origin.x + gpui_kit::px(80.),
            viewport.bottom() - gpui_kit::px(80.),
        )
    });
    visual.simulate_mouse_down(target, MouseButton::Right, Default::default());
    visual.simulate_mouse_up(target, MouseButton::Right, Default::default());
    draw(visual);
    let refresh = crate::locale::text("Refresh hosts").to_string();
    let add = crate::locale::text("New host…").to_string();
    let labels = visual.update(|window, _| {
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .filter(|node| node.visible() && node.role() == Some(Role::MenuItem))
            .filter_map(|node| node.label().map(str::to_owned))
            .collect::<Vec<_>>()
    });
    assert!(labels.contains(&refresh));
    assert!(labels.contains(&add));
    click_menu_item(visual, &add);
    assert_eq!(
        &*events.borrow(),
        &[HostNavigationEvent::CreateHostRequested {
            group_id: None,
            group_explicit: false,
        }],
    );
}

#[gpui_kit::test]
fn protocol_menu_omits_containers_and_routes_sftp_copy(app: &mut TestAppContext) {
    init(app);
    for protocol in [
        RemoteProtocol::Ssh,
        RemoteProtocol::Sftp,
        RemoteProtocol::Serial,
    ] {
        let mut row = super::host("fixture", "fixture.invalid", None, &[]);
        row.protocol = protocol;
        let id = row.id.clone();
        let selector = format!("host-navigation-host-{}", id.as_str());
        let events = Rc::new(RefCell::new(Vec::new()));
        let (_runtime, _navigation, _subscription, visual) = fixture(
            app,
            vec![row],
            Vec::new(),
            ConfigurationMode::ReadWrite,
            events.clone(),
        );
        let labels = open_menu(visual, &selector);
        assert!(
            !labels.contains(&crate::locale::text("Containers").to_string()),
        );
        let copy_ssh = crate::locale::text("Duplicate as SSH host…").to_string();
        assert_eq!(labels.contains(&copy_ssh), protocol == RemoteProtocol::Sftp);
        if protocol == RemoteProtocol::Serial {
            assert!(!labels.contains(&crate::locale::text("Copy host IP / hostname").to_string()));
        }
        if protocol == RemoteProtocol::Sftp {
            click_menu_item(visual, &copy_ssh);
            let events = events.borrow();
            assert_eq!(
                events.first(),
                Some(&HostNavigationEvent::HostSelected {
                    host_id: id.clone()
                }),
            );
            assert_eq!(
                events.last(),
                Some(&HostNavigationEvent::CopyHostAsSshRequested { host_id: id }),
            );
        }
    }
}

#[gpui_kit::test]
fn external_host_selection_rejects_stale_snapshot(app: &mut TestAppContext) {
    init(app);
    let row = super::host("fixture", "fixture.invalid", Some("source"), &[]);
    let host_id = row.id.clone();
    let events = Rc::new(RefCell::new(Vec::new()));
    let (runtime, navigation, _subscription, visual) = fixture(
        app,
        vec![row],
        vec![group("source"), group("other")],
        ConfigurationMode::ReadWrite,
        events.clone(),
    );

    visual.update(|_, app| assert!(navigation.read(app).collapsed_groups.contains("source")));
    let selected = visual.update(|_, app| {
        navigation.update(app, |navigation, cx| {
            navigation.select_host_in_list(&host_id, cx)
        })
    });
    assert!(selected);
    visual.update(|_, app| assert!(!navigation.read(app).collapsed_groups.contains("source")));
    assert_eq!(
        &*events.borrow(),
        &[HostNavigationEvent::HostSelected {
            host_id: host_id.clone()
        }],
    );

    events.borrow_mut().clear();
    let stale_host_id = HostId::new();
    let selected = visual.update(|_, app| {
        navigation.update(app, |navigation, cx| {
            navigation.select_host_in_list(&stale_host_id, cx)
        })
    });
    assert!(!selected);
    assert!(events.borrow().is_empty());
    visual.update(|_, app| {
        let navigation = navigation.read(app);
        assert_eq!(navigation.selected_host.as_ref(), Some(&host_id));
        assert!(
            navigation
                .feedback
                .as_ref()
                .is_some_and(|feedback| feedback.is_error)
        );
    });
    for _ in 0..4 {
        visual.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
    }
}

#[gpui_kit::test]
fn readonly_host_menu_hides_configuration_writes(app: &mut TestAppContext) {
    init(app);
    let row = super::host("fixture", "fixture.invalid", None, &[]);
    let selector = format!("host-navigation-host-{}", row.id.as_str());
    let events = Rc::new(RefCell::new(Vec::new()));
    let (_runtime, _navigation, _subscription, visual) = fixture(
        app,
        vec![row],
        Vec::new(),
        ConfigurationMode::ReadOnlyRecovery,
        events,
    );
    let labels = open_menu(visual, &selector);
    for en in [
        ("Add connection to this group…"),
        "Edit…",
        "Copy host configuration…",
        "Delete host…",
        "Connection details",
    ] {
        assert!(!labels.contains(&crate::locale::text(en).to_string()));
    }
}

#[gpui_kit::test]
fn local_menu_new_connection_uses_its_displayed_group(app: &mut TestAppContext) {
    init(app);
    for (source_group, saved_groups, expected_group) in [
        (None, Vec::new(), None),
        (Some("group:deleted"), Vec::new(), None),
        (
            Some("group:valid"),
            vec![group("group:valid")],
            Some("group:valid"),
        ),
    ] {
        let profile = super::profile("fixture-local", source_group);
        let events = Rc::new(RefCell::new(Vec::new()));
        let (_runtime, navigation, _subscription, visual) = fixture(
            app,
            Vec::new(),
            saved_groups,
            ConfigurationMode::ReadWrite,
            events.clone(),
        );
        visual.update(|_, app| {
            navigation.update(app, |navigation, cx| {
                navigation.profile_rows = vec![profile];
                cx.notify();
            })
        });
        let labels = open_menu(visual, "host-navigation-profile-fixture-local");
        assert!(!labels.contains(&crate::locale::text("Refresh hosts").to_string()));
        click_menu_item(
            visual,
            &crate::locale::text("Add connection to this group…"),
        );
        assert_eq!(
            &*events.borrow(),
            &[HostNavigationEvent::CreateHostRequested {
                group_id: expected_group.map(str::to_owned),
                group_explicit: true,
            }],
        );
    }
}

#[gpui_kit::test]
fn pinned_container_menu_keeps_details_files_and_remove_on_clicked_pin(app: &mut TestAppContext) {
    init(app);
    let row = super::host("fixture", "fixture.invalid", None, &[]);
    let pin = super::WorkspacePinnedContainer {
        target: super::ContainerTarget {
            host_id: Some(row.id.clone()),
            runtime: super::ContainerRuntime::Podman,
            container_id: "sidebar-container".into(),
        },
        name: "api".into(),
        description: "fixture".into(),
        group_id: None,
    };
    let stable_id = pin.stable_id();
    let events = Rc::new(RefCell::new(Vec::new()));
    let (_runtime, navigation, _subscription, visual) = fixture(
        app,
        vec![row],
        Vec::new(),
        ConfigurationMode::ReadWrite,
        events.clone(),
    );
    visual.update(|_, app| {
        navigation.update(app, |navigation, cx| {
            navigation.pinned_containers = vec![pin];
            cx.notify();
        })
    });
    for (en, expected) in [
        (
            "Container details",
            HostNavigationEvent::PinnedContainerDetailsRequested {
                stable_id: stable_id.clone(),
            },
        ),
        (
            "Open files",
            HostNavigationEvent::PinnedContainerFilesRequested {
                stable_id: stable_id.clone(),
            },
        ),
        (
            "Remove from sidebar",
            HostNavigationEvent::PinnedContainerRemoveRequested {
                stable_id: stable_id.clone(),
            },
        ),
    ] {
        let labels = open_menu(visual, &format!("host-navigation-container-{stable_id}"));
        let label = crate::locale::text(en);
        assert!(labels.contains(&label.to_string()));
        assert!(!labels.contains(&crate::locale::text("Refresh hosts").to_string()));
        events.borrow_mut().clear();
        click_menu_item(visual, &label);
        assert_eq!(&*events.borrow(), &[expected]);
    }
}

