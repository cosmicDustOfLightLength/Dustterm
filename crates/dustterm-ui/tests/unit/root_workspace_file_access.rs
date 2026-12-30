
use std::{cell::RefCell, collections::BTreeMap, rc::Rc, sync::Arc};

use async_trait::async_trait;
use gpui_kit::{TestAppContext, VisualTestContext};
use dustterm_application::{
    ApplicationTaskExecutor,
    files::{FileAccessProvider, FileBookmarkRepository, FileService, editor::FileEditorService},
    workspace::{WorkspaceFileSource, WorkspaceSessionDocument, WorkspaceSessionRevision},
};
use dustterm_domain::files::{
    BookmarkTarget, DeleteTargetKind, DirectoryListing, FileBookmark, FilePreview, FileRevision,
    LineEnding, TextDocument, WriteTextRequest, WriteTextResult,
};
use tokio::runtime::{Builder, Runtime};

use super::*;
use crate::features::{
    editor::FileEditorWorkspace, files::FileTargetNameLookup,
    workspace_controller::WorkspaceController, workspace_tabs::WorkspaceTabEvent,
};

fn editor_fixture(
    app: &mut TestAppContext,
    filesystem_readonly: bool,
) -> (Runtime, Entity<FileEditorWorkspace>, &mut VisualTestContext) {
    app.update(gpui_kit::init);
    let runtime = Builder::new_current_thread().enable_all().build().unwrap();
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    let files = FileService::new(
        vec![Arc::new(MemoryFile {
            readonly: filesystem_readonly,
        })],
        Arc::new(NoBookmarks),
    )
    .unwrap();
    let service = FileEditorService::new(files);
    let mounted = Rc::new(RefCell::new(None));
    let mounted_out = mounted.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let editor = cx.new(|cx| {
            FileEditorWorkspace::new(
                service,
                executor,
                FileTargetNameLookup::default(),
                window,
                cx,
            )
        });
        *mounted_out.borrow_mut() = Some(editor.clone());
        gpui_kit::base::Root::new(editor, window, cx)
    });
    let editor = mounted.borrow_mut().take().expect("editor mounted");
    (runtime, editor, visual)
}

fn fixture_endpoint() -> FileEndpoint {
    FileEndpoint::Remote {
        host_id: HostId::parse("host-a").unwrap(),
        path: RemotePath::parse("/srv/compose.yaml").unwrap(),
    }
}

fn fixture_workspace(
    source: WorkspaceFileSource,
    access: WorkspaceFileAccess,
) -> (WorkspaceController, WorkspaceFileRuntime, TabId) {
    let tab_id = TabId::new();
    let host_id = HostId::parse("host-a").unwrap();
    let tab = WorkspaceSessionTab::WorkspaceFile {
        id: tab_id.clone(),
        tab_group_id: None,
        title: "compose.yaml".to_owned(),
        machine_id: host_id.as_str().to_owned(),
        target: WorkspaceTargetRef::Ssh { host_id },
        path: "/srv/compose.yaml".to_owned(),
        root_path: None,
        access,
        source,
    };
    let snapshot = WorkspaceSessionSnapshot {
        text_zoom: Default::default(),
        pinned_containers: Vec::new(),
        active_tab_id: Some(tab_id.clone()),
        focused_pane_id: None,
        selected_machine_id: Some("host-a".to_owned()),
        terminal_tabs: vec![tab],
        terminal_panes: Vec::new(),
        tab_groups: BTreeMap::new(),
    };
    let mut document = WorkspaceSessionDocument::empty_v3();
    document.update_known_fields(&snapshot).unwrap();
    let controller =
        WorkspaceController::from_loaded(document, WorkspaceSessionRevision::new("fixture"))
            .unwrap();
    let files = WorkspaceFileRuntime::from_snapshot(&snapshot);
    (controller, files, tab_id)
}

