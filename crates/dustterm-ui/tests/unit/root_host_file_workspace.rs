
use super::*;

use std::sync::Arc;

use async_trait::async_trait;
use gpui_kit::{TestAppContext, VisualTestContext};
use dustterm_application::{
    files::{FileAccessProvider, FileBookmarkRepository, FileService, editor::FileEditorService},
    workspace::WorkspaceSessionSnapshot,
};
use dustterm_domain::files::{
    BookmarkTarget, DeleteTargetKind, DirectoryListing, FileBookmark, FilePreview, FileRevision,
    LineEnding, TextDocument, WriteTextRequest, WriteTextResult,
};
use tokio::runtime::Runtime;

use crate::features::workspace_controller::{WorkspaceController, WorkspaceRestoreFailure};
use crate::root::AppServices;

struct MemoryFiles;

#[async_trait]
impl FileAccessProvider for MemoryFiles {
    fn supports(&self, _: &FileEndpoint) -> bool {
        true
    }

    async fn list_directory(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        Err(AppError::unsupported(
            "memory fixture does not list directories",
        ))
    }

    async fn preview_file(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: usize,
    ) -> AppResult<FilePreview> {
        Err(AppError::unsupported("memory fixture does not preview"))
    }

    async fn read_text_file(
        &self,
        _: CancellationToken,
        endpoint: FileEndpoint,
        _: usize,
    ) -> AppResult<TextDocument> {
        Ok(TextDocument {
            endpoint,
            content: "original\n".into(),
            line_ending: LineEnding::Lf,
            revision: FileRevision {
                size: 9,
                modified: None,
                permissions: None,
                content_digest: None,
            },
            readonly: false,
            truncated: false,
        })
    }

    async fn write_text_file(
        &self,
        _: CancellationToken,
        _: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        Err(AppError::unsupported("memory fixture does not write"))
    }

    async fn create_directory(&self, _: CancellationToken, _: FileEndpoint) -> AppResult<()> {
        Err(AppError::unsupported("memory fixture does not mutate"))
    }

    async fn rename(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: FileEndpoint,
    ) -> AppResult<()> {
        Err(AppError::unsupported("memory fixture does not mutate"))
    }

    async fn chmod(&self, _: CancellationToken, _: FileEndpoint, _: u32) -> AppResult<()> {
        Err(AppError::unsupported("memory fixture does not mutate"))
    }

    async fn delete(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: DeleteTargetKind,
    ) -> AppResult<()> {
        Err(AppError::unsupported("memory fixture does not mutate"))
    }
}

struct NoBookmarks;

#[async_trait]
impl FileBookmarkRepository for NoBookmarks {
    async fn list(&self, _: CancellationToken, _: BookmarkTarget) -> AppResult<Vec<FileBookmark>> {
        Ok(Vec::new())
    }

    async fn set(
        &self,
        _: CancellationToken,
        _: FileBookmark,
        _: bool,
    ) -> AppResult<Vec<FileBookmark>> {
        Err(AppError::unsupported(
            "memory fixture does not change bookmarks",
        ))
    }
}

fn settle(runtime: &Runtime, visual: &mut VisualTestContext) {
    for _ in 0..32 {
        visual.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
    }
    visual.run_until_parked();
}

fn fixture(app: &mut TestAppContext) -> (Runtime, Entity<RootView>, &mut VisualTestContext) {
    fixture_with(app, |services| services)
}

fn fixture_with(
    app: &mut TestAppContext,
    configure: impl FnOnce(AppServices) -> AppServices,
) -> (Runtime, Entity<RootView>, &mut VisualTestContext) {
    let (runtime, root, visual) =
        crate::root::workspace_ui_tests::host_file_workspace_fixture(app, |mut services| {
            let files = FileService::new(vec![Arc::new(MemoryFiles)], Arc::new(NoBookmarks))
                .expect("memory file service");
            services.file_editor = Some(FileEditorService::new(files));
            configure(services)
        });
    settle(&runtime, visual);
    root.update(visual, |root, _| {
        root.workspace_controller =
            Some(WorkspaceController::from_missing().expect("empty workspace"));
        root.workspace_files = WorkspaceFileRuntime::from_snapshot(
            root.workspace_controller
                .as_ref()
                .expect("controller")
                .snapshot(),
        );
        root.workspace_load_pending = false;
        root.center_panel = CenterPanel::Terminal;
    });
    (runtime, root, visual)
}

fn remote(host: &str, path: &str) -> FileEndpoint {
    FileEndpoint::Remote {
        host_id: HostId::parse(host).expect("fixture host"),
        path: RemotePath::parse(path).expect("fixture path"),
    }
}

fn open(root: &Entity<RootView>, visual: &mut VisualTestContext, endpoint: FileEndpoint) -> TabId {
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            assert!(root.open_file_in_host_workspace(endpoint, None, window, cx));
            root.workspace_controller
                .as_ref()
                .expect("controller")
                .snapshot()
                .active_tab_id
                .clone()
                .expect("active owner")
        })
    })
}

fn owner_state(root: &RootView, owner: &TabId) -> FileWorkspaceState {
    let tab = root
        .workspace_controller
        .as_ref()
        .expect("controller")
        .snapshot()
        .terminal_tabs
        .iter()
        .find(|tab| tab.id() == owner)
        .expect("owner survives");
    let WorkspaceSessionTab::FileWorkspace { state, .. } = tab else {
        panic!("expected file workspace");
    };
    state.clone()
}

