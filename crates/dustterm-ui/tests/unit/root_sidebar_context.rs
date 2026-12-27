
use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::{cell::RefCell, rc::Rc};

use gpui_kit::{px, size};
use dustterm_application::preferences::{ThemeMode, ToolRailPanelPlacement, ToolRailToolId};
use dustterm_domain::files::{DirectoryListing, FileEntryKind};

use crate::root_commands_service;

type CommandsFixture<'a> = (
    Runtime,
    Entity<RootView>,
    Arc<CapturingSessions>,
    &'a mut VisualTestContext,
    Arc<root_commands_service::CatalogCalls>,
);

fn fixture_with_commands(app: &mut TestAppContext) -> CommandsFixture<'_> {
    let calls = Rc::new(RefCell::new(None));
    let calls_slot = calls.clone();
    let fixture = fixture_with_configuration_and_services(
        app,
        Arc::new(SidebarConfiguration::default()),
        move |services| {
            let (commands, catalog_calls) =
                root_commands_service::empty_commands_service_with_calls(services.sessions.clone());
            *calls_slot.borrow_mut() = Some(catalog_calls);
            services
                .with_commands(Arc::new(commands))
        },
    );
    let calls = calls
        .borrow_mut()
        .take()
        .expect("commands fixture attaches catalog counters");
    let (runtime, root, sessions, visual) = fixture;
    (runtime, root, sessions, visual, calls)
}

#[gpui_kit::test]
fn switching_terminal_does_not_reload_snippet_catalog(app: &mut TestAppContext) {
    let (runtime, root, _, visual, calls) = fixture_with_commands(app);
    for _ in 0..10 {
        if calls.snippet_lists.load(Ordering::Acquire) > 0 {
            break;
        }
        settle(&runtime, visual);
    }
    let before = calls.snippet_lists.load(Ordering::Acquire);
    assert!(
        before > 0,
        "fixture must load the snippet catalog before switching terminals"
    );

    visual.update(|_, app| {
        root.update(app, |root, cx| {
            let commands = root.commands_view.clone().expect("commands view");
            commands.update(cx, |view, cx| view.set_session(Some(SessionId::new()), cx));
        });
    });
    settle(&runtime, visual);
    assert_eq!(
        calls.snippet_lists.load(Ordering::Acquire),
        before,
        "switching terminal must not reread the session-independent snippet catalog"
    );
}

#[gpui_kit::test]
fn switching_terminal_does_not_reload_global_catalogs(app: &mut TestAppContext) {
    let (runtime, root, _, visual, calls) = fixture_with_commands(app);
    for _ in 0..10 {
        if calls.snippet_lists.load(Ordering::Acquire) > 0 {
            break;
        }
        settle(&runtime, visual);
    }
    let snippets_before = calls.snippet_lists.load(Ordering::Acquire);
    assert!(
        snippets_before > 0,
        "fixture must load the snippet catalog before switching terminals"
    );
    assert_eq!(
        calls.workflow_lists.load(Ordering::Acquire),
        0,
        "workflow catalog must not load before the panel has a session"
    );

    visual.update(|_, app| {
        root.update(app, |root, cx| {
            let commands = root.commands_view.clone().expect("commands view");
            commands.update(cx, |view, cx| view.set_session(Some(SessionId::new()), cx));
        });
    });
    settle(&runtime, visual);
    assert_eq!(
        calls.workflow_lists.load(Ordering::Acquire),
        1,
        "first session change must load the global workflow catalog once"
    );

    visual.update(|_, app| {
        root.update(app, |root, cx| {
            let commands = root.commands_view.clone().expect("commands view");
            commands.update(cx, |view, cx| view.set_session(Some(SessionId::new()), cx));
        });
    });
    settle(&runtime, visual);
    assert_eq!(
        calls.workflow_lists.load(Ordering::Acquire),
        1,
        "switching terminals must not reread the global workflow catalog"
    );
    assert_eq!(calls.snippet_lists.load(Ordering::Acquire), snippets_before);
}

fn activate_commands_surface(root: &Entity<RootView>, visual: &mut VisualTestContext) {
    visual.update(|window, app| {
        window.activate_window();
        window.focus(&root.read(app).focus_handle.clone(), app);
    });
    visual.run_until_parked();
    visual.update(|window, app| {
        window.draw(app).clear(app);
        root.update(app, |root, cx| {
            assert!(
                !root.tool_panel_overlay_focus_is_blocked(window, cx),
                "command fixture must own input: active={}, preferences={}, connections={}, confirmation={}, prompt={}",
                window.is_window_active(),
                root.preferences_tab_is_selected(),
                root.connections_modal_open,
                root.root_confirmation_owner.is_some(),
                root.connection_prompt_modal_open,
            );
        });
    });
}