fn open_editor(
    runtime: &Runtime,
    editor: &Entity<FileEditorWorkspace>,
    visual: &mut VisualTestContext,
    endpoint: &FileEndpoint,
    readonly: bool,
) {
    editor.update(visual, |workspace, cx| {
        workspace
            .open_workspace_file(
                endpoint.clone(),
                "compose.yaml".to_owned(),
                readonly,
                true,
                cx,
            )
            .unwrap();
    });
    for _ in 0..32 {
        visual.run_until_parked();
        runtime.block_on(tokio::task::yield_now());
        visual.run_until_parked();
        if editor.read_with(visual, |workspace, _| {
            workspace
                .workspace_projection()
                .tabs
                .iter()
                .any(|tab| tab.endpoint == *endpoint && !tab.loading)
        }) {
            return;
        }
    }
    panic!("editor did not consume the in-memory read result");
}

fn type_draft(editor: &Entity<FileEditorWorkspace>, visual: &mut VisualTestContext) {
    visual.update(|window, app| {
        assert!(editor.update(app, |workspace, cx| {
            workspace.focus_active_editor(window, cx)
        }));
        window.draw(app).clear(app);
    });
    visual.simulate_keystrokes("x");
    visual.run_until_parked();
    assert!(editor.read_with(visual, |workspace, _| workspace.has_unsaved_changes()));
}

#[gpui_kit::test]
fn editable_sftp_then_compose_reuses_one_readonly_tab(app: &mut TestAppContext) {
    let (runtime, editor, visual) = editor_fixture(app, false);
    let endpoint = fixture_endpoint();
    let (mut controller, mut files, id) =
        fixture_workspace(WorkspaceFileSource::Sftp, WorkspaceFileAccess::Editable);
    open_editor(&runtime, &editor, visual, &endpoint, false);
    files.set_result(&id, Ok(Some(endpoint.clone())));
    visual.update(|_, cx| {
        assert_eq!(files.tab_for_endpoint(&endpoint), Some(id.clone()));
        assert!(
            files
                .restrict_file_to_readonly(&mut controller, &editor, &id, &endpoint, cx)
                .unwrap()
        );
        assert_eq!(controller.snapshot().terminal_tabs.len(), 1);
        assert_eq!(files.tab_for_endpoint(&endpoint), Some(id.clone()));
        assert!(files.workspace_file_requires_readonly(&endpoint));
        assert!(matches!(
            &controller.snapshot().terminal_tabs[0],
            WorkspaceSessionTab::WorkspaceFile {
                id: actual,
                source: WorkspaceFileSource::Sftp,
                access: WorkspaceFileAccess::Readonly,
                ..
            } if actual == &id
        ));
        assert_eq!(files.tabs[&id].tab, controller.snapshot().terminal_tabs[0]);
        assert_eq!(
            editor
                .read(cx)
                .workspace_file_readonly_before_restriction(&endpoint, cx)
                .unwrap(),
            Some(true)
        );
        editor.update(cx, |workspace, cx| {
            workspace
                .open_workspace_file(
                    endpoint.clone(),
                    "compose.yaml".to_owned(),
                    files.workspace_file_requires_readonly(&endpoint),
                    true,
                    cx,
                )
                .unwrap();
        });
        assert!(editor.read(cx).workspace_projection().tabs[0].readonly);
    });
}

#[gpui_kit::test]
fn readonly_compose_then_sftp_reuses_its_original_tab(app: &mut TestAppContext) {
    let (runtime, editor, visual) = editor_fixture(app, false);
    let endpoint = fixture_endpoint();
    let (mut controller, mut files, id) = fixture_workspace(
        WorkspaceFileSource::ComposeYaml,
        WorkspaceFileAccess::Readonly,
    );
    open_editor(&runtime, &editor, visual, &endpoint, true);
    files.set_result(&id, Ok(Some(endpoint.clone())));
    visual.update(|_, cx| {
        assert_eq!(files.tab_for_endpoint(&endpoint), Some(id.clone()));
        assert!(
            !files
                .restrict_file_to_readonly(&mut controller, &editor, &id, &endpoint, cx)
                .unwrap()
        );
        editor.update(cx, |workspace, cx| {
            workspace
                .open_workspace_file(
                    endpoint.clone(),
                    "compose.yaml".to_owned(),
                    files.workspace_file_requires_readonly(&endpoint),
                    true,
                    cx,
                )
                .unwrap();
        });
        assert_eq!(controller.snapshot().terminal_tabs.len(), 1);
        assert_eq!(files.tab_for_endpoint(&endpoint), Some(id));
        assert!(editor.read(cx).workspace_projection().tabs[0].readonly);
    });
}