#[gpui_kit::test]
fn production_document_tab_click_keeps_the_same_owner(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let first = remote("click-host", "/etc/first.conf");
    let owner = open(&root, visual, first.clone());
    open(&root, visual, remote("click-host", "/srv/second.conf"));
    settle(&runtime, visual);
    let state = root.read_with(visual, |root, _| owner_state(root, &owner));
    let first_id = state
        .items
        .iter()
        .find(|item| item.path() == "/etc/first.conf")
        .expect("first document")
        .id()
        .clone();
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(800.)));
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    let selector = Box::leak(format!("host-file-item-{}", first_id.as_str()).into_boxed_str());
    let bounds = visual
        .debug_bounds(selector)
        .expect("production document button");
    visual.simulate_mouse_move(bounds.center(), None, Default::default());
    visual.simulate_mouse_down(
        bounds.center(),
        gpui_kit::MouseButton::Left,
        Default::default(),
    );
    visual.simulate_mouse_up(
        bounds.center(),
        gpui_kit::MouseButton::Left,
        Default::default(),
    );
    settle(&runtime, visual);
    assert_eq!(
        root.read_with(visual, |root, _| root.workspace_files.file_endpoint(&owner)),
        Some(first)
    );
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    assert!(visual.debug_bounds("host-file-new-directory").is_none());
    assert!(visual.debug_bounds("host-file-locate-file").is_none());
    assert_eq!(
        root.read_with(visual, |root, _| root
            .workspace_controller
            .as_ref()
            .unwrap()
            .snapshot()
            .terminal_tabs
            .len()),
        1
    );
}

#[gpui_kit::test]
fn production_document_menu_copies_the_captured_path(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let owner = open(&root, visual, remote("menu-host", "/etc/first.conf"));
    settle(&runtime, visual);
    let item = root.read_with(visual, |root, _| {
        owner_state(root, &owner)
            .items
            .iter()
            .find(|item| matches!(item, FileWorkspaceItem::Document { .. }))
            .unwrap()
            .id()
            .clone()
    });
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(800.)));
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    let bounds = visual
        .update(|window, _| window.debug_selector_bounds(&format!("host-file-item-{item}")))
        .expect("document button");
    visual.simulate_mouse_move(bounds.center(), None, Default::default());
    visual.simulate_mouse_down(
        bounds.center(),
        gpui_kit::MouseButton::Right,
        Default::default(),
    );
    visual.simulate_mouse_up(
        bounds.center(),
        gpui_kit::MouseButton::Right,
        Default::default(),
    );
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    assert!(crate::focus_trap_tests::popup_menu_open(visual));
    visual.simulate_keystrokes("down enter");
    visual.run_until_parked();
    let clipboard = visual.update(|_, app| app.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(clipboard.as_deref(), Some("/etc/first.conf"));
    root.read_with(visual, |root, _| {
        assert_eq!(
            root.workspace_controller
                .as_ref()
                .unwrap()
                .snapshot()
                .terminal_tabs
                .len(),
            1
        )
    });
}

#[gpui_kit::test]
fn reload_feedback_does_not_displace_the_document(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let endpoint = remote("layout-host", "/etc/config.txt");
    open(&root, visual, endpoint.clone());
    settle(&runtime, visual);
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(800.)));
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    let before = visual
        .debug_bounds("file-editor-document")
        .expect("loaded document")
        .origin
        .y;
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let editor = root.file_editor_workspace.clone().unwrap();
            assert!(editor.update(cx, |editor, cx| editor.request_user_reload(
                endpoint.clone(),
                None,
                cx
            )));
            assert!(
                editor
                    .read(cx)
                    .workspace_projection()
                    .tabs
                    .iter()
                    .any(|tab| tab.endpoint == endpoint && tab.loading)
            );
        });
        window.draw(app).clear(app);
        assert_eq!(
            window
                .debug_selector_bounds("file-editor-document")
                .unwrap()
                .origin
                .y,
            before
        );
    });
    let cancel = visual
        .debug_bounds("file-editor-cancel-load")
        .expect("production cancel read button");
    visual.simulate_click(cancel.center(), Default::default());
    root.read_with(visual, |root, cx| {
        assert!(
            root.file_editor_workspace
                .as_ref()
                .expect("editor workspace")
                .read(cx)
                .workspace_projection()
                .tabs
                .iter()
                .any(|tab| tab.endpoint == endpoint && !tab.loading)
        );
    });
    settle(&runtime, visual);
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    assert_eq!(
        visual
            .debug_bounds("file-editor-document")
            .unwrap()
            .origin
            .y,
        before
    );
}