fn assert_snippets_content_is_visible(visual: &mut VisualTestContext) {
    visual.update(|window, app| {
        window.draw(app).clear(app);
        let host: gpui_kit::ElementId = "command-snippets-view".into();
        assert!(
            gpui_kit::base::test_support::snapshots(window)
                .into_iter()
                .any(|node| node.visible() && node.path().contains(&host)),
            "snippet content must have a visible control in its actual host",
        );
    });
}

fn settle_snippets_host_frames(runtime: &Runtime, visual: &mut VisualTestContext) {
    for _ in 0..6 {
        visual.update(|window, app| {
            window.simulate_next_frame(app);
            window.draw(app).clear(app);
        });
        settle(runtime, visual);
    }
}

#[gpui_kit::test]
fn snippets_navigation_keeps_one_entity_across_hosts_and_resize(app: &mut TestAppContext) {
    let (runtime, root, sessions, visual, _) = fixture_with_commands(app);
    settle(&runtime, visual);
    visual.simulate_resize(size(px(1500.), px(900.)));
    activate_commands_surface(&root, visual);
    let entity_id = visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.open_snippets_content(window, cx);
            let commands = root.commands_view.clone().expect("commands view");
            commands.update(cx, |view, cx| view.select_workflows(cx));
            root.open_snippets_content(window, cx);
            assert_eq!(root.center_panel, CenterPanel::Commands);
            commands.entity_id()
        })
    });
    settle(&runtime, visual);
    visual.update(|window, app| window.draw(app).clear(app));
    assert_snippets_content_is_visible(visual);

    for collapsed in [true, false] {
        visual.update(|_, app| {
            root.update(app, |root, cx| {
                root.set_host_sidebar_collapsed(collapsed, cx);
                assert_eq!(root.center_panel, CenterPanel::Commands);
                assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), entity_id);
            });
        });
        settle(&runtime, visual);
        visual.update(|window, app| window.draw(app).clear(app));
        assert_snippets_content_is_visible(visual);
    }

    for width in [800., 1500.] {
        visual.simulate_resize(size(px(width), px(900.)));
        visual.update(|window, app| window.draw(app).clear(app));
        visual.update(|window, app| {
            root.update(app, |root, cx| {
                assert_eq!(root.center_panel, CenterPanel::Commands);
                assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), entity_id);
                assert!(!root.snippets_mounted_in_tool_rail(window, cx));
            });
        });
    }

    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.toggle_tool_rail_panel(ToolRailToolId::Snippets, window, cx);
            assert_eq!(root.center_panel, CenterPanel::Terminal);
            assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), entity_id);
        });
    });
    settle(&runtime, visual);
    visual.update(|window, app| window.draw(app).clear(app));
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            assert!(root.snippets_mounted_in_tool_rail(window, cx));
            root.open_snippets_content(window, cx);
            assert_eq!(root.center_panel, CenterPanel::Terminal);
            assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), entity_id);
            root.right_dock_collapsed = true;
            root.open_snippets_content(window, cx);
            assert!(!root.right_dock_collapsed);
            assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), entity_id);
        });
    });
    visual.update(|window, app| window.draw(app).clear(app));
    assert_snippets_content_is_visible(visual);

    for width in [800., 1500.] {
        visual.simulate_resize(size(px(width), px(900.)));
        visual.update(|window, app| window.draw(app).clear(app));
        settle(&runtime, visual);
        visual.update(|window, app| {
            root.update(app, |root, cx| {
                assert_eq!(root.center_panel, CenterPanel::Terminal);
                assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), entity_id);
                assert!(root.snippets_mounted_in_tool_rail(window, cx));
            });
        });
    }

    let target = SessionTarget::Ssh(SshSessionTarget {
        host_id: HostId::new(),
        working_directory: None,
        command: None,
    });
    *sessions.live.lock().unwrap() = Some(LiveSession::new(target.clone()));
    let pane_id = open_live_terminal(&root, visual, target);
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.open_snippets_content(window, cx);
            let tab_entity = root.commands_view.as_ref().unwrap().entity_id();
            assert_ne!(tab_entity, entity_id);
            assert_eq!(root.center_panel, CenterPanel::Terminal);
            assert_eq!(
                root.workspace_controller
                    .as_ref()
                    .unwrap()
                    .snapshot()
                    .focused_pane_id
                    .as_ref(),
                Some(&pane_id),
            );
            root.open_snippets_content(window, cx);
            assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), tab_entity);
        });
    });
}

