//! Command history, snippets, workflows and suggestions panel.

use std::{collections::HashSet, fmt, sync::Arc};

use gpui_kit::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, SharedString, Subscription,
    Window,
    component::{
        input::{InputEvent, InputState, TextareaState},
        searchable_list::SearchableListItem,
        select::{SelectEvent, SelectState},
    },
};
use dustterm_application::{
    AppError, ApplicationTaskExecutor,
    commands::{
        BroadcastExecutionResult, BroadcastSessionBinding, CommandExecutionReceipt,
        CommandsService, SnippetCatalogCursor, SnippetCatalogSection, SnippetExecutionService,
        SnippetTransferFileService, VersionedCommandDefinition, WorkflowExecution,
        WorkflowExecutionControl, WorkflowExecutionRequest, WorkflowProgressEvent,
        WorkflowProgressPublisher, WorkflowRunProgress, WorkflowStepExecution,
    },
    configuration_directory::ConfigurationDirectoryService,
    preferences::{ConfigurationValidationService, ThemeMode},
    sessions::{CommandBlockId, UiSessionBinding},
};
use dustterm_domain::{
    commands::{
        BroadcastAnalysis, BroadcastTarget, CommandHistoryEntry, CommandHistoryTarget,
        CommandSuggestionCandidate, CommandSuggestionRequest, CommandWorkflow, CommandWorkflowStep,
        SnippetCatalogItem, SnippetCatalogOrigin, SnippetContextBinding, SnippetContextBindingKind,
        SnippetDefaultAction, SnippetDefinition, SnippetPreferenceKey, SnippetRisk, SnippetScope,
        SnippetVariable, SnippetVariableKind, SnippetVariableRenderStrategy,
        SuggestionProviderKind, SuggestionQueryMode, WorkflowListRequest, WorkflowRun,
        WorkflowRunState, WorkflowStepState,
    },
    identity::{PaneId, SessionId},
    sessions::{SessionInfo, SessionOwner, SessionTarget},
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

pub mod inline_suggestions;

#[path = "commands/configuration_watch.rs"]
mod configuration_watch;
#[path = "commands/history_query.rs"]
mod history_query;
#[path = "commands/logs.rs"]
mod logs;
#[path = "commands/render.rs"]
mod render;
#[path = "commands/send_state.rs"]
mod send_state;
#[path = "commands/snippet_browser.rs"]
mod snippet_browser;
#[path = "commands/snippet_fill.rs"]
mod snippet_fill;
#[path = "commands/snippet_transfer_ui.rs"]
mod snippet_transfer_ui;
#[path = "commands/workflow_editor.rs"]
mod workflow_editor;

use send_state::{SendOperationKind, SendOperationState, SendOperationToken};

pub(crate) use logs::{
    LogsPanelTab, LogsRecordingEvent, LogsTerminalFillCompleted,
    format_byte_size as format_byte_size_label,
};
pub use logs::{LogsTarget, LogsView};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandsSection {
    History,
    Snippets,
    Workflows,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct WorkflowUnknownReview {
    pub(super) run_id: String,
    pub(super) target: String,
    pub(super) step_title: String,
    acknowledged: bool,
}

impl WorkflowUnknownReview {
    pub(super) fn blocks_new_run(&self) -> bool {
        !self.acknowledged
    }

    fn acknowledge(&mut self) -> bool {
        if self.acknowledged {
            return false;
        }
        self.acknowledged = true;
        true
    }
}

pub(super) struct SnippetVariableInput {
    pub id: u64,
    pub variable: SnippetVariable,
    pub name: Entity<InputState>,
    pub label: Entity<InputState>,
    pub description: Entity<InputState>,
    pub default_value: Entity<InputState>,
    pub suggestions: Entity<InputState>,
    pub validation: Entity<InputState>,
    pub input: Entity<InputState>,
    pub kind_select: Entity<SelectState<Vec<SnippetVariableKindOption>>>,
    pub render_strategy_select: Entity<SelectState<Vec<SnippetVariableRenderStrategyOption>>>,
    _kind_subscription: Subscription,
    _render_strategy_subscription: Subscription,
    _input_subscription: Subscription,
}

#[derive(Clone)]
pub(super) struct SnippetVariableKindOption {
    kind: SnippetVariableKind,
    label: SharedString,
}

impl SearchableListItem for SnippetVariableKindOption {
    type Value = SnippetVariableKind;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.kind
    }
}

#[derive(Clone)]
pub(super) struct SnippetVariableRenderStrategyOption {
    strategy: SnippetVariableRenderStrategy,
    label: SharedString,
}

impl SearchableListItem for SnippetVariableRenderStrategyOption {
    type Value = SnippetVariableRenderStrategy;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.strategy
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SnippetEditorSelection {
    Scope(SnippetScope),
    Risk(SnippetRisk),
    DefaultAction(SnippetDefaultAction),
    ContextBinding(SnippetContextBindingKind),
}

#[derive(Clone)]
pub(super) struct SnippetEditorSelectionOption {
    selection: SnippetEditorSelection,
    label: SharedString,
}

impl SearchableListItem for SnippetEditorSelectionOption {
    type Value = SnippetEditorSelection;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.selection
    }
}

fn snippet_scope_options() -> Vec<SnippetEditorSelectionOption> {
    [
        (SnippetScope::Any, "Any"),
        (SnippetScope::Local, "Local"),
        (SnippetScope::Ssh, "SSH"),
    ]
    .into_iter()
    .map(|(scope, en_us)| SnippetEditorSelectionOption {
        selection: SnippetEditorSelection::Scope(scope),
        label: crate::locale::text(en_us),
    })
    .collect()
}

fn snippet_risk_options() -> Vec<SnippetEditorSelectionOption> {
    [
        (SnippetRisk::Inspect, "Read-only inspection"),
        (SnippetRisk::Change, "May change state"),
        (SnippetRisk::Destructive, "Destructive"),
        (SnippetRisk::Unknown, "Unknown"),
    ]
    .into_iter()
    .map(|(risk, en_us)| SnippetEditorSelectionOption {
        selection: SnippetEditorSelection::Risk(risk),
        label: crate::locale::text(en_us),
    })
    .collect()
}

fn snippet_default_action_options() -> Vec<SnippetEditorSelectionOption> {
    [
        (SnippetDefaultAction::Insert, "Insert into terminal"),
        (SnippetDefaultAction::Run, "Confirm before running"),
    ]
    .into_iter()
    .map(|(action, en_us)| SnippetEditorSelectionOption {
        selection: SnippetEditorSelection::DefaultAction(action),
        label: crate::locale::text(en_us),
    })
    .collect()
}

fn snippet_context_binding_options() -> Vec<SnippetEditorSelectionOption> {
    [
        (SnippetContextBindingKind::Global, "Global"),
        (SnippetContextBindingKind::Workspace, "Workspace"),
        (SnippetContextBindingKind::Host, "Host"),
        (SnippetContextBindingKind::HostGroup, "Host group"),
    ]
    .into_iter()
    .map(|(kind, en_us)| SnippetEditorSelectionOption {
        selection: SnippetEditorSelection::ContextBinding(kind),
        label: crate::locale::text(en_us),
    })
    .collect()
}

pub(super) struct SnippetContextBindingInput {
    pub binding: SnippetContextBinding,
    pub target_id: Entity<InputState>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct SnippetDraftValues {
    pub title: String,
    pub command: String,
    pub description: Option<String>,
    pub tags: Vec<String>,
    pub sort_order: i64,
    pub scope: SnippetScope,
    pub category: Option<String>,
    pub risk: SnippetRisk,
    pub default_action: SnippetDefaultAction,
    pub variables: Vec<SnippetVariable>,
    pub context_bindings: Vec<SnippetContextBinding>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum EditorTransition {
    New,
    NewFromCommand(String),
    Open(String),
    OpenKey(SnippetPreferenceKey),
    PreviewKey(SnippetPreferenceKey),
    Delete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnippetEditorVisibilityChanged {
    pub open: bool,
    pub focus_command_draft: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SnippetHostMoveRequested {
    Center,
    ToolRail,
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct SnippetCommandBlockSource {
    pub(crate) binding: UiSessionBinding,
    pub(crate) block_id: CommandBlockId,
    pub(crate) session_generation: u64,
    pub(crate) capture_revision: Option<u64>,
    pub(crate) command: String,
}

impl fmt::Debug for SnippetCommandBlockSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SnippetCommandBlockSource")
            .field("binding", &self.binding)
            .field("block_id", &self.block_id)
            .field("session_generation", &self.session_generation)
            .field("capture_revision", &self.capture_revision)
            .field("command", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SnippetCurrentCommandRequested {
    pub(crate) request_id: u64,
    pub(crate) source: SnippetCommandBlockSource,
}

#[derive(Clone, Debug)]
pub(crate) struct SnippetTerminalFillCompleted {
    pub(crate) binding: UiSessionBinding,
    pub(crate) snippet_fill_generation: u64,
    pub(crate) session_view_generation: u64,
    pub(crate) expected_focus: Option<FocusHandle>,
    pub(crate) snippet_editor_generation: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CommandsTargetPresentation {
    pub binding: UiSessionBinding,
    pub label: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CommandsConfigurationActions {
    directory: Option<String>,
    validator_command: Option<String>,
}

impl CommandsConfigurationActions {
    pub(crate) fn new(directory: Option<String>, validator_command: Option<String>) -> Self {
        Self {
            directory,
            validator_command,
        }
    }
}

impl CommandsTargetPresentation {
    pub(super) fn label_for_binding<'a>(
        &'a self,
        binding: Option<&UiSessionBinding>,
    ) -> Option<&'a str> {
        (binding == Some(&self.binding)).then_some(self.label.as_str())
    }
}

struct CommandSubmissionSnapshot {
    session_id: SessionId,
    binding: UiSessionBinding,
    session_generation: u64,
    operation_token: SendOperationToken,
    command: String,
}

pub(super) struct WorkflowStepEditor {
    pub definition: CommandWorkflowStep,
    pub title: Entity<InputState>,
    pub command: Entity<TextareaState>,
}

pub struct CommandsView {
    pub(super) commands: Arc<CommandsService>,
    pub(super) executor: ApplicationTaskExecutor,
    pub(super) configuration_validation: Option<ConfigurationValidationService>,
    pub(super) configuration_directory: Option<ConfigurationDirectoryService>,
    pub(super) configuration_actions: CommandsConfigurationActions,
    pub(super) snippet_transfer_files: Option<SnippetTransferFileService>,
    pub(super) snippet_execution: Option<Arc<SnippetExecutionService>>,
    pub(super) session_id: Option<SessionId>,
    pub(super) session_info: Option<SessionInfo>,
    pub(super) theme_mode: ThemeMode,
    pub(super) compact_layout: bool,
    pub(super) compact_detail: Option<CommandsSection>,
    pub(super) section: CommandsSection,
    pub(super) history_query: Entity<InputState>,
    pub(super) command_input: Entity<InputState>,
    pub(super) snippet_title: Entity<InputState>,
    pub(super) snippet_query: Entity<InputState>,
    pub(super) snippet_catalog_focus: FocusHandle,
    pub(super) snippet_manager_focus: FocusHandle,
    pub(super) snippet_query_subscription: Option<Subscription>,
    pub(super) snippet_command_subscription: Option<Subscription>,
    pub(super) snippet_command: Entity<TextareaState>,
    pub(super) workflow_title: Entity<InputState>,
    pub(super) snippet_description: Entity<InputState>,
    pub(super) snippet_tags: Entity<InputState>,
    pub(super) snippet_category: Entity<InputState>,
    pub(super) snippet_sort_order: Entity<InputState>,
    pub(super) snippet_scope: SnippetScope,
    pub(super) snippet_scope_select: Entity<SelectState<Vec<SnippetEditorSelectionOption>>>,
    pub(super) snippet_risk: SnippetRisk,
    pub(super) snippet_risk_select: Entity<SelectState<Vec<SnippetEditorSelectionOption>>>,
    pub(super) snippet_default_action: SnippetDefaultAction,
    pub(super) snippet_default_action_select:
        Entity<SelectState<Vec<SnippetEditorSelectionOption>>>,
    pub(super) snippet_context_select: Entity<SelectState<Vec<SnippetEditorSelectionOption>>>,
    snippet_editor_select_subscriptions: Vec<Subscription>,
    pub(super) snippet_context_bindings: Vec<SnippetContextBindingInput>,
    pub(super) workflow_steps: Vec<WorkflowStepEditor>,
    pub(super) history: Vec<CommandHistoryEntry>,
    pub(super) snippet_catalog_section: SnippetCatalogSection,
    pub(super) snippet_page_items: Vec<SnippetCatalogItem>,
    pub(super) snippet_total_count: usize,
    pub(super) snippet_next_cursor: Option<SnippetCatalogCursor>,
    pub(super) snippet_page_loaded_section: Option<SnippetCatalogSection>,
    pub(super) snippet_page_loaded_query: Option<String>,
    pub(super) snippet_page_error: Option<String>,
    pub(super) snippet_page_retry_cursor: Option<SnippetCatalogCursor>,
    pub(super) snippet_page_loading: bool,
    pub(super) snippet_page_generation: u64,
    pub(super) snippet_query_generation: u64,
    pub(super) snippet_page_cancellation: Option<CancellationToken>,
    pub(super) snippet_favorite_pending: HashSet<SnippetPreferenceKey>,
    snippet_favorite_errors: Vec<(SnippetPreferenceKey, String)>,
    snippet_inline_preview: snippet_browser::SnippetInlinePreview,
    pub(super) snippet_focused_index: Option<usize>,
    pub(super) snippet_validation_attempted: bool,
    pub(super) snippet_editor_status: Option<String>,
    pub(super) snippet_manager_status: Option<String>,
    pub(super) pending_workflow_quick_run: Option<String>,
    pub(super) snippet_copy_generation: u64,
    pub(super) snippet_copy_cancellation: Option<CancellationToken>,
    pending_builtin_copy: Option<snippet_browser::PendingBuiltinSnippetCopy>,
    snippet_import_review: Option<snippet_transfer_ui::SnippetImportReview>,
    pub(super) snippet_transfer_busy: bool,
    pub(super) snippet_transfer_generation: u64,
    pub(super) snippet_transfer_cancellation: Option<CancellationToken>,
    pub(super) snippet_library_manager_open: bool,
    pub(super) snippet_validation_running: bool,
    pub(super) snippet_directory_request_pending: bool,
    pub(super) snippet_manager_generation: u64,
    pub(super) snippet_manager_cancellation: Option<CancellationToken>,
    pub(super) snippet_usage_clear_confirm: bool,
    pub(super) snippet_usage_clear_running: bool,
    pub(super) snippet_usage_clear_generation: u64,
    pub(super) snippet_history_target: Option<LogsTarget>,
    pub(super) snippet_history_entries: Vec<CommandHistoryEntry>,
    pub(super) snippet_history_loading: bool,
    pub(super) snippet_history_loaded: bool,
    pub(super) snippet_history_generation: u64,
    pub(super) snippet_history_cancellation: Option<CancellationToken>,
    pub(super) workflows: Vec<CommandWorkflow>,
    pub(super) workflows_loaded: bool,
    pub(super) ui_sessions: Vec<SessionInfo>,
    pub(super) suggestions: Vec<CommandSuggestionCandidate>,
    pub(super) selected_snippet: Option<VersionedCommandDefinition<SnippetDefinition>>,
    pub(super) selected_snippet_sensitive: bool,
    pub(super) snippet_editor_open: bool,
    pub(super) snippet_editor_generation: u64,
    pub(super) selected_workflow: Option<VersionedCommandDefinition<CommandWorkflow>>,
    pub(super) snippet_variables: Vec<SnippetVariableInput>,
    snippet_variable_id: u64,
    pub(super) snippet_is_new: bool,
    pub(super) snippet_new_from_command: bool,
    pub(super) workflow_is_new: bool,
    pub(super) snippet_saving: bool,
    pub(super) workflow_saving: bool,
    pub(super) workflow_loading: bool,
    pub(super) workflow_deleting: bool,
    pub(super) snippet_generation: u64,
    pub(super) snippet_fill_generation: u64,
    snippet_terminal_fill: snippet_fill::TerminalFillState,
    pending_snippet_run: Option<snippet_fill::PendingSnippetRun>,
    pub(super) workflow_editor_generation: u64,
    pub(super) workflow_delete_generation: u64,
    pub(super) pending_snippet_transition: Option<EditorTransition>,
    pub(super) pending_workflow_transition: Option<EditorTransition>,
    pub(super) confirm_snippet_delete: bool,
    pub(super) confirm_workflow_delete: bool,
    pub(super) workflow_run: Option<WorkflowRun>,
    pub(super) workflow_binding: Option<UiSessionBinding>,
    pub(super) workflow_session_info: Option<SessionInfo>,
    pub(super) workflow_attempts: Vec<WorkflowStepExecution>,
    pub(super) workflow_control: Option<WorkflowExecutionControl>,
    pub(super) workflow_running: bool,
    pub(super) workflow_progress: Option<WorkflowRunProgress>,
    pub(super) workflow_unknown_review: Option<WorkflowUnknownReview>,
    pub(super) pending_broadcast:
        Option<(String, Vec<BroadcastTarget>, Vec<BroadcastSessionBinding>)>,
    pub(super) broadcast_control: Option<CancellationToken>,
    pub(super) record_command: bool,
    pub(super) confirm_clear_history: bool,
    pub(super) configuration_conflict: Option<String>,
    pub(super) loading: bool,
    pub(super) loading_includes_workflows: bool,
    send_operation: SendOperationState,
    pub(super) command_send_cancellation: Option<CancellationToken>,
    pub(super) status: Option<String>,
    panel_status_slot: ReadStatusSlot,
    history_status_slot: ReadStatusSlot,
    pub(super) session_view_generation: u64,
    pub(super) ui_session_binding: Option<UiSessionBinding>,
    pub(super) target_presentation: Option<CommandsTargetPresentation>,
    pub(super) snippet_command_source: Option<SnippetCommandBlockSource>,
    snippet_command_request_generation: u64,
    pending_snippet_command_request: Option<u64>,
    history_read: history_query::HistoryReadState,
    pub(super) panel_generation: u64,
    pub(super) suggestion_generation: u64,
    pub(super) suggestion_cancellation: Option<CancellationToken>,
    pub(super) workflow_generation: u64,
}

impl EventEmitter<SnippetCurrentCommandRequested> for CommandsView {}
impl EventEmitter<SnippetHostMoveRequested> for CommandsView {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PanelReload {
    Session,
    Catalogs,
}

type PanelLoad = (
    Option<Result<SessionInfo, AppError>>,
    Result<Vec<CommandHistoryEntry>, AppError>,
    Option<Result<Vec<CommandWorkflow>, AppError>>,
    Result<Vec<SessionInfo>, AppError>,
);

#[derive(Default)]
struct ReadStatusSlot {
    owned: Option<String>,
}

impl ReadStatusSlot {
    fn publish(&mut self, status: &mut Option<String>, message: String) {
        *status = Some(message.clone());
        self.owned = Some(message);
    }

    fn settle(&mut self, status: &mut Option<String>, fallback: Option<String>) {
        if status.as_deref() == self.owned.as_deref() {
            *status = fallback.clone();
        }
        self.owned = fallback.filter(|fallback| status.as_deref() == Some(fallback.as_str()));
    }

    fn replace(&mut self, status: &mut Option<String>) {
        *status = None;
        self.owned = None;
    }
}

fn settle_panel_load_status(
    status: &mut Option<String>,
    errors: Vec<String>,
    conflict: Option<String>,
    slot: &mut ReadStatusSlot,
) {
    if errors.is_empty() {
        slot.settle(status, conflict);
    } else {
        slot.publish(status, errors.join("; "));
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HistoryReloadStatusPolicy {
    Replace,
    Settle,
}

impl CommandsView {
    pub(crate) fn window_transfer_blocked(&self, cx: &mut Context<Self>) -> bool {
        self.snippet_draft_is_dirty(cx)
            || self.workflow_draft_is_dirty(cx)
            || !self.command_input.read(cx).value().is_empty()
            || self.snippet_editor_open
            || self.snippet_saving
            || self.workflow_saving
            || self.confirm_workflow_delete
            || self.workflow_loading
            || self.workflow_deleting
            || self.workflow_running
            || self.workflow_unknown_review.is_some()
            || self.pending_snippet_transition.is_some()
            || self.pending_workflow_transition.is_some()
            || self.pending_snippet_run.is_some()
            || self.pending_builtin_copy.is_some()
            || self.snippet_import_review.is_some()
            || self.snippet_transfer_busy
            || self.snippet_validation_running
            || self.snippet_directory_request_pending
            || self.snippet_usage_clear_running
            || !self.snippet_favorite_pending.is_empty()
            || self.snippet_copy_cancellation.is_some()
            || self.snippet_terminal_fill.cancellation.is_some()
            || self.snippet_terminal_fill.unknown_target.is_some()
            || self.pending_snippet_command_request.is_some()
            || self.pending_broadcast.is_some()
            || self.broadcast_control.is_some()
            || self.send_operation.active.is_some()
            || self.configuration_conflict.is_some()
    }

    pub fn new(
        commands: Arc<CommandsService>,
        executor: ApplicationTaskExecutor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let configuration_subscription = commands.subscribe_configuration_changes();
        let history_query = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text("Search command history"))
        });
        let command_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text("Enter a command…"))
        });
        let snippet_title = cx
            .new(|cx| InputState::new(window, cx).placeholder(crate::locale::text("Snippet name")));
        let snippet_query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(crate::locale::text("Search names, commands, or tags"))
        });
        let snippet_catalog_focus = cx.focus_handle().tab_stop(true);
        let snippet_manager_focus = cx.focus_handle().tab_stop(true);
        let snippet_command = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(crate::locale::text(
                    "Command template; variables use {{name}}",
                ))
                .auto_grow(3, 8)
        });
        let workflow_title = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text("Workflow name"))
        });
        let snippet_description = cx
            .new(|cx| InputState::new(window, cx).placeholder(crate::locale::text("Description")));
        let snippet_tags = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text("Comma-separated tags"))
        });
        let snippet_category =
            cx.new(|cx| InputState::new(window, cx).placeholder(crate::locale::text("Category")));
        let snippet_sort_order =
            cx.new(|cx| InputState::new(window, cx).placeholder(crate::locale::text("Sort order")));
        let snippet_scope_select =
            cx.new(|cx| SelectState::new(snippet_scope_options(), None, window, cx));
        let snippet_risk_select =
            cx.new(|cx| SelectState::new(snippet_risk_options(), None, window, cx));
        let snippet_default_action_select =
            cx.new(|cx| SelectState::new(snippet_default_action_options(), None, window, cx));
        let snippet_context_select =
            cx.new(|cx| SelectState::new(snippet_context_binding_options(), None, window, cx));
        snippet_scope_select.update(cx, |select, cx| {
            select.set_selected_value(
                &SnippetEditorSelection::Scope(SnippetScope::Any),
                window,
                cx,
            );
        });
        snippet_risk_select.update(cx, |select, cx| {
            select.set_selected_value(
                &SnippetEditorSelection::Risk(SnippetRisk::Unknown),
                window,
                cx,
            );
        });
        snippet_default_action_select.update(cx, |select, cx| {
            select.set_selected_value(
                &SnippetEditorSelection::DefaultAction(SnippetDefaultAction::Insert),
                window,
                cx,
            );
        });
        snippet_context_select.update(cx, |select, cx| {
            select.set_selected_value(
                &SnippetEditorSelection::ContextBinding(SnippetContextBindingKind::Global),
                window,
                cx,
            );
        });
        let mut view = Self {
            commands,
            executor,
            configuration_validation: None,
            configuration_directory: None,
            configuration_actions: CommandsConfigurationActions::default(),
            snippet_transfer_files: None,
            snippet_execution: None,
            session_id: None,
            session_info: None,
            theme_mode: ThemeMode::System,
            compact_layout: false,
            compact_detail: None,
            section: CommandsSection::History,
            history_query,
            command_input,
            snippet_title,
            snippet_query,
            snippet_catalog_focus,
            snippet_manager_focus,
            snippet_query_subscription: None,
            snippet_command_subscription: None,
            snippet_command,
            workflow_title,
            snippet_description,
            snippet_tags,
            snippet_category,
            snippet_sort_order,
            snippet_scope: SnippetScope::Any,
            snippet_scope_select,
            snippet_risk: SnippetRisk::Unknown,
            snippet_risk_select,
            snippet_default_action: SnippetDefaultAction::Insert,
            snippet_default_action_select,
            snippet_context_select,
            snippet_editor_select_subscriptions: Vec::new(),
            snippet_context_bindings: Vec::new(),
            workflow_steps: Vec::new(),
            history: Vec::new(),
            snippet_catalog_section: SnippetCatalogSection::Common,
            snippet_page_items: Vec::new(),
            snippet_total_count: 0,
            snippet_next_cursor: None,
            snippet_page_loaded_section: None,
            snippet_page_loaded_query: None,
            snippet_page_error: None,
            snippet_page_retry_cursor: None,
            snippet_page_loading: false,
            snippet_page_generation: 0,
            snippet_query_generation: 0,
            snippet_page_cancellation: None,
            snippet_favorite_pending: HashSet::new(),
            snippet_favorite_errors: Vec::new(),
            snippet_inline_preview: snippet_browser::SnippetInlinePreview::Collapsed,
            snippet_focused_index: None,
            snippet_validation_attempted: false,
            snippet_editor_status: None,
            snippet_manager_status: None,
            pending_workflow_quick_run: None,
            snippet_copy_generation: 0,
            snippet_copy_cancellation: None,
            pending_builtin_copy: None,
            snippet_import_review: None,
            snippet_transfer_busy: false,
            snippet_transfer_generation: 0,
            snippet_transfer_cancellation: None,
            snippet_library_manager_open: false,
            snippet_validation_running: false,
            snippet_directory_request_pending: false,
            snippet_manager_generation: 0,
            snippet_manager_cancellation: None,
            snippet_usage_clear_confirm: false,
            snippet_usage_clear_running: false,
            snippet_usage_clear_generation: 0,
            snippet_history_target: None,
            snippet_history_entries: Vec::new(),
            snippet_history_loading: false,
            snippet_history_loaded: false,
            snippet_history_generation: 0,
            snippet_history_cancellation: None,
            workflows: Vec::new(),
            workflows_loaded: false,
            ui_sessions: Vec::new(),
            suggestions: Vec::new(),
            selected_snippet: None,
            selected_snippet_sensitive: false,
            snippet_editor_open: false,
            snippet_editor_generation: 0,
            selected_workflow: None,
            snippet_variables: Vec::new(),
            snippet_variable_id: 0,
            snippet_is_new: false,
            snippet_new_from_command: false,
            workflow_is_new: false,
            snippet_saving: false,
            workflow_saving: false,
            workflow_loading: false,
            workflow_deleting: false,
            snippet_generation: 0,
            snippet_fill_generation: 0,
            snippet_terminal_fill: Default::default(),
            pending_snippet_run: None,
            workflow_editor_generation: 0,
            workflow_delete_generation: 0,
            pending_snippet_transition: None,
            pending_workflow_transition: None,
            confirm_snippet_delete: false,
            confirm_workflow_delete: false,
            workflow_run: None,
            workflow_binding: None,
            workflow_session_info: None,
            workflow_attempts: Vec::new(),
            workflow_control: None,
            workflow_running: false,
            workflow_progress: None,
            workflow_unknown_review: None,
            pending_broadcast: None,
            broadcast_control: None,
            record_command: true,
            confirm_clear_history: false,
            loading: false,
            loading_includes_workflows: false,
            send_operation: SendOperationState::default(),
            command_send_cancellation: None,
            status: None,
            panel_status_slot: ReadStatusSlot::default(),
            history_status_slot: ReadStatusSlot::default(),
            configuration_conflict: None,
            session_view_generation: 0,
            ui_session_binding: None,
            target_presentation: None,
            snippet_command_source: None,
            snippet_command_request_generation: 0,
            pending_snippet_command_request: None,
            history_read: history_query::HistoryReadState::default(),
            panel_generation: 0,
            suggestion_generation: 0,
            suggestion_cancellation: None,
            workflow_generation: 0,
        };
        let scope_select = view.snippet_scope_select.clone();
        let risk_select = view.snippet_risk_select.clone();
        let action_select = view.snippet_default_action_select.clone();
        let context_select = view.snippet_context_select.clone();
        view.snippet_editor_select_subscriptions = vec![
            cx.subscribe_in(
                &scope_select,
                window,
                |view, _, event: &SelectEvent<Vec<SnippetEditorSelectionOption>>, window, cx| {
                    if let SelectEvent::Confirm(Some(SnippetEditorSelection::Scope(scope))) = event
                    {
                        view.set_snippet_scope(*scope, cx);
                        view.sync_snippet_editor_selects(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &risk_select,
                window,
                |view, _, event: &SelectEvent<Vec<SnippetEditorSelectionOption>>, window, cx| {
                    if let SelectEvent::Confirm(Some(SnippetEditorSelection::Risk(risk))) = event {
                        view.set_snippet_risk(*risk, cx);
                        view.sync_snippet_editor_selects(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &action_select,
                window,
                |view, _, event: &SelectEvent<Vec<SnippetEditorSelectionOption>>, window, cx| {
                    if let SelectEvent::Confirm(Some(SnippetEditorSelection::DefaultAction(
                        action,
                    ))) = event
                    {
                        view.set_snippet_default_action(*action, cx);
                        view.sync_snippet_editor_selects(window, cx);
                    }
                },
            ),
            cx.subscribe_in(
                &context_select,
                window,
                |view, _, event: &SelectEvent<Vec<SnippetEditorSelectionOption>>, window, cx| {
                    if let SelectEvent::Confirm(Some(SnippetEditorSelection::ContextBinding(
                        kind,
                    ))) = event
                    {
                        view.set_snippet_context_binding_selection(*kind, window, cx);
                    }
                },
            ),
        ];
        let query_entity = view.snippet_query.clone();
        view.snippet_query_subscription = Some(cx.subscribe_in(
            &query_entity,
            window,
            |view, input, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    let query = input.read(cx).value().to_string();
                    view.schedule_snippet_query(query, cx);
                }
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false,
                } => {
                    if view.snippet_focused_index.is_none() && !view.snippet_page_items.is_empty() {
                        view.snippet_focused_index = Some(0);
                    }
                    view.activate_focused_snippet(window, cx);
                }
                _ => {}
            },
        ));
        let snippet_command_entity = view.snippet_command.clone();
        view.snippet_command_subscription = Some(cx.subscribe_in(
            &snippet_command_entity,
            window,
            |view, input, event: &InputEvent, window, cx| {
                if view.compact_layout && matches!(event, InputEvent::Change) {
                    let command = input.read(cx).text().to_string();
                    view.sync_snippet_template_variables(&command, window, cx);
                }
            },
        ));
        view.load_snippet_page(None, cx);
        if let Some(subscription) = configuration_subscription {
            view.watch_configuration_changes(subscription, window, cx);
        }
        view
    }

    pub fn with_configuration_validation(
        mut self,
        service: ConfigurationValidationService,
    ) -> Self {
        self.configuration_validation = Some(service);
        self
    }

    pub fn with_configuration_directory(mut self, service: ConfigurationDirectoryService) -> Self {
        self.configuration_directory = Some(service);
        self
    }

    pub fn with_snippet_transfer_files(mut self, service: SnippetTransferFileService) -> Self {
        self.snippet_transfer_files = Some(service);
        self
    }

    pub fn with_snippet_execution_service(mut self, service: SnippetExecutionService) -> Self {
        self.snippet_execution = Some(Arc::new(service));
        self
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        self.theme_mode = mode;
        cx.notify();
    }

    pub fn refresh_locale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let compact = self.compact_layout;
        self.history_query.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Search command history"), window, cx)
        });
        self.command_input.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Enter a command…"), window, cx)
        });
        self.snippet_title.update(cx, |input, cx| {
            input.set_placeholder(
                if compact {
                    SharedString::default()
                } else {
                    crate::locale::text("Snippet name")
                },
                window,
                cx,
            )
        });
        self.snippet_query.update(cx, |input, cx| {
            input.set_placeholder(
                crate::locale::text("Search names, commands, or tags"),
                window,
                cx,
            )
        });
        self.snippet_command.update(cx, |input, cx| {
            input.set_placeholder(
                if compact {
                    SharedString::default()
                } else {
                    crate::locale::text("Command template; variables use {{name}}")
                },
                window,
                cx,
            )
        });
        self.workflow_title.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Workflow name"), window, cx)
        });
        self.snippet_description.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Description"), window, cx)
        });
        self.snippet_tags.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Comma-separated tags"), window, cx)
        });
        self.snippet_category.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Category"), window, cx)
        });
        self.snippet_sort_order.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Sort order"), window, cx)
        });

        for variable in &self.snippet_variables {
            variable.description.update(cx, |input, cx| {
                input.set_placeholder(
                    crate::locale::text("Describe what this variable is for"),
                    window,
                    cx,
                )
            });
            variable.default_value.update(cx, |input, cx| {
                input.set_placeholder(crate::locale::text("Default value (optional)"), window, cx)
            });
            variable.suggestions.update(cx, |input, cx| {
                input.set_placeholder(
                    crate::locale::text("For example: dev, staging, prod"),
                    window,
                    cx,
                )
            });
            variable.validation.update(cx, |input, cx| {
                input.set_placeholder(
                    crate::locale::text("Safe subset only; checked on save"),
                    window,
                    cx,
                )
            });
            variable.input.update(cx, |input, cx| {
                input.set_placeholder(crate::locale::text("Runtime value"), window, cx)
            });
        }

        for step in &self.workflow_steps {
            step.command.update(cx, |input, cx| {
                input.set_placeholder(
                    crate::locale::text(
                        "Full shell script; preserves newlines, quotes, and heredocs",
                    ),
                    window,
                    cx,
                )
            });
        }
        cx.notify();
    }

    pub fn set_compact_layout(
        &mut self,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.compact_layout == compact {
            return;
        }
        self.compact_layout = compact;
        self.refresh_locale(window, cx);
        cx.notify();
    }

    pub(super) fn show_compact_detail(&mut self, section: CommandsSection, cx: &mut Context<Self>) {
        if !matches!(
            section,
            CommandsSection::Snippets | CommandsSection::Workflows
        ) || self.compact_detail == Some(section)
        {
            return;
        }
        self.compact_detail = Some(section);
        cx.notify();
    }

    pub(super) fn back_to_compact_list(&mut self, cx: &mut Context<Self>) {
        let transition_blocked = match self.compact_detail {
            Some(CommandsSection::Snippets) => {
                self.snippet_saving
                    || self.confirm_snippet_delete
                    || self.pending_snippet_transition.is_some()
            }
            Some(CommandsSection::Workflows) => {
                self.workflow_saving
                    || self.workflow_loading
                    || self.workflow_deleting
                    || self.workflow_run_blocks_editor()
                    || self.confirm_workflow_delete
                    || self.pending_workflow_transition.is_some()
            }
            Some(CommandsSection::History) | None => false,
        };
        if transition_blocked {
            self.status = Some(command_message(
                "Finish the pending editor decision before returning to the list",
            ));
            cx.notify();
            return;
        }
        if self.compact_detail == Some(CommandsSection::Snippets) {
            self.set_snippet_editor_open(false, cx);
        }
        if self.compact_detail.take().is_some() {
            cx.notify();
        }
    }

    pub fn select_section(&mut self, section: CommandsSection, cx: &mut Context<Self>) {
        if self.section == section {
            return;
        }
        self.cancel_pending_snippet_command_request(cx);
        if self.snippet_editor_open && section != CommandsSection::Snippets {
            self.status = Some(command_message(
                "Close the snippet editor before switching workspaces",
            ));
            cx.notify();
            return;
        }
        self.section = section;
        self.compact_detail = None;
        cx.notify();
    }

    pub fn select_snippets(&mut self, cx: &mut Context<Self>) {
        self.select_section(CommandsSection::Snippets, cx);
    }

    pub(crate) fn focus_snippets(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.section != CommandsSection::Snippets || self.snippet_editor_open() {
            return false;
        }
        self.snippet_query
            .update(cx, |input, cx| input.focus(window, cx));
        true
    }

    pub fn select_workflows(&mut self, cx: &mut Context<Self>) {
        self.select_section(CommandsSection::Workflows, cx);
    }

    pub fn open_snippet_by_id(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_pending_snippet_command_request(cx);
        self.select_snippets(cx);
        if self.section != CommandsSection::Snippets {
            return;
        }
        if self.snippet_saving || self.confirm_snippet_delete {
            self.status = Some(command_message(
                "Finish the current snippet edit operation before navigating",
            ));
            cx.notify();
            return;
        }

        self.snippet_generation = self.snippet_generation.wrapping_add(1).max(1);
        let generation = self.snippet_generation;
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        self.status = Some(command_message("Checking that the snippet still exists…"));
        cx.spawn_in(window, async move |this, cx| {
            let result = executor
                .run(move |cancel| async move {
                    let builtin_key = SnippetPreferenceKey {
                        origin: SnippetCatalogOrigin::Builtin,
                        snippet_id: id.clone(),
                    };
                    let user_key = SnippetPreferenceKey {
                        origin: SnippetCatalogOrigin::User,
                        snippet_id: id.clone(),
                    };
                    let builtin = commands.get_snippet_catalog_item(builtin_key.clone()).await?;
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Snippet catalog lookup was cancelled",
                        )));
                    }
                    let user = commands.get_snippet_catalog_item(user_key.clone()).await?;
                    Ok(match (builtin, user) {
                        (Some(_), Some(_)) => Err(AppError::conflict(command_error_context(
                            "The snippet ID exists in multiple sources. Choose its source from the catalog",
                        ))),
                        (Some(_), None) => Ok(builtin_key),
                        (None, Some(_)) => Ok(user_key),
                        (None, None) => Err(AppError::not_found(command_error_context(
                            "That snippet no longer exists; search again",
                        ))),
                    })
                })
                .await;
            let _ = cx.update(|window, app| {
                let _ = this.update(app, |view, cx| {
                    if view.snippet_generation != generation {
                        return;
                    }
                    match result {
                        Ok(Ok(key)) => view.open_snippet_key(key, window, cx),
                        Ok(Err(error)) | Err(error) => {
                            view.status = Some(crate::locale::static_text(error.public_message()).to_owned());
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub fn open_workflow_by_id(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.select_workflows(cx);
        self.open_workflow(id, window, cx);
    }

    pub fn set_session(&mut self, session_id: Option<SessionId>, cx: &mut Context<Self>) {
        if self.session_id == session_id {
            return;
        }
        snippet_browser::cancel_snippet_copy(self);
        self.clear_suggestions();
        let run_is_in_flight = self.workflow_running;
        let run_was_waiting = self
            .workflow_run
            .as_ref()
            .is_some_and(|run| run.state() == WorkflowRunState::AwaitingConfirmation);
        let active_send_kind = self.send_operation.active.map(|token| token.kind);
        let command_was_sending = active_send_kind == Some(SendOperationKind::Command);
        let broadcast_was_sending = active_send_kind == Some(SendOperationKind::Broadcast);
        if let Some(control) = self.workflow_control.as_ref() {
            control.cancel();
        }
        if let Some(control) = self.broadcast_control.take() {
            control.cancel();
        }
        self.cancel_terminal_fill();
        if let Some(cancellation) = self.command_send_cancellation.take() {
            cancellation.cancel();
        }
        self.send_operation.invalidate();
        self.session_view_generation = self.session_view_generation.wrapping_add(1).max(1);
        self.history_read.cancel();
        if !run_is_in_flight {
            self.workflow_generation = self.workflow_generation.wrapping_add(1);
            if let Some(run) = self.workflow_run.as_mut()
                && run.state() == WorkflowRunState::AwaitingConfirmation
            {
                let _ = run.cancel();
                self.workflow_progress = None;
            }
            self.workflow_control = None;
        }
        self.session_id = session_id;
        self.ui_session_binding = None;
        self.target_presentation = None;
        self.session_info = None;
        self.history.clear();
        self.pending_broadcast = None;
        self.confirm_clear_history = false;
        self.status = if run_was_waiting {
            Some(command_message(
                "Terminal target changed; the workflow awaiting confirmation was cancelled",
            ))
        } else if command_was_sending {
            Some(command_message(
                "Terminal target changed; the old command result may be unknown. The draft was kept; check the old terminal before deciding whether to resend",
            ))
        } else if broadcast_was_sending {
            Some(command_message(
                "Terminal target changed; the old broadcast was asked to stop after its current write receipt",
            ))
        } else if run_is_in_flight {
            Some(command_message(
                "Cancelling the workflow on the previous terminal; editing resumes after its receipt",
            ))
        } else {
            None
        };
        self.reload_panel(PanelReload::Session, cx);
    }

    pub fn set_session_binding(
        &mut self,
        binding: Option<UiSessionBinding>,
        cx: &mut Context<Self>,
    ) {
        let binding = binding.filter(|binding| {
            self.session_id.as_ref() == Some(&binding.session_id)
                && matches!(&binding.owner, SessionOwner::Ui { .. })
        });
        if self.ui_session_binding == binding {
            return;
        }
        let command_was_sending = self
            .send_operation
            .active
            .is_some_and(|token| token.kind == SendOperationKind::Command);
        self.cancel_terminal_fill();
        if let Some(cancellation) = self.command_send_cancellation.take() {
            cancellation.cancel();
        }
        self.target_presentation = None;
        snippet_browser::cancel_snippet_copy(self);
        self.clear_suggestions();
        self.ui_session_binding = binding;
        if self.workflow_running {
            if let Some(control) = self.workflow_control.as_ref() {
                control.cancel();
            }
        } else if let Some(run) = self
            .workflow_run
            .as_mut()
            .filter(|run| run.state() == WorkflowRunState::AwaitingConfirmation)
        {
            let _ = run.cancel();
            self.workflow_control = None;
            self.workflow_progress = None;
            self.status = Some(command_message(
                "The target session changed; the waiting step was cancelled",
            ));
        }
        if command_was_sending {
            self.status = Some(command_message(
                "The terminal target changed; waiting for the old write result. The draft will be kept",
            ));
        }
        cx.notify();
    }

    pub(crate) fn set_target_presentation(
        &mut self,
        presentation: Option<CommandsTargetPresentation>,
        cx: &mut Context<Self>,
    ) {
        let presentation = presentation
            .filter(|presentation| self.ui_session_binding.as_ref() == Some(&presentation.binding));
        if self.target_presentation == presentation {
            return;
        }
        self.target_presentation = presentation;
        cx.notify();
    }

    pub(crate) fn set_snippet_command_source(
        &mut self,
        source: Option<SnippetCommandBlockSource>,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_command_source == source {
            return;
        }
        self.snippet_command_source = source;
        cx.notify();
    }

    pub(crate) fn complete_snippet_current_command_request(
        &mut self,
        request_id: u64,
        command_block_text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.pending_snippet_command_request != Some(request_id) {
            return false;
        }
        self.pending_snippet_command_request = None;
        self.clear_snippet_command_request_status();
        self.request_new_snippet(Some(command_block_text), window, cx);
        true
    }

    pub(crate) fn fail_snippet_current_command_request(
        &mut self,
        request_id: u64,
        message: String,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.pending_snippet_command_request != Some(request_id) {
            return false;
        }
        self.pending_snippet_command_request = None;
        self.status = Some(message);
        cx.notify();
        true
    }

    pub(crate) fn cancel_pending_snippet_command_request(&mut self, cx: &mut Context<Self>) {
        if self.pending_snippet_command_request.take().is_none() {
            return;
        }
        self.snippet_command_request_generation = self
            .snippet_command_request_generation
            .wrapping_add(1)
            .max(1);
        self.clear_snippet_command_request_status();
        cx.notify();
    }

    fn clear_snippet_command_request_status(&mut self) {
        let waiting = command_message("Reading the current command block…");
        if self.status.as_deref() == Some(waiting.as_str()) {
            self.status = None;
        }
    }

    pub(crate) fn set_configuration_actions(
        &mut self,
        actions: CommandsConfigurationActions,
        cx: &mut Context<Self>,
    ) {
        if self.configuration_actions == actions {
            return;
        }
        self.configuration_actions = actions;
        cx.notify();
    }

    pub(crate) fn set_snippet_history_target(
        &mut self,
        target: Option<LogsTarget>,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_history_target == target {
            return;
        }
        if let Some(cancellation) = self.snippet_history_cancellation.take() {
            cancellation.cancel();
        }
        self.snippet_history_generation = self.snippet_history_generation.wrapping_add(1).max(1);
        self.snippet_history_target = target;
        self.snippet_history_entries.clear();
        self.snippet_history_loading = false;
        self.snippet_history_loaded = false;
        cx.notify();
    }

    pub(super) fn session_target_label(&self) -> Option<&str> {
        self.target_presentation
            .as_ref()?
            .label_for_binding(self.ui_session_binding.as_ref())
    }

    pub(super) fn reload_panel(&mut self, reload: PanelReload, cx: &mut Context<Self>) {
        self.history_read.cancel();
        let history_generation = self.history_read.generation();
        self.panel_generation = self.panel_generation.wrapping_add(1).max(1);
        let generation = self.panel_generation;
        let service = self.commands.clone();
        let executor = self.executor.clone();
        let session_id = self.session_id.clone();
        let query = self
            .history_query
            .update(cx, |input, _| input.value().to_string());
        let load_workflows = matches!(reload, PanelReload::Catalogs) || !self.workflows_loaded;
        self.loading = true;
        self.loading_includes_workflows = load_workflows;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    let session = match session_id.clone() {
                        Some(id) => Some(service.session_info(id).await),
                        None => None,
                    };
                    let request = history_query::HistoryScope::session(session_id.clone())
                        .list_request(query, None, 100);
                    let history = service.list_history(request).await;
                    let workflows = if load_workflows {
                        Some(service.list_workflows(WorkflowListRequest::default()).await)
                    } else {
                        None
                    };
                    let ui_sessions = service.list_ui_sessions().await;
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Command panel loading was cancelled",
                        )));
                    }
                    Ok((session, history, workflows, ui_sessions))
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.finish_panel_load(generation, history_generation, result, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_panel_load(
        &mut self,
        generation: u64,
        history_generation: u64,
        result: Result<PanelLoad, AppError>,
        cx: &mut Context<Self>,
    ) {
        if self.panel_generation != generation {
            return;
        }
        self.loading = false;
        self.loading_includes_workflows = false;
        match result {
            Ok((session, history, workflows, ui_sessions)) => {
                let mut errors: Vec<String> = Vec::new();
                if let Some(session) = session {
                    match session {
                        Ok(session) => self.session_info = Some(session),
                        Err(error) => errors.push(crate::locale::static_text(error.public_message()).to_owned()),
                    }
                }
                if self.history_read.generation() == history_generation {
                    match history {
                        Ok(history) => self.history = history,
                        Err(error) => errors.push(crate::locale::static_text(error.public_message()).to_owned()),
                    }
                }
                if let Some(workflows) = workflows {
                    match workflows {
                        Ok(workflows) => {
                            self.workflows = workflows;
                            self.workflows_loaded = true;
                        }
                        Err(error) => {
                            self.workflows_loaded = false;
                            errors.push(crate::locale::static_text(error.public_message()).to_owned());
                        }
                    }
                }
                match ui_sessions {
                    Ok(sessions) => self.ui_sessions = sessions,
                    Err(error) => errors.push(crate::locale::static_text(error.public_message()).to_owned()),
                }
                settle_panel_load_status(
                    &mut self.status,
                    errors,
                    self.configuration_conflict.clone(),
                    &mut self.panel_status_slot,
                );
            }
            Err(error) => self
                .panel_status_slot
                .publish(&mut self.status, crate::locale::static_text(error.public_message()).to_owned()),
        }
        cx.notify();
    }

    pub(super) fn search_history(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.history_read.is_loading() {
            return;
        }
        self.reload_history_with_status_policy(HistoryReloadStatusPolicy::Replace, cx);
    }

    pub(super) fn reload_history(&mut self, cx: &mut Context<Self>) {
        self.reload_history_with_status_policy(HistoryReloadStatusPolicy::Settle, cx);
    }

    fn reload_history_with_status_policy(
        &mut self,
        policy: HistoryReloadStatusPolicy,
        cx: &mut Context<Self>,
    ) {
        let (generation, cancellation) = self.history_read.begin();
        let service = self.commands.clone();
        let executor = self.executor.clone();
        let session_id = self.session_id.clone();
        let query = self
            .history_query
            .update(cx, |input, _| input.value().to_string());
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |cancellation| async move {
                    let request = history_query::HistoryScope::session(session_id)
                        .list_request(query, None, 100);
                    let result = service.list_history(request).await?;
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "History search was cancelled",
                        )));
                    }
                    Ok(result)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.history_read.finish(generation) {
                    return;
                }
                match result {
                    Ok(history) => {
                        view.history = history;
                        match policy {
                            HistoryReloadStatusPolicy::Replace => {
                                view.history_status_slot.replace(&mut view.status)
                            }
                            HistoryReloadStatusPolicy::Settle => {
                                view.history_status_slot.settle(&mut view.status, None)
                            }
                        }
                    }
                    Err(error) => view
                        .history_status_slot
                        .publish(&mut view.status, crate::locale::static_text(error.public_message()).to_owned()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn use_history_command(
        &mut self,
        command: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_suggestions();
        self.command_input
            .update(cx, |input, cx| input.set_value(command, window, cx));
        self.record_command = true;
        self.select_section(CommandsSection::History, cx);
        self.status = Some(command_message(
            "History command copied to the draft; review it before sending",
        ));
        cx.notify();
    }

    pub(super) fn delete_history_entry(&mut self, entry_id: String, cx: &mut Context<Self>) {
        let service = self.commands.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "History deletion was cancelled",
                        )));
                    }
                    service.delete_history(entry_id).await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(true) => {
                        view.status = Some(command_message("History entry deleted"));
                        view.reload_history(cx);
                    }
                    Ok(false) => {
                        view.status = Some(command_message("History entry no longer exists"));
                        view.reload_history(cx);
                    }
                    Err(error) => view.status = Some(crate::locale::static_text(error.public_message()).to_owned()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn clear_history(&mut self, cx: &mut Context<Self>) {
        let service = self.commands.clone();
        let executor = self.executor.clone();
        let session_id = self.session_id.clone();
        self.confirm_clear_history = false;
        self.status = Some(command_message("Clearing history…"));
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "History cleanup was cancelled",
                        )));
                    }
                    let request = history_query::HistoryScope::session(session_id).clear_request();
                    service.clear_history(request).await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Ok(count) => {
                        view.status =
                            Some(command_message(format!("Cleared {count} history entries")));
                        view.reload_history(cx);
                    }
                    Err(error) => view.status = Some(crate::locale::static_text(error.public_message()).to_owned()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn send_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.send_operation.active.is_some() {
            return;
        }
        let Some(session_id) = self.session_id.clone() else {
            self.status = Some(command_message("Select a terminal session first"));
            cx.notify();
            return;
        };
        let Some(binding) = self
            .ui_session_binding
            .clone()
            .filter(|binding| binding.session_id == session_id)
        else {
            self.status = Some(command_message(
                "The terminal has no verified target binding; the command was not sent",
            ));
            cx.notify();
            return;
        };
        let command = self
            .command_input
            .update(cx, |input, _| input.value().to_string());
        if command.trim().is_empty() {
            self.status = Some(command_message("Command cannot be empty"));
            cx.notify();
            return;
        }
        self.clear_suggestions();
        let Some(send_operation_token) = self.send_operation.begin(SendOperationKind::Command)
        else {
            return;
        };
        self.status = Some(command_message("Sending…"));
        let session_generation = self.session_view_generation;
        let submitted_command = command.clone();
        let callback_session_id = session_id;
        let callback_binding = binding.clone();
        let service = self.commands.clone();
        let executor = self.executor.clone();
        let record = self.record_command;
        let command_send_cancellation = CancellationToken::new();
        self.command_send_cancellation = Some(command_send_cancellation.clone());
        cx.spawn_in(window, async move |this, cx| {
            let result = executor
                .run_cancellable(command_send_cancellation, move |cancellation| async move {
                    service
                        .send_ui_command(binding, command, record, cancellation)
                        .await
                })
                .await;
            let _ = cx.update(|window, app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_send(
                        CommandSubmissionSnapshot {
                            session_id: callback_session_id,
                            binding: callback_binding,
                            session_generation,
                            operation_token: send_operation_token,
                            command: submitted_command,
                        },
                        result,
                        window,
                        cx,
                    );
                });
            });
        })
        .detach();
    }

    fn finish_send(
        &mut self,
        submitted: CommandSubmissionSnapshot,
        result: Result<CommandExecutionReceipt, AppError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let CommandSubmissionSnapshot {
            session_id: submitted_session_id,
            binding: submitted_binding,
            session_generation,
            operation_token: send_operation_token,
            command: submitted_command,
        } = submitted;
        if !self.send_operation.finish(send_operation_token)
            || self.session_view_generation != session_generation
            || self.session_id.as_ref() != Some(&submitted_session_id)
        {
            return;
        }
        self.command_send_cancellation = None;
        if self.ui_session_binding.as_ref() != Some(&submitted_binding) {
            self.status = Some(match result {
                Ok(receipt) if receipt.sent => command_message(
                    "Command submitted to the previous terminal; the draft was kept and exit status is untracked",
                ),
                Ok(_) => command_message(
                    "The previous terminal did not accept the command; the draft was kept",
                ),
                Err(error)
                    if error.public_code()
                        == dustterm_application::PublicErrorCode::OutcomeUnknown =>
                {
                    command_message(
                        "The target changed and the old terminal write is unconfirmed; the draft was kept. Check the old terminal before deciding whether to resend",
                    )
                }
                Err(_) => command_message(
                    "The previous terminal rejected the command; the draft was kept and not resent",
                ),
            });
            cx.notify();
            return;
        }
        match result {
            Ok(receipt) if receipt.sent => {
                let draft_unchanged = self.command_input.update(cx, |input, _| {
                    input.value().as_ref() == submitted_command.as_str()
                });
                if draft_unchanged {
                    self.command_input
                        .update(cx, |input, cx| input.set_value("", window, cx));
                }
                self.status = Some(if let Some(reason) = receipt.history_skip_reason {
                    let reason = match reason.as_str() {
                        "History skipped because the command may contain credentials" => {
                            command_message(
                                "History skipped because the command may contain credentials",
                            )
                        }
                        _ => reason,
                    };
                    command_message(format!(
                        "Command submitted; {reason}. Exit status is not tracked"
                    ))
                } else if receipt.history_error_code.is_some() {
                    command_message(
                        "Command submitted, but history could not be saved. Exit status is not tracked",
                    )
                } else {
                    command_message(if draft_unchanged {
                        "Command submitted; exit status is not tracked"
                    } else {
                        "Command submitted; the draft edited while sending was preserved"
                    })
                });
                self.reload_history(cx);
            }
            Ok(_) => self.status = Some(command_message("Terminal did not accept command input")),
            Err(error) => self.status = Some(crate::locale::static_text(error.public_message()).to_owned()),
        }
        cx.notify();
    }

    pub(super) fn load_suggestions(&mut self, cx: &mut Context<Self>) {
        self.clear_suggestions();
        let Some(session_id) = self.session_id.clone() else {
            self.status = Some(command_message(
                "Suggestions need an explicit active terminal session",
            ));
            cx.notify();
            return;
        };
        let input = self
            .command_input
            .update(cx, |input, _| input.value().to_string());
        let generation = self.suggestion_generation;
        let request_input = input.clone();
        let service_session_id = session_id.clone();
        let callback_session_id = session_id.clone();
        let cancellation = CancellationToken::new();
        self.suggestion_cancellation = Some(cancellation.clone());
        let service = self.commands.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |cancellation| async move {
                    let info = service.session_info(service_session_id).await?;
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Command suggestions were cancelled",
                        )));
                    }
                    let request = suggestion_request(&info, input, generation);
                    let suggestions = service.suggestions(request, cancellation.clone()).await?;
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Command suggestions were cancelled",
                        )));
                    }
                    Ok(suggestions)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.suggestion_generation != generation
                    || view.session_id.as_ref() != Some(&callback_session_id)
                {
                    return;
                }
                view.suggestion_cancellation = None;
                let draft_matches = view.command_input.update(cx, |input, _| {
                    input.value().as_ref() == request_input.as_str()
                });
                if !draft_matches {
                    return;
                }
                match result {
                    Ok(items) => {
                        view.suggestions = items;
                        view.status = None;
                    }
                    Err(error) => view.status = Some(crate::locale::static_text(error.public_message()).to_owned()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn clear_suggestions(&mut self) {
        cancel_owned_suggestion_request(&mut self.suggestion_cancellation);
        self.suggestion_generation = self.suggestion_generation.wrapping_add(1).max(1);
        self.suggestions.clear();
    }

    pub(super) fn fill_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.compact_layout {
            self.fill_snippet_terminal(window, cx);
            return;
        }
        if self.snippet_saving
            || self.confirm_snippet_delete
            || self.pending_snippet_transition.is_some()
        {
            self.set_snippet_feedback(
                command_message("Finish the pending snippet save, deletion, or transition first"),
                cx,
            );
            return;
        }
        if !self.ensure_snippet_variables_valid(cx) {
            return;
        }
        let Some(mut rendered) = snippet_fill::render_selected_snippet_direct(self, cx) else {
            self.set_snippet_feedback(command_message("Select a snippet first"), cx);
            return;
        };
        if rendered.command.trim().is_empty() {
            if rendered.sensitive {
                rendered.command.zeroize();
            }
            self.set_snippet_feedback(command_message("Snippet command is empty"), cx);
            return;
        }

        self.clear_suggestions();
        self.command_input.update(cx, |input, cx| {
            input.set_value(rendered.command, window, cx)
        });
        self.record_command = !rendered.sensitive;
        if rendered.sensitive {
            self.status = Some(command_message(
                "Sensitive snippet added to the command draft; it will not be recorded",
            ));
        }
        if self.snippet_editor_open {
            self.close_snippet_editor_for_fill(cx);
        }
        self.select_section(CommandsSection::History, cx);
        if !self.snippet_editor_open {
            let focus_at_schedule = window.focused(cx);
            let commands_view = cx.entity();
            window.on_next_frame(move |window, app| {
                if window.has_active_prompt() || window.focused(app) != focus_at_schedule {
                    return;
                }
                commands_view.update(app, |view, cx| {
                    view.focus_command_draft(window, cx);
                });
            });
        }
        cx.notify();
    }
    pub(super) fn open_snippet(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.open_snippet_by_id(id, window, cx);
    }

    fn sync_snippet_template_variables(
        &mut self,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let names = snippet_template_variable_names(command);
        if self
            .snippet_variables
            .iter()
            .map(|field| field.variable.name.as_str())
            .eq(names.iter().map(String::as_str))
        {
            return;
        }

        let mut existing = std::mem::take(&mut self.snippet_variables);
        let mut variables = Vec::with_capacity(names.len());
        for name in names {
            if let Some(index) = existing
                .iter()
                .position(|field| field.variable.name == name)
            {
                variables.push(existing.remove(index));
            } else {
                let id = self.allocate_snippet_variable_id();
                let variable = SnippetVariable {
                    name: name.clone(),
                    label: name,
                    description: String::new(),
                    kind: SnippetVariableKind::Text,
                    required: true,
                    default_value: None,
                    suggestions: Vec::new(),
                    validation: None,
                    render_strategy: SnippetVariableRenderStrategy::ShellArg,
                    sensitive: false,
                };
                variables.push(new_snippet_variable_input(id, variable, window, cx));
            }
        }

        self.selected_snippet_sensitive = variables.iter().any(|field| {
            field.variable.sensitive || field.variable.kind == SnippetVariableKind::Secret
        });
        self.snippet_variables = variables;
        cx.notify();
    }

    pub(super) fn add_snippet_variable(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut index = self.snippet_variables.len() + 1;
        let existing = self
            .snippet_variables
            .iter()
            .map(|field| field.name.update(cx, |input, _| input.value().to_string()))
            .collect::<std::collections::HashSet<_>>();
        while existing.contains(&format!("variable_{index}")) {
            index += 1;
        }
        let name = format!("variable_{index}");
        let label = command_message(format!("Variable {index}"));
        let variable_id = self.allocate_snippet_variable_id();
        self.snippet_variables.push(new_snippet_variable_input(
            variable_id,
            SnippetVariable {
                name: name.clone(),
                label: label.clone(),
                description: String::new(),
                kind: SnippetVariableKind::Text,
                required: false,
                default_value: None,
                suggestions: Vec::new(),
                validation: None,
                render_strategy: SnippetVariableRenderStrategy::ShellArg,
                sensitive: false,
            },
            window,
            cx,
        ));
        cx.notify();
    }

    fn allocate_snippet_variable_id(&mut self) -> u64 {
        self.snippet_variable_id = self.snippet_variable_id.wrapping_add(1).max(1);
        self.snippet_variable_id
    }

    pub(super) fn remove_snippet_variable(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.snippet_variables.len() {
            self.snippet_variables.remove(index);
            cx.notify();
        }
    }

    pub(super) fn toggle_snippet_variable_sensitive(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((variable_id, next_kind)) = self.snippet_variables.get(index).map(|field| {
            (
                field.id,
                if field.variable.kind == SnippetVariableKind::Secret || field.variable.sensitive {
                    SnippetVariableKind::Text
                } else {
                    SnippetVariableKind::Secret
                },
            )
        }) else {
            return;
        };
        let kind_select = self.snippet_variables[index].kind_select.clone();
        self.set_snippet_variable_kind(variable_id, next_kind, window, cx);
        kind_select.update(cx, |select, cx| {
            select.set_selected_value(&next_kind, window, cx);
        });
    }

    pub(super) fn toggle_snippet_variable_required(
        &mut self,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self.snippet_variables.get_mut(index) else {
            return;
        };
        field.variable.required = !field.variable.required;
        cx.notify();
    }

    pub(super) fn set_snippet_variable_required(
        &mut self,
        variable_id: u64,
        required: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(field) = self
            .snippet_variables
            .iter_mut()
            .find(|field| field.id == variable_id)
        else {
            return;
        };
        if field.variable.required == required {
            return;
        }
        field.variable.required = required;
        cx.notify();
    }

    pub(super) fn set_snippet_variable_kind(
        &mut self,
        variable_id: u64,
        kind: SnippetVariableKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .snippet_variables
            .iter()
            .position(|field| field.id == variable_id)
        else {
            return;
        };
        let (strategy_select, strategy, was_sensitive, runtime_input) = {
            let field = &mut self.snippet_variables[index];
            let was_sensitive =
                field.variable.sensitive || field.variable.kind == SnippetVariableKind::Secret;
            field.variable = transition_snippet_variable_kind(field.variable.clone(), kind);
            (
                field.render_strategy_select.clone(),
                field.variable.render_strategy,
                was_sensitive,
                field.input.clone(),
            )
        };
        if kind == SnippetVariableKind::Secret {
            let field = &mut self.snippet_variables[index];
            field
                .default_value
                .update(cx, |input, cx| input.set_value("", window, cx));
            field
                .suggestions
                .update(cx, |input, cx| input.set_value("", window, cx));
        } else if was_sensitive {
            runtime_input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        strategy_select.update(cx, |select, cx| {
            select.set_items(snippet_variable_render_strategy_options(kind), window, cx);
            select.set_selected_value(&strategy, window, cx);
        });
        cx.notify();
    }

    pub(super) fn set_snippet_variable_render_strategy(
        &mut self,
        variable_id: u64,
        strategy: SnippetVariableRenderStrategy,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .snippet_variables
            .iter()
            .position(|field| field.id == variable_id)
        else {
            return;
        };
        let field = &mut self.snippet_variables[index];
        if !supports_validated_raw(field.variable.kind)
            && strategy == SnippetVariableRenderStrategy::ValidatedRaw
        {
            return;
        }
        field.variable.render_strategy = strategy;
        cx.notify();
    }

    pub(super) fn add_snippet_context_binding(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.snippet_context_bindings
            .push(new_context_binding_input(
                SnippetContextBinding {
                    kind: SnippetContextBindingKind::Workspace,
                    target_id: Some(String::new()),
                },
                window,
                cx,
            ));
        self.sync_snippet_editor_selects(window, cx);
        cx.notify();
    }

    pub(super) fn remove_snippet_context_binding(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if index < self.snippet_context_bindings.len() {
            self.snippet_context_bindings.remove(index);
            self.sync_snippet_editor_selects(window, cx);
            cx.notify();
        }
    }

    pub(super) fn cycle_snippet_context_binding(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(binding) = self.snippet_context_bindings.get_mut(index) else {
            return;
        };
        binding.binding.kind = match binding.binding.kind {
            SnippetContextBindingKind::Global => SnippetContextBindingKind::Workspace,
            SnippetContextBindingKind::Workspace => SnippetContextBindingKind::Host,
            SnippetContextBindingKind::Host => SnippetContextBindingKind::HostGroup,
            SnippetContextBindingKind::HostGroup => SnippetContextBindingKind::Global,
        };
        if binding.binding.kind == SnippetContextBindingKind::Global {
            binding.binding.target_id = None;
        }
        self.sync_snippet_editor_selects(window, cx);
        cx.notify();
    }

    pub(super) fn set_snippet_context_binding_selection(
        &mut self,
        kind: SnippetContextBindingKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_kind = self
            .snippet_context_bindings
            .first()
            .map_or(SnippetContextBindingKind::Global, |binding| {
                binding.binding.kind
            });
        if current_kind == kind {
            return;
        }
        if let Some(binding) = self.snippet_context_bindings.first_mut() {
            binding.binding = SnippetContextBinding {
                kind,
                target_id: None,
            };
            binding
                .target_id
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.snippet_context_bindings.truncate(1);
        } else {
            self.snippet_context_bindings
                .push(new_context_binding_input(
                    SnippetContextBinding {
                        kind,
                        target_id: None,
                    },
                    window,
                    cx,
                ));
        }
        self.sync_snippet_editor_selects(window, cx);
        cx.notify();
    }

    fn sync_snippet_editor_selects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = SnippetEditorSelection::Scope(self.snippet_scope);
        if self.snippet_scope_select.read(cx).selected_value() != Some(&scope) {
            self.snippet_scope_select.update(cx, |select, cx| {
                select.set_selected_value(&scope, window, cx)
            });
        }
        let risk = SnippetEditorSelection::Risk(self.snippet_risk);
        if self.snippet_risk_select.read(cx).selected_value() != Some(&risk) {
            self.snippet_risk_select.update(cx, |select, cx| {
                select.set_selected_value(&risk, window, cx)
            });
        }
        let action = SnippetEditorSelection::DefaultAction(self.snippet_default_action);
        if self.snippet_default_action_select.read(cx).selected_value() != Some(&action) {
            self.snippet_default_action_select.update(cx, |select, cx| {
                select.set_selected_value(&action, window, cx)
            });
        }
        let kind = self
            .snippet_context_bindings
            .first()
            .map_or(SnippetContextBindingKind::Global, |binding| {
                binding.binding.kind
            });
        let context = SnippetEditorSelection::ContextBinding(kind);
        if self.snippet_context_select.read(cx).selected_value() != Some(&context) {
            self.snippet_context_select.update(cx, |select, cx| {
                select.set_selected_value(&context, window, cx)
            });
        }
    }

    pub(super) fn collect_snippet_draft_values(
        &self,
        cx: &mut Context<Self>,
    ) -> Result<SnippetDraftValues, String> {
        let title = self
            .snippet_title
            .update(cx, |input, _| input.value().to_string())
            .trim()
            .to_owned();
        let command = self
            .snippet_command
            .update(cx, |input, _| input.text().to_string())
            .trim()
            .to_owned();
        let description = self
            .snippet_description
            .update(cx, |input, _| input.value().to_string());
        let description = (!description.trim().is_empty()).then(|| description.trim().to_owned());
        let tags: Vec<String> = self
            .snippet_tags
            .update(cx, |input, _| input.value().to_string())
            .split([',', '\n'])
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(str::to_owned)
            .fold(Vec::new(), |mut tags, tag| {
                if !tags.contains(&tag) {
                    tags.push(tag);
                }
                tags
            });
        let sort_order_text = self
            .snippet_sort_order
            .update(cx, |input, _| input.value().to_string());
        let sort_order = sort_order_text
            .trim()
            .parse::<i64>()
            .map_err(|_| command_message("Sort order must be an integer"))?;
        if title.is_empty() {
            return Err(command_message("Snippet title cannot be empty"));
        }
        if command.is_empty() {
            return Err(command_message("Snippet command cannot be empty"));
        }
        if title.chars().count() > 80 || command.chars().count() > 8_000 {
            return Err(command_message(
                "Title is limited to 80 characters and command template to 8,000",
            ));
        }
        if tags.len() > 12 || tags.iter().any(|tag| tag.chars().count() > 32) {
            return Err(command_message(
                "Use at most 12 tags, each limited to 32 characters",
            ));
        }
        let variables = self
            .snippet_variables
            .iter()
            .map(|field| {
                let mut variable = field.variable.clone();
                variable.name = field
                    .name
                    .update(cx, |input, _| input.value().trim().to_owned());
                variable.label = field
                    .label
                    .update(cx, |input, _| input.value().trim().to_owned());
                variable.description = field
                    .description
                    .update(cx, |input, _| input.value().to_string());
                let default_value = field
                    .default_value
                    .update(cx, |input, _| input.value().to_string());
                variable.default_value = (!default_value.is_empty()).then_some(default_value);
                variable.suggestions = field
                    .suggestions
                    .update(cx, |input, _| input.value().to_string())
                    .split([',', '\n'])
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .collect();
                let validation = field
                    .validation
                    .update(cx, |input, _| input.value().to_string());
                variable.validation =
                    (!validation.trim().is_empty()).then(|| validation.trim().to_owned());
                if variable.sensitive || variable.kind == SnippetVariableKind::Secret {
                    variable.sensitive = true;
                    variable.kind = SnippetVariableKind::Secret;
                    variable.default_value = None;
                    variable.suggestions.clear();
                }
                variable
            })
            .collect();
        let mut context_bindings = Vec::with_capacity(self.snippet_context_bindings.len());
        for item in &self.snippet_context_bindings {
            let mut binding = item.binding.clone();
            let target_id = item
                .target_id
                .update(cx, |input, _| input.value().trim().to_owned());
            binding.target_id = if binding.kind == SnippetContextBindingKind::Global {
                None
            } else if target_id.is_empty() {
                return Err(command_message(
                    "Workspace, host, and host-group bindings need a target ID",
                ));
            } else {
                Some(target_id)
            };
            context_bindings.push(binding);
        }
        let category = self
            .snippet_category
            .update(cx, |input, _| input.value().trim().to_owned());
        Ok(SnippetDraftValues {
            title,
            command,
            description,
            tags,
            sort_order,
            scope: self.snippet_scope,
            category: (!category.is_empty()).then_some(category),
            risk: self.snippet_risk,
            default_action: self.snippet_default_action,
            variables,
            context_bindings,
        })
    }

    pub(crate) fn new_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.snippet_saving || self.confirm_snippet_delete {
            return;
        }
        if let Some(source) = self.snippet_command_source.clone() {
            self.snippet_command_request_generation = self
                .snippet_command_request_generation
                .wrapping_add(1)
                .max(1);
            let request_id = self.snippet_command_request_generation;
            self.pending_snippet_command_request = Some(request_id);
            self.status = Some(command_message("Reading the current command block…"));
            cx.emit(SnippetCurrentCommandRequested { request_id, source });
            cx.notify();
            return;
        }
        self.cancel_pending_snippet_command_request(cx);
        self.request_new_snippet(None, window, cx);
    }

    fn request_new_snippet(
        &mut self,
        command: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_pending_snippet_command_request(cx);
        if self.snippet_saving || self.confirm_snippet_delete {
            return;
        }
        snippet_browser::cancel_snippet_copy(self);
        if self.snippet_is_new && self.selected_snippet.is_none() && command.is_none() {
            self.set_snippet_editor_open(true, cx);
            self.show_compact_detail(CommandsSection::Snippets, cx);
            return;
        }
        self.show_compact_detail(CommandsSection::Snippets, cx);
        let transition = command.map_or(EditorTransition::New, EditorTransition::NewFromCommand);
        if self.snippet_draft_is_dirty(cx) {
            self.pending_snippet_transition = Some(transition);
            self.set_snippet_editor_open(true, cx);
            self.status = Some(command_message(
                "The snippet draft has unsaved changes. Save, discard, or cancel the switch",
            ));
            cx.notify();
            return;
        }
        self.apply_snippet_transition(transition, window, cx);
    }

    fn install_new_snippet(
        &mut self,
        command: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.snippet_new_from_command = command
            .as_deref()
            .is_some_and(|command| !command.trim().is_empty());
        self.snippet_generation = self.snippet_generation.wrapping_add(1).max(1);
        self.snippet_inline_preview = snippet_browser::SnippetInlinePreview::Collapsed;
        self.snippet_validation_attempted = false;
        self.snippet_editor_status = None;
        self.selected_snippet = None;
        self.configuration_conflict = None;
        self.selected_snippet_sensitive = false;
        self.snippet_variables.clear();
        self.snippet_context_bindings.clear();
        self.snippet_context_bindings
            .push(new_context_binding_input(
                SnippetContextBinding {
                    kind: SnippetContextBindingKind::Global,
                    target_id: None,
                },
                window,
                cx,
            ));
        self.snippet_is_new = true;
        self.set_snippet_editor_open(true, cx);
        self.snippet_scope = SnippetScope::Any;
        self.snippet_risk = SnippetRisk::Unknown;
        self.snippet_default_action = SnippetDefaultAction::Insert;
        self.sync_snippet_editor_selects(window, cx);
        self.snippet_description
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.snippet_tags
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.snippet_category
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.snippet_sort_order
            .update(cx, |input, cx| input.set_value("0", window, cx));
        self.snippet_title
            .update(cx, |input, cx| input.set_value("", window, cx));
        let command = command.unwrap_or_default();
        self.snippet_command
            .update(cx, |input, cx| input.set_value(command.clone(), window, cx));
        if self.compact_layout {
            self.sync_snippet_template_variables(&command, window, cx);
        }
        cx.notify();
    }

    pub(super) fn discard_snippet_transition(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(transition) = self.pending_snippet_transition.take() else {
            return;
        };
        match transition {
            EditorTransition::New => self.install_new_snippet(None, window, cx),
            EditorTransition::NewFromCommand(command) => {
                self.install_new_snippet(Some(command), window, cx)
            }
            EditorTransition::Open(id) => self.open_snippet_by_id(id, window, cx),
            EditorTransition::OpenKey(key) => self.load_snippet_key(key, true, false, window, cx),
            EditorTransition::PreviewKey(key) => {
                self.set_snippet_editor_open(false, cx);
                self.snippet_inline_preview =
                    snippet_browser::SnippetInlinePreview::Loading(key.clone());
                self.load_snippet_key(key, false, true, window, cx);
            }
            EditorTransition::Delete => {
                if let Some(saved) = self
                    .selected_snippet
                    .clone()
                    .filter(|saved| saved.revision.is_some())
                {
                    self.install_snippet(saved, window, cx);
                    self.confirm_snippet_delete = true;
                    self.snippet_editor_status = None;
                }
                cx.notify();
            }
        }
    }

    pub(super) fn cancel_snippet_transition(&mut self, cx: &mut Context<Self>) {
        self.pending_snippet_transition = None;
        self.snippet_editor_status = None;
        cx.notify();
    }

    fn apply_snippet_transition(
        &mut self,
        transition: EditorTransition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match transition {
            EditorTransition::New => self.install_new_snippet(None, window, cx),
            EditorTransition::NewFromCommand(command) => {
                self.install_new_snippet(Some(command), window, cx)
            }
            EditorTransition::Open(id) => self.open_snippet_by_id(id, window, cx),
            EditorTransition::OpenKey(key) => self.load_snippet_key(key, true, false, window, cx),
            EditorTransition::PreviewKey(key) => {
                self.set_snippet_editor_open(false, cx);
                self.snippet_inline_preview =
                    snippet_browser::SnippetInlinePreview::Loading(key.clone());
                self.load_snippet_key(key, false, true, window, cx);
            }
            EditorTransition::Delete => {
                if self
                    .selected_snippet
                    .as_ref()
                    .is_some_and(|saved| saved.revision.is_some())
                {
                    self.confirm_snippet_delete = true;
                    self.snippet_editor_status = None;
                } else {
                    self.set_snippet_feedback(
                        command_message("Only saved user snippets can be deleted"),
                        cx,
                    );
                }
                cx.notify();
            }
        }
    }

    pub(super) fn save_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.snippet_saving || self.confirm_snippet_delete {
            return;
        }
        let values = match self.collect_snippet_draft_values(cx) {
            Ok(values) => values,
            Err(message) => {
                self.set_snippet_feedback(message, cx);
                return;
            }
        };
        let existing = self.selected_snippet.clone();
        if existing
            .as_ref()
            .is_some_and(|saved| saved.revision.is_none())
        {
            self.set_snippet_feedback(command_message("Built-in snippets are read-only"), cx);
            return;
        }
        let (definition, revision) = match existing {
            Some(current) => {
                let mut definition = current.definition;
                definition.title = values.title;
                definition.command = values.command;
                definition.description = values.description;
                definition.tags = values.tags;
                definition.sort_order = values.sort_order;
                definition.scope = values.scope;
                definition.category = values.category;
                definition.risk = values.risk;
                definition.default_action = values.default_action;
                definition.variables = values.variables;
                definition.context_bindings = values.context_bindings;
                (definition, current.revision)
            }
            None => (
                SnippetDefinition {
                    id: self.commands.new_definition_id(),
                    title: values.title,
                    command: values.command,
                    description: values.description,
                    tags: values.tags,
                    sort_order: values.sort_order,
                    scope: values.scope,
                    category: values.category,
                    risk: values.risk,
                    default_action: values.default_action,
                    variables: values.variables,
                    context_bindings: values.context_bindings,
                    derived_from: None,
                },
                None,
            ),
        };
        let service = self.commands.clone();
        let executor = self.executor.clone();
        self.snippet_generation = self.snippet_generation.wrapping_add(1).max(1);
        let generation = self.snippet_generation;
        self.snippet_saving = true;
        self.snippet_editor_status = None;
        cx.spawn_in(window, async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    let saved = service.save_snippet_versioned(definition, revision).await?;
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Snippet save was cancelled",
                        )));
                    }
                    Ok(saved)
                })
                .await;
            let _ = cx.update(|window, app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_snippet_save(generation, result, window, cx);
                });
            });
        })
        .detach();
    }

    fn finish_snippet_save(
        &mut self,
        generation: u64,
        result: Result<VersionedCommandDefinition<SnippetDefinition>, AppError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_generation != generation {
            return;
        }
        self.snippet_saving = false;
        match result {
            Ok(saved) => {
                self.install_snippet(saved, window, cx);
                self.snippet_is_new = false;
                self.snippet_editor_status = None;
                self.reload_panel(PanelReload::Session, cx);
                self.refresh_snippet_page(cx);
                if let Some(transition) = self.pending_snippet_transition.take() {
                    self.apply_snippet_transition(transition, window, cx);
                }
            }
            Err(error) => self.set_snippet_feedback(crate::locale::static_text(error.public_message()).to_owned(), cx),
        }
        cx.notify();
    }

    pub(super) fn delete_snippet(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.snippet_saving || self.confirm_snippet_delete {
            return;
        }
        if !self
            .selected_snippet
            .as_ref()
            .is_some_and(|saved| saved.revision.is_some())
        {
            self.set_snippet_feedback(
                command_message("Only saved user snippets can be deleted"),
                cx,
            );
            return;
        }
        if self.snippet_draft_is_dirty(cx) {
            self.pending_snippet_transition = Some(EditorTransition::Delete);
            self.snippet_editor_status = None;
            cx.notify();
            return;
        }
        self.confirm_snippet_delete = true;
        self.snippet_editor_status = None;
        cx.notify();
    }

    pub(super) fn confirm_delete_snippet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.confirm_snippet_delete || self.snippet_saving {
            return;
        }
        let Some(current) = self.selected_snippet.clone() else {
            self.confirm_snippet_delete = false;
            self.set_snippet_feedback(command_message("Select an editable user snippet"), cx);
            return;
        };
        let Some(revision) = current.revision else {
            self.confirm_snippet_delete = false;
            self.set_snippet_feedback(
                command_message("Snippet has no revision; unsafe deletion was blocked"),
                cx,
            );
            return;
        };
        let service = self.commands.clone();
        let executor = self.executor.clone();
        let id = current.definition.id;
        let generation = self.snippet_generation.wrapping_add(1).max(1);
        self.snippet_generation = generation;
        self.snippet_saving = true;
        self.snippet_editor_status = None;
        cx.spawn_in(window, async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    let removed = service.delete_snippet_versioned(id, revision).await?;
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Snippet deletion was cancelled",
                        )));
                    }
                    Ok(removed)
                })
                .await;
            let _ = cx.update(|window, app| {
                let _ = this.update(app, |view, cx| {
                    if view.snippet_generation != generation {
                        return;
                    }
                    view.snippet_saving = false;
                    view.confirm_snippet_delete = false;
                    match result {
                        Ok(true) => {
                            view.reset_snippet_editor_draft(window, cx);
                            view.reload_panel(PanelReload::Session, cx);
                            view.refresh_snippet_page(cx);
                        }
                        Ok(false) => {
                            view.reset_snippet_editor_draft(window, cx);
                            view.status = Some(command_message("Snippet no longer exists"));
                            view.refresh_snippet_page(cx);
                        }
                        Err(error) => {
                            view.set_snippet_feedback(crate::locale::static_text(error.public_message()).to_owned(), cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn reset_snippet_editor_draft(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.snippet_inline_preview = snippet_browser::SnippetInlinePreview::Collapsed;
        self.selected_snippet = None;
        self.selected_snippet_sensitive = false;
        self.snippet_variables.clear();
        self.snippet_context_bindings.clear();
        self.snippet_is_new = false;
        self.snippet_new_from_command = false;
        self.confirm_snippet_delete = false;
        self.pending_snippet_transition = None;
        self.configuration_conflict = None;
        self.snippet_validation_attempted = false;
        self.snippet_editor_status = None;
        self.snippet_scope = SnippetScope::Any;
        self.snippet_risk = SnippetRisk::Unknown;
        self.snippet_default_action = SnippetDefaultAction::Insert;
        self.snippet_title
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.snippet_command
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.snippet_description
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.snippet_tags
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.snippet_category
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.snippet_sort_order
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.sync_snippet_editor_selects(window, cx);
        if self.compact_detail == Some(CommandsSection::Snippets) {
            self.compact_detail = None;
        }
        self.set_snippet_editor_open(false, cx);
    }

    pub(super) fn cancel_snippet_delete(&mut self, cx: &mut Context<Self>) {
        self.confirm_snippet_delete = false;
        self.snippet_editor_status = None;
        cx.notify();
    }

    pub(super) fn run_workflow(&mut self, cx: &mut Context<Self>) {
        if self
            .workflow_unknown_review
            .as_ref()
            .is_some_and(WorkflowUnknownReview::blocks_new_run)
        {
            self.status = Some(command_message(
                "Inspect the original terminal for the unknown result and explicitly finish its review first",
            ));
            cx.notify();
            return;
        }
        let Some(binding) = self.ui_session_binding.clone() else {
            self.status = Some(command_message(
                "The terminal has no verified UI session binding; select the target terminal again",
            ));
            cx.notify();
            return;
        };
        if self.session_id.as_ref() != Some(&binding.session_id) {
            self.status = Some(command_message(
                "Workflow target binding is stale; select the terminal again",
            ));
            cx.notify();
            return;
        }
        if self.workflow_editor_locked() {
            self.status = Some(command_message(
                "The current workflow is running or awaiting confirmation; finish it first",
            ));
            cx.notify();
            return;
        }
        if !self.workflow_draft_matches_saved(cx) {
            self.status = Some(command_message(
                "Workflow has unsaved changes; save it before running",
            ));
            cx.notify();
            return;
        }
        let Some(workflow) = self
            .selected_workflow
            .as_ref()
            .map(|item| item.definition.clone())
        else {
            self.status = Some(command_message("Open a workflow first"));
            cx.notify();
            return;
        };
        let run = match self.commands.start_workflow_run(&workflow) {
            Ok(run) => run,
            Err(error) => {
                self.status = Some(crate::locale::static_text(error.public_message()).to_owned());
                cx.notify();
                return;
            }
        };
        self.workflow_attempts.clear();
        self.workflow_progress = None;
        self.workflow_run = Some(run);
        self.workflow_binding = Some(binding);
        self.workflow_session_info = self.session_info.clone();
        self.workflow_control = Some(WorkflowExecutionControl::new());
        self.execute_workflow_run(false, cx);
    }

    pub(super) fn acknowledge_workflow_unknown_review(&mut self, cx: &mut Context<Self>) {
        let acknowledged = self
            .workflow_unknown_review
            .as_mut()
            .is_some_and(WorkflowUnknownReview::acknowledge);
        if acknowledged {
            self.status = Some(command_message(
                "The original terminal was reviewed; the prior result remains unknown and a new run is now allowed",
            ));
            cx.notify();
        }
    }

    pub(super) fn confirm_workflow_step(&mut self, cx: &mut Context<Self>) {
        if self
            .workflow_run
            .as_ref()
            .is_none_or(|run| run.state() != WorkflowRunState::AwaitingConfirmation)
        {
            self.status = Some(command_message(
                "No workflow step is waiting for confirmation",
            ));
            cx.notify();
            return;
        }
        if !self.workflow_binding_is_current() {
            self.cancel_workflow(cx);
            self.status = Some(command_message(
                "The approved target changed. The old workflow was cancelled; start it again on the current terminal",
            ));
            cx.notify();
            return;
        }
        self.execute_workflow_run(true, cx);
    }

    pub(super) fn retry_workflow_step(&mut self, cx: &mut Context<Self>) {
        if self.workflow_editor_locked() {
            self.status = Some(command_message(
                "Finish the current workflow editor operation first",
            ));
            cx.notify();
            return;
        }
        if !self.workflow_binding_is_current() {
            self.status = Some(command_message(
                "The workflow target changed; start it again on the current terminal instead of retrying the old target",
            ));
            cx.notify();
            return;
        }
        let Some(mut run) = self.workflow_run.clone() else {
            self.status = Some(command_message(
                "There is no workflow step available to retry",
            ));
            cx.notify();
            return;
        };
        if let Err(error) = self.commands.retry_workflow_step(&mut run) {
            self.status = Some(crate::locale::static_text(error.public_message()).to_owned());
            cx.notify();
            return;
        }
        self.workflow_run = Some(run);
        self.workflow_control = Some(WorkflowExecutionControl::new());
        self.execute_workflow_run(true, cx);
    }

    pub(super) fn cancel_workflow(&mut self, cx: &mut Context<Self>) {
        if self.workflow_running {
            let Some(control) = self.workflow_control.as_ref() else {
                return;
            };
            control.cancel();
            self.status = Some(command_message(
                "Cancelling the current step and waiting for the terminal result…",
            ));
            cx.notify();
            return;
        }
        if self.workflow_saving
            || self.workflow_loading
            || self.workflow_deleting
            || self.pending_workflow_transition.is_some()
            || self.confirm_workflow_delete
        {
            self.status = Some(command_message(
                "A workflow editor operation is still active; no terminal command was started",
            ));
            cx.notify();
            return;
        }

        let Some(run) = self
            .workflow_run
            .as_mut()
            .filter(|run| run.state() == WorkflowRunState::AwaitingConfirmation)
        else {
            return;
        };
        match run.cancel() {
            Ok(()) => {
                self.workflow_control = None;
                self.workflow_progress = None;
                self.status = Some(command_message(
                    "The workflow step awaiting confirmation was cancelled",
                ));
            }
            Err(error) => {
                self.status = Some(format!(
                    "{}: {error:?}",
                    command_message("Could not cancel workflow",)
                ))
            }
        }
        cx.notify();
    }

    fn execute_workflow_run(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        let (Some(binding), Some(saved), Some(run)) = (
            self.workflow_binding.clone(),
            self.selected_workflow.clone(),
            self.workflow_run.clone(),
        ) else {
            self.status = Some(command_message(
                "A workflow needs an explicit active terminal and a saved definition",
            ));
            cx.notify();
            return;
        };
        if self.session_id.as_ref() != Some(&binding.session_id)
            || self.ui_session_binding.as_ref() != Some(&binding)
        {
            self.status = Some(command_message(
                "The workflow target binding expired; no command was sent",
            ));
            if let Some(run) = self.workflow_run.as_mut()
                && run.state() == WorkflowRunState::AwaitingConfirmation
            {
                let _ = run.cancel();
                self.workflow_progress = None;
            }
            self.workflow_control = None;
            cx.notify();
            return;
        }
        if self.workflow_running {
            self.status = Some(command_message("A workflow is already running"));
            cx.notify();
            return;
        }
        let control = self
            .workflow_control
            .clone()
            .filter(|control| !control.is_cancelled())
            .unwrap_or_default();
        self.workflow_control = Some(control.clone());
        self.workflow_generation = self.workflow_generation.wrapping_add(1).max(1);
        let generation = self.workflow_generation;
        let service = self.commands.clone();
        let executor = self.executor.clone();
        let run_id = run.id().to_owned();
        let initial_progress = self
            .workflow_progress
            .clone()
            .filter(|progress| progress.run_id == run_id);
        let (progress_sender, mut progress_receiver) =
            WorkflowProgressPublisher::channel(initial_progress);
        self.workflow_running = true;
        self.status = Some(command_message("Running workflow…"));
        cx.spawn(async move |this, cx| {
            let execution = executor.run(move |cancel| async move {
                service
                    .execute_workflow_with_progress(
                        WorkflowExecutionRequest {
                            workflow: saved.definition,
                            expected_ui_binding: binding,
                            run,
                            confirmed_current_step: confirmed,
                        },
                        control,
                        cancel,
                        progress_sender,
                    )
                    .await
            });
            let mut execution = std::pin::pin!(execution);
            loop {
                match progress_receiver.next(execution.as_mut()).await {
                    WorkflowProgressEvent::Progress(progress) => {
                        let _ = this.update(cx, |view, cx| {
                            view.apply_workflow_progress(generation, &run_id, progress, cx)
                        });
                    }
                    WorkflowProgressEvent::Finished { result, progress } => {
                        if let Some(progress) = progress {
                            let _ = this.update(cx, |view, cx| {
                                view.apply_workflow_progress(generation, &run_id, progress, cx)
                            });
                        }
                        let _ = this.update(cx, |view, cx| {
                            view.finish_workflow_run(generation, &run_id, result, cx)
                        });
                        break;
                    }
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn apply_workflow_progress(
        &mut self,
        generation: u64,
        expected_run_id: &str,
        progress: WorkflowRunProgress,
        cx: &mut Context<Self>,
    ) {
        if generation != self.workflow_generation
            || progress.run_id != expected_run_id
            || self.workflow_run.as_ref().is_none_or(|run| {
                self.workflow_binding.as_ref().is_none_or(|binding| {
                    !workflow_progress_matches_run(
                        &progress,
                        run,
                        &binding.session_id,
                        self.workflow_progress.as_ref(),
                    )
                })
            })
            || self
                .selected_workflow
                .as_ref()
                .is_none_or(|workflow| workflow.definition.id != progress.workflow_id)
        {
            return;
        }
        let cancellation_pending = self.workflow_running
            && self
                .workflow_control
                .as_ref()
                .is_some_and(WorkflowExecutionControl::is_cancelled);
        self.status = Some(workflow_progress_display_status(
            &progress,
            cancellation_pending,
        ));
        self.workflow_progress = Some(progress);
        cx.notify();
    }

    fn finish_workflow_run(
        &mut self,
        generation: u64,
        expected_run_id: &str,
        result: Result<WorkflowExecution, AppError>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.workflow_generation
            || self
                .workflow_run
                .as_ref()
                .is_none_or(|run| run.id() != expected_run_id)
        {
            return;
        }
        self.workflow_running = false;
        match result {
            Ok(mut execution) => {
                if let Some(review) = workflow_unknown_review_snapshot(
                    &execution.run,
                    self.workflow_progress.as_ref(),
                    self.workflow_session_info.as_ref(),
                ) {
                    self.workflow_unknown_review = Some(review);
                }
                let target_changed_while_waiting = execution.run.state()
                    == WorkflowRunState::AwaitingConfirmation
                    && !self.workflow_binding_is_current();
                let cancelled_while_waiting = execution.run.state()
                    == WorkflowRunState::AwaitingConfirmation
                    && self
                        .workflow_control
                        .as_ref()
                        .is_some_and(WorkflowExecutionControl::is_cancelled);
                let progress_status = self
                    .workflow_progress
                    .as_ref()
                    .filter(|progress| progress.run_id == execution.run.id())
                    .map(workflow_progress_status);
                if target_changed_while_waiting || cancelled_while_waiting {
                    let _ = execution.run.cancel();
                    self.workflow_progress = None;
                }
                let state = execution.run.state();
                self.workflow_run = Some(execution.run);
                self.workflow_attempts.extend(execution.steps);
                self.status = Some(if target_changed_while_waiting {
                    command_message(
                        "The terminal target changed; the step awaiting confirmation was cancelled",
                    )
                } else if cancelled_while_waiting {
                    command_message("The workflow step awaiting confirmation was cancelled")
                } else if let Some(progress_status) = progress_status {
                    progress_status
                } else {
                    match state {
                        WorkflowRunState::Ready => command_message("Workflow is ready"),
                        WorkflowRunState::Running => command_message("Workflow step returned"),
                        WorkflowRunState::AwaitingConfirmation => {
                            command_message("The next step needs confirmation")
                        }
                        WorkflowRunState::Completed => command_message("Workflow completed"),
                        WorkflowRunState::Failed => command_message(
                            "Workflow failed; an unknown result cannot be retried automatically",
                        ),
                        WorkflowRunState::Cancelled => {
                            command_message("Workflow cancelled; completed steps were retained")
                        }
                    }
                });
                if !matches!(state, WorkflowRunState::AwaitingConfirmation) {
                    self.workflow_control = None;
                }
                self.reload_history(cx);
            }
            Err(error) => {
                self.workflow_control = None;
                let last_progress = self.workflow_progress.take();
                if let Some(run) = self.workflow_run.as_mut()
                    && run.state() == WorkflowRunState::Running
                {
                    let _ = run.mark_current_step_unknown();
                }
                if let Some(run) = self.workflow_run.as_ref()
                    && let Some(review) = workflow_unknown_review_snapshot(
                        run,
                        last_progress.as_ref(),
                        self.workflow_session_info.as_ref(),
                    )
                {
                    self.workflow_unknown_review = Some(review);
                }
                self.status = Some(crate::locale::static_text(error.public_message()).to_owned());
            }
        }
        cx.notify();
    }

    pub(super) fn prepare_broadcast(&mut self, cx: &mut Context<Self>) {
        if self.send_operation.active.is_some() {
            self.status = Some(command_message(
                "A command send is already active; broadcast preview is unavailable",
            ));
            cx.notify();
            return;
        }
        let command = self
            .command_input
            .update(cx, |input, _| input.value().to_string());
        let targets = self
            .ui_sessions
            .iter()
            .filter_map(broadcast_target)
            .collect::<Vec<_>>();
        let bindings = self
            .ui_sessions
            .iter()
            .filter_map(broadcast_binding)
            .collect::<Vec<_>>();
        let analysis = BroadcastAnalysis::analyze(&command, targets.clone());
        if !analysis.is_sendable() || targets.len() != bindings.len() {
            self.status = Some(command_message(
                "No running panes are available to broadcast to, or the command is empty",
            ));
            cx.notify();
            return;
        }
        self.pending_broadcast = Some((command, targets, bindings));
        if analysis.requires_confirmation {
            self.status = Some(command_message(format!(
                "Broadcast needs confirmation: {}",
                analysis
                    .reasons
                    .iter()
                    .map(|reason| command_message(reason.clone()))
                    .collect::<Vec<_>>()
                    .join("; ")
            )));
        } else {
            self.execute_broadcast(true, cx);
        }
        cx.notify();
    }

    pub(super) fn execute_broadcast(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        if self.send_operation.active.is_some() {
            self.status = Some(command_message(
                "Another send is active; the broadcast has not started and its confirmation is preserved",
            ));
            cx.notify();
            return;
        }
        let Some((command, targets, bindings)) = self.pending_broadcast.take() else {
            return;
        };
        let Some(send_operation_token) = self.send_operation.begin(SendOperationKind::Broadcast)
        else {
            self.pending_broadcast = Some((command, targets, bindings));
            return;
        };
        let service = self.commands.clone();
        let executor = self.executor.clone();
        let user_cancellation = CancellationToken::new();
        self.broadcast_control = Some(user_cancellation.clone());
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |shutdown| async move {
                    service
                        .broadcast_with_cancellation(
                            command,
                            targets,
                            bindings,
                            confirmed,
                            user_cancellation,
                            shutdown,
                        )
                        .await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.send_operation.finish(send_operation_token) {
                    return;
                }
                view.broadcast_control = None;
                match result {
                    Ok(result) => view.finish_broadcast(result, cx),
                    Err(error) => view.status = Some(crate::locale::static_text(error.public_message()).to_owned()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn cancel_broadcast(&mut self, cx: &mut Context<Self>) {
        let Some(control) = self.broadcast_control.as_ref() else {
            return;
        };
        control.cancel();
        self.status = Some(command_message(
            "Stopping broadcast; remaining targets will be cancelled after the current terminal write returns",
        ));
        cx.notify();
    }

    fn finish_broadcast(&mut self, result: BroadcastExecutionResult, cx: &mut Context<Self>) {
        let delivered = result.deliveries.iter().filter(|item| item.sent).count();
        let cancelled = result
            .deliveries
            .iter()
            .filter(|item| item.cancelled)
            .count();
        let failed = result
            .deliveries
            .iter()
            .filter(|item| item.attempted && !item.sent && !item.cancelled)
            .count();
        let history_failures = result
            .deliveries
            .iter()
            .filter(|item| item.history_error_code.is_some())
            .count();
        self.status = Some(command_message(format!(
            "Broadcast finished: {delivered} sent, {failed} failed, {cancelled} cancelled; {history_failures} history entries were not saved, exit status is not tracked"
        )));
        self.broadcast_control = None;
        self.pending_broadcast = None;
        self.reload_history(cx);
    }

    pub(super) fn install_snippet(
        &mut self,
        saved: VersionedCommandDefinition<SnippetDefinition>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let installed_key = SnippetPreferenceKey {
            origin: if saved.revision.is_some() {
                SnippetCatalogOrigin::User
            } else {
                SnippetCatalogOrigin::Builtin
            },
            snippet_id: saved.definition.id.clone(),
        };
        self.snippet_inline_preview
            .reconcile_loaded_key(&installed_key);
        let identity_changed = match self.selected_snippet.as_ref() {
            Some(current) => {
                current.definition.id != saved.definition.id
                    || current.revision.is_some() != saved.revision.is_some()
            }
            None => true,
        };
        if identity_changed {
            snippet_browser::cancel_snippet_copy(self);
        }
        let definition = &saved.definition;
        self.snippet_title.update(cx, |input, cx| {
            input.set_value(definition.title.clone(), window, cx)
        });
        self.snippet_command.update(cx, |input, cx| {
            input.set_value(definition.command.clone(), window, cx)
        });
        self.snippet_description.update(cx, |input, cx| {
            input.set_value(
                definition.description.clone().unwrap_or_default(),
                window,
                cx,
            )
        });
        self.snippet_tags.update(cx, |input, cx| {
            input.set_value(definition.tags.join(", "), window, cx)
        });
        self.snippet_category.update(cx, |input, cx| {
            input.set_value(definition.category.clone().unwrap_or_default(), window, cx)
        });
        self.snippet_sort_order.update(cx, |input, cx| {
            input.set_value(definition.sort_order.to_string(), window, cx)
        });
        self.snippet_scope = definition.scope;
        self.snippet_risk = definition.risk;
        self.snippet_default_action = definition.default_action;
        self.snippet_context_bindings = definition
            .context_bindings
            .iter()
            .cloned()
            .map(|binding| new_context_binding_input(binding, window, cx))
            .collect();
        if self.snippet_context_bindings.is_empty() && !self.compact_layout {
            self.snippet_context_bindings
                .push(new_context_binding_input(
                    SnippetContextBinding {
                        kind: SnippetContextBindingKind::Global,
                        target_id: None,
                    },
                    window,
                    cx,
                ));
        }
        self.sync_snippet_editor_selects(window, cx);
        let mut next_variable_id = self.snippet_variable_id;
        self.snippet_variables = definition
            .variables
            .iter()
            .cloned()
            .map(|variable| {
                next_variable_id = next_variable_id.wrapping_add(1).max(1);
                new_snippet_variable_input(next_variable_id, variable, window, cx)
            })
            .collect();
        self.snippet_variable_id = next_variable_id;
        self.selected_snippet_sensitive = definition
            .variables
            .iter()
            .any(|variable| variable.sensitive || variable.kind == SnippetVariableKind::Secret);
        self.selected_snippet = Some(saved);
        self.snippet_is_new = false;
        self.snippet_new_from_command = false;
        self.snippet_validation_attempted = false;
        self.snippet_editor_status = None;
        self.configuration_conflict = None;
        self.status = None;
        cx.notify();
    }
}

pub(super) fn command_message(en_us: impl Into<SharedString>) -> String {
    crate::locale::text(en_us).to_string()
}

fn workflow_progress_matches_run(
    progress: &WorkflowRunProgress,
    run: &WorkflowRun,
    session_id: &SessionId,
    current: Option<&WorkflowRunProgress>,
) -> bool {
    progress.run_id == run.id()
        && progress.workflow_id == run.workflow_id()
        && &progress.session_id == session_id
        && current.is_none_or(|current| {
            current.run_id != progress.run_id || current.revision < progress.revision
        })
}

fn workflow_unknown_review_snapshot(
    run: &WorkflowRun,
    progress: Option<&WorkflowRunProgress>,
    captured_session: Option<&SessionInfo>,
) -> Option<WorkflowUnknownReview> {
    let unknown_step = run
        .current_result()
        .filter(|step| step.state == WorkflowStepState::Unknown)?;
    let progress = progress.filter(|progress| {
        progress.run_id == run.id() && progress.workflow_id == run.workflow_id()
    });
    let step_title = progress
        .and_then(|progress| {
            progress
                .current_step_index
                .and_then(|index| progress.steps.get(index))
                .filter(|step| step.step_id == unknown_step.step_id)
                .map(|step| step.title.clone())
        })
        .unwrap_or_else(|| unknown_step.step_id.clone());
    let target = progress
        .map_or_else(
            || {
                captured_session.map(|session| {
                    workflow_unknown_target_label(
                        &session.target,
                        &session.session_id,
                        Some(session),
                    )
                })
            },
            |progress| {
                Some(workflow_unknown_target_label(
                    &progress.target,
                    &progress.session_id,
                    captured_session,
                ))
            },
        )
        .unwrap_or_else(|| crate::locale::text("Terminal target identity unavailable").to_string());
    Some(WorkflowUnknownReview {
        run_id: run.id().to_owned(),
        target,
        step_title,
        acknowledged: false,
    })
}

fn workflow_unknown_target_label(
    target: &SessionTarget,
    session_id: &SessionId,
    captured_session: Option<&SessionInfo>,
) -> String {
    let target_label = match target {
        SessionTarget::Local(_) => crate::locale::text("Local terminal").to_string(),
        SessionTarget::Ssh(target) => {
            crate::locale::text(format!("SSH host {}", target.host_id)).to_string()
        }
        SessionTarget::Telnet(_) => crate::locale::text("Telnet terminal").to_string(),
        SessionTarget::Serial(_) => crate::locale::text("Serial terminal").to_string(),
        SessionTarget::Container(_) => crate::locale::text("Container terminal").to_string(),
    };
    captured_session
        .filter(|session| &session.session_id == session_id && &session.target == target)
        .map_or(target_label.clone(), |session| {
            format!("{target_label} · {}", session_title(session))
        })
}

fn workflow_progress_display_status(
    progress: &WorkflowRunProgress,
    cancellation_pending: bool,
) -> String {
    if cancellation_pending
        && matches!(
            progress.state,
            WorkflowRunState::Ready
                | WorkflowRunState::Running
                | WorkflowRunState::AwaitingConfirmation
        )
    {
        return command_message("Cancelling the current step and waiting for the terminal result…");
    }
    workflow_progress_status(progress)
}

fn workflow_progress_status(progress: &WorkflowRunProgress) -> String {
    let current = progress
        .current_step_index
        .and_then(|index| progress.steps.get(index).map(|step| (index, step)));
    match (progress.state, current) {
        (WorkflowRunState::Ready, _) => command_message("Workflow is ready"),
        (WorkflowRunState::Running, Some((index, step)))
            if step.state == WorkflowStepState::Pending =>
        {
            command_message(format!(
                "Preparing step {} of {}: {}",
                index + 1,
                progress.steps.len(),
                step.title
            ))
        }
        (WorkflowRunState::Running, Some((index, step))) => command_message(format!(
            "Running step {} of {}: {}",
            index + 1,
            progress.steps.len(),
            step.title
        )),
        (WorkflowRunState::Running, None) => command_message("Workflow is running"),
        (WorkflowRunState::AwaitingConfirmation, Some((index, step))) => command_message(format!(
            "Waiting to confirm step {} of {}: {}",
            index + 1,
            progress.steps.len(),
            step.title
        )),
        (WorkflowRunState::AwaitingConfirmation, None) => {
            command_message("Waiting for confirmation")
        }
        (WorkflowRunState::Completed, _) => command_message("Workflow completed"),
        (WorkflowRunState::Failed, Some((_, step))) if step.state == WorkflowStepState::Unknown => {
            command_message(
                "The step result is unknown. Check the terminal; it will not be retried automatically",
            )
        }
        (WorkflowRunState::Failed, Some((index, step)))
            if step.state == WorkflowStepState::NotStarted =>
        {
            command_message(format!(
                "Step {} was not sent; review it before retrying: {}",
                index + 1,
                step.title
            ))
        }
        (WorkflowRunState::Failed, Some((index, step))) => command_message(format!(
            "Step {} failed: {}; exit code {:?}",
            index + 1,
            step.title,
            step.exit_code
        )),
        (WorkflowRunState::Failed, None) => command_message("Workflow failed"),
        (WorkflowRunState::Cancelled, Some((_, step)))
            if step.state == WorkflowStepState::Unknown =>
        {
            command_message(
                "Workflow cancelled; check the terminal because the current step result is unknown",
            )
        }
        (WorkflowRunState::Cancelled, _) => {
            command_message("Workflow cancelled; completed steps were retained")
        }
    }
}

pub(super) fn command_error_context(en_us: &'static str) -> &'static str {
    crate::locale::static_text(en_us)
}

fn snippet_definition_from_catalog(item: SnippetCatalogItem) -> SnippetDefinition {
    SnippetDefinition {
        id: item.id,
        title: item.title,
        command: item.template,
        description: (!item.description.is_empty()).then_some(item.description),
        tags: item.tags,
        sort_order: item.sort_order,
        scope: item.scope,
        category: Some(item.category),
        risk: item.risk,
        default_action: item.default_action,
        variables: item.variables,
        context_bindings: item.context_bindings,
        derived_from: item.derived_from,
    }
}

fn supports_validated_raw(kind: SnippetVariableKind) -> bool {
    matches!(
        kind,
        SnippetVariableKind::Port
            | SnippetVariableKind::Integer
            | SnippetVariableKind::Host
            | SnippetVariableKind::Service
            | SnippetVariableKind::Container
            | SnippetVariableKind::Enum
    )
}

fn transition_snippet_variable_kind(
    mut variable: SnippetVariable,
    kind: SnippetVariableKind,
) -> SnippetVariable {
    variable.kind = kind;
    variable.sensitive = kind == SnippetVariableKind::Secret;
    if variable.sensitive {
        variable.default_value = None;
        variable.suggestions.clear();
    }
    if variable.render_strategy == SnippetVariableRenderStrategy::ValidatedRaw
        && !supports_validated_raw(kind)
    {
        variable.render_strategy = SnippetVariableRenderStrategy::ShellArg;
    }
    variable
}

fn snippet_variable_kind_options() -> Vec<SnippetVariableKindOption> {
    [
        (SnippetVariableKind::Text, "Text"),
        (SnippetVariableKind::Path, "Path"),
        (SnippetVariableKind::Port, "Port"),
        (SnippetVariableKind::Integer, "Integer"),
        (SnippetVariableKind::Host, "Host"),
        (SnippetVariableKind::Url, "URL"),
        (SnippetVariableKind::Service, "Service"),
        (SnippetVariableKind::Container, "Container"),
        (SnippetVariableKind::Enum, "Enum"),
        (SnippetVariableKind::Secret, "Secret"),
        (SnippetVariableKind::Raw, "Raw text"),
    ]
    .into_iter()
    .map(|(kind, en_us)| SnippetVariableKindOption {
        kind,
        label: crate::locale::text(en_us),
    })
    .collect()
}

fn snippet_variable_render_strategy_options(
    kind: SnippetVariableKind,
) -> Vec<SnippetVariableRenderStrategyOption> {
    let strategies = if supports_validated_raw(kind) {
        vec![
            SnippetVariableRenderStrategy::ShellArg,
            SnippetVariableRenderStrategy::ValidatedRaw,
            SnippetVariableRenderStrategy::Literal,
        ]
    } else {
        vec![
            SnippetVariableRenderStrategy::ShellArg,
            SnippetVariableRenderStrategy::Literal,
        ]
    };
    strategies
        .into_iter()
        .map(|strategy| SnippetVariableRenderStrategyOption {
            strategy,
            label: crate::locale::text(match strategy {
                SnippetVariableRenderStrategy::ShellArg => "Shell argument quoting",
                SnippetVariableRenderStrategy::ValidatedRaw => "Validated raw insertion",
                SnippetVariableRenderStrategy::Literal => "Template literal",
            }),
        })
        .collect()
}

fn snippet_template_variable_names(command: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut search_from = 0;
    while search_from < command.len() {
        let Some(relative_open) = command[search_from..].find("{{") else {
            break;
        };
        let open = search_from + relative_open;
        let mut cursor = open + 2;
        while let Some(character) = command[cursor..].chars().next() {
            if !character.is_whitespace() {
                break;
            }
            cursor += character.len_utf8();
        }

        let name_start = cursor;
        let Some(first) = command[cursor..].chars().next() else {
            search_from = open + 1;
            continue;
        };
        if !first.is_ascii_alphabetic() {
            search_from = open + 1;
            continue;
        }
        cursor += first.len_utf8();
        while let Some(character) = command[cursor..].chars().next() {
            if !(character.is_ascii_alphanumeric() || character == '_') {
                break;
            }
            cursor += character.len_utf8();
        }
        let name_end = cursor;
        while let Some(character) = command[cursor..].chars().next() {
            if !character.is_whitespace() {
                break;
            }
            cursor += character.len_utf8();
        }

        if command[cursor..].starts_with("}}") {
            let name = command[name_start..name_end].to_owned();
            if !names.contains(&name) {
                names.push(name);
            }
            search_from = cursor + 2;
        } else {
            search_from = open + 1;
        }
    }
    names
}

fn new_snippet_variable_input(
    id: u64,
    variable: SnippetVariable,
    window: &mut Window,
    cx: &mut Context<CommandsView>,
) -> SnippetVariableInput {
    let current_kind = if variable.sensitive || variable.kind == SnippetVariableKind::Secret {
        SnippetVariableKind::Secret
    } else {
        variable.kind
    };
    let variable = transition_snippet_variable_kind(variable, current_kind);
    let kind_select =
        cx.new(|cx| SelectState::new(snippet_variable_kind_options(), None, window, cx));
    kind_select.update(cx, |select, cx| {
        select.set_selected_value(&current_kind, window, cx);
    });
    let render_strategy = variable.render_strategy;
    let render_strategy_select = cx.new(|cx| {
        SelectState::new(
            snippet_variable_render_strategy_options(current_kind),
            None,
            window,
            cx,
        )
    });
    render_strategy_select.update(cx, |select, cx| {
        select.set_selected_value(&render_strategy, window, cx);
    });

    let kind_subscription = cx.subscribe_in(
        &kind_select,
        window,
        move |view, _, event: &SelectEvent<Vec<SnippetVariableKindOption>>, window, cx| {
            if let SelectEvent::Confirm(Some(kind)) = event {
                view.set_snippet_variable_kind(id, *kind, window, cx);
            }
        },
    );
    let render_strategy_subscription = cx.subscribe_in(
        &render_strategy_select,
        window,
        move |view,
              _,
              event: &SelectEvent<Vec<SnippetVariableRenderStrategyOption>>,
              _window,
              cx| {
            if let SelectEvent::Confirm(Some(strategy)) = event {
                view.set_snippet_variable_render_strategy(id, *strategy, cx);
            }
        },
    );

    let initial = variable.default_value.clone().unwrap_or_default();
    let name = cx.new(|cx| InputState::new(window, cx).default_value(variable.name.clone()));
    let label = cx.new(|cx| InputState::new(window, cx).default_value(variable.label.clone()));
    let description = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(crate::locale::text("Describe what this variable is for"))
            .default_value(variable.description.clone())
    });
    let default_value = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(crate::locale::text("Default value (optional)"))
            .default_value(variable.default_value.clone().unwrap_or_default())
    });
    let suggestions = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(crate::locale::text("For example: dev, staging, prod"))
            .default_value(variable.suggestions.join(", "))
    });
    let validation = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(crate::locale::text("Safe subset only; checked on save"))
            .default_value(variable.validation.clone().unwrap_or_default())
    });
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(initial)
            .placeholder(crate::locale::text("Runtime value"))
    });
    let input_subscription = cx.subscribe_in(
        &input,
        window,
        |view, _, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                cx.notify();
            }
            InputEvent::PressEnter {
                secondary: false,
                shift: false,
            } => {
                view.submit_selected_snippet_default_action(window, cx);
            }
            _ => {}
        },
    );
    SnippetVariableInput {
        id,
        variable,
        name,
        label,
        description,
        default_value,
        suggestions,
        validation,
        input,
        kind_select,
        render_strategy_select,
        _kind_subscription: kind_subscription,
        _render_strategy_subscription: render_strategy_subscription,
        _input_subscription: input_subscription,
    }
}

fn new_context_binding_input(
    binding: SnippetContextBinding,
    window: &mut Window,
    cx: &mut Context<CommandsView>,
) -> SnippetContextBindingInput {
    let target = binding.target_id.clone().unwrap_or_default();
    SnippetContextBindingInput {
        binding,
        target_id: cx.new(|cx| InputState::new(window, cx).default_value(target)),
    }
}

fn suggestion_request(
    session: &SessionInfo,
    input: String,
    generation: u64,
) -> CommandSuggestionRequest {
    CommandSuggestionRequest {
        cursor: input.chars().count(),
        input,
        target: history_target_for_target(&session.target),
        session_id: Some(session.session_id.to_string()),
        pane_id: session_pane(session).map(|pane| pane.to_string()),
        profile_id: None,
        remote_host_id: session_host(&session.target).map(ToString::to_string),
        cwd: session_cwd(&session.target),
        shell: session_shell(&session.target),
        providers: Some(vec![
            SuggestionProviderKind::History,
            SuggestionProviderKind::Snippet,
        ]),
        limit: Some(8),
        mode: SuggestionQueryMode::Menu,
        generation: Some(generation),
        context_key: Some(session.session_id.to_string()),
    }
}

fn history_target_for_target(target: &SessionTarget) -> CommandHistoryTarget {
    match target {
        SessionTarget::Local(_) => CommandHistoryTarget::Local,
        SessionTarget::Ssh(_) => CommandHistoryTarget::Ssh,
        SessionTarget::Telnet(_) => CommandHistoryTarget::Telnet,
        SessionTarget::Serial(_) => CommandHistoryTarget::Serial,
        SessionTarget::Container(_) => CommandHistoryTarget::Container,
    }
}

fn session_pane(session: &SessionInfo) -> Option<&PaneId> {
    match &session.owner {
        SessionOwner::Ui { pane_id, .. } => Some(pane_id),
        SessionOwner::Service { .. } => None,
    }
}

fn session_host(target: &SessionTarget) -> Option<&dustterm_domain::identity::HostId> {
    match target {
        SessionTarget::Ssh(target) => Some(&target.host_id),
        SessionTarget::Container(target) => target.host_id.as_ref(),
        SessionTarget::Local(_) | SessionTarget::Telnet(_) | SessionTarget::Serial(_) => None,
    }
}

fn session_cwd(target: &SessionTarget) -> Option<String> {
    match target {
        SessionTarget::Local(target) => target.working_directory.as_ref(),
        SessionTarget::Ssh(target) => target.working_directory.as_ref(),
        SessionTarget::Telnet(_) | SessionTarget::Serial(_) | SessionTarget::Container(_) => None,
    }
    .map(|path| path.to_string_lossy().into_owned())
}

fn session_shell(target: &SessionTarget) -> Option<String> {
    let SessionTarget::Local(target) = target else {
        return None;
    };
    Some(
        std::path::Path::new(target.program.as_os_str())
            .file_name()
            .unwrap_or(target.program.as_os_str())
            .to_string_lossy()
            .into_owned(),
    )
}

fn broadcast_target(session: &SessionInfo) -> Option<BroadcastTarget> {
    let pane_id = session_pane(session)?.clone();
    Some(BroadcastTarget {
        pane_id,
        title: session_title(session),
        target: history_target_for_target(&session.target),
    })
}

fn broadcast_binding(session: &SessionInfo) -> Option<BroadcastSessionBinding> {
    Some(BroadcastSessionBinding {
        pane_id: session_pane(session)?.clone(),
        session_id: session.session_id.clone(),
        target: history_target_for_target(&session.target),
    })
}

fn session_title(session: &SessionInfo) -> String {
    match &session.owner {
        SessionOwner::Ui { pane_id, .. } => command_message(format!(
            "Pane {}",
            pane_id.as_str().chars().take(8).collect::<String>()
        )),
        SessionOwner::Service { .. } => command_message("Background session"),
    }
}

impl Drop for CommandsView {
    fn drop(&mut self) {
        self.history_read.cancel();
        cancel_owned_suggestion_request(&mut self.suggestion_cancellation);
        snippet_browser::cancel_snippet_page_request(&mut self.snippet_page_cancellation);
        snippet_browser::cancel_snippet_copy(self);
        if let Some(cancellation) = self.snippet_transfer_cancellation.take() {
            cancellation.cancel();
        }
        if let Some(cancellation) = self.snippet_manager_cancellation.take() {
            cancellation.cancel();
        }
        self.cancel_terminal_fill();
        if let Some(cancellation) = self.command_send_cancellation.take() {
            cancellation.cancel();
        }
    }
}

fn cancel_owned_suggestion_request(cancellation: &mut Option<CancellationToken>) {
    if let Some(cancellation) = cancellation.take() {
        cancellation.cancel();
    }
}

#[cfg(test)]
#[path = "../../tests/unit/commands_snippet_variable_policy.rs"]
mod snippet_variable_policy_tests;

#[cfg(test)]
#[path = "../../tests/unit/commands_suggestion_cancellation.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/commands_target_presentation.rs"]
mod target_presentation_tests;

#[cfg(test)]
#[path = "../../tests/unit/commands_history_read.rs"]
mod history_read_tests;

#[cfg(test)]
#[path = "../../tests/unit/commands_snippet_fill.rs"]
mod snippet_fill_tests;

#[cfg(test)]
#[path = "../../tests/unit/commands_send_operation.rs"]
mod send_operation_tests;

#[cfg(test)]
#[path = "../../tests/unit/commands_workflow_progress.rs"]
mod workflow_progress_tests;
