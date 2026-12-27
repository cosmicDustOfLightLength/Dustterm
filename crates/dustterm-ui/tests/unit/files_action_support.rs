
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use gpui_kit::{AppContext as _, Context, Entity, TestAppContext, VisualTestContext};
use dustterm_application::{
    AppError, AppResult, ApplicationTaskExecutor,
    files::{FileAccessProvider, FileBookmarkRepository, FileService},
    transfers::{
        TransferBackend, TransferExecutionContext, TransferExecutionError, TransferQueueOptions,
        TransferService,
    },
};
use dustterm_domain::files::{
    BookmarkTarget, DeleteTargetKind, DirectoryListing, FileBookmark, FileEndpoint, FileEntry,
    FileEntryKind, FilePreview, TextDocument, WriteTextRequest, WriteTextResult,
};
use tokio::runtime::{Builder, Runtime};
use tokio_util::sync::CancellationToken;

use crate::features::files::{FilePaneSide, FileTargetNameLookup, FilesPane};

impl FilesPane {
    pub(crate) fn toggle_tree_view_for_test(&mut self, cx: &mut Context<Self>) {
        self.toggle_tree_view(cx);
    }

    pub(crate) fn seed_expanded_tree_subdirectory_for_test(
        &mut self,
        root: FileEndpoint,
        root_entries: Vec<FileEntry>,
        subdir: FileEndpoint,
        subdir_entries: Vec<FileEntry>,
    ) {
        let generation = self.panels[1].generation;
        self.panels[1].tree.rebind_generation(generation);
        self.panels[1]
            .tree
            .set_root_listing(root, generation, root_entries, true);
        let (request_id, _) = self.panels[1]
            .tree
            .begin_directory_request(&subdir, generation)
            .expect("test subdir request");
        assert!(self.panels[1].tree.complete_directory_request(
            &subdir,
            generation,
            request_id,
            true,
            Ok(DirectoryListing {
                directory: subdir.clone(),
                entries: subdir_entries,
            }),
        ));
        self.panels[1].tree.expand(&subdir);
    }

    pub(crate) fn open_entry_for_test(
        &mut self,
        side: usize,
        entry: FileEntry,
        cx: &mut Context<Self>,
    ) {
        self.open_entry(side, entry, cx);
    }

    pub(crate) fn tree_visible_endpoints_for_test(&self) -> Vec<FileEndpoint> {
        self.panels[1]
            .tree
            .visible_endpoints(self.show_hidden_files)
    }
}

#[derive(Default)]
pub(crate) struct MutationCalls {
    pub(crate) list_directory: AtomicUsize,
    pub(crate) create_directory: AtomicUsize,
    pub(crate) rename: AtomicUsize,
    pub(crate) chmod: AtomicUsize,
    pub(crate) delete: AtomicUsize,
    pub(crate) directory_listing: Mutex<Option<DirectoryListing>>,
}

pub(crate) struct FilesPaneFixture {
    pub(crate) runtime: Runtime,
    pub(crate) pane: Entity<FilesPane>,
    pub(crate) mutations: Arc<MutationCalls>,
}

pub(crate) fn entity_fixture(
    app: &mut TestAppContext,
    endpoint: FileEndpoint,
    seed: impl FnOnce(&mut FilesPane) + 'static,
) -> FilesPaneFixture {
    app.update(gpui_kit::init);
    let (runtime, files, transfers, executor, mutations) = services();
    let pane = app.update(|cx| {
        cx.new(|_| {
            let mut pane = FilesPane::new(
                files,
                transfers,
                executor,
                FileTargetNameLookup::default(),
                endpoint,
            );
            pane.initialized = true;
            pane.transfer_query_scope =
                dustterm_application::transfers::TransferQueryScope::origins(
                    pane.transfer_origin.clone(),
                );
            seed(&mut pane);
            seed_compact_context(&mut pane);
            pane
        })
    });
    FilesPaneFixture {
        runtime,
        pane,
        mutations,
    }
}