#[gpui_kit::test]
fn snippet_host_buttons_preserve_view_and_respect_modal(app: &mut TestAppContext) {
    use crate::features::commands::SnippetHostMoveRequested;

    let (runtime, root, _, visual, _) = fixture_with_commands(app);
    settle(&runtime, visual);
    visual.simulate_resize(size(px(1500.), px(900.)));
    activate_commands_surface(&root, visual);
    let (entity_id, search_focus) = visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.open_snippets_content(window, cx);
            let commands = root.commands_view.clone().expect("commands view");
            commands.update(cx, |view, cx| {
                view.set_snippet_query("retained query".to_owned(), window, cx);
            });
            let focus = window.focused(cx).expect("snippet search focused");
            (commands.entity_id(), focus)
        })
    });
    settle(&runtime, visual);
    visual.update(|window, app| window.draw(app).clear(app));

    for width in [1500., 800.] {
        visual.simulate_resize(size(px(width), px(900.)));
        visual.update(|window, app| window.draw(app).clear(app));
        settle(&runtime, visual);
        click_root_button(visual, "commands-move-to-rail");
        settle_snippets_host_frames(&runtime, visual);
        visual.update(|window, app| {
            window.draw(app).clear(app);
            root.update(app, |root, cx| {
                assert_ne!(root.center_panel, CenterPanel::Commands);
                assert!(root.snippets_mounted_in_tool_rail(window, cx));
                assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), entity_id);
                assert_eq!(window.focused(cx), Some(search_focus.clone()));
                root.open_snippets_content(window, cx);
                assert_ne!(root.center_panel, CenterPanel::Commands);
            });
        });
        settle(&runtime, visual);
        visual.update(|window, app| window.draw(app).clear(app));
        click_root_button(visual, "commands-move-to-center");
        settle_snippets_host_frames(&runtime, visual);
        visual.update(|window, app| {
            window.draw(app).clear(app);
            root.update(app, |root, cx| {
                assert_eq!(root.center_panel, CenterPanel::Commands);
                assert!(!root.snippets_mounted_in_tool_rail(window, cx));
                assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), entity_id);
                assert_eq!(window.focused(cx), Some(search_focus.clone()));
            });
            let query_visible = gpui_kit::base::test_support::snapshots(window)
                .into_iter()
                .any(|node| node.value() == Some("retained query"));
            assert!(query_visible, "search value remains visible after moving");
        });
    }

    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.connections_modal_open = true;
            window.focus(&root.connections_modal_focus_handle, cx);
        });
        window.draw(app).clear(app);
        root.update(app, |root, cx| {
            let modal_focus = window.focused(cx);
            assert!(modal_focus.is_some());
            assert!(
                root.move_snippets_host(SnippetHostMoveRequested::ToolRail, window, cx)
                    .is_err()
            );
            assert_eq!(root.center_panel, CenterPanel::Commands);
            assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), entity_id);
            assert_eq!(window.focused(cx), modal_focus);
        });
    });
}

#[gpui_kit::test]
fn snippets_settings_remap_preserves_modal_focus(app: &mut TestAppContext) {
    let (runtime, root, _, visual, _) = fixture_with_commands(app);
    settle(&runtime, visual);
    visual.simulate_resize(size(px(1500.), px(900.)));
    activate_commands_surface(&root, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.open_snippets_content(window, cx);
            root.connections_modal_open = true;
            window.focus(&root.connections_modal_focus_handle, cx);
        });
        window.draw(app).clear(app);
    });
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let entity_id = root.commands_view.as_ref().unwrap().entity_id();
            let focused = window.focused(cx);
            assert!(focused.is_some());
            let mut settings = root.settings_snapshot.clone().expect("settings loaded");
            settings
                .tool_rail
                .panel_placements
                .insert(ToolRailToolId::Snippets, ToolRailPanelPlacement::Left);
            root.tool_rail_state
                .toggle(&settings.tool_rail, ToolRailToolId::Snippets);
            root.apply_settings_snapshot(settings, window, cx);
            assert_eq!(root.center_panel, CenterPanel::Terminal);
            assert!(root.connections_modal_open);
            assert_eq!(window.focused(cx), focused);
            assert_eq!(root.commands_view.as_ref().unwrap().entity_id(), entity_id);
        });
        window.draw(app).clear(app);
    });
}