#[gpui_kit::test]
fn blocked_internal_close_preserves_buffers_and_recovers_after_the_gate(app: &mut TestAppContext) {
    use dustterm_application::workspace::{
        WorkspaceSessionLoad, WorkspaceSessionRevision, WorkspaceSessionSaveOutcome,
    };

    for unknown_save in [true, false] {
        let (runtime, root, visual) = fixture(app);
        let endpoint = remote("close-gate-host", "/etc/config.txt");
        let owner = open(&root, visual, endpoint.clone());
        settle(&runtime, visual);
        visual.update(|window, app| {
            root.update(app, |root, cx| {
                root.update_host_file_state(&owner, |state| {
                    let path = state.items.first().map(|item| item.path().to_owned());
                    let directory = TabId::new();
                    state.items.push(FileWorkspaceItem::Directory {
                        id: directory.clone(),
                        path: path.unwrap_or_default(),
                    });
                    state.active_item_id = Some(directory);
                    Ok(())
                })
                .expect("add another directory item");
                let before = owner_state(root, &owner);
                let document = before
                    .items
                    .iter()
                    .find(|item| matches!(item, FileWorkspaceItem::Document { .. }))
                    .unwrap()
                    .id()
                    .clone();
                let directory = before.active_item_id.clone().unwrap();
                let controller = root.workspace_controller.as_mut().unwrap();
                let request = if unknown_save {
                    let request = controller.begin_save().unwrap().unwrap();
                    controller
                        .finish_save(
                            &request.request_id,
                            WorkspaceSessionSaveOutcome::OutcomeUnknown,
                        )
                        .unwrap();
                    Some(request)
                } else {
                    controller
                        .apply_tab_event(crate::features::workspace_tabs::WorkspaceTabEvent::Close(
                            owner.clone(),
                        ))
                        .unwrap();
                    None
                };
                root.close_host_file_item(&owner, &document, window, cx);
                root.close_host_file_item(&owner, &directory, window, cx);
                assert_eq!(owner_state(root, &owner), before);
                assert!(
                    root.file_editor_workspace
                        .as_ref()
                        .unwrap()
                        .read(cx)
                        .workspace_projection()
                        .tabs
                        .iter()
                        .any(|tab| tab.endpoint == endpoint)
                );
                let controller = root.workspace_controller.as_mut().unwrap();
                if let Some(request) = request {
                    controller
                        .resolve_unknown_readback(WorkspaceSessionLoad::Loaded {
                            document: request.candidate_document,
                            revision: WorkspaceSessionRevision::new("confirmed-gate-fixture"),
                        })
                        .unwrap();
                } else {
                    assert!(controller.discard_pending_resource_operation());
                }
                root.close_host_file_item(&owner, &document, window, cx);
                root.close_host_file_item(&owner, &directory, window, cx);
            });
        });
        settle(&runtime, visual);
        root.read_with(visual, |root, cx| {
            let state = owner_state(root, &owner);
            assert_eq!(state.items.len(), 1);
            assert!(matches!(
                state.active_item(),
                Some(FileWorkspaceItem::Directory { .. })
            ));
            assert!(
                !root
                    .file_editor_workspace
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .workspace_projection()
                    .tabs
                    .iter()
                    .any(|tab| tab.endpoint == endpoint)
            );
        });
    }
}

#[gpui_kit::test]
fn interrupted_unregistered_document_can_close_without_an_editor_tab(app: &mut TestAppContext) {
    for (missing_editor, invalid_source) in [(false, false), (true, false), (false, true)] {
        let (_runtime, root, visual) = fixture(app);
        let endpoint = remote("orphan-host", "/srv/orphan.txt");
        visual.update(|window, app| {
            root.update(app, |root, cx| {
                let (descriptor, transient) =
                    crate::root::workspace_file_navigation::file_navigation_descriptor(
                        &endpoint, None,
                    )
                    .expect("document descriptor");
                let owner = root
                    .open_host_document_descriptor(
                        descriptor,
                        endpoint.clone(),
                        None,
                        transient,
                        cx,
                    )
                    .expect("descriptor committed before restore");
                let document = owner_state(root, &owner).active_item_id.unwrap();
                if invalid_source {
                    root.update_host_file_state(&owner, |state| {
                        let FileWorkspaceItem::Document { source, .. } = state
                            .items
                            .iter_mut()
                            .find(|entry| entry.id() == &document)
                            .expect("document")
                        else {
                            panic!("expected document");
                        };
                        *source = WorkspaceFileSource::Container;
                        Ok(())
                    })
                    .expect("simulate a source that cannot restore against this host");
                    assert!(
                        root.workspace_files
                            .host_document_endpoint(&owner, &document)
                            .is_none()
                    );
                }
                root.workspace_files.set_result(
                    &owner,
                    Err((
                        WorkspaceRestoreFailure::ResourceFailure,
                        "interrupted".into(),
                    )),
                );
                assert!(
                    !root
                        .workspace_files
                        .documents
                        .contains_key(&(owner.clone(), document.clone()))
                );
                if missing_editor {
                    root.file_editor_workspace = None;
                } else {
                    assert!(
                        root.file_editor_workspace
                            .as_ref()
                            .unwrap()
                            .read(cx)
                            .workspace_projection()
                            .tabs
                            .is_empty()
                    );
                }
                root.close_host_file_item(&owner, &document, window, cx);
                let state = owner_state(root, &owner);
                assert_eq!(state.items.len(), 1);
                assert!(matches!(
                    state.active_item(),
                    Some(FileWorkspaceItem::Directory { .. })
                ));
                let WorkspaceSessionTab::FileWorkspace {
                    state: runtime_state,
                    ..
                } = &root.workspace_files.tabs.get(&owner).unwrap().tab
                else {
                    panic!("runtime must remain a file workspace");
                };
                assert_eq!(runtime_state, &state);
                assert!(
                    !root
                        .workspace_files
                        .documents
                        .contains_key(&(owner, document))
                );
            });
        });
    }
}