pub(crate) fn window_fixture(
    app: &mut TestAppContext,
    endpoint: FileEndpoint,
    seed: impl FnOnce(&mut FilesPane) + 'static,
) -> (
    Runtime,
    Entity<FilesPane>,
    Arc<MutationCalls>,
    &mut VisualTestContext,
) {
    app.update(gpui_kit::init);
    let (runtime, files, transfers, executor, mutations) = services();
    let mounted = std::rc::Rc::new(std::cell::RefCell::new(None));
    let mounted_pane = mounted.clone();
    let files_for_view = files.clone();
    let transfers_for_view = transfers.clone();
    let executor_for_view = executor.clone();
    let (_, visual) = app.add_window_view(move |window, cx| {
        let pane = cx.new(|_| {
            let mut pane = FilesPane::new(
                files_for_view,
                transfers_for_view,
                executor_for_view,
                FileTargetNameLookup::default(),
                endpoint,
            );
            pane.initialized = true;
            pane.transfer_query_scope =
                dustterm_application::transfers::TransferQueryScope::origins(
                    pane.transfer_origin.clone(),
                );
            seed(&mut pane);
            seed_compact_context(&mut pane);
            pane
        });
        *mounted_pane.borrow_mut() = Some(pane.clone());
        gpui_kit::base::Root::new(pane, window, cx)
    });
    let pane = mounted
        .borrow_mut()
        .take()
        .expect("FilesPane window fixture mounted");
    draw(visual);
    (runtime, pane, mutations, visual)
}

pub(crate) fn seed_compact_context(pane: &mut FilesPane) {
    if pane.current_terminal_endpoint.is_some() {
        pane.compact_context = pane
            .current_terminal_binding
            .clone()
            .map(super::CompactFilesContext::Terminal)
            .unwrap_or_else(|| {
                super::CompactFilesContext::FileWorkspace(dustterm_domain::identity::TabId::new())
            });
    }
}

pub(crate) fn draw(visual: &mut VisualTestContext) {
    visual.run_until_parked();
    for _ in 0..2 {
        visual.update(|window, app| window.draw(app).clear(app));
    }
}

pub(crate) fn remote_endpoint(
    host: &dustterm_domain::identity::HostId,
    path: &str,
) -> FileEndpoint {
    FileEndpoint::remote(host.clone(), path).expect("valid test endpoint")
}

pub(crate) fn remote_entry(parent: &FileEndpoint, name: &str, kind: FileEntryKind) -> FileEntry {
    let FileEndpoint::Remote { host_id, path } = parent else {
        panic!("test directory must be remote");
    };
    FileEntry {
        endpoint: FileEndpoint::Remote {
            host_id: host_id.clone(),
            path: path.join_name(name).expect("valid test item name"),
        },
        name: name.to_owned(),
        kind,
        size: None,
        modified: None,
        permissions: None,
        is_hidden: name.starts_with('.'),
        raw: None,
    }
}

pub(crate) fn seed_listing(
    pane: &mut FilesPane,
    side: usize,
    generation: u64,
    entries: Vec<FileEntry>,
) {
    let directory = pane.panels[side].endpoint.clone();
    pane.panels[side].generation = generation;
    pane.panels[side].loading = false;
    pane.panels[side].listing = Some(DirectoryListing { directory, entries });
}

pub(crate) fn seed_compact_listing(
    pane: &mut FilesPane,
    endpoint: FileEndpoint,
    entries: Vec<FileEntry>,
) {
    pane.initialized = true;
    pane.current_terminal_endpoint = Some(endpoint.clone());
    seed_compact_context(pane);
    pane.panels[1].endpoint = endpoint;
    pane.panels[1].requested_endpoint = None;
    seed_listing(pane, 1, 1, entries);
}

pub(crate) fn services() -> (
    Runtime,
    FileService,
    TransferService,
    ApplicationTaskExecutor,
    Arc<MutationCalls>,
) {
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime can be created");
    let mutations = Arc::new(MutationCalls::default());
    let files = FileService::new(
        vec![Arc::new(StateOnlyFileProvider {
            mutations: mutations.clone(),
        })],
        Arc::new(EmptyBookmarks),
    )
    .expect("test file provider is registered");
    let transfers = TransferService::new(
        vec![Arc::new(DisabledTransferBackend)],
        runtime.handle().clone(),
        TransferQueueOptions::default(),
    )
    .expect("test transfer backend is registered");
    let executor = ApplicationTaskExecutor::new(runtime.handle().clone());
    (runtime, files, transfers, executor, mutations)
}

pub(crate) fn request_saved_host(
    pane: &mut FilesPane,
    side: FilePaneSide,
    host_id: dustterm_domain::identity::HostId,
    cx: &mut Context<FilesPane>,
) {
    pane.request_sftp_host(side, host_id, cx);
}

pub(crate) fn bind_host_target(
    pane: &mut FilesPane,
    side: FilePaneSide,
    endpoint: FileEndpoint,
    cx: &mut Context<FilesPane>,
) {
    pane.bind_selected_endpoint(side, endpoint, cx);
}

