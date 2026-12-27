//! State of the editor workspace and protection when closing.

use std::sync::Arc;

use super::{EditorQuitGate, evaluate_editor_quit_gate};
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Context, Entity, EventEmitter, KeyDownEvent, ScrollHandle,
    Subscription, Task, Window,
    component::input::{EditorState, InputEvent, InputState, Paste, TextDecorationCollection},
};
use dustterm_application::{
    AppError, AppResult, ApplicationTaskExecutor, files::editor::FileEditorService,
};
use dustterm_domain::files::editor::{
    CloseDecision, EditorPhase, EditorTransitionError, FileEditorSession, SaveResolution,
};
use dustterm_domain::files::{ContainerRuntime, FileEndpoint};
use tokio_util::sync::CancellationToken;

use super::search::{EditorSearchResults, SearchActivity, SearchDecorationStyles};
use super::search_model::EditorSearchOptions;
use crate::features::files::{FileTargetNameLookup, FileTargetNameState};
use crate::theme::ThemeTokens;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum SearchPanelMode {
    #[default]
    Closed,
    Find,
    Replace,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum EditorStatus {
    Message(String),
    SaveCompleted,
}

impl SearchPanelMode {
    pub(super) fn show_find(self) -> Self {
        Self::Find
    }

    pub(super) fn show_replace(self) -> Self {
        Self::Replace
    }

    pub(super) fn close(self) -> Self {
        Self::Closed
    }

    pub(super) fn is_visible(self) -> bool {
        self != Self::Closed
    }

    pub(super) fn shows_replace(self) -> bool {
        self == Self::Replace
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileEditorWorkspaceEvent {
    QuitReady,
    QuitCancelled,
    WorkspaceProjectionChanged,
    WorkspaceTabCloseResolved {
        operation_id: String,
        endpoint: FileEndpoint,
        closed: bool,
    },
    WorkspaceGroupCloseResolved {
        operation_id: String,
        closed: bool,
    },
    WorkspaceGroupClosePrepared {
        operation_id: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EditorWorkspaceProjection {
    pub(crate) revision: u64,
    pub(crate) tabs: Vec<EditorTabProjection>,
    pub(crate) active_endpoint: Option<FileEndpoint>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct EditorTabProjection {
    pub(crate) endpoint: FileEndpoint,
    pub(crate) title: String,
    pub(crate) dirty: bool,
    pub(crate) readonly: bool,
    pub(crate) loading: bool,
    pub(crate) active: bool,
}

pub(super) struct EditorTab {
    pub(super) endpoint: FileEndpoint,
    pub(super) title: String,
    pub(super) session: Option<FileEditorSession>,
    pub(super) editor: Option<Entity<EditorState>>,
    pub(super) loading: bool,
    pub(super) load_generation: u64,
    pub(super) document_generation: u64,
    pub(super) load_task: Option<Task<()>>,
    pub(super) close_after_readback: ReadbackCloseIntent,
    pub(super) dirty: bool,
    pub(super) workspace_readonly: bool,
    pub(super) error: Option<String>,
    pub(super) editor_subscription: Option<Subscription>,
    pub(super) search_decorations: Option<TextDecorationCollection>,
    pub(super) save_operation: Option<PendingEditorSave>,
}

pub(super) struct PendingEditorSave {
    endpoint: FileEndpoint,
    generation: u64,
    cancellation: CancellationToken,
    cancel_requested: bool,
    pub(super) workspace_group_generation: Option<u64>,
}

impl PendingEditorSave {
    pub(super) fn new(
        endpoint: FileEndpoint,
        generation: u64,
        cancellation: CancellationToken,
    ) -> Self {
        Self {
            endpoint,
            generation,
            cancellation,
            cancel_requested: false,
            workspace_group_generation: None,
        }
    }

    pub(super) fn matches(&self, endpoint: &FileEndpoint, generation: u64) -> bool {
        self.endpoint == *endpoint && self.generation == generation
    }

    pub(super) fn request_cancel(&mut self) -> bool {
        if self.cancel_requested {
            return false;
        }
        self.cancel_requested = true;
        self.cancellation.cancel();
        true
    }

    pub(super) fn cancel_requested(&self) -> bool {
        self.cancel_requested
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ReadbackCloseIntent {
    #[default]
    None,
    AwaitingConfirmation,
    Reading {
        generation: u64,
    },
}

impl ReadbackCloseIntent {
    pub(super) fn arm(&mut self) {
        *self = Self::AwaitingConfirmation;
    }

    pub(super) fn bind_to_load(&mut self, generation: u64) -> bool {
        if *self != Self::AwaitingConfirmation {
            return false;
        }
        *self = Self::Reading { generation };
        true
    }

    pub(super) fn finish_load(&mut self, generation: u64, succeeded: bool) -> bool {
        if *self != (Self::Reading { generation }) {
            return false;
        }
        *self = Self::None;
        succeeded
    }

    pub(super) fn cancel_load(&mut self, generation: u64) -> bool {
        self.finish_load(generation, false)
    }

    pub(super) fn clear(&mut self) {
        *self = Self::None;
    }

    pub(super) fn is_pending(self) -> bool {
        self != Self::None
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PendingWorkspaceClose {
    pub(super) operation_id: String,
    pub(super) endpoint: FileEndpoint,
    pub(super) load_generation: Option<u64>,
}

impl PendingWorkspaceClose {
    pub(super) fn resolution(
        &self,
        endpoint: &FileEndpoint,
        generation: Option<u64>,
        closed: bool,
    ) -> Option<FileEditorWorkspaceEvent> {
        if &self.endpoint != endpoint || self.load_generation != generation {
            return None;
        }
        Some(FileEditorWorkspaceEvent::WorkspaceTabCloseResolved {
            operation_id: self.operation_id.clone(),
            endpoint: self.endpoint.clone(),
            closed,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum EditorConfirmation {
    Close(FileEndpoint),
    Quit(FileEndpoint),
    Overwrite {
        endpoint: FileEndpoint,
        close_after_success: bool,
        quit_after_success: bool,
    },
    Reload {
        endpoint: FileEndpoint,
        continue_quit: bool,
        close_after_readback: bool,
    },
}

impl EditorTab {
    pub(super) fn is_readonly(&self) -> bool {
        self.session.as_ref().is_some_and(|session| {
            effective_readonly(session.is_readonly(), self.workspace_readonly)
        })
    }
}

pub struct FileEditorWorkspace {
    pub(super) service: FileEditorService,
    pub(super) executor: ApplicationTaskExecutor,
    pub(super) target_name_lookup: FileTargetNameLookup,
    pub(super) target_names: FileTargetNameState,
    pub(super) window_handle: AnyWindowHandle,
    pub(super) tabs: Vec<EditorTab>,
    pub(super) active_endpoint: Option<FileEndpoint>,
    pub(super) projection_revision: u64,
    last_published_projection: EditorWorkspaceProjection,
    pub(super) tabs_scroll_handle: ScrollHandle,
    pub(super) last_tabs_viewport_width: Option<f32>,
    pub(super) last_tabs_auto_revealed: Option<(FileEndpoint, usize)>,
    pub(super) find_input: Entity<InputState>,
    pub(super) replace_input: Entity<InputState>,
    _find_subscription: Subscription,
    _replace_subscription: Subscription,
    pub(super) confirmation: Option<EditorConfirmation>,
    pub(super) quit_flow: bool,
    pub(super) search_panel_mode: SearchPanelMode,
    pub(super) search_query: String,
    pub(super) search_options: EditorSearchOptions,
    pub(super) search_decoration_styles: SearchDecorationStyles,
    pub(super) search_results: Option<Arc<EditorSearchResults>>,
    pub(super) search_current_range: Option<std::ops::Range<usize>>,
    pub(super) search_match_index: Option<usize>,
    pub(super) search_generation: u64,
    pub(super) search_operation_generation: u64,
    pub(super) search_activity: SearchActivity,
    pub(super) search_operation_cancellation: Option<CancellationToken>,
    pub(super) search_operation_task: Option<Task<()>>,
    pub(super) search_error: Option<String>,
    pub(super) next_load_generation: u64,
    pub(super) next_save_generation: u64,
    pub(super) status: Option<EditorStatus>,
    pub(super) pending_workspace_close: Option<PendingWorkspaceClose>,
    pub(super) embedded_navigation: bool,
    pub(super) pending_workspace_group_close:
        Option<super::group_close::PendingWorkspaceGroupClose>,
    pub(super) next_workspace_group_generation: u64,
}

impl FileEditorWorkspace {
    pub(crate) fn new(
        service: FileEditorService,
        executor: ApplicationTaskExecutor,
        target_name_lookup: FileTargetNameLookup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_decoration_styles =
            SearchDecorationStyles::from_theme(ThemeTokens::current(window, cx));
        let find_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(crate::locale::text("Find text")));
        let replace_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(crate::locale::text("Replace with")));
        let find_subscription = cx.subscribe(&find_input, |workspace, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                workspace.sync_search_query(input.read(cx).value().to_string(), cx);
            }
        });
        let replace_subscription = cx.subscribe(&replace_input, |_, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });

        Self {
            service,
            executor,
            target_name_lookup,
            target_names: FileTargetNameState::default(),
            window_handle: window.window_handle(),
            tabs: Vec::new(),
            active_endpoint: None,
            projection_revision: 0,
            last_published_projection: EditorWorkspaceProjection {
                revision: 0,
                tabs: Vec::new(),
                active_endpoint: None,
            },
            tabs_scroll_handle: ScrollHandle::new(),
            last_tabs_viewport_width: None,
            last_tabs_auto_revealed: None,
            find_input,
            replace_input,
            _find_subscription: find_subscription,
            _replace_subscription: replace_subscription,
            confirmation: None,
            quit_flow: false,
            search_panel_mode: SearchPanelMode::Closed,
            search_query: String::new(),
            search_options: EditorSearchOptions::default(),
            search_decoration_styles,
            search_results: None,
            search_current_range: None,
            search_match_index: None,
            search_generation: 0,
            search_operation_generation: 0,
            search_activity: SearchActivity::Idle,
            search_operation_cancellation: None,
            search_operation_task: None,
            search_error: None,
            next_load_generation: 1,
            next_save_generation: 1,
            status: None,
            pending_workspace_close: None,
            embedded_navigation: false,
            pending_workspace_group_close: None,
            next_workspace_group_generation: 1,
        }
    }

    pub fn refresh_locale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_input.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Find text"), window, cx)
        });
        self.replace_input.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Replace with"), window, cx)
        });
        cx.notify();
    }

    pub(super) fn sync_target_name_requests(&mut self, cx: &mut Context<Self>) {
        let endpoints = self
            .tabs
            .iter()
            .map(|tab| tab.endpoint.clone())
            .collect::<Vec<_>>();
        let requests = self
            .target_names
            .synchronize(endpoints, &self.target_name_lookup);
        for request in requests {
            let lookup = self.target_name_lookup.clone();
            let executor = self.executor.clone();
            let key = request.key;
            let query_key = key.clone();
            let generation = request.generation;
            cx.spawn(async move |this, cx| {
                let result = executor
                    .run_cancellable(
                        request.cancellation,
                        move |operation_cancellation| async move {
                            lookup.resolve(query_key, operation_cancellation).await
                        },
                    )
                    .await;
                let _ = this.update(cx, |workspace, cx| {
                    if workspace.target_names.complete(&key, generation, result) {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    pub(super) fn reserve_save_generation(&mut self) -> u64 {
        let generation = self.next_save_generation;
        self.next_save_generation = self.next_save_generation.wrapping_add(1).max(1);
        generation
    }

    pub fn open_file(&mut self, endpoint: FileEndpoint, cx: &mut Context<Self>) {
        self.open_file_with_activation(endpoint, true, cx);
    }

    fn open_file_with_activation(
        &mut self,
        endpoint: FileEndpoint,
        activate: bool,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.endpoint == endpoint) {
            if activate {
                self.active_endpoint = Some(endpoint.clone());
            }
            self.publish_workspace_projection_if_changed(cx);
            self.sync_target_name_requests(cx);
            let should_retry = self.tabs[index].session.is_none() && !self.tabs[index].loading;
            if should_retry {
                self.start_load(endpoint, false, cx);
            } else if activate {
                let query = self.current_search_query(cx);
                self.sync_search_query(query, cx);
                cx.notify();
            }
            return;
        }

        if activate {
            self.clear_search_projection(cx);
        }
        let generation = self.reserve_load_generation();
        let title = endpoint_title(&endpoint);
        self.tabs.push(EditorTab {
            endpoint: endpoint.clone(),
            title,
            session: None,
            editor: None,
            loading: true,
            load_generation: generation,
            document_generation: 0,
            load_task: None,
            close_after_readback: ReadbackCloseIntent::None,
            dirty: false,
            workspace_readonly: false,
            error: None,
            editor_subscription: None,
            search_decorations: None,
            save_operation: None,
        });
        if activate {
            self.active_endpoint = Some(endpoint.clone());
        }
        self.sync_target_name_requests(cx);
        self.spawn_load(endpoint, generation, cx);
        self.publish_workspace_projection_if_changed(cx);
        cx.notify();
    }

    pub fn open_workspace_file(
        &mut self,
        endpoint: FileEndpoint,
        title: String,
        readonly: bool,
        activate: bool,
        cx: &mut Context<Self>,
    ) -> AppResult<()> {
        if !self.tabs.iter().any(|tab| tab.endpoint == endpoint) {
            self.open_file_with_activation(endpoint.clone(), activate, cx);
        }

        let Some(index) = self.tabs.iter().position(|tab| tab.endpoint == endpoint) else {
            return Err(AppError::not_found("The workspace file tab was not created"));
        };
        let tab = &mut self.tabs[index];
        if readonly && !tab.workspace_readonly && tab.dirty {
            return Err(AppError::conflict(
                "The file has unsaved changes and cannot become workspace read-only while keeping them",
            ));
        }

        tab.workspace_readonly = readonly;
        if !title.trim().is_empty() {
            tab.title = title;
        }
        if activate {
            self.active_endpoint = Some(endpoint);
        }
        if let (Some(editor), Some(session)) = (&tab.editor, &tab.session) {
            let readonly = effective_readonly(session.is_readonly(), tab.workspace_readonly);
            editor.update(cx, |state, cx| state.set_readonly(readonly, cx));
        }
        self.publish_workspace_projection_if_changed(cx);
        cx.notify();
        Ok(())
    }

    pub(crate) fn workspace_file_readonly_before_restriction(
        &self,
        endpoint: &FileEndpoint,
        cx: &gpui_kit::App,
    ) -> AppResult<Option<bool>> {
        let Some(tab) = self.tabs.iter().find(|tab| &tab.endpoint == endpoint) else {
            return Ok(None);
        };
        if tab.save_operation.is_some()
            || tab
                .session
                .as_ref()
                .is_some_and(|session| session.phase() == EditorPhase::Saving)
        {
            return Err(AppError::conflict("The file is being saved; it can become read-only when that finishes"));
        }
        let buffer_dirty = match (&tab.session, &tab.editor) {
            (Some(session), Some(editor)) => session.is_dirty(&editor.read(cx).text().to_string()),
            _ => false,
        };
        if tab.dirty || buffer_dirty {
            return Err(AppError::conflict(
                "The file has unsaved changes; save or discard them before opening it read-only",
            ));
        }
        Ok(Some(tab.workspace_readonly))
    }

    pub fn set_workspace_file_readonly(
        &mut self,
        endpoint: &FileEndpoint,
        readonly: bool,
        cx: &mut Context<Self>,
    ) -> AppResult<()> {
        let Some(tab) = self.tabs.iter_mut().find(|tab| &tab.endpoint == endpoint) else {
            return Err(AppError::not_found("The workspace file tab does not exist"));
        };
        if readonly && !tab.workspace_readonly && tab.dirty {
            return Err(AppError::conflict(
                "The file has unsaved changes and cannot become workspace read-only while keeping them",
            ));
        }
        tab.workspace_readonly = readonly;
        if let (Some(editor), Some(session)) = (&tab.editor, &tab.session) {
            let effective_readonly = effective_readonly(session.is_readonly(), readonly);
            editor.update(cx, |state, cx| state.set_readonly(effective_readonly, cx));
        }
        self.publish_workspace_projection_if_changed(cx);
        cx.notify();
        Ok(())
    }

    pub fn set_embedded_navigation(&mut self, embedded: bool, cx: &mut Context<Self>) {
        if self.embedded_navigation != embedded {
            self.embedded_navigation = embedded;
            cx.notify();
        }
    }

    pub(crate) fn is_embedded_navigation(&self) -> bool {
        self.embedded_navigation
    }

    pub fn request_close(&mut self, endpoint: FileEndpoint, cx: &mut Context<Self>) {
        self.cancel_workspace_group_close(cx);
        self.request_close_impl(endpoint, cx);
    }

    pub(super) fn request_close_impl(&mut self, endpoint: FileEndpoint, cx: &mut Context<Self>) {
        let load_generation = self
            .tabs
            .iter()
            .find(|tab| tab.endpoint == endpoint)
            .map(|tab| tab.load_generation);
        if self
            .confirmation
            .as_ref()
            .is_some_and(|confirmation| confirmation_endpoint(confirmation) != &endpoint)
        {
            self.status = Some(EditorStatus::Message(
                crate::locale::text(
                    "Resolve the current file confirmation before closing another file.",
                )
                .to_string(),
            ));
            self.resolve_workspace_close(&endpoint, load_generation, false, cx);
            cx.notify();
            return;
        }
        let Some(index) = self.tabs.iter().position(|tab| tab.endpoint == endpoint) else {
            self.resolve_workspace_close(&endpoint, None, true, cx);
            return;
        };
        let (tab_generation, loading_existing_session, outcome_unknown) = {
            let tab = &self.tabs[index];
            (
                tab.load_generation,
                tab.loading && tab.session.is_some(),
                tab.session
                    .as_ref()
                    .is_some_and(|session| session.phase() == EditorPhase::OutcomeUnknown),
            )
        };
        if loading_existing_session {
            self.status = Some(EditorStatus::Message(
                crate::locale::text(
                    "The file is being reloaded. Close it after the read finishes.",
                )
                .to_string(),
            ));
            self.resolve_workspace_close(&endpoint, Some(tab_generation), false, cx);
            cx.notify();
            return;
        }
        if outcome_unknown {
            self.tabs[index].close_after_readback.arm();
            self.confirmation = Some(EditorConfirmation::Reload {
                endpoint,
                continue_quit: false,
                close_after_readback: true,
            });
            self.status = None;
            cx.notify();
            return;
        }

        let decision = self
            .tabs
            .iter()
            .find(|tab| tab.endpoint == endpoint)
            .and_then(|tab| {
                Some(
                    tab.session.as_ref()?.close_decision(
                        &tab.editor
                            .as_ref()?
                            .update(cx, |state, _| state.text().to_string()),
                    ),
                )
            });

        match decision {
            None | Some(CloseDecision::CloseNow) => self.remove_tab(&endpoint, cx),
            Some(CloseDecision::ConfirmUnsavedChanges) => {
                self.confirmation = Some(EditorConfirmation::Close(endpoint));
            }
            Some(CloseDecision::WaitForSave) => {
                self.status = Some(EditorStatus::Message(
                    crate::locale::text("Wait for the save to finish before closing this file.")
                        .to_string(),
                ));
                self.resolve_workspace_close(&endpoint, Some(tab_generation), false, cx);
            }
        }
        cx.notify();
    }

    pub fn request_workspace_close(
        &mut self,
        endpoint: FileEndpoint,
        operation_id: String,
        cx: &mut Context<Self>,
    ) {
        self.cancel_workspace_group_close(cx);
        if let Some(pending_close) = &self.pending_workspace_close {
            let duplicate =
                pending_close.operation_id == operation_id && pending_close.endpoint == endpoint;
            if !duplicate {
                cx.emit(FileEditorWorkspaceEvent::WorkspaceTabCloseResolved {
                    operation_id,
                    endpoint,
                    closed: false,
                });
            }
            return;
        }
        self.pending_workspace_close = Some(PendingWorkspaceClose {
            operation_id,
            endpoint: endpoint.clone(),
            load_generation: self
                .tabs
                .iter()
                .find(|tab| tab.endpoint == endpoint)
                .map(|tab| tab.load_generation),
        });
        self.request_close(endpoint, cx);
    }

    pub(super) fn resolve_workspace_close(
        &mut self,
        endpoint: &FileEndpoint,
        generation: Option<u64>,
        closed: bool,
        cx: &mut Context<Self>,
    ) {
        if !closed && self.workspace_group_close_matches(endpoint, generation) {
            self.cancel_workspace_group_close(cx);
        }
        let Some(event) = take_workspace_close_resolution(
            &mut self.pending_workspace_close,
            endpoint,
            generation,
            closed,
        ) else {
            return;
        };
        cx.emit(event);
    }

    pub fn request_quit(&mut self, cx: &mut Context<Self>) -> bool {
        self.cancel_workspace_group_close(cx);
        if let Some(event) = take_workspace_close_cancellation(&mut self.pending_workspace_close) {
            if let FileEditorWorkspaceEvent::WorkspaceTabCloseResolved { endpoint, .. } = &event {
                if self
                    .confirmation
                    .as_ref()
                    .is_some_and(|confirmation| confirmation_endpoint(confirmation) == endpoint)
                {
                    self.confirmation = None;
                }
                if let Some(tab) = self.tabs.iter_mut().find(|tab| &tab.endpoint == endpoint) {
                    tab.close_after_readback.clear();
                }
            }
            cx.emit(event);
        }
        if self.quit_gate() == EditorQuitGate::Ready {
            self.clear_search_projection(cx);
            self.tabs.clear();
            self.active_endpoint = None;
            self.publish_workspace_projection_if_changed(cx);
            self.confirmation = None;
            self.quit_flow = false;
            cx.notify();
            return true;
        }
        self.quit_flow = true;
        self.advance_quit(cx);
        cx.notify();
        false
    }

    pub fn has_unsaved_changes(&self) -> bool {
        self.tabs.iter().any(|tab| tab.dirty)
    }

    pub(super) fn advance_quit(&mut self, cx: &mut Context<Self>) {
        match self.quit_gate() {
            EditorQuitGate::WaitingForLoad => {
                self.status = Some(EditorStatus::Message(
                    crate::locale::text("Reading files. The app will quit when loading finishes.")
                        .to_string(),
                ));
                return;
            }
            EditorQuitGate::WaitingForSave => {
                self.status = Some(EditorStatus::Message(
                    crate::locale::text("Saving files. The app will quit when saving finishes.")
                        .to_string(),
                ));
                return;
            }
            EditorQuitGate::ReadbackRequired => {
                if let Some(endpoint) = self
                    .tabs
                    .iter()
                    .find(|tab| {
                        tab.session
                            .as_ref()
                            .is_some_and(|session| session.phase() == EditorPhase::OutcomeUnknown)
                    })
                    .map(|tab| tab.endpoint.clone())
                {
                    self.confirmation = Some(EditorConfirmation::Reload {
                        endpoint,
                        continue_quit: true,
                        close_after_readback: false,
                    });
                    self.status = None;
                    cx.notify();
                    return;
                }
            }
            EditorQuitGate::ConfirmUnsaved => {
                if let Some(endpoint) = self
                    .tabs
                    .iter()
                    .find(|tab| tab.dirty)
                    .map(|tab| tab.endpoint.clone())
                {
                    self.confirmation = Some(EditorConfirmation::Quit(endpoint));
                    self.status = None;
                    cx.notify();
                    return;
                }
            }
            EditorQuitGate::Ready => {}
        }

        self.clear_search_projection(cx);
        self.tabs.clear();
        self.active_endpoint = None;
        self.publish_workspace_projection_if_changed(cx);
        self.confirmation = None;
        self.quit_flow = false;
        cx.emit(FileEditorWorkspaceEvent::QuitReady);
        cx.notify();
    }

    pub(super) fn cancel_load(&mut self, endpoint: FileEndpoint, cx: &mut Context<Self>) {
        let Some(index) = self
            .tabs
            .iter()
            .position(|tab| tab.endpoint == endpoint && tab.loading)
        else {
            return;
        };
        let cancelled_generation = self.tabs[index].load_generation;
        let generation = self.reserve_load_generation();
        let tab = &mut self.tabs[index];

        let cancelled_task = tab.load_task.take();
        tab.load_generation = generation;
        tab.loading = false;
        tab.close_after_readback.cancel_load(cancelled_generation);
        let message =
            crate::locale::text("File loading was cancelled. The current contents were kept.")
                .to_string();
        tab.error = (tab.editor.is_none() || tab.session.is_none()).then(|| message.clone());
        if let (Some(editor), Some(session)) = (&tab.editor, &tab.session) {
            let readonly = effective_readonly(session.is_readonly(), tab.workspace_readonly);
            editor.update(cx, |state, cx| state.set_readonly(readonly, cx));
        }
        drop(cancelled_task);

        self.resolve_workspace_close(&endpoint, Some(cancelled_generation), false, cx);

        if self.active_endpoint.as_ref() == Some(&endpoint) && self.search_visible() {
            let query = self.current_search_query(cx);
            self.sync_search_query(query, cx);
        }

        self.status = Some(EditorStatus::Message(message));
        if self.quit_flow {
            self.quit_flow = false;
            self.confirmation = None;
            cx.emit(FileEditorWorkspaceEvent::QuitCancelled);
        }
        self.publish_workspace_projection_if_changed(cx);
        cx.notify();
    }

    pub(super) fn remove_tab(&mut self, endpoint: &FileEndpoint, cx: &mut Context<Self>) {
        if self.approve_workspace_group_tab(endpoint, false, cx) {
            return;
        }
        let was_active = self.active_endpoint.as_ref() == Some(endpoint);
        if was_active {
            self.clear_search_projection(cx);
        }
        let load_generation = self
            .tabs
            .iter()
            .find(|tab| &tab.endpoint == endpoint)
            .map(|tab| tab.load_generation);
        self.tabs.retain(|tab| &tab.endpoint != endpoint);
        if self.active_endpoint.as_ref() == Some(endpoint) {
            self.active_endpoint = self.tabs.last().map(|tab| tab.endpoint.clone());
        }
        self.sync_target_name_requests(cx);
        if self
            .confirmation
            .as_ref()
            .is_some_and(|confirmation| confirmation_endpoint(confirmation) == endpoint)
        {
            self.confirmation = None;
        }
        self.resolve_workspace_close(endpoint, load_generation, true, cx);
        if was_active && self.tabs.is_empty() {
            self.search_panel_mode = SearchPanelMode::Closed;
            if matches!(self.status.as_ref(), Some(EditorStatus::SaveCompleted)) {
                self.status = None;
            }
        } else if was_active && self.search_visible() {
            let query = self.current_search_query(cx);
            self.sync_search_query(query, cx);
        }
        self.publish_workspace_projection_if_changed(cx);
    }

    fn quit_gate(&self) -> EditorQuitGate {
        evaluate_editor_quit_gate(
            self.tabs.iter().any(|tab| tab.loading),
            self.tabs.iter().any(|tab| {
                tab.session
                    .as_ref()
                    .is_some_and(|session| session.phase() == EditorPhase::Saving)
            }),
            self.tabs.iter().any(|tab| {
                tab.session
                    .as_ref()
                    .is_some_and(|session| session.phase() == EditorPhase::OutcomeUnknown)
            }),
            self.has_unsaved_changes(),
        )
    }

    pub(super) fn active_tab(&self) -> Option<&EditorTab> {
        let endpoint = self.active_endpoint.as_ref()?;
        self.tabs.iter().find(|tab| &tab.endpoint == endpoint)
    }

    pub(crate) fn focus_active_editor(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(editor) = self.active_tab().and_then(|tab| tab.editor.as_ref()) else {
            return false;
        };
        editor.update(cx, |state, cx| state.focus(window, cx));
        true
    }

    pub(super) fn find_input(&self) -> &Entity<InputState> {
        &self.find_input
    }

    pub(super) fn replace_input(&self) -> &Entity<InputState> {
        &self.replace_input
    }

    pub(super) fn tabs(&self) -> &[EditorTab] {
        &self.tabs
    }

    pub(crate) fn workspace_projection(&self) -> EditorWorkspaceProjection {
        let active_endpoint = self.active_endpoint.clone();
        let tabs = self
            .tabs
            .iter()
            .map(|tab| EditorTabProjection {
                endpoint: tab.endpoint.clone(),
                title: tab.title.clone(),
                dirty: tab.dirty,
                readonly: tab.is_readonly(),
                loading: tab.loading,
                active: active_endpoint.as_ref() == Some(&tab.endpoint),
            })
            .collect();

        EditorWorkspaceProjection {
            revision: self.projection_revision,
            tabs,
            active_endpoint,
        }
    }

    pub(super) fn publish_workspace_projection_if_changed(&mut self, cx: &mut Context<Self>) {
        let current = self.workspace_projection();
        if !workspace_projection_content_changed(&self.last_published_projection, &current) {
            return;
        }
        self.projection_revision = self.projection_revision.saturating_add(1);
        self.last_published_projection = self.workspace_projection();
        cx.emit(FileEditorWorkspaceEvent::WorkspaceProjectionChanged);
    }

    pub(super) fn active_endpoint(&self) -> Option<&FileEndpoint> {
        self.active_endpoint.as_ref()
    }

    pub(crate) fn root_confirmation_active(&self) -> bool {
        self.confirmation.is_some()
    }

    pub(crate) fn cancel_root_confirmation(&mut self, cx: &mut Context<Self>) {
        self.cancel_confirmation(cx);
    }

    pub(super) fn confirmation(&self) -> Option<&EditorConfirmation> {
        self.confirmation.as_ref()
    }

    pub(super) fn status(&self) -> Option<String> {
        match self.status.as_ref()? {
            EditorStatus::Message(message) => Some(message.clone()),
            EditorStatus::SaveCompleted => Some(crate::locale::text("Saved").to_string()),
        }
    }

    pub(crate) fn deactivate_document(&mut self, cx: &mut Context<Self>) {
        if self.active_endpoint.is_none() {
            return;
        }
        self.clear_search_projection(cx);
        self.active_endpoint = None;
        self.publish_workspace_projection_if_changed(cx);
        cx.notify();
    }

    pub(super) fn activate(&mut self, endpoint: FileEndpoint, cx: &mut Context<Self>) {
        self.active_endpoint = Some(endpoint);
        let query = self.current_search_query(cx);
        self.sync_search_query(query, cx);
        self.publish_workspace_projection_if_changed(cx);
        cx.notify();
    }

    pub(crate) fn load_generation_for(&self, endpoint: &FileEndpoint) -> Option<u64> {
        self.tabs
            .iter()
            .find(|tab| &tab.endpoint == endpoint)
            .map(|tab| tab.load_generation)
    }

    pub(crate) fn activate_open_file(
        &mut self,
        endpoint: FileEndpoint,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.tabs.iter().any(|tab| tab.endpoint == endpoint) {
            return false;
        }
        self.activate(endpoint, cx);
        true
    }

    pub(super) fn show_find_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.active_tab().is_some_and(|tab| tab.editor.is_some()) {
            return;
        }
        let opening = !self.search_panel_mode.is_visible();
        self.search_panel_mode = self.search_panel_mode.show_find();
        if opening {
            let query = self.current_search_query(cx);
            self.sync_search_query(query, cx);
        }
        self.find_input
            .update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    pub(super) fn show_replace_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.active_tab().is_some_and(|tab| tab.editor.is_some()) {
            return;
        }
        let opening = !self.search_panel_mode.is_visible();
        self.search_panel_mode = self.search_panel_mode.show_replace();
        if opening {
            let query = self.current_search_query(cx);
            self.sync_search_query(query, cx);
        }
        self.replace_input
            .update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    pub(super) fn close_search(&mut self, cx: &mut Context<Self>) {
        if !self.search_panel_mode.is_visible() {
            return;
        }
        self.search_panel_mode = self.search_panel_mode.close();
        self.clear_search_projection(cx);
        cx.notify();
    }

    pub(super) fn search_visible(&self) -> bool {
        self.search_panel_mode.is_visible()
    }

    pub(super) fn replace_visible(&self) -> bool {
        self.search_panel_mode.shows_replace()
    }

    pub(super) fn can_replace_active(&self) -> bool {
        self.active_tab()
            .is_some_and(|tab| can_replace(tab.loading, tab.is_readonly(), tab.editor.is_some()))
    }

    pub(super) fn can_replace_match(&self) -> bool {
        self.can_replace_active()
            && self.search_error.is_none()
            && self.search_activity == SearchActivity::Idle
            && self.search_current_range.is_some()
            && self
                .search_results
                .as_ref()
                .is_some_and(|results| results.total_matches() > 0)
    }

    pub(super) fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.to_ascii_lowercase();
        if self.confirmation.is_some() {
            if key == "escape" {
                self.cancel_confirmation(cx);
            }
            cx.stop_propagation();
            return;
        }
        if is_shift_insert_paste(event) {
            let can_paste = self.active_tab().is_some_and(|tab| {
                !tab.loading
                    && !tab.is_readonly()
                    && tab.session.as_ref().is_some_and(|session| {
                        !matches!(
                            session.phase(),
                            EditorPhase::Conflict | EditorPhase::OutcomeUnknown
                        )
                    })
                    && tab.editor.is_some()
            });
            if can_paste {
                window.dispatch_action(Box::new(Paste), cx);
            }
            cx.stop_propagation();
        } else if modifiers.secondary(cx) {
            match key.as_str() {
                "s" => {
                    self.save_active(SaveResolution::CompareRevision, false, false, cx);
                    cx.stop_propagation();
                }
                "f" => {
                    self.show_find_search(window, cx);
                    cx.stop_propagation();
                }
                "h" => {
                    self.show_replace_search(window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
        } else if key == "escape" && self.search_visible() {
            self.close_search(cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn confirm_save_and_close(
        &mut self,
        endpoint: FileEndpoint,
        quit: bool,
        cx: &mut Context<Self>,
    ) {
        if self.tabs.iter().any(|tab| {
            tab.endpoint == endpoint
                && tab
                    .session
                    .as_ref()
                    .is_some_and(|session| session.phase() == EditorPhase::Conflict)
        }) {
            self.confirmation = Some(EditorConfirmation::Overwrite {
                endpoint,
                close_after_success: true,
                quit_after_success: quit,
            });
            cx.notify();
            return;
        }
        self.confirmation = None;
        self.active_endpoint = Some(endpoint.clone());
        self.publish_workspace_projection_if_changed(cx);
        self.save_endpoint(endpoint, SaveResolution::CompareRevision, true, quit, cx);
    }

    pub(super) fn confirm_discard_and_close(
        &mut self,
        endpoint: FileEndpoint,
        quit: bool,
        cx: &mut Context<Self>,
    ) {
        self.confirmation = None;
        if self.approve_workspace_group_tab(&endpoint, true, cx) {
            cx.notify();
            return;
        }
        self.remove_tab(&endpoint, cx);
        if quit || self.quit_flow {
            self.advance_quit(cx);
        }
        cx.notify();
    }

    pub(super) fn confirm_overwrite(
        &mut self,
        endpoint: FileEndpoint,
        close_after_success: bool,
        quit_after_success: bool,
        cx: &mut Context<Self>,
    ) {
        self.confirmation = None;
        self.active_endpoint = Some(endpoint.clone());
        self.publish_workspace_projection_if_changed(cx);
        self.save_endpoint(
            endpoint,
            SaveResolution::OverwriteAfterConflict,
            close_after_success,
            quit_after_success,
            cx,
        );
    }

    pub(super) fn confirm_reload(
        &mut self,
        endpoint: FileEndpoint,
        continue_quit: bool,
        close_after_readback: bool,
        cx: &mut Context<Self>,
    ) {
        self.confirmation = None;
        if continue_quit {
            self.quit_flow = true;
        }
        if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.endpoint == endpoint) {
            if close_after_readback {
                tab.close_after_readback.arm();
            } else {
                tab.close_after_readback.clear();
            }
        }
        self.active_endpoint = Some(endpoint.clone());
        self.start_load(endpoint, close_after_readback, cx);
    }

    pub(super) fn request_reload(&mut self, endpoint: FileEndpoint, cx: &mut Context<Self>) {
        let close_after_readback = self
            .tabs
            .iter()
            .find(|tab| tab.endpoint == endpoint)
            .is_some_and(|tab| tab.close_after_readback.is_pending());
        self.confirmation = Some(EditorConfirmation::Reload {
            endpoint,
            continue_quit: self.quit_flow,
            close_after_readback,
        });
        cx.notify();
    }

    pub(crate) fn request_user_reload(
        &mut self,
        endpoint: FileEndpoint,
        expected_generation: Option<u64>,
        cx: &mut Context<Self>,
    ) -> bool {
        let tab_state = self
            .tabs
            .iter()
            .find(|tab| tab.endpoint == endpoint)
            .map(|tab| {
                (
                    tab.load_generation,
                    tab.loading,
                    tab.dirty,
                    tab.editor.is_some(),
                    tab.session.as_ref().map(|session| session.phase()),
                    tab.close_after_readback.is_pending(),
                )
            });
        let Some((generation, tab_loading, tab_dirty, has_editor, phase, close_readback_pending)) =
            tab_state
        else {
            self.status = Some(EditorStatus::Message(
                crate::locale::text("The file tab is closed. Reopen it and try again.").to_string(),
            ));
            cx.notify();
            return false;
        };
        if expected_generation
            .is_some_and(|expected| !editor_tab_generation_matches(Some(generation), expected))
        {
            self.status = Some(EditorStatus::Message(
                crate::locale::text(
                    "The file tab was reloaded or reopened. Retry from the current tab.",
                )
                .to_string(),
            ));
            cx.notify();
            return false;
        }
        if !user_reload_request_is_available(
            self.confirmation.is_some(),
            self.pending_workspace_close.is_some()
                || self.pending_workspace_group_close.is_some()
                || self.quit_flow,
            tab_loading,
            self.tabs
                .iter()
                .map(|tab| tab.session.as_ref().map(|session| session.phase())),
        ) {
            self.status = Some(EditorStatus::Message(
                crate::locale::text(
                    "The editor is busy or another confirmation is pending. Finish it first.",
                )
                .to_string(),
            ));
            cx.notify();
            return false;
        }
        if clean_tab_can_reload_without_confirmation(
            phase,
            tab_dirty,
            has_editor,
            tab_loading,
            close_readback_pending,
        ) {
            self.confirm_reload(endpoint, false, false, cx);
        } else {
            self.request_reload(endpoint, cx);
        }
        true
    }

    pub(super) fn copy_file_path_for_generation(
        &mut self,
        endpoint: FileEndpoint,
        generation: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let current_generation = self
            .tabs
            .iter()
            .find(|tab| tab.endpoint == endpoint)
            .map(|tab| tab.load_generation);
        if !editor_tab_generation_matches(current_generation, generation) {
            self.status = Some(EditorStatus::Message(
                crate::locale::text("The file tab changed. Reopen the menu on the current tab.")
                    .to_string(),
            ));
            cx.notify();
            return false;
        }
        let Some(path) = editor_file_full_path(&endpoint) else {
            self.status = Some(EditorStatus::Message(
                crate::locale::text(
                    "This local path cannot be represented losslessly as clipboard text.",
                )
                .to_string(),
            ));
            cx.notify();
            return false;
        };
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(path));
        self.status = Some(EditorStatus::Message(
            crate::locale::text("Copied the full file path.").to_string(),
        ));
        cx.notify();
        true
    }

    pub(super) fn cancel_confirmation(&mut self, cx: &mut Context<Self>) {
        self.cancel_workspace_group_close(cx);
        let cancelled_readback_close = match self.confirmation.as_ref() {
            Some(EditorConfirmation::Reload {
                endpoint,
                close_after_readback: true,
                ..
            }) => Some(endpoint.clone()),
            _ => None,
        };
        let cancelled_quit = self.quit_flow
            || matches!(
                self.confirmation,
                Some(EditorConfirmation::Quit(_))
                    | Some(EditorConfirmation::Overwrite {
                        quit_after_success: true,
                        ..
                    })
            );
        if cancelled_quit {
            self.quit_flow = false;
            cx.emit(FileEditorWorkspaceEvent::QuitCancelled);
        }
        if let Some(endpoint) = cancelled_readback_close
            && let Some(tab) = self.tabs.iter_mut().find(|tab| tab.endpoint == endpoint)
        {
            tab.close_after_readback.clear();
        }
        let cancelled_workspace_close =
            self.pending_workspace_close
                .as_ref()
                .is_some_and(|pending_close| {
                    self.confirmation.as_ref().is_some_and(|confirmation| {
                        confirmation_endpoint(confirmation) == &pending_close.endpoint
                    })
                });
        if cancelled_workspace_close
            && let Some(pending_close) = self.pending_workspace_close.as_ref()
        {
            let endpoint = pending_close.endpoint.clone();
            let generation = pending_close.load_generation;
            self.resolve_workspace_close(&endpoint, generation, false, cx);
        }
        self.confirmation = None;
        cx.notify();
    }

    pub(super) fn request_overwrite(&mut self, endpoint: FileEndpoint, cx: &mut Context<Self>) {
        self.confirmation = Some(EditorConfirmation::Overwrite {
            endpoint,
            close_after_success: false,
            quit_after_success: false,
        });
        cx.notify();
    }
}

fn is_shift_insert_paste(event: &KeyDownEvent) -> bool {
    let modifiers = event.keystroke.modifiers;
    !event.prefer_character_input
        && event.keystroke.key.eq_ignore_ascii_case("insert")
        && modifiers.shift
        && !modifiers.control
        && !modifiers.alt
        && !modifiers.platform
        && !modifiers.function
}

#[cfg(test)]
#[path = "../../../tests/unit/editor_shift_insert.rs"]
mod shift_insert_tests;

impl EventEmitter<FileEditorWorkspaceEvent> for FileEditorWorkspace {}

pub(super) fn effective_readonly(file_readonly: bool, workspace_readonly: bool) -> bool {
    file_readonly || workspace_readonly
}

pub(super) fn can_replace(loading: bool, readonly: bool, has_editor: bool) -> bool {
    !loading && !readonly && has_editor
}

pub(super) fn endpoint_label(endpoint: &FileEndpoint) -> String {
    match endpoint {
        FileEndpoint::Local { path } => {
            format!("{} · {}", crate::locale::text("Local"), path.display())
        }
        FileEndpoint::Remote { path, .. } => format!("SSH · {}", path.as_str()),
        FileEndpoint::Container {
            runtime,
            container_id,
            path,
            ..
        } => format!(
            "{} · {container_id} · {}",
            container_runtime_label(*runtime),
            path.as_str()
        ),
    }
}

pub(super) fn container_runtime_label(runtime: ContainerRuntime) -> String {
    match runtime {
        ContainerRuntime::Docker => crate::locale::text("Docker").to_string(),
        ContainerRuntime::Podman => crate::locale::text("Podman").to_string(),
    }
}

pub(super) fn endpoint_title(endpoint: &FileEndpoint) -> String {
    let name = match endpoint {
        FileEndpoint::Local { path } => path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        FileEndpoint::Remote { path, .. } | FileEndpoint::Container { path, .. } => path
            .as_str()
            .rsplit('/')
            .find(|part| !part.is_empty())
            .map(str::to_owned),
    };
    name.unwrap_or_else(|| endpoint_label(endpoint))
}

pub(super) fn transition_message(error: EditorTransitionError) -> String {
    match error {
        EditorTransitionError::ReadOnly => {
            crate::locale::text("This file is read-only or incomplete and cannot be saved.")
                .to_string()
        }
        EditorTransitionError::ContentTooLarge => crate::locale::text(
            "The file exceeds the 10 MiB editing limit. Use another tool to modify it.",
        )
        .to_string(),
        EditorTransitionError::SaveInProgress => {
            crate::locale::text("This file is being saved. Wait for the save to finish.")
                .to_string()
        }
        EditorTransitionError::NothingToSave => {
            crate::locale::text("There are no unsaved changes to save.").to_string()
        }
        EditorTransitionError::ConflictResolutionRequired => crate::locale::text(
            "The file has changed. Reload it or explicitly confirm an overwrite.",
        )
        .to_string(),
        EditorTransitionError::OutcomeUnknownRequiresReload => crate::locale::text(
            "The previous save result is unknown. Reload the file before continuing.",
        )
        .to_string(),
        EditorTransitionError::OverwriteRequiresConflict => {
            crate::locale::text("Explicit overwrite is available only after a revision conflict.")
                .to_string()
        }
        EditorTransitionError::MissingPendingSave => crate::locale::text(
            "The save result does not match the current file state. Reload the file.",
        )
        .to_string(),
        EditorTransitionError::ReloadWhileSaving => {
            crate::locale::text("Wait for the save to finish before reloading this file.")
                .to_string()
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/editor_workspace_access.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/unit/editor_workspace_close_readback.rs"]
mod readback_close_tests;

#[cfg(test)]
#[path = "../../../tests/unit/editor_search_panel.rs"]
mod search_panel_tests;

#[cfg(test)]
#[path = "../../../tests/unit/editor_workspace_projection.rs"]
mod projection_tests;

pub(super) fn confirmation_endpoint(confirmation: &EditorConfirmation) -> &FileEndpoint {
    match confirmation {
        EditorConfirmation::Close(endpoint)
        | EditorConfirmation::Quit(endpoint)
        | EditorConfirmation::Reload { endpoint, .. } => endpoint,
        EditorConfirmation::Overwrite { endpoint, .. } => endpoint,
    }
}

fn user_reload_request_is_available(
    confirmation_pending: bool,
    close_or_quit_pending: bool,
    tab_loading: bool,
    tab_phases: impl IntoIterator<Item = Option<EditorPhase>>,
) -> bool {
    !confirmation_pending
        && !close_or_quit_pending
        && !tab_loading
        && !tab_phases
            .into_iter()
            .any(|phase| phase == Some(EditorPhase::Saving))
}

fn clean_tab_can_reload_without_confirmation(
    phase: Option<EditorPhase>,
    dirty: bool,
    has_editor: bool,
    loading: bool,
    close_readback_pending: bool,
) -> bool {
    phase == Some(EditorPhase::Ready) && !dirty && has_editor && !loading && !close_readback_pending
}

fn editor_tab_generation_matches(current_generation: Option<u64>, requested: u64) -> bool {
    current_generation == Some(requested)
}

fn editor_file_full_path(endpoint: &FileEndpoint) -> Option<String> {
    match endpoint {
        FileEndpoint::Local { path } => path.to_str().map(str::to_owned),
        FileEndpoint::Remote { path, .. } | FileEndpoint::Container { path, .. } => {
            Some(path.as_str().to_owned())
        }
    }
}

fn workspace_projection_content_changed(
    previous: &EditorWorkspaceProjection,
    current: &EditorWorkspaceProjection,
) -> bool {
    previous.tabs != current.tabs || previous.active_endpoint != current.active_endpoint
}

fn take_workspace_close_cancellation(
    pending_close: &mut Option<PendingWorkspaceClose>,
) -> Option<FileEditorWorkspaceEvent> {
    let owner = pending_close.as_ref()?;
    let endpoint = owner.endpoint.clone();
    let generation = owner.load_generation;
    take_workspace_close_resolution(pending_close, &endpoint, generation, false)
}

fn take_workspace_close_resolution(
    pending_close: &mut Option<PendingWorkspaceClose>,
    endpoint: &FileEndpoint,
    generation: Option<u64>,
    closed: bool,
) -> Option<FileEditorWorkspaceEvent> {
    let event = pending_close
        .as_ref()?
        .resolution(endpoint, generation, closed)?;
    *pending_close = None;
    Some(event)
}

#[cfg(test)]
#[path = "../../../tests/unit/editor_workspace_navigation.rs"]
mod workspace_navigation_tests;