#[gpui_kit::test]
fn unregistered_close_preserves_shared_dirty_buffer_and_obeys_gates(app: &mut TestAppContext) {
    use dustterm_application::workspace::{
        WorkspaceSessionLoad, WorkspaceSessionRevision, WorkspaceSessionSaveOutcome,
    };

    for unknown_save in [true, false] {
        let (runtime, root, visual) = fixture(app);
        let endpoint = remote("shared-host", "/srv/shared.txt");
        let original_owner = open(&root, visual, endpoint.clone());
        settle(&runtime, visual);
        visual.update(|window, app| {
            root.update(app, |root, cx| {
                let editor = root.file_editor_workspace.clone().unwrap();
                assert!(editor.update(cx, |editor, cx| editor.focus_active_editor(window, cx)));
            });
            window.draw(app).clear(app);
        });
        visual.simulate_keystrokes("x");
        settle(&runtime, visual);
        visual.update(|window, app| {
            root.update(app, |root, cx| {
                let editor = root.file_editor_workspace.clone().unwrap();
                assert!(
                    editor
                        .read(cx)
                        .workspace_projection()
                        .tabs
                        .iter()
                        .any(|tab| tab.endpoint == endpoint && tab.dirty)
                );
                let original_state = owner_state(root, &original_owner);
                let original_document = original_state
                    .items
                    .iter()
                    .find(|entry| matches!(entry, FileWorkspaceItem::Document { .. }))
                    .unwrap()
                    .id()
                    .clone();
                assert!(
                    root.workspace_files
                        .documents
                        .contains_key(&(original_owner.clone(), original_document))
                );

                let mut snapshot = root
                    .workspace_controller
                    .as_ref()
                    .unwrap()
                    .snapshot()
                    .clone();
                let mut restored = snapshot
                    .terminal_tabs
                    .iter()
                    .find(|tab| tab.id() == &original_owner)
                    .unwrap()
                    .clone();
                let orphan_owner = TabId::new();
                let orphan_document = TabId::new();
                let WorkspaceSessionTab::FileWorkspace { id, state, .. } = &mut restored else {
                    panic!("expected file workspace");
                };
                *id = orphan_owner.clone();
                for entry in &mut state.items {
                    match entry {
                        FileWorkspaceItem::Directory { id, .. } => *id = TabId::new(),
                        FileWorkspaceItem::Document { id, .. } => *id = orphan_document.clone(),
                    }
                }
                state.active_item_id = Some(orphan_document.clone());
                snapshot.terminal_tabs.push(restored.clone());
                root.workspace_controller
                    .as_mut()
                    .unwrap()
                    .synchronize_snapshot(snapshot)
                    .unwrap();
                root.workspace_files.install_host_descriptor(
                    restored,
                    Some(endpoint.clone()),
                    None,
                    false,
                );
                assert!(
                    !root
                        .workspace_files
                        .documents
                        .contains_key(&(orphan_owner.clone(), orphan_document.clone()))
                );
                let before = owner_state(root, &orphan_owner);
                let controller = root.workspace_controller.as_mut().unwrap();
                let request = if unknown_save {
                    let request = controller.begin_save().unwrap().unwrap();
                    controller
                        .finish_save(
                            &request.request_id,
                            WorkspaceSessionSaveOutcome::OutcomeUnknown,
                        )
                        .unwrap();
                    Some(request)
                } else {
                    controller
                        .apply_tab_event(crate::features::workspace_tabs::WorkspaceTabEvent::Close(
                            orphan_owner.clone(),
                        ))
                        .unwrap();
                    None
                };
                root.close_host_file_item(&orphan_owner, &orphan_document, window, cx);
                assert_eq!(owner_state(root, &orphan_owner), before);
                assert!(!editor.read(cx).root_confirmation_active());
                let controller = root.workspace_controller.as_mut().unwrap();
                if let Some(request) = request {
                    controller
                        .resolve_unknown_readback(WorkspaceSessionLoad::Loaded {
                            document: request.candidate_document,
                            revision: WorkspaceSessionRevision::new("confirmed-orphan-fixture"),
                        })
                        .unwrap();
                } else {
                    assert!(controller.discard_pending_resource_operation());
                }
                root.close_host_file_item(&orphan_owner, &orphan_document, window, cx);
                assert!(matches!(
                    owner_state(root, &orphan_owner).active_item(),
                    Some(FileWorkspaceItem::Directory { .. })
                ));
                assert_eq!(owner_state(root, &original_owner), original_state);
                let projection = editor.read(cx).workspace_projection();
                assert!(
                    projection
                        .tabs
                        .iter()
                        .any(|tab| tab.endpoint == endpoint && tab.dirty)
                );
                assert_eq!(projection.active_endpoint.as_ref(), Some(&endpoint));
                assert!(!editor.read(cx).root_confirmation_active());
                assert_eq!(
                    root.workspace_controller
                        .as_ref()
                        .unwrap()
                        .snapshot()
                        .active_tab_id
                        .as_ref(),
                    Some(&original_owner)
                );
                assert_eq!(root.center_panel, CenterPanel::Editor);
            });
        });
    }
}

#[gpui_kit::test]
fn registered_dirty_document_still_requests_close_confirmation(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let endpoint = remote("registered-host", "/srv/dirty.txt");
    let owner = open(&root, visual, endpoint.clone());
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            assert!(
                root.file_editor_workspace
                    .clone()
                    .unwrap()
                    .update(cx, |editor, cx| editor.focus_active_editor(window, cx))
            );
        });
        window.draw(app).clear(app);
    });
    visual.simulate_keystrokes("x");
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let before = owner_state(root, &owner);
            let document = before.active_item_id.clone().unwrap();
            assert!(
                root.workspace_files
                    .documents
                    .contains_key(&(owner.clone(), document.clone()))
            );
            root.close_host_file_item(&owner, &document, window, cx);
            let editor = root.file_editor_workspace.as_ref().unwrap().read(cx);
            assert!(editor.root_confirmation_active());
            assert!(
                editor
                    .workspace_projection()
                    .tabs
                    .iter()
                    .any(|tab| tab.endpoint == endpoint && tab.dirty)
            );
            assert_eq!(owner_state(root, &owner), before);
        });
    });
}

#[gpui_kit::test]
fn closed_editor_with_stale_document_registration_can_finish_cleanup(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let endpoint = remote("stale-registration-host", "/srv/config.txt");
    let owner = open(&root, visual, endpoint.clone());
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let document = owner_state(root, &owner).active_item_id.unwrap();
            let key = (owner.clone(), document.clone());
            let editor = root.file_editor_workspace.clone().unwrap();
            assert!(root.workspace_files.documents.contains_key(&key));
            editor.update(cx, |editor, cx| editor.request_close(endpoint.clone(), cx));
            assert!(
                !editor
                    .read(cx)
                    .workspace_projection()
                    .tabs
                    .iter()
                    .any(|tab| tab.endpoint == endpoint)
            );
            assert!(root.workspace_files.documents.contains_key(&key));
            root.close_host_file_item(&owner, &document, window, cx);
            assert!(matches!(
                owner_state(root, &owner).active_item(),
                Some(FileWorkspaceItem::Directory { .. })
            ));
            assert!(!root.workspace_files.documents.contains_key(&key));
        });
    });
}