#[derive(Default)]
struct SidebarConfiguration {
    saves: AtomicUsize,
}

#[gpui_kit::test]
fn opening_snippets_rail_restores_the_underlying_workspace(app: &mut TestAppContext) {
    let (runtime, root, sessions, visual) = fixture(app);
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.center_panel = CenterPanel::Commands;
            root.toggle_tool_rail_panel(ToolRailToolId::Snippets, window, cx);
            assert_eq!(root.center_panel, CenterPanel::Terminal);
            root.toggle_tool_rail_panel(ToolRailToolId::Snippets, window, cx);
        });
    });

    let target = SessionTarget::Ssh(SshSessionTarget {
        host_id: HostId::new(),
        working_directory: None,
        command: None,
    });
    *sessions.live.lock().unwrap() = Some(LiveSession::new(target.clone()));
    let pane_id = open_live_terminal(&root, visual, target);
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let before = root
                .workspace_controller
                .as_ref()
                .unwrap()
                .snapshot()
                .clone();
            root.center_panel = CenterPanel::Commands;
            root.toggle_tool_rail_panel(ToolRailToolId::Snippets, window, cx);
            let after = root.workspace_controller.as_ref().unwrap().snapshot();
            assert_eq!(root.center_panel, CenterPanel::Terminal);
            assert_eq!(after.active_tab_id, before.active_tab_id);
            assert_eq!(after.focused_pane_id.as_ref(), Some(&pane_id));
        });
    });
}

#[async_trait]
impl SettingsRepository for SidebarConfiguration {
    async fn load_settings(&self) -> AppResult<VersionedSettings> {
        EmptyConfiguration.load_settings().await
    }

    async fn save_settings(
        &self,
        settings: SettingsSnapshot,
        _: Option<ConfigRevision>,
    ) -> AppResult<VersionedSettings> {
        self.saves.fetch_add(1, Ordering::AcqRel);
        Ok(VersionedSettings {
            settings,
            revision: None,
        })
    }
}