#[gpui_kit::test]
fn dirty_and_saving_file_reject_readonly_restriction(app: &mut TestAppContext) {
    let (runtime, editor, visual) = editor_fixture(app, false);
    let endpoint = fixture_endpoint();
    let (mut controller, mut files, id) =
        fixture_workspace(WorkspaceFileSource::Sftp, WorkspaceFileAccess::Editable);
    open_editor(&runtime, &editor, visual, &endpoint, false);
    files.set_result(&id, Ok(Some(endpoint.clone())));
    type_draft(&editor, visual);
    let original = controller.snapshot().clone();
    let projection = editor.read_with(visual, |workspace, _| workspace.workspace_projection());
    visual.update(|_, cx| {
        let error = files
            .restrict_file_to_readonly(&mut controller, &editor, &id, &endpoint, cx)
            .unwrap_err();
        assert!(error.public_message().contains("unsaved"));
        assert_eq!(controller.snapshot(), &original);
        assert_eq!(files.tabs[&id].tab, original.terminal_tabs[0]);
        assert_eq!(editor.read(cx).workspace_projection(), projection);
        assert!(!files.workspace_file_requires_readonly(&endpoint));
    });

    visual.simulate_keystrokes("secondary-s");
    visual.run_until_parked();
    visual.update(|_, cx| {
        let error = files
            .restrict_file_to_readonly(&mut controller, &editor, &id, &endpoint, cx)
            .unwrap_err();
        assert!(error.public_message().contains("being saved"));
        assert_eq!(controller.snapshot(), &original);
        assert!(!files.workspace_file_requires_readonly(&endpoint));
        assert!(editor.read(cx).workspace_projection().tabs[0].dirty);
    });
}

#[gpui_kit::test]
fn blocked_controller_keeps_the_editor_policy_and_allows_retry(app: &mut TestAppContext) {
    let (runtime, editor, visual) = editor_fixture(app, false);
    let endpoint = fixture_endpoint();
    let (mut controller, mut files, id) =
        fixture_workspace(WorkspaceFileSource::Sftp, WorkspaceFileAccess::Editable);
    open_editor(&runtime, &editor, visual, &endpoint, false);
    files.set_result(&id, Ok(Some(endpoint.clone())));
    let original = controller.snapshot().clone();
    controller
        .apply_tab_event(WorkspaceTabEvent::Close(id.clone()))
        .unwrap();
    visual.update(|_, cx| {
        assert!(
            files
                .restrict_file_to_readonly(&mut controller, &editor, &id, &endpoint, cx)
                .is_err()
        );
        assert_eq!(controller.snapshot(), &original);
        assert_eq!(files.tabs[&id].tab, original.terminal_tabs[0]);
        assert_eq!(
            editor
                .read(cx)
                .workspace_file_readonly_before_restriction(&endpoint, cx)
                .unwrap(),
            Some(false)
        );
        assert!(!editor.read(cx).workspace_projection().tabs[0].readonly);
        assert!(controller.discard_pending_resource_operation());
        assert!(
            files
                .restrict_file_to_readonly(&mut controller, &editor, &id, &endpoint, cx)
                .unwrap()
        );
        assert!(editor.read(cx).workspace_projection().tabs[0].readonly);
    });
}