#[gpui_kit::test]
fn inconsistent_registered_document_is_retained_until_identity_recovers(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let endpoint = remote("identity-host", "/srv/config.txt");
    let owner = open(&root, visual, endpoint.clone());
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let before = owner_state(root, &owner);
            let document = before.active_item_id.clone().unwrap();
            let runtime = root.workspace_files.tabs.get_mut(&owner).unwrap();
            let WorkspaceSessionTab::FileWorkspace { state, .. } = &mut runtime.tab else {
                panic!("expected file workspace");
            };
            let FileWorkspaceItem::Document { path, .. } = state
                .items
                .iter_mut()
                .find(|entry| entry.id() == &document)
                .unwrap()
            else {
                panic!("expected document");
            };
            *path = "/srv/other.txt".into();
            root.close_host_file_item(&owner, &document, window, cx);
            assert_eq!(owner_state(root, &owner), before);
            assert!(
                root.workspace_files
                    .documents
                    .contains_key(&(owner.clone(), document.clone()))
            );
            assert!(
                root.file_editor_workspace
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .workspace_projection()
                    .tabs
                    .iter()
                    .any(|tab| tab.endpoint == endpoint)
            );
            let authoritative = root
                .workspace_controller
                .as_ref()
                .unwrap()
                .snapshot()
                .terminal_tabs
                .iter()
                .find(|tab| tab.id() == &owner)
                .unwrap()
                .clone();
            root.workspace_files
                .install_host_descriptor(authoritative.clone(), None, None, false);
            let runtime = root.workspace_files.tabs.get_mut(&owner).unwrap();
            let WorkspaceSessionTab::FileWorkspace { target, .. } = &mut runtime.tab else {
                panic!("expected file workspace");
            };
            *target = WorkspaceTargetRef::Ssh {
                host_id: HostId::parse("other-identity-host").unwrap(),
            };
            assert_eq!(
                root.workspace_files
                    .host_document_endpoint(&owner, &document),
                Some(endpoint.clone())
            );
            root.close_host_file_item(&owner, &document, window, cx);
            assert_eq!(owner_state(root, &owner), before);
            assert!(
                root.file_editor_workspace
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .workspace_projection()
                    .tabs
                    .iter()
                    .any(|tab| tab.endpoint == endpoint)
            );
            root.workspace_files
                .install_host_descriptor(authoritative, None, None, false);
            root.close_host_file_item(&owner, &document, window, cx);
        });
    });
    settle(&runtime, visual);
    root.read_with(visual, |root, cx| {
        assert!(matches!(
            owner_state(root, &owner).active_item(),
            Some(FileWorkspaceItem::Directory { .. })
        ));
        assert!(
            !root
                .file_editor_workspace
                .as_ref()
                .unwrap()
                .read(cx)
                .workspace_projection()
                .tabs
                .iter()
                .any(|tab| tab.endpoint == endpoint)
        );
    });
}

