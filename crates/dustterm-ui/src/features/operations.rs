//! State and events of the server tools.

mod actions;
mod compose_yaml;
mod confirmations;
mod container_delete;
mod container_mutation;
mod container_panel;
mod forms;
mod quickref;
mod render;
mod state;

use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{Context, EventEmitter, Pixels, Point, ScrollHandle};
use dustterm_application::{
    ApplicationTaskExecutor,
    operations::{OperationsService, PortForwardDefinition, TmuxCapability},
    preferences::ThemeMode,
    sessions::UiSessionBinding,
};
use dustterm_domain::{
    files::FileEndpoint,
    identity::{HostId, PaneId},
    operations::{
        ComposeAction, ComposeProjectTarget, ContainerInspect, ContainerRuntime, ContainerStats,
        ContainerSummary, ContainerTarget, ForwardKind, ServerInfoSnapshot, ServerInfoTarget,
        TmuxPane, TmuxPaneCapture, TmuxSession, TmuxTarget, TmuxWindow,
    },
};
use tokio_util::sync::CancellationToken;

use crate::ui_motion::{TargetDataEntrance, motion_allowed};

use self::{
    forms::OperationsInputs,
    state::{
        DirtyOperationTargets, LatestRequestState, SectionPhase, SectionSelection, SectionState,
        ServerInfoHistory, ServerInfoPanel, TmuxMutationFeedback, TmuxMutationIdentity,
        defer_tmux_feedback, take_deferred_tmux_feedback,
    },
};