#[async_trait]
impl ConfigurationRepository for SidebarConfiguration {
    fn recovery_state(&self) -> ConfigurationRecoveryState {
        EmptyConfiguration.recovery_state()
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

#[gpui_kit::test]
fn layout_settings_echo_preserves_terminal_configuration(app: &mut TestAppContext) {
    let (runtime, root, _, visual) =
        fixture_with_configuration(app, Arc::new(SidebarConfiguration::default()));
    settle(&runtime, visual);
    for theme_mode in [ThemeMode::Light, ThemeMode::Dark, ThemeMode::System] {
        visual.update(|window, app| {
            root.update(app, |root, cx| {
                let mut settings = root.settings_snapshot.clone().expect("settings loaded");
                assert!(
                    root.workbench_layout_intent.is_none(),
                    "initial layout saved"
                );
                settings.theme_mode = theme_mode;
                root.apply_settings_snapshot(settings.clone(), window, cx);
                let generation = root.palette_update_generation;
                settings.workbench_layout.host_sidebar_collapsed = !root.host_sidebar_collapsed;
                settings.workbench_layout.host_sidebar_width = 260;
                root.apply_settings_snapshot(settings.clone(), window, cx);
                assert_eq!(
                    root.palette_update_generation, generation,
                    "layout readback must not reconfigure terminal sessions"
                );
                assert_eq!(
                    root.host_sidebar_collapsed,
                    settings.workbench_layout.host_sidebar_collapsed
                );
                assert_eq!(root.settings_snapshot.as_ref(), Some(&settings));

                settings.terminal.font_size += 1;
                settings.workbench_layout.host_sidebar_collapsed = !root.host_sidebar_collapsed;
                root.apply_settings_snapshot(settings.clone(), window, cx);
                assert_ne!(
                    root.palette_update_generation, generation,
                    "a real terminal preference must still be applied"
                );
                let current_layout = settings.workbench_layout.clone();
                root.workbench_layout_intent =
                    Some(crate::root::workbench::PendingWorkbenchLayout {
                        request_id: 99,
                        layout: current_layout.clone(),
                    });
                settings.workbench_layout.host_sidebar_collapsed = !root.host_sidebar_collapsed;
                root.apply_settings_snapshot(settings, window, cx);
                assert_eq!(
                    root.host_sidebar_collapsed, current_layout.host_sidebar_collapsed,
                    "an older readback must not overwrite the pending layout intent"
                );
                assert_eq!(
                    root.workbench_layout_intent.as_ref().unwrap().layout,
                    current_layout
                );
                root.accept_workbench_layout_receipt(99, current_layout, cx);
                assert!(root.workbench_layout_intent.is_none());
            });
        });
        settle(&runtime, visual);
    }
}

#[gpui_kit::test]
fn sftp_listing_survives_host_sidebar_toggle(app: &mut TestAppContext) {
    let configuration = Arc::new(SidebarConfiguration::default());
    let (runtime, root, sessions, visual) = fixture_with_configuration(app, configuration.clone());
    settle(&runtime, visual);
    visual.simulate_resize(size(px(1500.), px(900.)));
    visual.update(|window, _| window.activate_window());
    let host_id = HostId::new();
    let endpoint = FileEndpoint::remote(host_id.clone(), "/current").unwrap();
    let target = SessionTarget::Ssh(SshSessionTarget {
        host_id,
        working_directory: Some("/startup".into()),
        command: None,
    });
    let mut live = LiveSession::new(target.clone());
    live.engine
        .process_output(b"\x1b]7;file://fixture/current\x07");
    *sessions.live.lock().unwrap() = Some(live);
    let pane_id = open_live_terminal(&root, visual, target);
    settle(&runtime, visual);
    let (file_runtime, files, transfers, _, calls) = file_support::services();
    *calls.directory_listing.lock().unwrap() = Some(DirectoryListing {
        directory: endpoint.clone(),
        entries: vec![file_support::remote_entry(
            &endpoint,
            "retained.txt",
            FileEntryKind::File,
        )],
    });
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.services.files = Some(files);
            root.services.transfers = Some(transfers);
            root.services.initial_file_endpoint = Some(FileEndpoint::Local {
                path: "C:/fixture".into(),
            });
            root.toggle_tool_rail_panel(ToolRailToolId::Sftp, window, cx);
        })
    });
    settle(&runtime, visual);
    file_support::draw(visual);
    settle(&runtime, visual);
    let sftp = visual.update(|_, app| {
        root.read(app)
            .sftp_panel
            .clone()
            .expect("SFTP panel created")
    });
    let reads = calls.list_directory.load(Ordering::Acquire);
    assert!(reads > 0, "the fixture must load an actual SFTP listing");
    assert!(visual.debug_bounds("files-row-1-retained.txt").is_some());
    for (index, collapsed) in [true, false, true, false].into_iter().enumerate() {
        if index == 2 {
            visual.update(|_, app| {
                sftp.update(app, |files, cx| {
                    files.set_follow_terminal_directory(true, cx)
                })
            });
            settle(&runtime, visual);
        }
        let previous_columns = sessions
            .live
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .info
            .size
            .columns();
        click_root_button(visual, "workbench-toggle-host-sidebar");
        settle(&runtime, visual);
        file_support::draw(visual);
        settle(&runtime, visual);
        let current_columns = sessions
            .live
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .info
            .size
            .columns();
        assert!(
            if collapsed {
                current_columns > previous_columns
            } else {
                current_columns < previous_columns
            },
            "the actual terminal grid must resize after the sidebar toggle"
        );
        visual.update(|_, app| {
            let root = root.read(app);
            assert_eq!(root.host_sidebar_collapsed, collapsed);
            assert!(
                root.workbench_layout_intent.is_none(),
                "layout receipt is complete"
            );
            assert!(root.workbench_layout_save_error.is_none());
            assert_eq!(root.sftp_panel.as_ref(), Some(&sftp));
            assert_eq!(
                file_support::panel_endpoint(sftp.read(app), FilePaneSide::Right),
                endpoint
            );
            assert_eq!(
                root.workspace_controller
                    .as_ref()
                    .unwrap()
                    .snapshot()
                    .focused_pane_id
                    .as_ref(),
                Some(&pane_id)
            );
        });
        assert_eq!(configuration.saves.load(Ordering::Acquire), index + 1);
        assert_eq!(
            calls.list_directory.load(Ordering::Acquire),
            reads,
            "left sidebar layout must not reread the SFTP directory"
        );
        assert!(visual.debug_bounds("files-row-1-retained.txt").is_some());
    }
    drop(file_runtime);
}