#[gpui_kit::test]
fn last_directory_rejection_preserves_upload_preparation(app: &mut TestAppContext) {
    use crate::features::files::{FileTargetNameLookup, action_test_support as support};

    let (runtime, root, visual) = fixture(app);
    let (files_runtime, files, transfers, executor, _) = support::services();
    let endpoint = remote("preparing-host", "/srv");
    let owner = TabId::new();
    let directory = TabId::new();
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let snapshot = WorkspaceSessionSnapshot {
                text_zoom: Default::default(),
                pinned_containers: Vec::new(),
                active_tab_id: Some(owner.clone()),
                focused_pane_id: None,
                selected_machine_id: Some("preparing-host".into()),
                terminal_tabs: vec![WorkspaceSessionTab::FileWorkspace {
                    id: owner.clone(),
                    tab_group_id: None,
                    title: "Preparing host".into(),
                    machine_id: "preparing-host".into(),
                    target: WorkspaceTargetRef::Ssh {
                        host_id: HostId::parse("preparing-host").unwrap(),
                    },
                    state: FileWorkspaceState {
                        items: vec![FileWorkspaceItem::Directory {
                            id: directory.clone(),
                            path: "/srv".into(),
                        }],
                        active_item_id: Some(directory.clone()),
                        source_tab_ids: Vec::new(),
                    },
                }],
                terminal_panes: Vec::new(),
                tab_groups: Default::default(),
            };
            let mut controller = WorkspaceController::from_missing().unwrap();
            controller.synchronize_snapshot(snapshot).unwrap();
            root.workspace_files = WorkspaceFileRuntime::from_snapshot(controller.snapshot());
            root.workspace_controller = Some(controller);
            root.workspace_files
                .set_result(&owner, Ok(Some(endpoint.clone())));
            root.workspace_load_pending = false;
            let pane = cx.new(|_| {
                FilesPane::new(
                    files,
                    transfers,
                    executor,
                    FileTargetNameLookup::default(),
                    endpoint.clone(),
                )
            });
            pane.update(cx, |pane, cx| {
                pane.configure_file_workspace(
                    endpoint.clone(),
                    None,
                    vec![TransferOrigin::WorkspaceFile(owner.clone())],
                    cx,
                )
                .unwrap();
                support::seed_compact_listing(pane, endpoint.clone(), Vec::new());
            });
            let subscriptions = RootView::subscribe_files_pane_events(&pane, window, cx);
            root.workspace_files
                .directories
                .insert((owner.clone(), directory.clone()), (pane, subscriptions));
            root.activate_host_file_workspace(&owner, window, cx);
        });
    });
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(800.)));
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    let upload = visual
        .debug_bounds("rr-files-upload-menu")
        .expect("directory upload menu");
    visual.simulate_click(upload.center(), Default::default());
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    assert!(crate::focus_trap_tests::popup_menu_open(visual));
    visual.simulate_keystrokes("down enter");
    assert!(
        visual.did_prompt_for_paths(),
        "upload must be waiting for the real picker"
    );
    settle(&files_runtime, visual);

    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let before = owner_state(root, &owner);
            assert!(
                !root
                    .workspace_files
                    .directories
                    .get(&(owner.clone(), directory.clone()))
                    .unwrap()
                    .0
                    .read(cx)
                    .file_workspace_directory_close_blocked()
            );
            root.close_host_file_item(&owner, &directory, window, cx);
            assert_eq!(owner_state(root, &owner), before);
            assert!(
                root.workspace_files
                    .directories
                    .contains_key(&(owner.clone(), directory.clone()))
            );
            let stale = TabId::new();
            let pane = root
                .workspace_files
                .directories
                .remove(&(owner.clone(), directory.clone()))
                .unwrap();
            root.workspace_files
                .directories
                .insert((owner.clone(), stale.clone()), pane);
            root.close_host_file_item(&owner, &stale, window, cx);
            assert_eq!(owner_state(root, &owner), before);
            let pane = root
                .workspace_files
                .directories
                .remove(&(owner.clone(), stale))
                .expect("stale close must retain the directory entity");
            root.workspace_files
                .directories
                .insert((owner.clone(), directory.clone()), pane);
        });
    });
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    let upload = visual.debug_bounds("rr-files-upload-menu").unwrap();
    visual.simulate_click(upload.center(), Default::default());
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    if crate::focus_trap_tests::popup_menu_open(visual) {
        visual.simulate_keystrokes("down enter");
    }
    visual.simulate_path_prompt_response(|_| None);
    assert!(
        !visual.did_prompt_for_paths(),
        "failed close must not release the original submission"
    );
    settle(&files_runtime, visual);
    settle(&runtime, visual);
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    let upload = visual.debug_bounds("rr-files-upload-menu").unwrap();
    visual.simulate_click(upload.center(), Default::default());
    visual.run_until_parked();
    visual.update(|window, app| window.draw(app).clear(app));
    assert!(
        crate::focus_trap_tests::popup_menu_open(visual),
        "the picker receipt must permit a retry"
    );
    visual.simulate_keystrokes("down enter");
    assert!(visual.did_prompt_for_paths());
    let replacement = TabId::new();
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.update_host_file_state(&owner, |state| {
                state.items.push(FileWorkspaceItem::Directory {
                    id: replacement.clone(),
                    path: "/srv".into(),
                });
                Ok(())
            })
            .unwrap();
            root.close_host_file_item(&owner, &directory, window, cx);
            let state = owner_state(root, &owner);
            assert_eq!(state.items.len(), 1);
            assert_eq!(state.active_item_id.as_ref(), Some(&replacement));
            assert!(
                !root
                    .workspace_files
                    .directories
                    .contains_key(&(owner.clone(), directory.clone()))
            );
        });
    });
    visual.simulate_path_prompt_response(|_| None);
    settle(&files_runtime, visual);
    root.read_with(visual, |root, _| {
        assert_eq!(
            owner_state(root, &owner).active_item_id.as_ref(),
            Some(&replacement)
        );
        assert!(
            !root
                .workspace_files
                .directories
                .contains_key(&(owner.clone(), directory.clone()))
        );
    });
}

#[gpui_kit::test]
fn ordinary_files_across_paths_share_one_top_level_owner(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let first = open(&root, visual, remote("host-a", "/srv/a.txt"));
    let second = open(&root, visual, remote("host-a", "/opt/b.txt"));
    assert_eq!(first, second);
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        let snapshot = root
            .workspace_controller
            .as_ref()
            .expect("controller")
            .snapshot();
        assert_eq!(snapshot.terminal_tabs.len(), 1);
        assert!(snapshot.terminal_panes.is_empty());
        let state = owner_state(root, &first);
        assert_eq!(state.items.len(), 3);
        assert_eq!(state.active_path(), Some("/opt/b.txt"));
        assert!(
            matches!(&state.items[0], FileWorkspaceItem::Directory { path, .. } if path == "/srv")
        );
    });
}

#[gpui_kit::test]
fn repeated_pending_or_failed_file_retains_internal_identity(app: &mut TestAppContext) {
    let (_runtime, root, visual) = fixture(app);
    let endpoint = remote("host-a", "/srv/a.txt");
    for failed in [false, true] {
        visual.update(|_, app| {
            root.update(app, |root, cx| {
                let (descriptor, transient) =
                    crate::root::workspace_file_navigation::file_navigation_descriptor(
                        &endpoint, None,
                    )
                    .expect("descriptor");
                let owner = root
                    .open_host_document_descriptor(
                        descriptor,
                        endpoint.clone(),
                        None,
                        transient,
                        cx,
                    )
                    .expect("first descriptor");
                let before = owner_state(root, &owner);
                if failed {
                    root.workspace_files.set_result(
                        &owner,
                        Err((
                            WorkspaceRestoreFailure::ResourceFailure,
                            "read failed".into(),
                        )),
                    );
                }
                let (descriptor, transient) =
                    crate::root::workspace_file_navigation::file_navigation_descriptor(
                        &endpoint, None,
                    )
                    .expect("second descriptor");
                let repeated = root
                    .open_host_document_descriptor(
                        descriptor,
                        endpoint.clone(),
                        None,
                        transient,
                        cx,
                    )
                    .expect("repeat descriptor");
                assert_eq!(repeated, owner);
                assert_eq!(owner_state(root, &owner), before);
                assert_eq!(
                    root.workspace_controller
                        .as_ref()
                        .expect("controller")
                        .snapshot()
                        .terminal_tabs
                        .len(),
                    1
                );
                assert_eq!(
                    root.workspace_files.tab_for_endpoint(&endpoint),
                    Some(owner)
                );
            })
        });
    }
}