pub(crate) use compose_yaml::COMPOSE_YAML_PREVIEW_MAX_BYTES;
use container_panel::ContainerPanelActionTicket;
pub use container_panel::{
    ContainerPanelContext, ContainerPanelUnavailableReason, ContainerReadKind,
};
pub use state::ContainerMutationRequest;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SidebarContainerReveal {
    Waiting,
    Opened,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ActiveOperationsPaneTarget {
    Absent,
    Unavailable,
    Local,
    Ssh(HostId),
}

pub(crate) fn resolve_tool_rail_operation_target(
    pane_target: ActiveOperationsPaneTarget,
    selected_host_id: Option<HostId>,
) -> ToolRailOperationTarget {
    match pane_target {
        ActiveOperationsPaneTarget::Absent => selected_host_id
            .map_or(ToolRailOperationTarget::Unavailable, |host_id| {
                ToolRailOperationTarget::Ssh { host_id }
            }),
        ActiveOperationsPaneTarget::Unavailable => ToolRailOperationTarget::Unavailable,
        ActiveOperationsPaneTarget::Local => ToolRailOperationTarget::Local,
        ActiveOperationsPaneTarget::Ssh(host_id) => ToolRailOperationTarget::Ssh { host_id },
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ToolRailOperationTarget {
    Unavailable,
    Local,
    Ssh { host_id: HostId },
}

pub(crate) fn resolve_forward_add_host(
    tool_rail_target: Option<&ToolRailOperationTarget>,
    selected_host_id: Option<&HostId>,
) -> Option<HostId> {
    match tool_rail_target {
        Some(ToolRailOperationTarget::Ssh { host_id }) => Some(host_id.clone()),
        Some(ToolRailOperationTarget::Unavailable | ToolRailOperationTarget::Local) => None,
        None => selected_host_id.cloned(),
    }
}

pub(crate) fn resolve_ports_panel_target(
    target: ToolRailOperationTarget,
    container_target: Option<&ContainerTarget>,
) -> ToolRailOperationTarget {
    if container_target.is_some() {
        ToolRailOperationTarget::Unavailable
    } else {
        target
    }
}

pub(crate) fn forward_unavailable_hint(container_target: Option<&ContainerTarget>) -> &'static str {
    if container_target.is_some() {
        "The current container target cannot create SSH tunnels directly. Switch back to the host SSH target to manage port forwarding."
    } else {
        "Select an SSH host."
    }
}

pub(crate) fn resolve_forward_form_host(
    edit_host_id: Option<&HostId>,
    add_host_snapshot: Option<&HostId>,
) -> Option<HostId> {
    edit_host_id.or(add_host_snapshot).cloned()
}

pub(crate) fn forward_form_can_save(form_open: bool, host_id: Option<&HostId>) -> bool {
    form_open && host_id.is_some()
}

impl ToolRailOperationTarget {
    fn host_id(&self) -> Option<HostId> {
        match self {
            Self::Ssh { host_id } => Some(host_id.clone()),
            Self::Unavailable | Self::Local => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum OperationsEvent {
    RootConfirmationChanged,
    ForwardError { message: String },
    OpenContainerFilesRequested {
        container_panel_context: Option<ContainerPanelContext>,
        target: ContainerTarget,
        path: String,
    },
    ContainerExecRequested {
        container_panel_context: Option<ContainerPanelContext>,
        target: ContainerTarget,
        command: Vec<String>,
    },
    ContainerLogsRequested {
        container_panel_context: Option<ContainerPanelContext>,
        target: ContainerTarget,
        name: String,
    },
    ContainerPinRequested {
        context: Option<ContainerPanelContext>,
        target: ContainerTarget,
        container: Box<ContainerSummary>,
    },
    OpenComposeConfigRequested {
        container_panel_context: Option<ContainerPanelContext>,
        endpoint: FileEndpoint,
        selection_name: String,
        root_path: Option<String>,
    },
    ComposeYamlPreviewRequested {
        context: Option<ContainerPanelContext>,
        request_id: u64,
        endpoint: FileEndpoint,
    },
    ContainerMutationRequested {
        context: ContainerPanelContext,
        request: ContainerMutationRequest,
    },
    ComposeMutationRequested {
        context: ContainerPanelContext,
        target: ComposeProjectTarget,
        action: ComposeAction,
    },
    ContainerReadRequested {
        context: ContainerPanelContext,
        target: ContainerTarget,
        kind: ContainerReadKind,
    },
    ContainerRefreshRequested {
        context: ContainerPanelContext,
        runtime: ContainerRuntime,
    },
    SendTmuxQuickrefRequested {
        pane_id: PaneId,
        binding: UiSessionBinding,
        target: TmuxTarget,
        session_id: String,
        text: String,
        kind: TmuxQuickrefKind,
    },
    TmuxAttachRequested {
        target: TmuxTarget,
        session_id: String,
        session_name: String,
        terminal: Option<TmuxAttachTerminalBinding>,
    },
    TmuxDetachCurrentRequested {
        target: TmuxTarget,
        terminal: TmuxAttachTerminalBinding,
    },
    TmuxSnapshotUpdated {
        target: TmuxTarget,
        snapshot_generation: u64,
        sessions: Vec<TmuxSession>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TmuxQuickrefKind {
    Command,
    Shortcut,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TmuxQuickrefTerminalBinding {
    pub pane_id: PaneId,
    pub binding: UiSessionBinding,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TmuxAttachTarget {
    Local { profile_id: Option<String> },
    Ssh { host_id: HostId },
}

impl TmuxAttachTarget {
    pub fn to_tmux_target(&self) -> TmuxTarget {
        match self {
            Self::Local { profile_id } => TmuxTarget {
                profile_id: profile_id.clone(),
                ..TmuxTarget::default()
            },
            Self::Ssh { host_id } => TmuxTarget {
                host_id: Some(host_id.clone()),
                ..TmuxTarget::default()
            },
        }
    }

    pub fn host_id(&self) -> Option<&HostId> {
        match self {
            Self::Local { .. } => None,
            Self::Ssh { host_id } => Some(host_id),
        }
    }

    pub fn matches_tmux_target(&self, target: &TmuxTarget) -> bool {
        let bound = self.to_tmux_target();
        target.validate().is_ok()
            && target.host_id == bound.host_id
            && target.profile_id == bound.profile_id
    }
}

pub(super) fn tmux_attach_binding_matches_target(
    binding_target: Option<&TmuxAttachTarget>,
    target: &TmuxTarget,
) -> bool {
    binding_target.is_some_and(|binding| binding.matches_tmux_target(target))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TmuxAttachTerminalBinding {
    pub pane_id: PaneId,
    pub target: TmuxAttachTarget,
    pub binding: UiSessionBinding,
    pub working_directory: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TmuxAttachTransition {
    pub(super) owner_changed: bool,
    pub(super) reset_reads: bool,
    pub(super) load_sessions: bool,
}

fn plan_tmux_attach_transition(
    current: Option<&TmuxAttachTerminalBinding>,
    next: Option<&TmuxAttachTerminalBinding>,
    previous_target: &TmuxTarget,
    next_target: &TmuxTarget,
    target_available: bool,
    phase: SectionPhase,
    can_read: bool,
) -> TmuxAttachTransition {
    let owner_changed = match (current, next) {
        (Some(current), Some(next)) => {
            current.pane_id != next.pane_id
                || current.target != next.target
                || current.binding != next.binding
        }
        (None, None) => false,
        _ => true,
    };
    let target_changed = previous_target != next_target;
    let reset_reads = target_changed || !target_available;
    let load_sessions =
        target_available && can_read && (reset_reads || phase == SectionPhase::NotLoaded);
    TmuxAttachTransition {
        owner_changed,
        reset_reads,
        load_sessions,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TmuxDetachIntent {
    target: TmuxTarget,
    terminal: TmuxAttachTerminalBinding,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TmuxPendingAttachTicket {
    target: TmuxTarget,
    session_id: String,
    terminal: TmuxAttachTerminalBinding,
}

pub(super) fn desensitized_host_label(
    display_name: Option<&str>,
    subtitle: Option<&str>,
) -> String {
    if let Some(name) = display_name.map(str::trim).filter(|name| !name.is_empty()) {
        return name.to_owned();
    }
    if let Some(subtitle) = subtitle.map(str::trim).filter(|sub| !sub.is_empty()) {
        return subtitle.to_owned();
    }
    crate::locale::text("SSH host").to_string()
}

fn should_reload_containers_on_activate(
    phase: SectionPhase,
    needs_mutation_refresh: bool,
    is_dirty: bool,
) -> bool {
    phase == SectionPhase::NotLoaded
        || (phase != SectionPhase::Loading && (needs_mutation_refresh || is_dirty))
}

fn tmux_detach_terminal_matches(
    expected: &TmuxAttachTerminalBinding,
    current: &TmuxAttachTerminalBinding,
) -> bool {
    expected.pane_id == current.pane_id
        && expected.target == current.target
        && expected.binding == current.binding
}

fn tmux_detach_intent_matches_current(
    intent: &TmuxDetachIntent,
    target: &TmuxTarget,
    terminal: &TmuxAttachTerminalBinding,
) -> bool {
    &intent.target == target
        && tmux_detach_terminal_matches(&intent.terminal, terminal)
        && terminal.target.matches_tmux_target(target)
}

fn tmux_detach_intent_can_send(
    intent: &TmuxDetachIntent,
    target: &TmuxTarget,
    terminal: &TmuxAttachTerminalBinding,
    detach_request_pending: bool,
    busy: bool,
) -> bool {
    !detach_request_pending && !busy && tmux_detach_intent_matches_current(intent, target, terminal)
}

impl EventEmitter<OperationsEvent> for OperationsView {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationsSection {
    ServerInfo,
    Containers,
    Tmux,
    PortForwards,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerInfoRefreshInterval {
    Manual,
    OneSecond,
    ThreeSeconds,
    FiveSeconds,
    TenSeconds,
    ThirtySeconds,
    SixtySeconds,
    FiveMinutes,
}

impl ServerInfoRefreshInterval {
    pub(super) const OPTIONS: [Self; 8] = [
        Self::Manual,
        Self::OneSecond,
        Self::ThreeSeconds,
        Self::FiveSeconds,
        Self::TenSeconds,
        Self::ThirtySeconds,
        Self::SixtySeconds,
        Self::FiveMinutes,
    ];

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::OneSecond => "1s",
            Self::ThreeSeconds => "3s",
            Self::FiveSeconds => "5s",
            Self::TenSeconds => "10s",
            Self::ThirtySeconds => "30s",
            Self::SixtySeconds => "60s",
            Self::FiveMinutes => "5min",
        }
    }

    pub(super) fn period(self, panel_active: bool) -> Option<Duration> {
        if !panel_active {
            return None;
        }
        let configured = match self {
            Self::Manual => return None,
            Self::OneSecond => Duration::from_secs(1),
            Self::ThreeSeconds => Duration::from_secs(3),
            Self::FiveSeconds => Duration::from_secs(5),
            Self::TenSeconds => Duration::from_secs(10),
            Self::ThirtySeconds => Duration::from_secs(30),
            Self::SixtySeconds => Duration::from_secs(60),
            Self::FiveMinutes => Duration::from_secs(300),
        };
        Some(configured)
    }
}

#[derive(Clone)]
struct ServerMonitorConfiguration {
    revision: u64,
    server_generation: u64,
    immediate_revision: u64,
    manual_refresh_revision: u64,
    consecutive_failures: u32,
    panel_active: bool,
    server_section_visible: bool,
    interval: ServerInfoRefreshInterval,
    wake: CancellationToken,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum DetailReadPhase {
    #[default]
    Idle,
    Loading,
    Ready,
    Cancelled,
    Failed,
}

pub(super) struct DetailReadState<Target, Value> {
    target: Option<Target>,
    data: Option<Value>,
    phase: DetailReadPhase,
    feedback: Option<String>,
}

impl<Target, Value> Default for DetailReadState<Target, Value> {
    fn default() -> Self {
        Self {
            target: None,
            data: None,
            phase: DetailReadPhase::Idle,
            feedback: None,
        }
    }
}

impl<Target: PartialEq, Value> DetailReadState<Target, Value> {
    pub(super) fn begin(&mut self, target: Target) {
        if self.target.as_ref() != Some(&target) {
            self.data = None;
        }
        self.target = Some(target);
        self.phase = DetailReadPhase::Loading;
        self.feedback = None;
    }

    pub(super) fn complete(&mut self, target: &Target, result: Result<Value, String>) -> bool {
        if self.target.as_ref() != Some(target) || self.phase != DetailReadPhase::Loading {
            return false;
        }
        match result {
            Ok(data) => {
                self.data = Some(data);
                self.phase = DetailReadPhase::Ready;
                self.feedback = None;
            }
            Err(message) => {
                self.phase = DetailReadPhase::Failed;
                self.feedback = Some(message);
            }
        }
        true
    }

    pub(super) fn cancel(&mut self, message: String) -> bool {
        if self.phase != DetailReadPhase::Loading {
            return false;
        }
        self.phase = DetailReadPhase::Cancelled;
        self.feedback = Some(message);
        true
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn phase(&self) -> DetailReadPhase {
        self.phase
    }

    pub(super) fn data(&self) -> Option<&Value> {
        self.data.as_ref()
    }

    pub(super) fn feedback(&self) -> Option<&str> {
        self.feedback.as_deref()
    }

    pub(super) fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    pub(super) fn has_state(&self) -> bool {
        self.target.is_some()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContainerOutputTarget {
    pub(super) target: ContainerTarget,
    pub(super) kind: ContainerOutputKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContainerOutputKind {
    Logs,
    Stats,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ContainerOutputData {
    Logs(String),
    Stats(ContainerStats),
}

impl ContainerOutputData {
    pub(super) fn display_text(&self) -> String {
        match self {
            Self::Logs(output) => output.clone(),
            Self::Stats(stats) => format!(
                "CPU {} · {} {} / {} · {} {} · {} {} · PIDs {}",
                stats.cpu_percent.as_deref().unwrap_or("—"),
                crate::locale::text("memory"),
                stats.memory_usage.as_deref().unwrap_or("—"),
                stats.memory_percent.as_deref().unwrap_or("—"),
                crate::locale::text("network"),
                stats.network_io.as_deref().unwrap_or("—"),
                crate::locale::text("disk"),
                stats.block_io.as_deref().unwrap_or("—"),
                stats.pids.as_deref().unwrap_or("—"),
            ),
        }
    }

    pub(super) fn stats(&self) -> Option<&ContainerStats> {
        match self {
            Self::Stats(stats) => Some(stats),
            Self::Logs(_) => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct TmuxSnapshot {
    pub(super) capability: TmuxCapability,
    pub(super) sessions: Vec<TmuxSession>,
}

#[derive(Default)]
pub(super) struct TmuxDetailState {
    pub(super) session_id: Option<String>,
    pub(super) session_name: Option<String>,
    pub(super) windows: Option<Vec<TmuxWindow>>,
    pub(super) windows_loading: bool,
    pub(super) windows_error: Option<String>,
    pub(super) panes: Option<Vec<TmuxPane>>,
    pub(super) panes_loading: bool,
    pub(super) panes_error: Option<String>,
    pub(super) capture: Option<TmuxPaneCapture>,
    pub(super) capture_loading: bool,
    pub(super) capture_error: Option<String>,
    pub(super) pane_target_window_id: Option<String>,
    pub(super) capture_target_pane_id: Option<String>,
    pub(super) generation: u64,
    pub(super) cancellation: Option<CancellationToken>,
    capture_request: LatestRequestState,
}

impl TmuxDetailState {
    pub(super) fn cancel_pending_reads(&mut self) {
        let mut list_read_cancelled = false;
        if self.windows_loading || self.panes_loading {
            if let Some(cancellation) = self.cancellation.take() {
                cancellation.cancel();
            }
            let message = crate::locale::text(
                "Read cancelled; click this session's “Windows / panes” action to retry.",
            )
            .to_string();
            if self.windows_loading {
                self.windows_loading = false;
                self.windows_error = Some(message.clone());
            }
            if self.panes_loading {
                self.panes_loading = false;
                self.panes_error = Some(
                    crate::locale::text("Pane list cancelled; click the current window to retry.")
                        .to_string(),
                );
            }
            self.generation = self.generation.wrapping_add(1).max(1);
            list_read_cancelled = true;
        }
        if self.capture_loading {
            self.capture_request.cancel_pending();
            self.capture_loading = false;
            self.capture_error = Some(
                crate::locale::text(
                    "Capture cancelled; click this pane's “Capture 200 lines” action to retry.",
                )
                .to_string(),
            );
        }
        if list_read_cancelled {
            self.cancellation = None;
        }
    }
}

pub struct OperationsView {
    operations: Arc<OperationsService>,
    executor: ApplicationTaskExecutor,
    host_target: Option<HostId>,
    tool_rail_target: Option<ToolRailOperationTarget>,
    tool_rail_container_target: Option<ContainerTarget>,
    host_display_names: HashMap<HostId, gpui_kit::SharedString>,
    host_subtitles: HashMap<HostId, gpui_kit::SharedString>,
    active: bool,
    runtime: ContainerRuntime,
    container_generation: u64,
    target_generation: u64,
    tmux_view_generation: u64,
    server_info_target: ServerInfoTarget,
    server_generation: u64,
    server: SectionState<ServerInfoSnapshot>,
    server_info_panel: ServerInfoPanel,
    server_history: ServerInfoHistory,
    server_network_filter: render::server::ServerNetworkFilter,
    server_process_sort: render::server::ServerProcessSort,
    #[allow(dead_code)]
    pub(in crate::features::operations) server_cpu_cores_expanded: bool,
    #[allow(dead_code)]
    pub(in crate::features::operations) server_system_details_expanded: bool,
    #[allow(dead_code)]
    pub(in crate::features::operations) server_disk_filter: state::ServerDiskFilter,
    #[allow(dead_code)]
    pub(in crate::features::operations) server_net_expanded: bool,
    #[allow(dead_code)]
    pub(in crate::features::operations) server_processes_expanded: bool,
    server_refresh_interval: ServerInfoRefreshInterval,
    server_monitor_revision: u64,
    server_monitor_immediate_revision: u64,
    server_monitor_manual_refresh_revision: u64,
    server_consecutive_failures: u32,
    server_monitor_started: bool,
    server_monitor_cancellation: CancellationToken,
    server_monitor_wake: CancellationToken,
    containers: SectionState<Vec<ContainerSummary>>,
    container_host: render::container_panel::ContainerHostPresentation,
    container_list_scroll: Option<Point<Pixels>>,
    container_project_scroll: Option<Point<Pixels>>,
    operations_scroll: ScrollHandle,
    compose_yaml: compose_yaml::ComposeYamlPreviewState,
    compose_yaml_origin: state::ComposeYamlOrigin,
    compose_projects: Vec<ComposeProjectTarget>,
    compose_pending_down: Option<ComposeProjectTarget>,
    compose_pending_context: Option<ContainerPanelContext>,
    confirmed_compose_down: Option<(ContainerPanelContext, ComposeProjectTarget)>,
    container_mutations: container_mutation::ContainerMutationTracker,
    confirmation_focus: Option<gpui_kit::FocusHandle>,
    self_entity: Option<gpui_kit::WeakEntity<Self>>,
    tmux: SectionState<TmuxSnapshot>,
    forwards: SectionState<Vec<dustterm_application::operations::ManagedPortForwardSnapshot>>,
    dirty_targets: DirtyOperationTargets,
    server_data_entrance: TargetDataEntrance,
    container_data_entrance: TargetDataEntrance,
    tmux_data_entrance: TargetDataEntrance,
    forward_data_entrance: TargetDataEntrance,
    forward_watch_cancellation: CancellationToken,
    forward_watch_started: bool,
    forward_watch_generation: u64,
    busy: bool,
    mutation_cancellation: Option<CancellationToken>,
    status: Option<String>,
    status_is_success: bool,
    deferred_container_feedback: VecDeque<(Option<HostId>, ContainerRuntime, String)>,
    deferred_tmux_feedback: VecDeque<TmuxMutationFeedback>,
    deferred_tmux_feedback_losses: state::TmuxFeedbackLosses,
    container_output: DetailReadState<ContainerOutputTarget, ContainerOutputData>,
    container_inspect: DetailReadState<ContainerTarget, ContainerInspect>,
    container_panel_context: Option<ContainerPanelContext>,
    container_info_tab: ContainerReadKind,
    container_inspect_request: LatestRequestState,
    container_output_request: LatestRequestState,
    container_search: String,
    container_delete_confirmation: Option<container_delete::ContainerDeleteConfirmation>,
    container_output_target_label: Option<String>,
    tmux_details: TmuxDetailState,
    tmux_panel: render::tmux::TmuxPanelPresentation,
    tmux_snapshot_generation: u64,
    tmux_current_session_id: Option<String>,
    tmux_current_session_name: Option<String>,
    tmux_quickref_binding: Option<TmuxQuickrefTerminalBinding>,
    tmux_attach_binding: Option<TmuxAttachTerminalBinding>,
    tmux_pending_attach: Option<TmuxPendingAttachTicket>,
    tmux_detach_pending: Option<TmuxDetachIntent>,
    tmux_pending_kill: Option<String>,
    tmux_rename_target: Option<String>,
    tmux_dialog_context: Option<(TmuxTarget, u64)>,
    tmux_create_cwd_snapshot: Option<Option<String>>,
    tmux_dialog_session: Option<TmuxSession>,
    tmux_quickref_open: bool,
    tmux_create_form_open: bool,
    forward_kind: ForwardKind,
    forward_edit_expected: Option<PortForwardDefinition>,
    forward_edit_was_active: bool,
    forward_edit_transient_id: Option<String>,
    forward_add_host_expected: Option<HostId>,
    pub(super) forward_form_error: Option<String>,
    forward_save_pending: Option<PortForwardDefinition>,
    forward_pending_delete: Option<(PortForwardDefinition, u64)>,
    theme_mode: ThemeMode,
    compact_layout: bool,
    section_selection: SectionSelection,
    initialized: bool,
    inputs: Option<OperationsInputs>,
}

impl OperationsView {
    pub(crate) fn window_transfer_blocked(&self, cx: &gpui_kit::App) -> bool {
        self.busy
            || self.mutation_cancellation.is_some()
            || self.compose_pending_down.is_some()
            || self.compose_pending_context.is_some()
            || self.confirmed_compose_down.is_some()
            || self.container_delete_confirmation.is_some()
            || self
                .container_mutations
                .blocks_scope(&self.host_target, self.runtime)
            || !self.deferred_container_feedback.is_empty()
            || !self.deferred_tmux_feedback.is_empty()
            || self.deferred_tmux_feedback_losses != 0
            || self.tmux_detach_pending.is_some()
            || self.tmux_pending_kill.is_some()
            || self.tmux_rename_target.is_some()
            || self.tmux_create_form_open
            || self.forward_save_pending.is_some()
            || self.forward_pending_delete.is_some()
            || self
                .inputs
                .as_ref()
                .is_some_and(|inputs| inputs.window_transfer_blocked(cx))
    }

    pub fn new(operations: Arc<OperationsService>, executor: ApplicationTaskExecutor) -> Self {
        Self {
            operations,
            executor,
            host_target: None,
            tool_rail_target: None,
            tool_rail_container_target: None,
            host_display_names: HashMap::new(),
            host_subtitles: HashMap::new(),
            active: true,
            runtime: ContainerRuntime::Docker,
            container_generation: 1,
            target_generation: 1,
            tmux_view_generation: 1,
            server_info_target: ServerInfoTarget::Local,
            server_generation: 1,
            server: SectionState::new(),
            server_info_panel: ServerInfoPanel::default(),
            server_history: ServerInfoHistory::default(),
            server_network_filter: Default::default(),
            server_process_sort: Default::default(),
            server_cpu_cores_expanded: false,
            server_system_details_expanded: false,
            server_disk_filter: state::ServerDiskFilter::default(),
            server_net_expanded: false,
            server_processes_expanded: false,
            server_refresh_interval: ServerInfoRefreshInterval::ThreeSeconds,
            server_monitor_revision: 1,
            server_monitor_immediate_revision: 1,
            server_monitor_manual_refresh_revision: 0,
            server_consecutive_failures: 0,
            server_monitor_started: false,
            server_monitor_cancellation: CancellationToken::new(),
            server_monitor_wake: CancellationToken::new(),
            containers: SectionState::new(),
            container_host: Default::default(),
            container_list_scroll: None,
            container_project_scroll: None,
            operations_scroll: ScrollHandle::new(),
            compose_yaml: Default::default(),
            compose_yaml_origin: state::ComposeYamlOrigin::default(),
            compose_projects: Vec::new(),
            compose_pending_down: None,
            compose_pending_context: None,
            confirmed_compose_down: None,
            container_mutations: Default::default(),
            confirmation_focus: None,
            self_entity: None,
            tmux: SectionState::new(),
            forwards: SectionState::new(),
            dirty_targets: DirtyOperationTargets::default(),
            server_data_entrance: TargetDataEntrance::default(),
            container_data_entrance: TargetDataEntrance::default(),
            tmux_data_entrance: TargetDataEntrance::default(),
            forward_data_entrance: TargetDataEntrance::default(),
            forward_watch_cancellation: CancellationToken::new(),
            forward_watch_started: false,
            forward_watch_generation: 0,
            busy: false,
            mutation_cancellation: None,
            status: None,
            status_is_success: false,
            deferred_container_feedback: VecDeque::new(),
            deferred_tmux_feedback: VecDeque::new(),
            deferred_tmux_feedback_losses: 0,
            container_output: DetailReadState::default(),
            container_inspect: DetailReadState::default(),
            container_panel_context: None,
            container_info_tab: ContainerReadKind::Inspect,
            container_inspect_request: LatestRequestState::default(),
            container_output_request: LatestRequestState::default(),
            container_search: String::new(),
            container_delete_confirmation: None,
            container_output_target_label: None,
            tmux_details: TmuxDetailState::default(),
            tmux_panel: Default::default(),
            tmux_snapshot_generation: 0,
            tmux_current_session_id: None,
            tmux_current_session_name: None,
            tmux_quickref_binding: None,
            tmux_attach_binding: None,
            tmux_pending_attach: None,
            tmux_detach_pending: None,
            tmux_pending_kill: None,
            tmux_rename_target: None,
            tmux_dialog_context: None,
            tmux_create_cwd_snapshot: None,
            tmux_dialog_session: None,
            tmux_quickref_open: false,
            tmux_create_form_open: false,
            forward_kind: ForwardKind::Local,
            forward_edit_expected: None,
            forward_edit_was_active: false,
            forward_edit_transient_id: None,
            forward_add_host_expected: None,
            forward_form_error: None,
            forward_save_pending: None,
            forward_pending_delete: None,
            theme_mode: ThemeMode::System,
            compact_layout: false,
            section_selection: SectionSelection::dashboard(),
            initialized: false,
            inputs: None,
        }
    }

    pub(super) fn clear_status(&mut self, cx: &mut Context<Self>) {
        if self.status.is_none() && !self.status_is_success {
            return;
        }
        self.status = None;
        self.status_is_success = false;
        cx.notify();
    }

    pub(super) fn host_display_label(&self, host_id: &HostId) -> String {
        desensitized_host_label(
            self.host_display_names
                .get(host_id)
                .map(|name| name.as_ref()),
            self.host_subtitles.get(host_id).map(|sub| sub.as_ref()),
        )
    }

    #[allow(dead_code)]
    pub(in crate::features::operations) fn server_background_refreshing(&self) -> bool {
        self.server.is_background_loading()
    }

    #[allow(dead_code)]
    pub(in crate::features::operations) fn toggle_server_cpu_cores_expanded(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.server_cpu_cores_expanded = !self.server_cpu_cores_expanded;
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::features::operations) fn toggle_server_system_details_expanded(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.server_system_details_expanded = !self.server_system_details_expanded;
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::features::operations) fn set_server_disk_filter(
        &mut self,
        filter: state::ServerDiskFilter,
        cx: &mut Context<Self>,
    ) {
        if self.server_disk_filter == filter {
            return;
        }
        self.server_disk_filter = filter;
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::features::operations) fn toggle_server_net_expanded(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.server_net_expanded = !self.server_net_expanded;
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::features::operations) fn toggle_server_processes_expanded(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        self.server_processes_expanded = !self.server_processes_expanded;
        cx.notify();
    }

    #[allow(dead_code)]
    pub(in crate::features::operations) fn set_compose_yaml_origin(
        &mut self,
        origin: state::ComposeYamlOrigin,
    ) {
        self.compose_yaml_origin = origin;
    }

    #[allow(dead_code)]
    pub(in crate::features::operations) fn compose_yaml_origin(&self) -> state::ComposeYamlOrigin {
        self.compose_yaml_origin
    }

    pub(in crate::features::operations) fn return_from_compose_yaml(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        match self.compose_yaml_origin {
            state::ComposeYamlOrigin::List => {
                self.back_to_container_list();
            }
            state::ComposeYamlOrigin::Overview => {
                self.container_host
                    .set_project_tab(render::container_panel::ComposeProjectTab::Overview);
                self.scroll_operations_to_top();
            }
            state::ComposeYamlOrigin::Containers => {
                self.container_host
                    .set_project_tab(render::container_panel::ComposeProjectTab::Containers);
                self.restore_container_project_scroll();
            }
        }
        self.compose_yaml_origin = state::ComposeYamlOrigin::Overview;
        cx.notify();
    }

    pub(super) fn default_start_after_forward_save(&self) -> bool {
        self.forward_edit_expected.is_none() || self.forward_edit_was_active
    }

    #[allow(dead_code)]
    pub(in crate::features::operations) fn forward_form_error(&self) -> Option<&str> {
        self.forward_form_error.as_deref()
    }

    pub(super) fn can_cancel_mutation(&self) -> bool {
        self.mutation_cancellation.is_some()
    }

    pub(super) fn mutation_cancel_requested(&self) -> bool {
        self.mutation_cancellation
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
    }

    pub(crate) fn tmux_snapshot_generation(&self) -> u64 {
        self.tmux_snapshot_generation
    }

    pub(crate) fn report_tmux_attach_queued(
        &mut self,
        target: &TmuxTarget,
        session_id: &str,
        session_name: &str,
        terminal: &TmuxAttachTerminalBinding,
        cx: &mut Context<Self>,
    ) {
        let pending = self.tmux_pending_attach.take();
        let current_target = self.tmux_target();
        let matches_pending = pending.as_ref().is_some_and(|ticket| {
            &ticket.target == target
                && ticket.session_id == session_id
                && &ticket.terminal == terminal
        });
        let current_context = target == &current_target
            && self.tmux_attach_binding.as_ref() == Some(terminal)
            && !session_id.trim().is_empty()
            && terminal.target.matches_tmux_target(target)
            && (matches_pending || self.tmux_details.session_id.as_deref() == Some(session_id));
        if current_context && self.is_fixed_tmux_view() {
            self.status = None;
            self.status_is_success = false;
        } else if current_context {
            self.status = Some(
                crate::locale::text(
                    format!(
                        "Queued the attach command for tmux session “{session_name}”; verify its terminal output, then refresh sessions to confirm the connection."
                    ),
                )
                .to_string(),
            );
            self.status_is_success = true;
        }
        cx.notify();
    }

    pub(crate) fn report_tmux_action_rejected(
        &mut self,
        target: &TmuxTarget,
        message: String,
        cx: &mut Context<Self>,
    ) {
        self.tmux_pending_attach = None;
        if self.active && &self.tmux_target() == target {
            self.status = Some(message);
            self.status_is_success = false;
            cx.notify();
        }
    }

    #[allow(dead_code)]
    pub(in crate::features::operations) fn tmux_detach_ready(&self) -> bool {
        self.current_tmux_attach_intent().is_some()
    }

    fn current_tmux_attach_intent(&self) -> Option<TmuxDetachIntent> {
        if !self.tmux_target_available()
            || self.busy
            || (self.tmux_current_session_id.is_none() && self.tmux_current_session_name.is_none())
        {
            return None;
        }
        let target = self.tmux_target();
        let terminal = self.tmux_attach_binding.as_ref()?;
        let intent = TmuxDetachIntent {
            target,
            terminal: terminal.clone(),
        };
        tmux_detach_intent_can_send(
            &intent,
            &intent.target,
            terminal,
            self.tmux_detach_pending.is_some(),
            self.busy,
        )
        .then_some(intent)
    }

    fn request_tmux_detach_current(&mut self, cx: &mut Context<Self>) {
        let Some(intent) = self.current_tmux_attach_intent() else {
            return;
        };
        self.tmux_detach_pending = Some(intent.clone());
        cx.emit(OperationsEvent::TmuxDetachCurrentRequested {
            target: intent.target,
            terminal: intent.terminal,
        });
        cx.notify();
    }

    pub(crate) fn tmux_detach_request_is_current(
        &self,
        target: &TmuxTarget,
        terminal: &TmuxAttachTerminalBinding,
    ) -> bool {
        let Some(pending) = self.tmux_detach_pending.as_ref() else {
            return false;
        };
        let current = TmuxDetachIntent {
            target: target.clone(),
            terminal: terminal.clone(),
        };
        if !self.tmux_target_available()
            || self.busy
            || (self.tmux_current_session_id.is_none() && self.tmux_current_session_name.is_none())
            || target != &self.tmux_target()
            || !self
                .tmux_attach_binding
                .as_ref()
                .is_some_and(|current| tmux_detach_terminal_matches(terminal, current))
            || pending != &current
            || !tmux_detach_intent_matches_current(pending, target, terminal)
        {
            return false;
        }
        true
    }

    pub(crate) fn report_tmux_detach_current_result(
        &mut self,
        target: &TmuxTarget,
        terminal: &TmuxAttachTerminalBinding,
        queued: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.tmux_detach_pending.clone() else {
            return;
        };
        if !tmux_detach_intent_matches_current(&pending, target, terminal) {
            return;
        }
        let current_context = target == &self.tmux_target()
            && self
                .tmux_attach_binding
                .as_ref()
                .is_some_and(|current| tmux_detach_terminal_matches(terminal, current));
        self.tmux_detach_pending = None;
        if !current_context {
            cx.notify();
            return;
        }
        if queued && self.is_fixed_tmux_view() {
            self.status = None;
            self.status_is_success = false;
        } else if queued {
            self.status = Some(
                crate::locale::text(
                    "Sent the default tmux detach shortcut Ctrl+B,d; verify the terminal output, then refresh sessions. For a custom prefix, use the shortcut reference.",
                )
                .to_string(),
            );
            self.status_is_success = true;
        } else {
            self.status = Some(
                crate::locale::text(
                    "Could not send the tmux detach shortcut to the current terminal; check the target binding and retry.",
                )
                .to_string(),
            );
            self.status_is_success = false;
        }
        cx.notify();
    }

    pub fn refresh_locale(&mut self, window: &mut gpui_kit::Window, cx: &mut Context<Self>) {
        if let Some(inputs) = self.inputs.as_ref() {
            inputs.refresh_locale(window, cx);
        }
    }

    pub fn new_panel(
        operations: Arc<OperationsService>,
        executor: ApplicationTaskExecutor,
        section: OperationsSection,
    ) -> Self {
        let mut view = Self::new(operations, executor);
        view.section_selection = SectionSelection::fixed(section);
        view.active = false;
        view
    }

    pub fn with_initial_container_panel_context(mut self, context: ContainerPanelContext) -> Self {
        self.apply_container_panel_context(context.clone());
        self.container_panel_context = Some(context);
        self
    }

    pub fn set_container_panel_context(
        &mut self,
        context: ContainerPanelContext,
        cx: &mut Context<Self>,
    ) {
        if self.container_panel_context.as_ref() == Some(&context) {
            return;
        }
        let previous_container_scope = (self.host_target.clone(), self.runtime);
        let previous_was_unavailable = matches!(
            self.container_panel_context,
            Some(ContainerPanelContext::Unavailable { .. })
        );
        if matches!(context, ContainerPanelContext::Unavailable { .. }) {
            let was_unavailable = matches!(
                self.container_panel_context,
                Some(ContainerPanelContext::Unavailable { .. })
            );
            if !was_unavailable && self.active {
                self.leave_container_page_scroll();
            } else {
                self.scroll_operations_to_top();
            }
            self.container_panel_context = Some(context.clone());
            self.apply_container_panel_context(context);
            self.container_delete_confirmation = None;
            self.compose_pending_down = None;
            self.compose_pending_context = None;
            self.confirmed_compose_down = None;
            cx.emit(OperationsEvent::RootConfirmationChanged);
            self.arm_container_data_entrance_if_changed(&previous_container_scope, cx);
            cx.notify();
            return;
        }
        let same_host = self
            .container_panel_context
            .as_ref()
            .is_some_and(|previous| container_panel::same_host_context_scope(previous, &context));
        if same_host {
            self.container_panel_context = Some(context);
            self.container_delete_confirmation = None;
            self.compose_pending_down = None;
            self.compose_pending_context = None;
            self.confirmed_compose_down = None;
            cx.emit(OperationsEvent::RootConfirmationChanged);
            cx.notify();
            return;
        }
        let preserve_container_snapshot =
            self.container_panel_context
                .as_ref()
                .is_some_and(|current| {
                    container_panel::same_container_info_identity(current, &context)
                });
        if preserve_container_snapshot {
            self.container_panel_context = Some(context);
            cx.notify();
            return;
        }

        self.container_panel_context = Some(context.clone());
        self.apply_container_panel_context(context.clone());
        let scope_changed = self
            .container_host
            .reset_for_target(self.host_target.as_ref(), self.runtime);
        self.target_generation = self.target_generation.wrapping_add(1).max(1);
        self.container_generation = self.container_generation.wrapping_add(1).max(1);
        self.container_inspect_request.cancel_pending();
        self.container_output_request.cancel_pending();
        if scope_changed {
            self.compose_yaml_origin = state::ComposeYamlOrigin::Overview;
            self.compose_yaml.invalidate();
            self.containers.reset(self.container_generation);
            self.container_inspect.reset();
            self.container_output.reset();
            self.container_output_target_label = None;
            self.compose_projects.clear();
            self.reset_operations_scroll();
        } else if matches!(
            self.container_host.page(),
            render::container_panel::ContainerHostPage::List
        ) {
            self.container_project_scroll = None;
            self.restore_container_list_scroll();
        } else if matches!(
            self.container_host.page(),
            render::container_panel::ContainerHostPage::ComposeProject { .. }
        ) {
            self.restore_container_project_scroll();
        } else {
            self.scroll_operations_to_top();
        }
        if !scope_changed {
            self.cancel_interrupted_container_reads();
        }
        self.compose_pending_down = None;
        self.compose_pending_context = None;
        self.confirmed_compose_down = None;
        self.container_delete_confirmation = None;
        self.status = None;
        self.status_is_success = false;
        self.restore_deferred_container_feedback(&context);
        if !previous_was_unavailable {
            self.arm_container_data_entrance_if_changed(&previous_container_scope, cx);
        }
        cx.emit(OperationsEvent::RootConfirmationChanged);
        if self.active && self.initialized {
            self.reload_container_context(cx);
        }
        cx.notify();
    }

    pub fn container_panel_context(&self) -> Option<&ContainerPanelContext> {
        self.container_panel_context.as_ref()
    }

    fn leave_container_page_scroll(&mut self) {
        match self.container_host.page() {
            render::container_panel::ContainerHostPage::List => {
                self.container_list_scroll = Some(self.operations_scroll.offset());
                self.container_project_scroll = None;
            }
            render::container_panel::ContainerHostPage::ComposeProject { .. } => {
                self.container_project_scroll = Some(self.operations_scroll.offset());
            }
            render::container_panel::ContainerHostPage::Container { .. } => {}
        }
        self.operations_scroll.set_offset(Default::default());
    }

    fn restore_container_list_scroll(&mut self) {
        let offset = self.container_list_scroll.take().unwrap_or_default();
        self.operations_scroll.set_offset(offset);
    }

    fn restore_container_project_scroll(&mut self) {
        let offset = self.container_project_scroll.take().unwrap_or_default();
        self.operations_scroll.set_offset(offset);
    }

    fn clear_container_project_scroll(&mut self) {
        self.container_project_scroll = None;
    }

    pub(super) fn back_to_container_list(&mut self) {
        self.container_host.navigate_to_list();
        self.compose_yaml_origin = state::ComposeYamlOrigin::Overview;
        self.container_project_scroll = None;
        self.restore_container_list_scroll();
    }

    fn scroll_operations_to_top(&mut self) {
        self.operations_scroll.set_offset(Default::default());
    }

    fn reset_operations_scroll(&mut self) {
        self.container_list_scroll = None;
        self.container_project_scroll = None;
        self.operations_scroll.set_offset(Default::default());
    }

    fn cancel_interrupted_container_reads(&mut self) {
        if self.container_inspect.phase() == DetailReadPhase::Loading {
            self.container_inspect.cancel(
                crate::locale::text(
                    "The container details read was interrupted; refresh to retry.",
                )
                .to_string(),
            );
        }
        if self.container_output.phase() == DetailReadPhase::Loading {
            self.container_output.cancel(
                crate::locale::text("The container stats read was interrupted; refresh to retry.")
                    .to_string(),
            );
        }
        self.compose_yaml.cancel_pending_preview();
    }

    pub(crate) fn reveal_sidebar_container(
        &mut self,
        expected: &ContainerPanelContext,
        target: &ContainerTarget,
        cx: &mut Context<Self>,
    ) -> SidebarContainerReveal {
        if !self.active || self.container_panel_context.as_ref() != Some(expected) {
            return SidebarContainerReveal::Waiting;
        }
        let host_matches = match expected {
            ContainerPanelContext::Host { host_id, .. } => host_id == &target.host_id,
            ContainerPanelContext::WorkspaceHost { host_id, .. } => {
                target.host_id.as_ref() == Some(host_id)
            }
            _ => false,
        };
        if !host_matches || target.host_id.is_none() {
            return SidebarContainerReveal::Unavailable;
        }
        if self.runtime != target.runtime {
            self.select_runtime(target.runtime, cx);
            return SidebarContainerReveal::Waiting;
        }
        if self.container_host.set_include_stopped(true) {
            self.load_containers(cx);
            return SidebarContainerReveal::Waiting;
        }
        match self.containers.phase() {
            SectionPhase::NotLoaded | SectionPhase::Loading => SidebarContainerReveal::Waiting,
            SectionPhase::Failed | SectionPhase::Cancelled => SidebarContainerReveal::Unavailable,
            SectionPhase::Ready => {
                if !self
                    .containers
                    .data()
                    .is_some_and(|rows| rows.iter().any(|row| row.target == *target))
                {
                    return SidebarContainerReveal::Unavailable;
                }
                self.leave_container_page_scroll();
                self.container_host.select_container_for_inspection(
                    target.clone(),
                    Some(render::container_panel::HostContainerTab::Details),
                );
                self.container_info_tab = ContainerReadKind::Inspect;
                let ticket = self.container_action_ticket(Some(target.clone()));
                self.request_container_read(
                    target.clone(),
                    ContainerReadKind::Inspect,
                    &ticket,
                    cx,
                );
                cx.notify();
                SidebarContainerReveal::Opened
            }
        }
    }

    pub(super) fn remember_container_feedback(
        &mut self,
        host_id: Option<HostId>,
        runtime: ContainerRuntime,
        message: String,
    ) {
        self.deferred_container_feedback
            .retain(|(stored_host, stored_runtime, _)| {
                stored_host != &host_id || *stored_runtime != runtime
            });
        self.deferred_container_feedback
            .push_back((host_id, runtime, message));
        while self.deferred_container_feedback.len() > 8 {
            self.deferred_container_feedback.pop_front();
        }
    }

    fn restore_deferred_container_feedback(&mut self, context: &ContainerPanelContext) {
        let host_id = match context {
            ContainerPanelContext::Host { host_id, .. } => host_id.clone(),
            ContainerPanelContext::WorkspaceHost { host_id, .. } => Some(host_id.clone()),
            _ => return,
        };
        let runtime = self.runtime;
        if let Some(index) =
            self.deferred_container_feedback
                .iter()
                .rposition(|(stored_host, stored_runtime, _)| {
                    stored_host == &host_id && *stored_runtime == runtime
                })
            && let Some((_, _, message)) = self.deferred_container_feedback.remove(index)
        {
            self.status = Some(message);
            self.status_is_success = false;
        }
    }

    pub(super) fn clear_deferred_container_feedback(
        &mut self,
        host_id: &Option<HostId>,
        runtime: ContainerRuntime,
    ) {
        self.deferred_container_feedback
            .retain(|(stored_host, stored_runtime, _)| {
                stored_host != host_id || *stored_runtime != runtime
            });
    }

    pub(super) fn reset_container_runtime_state(
        &mut self,
        runtime: ContainerRuntime,
        cx: &mut Context<Self>,
    ) {
        let previous_container_scope = (self.host_target.clone(), self.runtime);
        self.runtime = runtime;
        self.container_host
            .reset_for_target(self.host_target.as_ref(), runtime);
        self.compose_yaml_origin = state::ComposeYamlOrigin::Overview;
        self.compose_yaml.invalidate();
        self.reset_operations_scroll();
        self.container_generation = self.container_generation.wrapping_add(1).max(1);
        self.containers.reset(self.container_generation);
        self.compose_projects.clear();
        self.compose_pending_down = None;
        self.compose_pending_context = None;
        self.confirmed_compose_down = None;
        self.container_delete_confirmation = None;
        self.container_inspect_request.cancel_pending();
        self.container_output_request.cancel_pending();
        self.container_inspect.reset();
        self.container_output.reset();
        self.container_output_target_label = None;
        self.status = None;
        self.status_is_success = false;
        if let Some(context) = self.container_panel_context.clone() {
            self.restore_deferred_container_feedback(&context);
        }
        self.arm_container_data_entrance_if_changed(&previous_container_scope, cx);
        cx.emit(OperationsEvent::RootConfirmationChanged);
    }

    fn restore_deferred_tmux_feedback(&mut self) {
        if !self.active {
            return;
        }
        let target = self.tmux_target();
        let mut messages = take_deferred_tmux_feedback(&mut self.deferred_tmux_feedback, &target)
            .into_iter()
            .collect::<Vec<_>>();
        let losses = std::mem::take(&mut self.deferred_tmux_feedback_losses);
        if losses > 0 {
            messages.push(state::tmux_feedback_loss_notice(losses));
        }
        let Some(message) = messages
            .into_iter()
            .reduce(|joined, message| format!("{joined}\n{message}"))
        else {
            return;
        };
        self.status = Some(match self.status.take() {
            Some(previous) if !previous.is_empty() => format!("{previous}\n{message}"),
            _ => message,
        });
    }

    pub(in crate::features::operations) fn apply_tmux_mutation_receipt(
        &mut self,
        frozen_target: &TmuxTarget,
        identity: TmuxMutationIdentity,
        message: Option<String>,
    ) {
        match message {
            Some(message) => self.apply_tmux_mutation_feedback(frozen_target, identity, message),
            None => {
                if self.active && &self.tmux_target() == frozen_target {
                    self.status = None;
                }
            }
        }
    }

    pub(in crate::features::operations) fn apply_tmux_mutation_feedback(
        &mut self,
        frozen_target: &TmuxTarget,
        identity: TmuxMutationIdentity,
        message: String,
    ) {
        if self.active && &self.tmux_target() == frozen_target {
            self.status = Some(message);
            return;
        }
        defer_tmux_feedback(
            &mut self.deferred_tmux_feedback,
            &mut self.deferred_tmux_feedback_losses,
            TmuxMutationFeedback {
                target: frozen_target.clone(),
                identity,
                message,
            },
        );
    }

    pub(crate) fn container_panel_is_active(&self) -> bool {
        self.active
    }

    fn container_action_ticket(
        &self,
        target: Option<ContainerTarget>,
    ) -> ContainerPanelActionTicket {
        ContainerPanelActionTicket {
            context: self.container_panel_context.clone(),
            runtime: self.runtime,
            generation: self.container_generation,
            target,
        }
    }

    fn container_action_ticket_is_current(
        &self,
        ticket: &ContainerPanelActionTicket,
        target: Option<&ContainerTarget>,
    ) -> bool {
        if !self.active
            || self.container_generation != ticket.generation
            || self.runtime != ticket.runtime
            || self.container_panel_context != ticket.context
            || ticket.target.as_ref() != target
        {
            return false;
        }
        match (self.container_panel_context.as_ref(), target) {
            (Some(ContainerPanelContext::Unavailable { .. }), _) => false,
            (Some(context @ ContainerPanelContext::Host { host_id, .. }), Some(target)) => {
                container_panel::host_context_matches_target(
                    context,
                    host_id.as_ref(),
                    self.runtime,
                    target,
                )
            }
            (
                Some(context @ ContainerPanelContext::WorkspaceHost { host_id, .. }),
                Some(target),
            ) => container_panel::host_context_matches_target(
                context,
                Some(host_id),
                self.runtime,
                target,
            ),
            (Some(ContainerPanelContext::ContainerInfo { target: bound, .. }), Some(target)) => {
                bound == target
            }
            (Some(ContainerPanelContext::Host { .. }), None) => true,
            (Some(ContainerPanelContext::WorkspaceHost { .. }), None) => true,
            (Some(ContainerPanelContext::ContainerInfo { .. }), None) => false,
            (None, Some(target)) => {
                self.host_target == target.host_id && self.runtime == target.runtime
            }
            (None, None) => !self.section_selection.is_fixed(),
        }
    }

    fn container_read_ticket_is_current(&self, ticket: &ContainerPanelActionTicket) -> bool {
        self.active
            && self.container_generation == ticket.generation
            && self.runtime == ticket.runtime
            && ticket.target.is_none()
            && container_panel::same_read_context_scope(
                self.container_panel_context.as_ref(),
                ticket.context.as_ref(),
            )
    }

    fn request_container_panel_refresh(
        &mut self,
        runtime: ContainerRuntime,
        ticket: &ContainerPanelActionTicket,
        cx: &mut Context<Self>,
    ) {
        if !self.container_action_ticket_is_current(ticket, None) {
            return;
        }
        match self.container_panel_context.clone() {
            Some(context @ ContainerPanelContext::Host { .. }) => {
                cx.emit(OperationsEvent::ContainerRefreshRequested { context, runtime });
            }
            Some(context @ ContainerPanelContext::WorkspaceHost { .. }) => {
                cx.emit(OperationsEvent::ContainerRefreshRequested { context, runtime });
            }
            Some(ContainerPanelContext::ContainerInfo { target, .. }) => {
                if runtime == target.runtime
                    && let Some(context) = ticket.context.clone()
                {
                    cx.emit(OperationsEvent::ContainerReadRequested {
                        context,
                        target,
                        kind: self.container_info_tab,
                    });
                }
            }
            Some(ContainerPanelContext::Unavailable { .. }) => {}
            None => {
                if self.runtime != runtime {
                    self.select_runtime(runtime, cx);
                } else {
                    self.load_containers(cx);
                }
            }
        }
    }

    fn container_mutation_allowed(&self, target: &ContainerTarget) -> bool {
        if self.containers.phase() != SectionPhase::Ready
            || !self
                .containers
                .data()
                .is_some_and(|rows| rows.iter().any(|row| row.target == *target))
            || self
                .container_mutations
                .blocks_scope(&target.host_id, target.runtime)
        {
            return false;
        }
        match self.container_panel_context.as_ref() {
            Some(context @ ContainerPanelContext::Host { host_id, .. }) => {
                container_panel::host_context_matches_target(
                    context,
                    host_id.as_ref(),
                    self.runtime,
                    target,
                )
            }
            Some(context @ ContainerPanelContext::WorkspaceHost { host_id, .. }) => {
                container_panel::host_context_matches_target(
                    context,
                    Some(host_id),
                    self.runtime,
                    target,
                )
            }
            Some(ContainerPanelContext::Unavailable { .. })
            | Some(ContainerPanelContext::ContainerInfo { .. }) => false,
            None => {
                !self.section_selection.is_fixed()
                    && self.host_target == target.host_id
                    && self.runtime == target.runtime
            }
        }
    }

    fn compose_mutation_allowed(&self, target: &ComposeProjectTarget) -> bool {
        self.active
            && self.containers.phase() == SectionPhase::Ready
            && self.host_target == target.host_id
            && self.runtime == target.runtime
            && self
                .compose_projects
                .iter()
                .any(|project| project == target)
            && !self
                .container_mutations
                .blocks_scope(&target.host_id, target.runtime)
            && matches!(
                self.container_panel_context,
                None | Some(ContainerPanelContext::Host { .. })
                    | Some(ContainerPanelContext::WorkspaceHost { .. })
            )
    }

    fn container_write_scope_blocked(&self) -> bool {
        self.container_mutations
            .blocks_scope(&self.host_target, self.runtime)
    }

    fn container_read_allowed(&self, target: &ContainerTarget) -> bool {
        match self.container_panel_context.as_ref() {
            Some(context @ ContainerPanelContext::Host { host_id, .. }) => {
                container_panel::host_context_matches_target(
                    context,
                    host_id.as_ref(),
                    self.runtime,
                    target,
                ) && self
                    .containers
                    .data()
                    .is_some_and(|rows| rows.iter().any(|row| row.target == *target))
            }
            Some(context @ ContainerPanelContext::WorkspaceHost { host_id, .. }) => {
                container_panel::host_context_matches_target(
                    context,
                    Some(host_id),
                    self.runtime,
                    target,
                ) && self
                    .containers
                    .data()
                    .is_some_and(|rows| rows.iter().any(|row| row.target == *target))
            }
            Some(ContainerPanelContext::ContainerInfo { target: bound, .. }) => bound == target,
            Some(ContainerPanelContext::Unavailable { .. }) => false,
            None => {
                !self.section_selection.is_fixed()
                    && self.host_target == target.host_id
                    && self.runtime == target.runtime
                    && self
                        .containers
                        .data()
                        .is_some_and(|rows| rows.iter().any(|row| row.target == *target))
            }
        }
    }

    pub(crate) fn submit_container_mutation_for_context(
        &mut self,
        context: &ContainerPanelContext,
        request: ContainerMutationRequest,
        cx: &mut Context<Self>,
    ) {
        if !self.active
            || self.container_panel_context.as_ref() != Some(context)
            || !self.container_mutation_allowed(&request.target)
        {
            return;
        }
        self.mutate_container(request, cx);
    }

    pub(crate) fn submit_compose_mutation_for_context(
        &mut self,
        context: &ContainerPanelContext,
        target: ComposeProjectTarget,
        action: ComposeAction,
        cx: &mut Context<Self>,
    ) {
        let confirmed_down = action != ComposeAction::Down
            || self.confirmed_compose_down.take().is_some_and(
                |(confirmed_context, confirmed_target)| {
                    confirmed_context == *context && confirmed_target == target
                },
            );
        if !confirmed_down
            || !self.active
            || self.container_panel_context.as_ref() != Some(context)
            || !matches!(
                context,
                ContainerPanelContext::Host { .. } | ContainerPanelContext::WorkspaceHost { .. }
            )
            || self.host_target != target.host_id
            || self.runtime != target.runtime
            || !self.compose_mutation_allowed(&target)
        {
            if self.active && self.container_panel_context.as_ref() == Some(context) {
                self.status = Some(
                    crate::locale::text(
                        "The Compose target or list changed. Refresh and select it again.",
                    )
                    .to_string(),
                );
                cx.notify();
            }
            return;
        }
        self.execute_compose(target, action, cx);
    }

    pub(crate) fn submit_container_read_for_context(
        &mut self,
        context: &ContainerPanelContext,
        target: ContainerTarget,
        kind: ContainerReadKind,
        cx: &mut Context<Self>,
    ) {
        if !self.active
            || self.container_panel_context.as_ref() != Some(context)
            || !self.container_read_allowed(&target)
        {
            return;
        }
        self.submit_container_read(target, kind, cx);
    }

    pub(crate) fn submit_container_refresh_for_context(
        &mut self,
        context: &ContainerPanelContext,
        runtime: ContainerRuntime,
        cx: &mut Context<Self>,
    ) {
        let host_id = match self.container_panel_context.as_ref() {
            Some(ContainerPanelContext::Host { host_id, .. }) => host_id.as_ref(),
            Some(ContainerPanelContext::WorkspaceHost { host_id, .. }) => Some(host_id),
            _ => return,
        };
        if !self.active
            || self.container_panel_context.as_ref() != Some(context)
            || host_id != self.host_target.as_ref()
        {
            return;
        }
        if self.runtime != runtime {
            self.reset_container_runtime_state(runtime, cx);
        }
        self.load_containers(cx);
    }

    pub(super) fn submit_container_read(
        &mut self,
        target: ContainerTarget,
        kind: ContainerReadKind,
        cx: &mut Context<Self>,
    ) {
        if !self.active || !self.container_read_allowed(&target) {
            return;
        }
        if matches!(
            self.container_panel_context,
            Some(ContainerPanelContext::ContainerInfo { .. })
        ) {
            self.container_info_tab = kind;
        }
        match kind {
            ContainerReadKind::Inspect => self.inspect_container(target, cx),
            ContainerReadKind::Stats => self.inspect_container_output(target, false, cx),
            ContainerReadKind::Logs => self.inspect_container_output(target, true, cx),
        }
    }

    fn apply_container_panel_context(&mut self, context: ContainerPanelContext) {
        if let ContainerPanelContext::ContainerInfo { target, .. } = &context {
            self.runtime = target.runtime;
        }
        let host_id = match &context {
            ContainerPanelContext::Unavailable { .. } => None,
            ContainerPanelContext::Host { host_id, .. } => host_id.clone(),
            ContainerPanelContext::WorkspaceHost { host_id, .. } => Some(host_id.clone()),
            ContainerPanelContext::ContainerInfo { target, .. } => target.host_id.clone(),
        };
        self.tool_rail_target = Some(match &context {
            ContainerPanelContext::Unavailable { .. } => ToolRailOperationTarget::Unavailable,
            ContainerPanelContext::Host {
                host_id: Some(host_id),
                ..
            }
            | ContainerPanelContext::WorkspaceHost { host_id, .. }
            | ContainerPanelContext::ContainerInfo {
                target:
                    ContainerTarget {
                        host_id: Some(host_id),
                        ..
                    },
                ..
            } => ToolRailOperationTarget::Ssh {
                host_id: host_id.clone(),
            },
            ContainerPanelContext::Host { host_id: None, .. }
            | ContainerPanelContext::ContainerInfo {
                target: ContainerTarget { host_id: None, .. },
                ..
            } => ToolRailOperationTarget::Local,
        });
        self.host_target = host_id;
    }

    fn reload_container_context(&mut self, cx: &mut Context<Self>) {
        match self.container_panel_context.as_ref() {
            Some(ContainerPanelContext::Host { .. }) => self.load_containers(cx),
            Some(ContainerPanelContext::WorkspaceHost { .. }) => self.load_containers(cx),
            Some(ContainerPanelContext::ContainerInfo { target, .. }) => {
                self.submit_container_read(target.clone(), self.container_info_tab, cx);
            }
            Some(ContainerPanelContext::Unavailable { .. }) => {}
            None => self.load_containers(cx),
        }
    }

    pub fn with_initial_host_target(mut self, host_id: Option<HostId>) -> Self {
        self.host_target = host_id.clone();
        self.server_info_target = host_id.map_or(ServerInfoTarget::Local, |host_id| {
            ServerInfoTarget::Ssh { host_id }
        });
        self
    }

    pub fn with_initial_tool_rail_target(mut self, target: ToolRailOperationTarget) -> Self {
        self.host_target = target.host_id();
        self.server_info_target = self
            .host_target
            .clone()
            .map_or(ServerInfoTarget::Local, |host_id| ServerInfoTarget::Ssh {
                host_id,
            });
        self.tool_rail_target = Some(target);
        self
    }

    pub(crate) fn with_initial_ports_container_target(
        mut self,
        target: ToolRailOperationTarget,
        container_target: ContainerTarget,
    ) -> Self {
        let target = resolve_ports_panel_target(target, Some(&container_target));
        self.host_target = target.host_id();
        self.server_info_target = self
            .host_target
            .clone()
            .map_or(ServerInfoTarget::Local, |host_id| ServerInfoTarget::Ssh {
                host_id,
            });
        self.tool_rail_target = Some(target);
        self.tool_rail_container_target = Some(container_target);
        self
    }

    pub fn set_compact_layout(&mut self, compact: bool, cx: &mut Context<Self>) {
        if self.compact_layout == compact {
            return;
        }
        self.compact_layout = compact;
        cx.notify();
    }

    pub fn select_section(&mut self, section: OperationsSection, cx: &mut Context<Self>) {
        if section == OperationsSection::Containers && self.container_panel_context.is_none() {
            return;
        }
        if self.section_selection.select(section) {
            self.scroll_operations_to_top();
            if section != OperationsSection::Containers {
                self.container_delete_confirmation = None;
            }
            self.server.cancel_pending();
            if section == OperationsSection::ServerInfo {
                self.request_immediate_server_sample();
            }
            self.publish_server_monitor_configuration();
            if self.active && self.initialized {
                self.start_visible_services(cx);
                self.reload_non_server(cx);
            } else if !self.section_selection.watches_forwards() {
                self.stop_forward_watch();
            }
            cx.notify();
        }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if !active {
            self.container_delete_confirmation = None;
            self.compose_pending_down = None;
            self.compose_pending_context = None;
            self.confirmed_compose_down = None;
            self.forward_pending_delete = None;
            self.settle_fixed_data_entrance();
            cx.emit(OperationsEvent::RootConfirmationChanged);
        }
        if active {
            self.request_immediate_server_sample();
            self.restore_deferred_tmux_feedback();
            if (self.is_fixed_containers_view() || !self.section_selection.is_fixed())
                && let Some(context) = self.container_panel_context.clone()
            {
                self.restore_deferred_container_feedback(&context);
            }
        }
        self.publish_server_monitor_configuration();
        if !active {
            self.stop_forward_watch();
        } else if self.initialized {
            self.start_visible_services(cx);
            let should_reload_non_server = if self.is_fixed_tmux_view() {
                self.tmux.phase() == state::SectionPhase::NotLoaded
                    || (self.tmux.phase() != state::SectionPhase::Loading
                        && self.dirty_targets.tmux_is_dirty(&self.tmux_target()))
            } else if self.is_fixed_containers_view() {
                self.container_panel_needs_reload_on_activate()
            } else {
                true
            };
            if should_reload_non_server {
                self.reload_non_server(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn set_server_refresh_interval(
        &mut self,
        interval: ServerInfoRefreshInterval,
        cx: &mut Context<Self>,
    ) {
        let resuming_from_failure_pause = interval != ServerInfoRefreshInterval::Manual
            && actions::server_monitor_paused_after_failures(self.server_consecutive_failures);
        if self.server_refresh_interval == interval && !resuming_from_failure_pause {
            return;
        }
        self.server_refresh_interval = interval;
        if interval != ServerInfoRefreshInterval::Manual {
            self.server_consecutive_failures = 0;
            if resuming_from_failure_pause {
                self.request_immediate_server_sample();
            }
        }
        self.publish_server_monitor_configuration();
        if self.active && self.initialized && self.server_section_visible() {
            self.start_server_monitor(cx);
        }
        cx.notify();
    }

    pub fn mark_container_target_dirty(
        &mut self,
        host_id: Option<HostId>,
        runtime: ContainerRuntime,
        cx: &mut Context<Self>,
    ) {
        self.dirty_targets
            .mark_container_dirty(host_id.clone(), runtime);
        if self.host_target == host_id && self.runtime == runtime {
            self.load_containers(cx);
        } else {
            cx.notify();
        }
    }

    pub fn set_host_target(&mut self, host_id: Option<HostId>, cx: &mut Context<Self>) {
        self.set_target_context(host_id, None, None, cx);
    }

    pub fn set_tool_rail_target(
        &mut self,
        target: ToolRailOperationTarget,
        cx: &mut Context<Self>,
    ) {
        let host_id = target.host_id();
        self.set_target_context(host_id, Some(target), None, cx);
    }

    pub(crate) fn set_tool_rail_target_with_container_target(
        &mut self,
        target: ToolRailOperationTarget,
        container_target: Option<ContainerTarget>,
        cx: &mut Context<Self>,
    ) {
        let target = resolve_ports_panel_target(target, container_target.as_ref());
        let host_id = target.host_id();
        self.set_target_context(host_id, Some(target), container_target, cx);
    }

    fn data_entrance(&self, section: OperationsSection) -> &TargetDataEntrance {
        match section {
            OperationsSection::ServerInfo => &self.server_data_entrance,
            OperationsSection::Containers => &self.container_data_entrance,
            OperationsSection::Tmux => &self.tmux_data_entrance,
            OperationsSection::PortForwards => &self.forward_data_entrance,
        }
    }

    fn data_entrance_mut(&mut self, section: OperationsSection) -> &mut TargetDataEntrance {
        match section {
            OperationsSection::ServerInfo => &mut self.server_data_entrance,
            OperationsSection::Containers => &mut self.container_data_entrance,
            OperationsSection::Tmux => &mut self.tmux_data_entrance,
            OperationsSection::PortForwards => &mut self.forward_data_entrance,
        }
    }

    fn arm_fixed_data_entrance(
        &mut self,
        section: OperationsSection,
        has_target: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.section_selection.is_fixed() || self.section_selection.active() != section {
            return;
        }
        let allow_motion = motion_allowed(cx.reduce_motion());
        self.data_entrance_mut(section)
            .target_changed(has_target, allow_motion, Instant::now());
    }

    pub(super) fn complete_fixed_data_entrance(
        &mut self,
        section: OperationsSection,
        cx: &mut Context<Self>,
    ) {
        if !self.section_selection.is_fixed() || self.section_selection.active() != section {
            return;
        }
        let entrance = self.data_entrance(section);
        let epoch = entrance.epoch();
        let animate = self.active
            && entrance.awaiting_result()
            && entrance.allows_motion()
            && motion_allowed(cx.reduce_motion());
        self.data_entrance_mut(section)
            .ready(epoch, Instant::now(), animate);
    }

    fn container_data_entrance_has_target(&self) -> bool {
        match self.container_panel_context.as_ref() {
            Some(ContainerPanelContext::Host { host_id, .. }) => host_id == &self.host_target,
            Some(ContainerPanelContext::WorkspaceHost { host_id, .. }) => {
                Some(host_id) == self.host_target.as_ref()
            }
            Some(
                ContainerPanelContext::ContainerInfo { .. }
                | ContainerPanelContext::Unavailable { .. },
            )
            | None => false,
        }
    }

    fn arm_container_data_entrance_if_changed(
        &mut self,
        previous_scope: &(Option<HostId>, ContainerRuntime),
        cx: &mut Context<Self>,
    ) {
        if previous_scope == &(self.host_target.clone(), self.runtime) {
            return;
        }
        self.arm_fixed_data_entrance(
            OperationsSection::Containers,
            self.container_data_entrance_has_target(),
            cx,
        );
    }

    pub(super) fn fixed_data_entrance_opacity(&self) -> f32 {
        if !self.section_selection.is_fixed() {
            return 1.0;
        }
        self.data_entrance(self.section_selection.active())
            .opacity(Instant::now())
    }

    pub(super) fn fixed_data_entrance_is_running(&self, now: Instant) -> bool {
        self.section_selection.is_fixed()
            && self
                .data_entrance(self.section_selection.active())
                .is_running(now)
    }

    pub(super) fn settle_fixed_data_entrance(&mut self) {
        if self.section_selection.is_fixed() {
            self.data_entrance_mut(self.section_selection.active())
                .settle();
        }
    }

    fn set_target_context(
        &mut self,
        host_id: Option<HostId>,
        tool_rail_target: Option<ToolRailOperationTarget>,
        container_target: Option<ContainerTarget>,
        cx: &mut Context<Self>,
    ) {
        if self.host_target == host_id
            && self.tool_rail_target == tool_rail_target
            && self.tool_rail_container_target == container_target
        {
            return;
        }
        let previous_container_scope = (self.host_target.clone(), self.runtime);
        let previous_tmux_target = self.tmux_target();
        let previous_tmux_available = self.tmux_target_available();
        let previous_server_target = self.server_info_target.clone();
        let previous_available = self.operation_target_available();
        let previous_forward_host =
            resolve_forward_add_host(self.tool_rail_target.as_ref(), self.host_target.as_ref());
        self.host_target = host_id;
        self.tool_rail_target = tool_rail_target;
        self.tool_rail_container_target = container_target;
        self.server_info_target =
            self.host_target
                .as_ref()
                .map_or(ServerInfoTarget::Local, |host_id| ServerInfoTarget::Ssh {
                    host_id: host_id.clone(),
                });
        self.server_generation = self.server_generation.wrapping_add(1).max(1);
        self.target_generation = self.target_generation.wrapping_add(1).max(1);
        self.tmux_view_generation = self.tmux_view_generation.wrapping_add(1).max(1);
        self.container_generation = self.container_generation.wrapping_add(1).max(1);
        self.server.reset(self.server_generation);
        self.server_history.clear();
        self.server_consecutive_failures = 0;
        self.containers.reset(self.container_generation);
        self.compose_yaml_origin = state::ComposeYamlOrigin::Overview;
        self.compose_projects.clear();
        self.compose_pending_down = None;
        self.forward_pending_delete = None;
        self.tmux.reset(self.target_generation);
        self.forwards.reset(self.target_generation);
        self.clear_target_details();
        let next_tmux_target = self.tmux_target();
        let next_tmux_available = self.tmux_target_available();
        self.dirty_targets.mark_tmux_dirty(next_tmux_target.clone());
        if previous_tmux_target != next_tmux_target
            || previous_tmux_available != next_tmux_available
        {
            self.arm_fixed_data_entrance(OperationsSection::Tmux, next_tmux_available, cx);
        }
        if !self.is_fixed_tmux_view()
            && (previous_tmux_target != next_tmux_target
                || (!previous_tmux_available && next_tmux_available))
        {
            self.restore_deferred_tmux_feedback();
        }
        let next_available = self.operation_target_available();
        if previous_server_target != self.server_info_target || previous_available != next_available
        {
            self.arm_fixed_data_entrance(OperationsSection::ServerInfo, next_available, cx);
        }
        let next_forward_host =
            resolve_forward_add_host(self.tool_rail_target.as_ref(), self.host_target.as_ref());
        if previous_forward_host != next_forward_host {
            self.arm_fixed_data_entrance(
                OperationsSection::PortForwards,
                next_available && next_forward_host.is_some(),
                cx,
            );
        }
        self.arm_container_data_entrance_if_changed(&previous_container_scope, cx);
        cx.emit(OperationsEvent::RootConfirmationChanged);
        self.publish_server_monitor_configuration();
        if self.active && self.initialized {
            self.start_visible_services(cx);
            self.reload_non_server(cx);
        }
    }

    pub(super) fn operation_target_available(&self) -> bool {
        self.tool_rail_target
            .as_ref()
            .is_none_or(|target| !matches!(target, ToolRailOperationTarget::Unavailable))
    }

    pub(super) fn can_add_forward(&self) -> bool {
        resolve_forward_add_host(self.tool_rail_target.as_ref(), self.host_target.as_ref())
            .is_some()
    }

    pub(super) fn can_save_forward(&self) -> bool {
        forward_form_can_save(
            self.inputs
                .as_ref()
                .is_some_and(|inputs| inputs.forward_form_open),
            self.forward_form_host_id().as_ref(),
        )
    }

    pub(super) fn forward_form_host_id(&self) -> Option<HostId> {
        resolve_forward_form_host(
            self.forward_edit_expected
                .as_ref()
                .map(|definition| &definition.config.host_id),
            self.forward_add_host_expected.as_ref(),
        )
    }

    pub(super) fn tool_rail_target_label(&self) -> String {
        match self.tool_rail_target.as_ref() {
            Some(ToolRailOperationTarget::Unavailable) => crate::locale::text(
                "No target · select an SSH host or restore the current terminal",
            )
            .to_string(),
            Some(ToolRailOperationTarget::Local) => {
                crate::locale::text("Local terminal").to_string()
            }
            Some(ToolRailOperationTarget::Ssh { host_id }) => format!(
                "SSH · {}",
                self.host_display_names
                    .get(host_id)
                    .map(|name| name.to_string())
                    .unwrap_or_else(|| host_id.as_str().to_owned())
            ),
            None => self.host_target.as_ref().map_or_else(
                || crate::locale::text("Local").to_string(),
                |host_id| format!("SSH · {}", host_id.as_str()),
            ),
        }
    }

    pub(crate) fn tmux_session_attach_allowed(
        &self,
        target: &TmuxTarget,
        session_id: &str,
    ) -> bool {
        self.active
            && !self.busy
            && self.tmux_detach_pending.is_none()
            && self.tmux_target_available()
            && target == &self.tmux_target()
            && self.tmux.phase() == state::SectionPhase::Ready
            && self.tmux.data().is_some_and(|snapshot| {
                snapshot.sessions.iter().any(|session| {
                    session.id == session_id && session.target_ref == snapshot.capability.target_ref
                })
            })
    }

    pub(super) fn tmux_attach_ready(&self) -> bool {
        tmux_attach_binding_matches_target(
            self.tmux_attach_binding
                .as_ref()
                .map(|binding| &binding.target),
            &self.tmux_target(),
        )
    }

    pub fn set_host_display_names(
        &mut self,
        names: HashMap<HostId, gpui_kit::SharedString>,
        cx: &mut Context<Self>,
    ) {
        if self.host_display_names == names {
            return;
        }
        self.host_display_names = names;
        cx.notify();
    }

    pub(crate) fn set_host_subtitles(
        &mut self,
        subtitles: HashMap<HostId, gpui_kit::SharedString>,
        cx: &mut Context<Self>,
    ) {
        if self.host_subtitles != subtitles {
            self.host_subtitles = subtitles;
            cx.notify();
        }
    }

    pub(crate) fn set_tmux_current_session_id(
        &mut self,
        session_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.tmux_current_session_id != session_id {
            self.tmux_current_session_id = session_id;
            cx.notify();
        }
    }

    pub(crate) fn set_tmux_current_session_name(
        &mut self,
        session_name: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.tmux_current_session_name != session_name {
            self.tmux_current_session_name = session_name;
            cx.notify();
        }
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        self.theme_mode = mode;
        cx.notify();
    }

    pub fn set_tmux_quickref_binding(
        &mut self,
        binding: Option<TmuxQuickrefTerminalBinding>,
        cx: &mut Context<Self>,
    ) {
        if self.tmux_quickref_binding == binding {
            return;
        }
        self.tmux_quickref_binding = binding;
        cx.notify();
    }

    pub fn set_tmux_attach_binding(
        &mut self,
        binding: Option<TmuxAttachTerminalBinding>,
        cx: &mut Context<Self>,
    ) {
        if self.tmux_attach_binding == binding {
            return;
        }
        let current_binding = self.tmux_attach_binding.clone();
        let previous_target = self.tmux_target();
        let previous_available = self.tmux_target_available();
        self.tmux_attach_binding = binding;
        let next_target = self.tmux_target();
        let next_available = self.tmux_target_available();
        let transition = plan_tmux_attach_transition(
            current_binding.as_ref(),
            self.tmux_attach_binding.as_ref(),
            &previous_target,
            &next_target,
            next_available,
            self.tmux.phase(),
            self.active && self.initialized,
        );
        if transition.owner_changed {
            self.tmux_detach_pending = None;
            self.tmux_pending_attach = None;
        }
        if self.is_fixed_tmux_view() && transition.owner_changed {
            self.tmux_view_generation = self.tmux_view_generation.wrapping_add(1).max(1);
            if transition.reset_reads {
                self.target_generation = self.target_generation.wrapping_add(1).max(1);
                self.tmux.reset(self.target_generation);
                self.dirty_targets.mark_tmux_dirty(next_target.clone());
                self.tmux_details.cancel_pending_reads();
                let generation = self.tmux_details.generation.wrapping_add(1).max(1);
                self.tmux_details = TmuxDetailState {
                    generation,
                    ..TmuxDetailState::default()
                };
                self.clear_expanded_tmux_sessions();
            }
            self.clear_tmux_dialog();
            self.status = None;
            self.status_is_success = false;
            cx.emit(OperationsEvent::RootConfirmationChanged);
            if previous_target != next_target || previous_available != next_available {
                self.arm_fixed_data_entrance(OperationsSection::Tmux, next_available, cx);
            }
            self.restore_deferred_tmux_feedback();
            if transition.load_sessions {
                self.load_tmux(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn tmux_target_available(&self) -> bool {
        if !self.is_fixed_tmux_view() {
            return true;
        }
        match self.tool_rail_target.as_ref() {
            Some(ToolRailOperationTarget::Ssh { host_id }) => {
                self.tmux_target().validate().is_ok()
                    && self.tmux_target().host_id.as_ref() == Some(host_id)
            }
            Some(ToolRailOperationTarget::Local) => self.tmux_attach_ready(),
            Some(ToolRailOperationTarget::Unavailable) | None => false,
        }
    }

    fn is_fixed_tmux_view(&self) -> bool {
        self.section_selection.is_fixed()
            && self.section_selection.active() == OperationsSection::Tmux
    }

    fn is_fixed_containers_view(&self) -> bool {
        self.section_selection.is_fixed()
            && self.section_selection.active() == OperationsSection::Containers
    }

    fn container_panel_needs_reload_on_activate(&self) -> bool {
        match self.container_panel_context.as_ref() {
            Some(ContainerPanelContext::ContainerInfo { .. }) => match self.container_info_tab {
                ContainerReadKind::Inspect => {
                    self.container_inspect.phase() == DetailReadPhase::Idle
                }
                ContainerReadKind::Stats | ContainerReadKind::Logs => {
                    self.container_output.phase() == DetailReadPhase::Idle
                }
            },
            Some(ContainerPanelContext::Unavailable { .. }) => false,
            _ => should_reload_containers_on_activate(
                self.containers.phase(),
                self.container_mutations
                    .needs_refresh(&self.host_target, self.runtime),
                self.dirty_targets
                    .container_is_dirty(&self.host_target, self.runtime),
            ),
        }
    }

    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        match self.section_selection.refresh_scope() {
            Some(OperationsSection::ServerInfo) => self.load_server(cx),
            Some(OperationsSection::Containers) => self.reload_container_context(cx),
            Some(OperationsSection::Tmux) => self.load_tmux(cx),
            Some(OperationsSection::PortForwards) => self.load_forwards(cx),
            None => {
                self.load_server(cx);
                self.load_containers(cx);
                self.load_tmux(cx);
                self.load_forwards(cx);
            }
        }
    }

    fn start_visible_services(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        if self.server_section_visible() {
            self.start_server_monitor(cx);
        }
        if self.section_selection.watches_forwards() {
            self.start_forward_watch(cx);
        } else {
            self.stop_forward_watch();
        }
    }

    fn publish_server_monitor_configuration(&mut self) {
        self.server_monitor_revision = self.server_monitor_revision.wrapping_add(1).max(1);
        self.server_monitor_wake.cancel();
        self.server_monitor_wake = CancellationToken::new();
    }

    fn request_immediate_server_sample(&mut self) {
        self.server_monitor_immediate_revision = self
            .server_monitor_immediate_revision
            .wrapping_add(1)
            .max(1);
    }

    pub(super) fn notify_server_manual_refresh_completed(&mut self) {
        self.server_monitor_manual_refresh_revision = self
            .server_monitor_manual_refresh_revision
            .wrapping_add(1)
            .max(1);
        self.publish_server_monitor_configuration();
    }

    fn server_section_visible(&self) -> bool {
        self.operation_target_available()
            && self.section_selection.active() == OperationsSection::ServerInfo
    }

    fn server_monitor_configuration(&self) -> ServerMonitorConfiguration {
        ServerMonitorConfiguration {
            revision: self.server_monitor_revision,
            server_generation: self.server_generation,
            immediate_revision: self.server_monitor_immediate_revision,
            manual_refresh_revision: self.server_monitor_manual_refresh_revision,
            consecutive_failures: self.server_consecutive_failures,
            panel_active: self.active,
            server_section_visible: self.server_section_visible(),
            interval: self.server_refresh_interval,
            wake: self.server_monitor_wake.clone(),
        }
    }

    fn reload_non_server(&mut self, cx: &mut Context<Self>) {
        match self.section_selection.refresh_scope() {
            Some(OperationsSection::ServerInfo) => {}
            Some(OperationsSection::Containers) => self.reload_container_context(cx),
            Some(OperationsSection::Tmux) => self.load_tmux(cx),
            Some(OperationsSection::PortForwards) => self.load_forwards(cx),
            None => {
                self.load_containers(cx);
                self.load_tmux(cx);
                self.load_forwards(cx);
            }
        }
    }

    fn clear_target_details(&mut self) {
        self.tmux_detach_pending = None;
        self.tmux_pending_attach = None;
        self.tmux_details.cancel_pending_reads();
        self.clear_expanded_tmux_sessions();
        self.container_inspect_request.cancel_pending();
        self.container_output_request.cancel_pending();
        self.container_inspect.reset();
        self.container_output.reset();
        self.container_delete_confirmation = None;
        self.container_output_target_label = None;
        self.status = None;
        self.status_is_success = false;
        let generation = self.tmux_details.generation.wrapping_add(1).max(1);
        self.tmux_details = TmuxDetailState {
            generation,
            ..TmuxDetailState::default()
        };
        self.clear_tmux_dialog();
    }

    fn cancel_panel_requests(&mut self) {
        self.server.cancel_pending();
        self.containers.cancel_pending();
        self.tmux.cancel_pending();
        self.forwards.cancel_pending();
        if self.container_inspect.phase() == DetailReadPhase::Loading {
            self.container_inspect_request.cancel_pending();
            self.container_inspect.cancel(
                crate::locale::text("Container details cancelled; click “Overview” to retry.")
                    .to_string(),
            );
        }
        if self.container_output.phase() == DetailReadPhase::Loading {
            self.container_output_request.cancel_pending();
            self.container_output.cancel(
                crate::locale::text(
                    "Container output cancelled; click Logs or Resources to retry.",
                )
                .to_string(),
            );
        }
        self.tmux_details.cancel_pending_reads();
    }
}

impl Drop for OperationsView {
    fn drop(&mut self) {
        self.cancel_panel_requests();
        self.server_monitor_cancellation.cancel();
        self.server_monitor_wake.cancel();
        self.forward_watch_cancellation.cancel();
        if let Some(cancellation) = self.mutation_cancellation.take() {
            cancellation.cancel();
        }
        if let Some(cancellation) = self.tmux_details.cancellation.take() {
            cancellation.cancel();
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/operations_tmux_binding.rs"]
mod tmux_binding_tests;