#[gpui_kit::test]
fn sftp_follow_tracks_same_session_osc7_cwd_change_without_reopening_panel(
    app: &mut TestAppContext,
) {
    let configuration = Arc::new(SidebarConfiguration::default());
    let (runtime, root, sessions, visual) = fixture_with_configuration(app, configuration.clone());
    settle(&runtime, visual);
    visual.simulate_resize(size(px(1500.), px(900.)));
    visual.update(|window, _| window.activate_window());
    let host_id = HostId::new();
    let initial_endpoint = FileEndpoint::remote(host_id.clone(), "/bxy/app").unwrap();
    let next_endpoint = FileEndpoint::remote(host_id.clone(), "/bxy/app/lingzhen").unwrap();
    let target = SessionTarget::Ssh(SshSessionTarget {
        host_id,
        working_directory: Some("/bxy/app".into()),
        command: None,
    });
    let mut live = LiveSession::new(target.clone());
    live.engine
        .process_output(b"\x1b]7;file://fixture/bxy/app\x07");
    *sessions.live.lock().unwrap() = Some(live);
    let _pane_id = open_live_terminal(&root, visual, target);
    settle(&runtime, visual);
    let (file_runtime, files, transfers, _, calls) = file_support::services();
    *calls.directory_listing.lock().unwrap() = Some(DirectoryListing {
        directory: initial_endpoint.clone(),
        entries: vec![file_support::remote_entry(
            &initial_endpoint,
            "app-file.txt",
            FileEntryKind::File,
        )],
    });
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.services.files = Some(files);
            root.services.transfers = Some(transfers);
            root.services.initial_file_endpoint = Some(FileEndpoint::Local {
                path: "C:/fixture".into(),
            });
            root.toggle_tool_rail_panel(ToolRailToolId::Sftp, window, cx);
        })
    });
    settle(&runtime, visual);
    file_support::draw(visual);
    settle(&runtime, visual);
    let sftp = visual.update(|_, app| {
        root.read(app)
            .sftp_panel
            .clone()
            .expect("SFTP panel created")
    });
    assert_eq!(
        visual.update(|_, app| file_support::panel_endpoint(sftp.read(app), FilePaneSide::Right)),
        initial_endpoint
    );
    assert!(visual.debug_bounds("files-row-1-app-file.txt").is_some());

    visual.update(|_, app| {
        sftp.update(app, |files, cx| {
            files.set_follow_terminal_directory(true, cx)
        })
    });
    settle(&runtime, visual);
    file_support::draw(visual);
    settle(&runtime, visual);

    *calls.directory_listing.lock().unwrap() = Some(DirectoryListing {
        directory: next_endpoint.clone(),
        entries: vec![file_support::remote_entry(
            &next_endpoint,
            "lingzhen.txt",
            FileEntryKind::File,
        )],
    });
    {
        let mut guard = sessions.live.lock().unwrap();
        let live = guard.as_mut().expect("live SSH session");
        live.engine
            .process_output(b"\x1b]7;file://fixture/bxy/app/lingzhen\x07");
        let revision = live.engine.revision();
        live.changes.send_replace(SessionChange {
            revision,
            kind: SessionChangeKind::Output,
        });
    }
    settle(&runtime, visual);
    file_support::draw(visual);
    settle(&runtime, visual);
    file_support::draw(visual);
    settle(&runtime, visual);

    assert_eq!(
        visual.update(|_, app| file_support::panel_endpoint(sftp.read(app), FilePaneSide::Right)),
        next_endpoint,
    );
    assert!(visual.debug_bounds("files-row-1-lingzhen.txt").is_some());
    drop(file_runtime);
}

struct SidebarTestSshConfigImportService;

#[async_trait::async_trait]
impl dustterm_application::connections::SshConfigImportService
    for SidebarTestSshConfigImportService
{
    async fn preview(
        &self,
        _path: Option<&std::path::Path>,
        _existing: &[dustterm_application::connections::management::ManagedHost],
    ) -> dustterm_application::AppResult<dustterm_application::connections::SshConfigImportPreview>
    {
        Ok(dustterm_application::connections::SshConfigImportPreview::default())
    }

    async fn import(
        &self,
        _entries: Vec<dustterm_application::connections::SshConfigImportEntry>,
        _hosts: &dustterm_application::connections::management::HostManagementService,
        _group_id: Option<String>,
    ) -> dustterm_application::AppResult<dustterm_application::connections::SshConfigImportReport>
    {
        Ok(dustterm_application::connections::SshConfigImportReport::default())
    }
}