#[gpui_kit::test]
fn filesystem_readonly_remains_distinct_from_workspace_policy(app: &mut TestAppContext) {
    let (runtime, editor, visual) = editor_fixture(app, true);
    let endpoint = fixture_endpoint();
    let (mut controller, mut files, id) =
        fixture_workspace(WorkspaceFileSource::Sftp, WorkspaceFileAccess::Editable);
    open_editor(&runtime, &editor, visual, &endpoint, false);
    files.set_result(&id, Ok(Some(endpoint.clone())));
    controller
        .apply_tab_event(WorkspaceTabEvent::Close(id.clone()))
        .unwrap();
    visual.update(|_, cx| {
        assert!(editor.read(cx).workspace_projection().tabs[0].readonly);
        assert_eq!(
            editor
                .read(cx)
                .workspace_file_readonly_before_restriction(&endpoint, cx)
                .unwrap(),
            Some(false)
        );
        assert!(
            files
                .restrict_file_to_readonly(&mut controller, &editor, &id, &endpoint, cx)
                .is_err()
        );
        assert!(editor.read(cx).workspace_projection().tabs[0].readonly);
        assert_eq!(
            editor
                .read(cx)
                .workspace_file_readonly_before_restriction(&endpoint, cx)
                .unwrap(),
            Some(false)
        );
        assert!(!files.workspace_file_requires_readonly(&endpoint));
    });
}

#[gpui_kit::test]
fn pending_and_failed_descriptors_keep_identity_during_restriction(app: &mut TestAppContext) {
    let (_runtime, editor, visual) = editor_fixture(app, false);
    let endpoint = fixture_endpoint();
    for failed in [false, true] {
        let (mut controller, mut files, id) =
            fixture_workspace(WorkspaceFileSource::Sftp, WorkspaceFileAccess::Editable);
        if failed {
            files.set_result(
                &id,
                Err((
                    WorkspaceRestoreFailure::ResourceFailure,
                    "fixture failure".into(),
                )),
            );
        }
        visual.update(|_, cx| {
            assert_eq!(files.tab_for_endpoint(&endpoint), Some(id.clone()));
            assert!(
                files
                    .restrict_file_to_readonly(&mut controller, &editor, &id, &endpoint, cx)
                    .unwrap()
            );
            assert_eq!(controller.snapshot().terminal_tabs.len(), 1);
            assert_eq!(files.tab_for_endpoint(&endpoint), Some(id.clone()));
            assert!(files.workspace_file_requires_readonly(&endpoint));
            assert_eq!(files.tabs[&id].tab, controller.snapshot().terminal_tabs[0]);
            assert!(editor.read(cx).workspace_projection().tabs.is_empty());
            assert_eq!(
                matches!(
                    files.restore_state(&id),
                    Some(WorkspaceFileRestoreState::Failed { .. })
                ),
                failed
            );
        });
    }
}

struct MemoryFile {
    readonly: bool,
}

#[async_trait]
impl FileAccessProvider for MemoryFile {
    fn supports(&self, _: &FileEndpoint) -> bool {
        true
    }

    async fn list_directory(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        Err(AppError::unsupported("fixture"))
    }

    async fn preview_file(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: usize,
    ) -> AppResult<FilePreview> {
        Err(AppError::unsupported("fixture"))
    }

    async fn read_text_file(
        &self,
        _: CancellationToken,
        endpoint: FileEndpoint,
        _: usize,
    ) -> AppResult<TextDocument> {
        Ok(TextDocument {
            endpoint,
            content: "services: {}\n".to_owned(),
            line_ending: LineEnding::Lf,
            revision: FileRevision {
                size: 13,
                modified: None,
                permissions: None,
                content_digest: None,
            },
            readonly: self.readonly,
            truncated: false,
        })
    }

    async fn write_text_file(
        &self,
        _: CancellationToken,
        _: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        std::future::pending().await
    }

    async fn create_directory(&self, _: CancellationToken, _: FileEndpoint) -> AppResult<()> {
        Err(AppError::unsupported("fixture"))
    }
    async fn rename(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: FileEndpoint,
    ) -> AppResult<()> {
        Err(AppError::unsupported("fixture"))
    }
    async fn chmod(&self, _: CancellationToken, _: FileEndpoint, _: u32) -> AppResult<()> {
        Err(AppError::unsupported("fixture"))
    }
    async fn delete(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: DeleteTargetKind,
    ) -> AppResult<()> {
        Err(AppError::unsupported("fixture"))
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
        Err(AppError::unsupported("fixture"))
    }
}