pub(crate) fn close_active_host_tab(
    pane: &mut FilesPane,
    side: FilePaneSide,
    cx: &mut Context<FilesPane>,
) {
    if let Some(id) = pane.host_picker.host_tabs.active[side.index()] {
        pane.close_host_tab(side, id, cx);
    }
}

pub(crate) fn panel_endpoint(pane: &FilesPane, side: FilePaneSide) -> FileEndpoint {
    pane.panels[side.index()].endpoint.clone()
}

pub(crate) fn request_fixture_open(
    pane: &mut FilesPane,
    endpoint: FileEndpoint,
    cx: &mut Context<FilesPane>,
) {
    pane.request_open_file(endpoint, cx);
}

pub(crate) fn begin_enqueue_barrier(pane: &mut FilesPane, cx: &mut Context<FilesPane>) {
    pane.begin_transfer_preparation([true, true], cx)
        .expect("test enqueue preparation");
    pane.transfer_submission.as_mut().expect("submission").phase =
        super::TransferSubmissionPhase::Enqueuing;
}

pub(crate) fn finish_enqueue_barrier(pane: &mut FilesPane) {
    pane.end_transfer_submission();
}

struct DisabledTransferBackend;

#[async_trait]
impl TransferBackend for DisabledTransferBackend {
    fn supports(&self, _: &dustterm_domain::files::TransferRequest) -> bool {
        false
    }

    async fn execute(
        &self,
        _: TransferExecutionContext,
    ) -> Result<dustterm_application::transfers::TransferExecutionResult, TransferExecutionError>
    {
        panic!("state-only FilesPane fixture must not execute transfers")
    }
}

struct StateOnlyFileProvider {
    mutations: Arc<MutationCalls>,
}

#[async_trait]
impl FileAccessProvider for StateOnlyFileProvider {
    fn supports(&self, _: &FileEndpoint) -> bool {
        true
    }

    async fn list_directory(
        &self,
        _: CancellationToken,
        endpoint: FileEndpoint,
    ) -> AppResult<DirectoryListing> {
        self.mutations.list_directory.fetch_add(1, Ordering::AcqRel);
        if let Some(listing) = self
            .mutations
            .directory_listing
            .lock()
            .expect("in-memory listing mutex")
            .as_ref()
            .filter(|listing| listing.directory == endpoint)
            .cloned()
        {
            return Ok(listing);
        }
        Err(AppError::unsupported("state-only test provider"))
    }

    async fn preview_file(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: usize,
    ) -> AppResult<FilePreview> {
        Err(AppError::unsupported("state-only test provider"))
    }

    async fn read_text_file(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: usize,
    ) -> AppResult<TextDocument> {
        Err(AppError::unsupported("state-only test provider"))
    }

    async fn write_text_file(
        &self,
        _: CancellationToken,
        _: WriteTextRequest,
    ) -> AppResult<WriteTextResult> {
        Err(AppError::unsupported("state-only test provider"))
    }

    async fn create_directory(&self, _: CancellationToken, _: FileEndpoint) -> AppResult<()> {
        self.mutations
            .create_directory
            .fetch_add(1, Ordering::AcqRel);
        Err(AppError::unsupported("state-only test provider"))
    }

    async fn rename(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: FileEndpoint,
    ) -> AppResult<()> {
        self.mutations.rename.fetch_add(1, Ordering::AcqRel);
        Err(AppError::unsupported("state-only test provider"))
    }

    async fn chmod(&self, _: CancellationToken, _: FileEndpoint, _: u32) -> AppResult<()> {
        self.mutations.chmod.fetch_add(1, Ordering::AcqRel);
        Err(AppError::unsupported("state-only test provider"))
    }

    async fn delete(
        &self,
        _: CancellationToken,
        _: FileEndpoint,
        _: DeleteTargetKind,
    ) -> AppResult<()> {
        self.mutations.delete.fetch_add(1, Ordering::AcqRel);
        Err(AppError::unsupported("state-only test provider"))
    }
}

struct EmptyBookmarks;

#[async_trait]
impl FileBookmarkRepository for EmptyBookmarks {
    async fn list(&self, _: CancellationToken, _: BookmarkTarget) -> AppResult<Vec<FileBookmark>> {
        Ok(Vec::new())
    }

    async fn set(
        &self,
        _: CancellationToken,
        _: FileBookmark,
        _: bool,
    ) -> AppResult<Vec<FileBookmark>> {
        Err(AppError::unsupported("state-only test bookmarks"))
    }
}