fn visible_menu_item_labels(visual: &mut VisualTestContext) -> Vec<String> {
    visual.update(|window, app| {
        window.draw(app).clear(app);
        let mut items = gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .filter(|node| node.visible() && node.role() == Some(gpui_kit::Role::MenuItem))
            .filter_map(|node| Some((node.bounds().origin.y.as_f32(), node.label()?.to_owned())))
            .collect::<Vec<_>>();
        items.sort_by(|left, right| left.0.total_cmp(&right.0));
        items.into_iter().map(|(_, label)| label).collect()
    })
}

fn click_visible_menu_item(visual: &mut VisualTestContext, label: &str) {
    let target = visual.update(|window, app| {
        window.draw(app).clear(app);
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .find(|node| {
                node.visible()
                    && node.role() == Some(gpui_kit::Role::MenuItem)
                    && node.label() == Some(label)
            })
            .unwrap_or_else(|| panic!("menu item `{label}` is not visible"))
            .bounds()
            .center()
    });
    visual.simulate_click(target, Default::default());
}

#[gpui_kit::test]
fn sidebar_add_menu_exposes_create_and_ssh_import_actions(app: &mut TestAppContext) {
    let (runtime, root, _, visual) = fixture_with_configuration_and_services(
        app,
        Arc::new(SidebarConfiguration::default()),
        |services| services.with_ssh_config_import(Arc::new(SidebarTestSshConfigImportService)),
    );
    settle(&runtime, visual);

    let header_import_id: gpui_kit::ElementId = "host-navigation-import-ssh-config".into();
    let header_has_import = visual.update(|window, app| {
        window.draw(app).clear(app);
        gpui_kit::base::test_support::snapshots(window)
            .into_iter()
            .any(|node| node.visible() && node.path().contains(&header_import_id))
    });
    assert!(!header_has_import);

    let new_host = crate::locale::text("New host…").to_string();
    let new_local = crate::locale::text("New local host…").to_string();
    let new_group = crate::locale::text("New group…").to_string();
    let import_ssh = crate::locale::text("Import SSH Config…").to_string();

    click_root_button(visual, "workbench-create-host");
    let labels = visible_menu_item_labels(visual);
    assert_eq!(
        labels,
        vec![
            new_host.clone(),
            new_local.clone(),
            new_group.clone(),
            import_ssh.clone(),
        ]
    );

    click_visible_menu_item(visual, &new_host);
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        assert!(
            root.connections_modal_open,
        );
    });
    visual.simulate_keystrokes("escape");
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        assert!(
            !root.connections_modal_open,
        );
    });

    click_root_button(visual, "workbench-create-host");
    click_visible_menu_item(visual, &new_local);
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        assert!(
            root.connections_modal_open,
        );
    });
    visual.simulate_keystrokes("escape");
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        assert!(!root.connections_modal_open);
    });

    click_root_button(visual, "workbench-create-host");
    click_visible_menu_item(visual, &new_group);
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        assert_eq!(root.center_panel, CenterPanel::Connections);
        assert!(
            root.group_rename_return_surface.is_some(),
        );
    });
    visual.update(|window, app| {
        let panel = root.read(app).connections_panel.clone().unwrap();
        panel.update(app, |panel, cx| panel.cancel_group_rename(window, cx));
        root.update(app, |root, cx| {
            root.group_rename_return_surface = None;
            root.set_center_panel(CenterPanel::Terminal, window, cx);
        });
    });
    settle(&runtime, visual);

    click_root_button(visual, "workbench-create-host");
    click_visible_menu_item(visual, &import_ssh);
    settle(&runtime, visual);
    let import_dialog_visible = visual.update(|window, app| {
        window.draw(app).clear(app);
        window.debug_selector_bounds("ssh-config-import").is_some()
    });
    assert!(import_dialog_visible);
    visual.simulate_keystrokes("escape");
    settle(&runtime, visual);
    let import_dialog_closed = visual.update(|window, app| {
        window.draw(app).clear(app);
        window.debug_selector_bounds("ssh-config-import").is_none()
    });
    assert!(import_dialog_closed);
}