#[gpui_kit::test]
fn local_hosts_and_container_filesystems_remain_isolated(app: &mut TestAppContext) {
    let (_runtime, root, visual) = fixture(app);
    let mut endpoints = vec![
        FileEndpoint::Local {
            path: std::env::temp_dir().join("dustterm-memory-file.txt"),
        },
        remote("host-a", "/srv/a.txt"),
        remote("host-b", "/srv/a.txt"),
    ];
    for (runtime, container_id) in [
        (ContainerRuntime::Docker, "container-a"),
        (ContainerRuntime::Docker, "container-b"),
        (ContainerRuntime::Podman, "container-a"),
    ] {
        endpoints.push(FileEndpoint::Container {
            host_id: Some(HostId::parse("host-a").expect("host")),
            runtime,
            container_id: container_id.into(),
            path: RemotePath::parse_container("/srv/a.txt").expect("container path"),
        });
    }
    endpoints.push(FileEndpoint::Container {
        host_id: None,
        runtime: ContainerRuntime::Docker,
        container_id: "local-container".into(),
        path: RemotePath::parse_container("/srv/a.txt").expect("local container path"),
    });
    let ids = endpoints
        .iter()
        .cloned()
        .map(|endpoint| open(&root, visual, endpoint))
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(ids.len(), endpoints.len());
    root.read_with(visual, |root, _| {
        assert_eq!(
            root.workspace_controller
                .as_ref()
                .expect("controller")
                .snapshot()
                .terminal_tabs
                .len(),
            endpoints.len()
        );
        for endpoint in endpoints {
            assert!(
                ids.contains(
                    &root
                        .workspace_files
                        .host_workspace_for_endpoint(&endpoint)
                        .expect("exact filesystem owner")
                )
            );
        }
        let target = root
            .context_workspace_projection()
            .active_target
            .expect("active local container");
        assert_eq!(
            target.kind,
            crate::features::context::ContextConnectionKind::Container
        );
        assert_eq!(target.container_id.as_deref(), Some("local-container"));
        assert!(target.host_id.is_none());
        let active = root
            .workspace_controller
            .as_ref()
            .unwrap()
            .snapshot()
            .active_tab_id
            .as_ref()
            .unwrap();
        assert!(
            root.workspace_files.transient_tab_ids().contains(active),
        );
    });
}

#[gpui_kit::test]
fn closing_last_document_returns_to_directory_without_closing_owner(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let owner = open(&root, visual, remote("host-a", "/srv/a.txt"));
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let state = owner_state(root, &owner);
            let directory = state
                .items
                .iter()
                .find(|item| matches!(item, FileWorkspaceItem::Directory { .. }))
                .expect("directory")
                .id()
                .clone();
            let document = state
                .items
                .iter()
                .find(|item| matches!(item, FileWorkspaceItem::Document { .. }))
                .expect("document")
                .id()
                .clone();
            root.activate_host_file_item(&owner, &directory, window, cx);
            assert_eq!(owner_state(root, &owner).active_item_id, Some(directory));
            assert!(root.workspace_files.host_active_document(&owner).is_none());
            root.activate_host_file_item(&owner, &document, window, cx);
            assert!(root.workspace_files.host_active_document(&owner).is_some());
            root.close_host_file_item(&owner, &document, window, cx);
        })
    });
    settle(&runtime, visual);
    root.read_with(visual, |root, _| {
        let state = owner_state(root, &owner);
        assert_eq!(state.items.len(), 1);
        assert!(matches!(
            state.active_item(),
            Some(FileWorkspaceItem::Directory { .. })
        ));
        assert_eq!(
            root.workspace_controller
                .as_ref()
                .expect("controller")
                .snapshot()
                .active_tab_id
                .as_ref(),
            Some(&owner)
        );
        assert!(root.workspace_files.host_active_document(&owner).is_none());
        assert_eq!(root.center_panel, CenterPanel::Editor);
    });
}

#[gpui_kit::test]
fn inactive_dirty_document_marks_the_owner_title(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let owner = open(&root, visual, remote("host-a", "/srv/a.txt"));
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let editor = root.file_editor_workspace.clone().expect("editor");
            assert!(editor.update(cx, |workspace, cx| {
                workspace.focus_active_editor(window, cx)
            }));
        });
        window.draw(app).clear(app);
    });
    visual.simulate_keystrokes("x");
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            assert!(
                root.file_editor_workspace
                    .as_ref()
                    .expect("editor")
                    .read(cx)
                    .has_unsaved_changes()
            );
            let directory = owner_state(root, &owner)
                .items
                .iter()
                .find(|item| matches!(item, FileWorkspaceItem::Directory { .. }))
                .expect("directory")
                .id()
                .clone();
            root.activate_host_file_item(&owner, &directory, window, cx);
            let editor_projection = root
                .file_editor_workspace
                .as_ref()
                .expect("editor")
                .read(cx)
                .workspace_projection();
            assert!(
                editor_projection.active_endpoint.is_none(),
            );
            assert!(
                editor_projection.tabs.iter().any(|tab| tab.dirty),
            );
            let controller = root.workspace_controller.as_ref().expect("controller");
            let persisted_title = controller.snapshot().terminal_tabs[0].title().to_owned();
            let mut tabs = controller.tab_projections();
            root.project_file_dirty_titles(&mut tabs, cx);
            assert_eq!(tabs.len(), 1);
            assert_eq!(tabs[0].title.as_ref(), format!("{persisted_title} •"));
            assert_eq!(
                root.workspace_controller
                    .as_ref()
                    .expect("controller")
                    .snapshot()
                    .terminal_tabs[0]
                    .title(),
                persisted_title
            );
        })
    });
}