#[gpui_kit::test]
fn sidebar_add_menu_hides_ssh_import_without_service_and_disables_in_readonly(
    app: &mut TestAppContext,
) {
    let (runtime, root, _, visual) = fixture_with_configuration_and_services(
        app,
        Arc::new(SidebarConfiguration::default()),
        |services| services,
    );
    settle(&runtime, visual);

    let new_host = crate::locale::text("New host…").to_string();
    let new_local = crate::locale::text("New local host…").to_string();
    let new_group = crate::locale::text("New group…").to_string();
    let import_ssh = crate::locale::text("Import SSH Config…").to_string();

    click_root_button(visual, "workbench-create-host");
    let labels = visible_menu_item_labels(visual);
    assert_eq!(labels, vec![new_host, new_local, new_group]);
    assert!(!labels.contains(&import_ssh));
    visual.simulate_keystrokes("escape");
    settle(&runtime, visual);

    visual.update(|_, app| {
        root.update(app, |root, cx| {
            root.configuration_recovery.mode =
                dustterm_domain::preferences::ConfigurationMode::ReadOnlyRecovery;
            cx.notify();
        });
    });
    settle(&runtime, visual);

    click_root_button(visual, "workbench-create-host");
    settle(&runtime, visual);
    assert!(
        visible_menu_item_labels(visual).is_empty(),
    );
}

#[gpui_kit::test]
fn compact_host_drawer_shares_sidebar_add_menu_and_dismisses_on_action(app: &mut TestAppContext) {
    let (runtime, root, _, visual) = fixture_with_configuration_and_services(
        app,
        Arc::new(SidebarConfiguration::default()),
        |services| services.with_ssh_config_import(Arc::new(SidebarTestSshConfigImportService)),
    );
    visual.simulate_resize(size(px(800.), px(640.)));
    settle(&runtime, visual);

    click_root_button(visual, "workbench-toggle-host-sidebar");
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        assert!(
            root.compact_host_drawer_open,
        );
    });

    let new_host = crate::locale::text("New host…").to_string();
    let new_local = crate::locale::text("New local host…").to_string();
    let new_group = crate::locale::text("New group…").to_string();
    let import_ssh = crate::locale::text("Import SSH Config…").to_string();

    click_root_button(visual, "workbench-create-host");
    assert_eq!(
        visible_menu_item_labels(visual),
        vec![new_host, new_local, new_group.clone(), import_ssh]
    );

    click_visible_menu_item(visual, &new_group);
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        assert!(
            !root.compact_host_drawer_open,
        );
        assert_eq!(root.center_panel, CenterPanel::Connections);
        assert!(root.group_rename_return_surface.is_some());
    });
}

#[gpui_kit::test]
fn ssh_import_navigation_event_respects_modal_guard_drawer_and_catalog_selection_cleanup(
    app: &mut TestAppContext,
) {
    let (runtime, root, _, visual) = fixture_with_configuration_and_services(
        app,
        Arc::new(SidebarConfiguration::default()),
        |services| services.with_ssh_config_import(Arc::new(SidebarTestSshConfigImportService)),
    );
    visual.simulate_resize(size(px(800.), px(640.)));
    settle(&runtime, visual);

    click_root_button(visual, "workbench-toggle-host-sidebar");
    settle(&runtime, visual);
    visual.update(|_, app| {
        root.update(app, |root, _| root.connections_modal_open = true);
        let navigation = root.read(app).host_navigation.clone().unwrap();
        navigation.update(app, |_, cx| {
            cx.emit(crate::features::connections::HostNavigationEvent::ImportSshConfigRequested);
        });
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        window.draw(app).clear(app);
        assert!(
            window.debug_selector_bounds("ssh-config-import").is_none(),
        );
        assert!(
            root.read(app).compact_host_drawer_open,
        );
    });

    visual.update(|_, app| {
        root.update(app, |root, _| root.connections_modal_open = false);
    });
    settle(&runtime, visual);
    visual.update(|_, app| {
        let navigation = root.read(app).host_navigation.clone().unwrap();
        navigation.update(app, |_, cx| {
            cx.emit(crate::features::connections::HostNavigationEvent::ImportSshConfigRequested);
        });
    });
    settle(&runtime, visual);
    visual.update(|window, app| {
        window.draw(app).clear(app);
        assert!(
            !root.read(app).compact_host_drawer_open,
        );
        assert!(
            window.debug_selector_bounds("ssh-config-import").is_some(),
        );
    });
    visual.simulate_keystrokes("escape");
    settle(&runtime, visual);

    visual.update(|_, app| {
        root.update(app, |root, _| {
            root.selected_host_id = Some(HostId::new());
        });
        let panel = root.read(app).connections_panel.clone().unwrap();
        panel.update(app, |panel, cx| panel.reload(cx));
    });
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        assert!(
            root.selected_host_id.is_none(),
        );
    });
}