#[gpui_kit::test]
fn late_results_after_owner_removal_cannot_recreate_navigation(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let endpoint = remote("host-a", "/srv/a.txt");
    let owner = open(&root, visual, endpoint.clone());
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            let projection = root
                .file_editor_workspace
                .as_ref()
                .expect("editor")
                .read(cx)
                .workspace_projection();
            let snapshot = WorkspaceSessionSnapshot {
                text_zoom: Default::default(),
                pinned_containers: Vec::new(),
                active_tab_id: None,
                focused_pane_id: None,
                selected_machine_id: None,
                terminal_tabs: Vec::new(),
                terminal_panes: Vec::new(),
                tab_groups: Default::default(),
            };
            root.workspace_controller
                .as_mut()
                .expect("controller")
                .synchronize_snapshot(snapshot)
                .expect("remove committed owner");
            root.remove_workspace_file_tab_after_close(&owner);
            root.workspace_files
                .set_result(&owner, Ok(Some(endpoint.clone())));
            root.sync_host_editor_projection(&projection, window, cx);
            assert!(root.update_host_file_state(&owner, |_| Ok(())).is_err());
            assert!(
                root.workspace_controller
                    .as_ref()
                    .expect("controller")
                    .snapshot()
                    .terminal_tabs
                    .is_empty()
            );
            assert!(
                root.workspace_files
                    .host_workspace_for_endpoint(&endpoint)
                    .is_none()
            );
            assert!(
                root.workspace_files
                    .host_document_endpoints(&owner)
                    .is_empty()
            );
        })
    });
}

#[gpui_kit::test]
fn host_file_workspace_lists_editor_toolbar_above_document_tabs(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let owner = open(&root, visual, remote("layout-host", "/etc/first.conf"));
    settle(&runtime, visual);
    visual.simulate_resize(gpui_kit::size(gpui_kit::px(1200.), gpui_kit::px(800.)));
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    let state = root.read_with(visual, |root, _| owner_state(root, &owner));
    let directory = state
        .items
        .iter()
        .find_map(|item| match item {
            FileWorkspaceItem::Directory { id, .. } => Some(id.clone()),
            FileWorkspaceItem::Document { .. } => None,
        })
        .expect("parent directory item");
    let document = state
        .items
        .iter()
        .find_map(|item| match item {
            FileWorkspaceItem::Document { id, .. } => Some(id.clone()),
            FileWorkspaceItem::Directory { .. } => None,
        })
        .expect("document item");
    let strip = visual
        .debug_bounds("host-file-tab-strip")
        .expect("document tab strip");
    let save = visual
        .debug_bounds("rr-file-editor-save")
        .expect("editor save button");
    assert!(
        save.origin.y < strip.origin.y,
        "the host description and save row stay above the document tab strip"
    );
    let document_selector: &'static str =
        Box::leak(format!("host-file-item-{}", document.as_str()).into_boxed_str());
    assert!(
        visual.debug_bounds(document_selector).is_some(),
        "opened document stays visible in the tab strip"
    );
    let directory_selector: &'static str =
        Box::leak(format!("host-file-item-{}", directory.as_str()).into_boxed_str());
    assert!(
        visual.debug_bounds(directory_selector).is_none(),
        "SFTP directory must not appear as a tab inside the file workspace"
    );
    let strip_top = strip.origin.y;
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.activate_host_file_item(&owner, &directory, window, cx);
        });
    });
    settle(&runtime, visual);
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    let directory_strip = visual
        .debug_bounds("host-file-tab-strip")
        .expect("tab strip remains visible with a directory active");
    let directory_context = visual
        .debug_bounds("host-file-directory-context")
        .expect("directory context row");
    assert_eq!(
        directory_strip.origin.y, strip_top,
        "switching to a directory keeps the document tab strip on the same row"
    );
    assert!(
        directory_context.origin.y < directory_strip.origin.y,
        "the directory context row stays above the document tab strip"
    );
    assert!(visual.debug_bounds("host-file-new-directory").is_none());
    assert!(visual.debug_bounds("host-file-locate-file").is_none());
}

#[gpui_kit::test]
fn stale_files_panel_selection_cannot_replace_the_active_file_workspace(app: &mut TestAppContext) {
    let (runtime, root, visual) = fixture(app);
    let _owner = open(&root, visual, remote("stale-panel-host", "/etc/first.conf"));
    settle(&runtime, visual);
    visual.update(|window, app| {
        root.update(app, |root, cx| {
            root.center_panel = CenterPanel::Files;
            cx.notify();
        });
        window.draw(app).clear(app);
    });
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
    assert!(
        visual.debug_bounds("host-file-tab-strip").is_some(),
        "the active file workspace must keep its own view"
    );
    assert!(
        visual.debug_bounds("rr-files-browser-1").is_none(),
        "the shared SFTP workbench must not replace the active file workspace"
    );
    assert!(
        visual.debug_bounds("rr-file-editor-tab-0").is_none(),
        "the host must not draw a second editor tab strip below its toolbar"
    );
}

