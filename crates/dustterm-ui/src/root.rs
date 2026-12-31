//! Root view of the workspace and its link to the application services.

mod app_keybindings;
mod canvas_geometry;
mod command_blocks;
mod command_line_projection;
mod command_suggestions;
mod connections;
mod container_panel;
mod content;
mod content_recovery;
mod content_render;
mod context_projection;
mod copy_mode;
#[cfg(test)]
#[path = "../tests/unit/root_copy_frames.rs"]
mod copy_test_frames;
mod cursor_blink;
mod history;
mod host_key;
mod host_signals;
mod keybinding_actions;
mod keybinding_focus;
mod keybindings;
mod keyword_triggers;
mod master_password;
mod notice_kind;
mod operations;
pub(crate) mod pane_input;
mod pane_input_runtime;
mod paste_confirm;
mod tab_tool_close;
mod preferences;
mod prompt_actions;
mod quick_open;
mod quick_select;
mod quit;
mod serial_reconnect;
mod close_on_logout;
mod key_vault;
mod serial_toolbar;
mod services;
mod session_command_pump;
mod session_log_keyboard;
mod session_queue;
mod session_reconnect;
mod sidebar_containers;
mod snippet_editor;
mod split_target_picker;
mod ssh_file_drop;
mod suggestion_overlay;
mod tab_tool_contents;
pub(crate) mod terminal_context_menu;
mod terminal_filter;
mod terminal_ime;
mod terminal_keyboard;
mod terminal_open;
#[cfg(test)]
#[path = "../tests/unit/root_terminal_palette_wp3b.rs"]
mod terminal_palette_wp3b_tests;
mod terminal_search_overlay;
mod terminal_tool_actions;
mod terminal_tools_runtime;
mod terminal_viewport;
pub(crate) mod terminal_wheel;
mod tool_panels;
pub(crate) mod toolbar_chrome;
mod window_coordination;
#[cfg(test)]
#[path = "../tests/unit/window_coordination.rs"]
mod window_coordination_tests;
#[cfg(target_os = "windows")]
pub(crate) mod windows_title_bar;
mod workbench;
mod workbench_drawers;
mod workbench_layout;
mod workbench_motion;
mod workbench_resize;
mod workspace_broadcast;
mod workspace_close;
mod workspace_file_navigation;
mod workspace_files;
mod workspace_orphan_cleanup;
mod workspace_render;
mod workspace_runtime;
mod workspace_sessions;
mod workspace_tab_creation;
mod workspace_transient;

pub use self::quit::{QuitIntent, RootHostLifecycle, RootViewEvent};
pub use self::services::AppServices;
pub use self::window_coordination::{
    DetachedPaneRuntime, DetachedTabTransfer, WindowCoordinator, WindowRole,
};

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    AnyElement, AnyWindowHandle, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    IntoElement, KeyDownEvent, KeyUpEvent, MouseButton, Render, SharedString, Window,
    WindowAppearance,
    component::{
        resizable::{ResizablePanelEvent, ResizableState},
    },
    div,
    prelude::*,
    px,
};
use dustterm_application::{
    AppError,
    preferences::{
        InterfaceLanguage, SettingsSnapshot, TerminalColorScheme, TerminalSettings, ThemeMode,
        ToolRailToolId,
    },
    sessions::{
        SessionFilter, TerminalCommandContext, UiInputProjection, UiSessionBinding,
        UiTerminalInputRequest,
    },
    workspace::{
        WorkspaceContainerRuntime, WorkspaceLocalMachineScope, WorkspaceMachineStatus,
        WorkspacePaneMode, WorkspaceSessionPane, WorkspaceSessionSnapshot, WorkspaceSessionTab,
        WorkspaceTargetRef,
    },
};
use dustterm_domain::{
    commands::SuggestionQueryMode,
    files::{ContainerRuntime, FileEndpoint},
    identity::{HostId, PaneId, SessionId, TabId},
    operations::{ContainerTarget, TmuxTarget},
    preferences::{ConfigurationMode, ConfigurationRecoveryState},
    sessions::{SessionOwner, SessionTarget, TerminalSize},
    workspace::TerminalLayoutNode,
};
use dustterm_terminal::{
    input::{InputModifiers, KeyPhase, TerminalInputEvent, TerminalKey},
    snapshot::{RenderSnapshot, TerminalPalette},
};
use tokio_util::sync::CancellationToken;

use crate::{
    features::connections::HostNavigation,
    features::editor::{FileEditorWorkspace, FileEditorWorkspaceEvent},
    features::preferences::{PreferencesEvent, PreferencesPanel, PreferencesPanelServices},
    features::workspace_panes::{
        SplitCandidatePreview, SplitCandidateProbeContext, WorkspacePaneEvent,
    },
    features::workspace_tabs::{WorkspaceTabEvent, WorkspaceTabs, WorkspaceTabsCreateEvent},
    terminal_canvas::{
        ExternalFileDropHandler, TerminalCanvasFrame, TerminalLinkCandidateId,
        TerminalLinkDiscoveryCache, TerminalLinkSnapshot, TerminalLinkSnapshotIdentity,
        terminal_canvas,
    },
    terminal_metrics::TerminalMetrics,
    theme::{
        ThemeTokens, apply_theme_mode, terminal_background_color, terminal_palette_for_mode,
        terminal_palette_for_settings,
    },
};

use self::pane_input::{PaneTerminalInputEvent, PaneTerminalInputHandler, PaneTextOrigin};
use self::terminal_search_overlay::terminal_search_overlay_element;
use self::workspace_close::{
    WorkspaceDeferredCloseIntent, WorkspaceResourceOperationEntry,
    is_last_committed_workspace_pane, is_removed_uncommitted_workspace_pane,
};
use self::workspace_runtime::{RuntimePanePhase, WorkspaceRuntime};
use crate::features::workspace_controller::{WorkspaceController, WorkspaceControllerEffect};

const SIDEBAR_WIDTH: f32 = 220.0;
const TOOL_RAIL_WIDTH: f32 = 44.0;
const TAB_BAR_HEIGHT: f32 = 38.0;
const STATUS_BAR_HEIGHT: f32 = 26.0;
const RECOVERY_BANNER_HEADER_HEIGHT: f32 = 32.0;
const RECOVERY_ISSUE_ROW_HEIGHT: f32 = 16.0;
const KEY_TEXT_COMMIT_WINDOW: Duration = Duration::from_millis(120);

fn logical_input_modal_blocked(
    connections_modal_open: bool,
    snippet_editor_modal_open: bool,
    root_confirmation_open: bool,
    quit_pending: bool,
) -> bool {
    connections_modal_open || snippet_editor_modal_open || root_confirmation_open || quit_pending
}

pub(super) fn terminal_input_modal_blocked(
    existing_modal_blocked: bool,
    quick_open_modal_open: bool,
) -> bool {
    existing_modal_blocked || quick_open_modal_open
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RootConfirmationOwner {
    Operations,
    FileDelete,
    Editor,
}

struct PendingKeyCommit {
    session_id: SessionId,
    text: String,
    generation: u64,
}

struct ContainerExecRefreshTarget {
    operations: Entity<crate::features::operations::OperationsView>,
    host_id: Option<HostId>,
    runtime: ContainerRuntime,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingTerminalCreationOwner {
    tab_id: TabId,
    pane_id: PaneId,
    generation: u64,
}

impl PendingTerminalCreationOwner {
    fn matches(&self, tab_id: &TabId, pane_id: &PaneId, generation: u64) -> bool {
        self.tab_id == *tab_id && self.pane_id == *pane_id && self.generation == generation
    }
}

/// A new tab whose session is still being opened. There can be many: a host that does not answer
/// must not hold back the others.
struct PendingTerminalCreation {
    owner: PendingTerminalCreationOwner,
    /// The remote host, so that another click on it does not start the same connection again.
    target: Option<WorkspaceTargetRef>,
    title: SharedString,
}

#[allow(clippy::too_many_arguments)]
fn rollback_unpublished_terminal_creation_state(
    runtime: &mut WorkspaceRuntime,
    controller: Option<&WorkspaceController>,
    has_workspace_resource_operation: bool,
    restore_generations: &mut HashMap<PaneId, u64>,
    restore_cancellations: &mut HashMap<PaneId, CancellationToken>,
    pending_creations: &mut Vec<PendingTerminalCreation>,
    pending_focus_intent: &mut Option<PendingPaneFocusIntent>,
    tab_id: &TabId,
    pane_id: &PaneId,
    generation: u64,
) -> bool {
    let Some(controller) = controller else {
        return false;
    };
    if has_workspace_resource_operation
        || controller
            .snapshot()
            .terminal_tabs
            .iter()
            .any(|tab| tab.id() == tab_id)
        || !restore_generations
            .get(pane_id)
            .is_some_and(|current| *current == generation)
        || !restore_cancellations
            .get(pane_id)
            .is_some_and(|cancellation| !cancellation.is_cancelled())
        || !pending_creations
            .iter()
            .any(|creation| creation.owner.matches(tab_id, pane_id, generation))
    {
        return false;
    }

    let Some(runtime_pane) = runtime.pane(pane_id) else {
        return false;
    };
    if runtime_pane.tab_id != *tab_id
        || runtime_pane.session_id.is_some()
        || !matches!(
            runtime_pane.phase,
            RuntimePanePhase::RestorePending | RuntimePanePhase::RestoreFailed
        )
        || runtime.orphan_cleanup_for_pane(pane_id).next().is_some()
        || runtime.orphan_cleanup_for_tab(tab_id).next().is_some()
    {
        return false;
    }
    let Some(layout) = runtime.tab_layout(tab_id) else {
        return false;
    };
    let layout_panes = layout.pane_ids();
    if layout_panes.len() != 1 || layout_panes.first() != Some(pane_id) {
        return false;
    }
    if !matches!(runtime.remove_empty_pane(pane_id), Ok(true)) {
        return false;
    }
    runtime.remove_tab_layout(tab_id);

    if let Some(cancellation) = restore_cancellations.remove(pane_id) {
        cancellation.cancel();
    }
    restore_generations.remove(pane_id);
    pending_creations.retain(|creation| !creation.owner.matches(tab_id, pane_id, generation));
    if pending_focus_intent.as_ref().is_some_and(|intent| {
        intent.tab_id == *tab_id
            && intent.pane_id == *pane_id
            && intent.restore_generation == Some(generation)
    }) {
        *pending_focus_intent = None;
    }
    true
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CenterPanel {
    Terminal,
    Files,
    Editor,
    Preferences,
    Commands,
    Connections,
    Contributed,
}

fn workspace_pane_for_terminal_target(
    target: Option<&SessionTarget>,
    title: &str,
    host_id: Option<&HostId>,
) -> (WorkspaceSessionPane, bool) {
    let mut transient = false;
    let mut pane = WorkspaceSessionPane {
        id: PaneId::new(),
        title: title.to_owned(),
        machine_id: "machine-local".to_owned(),
        mode: WorkspacePaneMode::Local,
        target: Some(WorkspaceTargetRef::Local { profile_id: None }),
        remote_host_id: None,
        container_id: None,
        profile_id: None,
        shell: None,
        args: None,
        cwd: None,
        current_cwd: None,
        env: None,
        remote_command: None,
        tmux_binding: None,
        prompt: String::new(),
        status: WorkspaceMachineStatus::Offline,
        latency_ms: None,
        local_machine_scope: Some(WorkspaceLocalMachineScope::Workspace),
        output_history: None,
    };

    match target {
        None => {}
        Some(SessionTarget::Local(local)) => {
            let shell = local.program.to_str().map(str::to_owned);
            let args = local
                .args
                .iter()
                .map(|argument| argument.to_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>();
            let cwd = local
                .working_directory
                .as_ref()
                .map(|path| path.to_str().map(str::to_owned));
            let env = local
                .environment
                .iter()
                .map(|(key, value)| Some((key.to_str()?.to_owned(), value.to_str()?.to_owned())))
                .collect::<Option<std::collections::BTreeMap<_, _>>>();
            transient = shell.is_none()
                || args.is_none()
                || cwd.as_ref().is_some_and(Option::is_none)
                || env.is_none();
            pane.shell = shell;
            pane.args = args;
            pane.cwd = cwd.flatten();
            pane.env = env;
        }
        Some(SessionTarget::Ssh(ssh)) => {
            pane.machine_id = ssh.host_id.as_str().to_owned();
            pane.mode = WorkspacePaneMode::Ssh;
            pane.target = Some(WorkspaceTargetRef::Ssh {
                host_id: ssh.host_id.clone(),
            });
            pane.remote_host_id = Some(ssh.host_id.clone());
            let cwd = ssh
                .working_directory
                .as_ref()
                .map(|path| path.to_str().map(str::to_owned));
            pane.cwd = cwd.clone().flatten();
            transient = cwd.as_ref().is_some_and(Option::is_none);
            pane.remote_command = match ssh.command.as_ref() {
                None => None,
                Some(dustterm_domain::sessions::SshInitialCommand::Shell(command)) => {
                    Some(command.clone())
                }
                Some(dustterm_domain::sessions::SshInitialCommand::Process { .. }) => {
                    transient = true;
                    None
                }
            };
        }
        Some(SessionTarget::Telnet(_)) if let Some(host_id) = host_id => {
            pane.mode = WorkspacePaneMode::Telnet;
            pane.machine_id = host_id.as_str().to_owned();
            pane.remote_host_id = Some(host_id.clone());
            pane.target = Some(WorkspaceTargetRef::Telnet {
                host_id: host_id.clone(),
            });
        }
        Some(SessionTarget::Telnet(_)) => {
            pane.mode = WorkspacePaneMode::Telnet;
            pane.target = None;
            transient = true;
        }
        Some(SessionTarget::Serial(_)) if let Some(host_id) = host_id => {
            pane.mode = WorkspacePaneMode::Serial;
            pane.machine_id = host_id.as_str().to_owned();
            pane.remote_host_id = Some(host_id.clone());
            pane.target = Some(WorkspaceTargetRef::Serial {
                host_id: host_id.clone(),
            });
        }
        Some(SessionTarget::Serial(_)) => {
            pane.mode = WorkspacePaneMode::Serial;
            pane.target = None;
            transient = true;
        }
        Some(SessionTarget::Container(container)) => {
            pane.mode = WorkspacePaneMode::Container;
            pane.container_id = Some(container.container_id.clone());
            pane.remote_host_id = container.host_id.clone();
            pane.machine_id = container.host_id.as_ref().map_or_else(
                || "machine-local-container".to_owned(),
                |host| host.as_str().to_owned(),
            );
            pane.target =
                container
                    .host_id
                    .as_ref()
                    .map(|host_id| WorkspaceTargetRef::DockerContainer {
                        host_id: host_id.clone(),
                        container_id: container.container_id.clone(),
                        runtime: match container.runtime {
                            dustterm_domain::files::ContainerRuntime::Docker => {
                                WorkspaceContainerRuntime::Docker
                            }
                            dustterm_domain::files::ContainerRuntime::Podman => {
                                WorkspaceContainerRuntime::Podman
                            }
                        },
                        container_name: None,
                        user: None,
                        workdir: None,
                    });
            transient = true;
        }
    }

    (pane, transient)
}

enum SessionCommand {
    Input {
        session_id: SessionId,
        event: TerminalInputEvent,
    },
    UiInput(Box<session_queue::UiInputWork>),
    Scroll {
        binding: UiSessionBinding,
        lines: i32,
    },
    ScrollTo {
        binding: UiSessionBinding,
        offset: usize,
    },
    SelectionScroll {
        binding: UiSessionBinding,
        offset: usize,
        gesture_id: u64,
        request_id: u64,
    },
    Resize {
        session_id: SessionId,
        size: TerminalSize,
    },
}

struct PaneInputRegistration {
    binding: UiSessionBinding,
    entity: Entity<PaneTerminalInputHandler>,
    _subscription: gpui_kit::Subscription,
    _viewport_subscription: gpui_kit::Subscription,
    _focus_out_subscription: gpui_kit::Subscription,
    _focus_in_subscription: gpui_kit::Subscription,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PendingPaneFocusIntent {
    generation: u64,
    tab_id: TabId,
    pane_id: PaneId,
    session_id: Option<SessionId>,
    restore_generation: Option<u64>,
    expected_focus: Option<FocusHandle>,
}

struct CachedTerminalCommandContext {
    binding: UiSessionBinding,
    context: TerminalCommandContext,
}

enum TerminalTargetRequest {
    ProfileDefaultLocal,
    ProfileLocal {
        profile_id: String,
    },
    DirectLocal {
        target: dustterm_domain::sessions::LocalSessionTarget,
    },
    ExplicitHost {
        host_id: HostId,
        target: SessionTarget,
    },
    RetryHost {
        host_id: HostId,
        target: SessionTarget,
        lease: Option<dustterm_application::platform::external_launch::ExternalTargetLease>,
    },
}

fn terminal_tab_title(
    target_request: &TerminalTargetRequest,
    cached_host_display_name: Option<SharedString>,
) -> SharedString {
    let cached_host_display_name = cached_host_display_name.filter(|name| !name.trim().is_empty());
    match target_request {
        TerminalTargetRequest::ProfileLocal { .. }
        | TerminalTargetRequest::ProfileDefaultLocal
        | TerminalTargetRequest::DirectLocal { .. } => {
            cached_host_display_name.unwrap_or_else(|| crate::locale::text("Local terminal"))
        }
        TerminalTargetRequest::ExplicitHost { target, .. }
        | TerminalTargetRequest::RetryHost { target, .. } => match target {
            SessionTarget::Local(_) => crate::locale::text("Local terminal"),
            SessionTarget::Ssh(_) => {
                cached_host_display_name.unwrap_or_else(|| crate::locale::text("SSH terminal"))
            }
            SessionTarget::Container(_) => cached_host_display_name
                .unwrap_or_else(|| crate::locale::text("Container terminal")),
            SessionTarget::Telnet(_) => crate::locale::text("Telnet terminal"),
            SessionTarget::Serial(_) => {
                cached_host_display_name.unwrap_or_else(|| crate::locale::text("Serial terminal"))
            }
        },
    }
}

fn is_generated_terminal_pane_title(title: &str, target: Option<&SessionTarget>) -> bool {
    match target {
        Some(SessionTarget::Local(_)) | None => {
            crate::locale::is_text(title, &["Terminal", "Local terminal"])
        }
        Some(SessionTarget::Ssh(_)) => {
            crate::locale::is_text(title, &["Terminal", "SSH terminal"])
        }
        Some(SessionTarget::Telnet(_)) => {
            crate::locale::is_text(title, &["Terminal", "Telnet terminal"])
        }
        Some(SessionTarget::Serial(_)) => {
            crate::locale::is_text(title, &["Terminal", "Serial terminal"])
        }
        Some(SessionTarget::Container(_)) => {
            crate::locale::is_text(title, &["Terminal", "Container terminal"])
        }
    }
}

pub(super) enum WorkspaceTerminalOpenKind {
    Direct(SessionTarget),
    ContainerExec {
        target: ContainerTarget,
        command: Vec<String>,
    },
    ContainerLogs {
        target: ContainerTarget,
    },
    TmuxAttach {
        target: TmuxTarget,
        session_id: String,
    },
}

pub struct RootView {
    window_handle: AnyWindowHandle,
    window_role: WindowRole,
    window_coordinator: Option<std::rc::Rc<std::cell::RefCell<WindowCoordinator>>>,
    window_transfer_preparing: Option<TabId>,
    pending_window_transfer: Option<DetachedTabTransfer>,
    secondary_close: Option<window_coordination::SecondaryCloseState>,
    services: AppServices,
    /// Close-to-tray is enabled only after the desktop confirms a real tray owner.
    tray_owner_installed: bool,
    pending_terminal_creations: Vec<PendingTerminalCreation>,
    status: Option<SharedString>,
    status_toast_revision: u64,
    status_toast_observed: Option<String>,
    configuration_recovery: ConfigurationRecoveryState,
    settings_snapshot: Option<SettingsSnapshot>,
    window_appearance: WindowAppearance,
    session_commands: session_queue::SessionCommandQueues,
    terminal_wheels: terminal_wheel::TerminalWheelState,
    quick_select: Option<quick_select::QuickSelectState>,
    copy_mode: Option<copy_mode::KeyboardCopyMode>,
    serial_toolbars: HashMap<SessionId, serial_toolbar::BoundSerialToolbar>,
    serial_requests: serial_toolbar::SerialRequests,
    serial_reconnects: serial_reconnect::SerialReconnects,
    /// Shown in menus next to the action.
    pub(crate) clear_terminal_shortcut: Option<String>,
    terminal_filters: std::collections::HashMap<PaneId, terminal_filter::PaneFilter>,
    /// Sessions in which the user has pressed a key.
    typed_sessions: std::collections::HashSet<SessionId>,
    /// The padlock in the toolbar; `None` while nothing protects the vault.
    key_vault_unlocked: Option<bool>,
    key_vault_busy: bool,
    /// Panes with the bar of the serial port open.
    serial_controls: std::collections::HashSet<PaneId>,
    updates: Option<Entity<crate::features::updates::Updates>>,
    keyword_triggers: keyword_triggers::KeywordTriggerRuntime,
    pending_ssh_drop: Option<ssh_file_drop::PendingSshDrop>,
    host_key_generation: u64,
    session_watch_cancellations: HashMap<SessionId, CancellationToken>,
    pane_input_handlers: HashMap<SessionId, PaneInputRegistration>,
    terminal_view_bindings: HashMap<SessionId, UiSessionBinding>,
    pane_input_binding_requests: HashMap<SessionId, terminal_open::PaneInputBindingRequest>,
    pane_input_binding_failures: HashSet<SessionId>,
    pane_input_binding_request_generation: u64,
    pending_pane_focus_intent: Option<PendingPaneFocusIntent>,
    pane_focus_intent_generation: u64,
    pending_tool_rail_placement_focus: Option<tool_panels::ToolRailPlacementFocusIntent>,
    tool_rail_rendered_compact: (bool, Option<ToolRailToolId>),
    broadcast_session_ids: Option<Vec<UiSessionBinding>>,
    broadcast_generation: u64,
    pending_broadcast_generation: Option<u64>,
    workspace_broadcast: workspace_broadcast::WorkspaceBroadcastRuntime,
    pending_key_commits: VecDeque<PendingKeyCommit>,
    key_commit_generation: u64,
    keybinding_runtime: keybindings::RootKeybindingRuntime,
    keybinding_focus: keybinding_focus::KeybindingFocusTracker<FocusHandle>,
    terminal_command_suggestions: command_suggestions::TerminalCommandSuggestionBridge,
    pending_suggestion_snapshot: Option<(command_suggestions::TerminalSuggestionSnapshotJob, bool)>,
    terminal_command_contexts: HashMap<SessionId, CachedTerminalCommandContext>,
    command_line_projection: command_line_projection::CommandLineProjection,
    suggestion_menu: Option<Entity<command_suggestions::TerminalCommandSuggestionMenu>>,
    suggestion_menu_binding: Option<UiSessionBinding>,
    _suggestion_menu_subscription: Option<gpui_kit::Subscription>,
    focus_handle: FocusHandle,
    compact_drawer_focus_handle: FocusHandle,
    compact_drawer_return_focus: Option<FocusHandle>,
    compact_host_drawer_open: bool,
    compact_tool_drawer_open: bool,
    preferences_tab_id: TabId,
    preferences_tab_open: bool,
    preferences_tab_generation: u64,
    preferences_close_after_batch: Option<Vec<TabId>>,
    preferences_return_to_sftp_workbench: bool,
    connections_modal_focus_handle: FocusHandle,
    connections_modal_open: bool,
    connections_modal_suspended_for_preferences: bool,
    connection_prompt_modal_open: bool,
    connections_modal_return_focus: Option<FocusHandle>,
    connections_modal_generation: u64,
    group_rename_return_surface: Option<CenterPanel>,
    root_confirmation_owner: Option<RootConfirmationOwner>,
    root_confirmation_operations_view: Option<Entity<crate::features::operations::OperationsView>>,
    root_confirmation_file_pane: Option<Entity<crate::features::files::FilesPane>>,
    root_confirmation_editor: Option<Entity<FileEditorWorkspace>>,
    root_confirmation_return_focus: Option<FocusHandle>,
    root_confirmation_generation: u64,
    snippet_editor_modal_focus_handle: FocusHandle,
    snippet_editor_modal_open: bool,
    snippet_editor_modal_return_focus: Option<FocusHandle>,
    snippet_editor_modal_generation: u64,
    reported_focus_session: Option<SessionId>,
    _focus_in_subscription: gpui_kit::Subscription,
    _focus_out_subscription: gpui_kit::Subscription,
    _floating_drag_focus_lost_subscription: gpui_kit::Subscription,
    terminal_tools_runtime: terminal_tools_runtime::TerminalToolsRuntime,
    command_block_runtime: command_blocks::CommandBlockRuntime,
    center_panel: CenterPanel,
    theme_mode: ThemeMode,
    /// The text size of the settings; a tab can have its own, see `tab_metrics`.
    terminal_metrics: TerminalMetrics,
    zoomed_metrics: std::cell::RefCell<std::collections::HashMap<i8, TerminalMetrics>>,
    text_zoom_save: Option<gpui_kit::Task<()>>,
    terminal_scrollback: usize,
    files_pane: Option<Entity<crate::features::files::FilesPane>>,
    sftp_panel: Option<Entity<crate::features::files::FilesPane>>,
    preferred_files_view_mode: crate::features::files::FilesViewMode,
    preferences_panel: Entity<PreferencesPanel>,
    file_editor_workspace: Option<Entity<FileEditorWorkspace>>,
    _editor_confirmation_observer: Option<gpui_kit::Subscription>,
    commands_view: Option<Entity<crate::features::commands::CommandsView>>,
    _snippet_editor_visibility_subscription: Option<gpui_kit::Subscription>,
    _snippet_terminal_fill_subscription: Option<gpui_kit::Subscription>,
    _snippet_current_command_subscription: Option<gpui_kit::Subscription>,
    _snippet_host_move_subscription: Option<gpui_kit::Subscription>,
    connections_panel: Option<Entity<crate::features::connections::ConnectionsPanel>>,
    operations_view: Option<Entity<crate::features::operations::OperationsView>>,
    _operations_event_subscription: Option<gpui_kit::Subscription>,
    container_exec_refresh_targets: HashMap<PaneId, ContainerExecRefreshTarget>,
    right_dock_collapsed: bool,
    /// Quick Open overlay is always mounted; its view owns modal focus and renders zero-size while closed.
    quick_open_view: Option<Entity<crate::features::quick_open::QuickOpenView>>,
    quick_open_modal_open: bool,
    quick_open_return_focus: Option<FocusHandle>,
    _quick_open_event_subscription: Option<gpui_kit::Subscription>,
    failed_session_resizes: HashMap<SessionId, TerminalSize>,
    selected_host_id: Option<HostId>,
    _files_pane_subscriptions: Option<workspace_files::FilesPaneSubscriptions>,
    _sftp_panel_subscriptions: Option<workspace_files::FilesPaneSubscriptions>,
    _editor_event_subscription: Option<gpui_kit::Subscription>,
    _preferences_event_subscription: gpui_kit::Subscription,
    _connections_event_subscription: Option<gpui_kit::Subscription>,
    _connections_editor_observer: Option<gpui_kit::Subscription>,
    host_navigation: Option<Entity<HostNavigation>>,
    _host_navigation_event_subscription: Option<gpui_kit::Subscription>,
    split_target_picker: Entity<split_target_picker::SplitTargetPicker>,
    split_target_picker_generation: u64,
    split_open_batch: Option<split_target_picker::PendingSplitBatch>,
    split_batch_abort_status: Option<SharedString>,
    _split_target_picker_event_subscription: gpui_kit::Subscription,
    workspace_session_state: Option<dustterm_application::workspace::WorkspaceSessionLoad>,
    workspace_session_error: Option<SharedString>,
    workspace_persistence_error: Option<SharedString>,
    workspace_persistence_notice_dismissed: bool,
    workspace_persistence_readback_in_flight: bool,
    workspace_controller: Option<WorkspaceController>,
    workspace_runtime: WorkspaceRuntime,
    workspace_files: workspace_files::WorkspaceFileRuntime,
    editor_navigation_sync_pending: bool,
    files_workspace_selection: workspace_files::FilesWorkspaceSelection,
    sftp_workbench_tab_id: TabId,
    sftp_workbench_tab_open: bool,
    sftp_workbench_close_after_batch: Option<Vec<TabId>>,
    surface_navigation_generation: u64,
    pending_sidebar_container: Option<sidebar_containers::SidebarContainerRequest>,
    pending_sftp_navigation: Option<connections::SftpNavigationRequest>,
    latest_sftp_request_id: Option<String>,
    pending_sftp_transfer_navigation: Option<connections::SftpNavigationRequest>,
    pending_sftp_host_creation: Option<connections::PendingSftpHostCreation>,
    pending_file_sftp_selections: VecDeque<connections::FileSftpSelectionRequest>,
    active_file_sftp_selection: Option<connections::FileSftpSelectionRequest>,
    workspace_orphan_cleanup_panel:
        Option<Entity<workspace_orphan_cleanup::WorkspaceOrphanCleanupPanel>>,
    _workspace_orphan_cleanup_subscription: Option<gpui_kit::Subscription>,
    workspace_tabs_view: Entity<WorkspaceTabs>,
    _workspace_tabs_subscription: gpui_kit::Subscription,
    _workspace_tabs_create_subscription: gpui_kit::Subscription,
    _workspace_tabs_observer_subscription: gpui_kit::Subscription,
    workbench_motion: Entity<workbench_motion::WorkbenchMotion>,
    workbench_sidebar_resizable_state: Entity<ResizableState>,
    _workbench_sidebar_resize_subscription: gpui_kit::Subscription,
    workbench_sidebar_restore_width: Option<gpui_kit::Pixels>,
    workbench_dock_restore_width: Option<gpui_kit::Pixels>,
    workbench_sidebar_restore_pending: bool,
    workbench_dock_restore_pending: bool,
    workbench_layout_restore_generation: u64,
    workbench_layout_intent: Option<workbench::PendingWorkbenchLayout>,
    workbench_layout_save_error: Option<SharedString>,
    workbench_top_restore_height: Option<gpui_kit::Pixels>,
    workbench_top_restore_pending: bool,
    workbench_bottom_restore_height: Option<gpui_kit::Pixels>,
    workbench_bottom_restore_pending: bool,
    host_sidebar_collapsed: bool,
    secondary_workbench_layout_customized: bool,
    workbench_dock_resizable_state: Entity<ResizableState>,
    workbench_left_tool_resizable_state: Entity<ResizableState>,
    workbench_top_resizable_state: Entity<ResizableState>,
    workbench_bottom_resizable_state: Entity<ResizableState>,
    tool_rail_state: workbench::ToolRailPanelState,
    create_host_menu_open: bool,
    suppress_next_create_host_click: bool,
    create_host_menu: Option<Entity<gpui_kit::component::menu::PopupMenu>>,
    active_toolbar_drag: Option<workbench::ActiveToolbarDrag>,
    context_panel: Option<Entity<crate::features::context::ContextPanel>>,
    _context_panel_event_subscription: Option<gpui_kit::Subscription>,
    logs_view: Option<Entity<crate::features::commands::LogsView>>,
    _logs_fill_subscription: Vec<gpui_kit::Subscription>,
    export_in_flight: HashSet<PaneId>,
    #[cfg_attr(not(test), allow(dead_code))]
    projected_logs_target_for_test: Option<crate::features::commands::LogsTarget>,
    tool_rail_operations_views:
        BTreeMap<ToolRailToolId, Entity<crate::features::operations::OperationsView>>,
    _tool_rail_operations_subscriptions: BTreeMap<ToolRailToolId, gpui_kit::Subscription>,
    runtime_tmux_attachments: HashMap<PaneId, operations::RuntimeTmuxAttachment>,
    tab_tool_contents_tab_id: Option<TabId>,
    retained_tab_tool_contents: HashMap<Option<TabId>, tab_tool_contents::RetainedTabToolContents>,
    session_reconnect: session_reconnect::SessionReconnectController,
    workspace_renders: HashMap<TabId, Entity<workspace_render::WorkspaceRender>>,
    content_host: crate::panels::content::ContentHost,
    tool_instances: crate::panels::tools::ToolPanels,
    tab_close_deadlines: BTreeMap<TabId, std::time::Instant>,
    active_content_scope: Option<TabId>,
    content_window_active: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    acceptance_activation_events: usize,
    #[cfg_attr(not(test), allow(dead_code))]
    acceptance_deactivation_events: usize,
    content_failures: BTreeMap<TabId, SharedString>,
    workspace_render_subscriptions: HashMap<TabId, gpui_kit::Subscription>,
    workspace_tools: HashMap<SessionId, Entity<crate::features::terminal_tools::TerminalToolsView>>,
    workspace_tool_subscriptions: HashMap<SessionId, gpui_kit::Subscription>,
    terminal_link_discovery_caches: HashMap<PaneId, TerminalLinkDiscoveryCache>,
    workspace_restore_generations: HashMap<PaneId, u64>,
    workspace_restore_cancellations: HashMap<PaneId, CancellationToken>,
    workspace_resource_operations: HashMap<PaneId, WorkspaceResourceOperationEntry>,
    pending_close_tab_confirmation_focus: Option<workspace_close::PendingCloseTabConfirmationFocus>,
    pending_close_batch_confirmation_focus:
        Option<workspace_close::PendingCloseBatchConfirmationFocus>,
    pending_close_batch_focus: Option<workspace_close::PendingCloseBatchFocus>,
    transfer_close_guard_generation: u64,
    pending_transfer_close_guard: Option<workspace_close::PendingTransferCloseGuard>,
    workspace_load_pending: bool,
    pending_quit_intent: Option<QuitIntent>,
    quit_preparation_failure: Option<SharedString>,
    quit_ready_emitted: bool,
    quit_ready_intent: Option<QuitIntent>,
    host_lifecycle: RootHostLifecycle,
    host_shutdown_requested: bool,
    host_shutdown_view_shown: bool,
    host_failure_message: Option<SharedString>,
    application_task_snapshot: dustterm_application::executor::ApplicationTaskSnapshot,
    failed_quit_intent: Option<QuitIntent>,
    terminal_color_scheme: TerminalColorScheme,
    cursor_blink_enabled: bool,
    cursor_blink_phase_visible: bool,
    host_signal_task: Option<gpui_kit::Task<()>>,
    visual_bells: HashMap<SessionId, u64>,
    visual_bell_generation: u64,
    cursor_blink_task: Option<gpui_kit::Task<()>>,
    pending_palette_update: Option<(TerminalPalette, usize, u64)>,
    palette_update_running: bool,
    palette_update_generation: u64,
    _appearance_subscription: gpui_kit::Subscription,
    _terminal_activation_subscription: gpui_kit::Subscription,
    _window_bounds_subscription: gpui_kit::Subscription,
}

impl RootView {
    pub(super) fn mark_container_exec_target_dirty(
        &mut self,
        pane_id: &PaneId,
        cx: &mut Context<Self>,
    ) {
        let Some(target) = self.container_exec_refresh_targets.remove(pane_id) else {
            return;
        };
        target.operations.update(cx, |view, cx| {
            view.mark_container_target_dirty(target.host_id, target.runtime, cx);
        });
    }

    pub(super) fn begin_workspace_restore(&mut self, pane_id: &PaneId) -> (u64, CancellationToken) {
        if let Some(previous) = self.workspace_restore_cancellations.remove(pane_id) {
            previous.cancel();
        }
        let generation = self
            .workspace_restore_generations
            .entry(pane_id.clone())
            .and_modify(|value| *value = value.wrapping_add(1).max(1))
            .or_insert(1);
        let generation = *generation;
        let cancellation = CancellationToken::new();
        self.workspace_restore_cancellations
            .insert(pane_id.clone(), cancellation.clone());
        (generation, cancellation)
    }

    pub(super) fn workspace_restore_is_current(&self, pane_id: &PaneId, generation: u64) -> bool {
        self.workspace_restore_generations.get(pane_id) == Some(&generation)
            && self
                .workspace_restore_cancellations
                .get(pane_id)
                .is_some_and(|token| !token.is_cancelled())
    }

    pub(super) fn cancel_workspace_restore(&mut self, pane_id: &PaneId) {
        let generation = self.workspace_restore_generations.get(pane_id).copied();
        let owner_tab_id = self
            .pending_terminal_creations
            .iter()
            .map(|creation| &creation.owner)
            .find(|owner| owner.pane_id == *pane_id && Some(owner.generation) == generation)
            .map(|owner| owner.tab_id.clone());
        let runtime_tab_id = self
            .workspace_runtime
            .pane(pane_id)
            .map(|pane| pane.tab_id.clone());
        if let Some(generation) = generation {
            self.cancel_pending_terminal_creation_for_pane(pane_id, generation);
        }
        if let Some(tab_id) = runtime_tab_id.or(owner_tab_id)
            && self
                .pending_pane_focus_intent
                .as_ref()
                .is_some_and(|intent| intent.tab_id == tab_id && intent.pane_id == *pane_id)
        {
            self.pending_pane_focus_intent = None;
        }
        if let Some(cancellation) = self.workspace_restore_cancellations.remove(pane_id) {
            cancellation.cancel();
        }
        self.workspace_restore_generations
            .entry(pane_id.clone())
            .and_modify(|generation| *generation = generation.wrapping_add(1).max(1))
            .or_insert(1);
    }

    fn pending_workspace_split_preview(
        &self,
        cx: &Context<RootView>,
    ) -> Option<(SplitCandidatePreview, TerminalLayoutNode, PaneId)> {
        if self.host_shutdown_requested
            || self.center_panel != CenterPanel::Terminal
            || logical_input_modal_blocked(
                self.connections_modal_is_active(),
                self.snippet_editor_modal_open,
                self.root_confirmation_owner.is_some(),
                self.pending_quit_intent.is_some() || self.quit_ready_intent.is_some(),
            )
            || self.connection_prompt_modal_open
            || self.split_target_picker.read(cx).is_open()
            || self
                .workspace_tabs_view
                .read(cx)
                .is_create_target_picker_open()
        {
            return None;
        }
        let controller = self.workspace_controller.as_ref()?;
        let snapshot = controller.snapshot();
        let crate::features::workspace_controller::WorkspaceResourceOperation::CreatePane {
            operation_id,
            tab_id,
            source_pane_id,
            pane,
        } = controller.pending_resource_operation()?
        else {
            return None;
        };
        let owner = self.workspace_resource_operations.get(&pane.id)?;
        if owner.operation_id() != operation_id || owner.cancel_requested() {
            return None;
        }
        if snapshot.active_tab_id.as_ref() != Some(tab_id) {
            return None;
        }
        let candidate = controller.pending_create_pane_candidate(operation_id)?;
        if candidate.active_tab_id.as_ref() != Some(tab_id) {
            return None;
        }
        let layout = candidate
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)
            .and_then(|tab| tab.terminal_layout())
            .cloned()?;
        if !layout.contains_pane(source_pane_id)
            || !layout.contains_pane(&pane.id)
            || !candidate
                .terminal_panes
                .iter()
                .any(|candidate_pane| candidate_pane.id == pane.id)
        {
            return None;
        }
        Some((
            SplitCandidatePreview {
                operation_id: operation_id.clone(),
                tab_id: tab_id.clone(),
                source_pane_id: source_pane_id.clone(),
                pane_id: pane.id.clone(),
            },
            layout,
            source_pane_id.clone(),
        ))
    }

    fn workspace_split_candidate_interaction_locked(
        &self,
        preview: &SplitCandidatePreview,
    ) -> bool {
        let owned = self
            .workspace_resource_operations
            .get(&preview.pane_id)
            .is_some_and(|entry| {
                entry.operation_id() == preview.operation_id && !entry.cancel_requested()
            });
        let pending = self
            .workspace_runtime
            .pane(&preview.pane_id)
            .is_some_and(|pane| {
                pane.tab_id == preview.tab_id
                    && pane.phase == RuntimePanePhase::RestorePending
                    && pane.session_id.is_none()
            });
        let has_orphan = self
            .workspace_runtime
            .orphan_cleanup_for_pane(&preview.pane_id)
            .next()
            .is_some();
        owned && pending && !has_orphan
    }

    fn workspace_render_layout_projection(
        snapshot: &WorkspaceSessionSnapshot,
        tab_id: &TabId,
        committed_layout: &TerminalLayoutNode,
        pending_split: Option<&(SplitCandidatePreview, TerminalLayoutNode, PaneId)>,
    ) -> Option<(TerminalLayoutNode, PaneId, Option<SplitCandidatePreview>)> {
        if let Some((preview, candidate_layout, source_pane_id)) =
            pending_split.filter(|(preview, _, _)| &preview.tab_id == tab_id)
        {
            if snapshot.active_tab_id.as_ref() != Some(tab_id)
                || !candidate_layout.contains_pane(source_pane_id)
                || !candidate_layout.contains_pane(&preview.pane_id)
            {
                return None;
            }
            return Some((
                candidate_layout.clone(),
                source_pane_id.clone(),
                Some(preview.clone()),
            ));
        }

        let pane_ids = committed_layout.pane_ids();
        let focused = snapshot
            .focused_pane_id
            .as_ref()
            .filter(|pane_id| pane_ids.contains(pane_id))
            .cloned()
            .or_else(|| pane_ids.first().cloned())?;
        Some((committed_layout.clone(), focused, None))
    }

    pub(super) fn begin_workspace_split(
        &mut self,
        operation: crate::features::workspace_controller::WorkspaceResourceOperation,
        cx: &mut Context<RootView>,
    ) {
        let crate::features::workspace_controller::WorkspaceResourceOperation::CreatePane {
            operation_id,
            tab_id,
            source_pane_id,
            pane,
        } = operation
        else {
            self.status = Some("The workspace resource operation type is invalid.".into());
            cx.notify();
            return;
        };
        let pane = *pane;

        let Some(source) = self.workspace_runtime.pane(&source_pane_id) else {
            self.fail_workspace_split_admission(
                &operation_id,
                &pane.id,
                "The split source is no longer valid; a new pane cannot be started.".into(),
                cx,
            );
            return;
        };
        if source.tab_id != tab_id
            || source.phase != self::workspace_runtime::RuntimePanePhase::Ready
            || source.session_id.is_none()
        {
            self.fail_workspace_split_admission(
                &operation_id,
                &pane.id,
                "The split source is not ready; a new pane cannot be started.".into(),
                cx,
            );
            return;
        }
        match self.workspace_runtime.pane(&pane.id) {
            Some(existing)
                if existing.tab_id == tab_id
                    && existing.persisted == pane
                    && existing.session_id.is_none()
                    && matches!(
                        existing.phase,
                        self::workspace_runtime::RuntimePanePhase::RestorePending
                    ) => {}
            Some(_) => {
                self.fail_workspace_split_admission(
                    &operation_id,
                    &pane.id,
                    "The split pane identity is already used by another resource.".into(),
                    cx,
                );
                return;
            }
            None => {
                if self
                    .workspace_runtime
                    .register_pending_pane(tab_id.clone(), pane.clone())
                    .is_err()
                {
                    self.fail_workspace_split_admission(
                        &operation_id,
                        &pane.id,
                        "Registering the split pane runtime failed.".into(),
                        cx,
                    );
                    return;
                }
            }
        }

        if self
            .workspace_runtime
            .orphan_cleanup_for_pane(&pane.id)
            .next()
            .is_some()
        {
            self.fail_workspace_split_admission(
                &operation_id,
                &pane.id,
                "The split still has unverified resource ownership and cannot be retried safely.".into(),
                cx,
            );
            return;
        }

        match self.workspace_resource_operations.get(&pane.id) {
            Some(entry) if entry.operation_id() == operation_id && entry.cancel_requested() => {
                self.status = Some(crate::locale::text(
                    "The split is still waiting for resource cleanup and cannot be restarted.",
                ));
                self.refresh_workspace_views(cx);
                cx.notify();
                return;
            }
            Some(entry) if entry.operation_id() == operation_id => {}
            Some(_) => {
                self.fail_workspace_split_admission(
                    &operation_id,
                    &pane.id,
                    "The split pane is still held by another resource operation.".into(),
                    cx,
                );
                return;
            }
            None => {
                self.workspace_resource_operations.insert(
                    pane.id.clone(),
                    self::workspace_close::WorkspaceResourceOperationEntry::new(
                        operation_id.clone(),
                    ),
                );
            }
        }
        self.status = Some(crate::locale::text("Creating split terminal…"));
        self.refresh_workspace_views(cx);
    }

    pub(super) fn complete_workspace_split_after_open_ack(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        generation: u64,
        cx: &mut Context<RootView>,
    ) {
        if !self.workspace_restore_is_current(pane_id, generation) {
            return;
        }
        let Some(entry) = self.workspace_resource_operations.get(pane_id) else {
            self.set_workspace_split_ack_error(
                pane_id,
                "The split resource is ready, but no matching workspace operation was found.".into(),
                cx,
            );
            return;
        };
        let operation_id = entry.operation_id().to_owned();
        if entry.cancel_requested() {
            self.set_workspace_split_ack_error(
                pane_id,
                "The split is waiting for its resource cleanup receipt; a cancelled candidate cannot be committed.".into(),
                cx,
            );
            return;
        }
        let pending_matches = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation())
            .is_some_and(|operation| {
                matches!(
                    operation,
                    crate::features::workspace_controller::WorkspaceResourceOperation::CreatePane {
                        operation_id: pending_id,
                        tab_id: pending_tab,
                        pane,
                        ..
                    } if pending_id == &operation_id && pending_tab == tab_id && pane.id == *pane_id
                )
            });
        if !pending_matches {
            self.set_workspace_split_ack_error(
                pane_id,
                "The split resource receipt does not match the current workspace operation; the terminal is still kept.".into(),
                cx,
            );
            return;
        }

        let completion = self
            .workspace_controller
            .as_mut()
            .map(|controller| controller.complete_resource_operation(&operation_id, Ok(())));
        if !matches!(
            completion,
            Some(Ok(WorkspaceControllerEffect::Changed { .. }))
        ) {
            self.set_workspace_split_ack_error(
                pane_id,
                "The split resource is ready, but committing the workspace failed; the terminal is still kept.".into(),
                cx,
            );
            return;
        }

        let layout = self.workspace_controller.as_ref().and_then(|controller| {
            controller
                .snapshot()
                .terminal_tabs
                .iter()
                .find(|tab| tab.id() == tab_id)
                .and_then(WorkspaceSessionTab::terminal_layout)
                .filter(|layout| layout.contains_pane(pane_id))
                .cloned()
        });
        let Some(layout) = layout else {
            self.set_workspace_split_ack_error(
                pane_id,
                "The split was committed, but the controller returned no layout containing the pane.".into(),
                cx,
            );
            return;
        };
        self.workspace_runtime
            .register_tab_layout(tab_id.clone(), layout);
        self.workspace_resource_operations.remove(pane_id);
        if self.status.as_ref().is_some_and(|status| {
            crate::locale::is_text(status.as_ref(), &["Creating split terminal…"])
        }) {
            self.status = None;
        }
        self.refresh_workspace_views(cx);
        self.persist_workspace_snapshot(cx);
        self.note_split_batch_pane_opened(pane_id, cx);
        cx.notify();
    }

    fn fail_workspace_split_admission(
        &mut self,
        operation_id: &str,
        pane_id: &PaneId,
        message: SharedString,
        cx: &mut Context<RootView>,
    ) {
        let candidate = self.workspace_controller.as_ref().and_then(|controller| {
            let crate::features::workspace_controller::WorkspaceResourceOperation::CreatePane {
                operation_id: pending_id,
                tab_id,
                pane,
                ..
            } = controller.pending_resource_operation()?
            else {
                return None;
            };
            (pending_id == operation_id && pane.id == *pane_id)
                .then(|| (tab_id.clone(), pane.as_ref().clone()))
        });
        if let Some(controller) = self.workspace_controller.as_mut() {
            controller.discard_pending_resource_operation_if(operation_id);
        }
        if let Some((tab_id, pane)) = candidate {
            let no_other_owner = self
                .workspace_resource_operations
                .get(pane_id)
                .is_none_or(|entry| entry.operation_id() == operation_id);
            let runtime_matches = self.workspace_runtime.pane(pane_id).is_some_and(|runtime| {
                runtime.tab_id == tab_id
                    && runtime.persisted == pane
                    && runtime.session_id.is_none()
            });
            let no_resources = self.workspace_runtime.has_no_session_or_orphan(pane_id);
            if no_other_owner && runtime_matches && no_resources {
                self.cancel_workspace_restore(pane_id);
                if matches!(self.workspace_runtime.remove_empty_pane(pane_id), Ok(true)) {
                    self.workspace_resource_operations.remove(pane_id);
                }
            }
        }
        if self.workspace_runtime.pane(pane_id).is_some() {
            let _ = self
                .workspace_runtime
                .set_status(pane_id, Some(message.clone()));
        }
        self.status = Some(message.clone());
        self.abort_split_batch_for_pane(pane_id, Some(message), cx);
        self.refresh_workspace_views(cx);
        cx.notify();
    }

    fn set_workspace_split_ack_error(
        &mut self,
        pane_id: &PaneId,
        message: SharedString,
        cx: &mut Context<RootView>,
    ) {
        if self.workspace_runtime.pane(pane_id).is_some() {
            let _ = self
                .workspace_runtime
                .set_status(pane_id, Some(message.clone()));
        }
        self.status = Some(message.clone());
        self.abort_split_batch_for_pane(pane_id, Some(message), cx);
        self.refresh_workspace_views(cx);
        cx.notify();
    }

    fn ensure_workspace_render_entities(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reconcile_split_target_picker(window, cx);
        self.reconcile_workspace_broadcast(window, cx);
        let live_panes = self
            .workspace_runtime
            .panes()
            .map(|(pane_id, _)| pane_id.clone())
            .collect::<HashSet<_>>();
        self.terminal_link_discovery_caches
            .retain(|pane_id, _| live_panes.contains(pane_id));
        let Some(controller) = self.workspace_controller.as_ref() else {
            self.workspace_renders.clear();
            self.workspace_render_subscriptions.clear();
            return;
        };
        let snapshot = controller.snapshot().clone();
        let pending_split = self.pending_workspace_split_preview(cx);
        let mut live_tabs = std::collections::HashSet::new();
        let mut render_specs = Vec::new();
        for tab in &snapshot.terminal_tabs {
            let WorkspaceSessionTab::Terminal {
                id: tab_id, layout, ..
            } = tab
            else {
                continue;
            };
            let Some((view_layout, focused_pane, preview)) =
                Self::workspace_render_layout_projection(
                    &snapshot,
                    tab_id,
                    layout,
                    pending_split.as_ref(),
                )
            else {
                continue;
            };
            if !view_layout.contains_pane(&focused_pane) {
                continue;
            }
            let candidate_interaction_locked = preview
                .as_ref()
                .is_some_and(|preview| self.workspace_split_candidate_interaction_locked(preview));
            live_tabs.insert(tab_id.clone());
            render_specs.push((
                tab_id.clone(),
                view_layout.clone(),
                focused_pane,
                self.workspace_pane_projections(&view_layout, cx),
                preview,
                candidate_interaction_locked,
            ));
        }

        for (tab_id, layout, focused_pane, projections, preview, candidate_interaction_locked) in
            render_specs
        {
            let source_bounds = preview.as_ref().and_then(|preview| {
                self.workspace_renders.get(&tab_id).and_then(|render| {
                    render
                        .read(cx)
                        .measured_pane_bounds(&preview.source_pane_id, cx)
                })
            });
            let candidate = workspace_render::SplitCandidateRenderContext {
                preview,
                source_bounds,
                interaction_locked: candidate_interaction_locked,
            };
            let projection = workspace_render::WorkspaceRenderProjection {
                layout,
                focused_pane,
                panes: projections,
                candidate,
                host_picker: self.split_target_picker_projection(&tab_id, cx),
            };
            if let Some(render) = self.workspace_renders.get(&tab_id) {
                render.update(cx, |render, cx| {
                    render.set_projection(projection, cx);
                });
                continue;
            }

            let root = cx.weak_entity();
            let render_tab_id = tab_id.clone();
            let callback_tab_id = tab_id.clone();
            let render = cx.new(|cx| {
                workspace_render::WorkspaceRender::new(
                    render_tab_id,
                    projection,
                    move |projection, probe_context, window, pane_cx| match root.update(
                        pane_cx,
                        |root, cx| {
                            root.render_workspace_pane(
                                callback_tab_id.clone(),
                                projection.clone(),
                                probe_context,
                                window,
                                cx,
                            )
                        },
                    ) {
                        Ok(content) => content,
                        Err(_) => div().size_full().into_any_element(),
                    },
                    cx,
                )
            });
            let subscription =
                cx.subscribe_in(&render, window, |root, _render, event, window, cx| {
                    root.handle_workspace_render_event(event.clone(), window, cx);
                });
            self.workspace_renders.insert(tab_id.clone(), render);
            self.workspace_render_subscriptions
                .insert(tab_id, subscription);
        }

        self.workspace_renders
            .retain(|tab_id, _| live_tabs.contains(tab_id));
        self.workspace_render_subscriptions
            .retain(|tab_id, _| live_tabs.contains(tab_id));
    }

    fn update_terminal_link_discovery_cache(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        binding: &UiSessionBinding,
        snapshot: &RenderSnapshot,
        cx: &mut Context<Self>,
    ) {
        let is_visible_terminal_tab = self.center_panel == CenterPanel::Terminal
            && self
                .workspace_controller
                .as_ref()
                .and_then(|controller| controller.snapshot().active_tab_id.as_ref())
                == Some(tab_id);
        if !is_visible_terminal_tab
            || binding.session_id != snapshot.session_id
            || binding.owner
                != (SessionOwner::Ui {
                    tab_id: tab_id.clone(),
                    pane_id: pane_id.clone(),
                })
        {
            return;
        }

        let Some(runtime_pane) = self.workspace_runtime.pane(pane_id) else {
            return;
        };
        let Some(runtime_snapshot) = runtime_pane.snapshot.as_ref() else {
            return;
        };
        if runtime_pane.tab_id != *tab_id
            || runtime_pane.phase != RuntimePanePhase::Ready
            || runtime_pane.session_id.as_ref() != Some(&binding.session_id)
            || runtime_snapshot.session_id != snapshot.session_id
            || runtime_snapshot.revision != snapshot.revision
            || runtime_snapshot.scrollback_offset != snapshot.scrollback_offset
            || runtime_snapshot.size != snapshot.size
            || self
                .pane_input_handlers
                .get(&binding.session_id)
                .is_none_or(|registration| registration.binding != *binding)
        {
            return;
        }

        let previous = self
            .terminal_link_discovery_caches
            .get(pane_id)
            .and_then(TerminalLinkDiscoveryCache::snapshot)
            .cloned();
        let Some(updated) = self
            .terminal_link_discovery_caches
            .entry(pane_id.clone())
            .or_default()
            .update(binding, snapshot)
        else {
            return;
        };
        if previous
            .as_ref()
            .is_none_or(|previous| !Arc::ptr_eq(previous, &updated))
        {
            self.refresh_context_panel_projection(cx);
        }
    }

    fn workspace_pane_projections(
        &self,
        layout: &TerminalLayoutNode,
        cx: &Context<RootView>,
    ) -> Vec<workspace_render::WorkspacePaneProjection> {
        let view_pane_count = layout.pane_ids().len();
        let focused_pane_id = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.snapshot().focused_pane_id.as_ref());
        let pending_operation = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.pending_resource_operation());
        let failed_operation = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.retry_pending_resource_operation());
        layout
            .pane_ids()
            .into_iter()
            .map(|pane_id| {
                let runtime = self.workspace_runtime.pane(&pane_id);
                let status = workspace_render::workspace_pane_projection_status(
                    runtime.map(|runtime| runtime.phase),
                    runtime.and_then(|runtime| runtime.status.clone()),
                );
                let split_candidate_cancelable = self
                    .workspace_resource_operations
                    .get(&pane_id)
                    .is_some_and(|entry| {
                        matches!(
                            pending_operation,
                            Some(crate::features::workspace_controller::WorkspaceResourceOperation::CreatePane {
                                operation_id,
                                pane,
                                ..
                            }) if pane.id == pane_id
                                && entry.operation_id() == operation_id
                                && !entry.cancel_requested()
                                && !entry.split_measurement_started()
                        )
                    });
                workspace_render::WorkspacePaneProjection {
                    pane_id: pane_id.clone(),
                    title: self.workspace_pane_title(&pane_id, cx),
                    session_id: runtime.and_then(|runtime| runtime.session_id.clone()),
                    target: runtime.and_then(|runtime| runtime.target.clone()),
                    snapshot: runtime.and_then(|runtime| runtime.snapshot.clone()),
                    status,
                    is_closing: workspace_render::workspace_pane_is_closing(
                        runtime.map(|runtime| runtime.phase),
                    ),
                    split_candidate_cancelable,
                    close_operation_pending: workspace_render::close_operation_targets_pane(
                        pending_operation,
                        &pane_id,
                    ),
                    close_operation_failure: workspace_render::close_operation_failure_scope(
                        failed_operation.as_ref(),
                        &pane_id,
                    ),
                    split_enabled: self.workspace_pane_can_split(&pane_id),
                    serial_port: self.pane_is_serial_port(&pane_id),
                    session_action: self.session_action_projection(&pane_id),
                    session_disconnected: self.pane_session_disconnected(&pane_id),
                    clear_shortcut: self.clear_terminal_shortcut.clone(),
                    filter_open: self.terminal_filters.contains_key(&pane_id),
                    serial_controls_open: self.serial_controls.contains(&pane_id),
                    broadcast: runtime
                        .map(|runtime| {
                            self.workspace_broadcast_header_projection(
                                &runtime.tab_id,
                                &pane_id,
                                view_pane_count,
                                focused_pane_id,
                                self.workspace_broadcast_input_binding(&runtime.tab_id, &pane_id)
                                    .is_some(),
                            )
                        })
                        .unwrap_or_default(),
                    recording: self.pane_recording_projection(&pane_id, cx),
                }
            })
            .collect()
    }

    /// Only one terminal can have a serial port open, so its pane is never split.
    pub(super) fn pane_is_serial_port(&self, pane_id: &PaneId) -> bool {
        self.workspace_runtime.pane(pane_id).is_some_and(|pane| {
            matches!(pane.target, Some(SessionTarget::Serial(_)))
                || matches!(
                    pane.persisted.target,
                    Some(WorkspaceTargetRef::Serial { .. })
                )
        })
    }

    fn workspace_pane_can_split(&self, pane_id: &PaneId) -> bool {
        self.workspace_runtime.pane_directory_is_current(pane_id)
            && self
                .session_action_projection(pane_id)
                .is_none_or(|action| !action.busy)
    }

    fn workspace_pane_title(&self, pane_id: &PaneId, cx: &Context<RootView>) -> SharedString {
        let runtime = self.workspace_runtime.pane(pane_id);
        let target = runtime.and_then(|runtime| runtime.target.as_ref());
        if let Some(title) = runtime
            .map(|runtime| runtime.persisted.title.trim())
            .filter(|title| !title.is_empty() && !is_generated_terminal_pane_title(title, target))
        {
            return SharedString::from(title.to_owned());
        }

        match target {
            Some(SessionTarget::Ssh(target)) => self
                .host_navigation
                .as_ref()
                .and_then(|navigation| navigation.read(cx).display_name_for(&target.host_id))
                .unwrap_or_else(|| crate::locale::text("SSH terminal")),
            Some(SessionTarget::Local(target)) => {
                let shell = std::path::Path::new(&target.program)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .filter(|name| !name.is_empty());
                shell.map_or_else(
                    || crate::locale::text("Local terminal"),
                    |name| SharedString::from(name.to_owned()),
                )
            }
            Some(SessionTarget::Telnet(_)) => crate::locale::text("Telnet terminal"),
            Some(SessionTarget::Serial(target)) => target
                .device
                .to_str()
                .map(|device| SharedString::from(device.to_owned()))
                .unwrap_or_else(|| crate::locale::text("Serial terminal")),
            Some(SessionTarget::Container(target)) => target
                .host_id
                .as_ref()
                .and_then(|host_id| {
                    self.host_navigation
                        .as_ref()
                        .and_then(|navigation| navigation.read(cx).display_name_for(host_id))
                })
                .unwrap_or_else(|| crate::locale::text("Container terminal")),
            None => crate::locale::text("Local terminal"),
        }
    }

    fn configure_terminal_tools(
        &self,
        tools: &Entity<crate::features::terminal_tools::TerminalToolsView>,
        session_id: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let log_available = self.services.session_logs.is_some();
        let command_block_rail_visible = preferences::interaction_policy(self)
            .is_some_and(|policy| policy.command_block_rail_visible(true));
        let keyword_rules = self
            .settings_snapshot
            .as_ref()
            .map(|snapshot| snapshot.terminal.keyword_highlights.clone());
        let theme_mode = self.theme_mode;
        let appearance = window.appearance();
        tools.update(cx, |tools, cx| {
            tools.set_session(session_id, window, cx);
            tools.set_log_available(log_available, cx);
            tools.set_command_block_rail_visible(command_block_rail_visible, cx);
            if let Some(rules) = keyword_rules {
                // The leaf keeps the last valid matcher and owns its deduplicated safe notice.
                let _ = tools.update_keyword_rules(rules, theme_mode, appearance, cx);
            }
        });
    }

    fn is_active_suggestion_binding(&self, binding: &UiSessionBinding) -> bool {
        if self.center_panel != CenterPanel::Terminal {
            return false;
        }
        let SessionOwner::Ui { tab_id, pane_id } = &binding.owner else {
            return false;
        };
        let Some(controller) = self.workspace_controller.as_ref() else {
            return false;
        };
        let snapshot = controller.snapshot();
        snapshot.active_tab_id.as_ref() == Some(tab_id)
            && snapshot.focused_pane_id.as_ref() == Some(pane_id)
            && self.workspace_runtime.session_for_pane(pane_id) == Some(&binding.session_id)
            && self
                .pane_input_handlers
                .get(&binding.session_id)
                .is_some_and(|registration| registration.binding == *binding)
    }

    fn suggestion_context_for_binding(
        &self,
        binding: &UiSessionBinding,
    ) -> Option<TerminalCommandContext> {
        if !self.is_active_suggestion_binding(binding) {
            return None;
        }
        let cached = self.terminal_command_contexts.get(&binding.session_id)?;
        (cached.binding == *binding
            && cached.context.session_id == binding.session_id
            && cached.context.owner == binding.owner
            && cached.context.session_generation == binding.session_generation
            && cached.context.prompt_ready
            && !cached.context.alternate_screen)
            .then(|| cached.context.clone())
    }

    fn refresh_active_suggestion_context(&mut self, cx: &mut Context<Self>) {
        let active_context = self.active_session_id().and_then(|session_id| {
            let binding = self
                .pane_input_handlers
                .get(&session_id)
                .map(|registration| registration.binding.clone())?;
            self.suggestion_context_for_binding(&binding)
                .map(|context| (binding, context))
        });
        let Some((binding, context)) = active_context else {
            self.terminal_command_suggestions.observe_context(None);
            self.suggestion_menu_binding = None;
            self.sync_suggestion_menu(cx);
            return;
        };
        if self
            .suggestion_menu_binding
            .as_ref()
            .is_some_and(|current| current != &binding)
        {
            self.suggestion_menu_binding = None;
        }
        if !self
            .terminal_command_suggestions
            .observe_context(Some(&context))
        {
            self.suggestion_menu_binding = None;
        }
        self.sync_suggestion_menu(cx);
    }

    fn sync_suggestion_menu(&mut self, cx: &mut Context<Self>) {
        let Some(projection) = self.terminal_command_suggestions.menu_projection() else {
            self.suggestion_menu = None;
            self.suggestion_menu_binding = None;
            self._suggestion_menu_subscription = None;
            return;
        };
        if self.suggestion_menu_binding.is_none() {
            self.suggestion_menu = None;
            self._suggestion_menu_subscription = None;
            return;
        }
        if let Some(menu) = self.suggestion_menu.as_ref() {
            menu.update(cx, |menu, cx| menu.set_projection(projection, cx));
            return;
        }
        let menu = cx.new(|_| command_suggestions::TerminalCommandSuggestionMenu::new(projection));
        let subscription = cx.subscribe(
            &menu,
            |root, source, event: &command_suggestions::TerminalCommandSuggestionMenuEvent, cx| {
                root.handle_suggestion_menu_event(source.clone(), event, cx);
            },
        );
        self.suggestion_menu = Some(menu);
        self._suggestion_menu_subscription = Some(subscription);
    }

    fn request_suggestion_snapshot(
        &mut self,
        binding: UiSessionBinding,
        mode: SuggestionQueryMode,
        immediate: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.is_active_suggestion_binding(&binding) {
            return false;
        }
        let Some(job) = self
            .terminal_command_suggestions
            .begin_snapshot(binding.clone(), mode)
        else {
            return false;
        };
        self.suggestion_menu_binding = (mode == SuggestionQueryMode::Menu).then_some(binding);
        self.pending_suggestion_snapshot = Some((job, immediate));
        self.sync_suggestion_menu(cx);
        self.start_pending_suggestion_snapshot(cx);
        cx.notify();
        true
    }

    fn start_pending_suggestion_snapshot(&mut self, cx: &mut Context<Self>) {
        let Some((job, _)) = self.pending_suggestion_snapshot.as_ref() else {
            return;
        };
        if !self
            .terminal_command_suggestions
            .snapshot_is_current(job.request_generation, &job.binding)
            || !self.is_active_suggestion_binding(&job.binding)
        {
            self.pending_suggestion_snapshot = None;
            return;
        }
        if !self.session_commands.is_idle(&job.binding.session_id) {
            return;
        }
        let Some((job, immediate)) = self.pending_suggestion_snapshot.take() else {
            return;
        };
        let binding = job.binding.clone();
        let io_binding = binding.clone();
        let generation = job.request_generation;
        let executor = self.services.executor.clone();
        let sessions = self.services.sessions.clone();
        cx.spawn(async move |this, cx| {
            if !immediate {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(50))
                    .await;
            }
            if job.cancellation.is_cancelled() {
                return;
            }
            let result = executor
                .run_cancellable(job.cancellation, move |cancellation| async move {
                    let snapshot_result: dustterm_application::AppResult<_> = async {
                        let snapshot = sessions
                            .request_shell_editing_snapshot(io_binding.clone(), cancellation)
                            .await?;
                        let context = sessions
                            .terminal_command_context(io_binding.session_id.clone())
                            .await?;
                        Ok((snapshot, context))
                    }
                    .await;
                    let availability = if snapshot_result.is_err() {
                        sessions.shell_editing_availability(io_binding).await.ok()
                    } else {
                        None
                    };
                    Ok((snapshot_result, availability))
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                if !root
                    .terminal_command_suggestions
                    .snapshot_is_current(generation, &binding)
                    || !root.is_active_suggestion_binding(&binding)
                {
                    return;
                }
                if !root.session_commands.is_idle(&binding.session_id) {
                    let mode = root.terminal_command_suggestions.active_mode();
                    root.request_suggestion_snapshot(binding.clone(), mode, immediate, cx);
                    return;
                }
                match result {
                    Ok((Ok((snapshot, context)), _))
                        if snapshot.binding == binding
                            && snapshot.context == context.version()
                            && root
                                .command_line_projection
                                .seed_shell_snapshot(&snapshot, &context) =>
                    {
                        root.terminal_command_contexts.insert(
                            binding.session_id.clone(),
                            CachedTerminalCommandContext {
                                binding: binding.clone(),
                                context: context.clone(),
                            },
                        );
                        if let Some(job) = root
                            .terminal_command_suggestions
                            .snapshot_received(generation, &context, snapshot)
                        {
                            root.sync_suggestion_menu(cx);
                            root.run_terminal_suggestion_job(job, cx);
                        } else {
                            root.terminal_command_suggestions
                                .snapshot_failed(generation, &binding, None);
                        }
                    }
                    Ok((Err(dustterm_application::AppError::Invalid { context }), _))
                        if context == dustterm_application::sessions::SHELL_EDITING_INPUT_TOO_LONG_CONTEXT =>
                    {
                        root.terminal_command_suggestions
                            .snapshot_input_too_long(generation, &binding);
                    }
                    Ok((_, availability)) => {
                        root.terminal_command_suggestions.snapshot_failed(
                            generation,
                            &binding,
                            availability,
                        );
                    }
                    Err(_) => {
                        root.terminal_command_suggestions
                            .snapshot_failed(generation, &binding, None);
                    }
                }
                root.sync_suggestion_menu(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn run_terminal_suggestion_job(
        &mut self,
        job: command_suggestions::TerminalSuggestionJob,
        cx: &mut Context<Self>,
    ) {
        let generation = job.request_generation();
        let Some(commands) = self.services.commands.clone() else {
            self.terminal_command_suggestions.fail_request(generation);
            self.sync_suggestion_menu(cx);
            return;
        };
        let executor = self.services.executor.clone();
        let (updates, mut receiver) =
            dustterm_application::commands::TerminalSuggestionProgressPublisher::channel();
        cx.spawn(async move |this, cx| {
            while let Some(progress) = receiver.recv().await {
                if this
                    .update(cx, |root, cx| {
                        if root
                            .terminal_command_suggestions
                            .is_request_current(generation)
                            && root
                                .terminal_command_suggestions
                                .apply_progress(progress, false)
                        {
                            root.sync_suggestion_menu(cx);
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.spawn(async move |this, cx| {
            let result = command_suggestions::TerminalCommandSuggestionBridge::run(
                job,
                executor,
                commands,
                Some(updates),
            )
            .await;
            let _ = this.update(cx, |root, cx| {
                if !root
                    .terminal_command_suggestions
                    .is_request_current(generation)
                {
                    return;
                }
                match result {
                    Ok(progress) => {
                        root.terminal_command_suggestions
                            .apply_progress(progress, true);
                    }
                    Err(_) => {
                        root.terminal_command_suggestions.fail_request(generation);
                    }
                }
                root.sync_suggestion_menu(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn handle_suggestion_menu_event(
        &mut self,
        source: Entity<command_suggestions::TerminalCommandSuggestionMenu>,
        event: &command_suggestions::TerminalCommandSuggestionMenuEvent,
        cx: &mut Context<Self>,
    ) {
        if !self
            .suggestion_menu
            .as_ref()
            .is_some_and(|menu| menu.entity_id() == source.entity_id())
        {
            return;
        }
        let Some(binding) = self.suggestion_menu_binding.clone() else {
            return;
        };
        if !self.is_active_suggestion_binding(&binding) {
            self.terminal_command_suggestions.clear();
            self.suggestion_menu_binding = None;
            self.sync_suggestion_menu(cx);
            return;
        }
        match event {
            command_suggestions::TerminalCommandSuggestionMenuEvent::Dismiss {
                request_generation,
            } if self
                .terminal_command_suggestions
                .is_menu_projection_current(*request_generation) =>
            {
                self.terminal_command_suggestions.dismiss_menu();
                self.suggestion_menu_binding = None;
                self.sync_suggestion_menu(cx);
                cx.notify();
            }
            command_suggestions::TerminalCommandSuggestionMenuEvent::Retry {
                request_generation,
            } if self
                .terminal_command_suggestions
                .is_request_current(*request_generation) =>
            {
                self.request_suggestion_snapshot(binding, SuggestionQueryMode::Menu, true, cx);
            }
            command_suggestions::TerminalCommandSuggestionMenuEvent::Accept {
                request_generation,
                candidate_id,
                partial_accept,
            } if self
                .terminal_command_suggestions
                .is_request_current(*request_generation) =>
            {
                let Some(context) = self.suggestion_context_for_binding(&binding) else {
                    return;
                };
                if !self.session_commands.is_idle(&binding.session_id) {
                    self.status = Some("The terminal still has input to write; accept the suggestion later.".into());
                    cx.notify();
                    return;
                }
                let Some(acceptance) = self
                    .terminal_command_suggestions
                    .accept_candidate_for_generation(
                        *request_generation,
                        candidate_id,
                        *partial_accept,
                        &context,
                    )
                else {
                    return;
                };
                if acceptance.activation
                    == dustterm_domain::commands::CommandSuggestionActivation::OpenSnippetPanel
                {
                    let navigation_generation = self.surface_navigation_generation;
                    let window_handle = self.window_handle;
                    cx.spawn(async move |this, cx| {
                        let _ = cx.update_window(window_handle, move |_, window, app| {
                            let _ = this.update(app, |root, cx| {
                                if root.surface_navigation_generation == navigation_generation
                                    && !root.host_shutdown_requested
                                    && root.is_active_suggestion_binding(&binding)
                                {
                                    root.open_snippets_content(window, cx);
                                }
                            });
                        });
                    })
                    .detach();
                    return;
                }
                if acceptance.shell_snapshot.is_none() {
                    self.terminal_command_suggestions.clear();
                    self.suggestion_menu_binding = None;
                    self.sync_suggestion_menu(cx);
                    return;
                }
                let Some(request) = self.terminal_command_suggestions.acceptance_input_request(
                    &acceptance,
                    0,
                    &context,
                ) else {
                    return;
                };
                let mode = SuggestionQueryMode::Menu;
                if !self.enqueue_session_command(
                    SessionCommand::UiInput(Box::new(session_queue::UiInputWork::new(
                        request,
                        Some(session_queue::SuggestionAcceptanceWrite {
                            acceptance: acceptance.clone(),
                            event_index: 0,
                            mode,
                        }),
                    ))),
                    cx,
                ) {
                    self.terminal_command_suggestions
                        .acceptance_input_failed(&acceptance, 0);
                    self.suggestion_menu_binding = None;
                    self.sync_suggestion_menu(cx);
                } else {
                    self.suggestion_menu_binding = None;
                    self.sync_suggestion_menu(cx);
                }
            }
            _ => {}
        }
    }

    fn enqueue_suggestion_acceptance(
        &mut self,
        binding: UiSessionBinding,
        context: &TerminalCommandContext,
        acceptance: command_suggestions::TerminalSuggestionAcceptance,
        mode: SuggestionQueryMode,
        cx: &mut Context<Self>,
    ) -> bool {
        if acceptance.shell_snapshot.is_none()
            || !self.session_commands.is_idle(&binding.session_id)
        {
            self.terminal_command_suggestions.clear();
            self.suggestion_menu_binding = None;
            self.sync_suggestion_menu(cx);
            return false;
        }
        let Some(request) =
            self.terminal_command_suggestions
                .acceptance_input_request(&acceptance, 0, context)
        else {
            return false;
        };
        let accepted = self.enqueue_session_command(
            SessionCommand::UiInput(Box::new(session_queue::UiInputWork::new(
                request,
                Some(session_queue::SuggestionAcceptanceWrite {
                    acceptance: acceptance.clone(),
                    event_index: 0,
                    mode,
                }),
            ))),
            cx,
        );
        if !accepted {
            self.terminal_command_suggestions
                .acceptance_input_failed(&acceptance, 0);
        }
        self.suggestion_menu_binding = None;
        self.sync_suggestion_menu(cx);
        accepted
    }

    fn render_workspace_pane(
        &mut self,
        tab_id: TabId,
        projection: workspace_render::WorkspacePaneProjection,
        probe_context: Option<SplitCandidateProbeContext>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let terminal_metrics = self.tab_metrics(&tab_id);
        if let Some(probe_context) = probe_context {
            return self.workspace_split_candidate_probe_element(probe_context, cx);
        }
        let (Some(session_id), Some(snapshot)) = (projection.session_id, projection.snapshot)
        else {
            return self.workspace_restore_size_probe_element(tab_id, projection.pane_id, cx);
        };
        if snapshot.session_id != session_id {
            return div()
                .size_full()
                .text_color(ThemeTokens::current(window, cx).error)
                .child("The terminal snapshot does not match the split session")
                .into_any_element();
        }

        let (tools, new_tools_view) = if let Some(tools) = self.workspace_tools.get(&session_id) {
            (tools.clone(), false)
        } else {
            let tools = cx.new(|cx| {
                crate::features::terminal_tools::TerminalToolsView::new(
                    Some(session_id.clone()),
                    window,
                    cx,
                )
            });
            let subscription = cx.subscribe_in(&tools, window, |root, tools, event, window, cx| {
                if !command_blocks::handle_event_from(root, tools.clone(), event, window, cx) {
                    root.handle_terminal_tools_event_from(tools.clone(), event, window, cx);
                }
            });
            self.workspace_tool_subscriptions
                .insert(session_id.clone(), subscription);
            self.workspace_tools
                .insert(session_id.clone(), tools.clone());
            (tools, true)
        };
        self.configure_terminal_tools(&tools, Some(session_id.clone()), window, cx);
        if new_tools_view {
            command_blocks::refresh_from_event(self, tools.clone(), session_id.clone(), cx);
        }
        let (overlays, search_overlay) = tools.update(cx, |tools, _| {
            (tools.render_overlays(&snapshot), tools.search_overlay())
        });
        let pane_id = projection.pane_id;
        let input_handler = if projection
            .session_action
            .as_ref()
            .is_some_and(|action| action.busy)
        {
            None
        } else {
            self.ensure_pane_input_handler(
                session_id.clone(),
                SessionOwner::Ui {
                    tab_id: tab_id.clone(),
                    pane_id: pane_id.clone(),
                },
                cx,
            )
        };
        let (focus, ime_preview) = if let Some(input) = input_handler.as_ref() {
            let binding = input.read(cx).binding().clone();
            self.update_terminal_link_discovery_cache(&tab_id, &pane_id, &binding, &snapshot, cx);
            let _ = input.update(cx, |handler, _| {
                handler.update_projection(
                    &binding,
                    &snapshot.session_id,
                    Some(snapshot.cursor),
                    snapshot.scrollback_offset,
                    terminal_metrics.clone(),
                )
            });
            let input = input.read(cx);
            let preview = input
                .ime_preview()
                .map(|preview| (preview.text, preview.selection_bytes));
            (input.focus_handle(), preview)
        } else {
            (self.focus_handle.clone(), None)
        };
        let ime_composing = input_handler
            .as_ref()
            .is_some_and(|input| input.read(cx).is_composing());
        let selection_gesture_active = input_handler.as_ref().is_some_and(|input| {
            tools
                .read(cx)
                .has_active_selection_gesture(input.read(cx).binding())
        });
        let selection_update_pending =
            terminal_tools_runtime::resolve_owner(self, &tools, &session_id, cx)
                .is_some_and(|owner| self.terminal_tools_runtime.selection_may_be_present(&owner));
        let suggestion_anchor_available = suggestion_overlay::anchor_available(
            &snapshot,
            selection_gesture_active || selection_update_pending,
        );
        let blink_visible = !self.cursor_blink_enabled || self.cursor_blink_phase_visible;
        let right_click_behavior = self
            .settings_snapshot
            .as_ref()
            .map(|settings| settings.terminal.right_click_behavior)
            .unwrap_or_default();
        let terminal_body_opacity = ThemeTokens::current(window, cx)
            .materials
            .terminal_body_opacity;
        #[cfg(target_os = "macos")]
        let mac_option_is_meta = preferences::interaction_policy(self)
            .map(|policy| policy.mac_option_is_meta())
            .unwrap_or_else(|| TerminalSettings::default().mac_option_is_meta);
        #[cfg(not(target_os = "macos"))]
        let mac_option_is_meta = false;
        let (quick_select_matches, quick_select_prefix) =
            self.quick_select_frame(self.terminal_view_bindings.get(&session_id), &snapshot);
        let canvas = terminal_canvas(
            TerminalCanvasFrame {
                theme: ThemeTokens::current(window, cx),
                view_binding: self.terminal_view_bindings.get(&session_id).cloned(),
                snapshot: Some(self.keyboard_copy_snapshot(
                    self.terminal_view_bindings.get(&session_id),
                    snapshot.clone(),
                )),
                ime_preview,
                mac_option_is_meta,
                metrics: terminal_metrics.clone(),
                overlays,
                cursor_blink_phase_visible: blink_visible,
                visual_bell_active: self.visual_bells.contains_key(&session_id),
                quick_select_matches,
                quick_select_prefix,
                copy_mode_cursor: self
                    .keyboard_copy_cursor(self.terminal_view_bindings.get(&session_id)),
                on_external_files_dropped: match projection.target.as_ref() {
                    Some(SessionTarget::Local(_)) => self
                        .terminal_command_contexts
                        .get(&session_id)
                        .filter(|cached| {
                            self.terminal_view_bindings.get(&session_id) == Some(&cached.binding)
                        })
                        .map(|cached| ExternalFileDropHandler::Local(cached.context.shell_dialect)),
                    Some(SessionTarget::Ssh(_)) => input_handler.as_ref().map(|input| {
                        ssh_file_drop::handler(
                            cx.entity().downgrade(),
                            input.clone(),
                            tools.clone(),
                        )
                    }),
                    _ => None,
                },
            },
            cx.entity(),
            input_handler.clone(),
            tools,
            focus.clone(),
            right_click_behavior,
        );
        let mut canvas_region = div()
            .id(format!("workspace-terminal-canvas-{}", pane_id.as_str()))
            .debug_selector(|| format!("workspace-terminal-canvas-{}", pane_id.as_str()))
            .size_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_hidden();
        if input_handler.is_none() {
            let click_tab_id = tab_id.clone();
            let click_pane_id = pane_id.clone();
            canvas_region = canvas_region.on_mouse_down(
                MouseButton::Left,
                cx.listener(move |root, _, window, cx| {
                    root.focus_workspace_pane(
                        click_tab_id.clone(),
                        click_pane_id.clone(),
                        window,
                        cx,
                    );
                }),
            );
        }
        if let Some(input) = input_handler.as_ref() {
            let key_down_input = input.clone();
            let key_up_input = input.clone();
            canvas_region = canvas_region
                .track_focus(&focus)
                .key_context(crate::terminal_input_handler::TERMINAL_INPUT_CONTEXT)
                .on_key_down(cx.listener(move |root, event, window, cx| {
                    root.handle_pane_key_down(key_down_input.clone(), event, window, cx);
                }))
                .on_key_up(cx.listener(move |root, event, _, cx| {
                    root.handle_pane_key_up(key_up_input.clone(), event, cx);
                }));
        }
        canvas_region = canvas_region.child(canvas);
        let mut canvas_host = div()
            .id(format!(
                "workspace-terminal-canvas-host-{}",
                pane_id.as_str()
            ))
            .size_full()
            .flex_1()
            .relative()
            .min_w(px(0.))
            .min_h(px(0.))
            .overflow_hidden()
            .bg(terminal_background_color(snapshot.palette).opacity(terminal_body_opacity))
            .child(canvas_region);
        if let Some(search) = search_overlay {
            let placement = search.read(cx).overlay_placement();
            canvas_host = canvas_host.child(terminal_search_overlay_element(
                search,
                placement,
                &terminal_metrics,
            ));
        }
        let mut container = div()
            .id(format!("workspace-terminal-pane-body-{}", pane_id.as_str()))
            .size_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .flex_col();
        let active_binding = input_handler
            .as_ref()
            .map(|input| input.read(cx).binding().clone());
        if ime_composing && let Some(binding) = active_binding.as_ref() {
            self.suspend_suggestions_for_ime(binding, cx);
        }
        let menu_matches_binding = self.suggestion_menu.is_some()
            && active_binding
                .as_ref()
                .is_some_and(|binding| self.suggestion_menu_binding.as_ref() == Some(binding));
        let inline_ghost = active_binding.as_ref().and_then(|binding| {
            self.terminal_command_suggestions
                .inline_ghost()
                .filter(|ghost| &ghost.binding == binding)
        });
        let show_suggestion_overlays = suggestion_anchor_available
            && keybinding_focus::suggestion_overlays_visible(
                ime_composing,
                menu_matches_binding,
                inline_ghost.is_some(),
            );
        if show_suggestion_overlays
            && menu_matches_binding
            && let Some(menu) = self.suggestion_menu.as_ref()
        {
            canvas_host = canvas_host.child(suggestion_overlay::anchored_menu(
                menu.clone(),
                snapshot.cursor,
                terminal_metrics.clone(),
            ));
        } else if show_suggestion_overlays
            && !suggestion_overlay::has_native_prediction(&snapshot)
            && let Some(ghost) = inline_ghost
        {
            let foreground = snapshot.palette.dim_foreground;
            let color = gpui_kit::rgb(
                u32::from(foreground.red) << 16
                    | u32::from(foreground.green) << 8
                    | u32::from(foreground.blue),
            );
            canvas_host = canvas_host.child(suggestion_overlay::inline_ghost(
                format!("suggestion-ghost-{}", pane_id.as_str()).into(),
                ghost.text.into(),
                snapshot.cursor,
                terminal_metrics.clone(),
                color.into(),
            ));
        }
        if let Some(binding) = active_binding.as_ref()
            && let Some(overlay) = self.render_keyboard_copy_overlay(binding, window, cx)
        {
            canvas_host = canvas_host.child(overlay);
        }
        if let Some(binding) = active_binding.as_ref()
            && let Some(overlay) = self.render_ssh_drop_overlay(binding, window, cx)
        {
            canvas_host = canvas_host.child(overlay);
        }
        if let Some(filter) = self.terminal_filters.get(&pane_id) {
            container = container.child(filter.view.clone());
            // Full-screen programs such as nano stay visible.
            if !snapshot.modes.alternate_screen {
                let lines = filter.view.read(cx).render_lines(
                    &filter.view,
                    snapshot.palette,
                    &terminal_metrics,
                    terminal_background_color(snapshot.palette),
                    window,
                );
                canvas_host = canvas_host.children(lines);
            }
        }
        if matches!(projection.target.as_ref(), Some(SessionTarget::Serial(_)))
            && let Some(binding) = active_binding.as_ref()
            && let Some(toolbar) = self.render_serial_debug_toolbar(&pane_id, binding, window, cx)
        {
            container = container.child(toolbar);
        }
        container = container.child(canvas_host);
        container.into_any_element()
    }

    fn focus_workspace_pane(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let result = self.workspace_controller.as_mut().map(|controller| {
            controller.apply_pane_event(&tab_id, WorkspacePaneEvent::Activate(pane_id.clone()))
        });
        self.clear_pending_pane_focus();
        let focus_changed = matches!(&result, Some(Ok(WorkspaceControllerEffect::Changed { .. })));
        match result {
            Some(Ok(WorkspaceControllerEffect::Changed { .. })) => {
                self.cancel_visible_transfer_preparation(cx);
                self.center_panel = CenterPanel::Terminal;
                self.refresh_workspace_views(cx);
                self.persist_workspace_snapshot(cx);
            }
            Some(Ok(WorkspaceControllerEffect::Unchanged)) => {
                self.cancel_visible_transfer_preparation(cx);
                self.center_panel = CenterPanel::Terminal;
            }
            Some(Ok(WorkspaceControllerEffect::ResourceOperation(operation))) => {
                self.handle_workspace_resource_operation(operation, cx);
            }
            Some(Err(error)) => {
                self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                cx.notify();
                return false;
            }
            None => return false,
        }
        self.pending_key_commits.clear();
        self.request_workspace_pane_focus(tab_id.clone(), pane_id.clone(), window, cx);
        self.cancel_unfocused_pane_compositions(window, cx);
        self.refresh_commands_session(cx);
        self.refresh_active_suggestion_context(cx);
        if focus_changed {
        }
        if self.workspace_runtime.pane(&pane_id).is_some() {
            self.request_workspace_pane_snapshot(tab_id, pane_id, cx);
        }
        self.sync_tool_projection_before_first_draw(window, cx);
        cx.notify();
        true
    }

    fn activate_workspace_tab(
        &mut self,
        tab_id: &TabId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_workspace_tab_surface(tab_id, true, window, cx);
    }

    fn activate_workspace_tab_surface(
        &mut self,
        tab_id: &TabId,
        request_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.workspace_controller.as_ref().and_then(|controller| {
            controller
                .snapshot()
                .terminal_tabs
                .iter()
                .find(|tab| tab.id() == tab_id)
                .cloned()
        });
        let Some(tab) = tab else {
            return;
        };
        self.sync_tool_rail_active_tab();
        let retains_visible_files = matches!(
            (&tab, &self.files_workspace_selection),
            (WorkspaceSessionTab::SftpTransfer { id, .. }, workspace_files::FilesWorkspaceSelection::TransferTab(current)) if id == current
        );
        if !retains_visible_files {
            self.cancel_visible_transfer_preparation(cx);
        }
        self.cancel_file_sftp_selections(cx);
        self.surface_navigation_generation = self.surface_navigation_generation.wrapping_add(1);
        self.clear_pending_pane_focus();
        self.clear_keybinding_chord();
        let mut tool_projection_synced = false;
        match tab {
            WorkspaceSessionTab::Terminal { layout, .. } => {
                self.center_panel = CenterPanel::Terminal;
                if request_focus && let Some(pane_id) = layout.pane_ids().into_iter().next() {
                    tool_projection_synced =
                        self.focus_workspace_pane(tab_id.clone(), pane_id, window, cx);
                } else {
                    let session_id = self.workspace_controller.as_ref().and_then(|controller| {
                        controller
                            .snapshot()
                            .focused_pane_id
                            .as_ref()
                            .filter(|id| layout.contains_pane(id))
                            .and_then(|id| self.workspace_runtime.session_for_pane(id))
                            .cloned()
                    });
                    self.set_reported_focus_session(session_id, cx);
                }
            }
            WorkspaceSessionTab::SftpTransfer { .. } => {
                self.center_panel = CenterPanel::Files;
                self.files_workspace_selection =
                    workspace_files::FilesWorkspaceSelection::TransferTab(tab_id.clone());
                self.ensure_workspace_file_tab(tab_id, window, cx);
                self.set_reported_focus_session(None, cx);
                let transfer_is_current =
                    self.workspace_controller
                        .as_ref()
                        .is_some_and(|controller| {
                            controller.snapshot().active_tab_id.as_ref() == Some(tab_id)
                        })
                        && self.workspace_files.files_pane(tab_id).is_some()
                        && matches!(
                            self.workspace_files.restore_state(tab_id),
                            Some(workspace_files::WorkspaceFileRestoreState::Ready)
                        );
                if transfer_is_current && self.tool_rail_rendered_compact.0 {
                    if request_focus && !self.tool_panel_overlay_focus_is_blocked(window, cx) {
                        self.tool_rail_state
                            .hide_compact_drawer_for_tab(Some(tab_id));
                        self.close_compact_drawer_for_center_navigation(window, cx);
                    } else if !request_focus
                        && !self.compact_host_drawer_open
                        && !self.compact_tool_drawer_open
                    {
                        self.tool_rail_state
                            .hide_compact_drawer_for_tab(Some(tab_id));
                    }
                }
            }
            WorkspaceSessionTab::FileWorkspace { .. } => {
                self.center_panel = CenterPanel::Editor;
                self.ensure_workspace_file_tab(tab_id, window, cx);
                self.activate_host_file_workspace(tab_id, window, cx);
                if request_focus
                    && !self.tool_panel_overlay_focus_is_blocked(window, cx)
                    && let Some(editor) = self.file_editor_workspace.clone()
                {
                    editor.update(cx, |editor, cx| {
                        editor.focus_active_editor(window, cx);
                    });
                }
                self.set_reported_focus_session(None, cx);
            }
            WorkspaceSessionTab::WorkspaceFile { .. } => {
                if let Some(editor) = self.file_editor_workspace.clone() {
                    editor.update(cx, |editor, cx| editor.set_embedded_navigation(false, cx));
                }
                self.center_panel = CenterPanel::Editor;
                self.ensure_workspace_file_tab(tab_id, window, cx);
                self.activate_workspace_file_tab(tab_id, cx);
                self.set_reported_focus_session(None, cx);
            }
            WorkspaceSessionTab::Extension {
                content_id,
                state_version,
                state,
                ..
            } => {
                let scope = tab_id.clone();
                self.center_panel = CenterPanel::Contributed;
                self.active_content_scope = Some(scope.clone());
                self.set_reported_focus_session(None, cx);
                if let Err(error) = self.activate_content_tab(
                    scope,
                    &content_id,
                    state_version,
                    state,
                    request_focus,
                    window,
                    cx,
                ) {
                    self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                }
            }
            WorkspaceSessionTab::Unsupported { .. } => {
                self.center_panel = CenterPanel::Terminal;
                self.set_reported_focus_session(None, cx);
            }
        }
        if self.center_panel == CenterPanel::Terminal {
            self.request_visible_workspace_snapshots(cx);
        }
        self.cancel_unfocused_pane_compositions(window, cx);
        self.refresh_commands_session(cx);
        self.refresh_active_suggestion_context(cx);
        self.refresh_workspace_views(cx);
        if !tool_projection_synced {
            self.sync_tool_projection_before_first_draw(window, cx);
        }
        cx.notify();
    }

    fn handle_workspace_render_event(
        &mut self,
        event: workspace_render::WorkspaceRenderEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            workspace_render::WorkspaceRenderEvent::RetryPane { tab_id, pane_id } => {
                let Some(pane) = self.workspace_runtime.pane(&pane_id) else {
                    self.status = Some(crate::locale::text(
                        "This pane no longer exists and cannot be retried.",
                    ));
                    cx.notify();
                    return;
                };
                let pane_tab_id = pane.tab_id.clone();
                let pane_phase = pane.phase;
                let pane_has_session = pane.session_id.is_some();
                let runtime_persisted = pane.persisted.clone();
                if pane_tab_id != tab_id {
                    self.status = Some(crate::locale::text("The pane retry target has changed."));
                    cx.notify();
                    return;
                }
                if let Some(operation) = self.retry_failed_close_pane_for_target(&tab_id, &pane_id)
                {
                    if let Some(controller) = self.workspace_controller.as_mut() {
                        controller.mark_resource_operation_retrying(operation.operation_id());
                    }
                    self.handle_workspace_resource_operation_from_window(
                        operation, None, window, cx,
                    );
                    return;
                }
                let failed_close_tab = self
                    .workspace_controller
                    .as_ref()
                    .and_then(|controller| controller.retry_pending_resource_operation())
                    .filter(|operation| {
                        matches!(
                            operation,
                            crate::features::workspace_controller::WorkspaceResourceOperation::CloseTab {
                                tab_id: pending_tab,
                                pane_ids,
                                ..
                            } if pending_tab == &tab_id && pane_ids.contains(&pane_id)
                        )
                    });
                if failed_close_tab.is_some() {
                    self.handle_workspace_tab_event(
                        &WorkspaceTabEvent::Close(tab_id.clone()),
                        window,
                        cx,
                    );
                    return;
                }
                let pending_operation = self
                    .workspace_controller
                    .as_ref()
                    .and_then(|controller| controller.pending_resource_operation());
                if workspace_render::close_operation_targets_pane(pending_operation, &pane_id) {
                    self.status = Some(crate::locale::text(
                        "This pane has a pending close; continue through its close or cleanup action.",
                    ));
                    cx.notify();
                    return;
                }
                if let Some(entry) = self.workspace_resource_operations.get_mut(&pane_id) {
                    let operation = self
                        .workspace_controller
                        .as_ref()
                        .and_then(|controller| controller.retry_pending_resource_operation());
                    let Some(operation) = operation else {
                        self.status = Some(crate::locale::text(
                            "The split is awaiting its receipt, or no safely retryable failure is available.",
                        ));
                        cx.notify();
                        return;
                    };
                    let (
                        operation_id,
                        pending_tab_id,
                        pending_pane_id,
                        pending_persisted,
                    ) = match &operation {
                        crate::features::workspace_controller::WorkspaceResourceOperation::CreatePane {
                            operation_id,
                            tab_id,
                            pane: candidate,
                            ..
                        } => (
                            operation_id.as_str(),
                            tab_id,
                            &candidate.id,
                            candidate.as_ref().clone(),
                        ),
                        crate::features::workspace_controller::WorkspaceResourceOperation::ClosePane { .. }
                        | crate::features::workspace_controller::WorkspaceResourceOperation::CloseTab { .. } => {
                            self.status = Some(crate::locale::text(
                                "The failed operation is not a split create and cannot be retried as a pane.",
                            ));
                            cx.notify();
                            return;
                        }
                    };
                    let exact_pending = pending_tab_id == &tab_id
                        && pending_pane_id == &pane_id
                        && entry.operation_id() == operation_id
                        && pending_persisted == runtime_persisted;
                    let has_runtime_owner =
                        self.workspace_runtime.session_for_pane(&pane_id).is_some()
                            || self
                                .workspace_runtime
                                .orphan_cleanup_for_pane(&pane_id)
                                .next()
                                .is_some();
                    if pane_phase != RuntimePanePhase::RestoreFailed
                        || pane_has_session
                        || !exact_pending
                        || entry.cancel_requested()
                        || has_runtime_owner
                        || !entry.reset_split_measurement_for_retry(operation_id)
                    {
                        self.status = Some(crate::locale::text(
                            "Split resource ownership or close state could not be verified; the record is retained without retry.",
                        ));
                        cx.notify();
                        return;
                    }
                    if self
                        .workspace_runtime
                        .rearm_failed_split_for_measurement(&tab_id, &pending_persisted)
                        .is_err()
                    {
                        self.status = Some(crate::locale::text(
                            "The failed pane target or runtime phase changed; it was not restarted.",
                        ));
                        cx.notify();
                        return;
                    }
                    if let Some(controller) = self.workspace_controller.as_mut() {
                        controller.mark_resource_operation_retrying(operation.operation_id());
                    }
                    self.handle_workspace_resource_operation(operation, cx);
                } else if pane_phase == RuntimePanePhase::RestoreFailed && !pane_has_session {
                    let pending_split_owns_pane = self
                        .workspace_controller
                        .as_ref()
                        .and_then(|controller| controller.pending_resource_operation())
                        .is_some_and(|operation| {
                            matches!(
                                operation,
                                crate::features::workspace_controller::WorkspaceResourceOperation::CreatePane {
                                    pane,
                                    ..
                                } if pane.id == pane_id
                            )
                        });
                    if pending_split_owns_pane {
                        self.status = Some(crate::locale::text(
                            "The split operation owner is missing; it cannot bypass first-size validation.",
                        ));
                        cx.notify();
                        return;
                    }
                    self.restore_workspace_pane(tab_id, runtime_persisted, cx);
                } else {
                    self.status = Some(crate::locale::text(
                        "This pane has no retryable restore action right now.",
                    ));
                    cx.notify();
                }
            }
            workspace_render::WorkspaceRenderEvent::KeepPane { tab_id, pane_id } => {
                self.keep_failed_close_operation(&tab_id, &pane_id, false, cx);
            }
            workspace_render::WorkspaceRenderEvent::KeepTab { tab_id, pane_id } => {
                self.keep_failed_close_operation(&tab_id, &pane_id, true, cx);
            }
            workspace_render::WorkspaceRenderEvent::ReconnectPane {
                tab_id,
                pane_id,
                binding,
            } => self.reconnect_workspace_pane(tab_id, pane_id, binding, window, cx),
            workspace_render::WorkspaceRenderEvent::CancelReconnect {
                tab_id,
                pane_id,
                binding,
                attempt_id,
            } => match attempt_id {
                Some(attempt_id) => {
                    self.cancel_session_reconnect(pane_id, binding, attempt_id, cx);
                }
                None => self.cancel_auto_reconnect(tab_id, pane_id, binding, cx),
            },
            workspace_render::WorkspaceRenderEvent::CancelSplitCandidate { preview } => {
                self.cancel_unadmitted_workspace_split(&preview, cx);
            }
            workspace_render::WorkspaceRenderEvent::TerminalAction {
                tab_id,
                pane_id,
                action,
            } => {
                if self.workspace_modal_active(window, cx)
                    || self.quit_ready_intent.is_some()
                    || gpui_kit::component::WindowExt::has_active_dialog(window, cx)
                    || window.has_active_prompt()
                    || self.center_panel != CenterPanel::Terminal
                    || self.visible_workspace_tab_id().as_ref() != Some(&tab_id)
                    || !self
                        .workspace_runtime
                        .pane(&pane_id)
                        .is_some_and(|pane| pane.tab_id == tab_id)
                {
                    return;
                }
                match action {
                    crate::features::workspace_panes::PaneMoreAction::OpenRecordings => {
                        self.open_recordings_panel(window, cx);
                    }
                    crate::features::workspace_panes::PaneMoreAction::ToggleFilter => {
                        self.toggle_terminal_filter(pane_id, window, cx);
                    }
                    crate::features::workspace_panes::PaneMoreAction::ToggleSerialControls => {
                        self.toggle_serial_controls(pane_id, cx);
                    }
                    crate::features::workspace_panes::PaneMoreAction::ExportOutput => {
                        self.export_pane_terminal_output(tab_id, pane_id, window, cx);
                    }
                    crate::features::workspace_panes::PaneMoreAction::Reconnect => {
                        if let Some(projection) = self.session_action_projection(&pane_id)
                            && !projection.busy
                            && projection.attempt_id.is_none()
                        {
                            self.reconnect_workspace_pane(
                                tab_id,
                                pane_id,
                                projection.binding,
                                window,
                                cx,
                            );
                        }
                    }
                    crate::features::workspace_panes::PaneMoreAction::Keybinding(action) => {
                        if !self.focus_workspace_pane(tab_id.clone(), pane_id.clone(), window, cx) {
                            return;
                        }
                        let focused_matches =
                            self.workspace_controller
                                .as_ref()
                                .is_some_and(|controller| {
                                    let snapshot = controller.snapshot();
                                    snapshot.active_tab_id.as_ref() == Some(&tab_id)
                                        && snapshot.focused_pane_id.as_ref() == Some(&pane_id)
                                });
                        if !focused_matches {
                            return;
                        }
                        self.dispatch_keybinding_action(action, window, cx);
                    }
                }
            }
            workspace_render::WorkspaceRenderEvent::RecordingAction {
                tab_id,
                pane_id,
                action,
            } => {
                if self.workspace_modal_active(window, cx)
                    || self.quit_ready_intent.is_some()
                    || gpui_kit::component::WindowExt::has_active_dialog(window, cx)
                    || window.has_active_prompt()
                    || self.center_panel != CenterPanel::Terminal
                    || self.visible_workspace_tab_id().as_ref() != Some(&tab_id)
                    || !self
                        .workspace_runtime
                        .pane(&pane_id)
                        .is_some_and(|pane| pane.tab_id == tab_id)
                {
                    return;
                }
                self.handle_pane_recording_action(tab_id, pane_id, action, window, cx);
            }
            workspace_render::WorkspaceRenderEvent::Pane { tab_id, event } => {
                if matches!(
                    &event,
                    WorkspacePaneEvent::Close(_)
                        | WorkspacePaneEvent::CloseFromKeyboard { .. }
                        | WorkspacePaneEvent::Split { .. }
                        | WorkspacePaneEvent::ChooseSplitTarget { .. }
                ) {
                    self.discard_unresourced_failed_split_candidate(cx);
                }
                if let WorkspacePaneEvent::CancelSplitTarget {
                    pane_id,
                    direction,
                    before,
                    request_generation,
                } = &event
                {
                    self.cancel_split_target_picker_request(
                        pane_id,
                        *direction,
                        *before,
                        *request_generation,
                        window,
                        cx,
                    );
                    return;
                }
                if matches!(
                    event,
                    WorkspacePaneEvent::ToggleBroadcastTarget { .. }
                        | WorkspacePaneEvent::ShowBroadcast { .. }
                ) {
                    self.handle_workspace_broadcast_header_event(&tab_id, event, window, cx);
                    return;
                }
                let (event, keyboard_close_focus) = match event {
                    WorkspacePaneEvent::CloseFromKeyboard {
                        pane_id,
                        close_focus,
                    } => {
                        if !close_focus.is_focused(window) {
                            return;
                        }
                        (WorkspacePaneEvent::Close(pane_id), Some(close_focus))
                    }
                    event => (event, None),
                };
                if let WorkspacePaneEvent::ChooseSplitTarget {
                    pane_id,
                    direction,
                    before,
                } = &event
                {
                    self.open_split_target_picker(
                        tab_id.clone(),
                        pane_id.clone(),
                        *direction,
                        *before,
                        window,
                        cx,
                    );
                    return;
                }
                if let WorkspacePaneEvent::Activate(pane_id) = event {
                    self.focus_workspace_pane(tab_id, pane_id, window, cx);
                    return;
                }
                if let WorkspacePaneEvent::Close(pane_id) = &event {
                    if let Some(operation) =
                        self.retry_failed_close_pane_for_target(&tab_id, pane_id)
                    {
                        if let Some(controller) = self.workspace_controller.as_mut() {
                            controller.mark_resource_operation_retrying(operation.operation_id());
                        }
                        let window_focus =
                            match close_retry_focus_source(keyboard_close_focus.as_ref()) {
                                CloseRetryFocusSource::Keyboard => keyboard_close_focus,
                                CloseRetryFocusSource::Pointer => None,
                            };
                        self.handle_workspace_resource_operation_from_window(
                            operation,
                            window_focus,
                            window,
                            cx,
                        );
                        return;
                    }
                    let committed_layout =
                        self.workspace_controller.as_ref().and_then(|controller| {
                            controller
                                .snapshot()
                                .terminal_tabs
                                .iter()
                                .find(|tab| tab.id() == &tab_id)
                                .and_then(|tab| tab.terminal_layout())
                        });
                    let closes_last_pane =
                        is_last_committed_workspace_pane(committed_layout, pane_id);
                    if closes_last_pane {
                        if self.defer_workspace_split_close_intent(
                            WorkspaceDeferredCloseIntent::Pane {
                                tab_id: tab_id.clone(),
                                pane_id: pane_id.clone(),
                            },
                            false,
                            keyboard_close_focus.as_ref(),
                            None,
                            window,
                            cx,
                        ) {
                            return;
                        }
                        self.request_workspace_tab_close_with_confirmation(
                            tab_id.clone(),
                            window,
                            cx,
                        );
                        return;
                    }
                    if self.defer_workspace_split_close_intent(
                        WorkspaceDeferredCloseIntent::Pane {
                            tab_id: tab_id.clone(),
                            pane_id: pane_id.clone(),
                        },
                        true,
                        keyboard_close_focus.as_ref(),
                        None,
                        window,
                        cx,
                    ) {
                        return;
                    }
                    let committed_layout =
                        self.workspace_controller.as_ref().and_then(|controller| {
                            controller
                                .snapshot()
                                .terminal_tabs
                                .iter()
                                .find(|tab| tab.id() == &tab_id)
                                .and_then(|tab| tab.terminal_layout())
                        });
                    if is_removed_uncommitted_workspace_pane(
                        committed_layout,
                        self.workspace_runtime.pane(pane_id).is_some(),
                        pane_id,
                    ) {
                        return;
                    }
                }
                if let WorkspacePaneEvent::Split { pane_id, .. } = &event
                    && self.pane_is_serial_port(pane_id)
                {
                    self.status = Some(crate::locale::text(
                        "A serial port can be open in one pane only, so it cannot be split.",
                    ));
                    cx.notify();
                    return;
                }
                if let WorkspacePaneEvent::Split { pane_id, .. } = &event
                    && !self.workspace_pane_can_split(pane_id)
                {
                    self.status = Some(crate::locale::text(
                        "The terminal directory is syncing. Try splitting again shortly.",
                    ));
                    self.request_workspace_pane_snapshot(tab_id, pane_id.clone(), cx);
                    cx.notify();
                    return;
                }
                let runtime = &self.workspace_runtime;
                let result = self
                    .workspace_controller
                    .as_mut()
                    .map(|controller| match event {
                        WorkspacePaneEvent::Split {
                            pane_id,
                            direction,
                            before,
                        } => {
                            let current_cwd = runtime
                                .pane(&pane_id)
                                .filter(|pane| {
                                    pane.tab_id == tab_id && pane.phase == RuntimePanePhase::Ready
                                })
                                .and_then(|pane| pane.current_working_directory.as_deref());
                            controller.begin_split(
                                &tab_id,
                                &pane_id,
                                direction,
                                before,
                                current_cwd,
                            )
                        }
                        event => controller.apply_pane_event(&tab_id, event),
                    });
                match result {
                    Some(Ok(WorkspaceControllerEffect::Unchanged)) => {}
                    Some(Ok(WorkspaceControllerEffect::Changed { .. })) => {
                        self.refresh_workspace_views(cx);
                        self.persist_workspace_snapshot(cx);
                    }
                    Some(Ok(WorkspaceControllerEffect::ResourceOperation(operation))) => {
                        if keyboard_close_focus.is_some() {
                            self.handle_workspace_resource_operation_from_window(
                                operation,
                                keyboard_close_focus,
                                window,
                                cx,
                            );
                        } else {
                            self.dispatch_split_resource_operation(operation, window, cx);
                        }
                    }
                    Some(Err(error)) => {
                        self.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                        cx.notify();
                    }
                    None => {
                        self.status = Some(crate::locale::text(
                            "The workspace is not ready to change splits.",
                        ));
                        cx.notify();
                    }
                }
            }
        }
    }

    pub fn new(services: AppServices, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_for_window(services, WindowRole::Primary, None, None, window, cx)
    }

    pub fn new_for_window(
        services: AppServices,
        window_role: WindowRole,
        initial_theme: Option<ThemeMode>,
        initial_settings: Option<SettingsSnapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let content_host = crate::panels::content::ContentHost::default();
        let tool_instances = crate::panels::tools::ToolPanels::default();
        let initial_appearance = window.appearance();
        let initial_theme_mode = initial_settings
            .as_ref()
            .map(|settings| settings.theme_mode)
            .or(initial_theme)
            .unwrap_or(ThemeMode::Dark);
        if let Some(settings) = initial_settings.as_ref() {
            cx.set_global(crate::theme::BackgroundMaterialSettings::from_snapshot(
                settings,
            ));
        }
        apply_theme_mode(initial_theme_mode, initial_appearance, cx);
        preferences::apply_window_background_appearance(
            window,
            ThemeTokens::current(window, cx).materials,
        );
        let appearance_subscription = cx.observe_window_appearance(window, |view, window, cx| {
            view.window_appearance = window.appearance();
            apply_theme_mode(view.theme_mode, view.window_appearance, cx);
            view.refresh_terminal_keyword_rules(window, cx);
            view.queue_terminal_palette_update(cx);
            cx.notify();
        });
        let focus_handle = cx.focus_handle();
        let compact_drawer_focus_handle = cx.focus_handle();
        let connections_modal_focus_handle = cx.focus_handle();
        let snippet_editor_modal_focus_handle = cx.focus_handle();
        let focus_in_subscription = cx.on_focus(&focus_handle, window, |view, _, cx| {
            let session_id = view.focused_terminal_session_id();
            view.set_reported_focus_session(session_id, cx);
            cx.notify();
        });
        let focus_out_subscription = cx.on_blur(&focus_handle, window, |view, _, cx| {
            view.set_reported_focus_session(None, cx);
            cx.notify();
        });
        let floating_drag_focus_lost_subscription = cx.on_focus_lost(window, |view, _, cx| {
            if view.tool_rail_state.finish_floating_drag() {
                cx.notify();
            }
        });
        let configuration_recovery = services.preferences.recovery_state();
        let workbench_motion = cx.new(|_| workbench_motion::WorkbenchMotion::default());
        let workbench_sidebar_resizable_state = cx.new(|_| ResizableState::default());
        let workbench_sidebar_resize_subscription = cx.subscribe(
            &workbench_sidebar_resizable_state,
            |_, _, _: &ResizablePanelEvent, cx| cx.notify(),
        );
        let workbench_dock_resizable_state = cx.new(|_| ResizableState::default());
        let workbench_left_tool_resizable_state = cx.new(|_| ResizableState::default());
        let workbench_top_resizable_state = cx.new(|_| ResizableState::default());
        let workbench_bottom_resizable_state = cx.new(|_| ResizableState::default());
        if window_role == WindowRole::Primary {
            crate::locale::apply_interface_language(
                InterfaceLanguage::System,
                services.system_locale.as_deref().unwrap_or("en-US"),
            );
        }
        let files_pane = Self::new_files_panel(&services, cx);
        if let Some(pane) = files_pane.as_ref() {
            pane.update(cx, |pane, cx| pane.set_host_picker_enabled(true, cx));
        }
        let sftp_panel = Self::new_files_panel(&services, cx);
        let updates = crate::features::updates::shared_updates(
            services.updates.as_ref(),
            &services.executor,
            cx,
        );
        if let Some(updates) = updates.as_ref() {
            cx.observe(updates, |_, _, cx| cx.notify()).detach();
        }
        let preferences_panel = {
            let panel_updates = updates.clone();
            let preferences = services.preferences.clone();
            let profiles = services.profiles.clone();
            let hosts = services.hosts.clone();
            let vault_keys = services.vault_keys.clone();
            let configuration_directory = services.configuration_directory.clone();
            let configuration_changes = services.configuration_changes.clone();
            let executor = services.executor.clone();
            cx.new(|cx| {
                let services = PreferencesPanelServices {
                    preferences,
                    profiles,
                    vault_keys,
                    configuration_directory,
                    configuration_changes,
                    executor,
                };
                let panel = PreferencesPanel::new(services, window, cx);
                let panel = match panel_updates {
                    Some(updates) => panel.with_updates(updates, cx),
                    None => panel,
                };
                match hosts {
                    Some(hosts) => {
                        let mut panel = panel.with_host_management_service(hosts);
                        panel.watch_adb(cx);
                        panel
                    }
                    None => panel,
                }
            })
        };
        let preferences_event_subscription = cx.subscribe_in(
            &preferences_panel,
            window,
            |root, _panel, event, window, cx| match event {
                PreferencesEvent::ProfilesChanged => {
                    preferences::refresh_profile_directory(root, cx);
                    cx.emit(RootViewEvent::HostDirectoryCommitted);
                }
                PreferencesEvent::SettingsLoaded(settings) => {
                    root.pending_tool_rail_placement_focus = None;
                    root.apply_settings_snapshot(settings.clone(), window, cx);
                }
                PreferencesEvent::SettingsSaved(settings) => {
                    root.apply_settings_snapshot(settings.clone(), window, cx);
                    root.complete_tool_rail_placement_focus(window, cx);
                    root.show_settings_saved(cx);
                    cx.emit(RootViewEvent::PreferencesCommitted);
                }
                PreferencesEvent::SettingsPreview(settings) => {
                    root.apply_settings_snapshot(settings.clone(), window, cx);
                }
                PreferencesEvent::InstallUpdateRequested => {
                    root.request_quit(QuitIntent::Exit, cx);
                }
                PreferencesEvent::CloseRequested => {
                    root.close_preferences_tab(window, cx);
                }
                PreferencesEvent::ReturnToHostEditorRequested => {
                    root.request_close_preferences_tab(window, cx);
                }
                PreferencesEvent::QuitConfirmationRequested => {
                    root.show_preferences_quit_confirmation(window, cx);
                }
                PreferencesEvent::LeaveConfirmationChanged => cx.notify(),
                PreferencesEvent::QuitConfirmed => {
                    root.handle_preferences_quit_result(true, cx);
                }
                PreferencesEvent::QuitCancelled => {
                    root.handle_preferences_quit_result(false, cx);
                }
                PreferencesEvent::QuitDeferred { message } => {
                    root.pending_quit_intent = None;
                    root.status = Some(message.clone().into());
                    cx.notify();
                }
                PreferencesEvent::WorkbenchLayoutPersisted { request_id, layout } => {
                    root.accept_workbench_layout_receipt(*request_id, layout.clone(), cx);
                    cx.emit(RootViewEvent::PreferencesCommitted);
                }
                PreferencesEvent::WorkbenchLayoutSaveFailed { message, .. } => {
                    root.workbench_layout_save_error = Some(message.clone().into());
                    root.pending_quit_intent = None;
                    root.open_preferences_tab(window, cx);
                    cx.notify();
                }
            },
        );
        let file_editor_workspace = services.file_editor.clone().map(|service| {
            let executor = services.executor.clone();
            let target_name_lookup = crate::features::files::FileTargetNameLookup::new(
                services.hosts.clone(),
                services.operations.clone(),
            );
            cx.new(|cx| FileEditorWorkspace::new(service, executor, target_name_lookup, window, cx))
        });
        let commands_view = Self::create_commands_view(&services, window, cx);
        let (
            snippet_editor_visibility_subscription,
            snippet_terminal_fill_subscription,
            snippet_current_command_subscription,
            snippet_host_move_subscription,
        ) = Self::subscribe_commands_view(commands_view.as_ref(), window, cx);
        let connections_panel = services.hosts.clone().map(|hosts| {
            let serial_ports = services.serial_ports.clone();
            let connection_probe = services.connection_probe.clone();
            let profiles = services.profiles.clone();
            let executor = services.executor.clone();
            let recovery = configuration_recovery.clone();
            let configuration_changes = services.configuration_changes.clone();
            cx.new(|cx| {
                let mut panel = crate::features::connections::ConnectionsPanel::new(
                    hosts, executor, recovery, window, cx,
                )
                .with_profiles(profiles, cx)
                ;
                if let Some(service) = services.ssh_config_import.as_ref() {
                    panel.set_ssh_config_import_service(service.clone());
                }
                let panel = match services.known_hosts.clone() {
                    Some(known_hosts) => panel.with_known_hosts(known_hosts),
                    None => panel,
                };
                let panel = match configuration_changes {
                    Some(changes) => panel.with_configuration_changes(changes),
                    None => panel,
                };
                let panel = match serial_ports {
                    Some(service) => panel.with_serial_port_service(service),
                    None => panel,
                };
                let mut panel = match connection_probe {
                    Some(service) => panel.with_connection_probe_service(service),
                    None => panel,
                };
                panel.start_configuration_watch(cx);
                panel
            })
        });
        let host_navigation = services.hosts.clone().map(|hosts| {
            let executor = services.executor.clone();
            let profiles = services.profiles.clone();
            let recovery = configuration_recovery.clone();
            let configuration_changes = services.configuration_changes.clone();
            let reachability = services.host_reachability.clone();
            let serial_ports = services.serial_ports.clone();
            let serial_debug = services.serial_debug.clone();
            let android = hosts.android_devices().cloned();
            cx.new(|cx| {
                let mut navigation =
                    HostNavigation::new(hosts, Some(profiles), executor, recovery, window, cx);
                if let Some(service) = reachability {
                    navigation.watch_reachability(service, cx);
                }
                if let Some(service) = serial_ports {
                    navigation.watch_serial_ports(service, services.notifications.clone(), cx);
                }
                if let Some(service) = android {
                    navigation.watch_android_devices(service, cx);
                }
                if let Some(registry) = serial_debug {
                    navigation.watch_serial_traffic(registry, cx);
                    navigation.watch_phone_traffic(cx);
                }
                match configuration_changes {
                    Some(changes) => navigation.with_configuration_changes(changes),
                    None => navigation,
                }
            })
        });
        let host_navigation_event_subscription = host_navigation.as_ref().map(|navigation| {
            cx.subscribe_in(
                navigation,
                window,
                |root, _navigation, event, window, cx| {
                    connections::handle_host_navigation_event(root, event, window, cx);
                },
            )
        });
        let split_target_picker = cx.new(|cx| {
            split_target_picker::SplitTargetPicker::new(host_navigation.clone(), window, cx)
        });
        let split_target_picker_event_subscription = cx.subscribe_in(
            &split_target_picker,
            window,
            |root, _picker, event, window, cx| {
                root.handle_split_target_picker_event(event.clone(), window, cx);
            },
        );
        let operations_view = services.operations.clone().map(|operations| {
            let executor = services.executor.clone();
            cx.new(|_| crate::features::operations::OperationsView::new(operations, executor))
        });
        let operations_event_subscription = operations_view.as_ref().map(|operations| {
            cx.subscribe_in(
                operations,
                window,
                |root, operations_view, event, window, cx| {
                    let panes_before = root
                        .workspace_runtime
                        .panes()
                        .map(|(pane_id, _)| pane_id.clone())
                        .collect::<Vec<_>>();
                    if let crate::features::operations::OperationsEvent::RootConfirmationChanged =
                        event
                    {
                        let active = operations_view.read(cx).root_confirmation_active();
                        root.sync_operations_root_confirmation(
                            operations_view.clone(), active, window, cx,
                        );
                    } else if let crate::features::operations::OperationsEvent::ContainerExecRequested {
                        target,
                        ..
                    } = event
                    {
                        let target = target.clone();
                        operations::handle_operations_event(root, event, operations_view, window, cx);
                        if let Some((pane_id, _)) =
                            root.workspace_runtime.panes().find(|(pane_id, pane)| {
                                !panes_before.contains(pane_id)
                                    && pane.phase == RuntimePanePhase::RestorePending
                            })
                        {
                            root.container_exec_refresh_targets.insert(
                                pane_id.clone(),
                                ContainerExecRefreshTarget {
                                    operations: operations_view.clone(),
                                    host_id: target.host_id,
                                    runtime: target.runtime,
                                },
                            );
                        }
                    } else {
                        operations::handle_operations_event(root, event, operations_view, window, cx);
                    }
                },
            )
        });
        let context_panel = Some(cx.new(|_| {
            crate::features::context::ContextPanel::new(services.executor.clone())
                .with_sessions(services.sessions.clone())
        }));
        let context_panel_event_subscription = context_panel.as_ref().map(|panel| {
            cx.subscribe_in(panel, window, |root, _panel, event, window, cx| {
                root.handle_context_panel_event(event.clone(), window, cx);
            })
        });
        let logs_view = Self::create_logs_view(&services, window, cx);
        let logs_fill_subscription = Self::subscribe_logs_view(logs_view.as_ref(), window, cx);
        preferences_panel.update(cx, |panel, _| {
            panel.attach_notifications(services.notifications.clone());
            panel.attach_screen_color_sampler(services.screen_color_sampler.clone());
        });
        let quick_open_view = Some(cx.new(|cx| {
            crate::features::quick_open::QuickOpenView::new(services.clone(), window, cx)
        }));
        let quick_open_event_subscription = quick_open_view.as_ref().map(|view| {
            cx.subscribe_in(view, window, |root, _view, event, window, cx| {
                root.handle_quick_open_event(event, window, cx);
            })
        });
        let workspace_orphan_cleanup_panel =
            Some(cx.new(|_| workspace_orphan_cleanup::WorkspaceOrphanCleanupPanel::new()));
        let workspace_orphan_cleanup_subscription =
            workspace_orphan_cleanup_panel.as_ref().map(|panel| {
                cx.subscribe_in(panel, window, |root, _panel, event, _, cx| {
                    root.handle_workspace_orphan_cleanup_event(event.clone(), cx);
                })
            });
        let workspace_tabs_view = cx.new(|_| WorkspaceTabs::new(Vec::new()));
        let workspace_tabs_root = cx.weak_entity();
        workspace_tabs_view.update(cx, |tabs, cx| {
            tabs.set_secondary_window(matches!(window_role, WindowRole::Secondary { .. }));
            tabs.set_host_navigation(host_navigation.clone(), cx);
            let root = workspace_tabs_root.clone();
            tabs.set_close_confirmation_focus_hook(
                Some(std::rc::Rc::new(
                    move |phase, target, request_id, window, tabs_cx| {
                        let _ = root.update(tabs_cx, |root, cx| {
                            root.handle_workspace_tab_close_confirmation_focus(
                                phase,
                                target.clone(),
                                request_id,
                                window,
                                cx,
                            );
                        });
                    },
                )),
                cx,
            );
            let can_disable_panel = preferences_panel.downgrade();
            let disable_panel = preferences_panel.downgrade();
            tabs.set_close_confirmation_preference_hook(
                Some(
                    crate::features::workspace_tabs::WorkspaceTabCloseConfirmationPreferenceHook {
                        can_disable: std::rc::Rc::new(move |app| {
                            can_disable_panel
                                .upgrade()
                                .is_some_and(|panel| panel.read(app).can_edit_settings())
                        }),
                        disable: std::rc::Rc::new(move |app| {
                            if let Some(panel) = disable_panel.upgrade() {
                                panel.update(app, |panel, cx| {
                                    panel.set_confirm_close_tab(false, cx);
                                });
                            }
                        }),
                    },
                ),
                cx,
            );
        });
        let workspace_tabs_create_subscription = cx.subscribe_in(
            &workspace_tabs_view,
            window,
            |root, _tabs, event: &WorkspaceTabsCreateEvent, window, cx| {
                root.handle_workspace_tabs_create_event(event, window, cx);
            },
        );
        let workspace_tabs_subscription = cx.subscribe_in(
            &workspace_tabs_view,
            window,
            |root, _tabs, event, window, cx| {
                let activation_accepted = root.handle_workspace_tab_event(event, window, cx);
                if activation_accepted && let WorkspaceTabEvent::Activate(tab_id) = event {
                    root.activate_workspace_tab(tab_id, window, cx);
                }
            },
        );
        let workspace_tabs_observer_subscription =
            cx.observe_in(&workspace_tabs_view, window, |_root, _tabs, _window, cx| {
                cx.notify()
            });
        let connections_event_subscription = connections_panel.as_ref().map(|panel| {
            cx.subscribe_in(
                panel,
                window,
                |root, _panel, event, window, cx| {
                    if !connections::handle_connections_event(root, event, window, cx) {
                        root.status = Some(
                            crate::locale::text(
                                "This external terminal target cannot be opened yet; its temporary connection was cancelled.",
                            )
                        );
                        cx.notify();
                    }
                },
            )
        });
        let connections_editor_observer = connections_panel.as_ref().map(|panel| {
            cx.observe_in(panel, window, |root, panel, window, cx| {
                let (preflight_changed, catalog_loaded, editor_open, prompt_open) = {
                    let panel = panel.read(cx);
                    (
                        sidebar_containers::sync_preflight(root, panel),
                        panel.catalog_loaded(),
                        panel.editor_open(),
                        panel.root_confirmation_active(),
                    )
                };
                let selection_cleared = catalog_loaded
                    && connections::reconcile_selected_host_with_catalog(root, &panel, cx);
                if preflight_changed || selection_cleared {
                    cx.notify();
                }
                root.sync_connection_editor_modal(editor_open, prompt_open, window, cx);
            })
        });
        let files_pane_subscriptions = files_pane
            .as_ref()
            .map(|pane| Self::subscribe_files_pane_events(pane, window, cx));
        let sftp_panel_subscriptions = sftp_panel
            .as_ref()
            .map(|pane| Self::subscribe_files_pane_events(pane, window, cx));
        let editor_event_subscription = file_editor_workspace.as_ref().map(|editor| {
            cx.subscribe_in(
                editor,
                window,
                |root, editor, event, window, cx| match event {
                    FileEditorWorkspaceEvent::QuitReady => {
                        let _ = window;
                        root.emit_quit_ready(cx);
                    }
                    FileEditorWorkspaceEvent::QuitCancelled => {
                        root.pending_quit_intent = None;
                        root.quit_preparation_failure = None;
                        root.cancel_secondary_close(cx);
                        let projection = editor.read(cx).workspace_projection();
                        root.push_editor_workspace_projection(projection, window, cx);
                    }
                    FileEditorWorkspaceEvent::WorkspaceProjectionChanged => {
                        let projection = editor.read(cx).workspace_projection();
                        root.push_editor_workspace_projection(projection, window, cx);
                    }
                    FileEditorWorkspaceEvent::WorkspaceGroupClosePrepared { operation_id } => {
                        root.handle_workspace_file_group_prepared(operation_id.clone(), window, cx);
                    }
                    FileEditorWorkspaceEvent::WorkspaceGroupCloseResolved {
                        operation_id,
                        closed,
                    } => {
                        root.handle_workspace_file_group_close_result(
                            operation_id.clone(),
                            *closed,
                            window,
                            cx,
                        );
                    }
                    FileEditorWorkspaceEvent::WorkspaceTabCloseResolved {
                        operation_id,
                        endpoint,
                        closed,
                    } => root.handle_workspace_file_close_result(
                        operation_id.clone(),
                        endpoint.clone(),
                        *closed,
                        window,
                        cx,
                    ),
                },
            )
        });
        let editor_confirmation_observer = file_editor_workspace.as_ref().map(|editor| {
            cx.observe_in(editor, window, |root, editor, window, cx| {
                let active = editor.read(cx).root_confirmation_active();
                root.sync_editor_root_confirmation(editor.clone(), active, window, cx);
            })
        });
        let terminal_activation_subscription =
            cx.observe_window_activation(window, |root, window, cx| {
                root.content_window_active = window.is_window_active();
                if cfg!(test) {
                    if window.is_window_active() {
                        root.acceptance_activation_events =
                            root.acceptance_activation_events.saturating_add(1);
                    } else {
                        root.acceptance_deactivation_events =
                            root.acceptance_deactivation_events.saturating_add(1);
                    }
                }
                root.sync_content_visibility(cx);
                if !window.is_window_active() {
                    root.clear_keybinding_chord();
                    root.cancel_workbench_drag(window, cx);
                }
                root.sync_tool_projection_before_first_draw(window, cx);
                root.cancel_unfocused_pane_compositions(window, cx);
                cx.notify();
            });
        let window_bounds_subscription = cx.observe_window_bounds(window, |root, window, cx| {
            root.reconcile_snippets_host(window, cx);
        });
        let root_entity = cx.entity();
        window.on_window_should_close(cx, move |window, cx| {
            root_entity.update(cx, |root, cx| {
                root.cancel_workbench_drag(window, cx);
                root.handle_window_close_request(window, cx);
            });
            false
        });
        let initial_color_scheme = TerminalColorScheme::Dustterm;
        let initial_workspace_sessions = match window_role {
            WindowRole::Primary => services.workspace_sessions.clone(),
            WindowRole::Secondary { .. } => None,
        };
        let workspace_load_pending = initial_workspace_sessions.is_some();
        let workspace_executor = services.executor.clone();
        let workspace_preferences = services.preferences.clone();
        cx.spawn(async move |this, cx| {
            let Some(workspace_sessions) = initial_workspace_sessions else {
                return;
            };
            let workspace_result = workspace_executor
                .run(move |cancellation| async move {
                    let load = workspace_sessions.load(cancellation).await?;
                    // Unreadable settings must not lose the tabs.
                    let restore_tabs = workspace_preferences
                        .load_settings()
                        .await
                        .map_or(true, |loaded| loaded.settings.startup.restore_tabs);
                    Ok((load, restore_tabs))
                })
                .await;
            let _ = this.update(cx, |root, cx| {
                match workspace_result {
                    Ok((load, restore_tabs)) => {
                        let initial_install = root.workspace_load_pending;
                        root.install_workspace_load(load, restore_tabs, cx);
                        root.workspace_load_pending = false;
                        root.request_startup_workspace_focus(initial_install, cx);
                    }
                    Err(error) => {
                        root.workspace_session_state = None;
                        root.workspace_session_error =
                            Some(crate::locale::static_text(error.public_message()).to_owned().into());
                        root.workspace_load_pending = false;
                    }
                }
                cx.notify();
            });
        })
        .detach();
        let workspace_broadcast = Self::init_workspace_broadcast(window, cx);
        let (initial_controller, memory_error) = match window_role {
            WindowRole::Primary => (None, None),
            WindowRole::Secondary { .. } => match WorkspaceController::from_memory() {
                Ok(controller) => (Some(controller), None),
                Err(error) => (
                    None,
                    Some(SharedString::from(crate::locale::static_text(error.public_message()).to_owned())),
                ),
            },
        };
        let mut root = Self {
            window_handle: window.window_handle(),
            window_role,
            window_coordinator: None,
            window_transfer_preparing: None,
            pending_window_transfer: None,
            secondary_close: None,
            services,
            tray_owner_installed: false,
            pending_terminal_creations: Vec::new(),
            status: memory_error,
            status_toast_revision: 0,
            status_toast_observed: None,
            configuration_recovery,
            settings_snapshot: None,
            window_appearance: initial_appearance,
            session_commands: session_queue::SessionCommandQueues::default(),
            terminal_wheels: terminal_wheel::TerminalWheelState::default(),
            quick_select: None,
            copy_mode: None,
            serial_toolbars: HashMap::new(),
            serial_reconnects: Default::default(),
            clear_terminal_shortcut: None,
            terminal_filters: Default::default(),
            typed_sessions: Default::default(),
            key_vault_unlocked: None,
            key_vault_busy: false,
            serial_controls: Default::default(),
            updates,
            serial_requests: Default::default(),
            keyword_triggers: keyword_triggers::KeywordTriggerRuntime::default(),
            pending_ssh_drop: None,
            host_key_generation: 0,
            session_watch_cancellations: HashMap::new(),
            pane_input_handlers: HashMap::new(),
            terminal_view_bindings: HashMap::new(),
            pane_input_binding_requests: HashMap::new(),
            pane_input_binding_failures: HashSet::new(),
            pane_input_binding_request_generation: 0,
            pending_pane_focus_intent: None,
            pane_focus_intent_generation: 0,
            pending_tool_rail_placement_focus: None,
            tool_rail_rendered_compact: (false, None),
            broadcast_session_ids: None,
            broadcast_generation: 0,
            pending_broadcast_generation: None,
            workspace_broadcast,
            pending_key_commits: VecDeque::new(),
            key_commit_generation: 0,
            keybinding_runtime: {
                let mut runtime = keybindings::RootKeybindingRuntime::default();
                let defaults = crate::keybindings::merge_runtime_default_keybindings(
                    &[],
                    crate::keybindings::KeybindingPlatform::current(),
                );
                runtime.update(&defaults);
                runtime
            },
            keybinding_focus: keybinding_focus::KeybindingFocusTracker::default(),
            terminal_command_suggestions: command_suggestions::TerminalCommandSuggestionBridge::new(
            ),
            pending_suggestion_snapshot: None,
            terminal_command_contexts: HashMap::new(),
            command_line_projection: command_line_projection::CommandLineProjection::default(),
            suggestion_menu: None,
            suggestion_menu_binding: None,
            _suggestion_menu_subscription: None,
            focus_handle,
            compact_drawer_focus_handle,
            compact_drawer_return_focus: None,
            compact_host_drawer_open: false,
            compact_tool_drawer_open: false,
            preferences_tab_id: TabId::new(),
            preferences_tab_open: false,
            preferences_tab_generation: 0,
            preferences_close_after_batch: None,
            preferences_return_to_sftp_workbench: false,
            connections_modal_focus_handle,
            connections_modal_open: false,
            connections_modal_suspended_for_preferences: false,
            connection_prompt_modal_open: false,
            connections_modal_return_focus: None,
            connections_modal_generation: 0,
            group_rename_return_surface: None,
            root_confirmation_owner: None,
            root_confirmation_operations_view: None,
            root_confirmation_file_pane: None,
            root_confirmation_editor: None,
            root_confirmation_return_focus: None,
            root_confirmation_generation: 0,
            snippet_editor_modal_focus_handle,
            snippet_editor_modal_open: false,
            snippet_editor_modal_return_focus: None,
            snippet_editor_modal_generation: 0,
            reported_focus_session: None,
            _focus_in_subscription: focus_in_subscription,
            _focus_out_subscription: focus_out_subscription,
            _floating_drag_focus_lost_subscription: floating_drag_focus_lost_subscription,
            center_panel: CenterPanel::Terminal,
            theme_mode: initial_theme_mode,
            zoomed_metrics: Default::default(),
            text_zoom_save: None,
            terminal_metrics: TerminalMetrics::from_settings(
                &TerminalSettings::default(),
                &window.text_system().all_font_names(),
            ),
            terminal_scrollback: usize::try_from(TerminalSettings::default().scrollback)
                .unwrap_or(5_000),
            files_pane,
            sftp_panel,
            preferred_files_view_mode: crate::features::files::FilesViewMode::default(),
            preferences_panel,
            file_editor_workspace,
            _editor_confirmation_observer: editor_confirmation_observer,
            commands_view,
            _snippet_editor_visibility_subscription: snippet_editor_visibility_subscription,
            _snippet_terminal_fill_subscription: snippet_terminal_fill_subscription,
            _snippet_current_command_subscription: snippet_current_command_subscription,
            _snippet_host_move_subscription: snippet_host_move_subscription,
            connections_panel,
            operations_view,
            _operations_event_subscription: operations_event_subscription,
            container_exec_refresh_targets: HashMap::new(),
            right_dock_collapsed: false,
            terminal_tools_runtime: terminal_tools_runtime::TerminalToolsRuntime::default(),
            command_block_runtime: command_blocks::CommandBlockRuntime::default(),
            failed_session_resizes: HashMap::new(),
            selected_host_id: None,
            _files_pane_subscriptions: files_pane_subscriptions,
            _sftp_panel_subscriptions: sftp_panel_subscriptions,
            _editor_event_subscription: editor_event_subscription,
            _preferences_event_subscription: preferences_event_subscription,
            _connections_event_subscription: connections_event_subscription,
            _connections_editor_observer: connections_editor_observer,
            host_navigation,
            _host_navigation_event_subscription: host_navigation_event_subscription,
            split_target_picker,
            split_target_picker_generation: 0,
            split_open_batch: None,
            split_batch_abort_status: None,
            _split_target_picker_event_subscription: split_target_picker_event_subscription,
            quick_open_view,
            quick_open_modal_open: false,
            quick_open_return_focus: None,
            _quick_open_event_subscription: quick_open_event_subscription,
            workspace_session_state: None,
            workspace_session_error: None,
            workspace_persistence_error: None,
            workspace_persistence_notice_dismissed: false,
            workspace_persistence_readback_in_flight: false,
            workspace_controller: initial_controller,
            workspace_runtime: WorkspaceRuntime::default(),
            workspace_files: workspace_files::WorkspaceFileRuntime::default(),
            editor_navigation_sync_pending: false,
            files_workspace_selection: workspace_files::FilesWorkspaceSelection::default(),
            sftp_workbench_tab_id: TabId::new(),
            sftp_workbench_tab_open: false,
            sftp_workbench_close_after_batch: None,
            surface_navigation_generation: 0,
            pending_sidebar_container: None,
            pending_sftp_navigation: None,
            latest_sftp_request_id: None,
            pending_sftp_transfer_navigation: None,
            pending_sftp_host_creation: None,
            pending_file_sftp_selections: VecDeque::new(),
            active_file_sftp_selection: None,
            workspace_orphan_cleanup_panel,
            _workspace_orphan_cleanup_subscription: workspace_orphan_cleanup_subscription,
            workspace_tabs_view,
            _workspace_tabs_subscription: workspace_tabs_subscription,
            _workspace_tabs_create_subscription: workspace_tabs_create_subscription,
            _workspace_tabs_observer_subscription: workspace_tabs_observer_subscription,
            workbench_motion,
            workbench_sidebar_resizable_state,
            _workbench_sidebar_resize_subscription: workbench_sidebar_resize_subscription,
            workbench_sidebar_restore_width: None,
            workbench_dock_restore_width: None,
            workbench_sidebar_restore_pending: false,
            workbench_dock_restore_pending: false,
            workbench_layout_restore_generation: 0,
            workbench_layout_intent: None,
            workbench_layout_save_error: None,
            workbench_top_restore_height: None,
            workbench_top_restore_pending: false,
            workbench_bottom_restore_height: None,
            workbench_bottom_restore_pending: false,
            host_sidebar_collapsed: false,
            secondary_workbench_layout_customized: false,
            workbench_dock_resizable_state,
            workbench_left_tool_resizable_state,
            workbench_top_resizable_state,
            workbench_bottom_resizable_state,
            tool_rail_state: workbench::ToolRailPanelState::default(),
            create_host_menu_open: false,
            suppress_next_create_host_click: false,
            create_host_menu: None,
            active_toolbar_drag: None,
            context_panel,
            _context_panel_event_subscription: context_panel_event_subscription,
            logs_view,
            _logs_fill_subscription: logs_fill_subscription,
            export_in_flight: HashSet::new(),
            projected_logs_target_for_test: None,
            tool_rail_operations_views: BTreeMap::new(),
            _tool_rail_operations_subscriptions: BTreeMap::new(),
            runtime_tmux_attachments: HashMap::new(),
            tab_tool_contents_tab_id: None,
            retained_tab_tool_contents: HashMap::new(),
            session_reconnect: session_reconnect::SessionReconnectController::default(),
            workspace_renders: HashMap::new(),
            content_host,
            tool_instances,
            tab_close_deadlines: BTreeMap::new(),
            active_content_scope: None,
            content_window_active: window.is_window_active(),
            acceptance_activation_events: 0,
            acceptance_deactivation_events: 0,
            content_failures: BTreeMap::new(),
            workspace_render_subscriptions: HashMap::new(),
            workspace_tools: HashMap::new(),
            workspace_tool_subscriptions: HashMap::new(),
            terminal_link_discovery_caches: HashMap::new(),
            workspace_restore_generations: HashMap::new(),
            workspace_restore_cancellations: HashMap::new(),
            workspace_resource_operations: HashMap::new(),
            pending_close_tab_confirmation_focus: None,
            pending_close_batch_confirmation_focus: None,
            pending_close_batch_focus: None,
            transfer_close_guard_generation: 0,
            pending_transfer_close_guard: None,
            workspace_load_pending,
            pending_quit_intent: None,
            quit_preparation_failure: None,
            quit_ready_emitted: false,
            quit_ready_intent: None,
            host_lifecycle: RootHostLifecycle::Running,
            host_shutdown_requested: false,
            host_shutdown_view_shown: false,
            host_failure_message: None,
            application_task_snapshot: dustterm_application::executor::ApplicationTaskSnapshot {
                accepting: true,
                active_tasks: 0,
            },
            failed_quit_intent: None,
            terminal_color_scheme: initial_color_scheme,
            cursor_blink_enabled: TerminalSettings::default().cursor_blink,
            cursor_blink_phase_visible: true,
            host_signal_task: None,
            visual_bells: HashMap::new(),
            visual_bell_generation: 0,
            cursor_blink_task: None,
            pending_palette_update: None,
            palette_update_running: false,
            palette_update_generation: 0,
            _appearance_subscription: appearance_subscription,
            _terminal_activation_subscription: terminal_activation_subscription,
            _window_bounds_subscription: window_bounds_subscription,
        };
        root.refresh_context_panel_projection(cx);
        root.refresh_workspace_orphan_cleanup(cx);
        root.observe_application_executor(cx);
        root.start_cursor_blink_clock(window, cx);
        root.watch_lost_serial_ports(window, cx);
        root.answer_master_password_questions(window, cx);
        root.watch_key_vault(cx);
        root.start_host_signal_listener(window, cx);
        if matches!(window_role, WindowRole::Secondary { .. }) {
            if let Some(settings) = initial_settings {
                root.apply_settings_snapshot(settings, window, cx);
            }
            root.refresh_workspace_views(cx);
        }
        root
    }

    pub fn window_role(&self) -> WindowRole {
        self.window_role
    }

    pub fn window_theme_mode(&self) -> ThemeMode {
        self.theme_mode
    }

    pub fn window_settings_snapshot(&self) -> Option<SettingsSnapshot> {
        let mut snapshot = self.settings_snapshot.clone()?;
        snapshot.workbench_layout = self.current_workbench_layout_intent();
        Some(snapshot)
    }

    pub fn set_window_coordinator(
        &mut self,
        coordinator: std::rc::Rc<std::cell::RefCell<WindowCoordinator>>,
    ) {
        self.window_coordinator = Some(coordinator);
    }

    fn observe_application_executor(&mut self, cx: &mut Context<Self>) {
        let mut updates = self.services.executor.subscribe_state();
        let initial = *updates.borrow();
        self.apply_application_task_snapshot(initial, cx);
        cx.spawn(async move |this, cx| {
            loop {
                if updates.changed().await.is_err() {
                    return;
                }
                let snapshot = *updates.borrow();
                if this
                    .update(cx, |root, cx| {
                        root.apply_application_task_snapshot(snapshot, cx)
                    })
                    .is_err()
                {
                    return;
                }
            }
        })
        .detach();
    }

    fn apply_application_task_snapshot(
        &mut self,
        snapshot: dustterm_application::executor::ApplicationTaskSnapshot,
        cx: &mut Context<Self>,
    ) {
        self.application_task_snapshot = snapshot;
        if !snapshot.accepting {
            self.host_shutdown_requested = true;
            if self.host_lifecycle == RootHostLifecycle::Running {
                self.host_lifecycle = RootHostLifecycle::Stopping;
            }
        }
        cx.notify();
    }

    pub fn set_tray_owner_installed(&mut self, installed: bool, _cx: &mut Context<Self>) {
        self.tray_owner_installed = installed;
    }

    pub fn report_host_status(
        &mut self,
        safe_message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.status = Some(safe_message.into());
        cx.notify();
    }

    fn queue_terminal_palette_update(&mut self, cx: &mut Context<Self>) {
        self.palette_update_generation = self.palette_update_generation.wrapping_add(1).max(1);
        self.pending_palette_update = Some((
            self.current_terminal_palette(),
            self.terminal_scrollback,
            self.palette_update_generation,
        ));
        if self.palette_update_running {
            return;
        }
        self.palette_update_running = true;

        let sessions = self.services.sessions.clone();
        let executor = self.services.executor.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let (palette, scrollback, generation) = match this.update(cx, |root, _| {
                    let Some(configuration) = root.pending_palette_update.take() else {
                        root.palette_update_running = false;
                        return None;
                    };
                    Some(configuration)
                }) {
                    Ok(Some(palette)) => palette,
                    Ok(None) | Err(_) => return,
                };

                let sessions_for_task = sessions.clone();
                let result = executor
                    .run(move |cancellation| async move {
                        let sessions = sessions_for_task.list(SessionFilter::default()).await?;
                        let mut updated_sessions = Vec::new();
                        let mut failures = Vec::new();
                        for session in sessions {
                            if cancellation.is_cancelled() {
                                return Err(AppError::cancelled("Updating the terminal colors was cancelled"));
                            }
                            let session_id = session.session_id;
                            if let Err(error) = sessions_for_task
                                .set_palette(session_id.clone(), palette)
                                .await
                            {
                                failures.push(crate::locale::static_text(error.public_message()).to_owned());
                                continue;
                            }
                            updated_sessions.push(session_id.clone());
                            if let Err(error) = sessions_for_task
                                .set_scrollback_limit(session_id, scrollback)
                                .await
                            {
                                failures.push(crate::locale::static_text(error.public_message()).to_owned());
                            }
                        }
                        Ok((updated_sessions, failures))
                    })
                    .await;

                let (updated_sessions, status) = match result {
                    Ok((updated_sessions, failures)) if failures.is_empty() => {
                        (updated_sessions, None)
                    }
                    Ok((updated_sessions, failures)) => (
                        updated_sessions,
                        Some(format!("Some terminals could not apply the new colors: {}", failures[0])),
                    ),
                    Err(error) => (Vec::new(), Some(crate::locale::static_text(error.public_message()).to_owned())),
                };
                let _ = this.update(cx, |root, cx| {
                    if root.palette_update_generation != generation {
                        return;
                    }
                    for session_id in updated_sessions {
                        root.refresh_open_terminal_search_for_view_revision(&session_id, cx);
                    }
                    if let Some(status) = status {
                        root.status = Some(status.into());
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn current_terminal_palette(&self) -> TerminalPalette {
        if let Some(settings) = self.settings_snapshot.as_ref() {
            terminal_palette_for_settings(
                self.window_appearance,
                self.theme_mode,
                &settings.terminal,
            )
        } else {
            terminal_palette_for_mode(
                self.window_appearance,
                self.theme_mode,
                self.terminal_color_scheme,
            )
        }
    }

    fn apply_settings_snapshot(
        &mut self,
        settings: SettingsSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(navigation) = self.host_navigation.as_ref() {
            navigation.update(cx, |navigation, cx| {
                navigation.set_serial_port_settings(&settings.serial_ports, cx);
                navigation.set_android_settings(&settings.android, cx);
                navigation.set_open_tab_icon(&settings.terminal.open_tab_icon, cx);
                navigation.set_host_list_order(&settings.host_list.order, cx);
            });
        }
        if let Some(keys) = self.services.vault_keys.as_ref() {
            keys.set_lock_settings(settings.vault);
        }
        if let Some(updates) = self.updates.as_ref() {
            let automatic = settings.updates.check_automatically;
            updates.update(cx, |updates, _| updates.set_automatic(automatic));
        }
        if preferences::workbench_layout_only_update(self.settings_snapshot.as_ref(), &settings) {
            let layout = settings.workbench_layout.clone();
            let restore_layout = workbench::should_restore_workbench_layout_for_window(
                self.window_role,
                self.settings_snapshot
                    .as_ref()
                    .map(|settings| &settings.workbench_layout),
                &layout,
                self.workbench_layout_intent.is_some(),
                self.secondary_workbench_layout_customized,
            );
            self.settings_snapshot = Some(settings);
            if restore_layout {
                self.restore_workbench_layout(&layout, cx);
            }
            self.reconcile_snippets_host(window, cx);
            cx.notify();
            return;
        }
        if preferences::appearance_only_update(self.settings_snapshot.as_ref(), &settings) {
            preferences::apply_snapshot(self, settings, window, cx);
            self.refresh_tool_rail_panel_theme(cx);
            return;
        }
        if preferences::terminal_interaction_only_update(self.settings_snapshot.as_ref(), &settings)
        {
            let show_tab_numbers = settings.terminal.show_tab_numbers;
            let confirm_terminal_close = settings.terminal.confirm_close_tab;
            self.settings_snapshot = Some(settings);
            self.workspace_tabs_view.update(cx, |tabs, cx| {
                tabs.set_show_tab_numbers(show_tab_numbers, cx);
                tabs.set_confirm_terminal_close(confirm_terminal_close, cx);
            });
            cx.notify();
            return;
        }
        let layout = settings.workbench_layout.clone();
        let restore_layout = workbench::should_restore_workbench_layout_for_window(
            self.window_role,
            self.settings_snapshot
                .as_ref()
                .map(|settings| &settings.workbench_layout),
            &layout,
            self.workbench_layout_intent.is_some(),
            self.secondary_workbench_layout_customized,
        );
        let show_tab_numbers = settings.terminal.show_tab_numbers;
        let confirm_terminal_close = settings.terminal.confirm_close_tab;
        let suggestion_settings = settings.terminal.inline_suggestion.clone();
        let runtime_keybindings = crate::keybindings::merge_runtime_default_keybindings(
            &settings.keybindings,
            crate::keybindings::KeybindingPlatform::current(),
        );
        self.keybinding_runtime.update(&runtime_keybindings);
        self.clear_terminal_shortcut = crate::keybindings::effective_action_shortcut(
            &settings.keybindings,
            crate::keybindings::KeybindingAction::TerminalClearScrollback,
            crate::keybindings::KeybindingPlatform::current(),
        );
        if let Some(commands) = self.services.commands.as_ref() {
            commands.update_suggestion_settings(&suggestion_settings);
        }
        self.terminal_command_suggestions
            .set_settings(Some(suggestion_settings));
        preferences::apply_snapshot(self, settings, window, cx);
        self.refresh_active_suggestion_context(cx);
        self.workspace_tabs_view.update(cx, |tabs, cx| {
            tabs.set_show_tab_numbers(show_tab_numbers, cx);
            tabs.set_confirm_terminal_close(confirm_terminal_close, cx);
        });
        if restore_layout {
            self.restore_workbench_layout(&layout, cx);
        }
        self.remap_tool_rail_settings(window, cx);
        self.refresh_tool_rail_panel_theme(cx);
        self.refresh_context_panel_projection(cx);
        let command_block_rail_visible = preferences::interaction_policy(self)
            .is_some_and(|policy| policy.command_block_rail_visible(true));
        let tools = self.workspace_tools.values().cloned().collect::<Vec<_>>();
        for tools in tools {
            tools.update(cx, |tools, cx| {
                tools.set_command_block_rail_visible(command_block_rail_visible, cx);
            });
        }
    }

    fn refresh_terminal_keyword_rules(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        preferences::refresh_keyword_rules(self, window, cx);
    }

    pub(super) fn begin_broadcast_start(&mut self) -> u64 {
        let (generation, dropped) = self.session_commands.begin_broadcast_start();
        self.broadcast_generation = generation;
        self.pending_broadcast_generation = Some(generation);
        self.broadcast_session_ids = None;
        if dropped.broadcast_events > 0 {
            self.status = Some(crate::locale::text(format!(
                "Cancelled {} queued inputs from the previous broadcast.",
                dropped.broadcast_events
            )));
        }
        generation
    }

    pub(super) fn broadcast_start_is_current(&self, generation: u64) -> bool {
        self.broadcast_generation == generation
            && self.pending_broadcast_generation == Some(generation)
            && self.session_commands.broadcast_start_is_current(generation)
    }

    pub(super) fn activate_broadcast(
        &mut self,
        generation: u64,
        targets: Vec<UiSessionBinding>,
    ) -> bool {
        if !self.broadcast_start_is_current(generation) || targets.is_empty() {
            return false;
        }
        if !self
            .session_commands
            .activate_broadcast(generation, targets.clone())
        {
            return false;
        }
        self.pending_broadcast_generation = None;
        self.broadcast_session_ids = Some(targets);
        true
    }

    fn stop_broadcast(&mut self) -> session_queue::QueueDropSummary {
        self.broadcast_generation = self.broadcast_generation.wrapping_add(1).max(1);
        self.pending_broadcast_generation = None;
        self.broadcast_session_ids = None;
        let dropped = self.session_commands.stop_broadcast();
        self.on_root_broadcast_stopped();
        dropped
    }

    fn snapshot_for_session(&self, session_id: &SessionId) -> Option<&RenderSnapshot> {
        self.workspace_runtime
            .pane_for_session(session_id)
            .and_then(|pane_id| self.workspace_runtime.pane(pane_id))
            .and_then(|pane| pane.snapshot.as_ref())
    }

    pub fn open_file_endpoint(
        &mut self,
        endpoint: FileEndpoint,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_file_endpoint_with_lease(endpoint, None, window, cx);
    }

    pub(super) fn set_host_sidebar_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.host_sidebar_collapsed == collapsed {
            return;
        }
        let was_collapsed = self.host_sidebar_collapsed;
        if !was_collapsed {
            let sidebar_width = self
                .workbench_sidebar_resizable_state
                .read(cx)
                .sizes()
                .first()
                .copied();
            self.workbench_sidebar_restore_width = sidebar_width;
        }
        if !self.right_dock_collapsed && !self.workbench_dock_restore_pending {
            let dock_width = self
                .workbench_dock_resizable_state
                .read(cx)
                .sizes()
                .get(1)
                .copied();
            self.workbench_dock_restore_width = dock_width;
        }

        self.host_sidebar_collapsed = collapsed;
        self.workbench_sidebar_restore_pending =
            !self.host_sidebar_collapsed && self.workbench_sidebar_restore_width.is_some();
        self.workbench_dock_restore_pending = self.workbench_dock_restore_width.is_some();
        self.workbench_layout_restore_generation =
            self.workbench_layout_restore_generation.wrapping_add(1);
        if self.window_role == WindowRole::Primary {
            let mut layout = self.current_workbench_layout_intent();
            layout.host_sidebar_collapsed = self.host_sidebar_collapsed;
            self.request_workbench_layout_intent(layout, cx);
        } else {
            self.secondary_workbench_layout_customized = true;
        }
        cx.notify();
    }

    pub(super) fn cancel_visible_transfer_preparation(&mut self, cx: &mut Context<Self>) {
        if self.center_panel != CenterPanel::Files {
            return;
        }
        let pane = match &self.files_workspace_selection {
            workspace_files::FilesWorkspaceSelection::Workbench => self.files_pane.clone(),
            workspace_files::FilesWorkspaceSelection::TransferTab(tab_id) => {
                self.workspace_files.files_pane(tab_id)
            }
        };
        if let Some(pane) = pane {
            pane.update(cx, |pane, cx| pane.cancel_transfer_preparation(cx));
        }
    }

    fn set_center_panel(
        &mut self,
        panel: CenterPanel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.group_rename_return_surface = None;
        if panel == CenterPanel::Preferences {
            self.open_preferences_tab(window, cx);
            return;
        }
        if self.connections_modal_is_active() {
            return;
        }
        if panel == CenterPanel::Commands {
            self.release_snippets_tool_rail(window, cx);
        }
        if panel != CenterPanel::Files {
            self.cancel_visible_transfer_preparation(cx);
        }
        self.cancel_file_sftp_selections(cx);
        self.surface_navigation_generation = self.surface_navigation_generation.wrapping_add(1);
        if panel == CenterPanel::Files
            && self.files_workspace_selection == workspace_files::FilesWorkspaceSelection::Workbench
        {
            self.sftp_workbench_tab_open = true;
        }
        if panel != CenterPanel::Terminal || self.center_panel != panel {
            self.clear_pending_pane_focus();
        }
        if self.center_panel != panel {
            self.clear_keybinding_chord();
            self.pending_key_commits.clear();
            self.set_reported_focus_session(None, cx);
        }
        self.center_panel = panel;
        self.refresh_commands_session(cx);
        self.refresh_workspace_views(cx);
        if panel == CenterPanel::Terminal {
            if let Some(tab_id) = self
                .workspace_controller
                .as_ref()
                .and_then(|controller| controller.snapshot().active_tab_id.clone())
            {
                let pane_id = self.workspace_controller.as_ref().and_then(|controller| {
                    let snapshot = controller.snapshot();
                    let active = snapshot
                        .terminal_tabs
                        .iter()
                        .find(|tab| tab.id() == &tab_id)?;
                    let layout = active.terminal_layout()?;
                    snapshot
                        .focused_pane_id
                        .as_ref()
                        .filter(|pane_id| layout.contains_pane(pane_id))
                        .cloned()
                        .or_else(|| layout.pane_ids().into_iter().next())
                });
                if let Some(pane_id) = pane_id {
                    self.request_workspace_pane_focus(tab_id.clone(), pane_id.clone(), window, cx);
                    self.request_workspace_pane_snapshot(tab_id, pane_id, cx);
                } else {
                    self.clear_pending_pane_focus();
                    self.set_reported_focus_session(None, cx);
                }
            } else {
                self.clear_pending_pane_focus();
                self.set_reported_focus_session(None, cx);
                window.focus(&self.focus_handle, cx);
            }
        }
        if panel == CenterPanel::Terminal {
            self.request_visible_workspace_snapshots(cx);
        }
        self.refresh_active_suggestion_context(cx);
        self.cancel_unfocused_pane_compositions(window, cx);
        cx.notify();
    }

    pub(super) fn preferences_tab_is_selected(&self) -> bool {
        self.preferences_tab_open && self.center_panel == CenterPanel::Preferences
    }

    pub(super) fn connections_modal_is_active(&self) -> bool {
        self.connections_modal_open && !self.connections_modal_suspended_for_preferences
    }

    pub(super) fn shared_sftp_workbench_is_selected(&self) -> bool {
        self.sftp_workbench_tab_open
            && self.center_panel == CenterPanel::Files
            && self.files_workspace_selection == workspace_files::FilesWorkspaceSelection::Workbench
    }

    fn close_compact_drawer_for_center_navigation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.compact_host_drawer_open && !self.compact_tool_drawer_open {
            return;
        }
        let focus_workspace = self
            .compact_drawer_focus_handle
            .contains_focused(window, cx)
            && !self.tool_panel_overlay_focus_is_blocked(window, cx);
        self.compact_host_drawer_open = false;
        self.compact_tool_drawer_open = false;
        self.compact_drawer_return_focus = None;
        if focus_workspace {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    pub(super) fn open_shared_sftp_workbench(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.files_pane.is_none() {
            self.status = Some(crate::locale::text(
                "File services are unavailable, so the SFTP workbench cannot be opened.",
            ));
            cx.notify();
            return false;
        }
        if self.connections_modal_is_active() {
            return false;
        }
        self.sftp_workbench_close_after_batch = None;
        if self.files_workspace_selection != workspace_files::FilesWorkspaceSelection::Workbench {
            self.cancel_visible_transfer_preparation(cx);
        }
        self.files_workspace_selection = workspace_files::FilesWorkspaceSelection::Workbench;
        self.sftp_workbench_tab_open = true;
        self.clear_pending_pane_focus();
        self.set_reported_focus_session(None, cx);
        self.set_center_panel(CenterPanel::Files, window, cx);
        if self.compact_host_drawer_open || self.compact_tool_drawer_open {
            if self.tool_rail_rendered_compact.0 && self.tool_rail_rendered_compact.1.is_some() {
                let active_tab_id = self
                    .workspace_controller
                    .as_ref()
                    .and_then(|controller| controller.snapshot().active_tab_id.clone());
                self.tool_rail_state
                    .hide_compact_drawer_for_tab(active_tab_id.as_ref());
            }
            self.close_compact_drawer_for_center_navigation(window, cx);
        }
        true
    }

    pub(super) fn visible_workspace_tab_id(&self) -> Option<TabId> {
        if self.preferences_tab_is_selected() {
            return Some(self.preferences_tab_id.clone());
        }
        if self.shared_sftp_workbench_is_selected() {
            return Some(self.sftp_workbench_tab_id.clone());
        }
        self.workspace_controller
            .as_ref()?
            .snapshot()
            .active_tab_id
            .clone()
    }

    fn open_preferences(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.open_preferences_tab(window, cx);
    }

    pub fn macos_menu_keybindings(&self) -> (Option<String>, Option<String>) {
        (
            self.keybinding_runtime
                .single_stroke_binding(crate::keybindings::KeybindingAction::SettingsOpen),
            self.keybinding_runtime
                .single_stroke_binding(crate::keybindings::KeybindingAction::ApplicationQuit),
        )
    }

    pub fn open_preferences_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connections_modal_is_active() {
            return;
        }
        self.preferences_close_after_batch = None;
        if self.center_panel != CenterPanel::Preferences {
            self.preferences_return_to_sftp_workbench = self.shared_sftp_workbench_is_selected();
        }
        let was_open = self.preferences_tab_open;
        if !was_open {
            self.preferences_panel
                .update(cx, |panel, cx| panel.begin_modal_session(window, cx));
        }
        self.cancel_visible_transfer_preparation(cx);
        self.cancel_file_sftp_selections(cx);
        self.surface_navigation_generation = self.surface_navigation_generation.wrapping_add(1);
        self.clear_pending_pane_focus();
        self.clear_keybinding_chord();
        self.pending_key_commits.clear();
        self.set_reported_focus_session(None, cx);
        self.preferences_tab_open = true;
        self.preferences_tab_generation = self.preferences_tab_generation.wrapping_add(1);
        self.center_panel = CenterPanel::Preferences;
        self.refresh_commands_session(cx);
        self.refresh_workspace_views(cx);
        self.refresh_active_suggestion_context(cx);
        self.cancel_unfocused_pane_compositions(window, cx);
        if self.compact_host_drawer_open || self.compact_tool_drawer_open {
            if self.tool_rail_rendered_compact.0 && self.tool_rail_rendered_compact.1.is_some() {
                let active_tab_id = self
                    .workspace_controller
                    .as_ref()
                    .and_then(|controller| controller.snapshot().active_tab_id.clone());
                self.tool_rail_state
                    .hide_compact_drawer_for_tab(active_tab_id.as_ref());
            }
            self.close_compact_drawer_for_center_navigation(window, cx);
        }
        cx.notify();

        let generation = self.preferences_tab_generation;
        let root_entity = cx.entity();
        let preferences_panel = self.preferences_panel.clone();
        window.on_next_frame(move |window, app| {
            root_entity.update(app, |root, cx| {
                if !root.preferences_tab_is_selected()
                    || root.preferences_tab_generation != generation
                    || window.has_active_prompt()
                {
                    return;
                }
                preferences_panel.update(cx, |panel, cx| {
                    panel.focus_initial_control(window, cx);
                });
            });
        });
    }

    pub(super) fn request_close_preferences_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.preferences_tab_open {
            return;
        }
        self.preferences_panel
            .update(cx, |panel, cx| panel.request_close(cx));
        if self.preferences_tab_open
            && !self.preferences_tab_is_selected()
            && self.preferences_panel.read(cx).has_leave_confirmation()
        {
            self.open_preferences_tab(window, cx);
        }
    }

    fn restore_center_panel_after_preferences_close(
        &mut self,
        return_to_sftp_workbench: bool,
        request_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if return_to_sftp_workbench && self.sftp_workbench_tab_open && self.files_pane.is_some() {
            self.files_workspace_selection = workspace_files::FilesWorkspaceSelection::Workbench;
            self.set_center_panel(CenterPanel::Files, window, cx);
            return;
        }
        let fallback_tab_id = self.workspace_controller.as_ref().and_then(|controller| {
            let snapshot = controller.snapshot();
            let active_tab_id = snapshot.active_tab_id.as_ref()?;
            snapshot
                .terminal_tabs
                .iter()
                .any(|tab| tab.id() == active_tab_id)
                .then(|| active_tab_id.clone())
        });
        if let Some(tab_id) = fallback_tab_id {
            self.activate_workspace_tab_surface(&tab_id, request_focus, window, cx);
        } else if self.sftp_workbench_tab_open && self.files_pane.is_some() {
            self.files_workspace_selection = workspace_files::FilesWorkspaceSelection::Workbench;
            self.set_center_panel(CenterPanel::Files, window, cx);
        } else {
            self.set_center_panel(CenterPanel::Terminal, window, cx);
        }
    }

    pub(super) fn close_preferences_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.preferences_tab_open {
            return;
        }
        self.preferences_panel.update(cx, |panel, cx| {
            panel.flush_pending_workbench_layout(cx);
            panel.set_return_to_host_editor(false, cx);
        });
        let was_selected = self.preferences_tab_is_selected();
        let return_to_sftp_workbench =
            std::mem::take(&mut self.preferences_return_to_sftp_workbench);
        self.preferences_tab_open = false;
        self.preferences_close_after_batch = None;
        self.preferences_tab_generation = self.preferences_tab_generation.wrapping_add(1);
        let resume_connections_modal =
            std::mem::take(&mut self.connections_modal_suspended_for_preferences);
        let generation = self.preferences_tab_generation;

        if resume_connections_modal && self.connections_modal_open {
            if was_selected {
                self.restore_center_panel_after_preferences_close(
                    return_to_sftp_workbench,
                    false,
                    window,
                    cx,
                );
            }
            self.clear_pending_pane_focus();
            self.refresh_workspace_views(cx);
            let modal = self.connections_modal_focus_handle.clone();
            window.focus(&modal, cx);
            self.focus_connection_editor(window, cx);
            cx.notify();
            return;
        }

        if was_selected {
            self.restore_center_panel_after_preferences_close(
                return_to_sftp_workbench,
                true,
                window,
                cx,
            );
        }
        self.refresh_workspace_views(cx);
        self.maybe_close_empty_secondary(cx);
        cx.notify();

        if self.connection_prompt_modal_open || self.root_confirmation_owner.is_some() {
            let root_entity = cx.entity();
            window.on_next_frame(move |window, app| {
                root_entity.update(app, |root, cx| {
                    if root.preferences_tab_generation != generation || window.has_active_prompt() {
                        return;
                    }
                    if root.connection_prompt_modal_open {
                        root.focus_connection_prompt(window, cx);
                    } else if root.root_confirmation_owner.is_some() {
                        root.focus_root_confirmation(window, cx);
                    }
                });
            });
        }
    }

    pub(super) fn prepare_connection_editor_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(panel) = self.connections_panel.clone() else {
            return false;
        };
        if self.connections_modal_open
            && self.connections_modal_suspended_for_preferences
            && !self.connection_prompt_modal_open
            && self.root_confirmation_owner.is_none()
        {
            if self.compact_host_drawer_open {
                self.close_compact_drawer(window, cx);
            }
            self.connections_modal_suspended_for_preferences = false;
            self.preferences_panel
                .update(cx, |panel, cx| panel.set_return_to_host_editor(false, cx));
            self.clear_pending_pane_focus();
            self.clear_keybinding_chord();
            self.pending_key_commits.clear();
            let focus_handle = self.connections_modal_focus_handle.clone();
            window.focus(&focus_handle, cx);
            self.cancel_unfocused_pane_compositions(window, cx);
            self.focus_connection_editor(window, cx);
            self.status = Some(crate::locale::text(
                "Restored the previously suspended host editor form.",
            ));
            cx.notify();
            return false;
        }
        if self.connections_modal_open
            || self.connection_prompt_modal_open
            || self.root_confirmation_owner.is_some()
        {
            return false;
        }
        if self.compact_host_drawer_open {
            self.close_compact_drawer(window, cx);
        }

        self.clear_pending_pane_focus();
        self.connections_modal_return_focus = window.focused(cx);
        self.connections_modal_open = true;
        self.connections_modal_generation = self.connections_modal_generation.wrapping_add(1);
        self.clear_keybinding_chord();
        self.pending_key_commits.clear();
        let generation = self.connections_modal_generation;
        let focus_handle = self.connections_modal_focus_handle.clone();
        window.focus(&focus_handle, cx);
        self.cancel_unfocused_pane_compositions(window, cx);
        cx.notify();

        let root_entity = cx.entity();
        window.on_next_frame(move |window, app| {
            root_entity.update(app, |root, cx| {
                if !root.connections_modal_open
                    || root.connections_modal_suspended_for_preferences
                    || root.connection_prompt_modal_open
                    || root.connections_modal_generation != generation
                {
                    return;
                }
                if panel.read(cx).editor_open() {
                    panel.update(cx, |panel, cx| {
                        panel.focus_editor_primary_input(window, cx);
                    });
                } else {
                    root.close_connection_editor_modal(window, cx);
                }
            });
        });
        true
    }

    fn sync_connection_editor_modal(
        &mut self,
        editor_open: bool,
        prompt_open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prompt_was_open = self.connection_prompt_modal_open;
        self.connection_prompt_modal_open = prompt_open;
        if editor_open {
            if !self.connections_modal_suspended_for_preferences {
                let _ = self.prepare_connection_editor_modal(window, cx);
            }
            if prompt_open && !prompt_was_open {
                self.focus_connection_prompt(window, cx);
            } else if !prompt_open
                && prompt_was_open
                && !self.connections_modal_suspended_for_preferences
            {
                self.focus_connection_editor(window, cx);
            }
        } else if prompt_open {
            let modal_was_open = self.connections_modal_open;
            let _ = self.prepare_connection_confirmation_modal(window, cx);
            if modal_was_open && !prompt_was_open {
                self.focus_connection_prompt(window, cx);
            }
        } else {
            self.close_connection_editor_modal(window, cx);
            self.resume_sftp_host_creation(window, cx);
            self.advance_file_sftp_selections(cx);
        }
    }

    fn sync_operations_root_confirmation(
        &mut self,
        operations: Entity<crate::features::operations::OperationsView>,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if active {
            if self.root_confirmation_owner.is_none()
                || self.root_confirmation_owner == Some(RootConfirmationOwner::Operations)
                    && self
                        .root_confirmation_operations_view
                        .as_ref()
                        .is_some_and(|current| current.entity_id() == operations.entity_id())
            {
                self.root_confirmation_operations_view = Some(operations);
                self.open_root_confirmation(RootConfirmationOwner::Operations, None, window, cx);
            }
        } else if self.root_confirmation_owner == Some(RootConfirmationOwner::Operations)
            && self
                .root_confirmation_operations_view
                .as_ref()
                .is_some_and(|current| current.entity_id() == operations.entity_id())
        {
            self.close_root_confirmation(RootConfirmationOwner::Operations, window, cx);
        }
    }

    fn sync_editor_root_confirmation(
        &mut self,
        editor: Entity<FileEditorWorkspace>,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owns_current = self.root_confirmation_owner == Some(RootConfirmationOwner::Editor)
            && self
                .root_confirmation_editor
                .as_ref()
                .is_some_and(|current| current.entity_id() == editor.entity_id());
        if active {
            if self.root_confirmation_owner.is_none() || owns_current {
                self.root_confirmation_editor = Some(editor);
                self.open_root_confirmation(RootConfirmationOwner::Editor, None, window, cx);
                cx.notify();
            }
        } else if owns_current {
            self.close_root_confirmation(RootConfirmationOwner::Editor, window, cx);
        }
    }

    fn sync_pending_root_confirmation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root_confirmation_owner.is_some() {
            return;
        }
        let operations = self
            .operations_view
            .iter()
            .chain(self.tool_rail_operations_views.values())
            .find(|view| view.read(cx).root_confirmation_active())
            .cloned();
        if let Some(operations) = operations {
            self.sync_operations_root_confirmation(operations, true, window, cx);
            return;
        }
        let files = self
            .files_pane
            .iter()
            .chain(self.sftp_panel.iter())
            .cloned()
            .chain(self.workspace_files.files_panes())
            .find(|pane| pane.read(cx).pending_global_dialog());
        if let Some(pane) = files {
            self.sync_file_delete_root_confirmation(pane, true, window, cx);
            return;
        }
        if let Some(editor) = self.file_editor_workspace.clone()
            && editor.read(cx).root_confirmation_active()
        {
            self.sync_editor_root_confirmation(editor, true, window, cx);
        }
    }

    pub(super) fn sync_file_delete_root_confirmation(
        &mut self,
        pane: Entity<crate::features::files::FilesPane>,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if active {
            if self.root_confirmation_owner.is_none()
                || self.root_confirmation_owner == Some(RootConfirmationOwner::FileDelete)
                    && self
                        .root_confirmation_file_pane
                        .as_ref()
                        .is_some_and(|current| current.entity_id() == pane.entity_id())
            {
                self.open_root_confirmation(
                    RootConfirmationOwner::FileDelete,
                    Some(pane),
                    window,
                    cx,
                );
            }
        } else if self.root_confirmation_owner == Some(RootConfirmationOwner::FileDelete)
            && self
                .root_confirmation_file_pane
                .as_ref()
                .is_some_and(|current| current.entity_id() == pane.entity_id())
        {
            self.close_root_confirmation(RootConfirmationOwner::FileDelete, window, cx);
        }
    }

    fn open_root_confirmation(
        &mut self,
        owner: RootConfirmationOwner,
        file_pane: Option<Entity<crate::features::files::FilesPane>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.root_confirmation_owner == Some(owner) {
            if file_pane.is_some() {
                self.root_confirmation_file_pane = file_pane;
            }
            return;
        }
        if self.root_confirmation_owner.is_some() {
            return;
        }
        self.clear_pending_pane_focus();
        self.root_confirmation_return_focus = window.focused(cx);
        self.root_confirmation_owner = Some(owner);
        self.root_confirmation_file_pane = file_pane;
        self.root_confirmation_generation = self.root_confirmation_generation.wrapping_add(1);
        self.clear_keybinding_chord();
        self.pending_key_commits.clear();
        self.cancel_unfocused_pane_compositions(window, cx);
        cx.notify();
        self.schedule_root_confirmation_focus(window, cx);
    }

    fn close_root_confirmation(
        &mut self,
        owner: RootConfirmationOwner,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.root_confirmation_owner != Some(owner) {
            return;
        }
        self.root_confirmation_owner = None;
        self.root_confirmation_operations_view = None;
        self.root_confirmation_file_pane = None;
        self.root_confirmation_editor = None;
        self.root_confirmation_generation = self.root_confirmation_generation.wrapping_add(1);
        let generation = self.root_confirmation_generation;
        let return_focus = self.root_confirmation_return_focus.take();
        let root_entity = cx.entity();
        cx.notify();
        window.on_next_frame(move |window, app| {
            root_entity.update(app, |root, cx| {
                if root.root_confirmation_generation != generation || window.has_active_prompt() {
                    return;
                }
                if root.root_confirmation_owner.is_some() {
                    root.focus_root_confirmation(window, cx);
                    return;
                }
                if root.connection_prompt_modal_open {
                    root.focus_connection_prompt(window, cx);
                    return;
                }
                if root.connections_modal_is_active() {
                    root.focus_connection_editor(window, cx);
                    return;
                }
                if root.snippet_editor_modal_open {
                    window.focus(&root.snippet_editor_modal_focus_handle, cx);
                    return;
                }
                if root.pending_quit_intent.is_some() {
                    return;
                }
                if let Some(focus) = return_focus {
                    if root.focus_handle.contains(&focus, window) {
                        window.focus(&focus, cx);
                    } else {
                        window.focus(&root.focus_handle, cx);
                    }
                } else {
                    window.focus(&root.focus_handle, cx);
                }
            });
        });
    }

    fn schedule_root_confirmation_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.root_confirmation_owner;
        let generation = self.root_confirmation_generation;
        let root_entity = cx.entity();
        window.on_next_frame(move |window, app| {
            root_entity.update(app, |root, cx| {
                if root.root_confirmation_owner != owner
                    || root.root_confirmation_generation != generation
                    || root.connection_prompt_modal_open
                {
                    return;
                }
                root.focus_root_confirmation(window, cx);
            });
        });
    }

    fn focus_root_confirmation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connection_prompt_modal_open {
            return;
        }
        window.focus(&self.connections_modal_focus_handle, cx);
        if self.root_confirmation_owner == Some(RootConfirmationOwner::Operations)
            && let Some(operations) = self.root_confirmation_operations_view.clone()
        {
            operations.update(cx, |view, cx| view.focus_root_confirmation(window, cx));
        } else if self.root_confirmation_owner == Some(RootConfirmationOwner::FileDelete)
            && let Some(pane) = self.root_confirmation_file_pane.clone()
        {
            let focus = pane.update(cx, |pane, cx| pane.global_dialog_focus_handle(cx));
            window.focus(&focus, cx);
        }
    }

    fn cancel_root_confirmation(&mut self, cx: &mut Context<Self>) {
        match self.root_confirmation_owner {
            Some(RootConfirmationOwner::Operations) => {
                if let Some(operations) = self.root_confirmation_operations_view.clone() {
                    operations.update(cx, |view, cx| view.cancel_root_confirmation(cx));
                }
            }
            Some(RootConfirmationOwner::FileDelete) => {
                if let Some(pane) = self.root_confirmation_file_pane.clone() {
                    pane.update(cx, |pane, cx| pane.cancel_global_dialog(cx));
                }
            }
            Some(RootConfirmationOwner::Editor) => {
                if let Some(editor) = self.root_confirmation_editor.clone() {
                    editor.update(cx, |editor, cx| editor.cancel_root_confirmation(cx));
                }
            }
            None => {}
        }
    }

    pub fn sync_external_preferences(&mut self, cx: &mut Context<Self>) {
        if self.host_shutdown_requested {
            return;
        }
        self.preferences_panel
            .update(cx, |panel, cx| panel.sync_from_peer_window(cx));
    }

    pub fn sync_external_host_directory(&mut self, cx: &mut Context<Self>) {
        if self.host_shutdown_requested {
            return;
        }
        if let Some(navigation) = self.host_navigation.clone() {
            navigation.update(cx, |navigation, cx| navigation.reload(cx));
        }
        if let Some(panel) = self.connections_panel.clone() {
            panel.update(cx, |panel, cx| panel.sync_from_peer_window(cx));
        }
    }

    fn prepare_connection_confirmation_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.root_confirmation_owner.is_some() || self.host_shutdown_requested {
            return false;
        }
        if !self.connections_modal_open {
            self.clear_pending_pane_focus();
            self.connections_modal_return_focus = window.focused(cx);
            self.connections_modal_open = true;
            self.connections_modal_generation = self.connections_modal_generation.wrapping_add(1);
            self.clear_keybinding_chord();
            self.pending_key_commits.clear();
            cx.notify();
            self.focus_connection_prompt(window, cx);
        }
        true
    }

    fn focus_connection_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.connections_panel.is_none() {
            return;
        }
        let focus_handle = self.connections_modal_focus_handle.clone();
        window.focus(&focus_handle, cx);
        self.cancel_unfocused_pane_compositions(window, cx);
    }

    fn focus_connection_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.connections_panel.clone() else {
            return;
        };
        let generation = self.connections_modal_generation;
        let root_entity = cx.entity();
        window.on_next_frame(move |window, app| {
            root_entity.update(app, |root, cx| {
                if !root.connections_modal_open
                    || root.connections_modal_suspended_for_preferences
                    || root.connection_prompt_modal_open
                    || root.connections_modal_generation != generation
                {
                    return;
                }
                if root.root_confirmation_owner.is_some() {
                    root.focus_root_confirmation(window, cx);
                    return;
                }
                panel.update(cx, |panel, cx| panel.focus_editor_primary_input(window, cx));
            });
        });
    }

    pub(super) fn request_close_connection_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.connections_modal_open || self.connection_prompt_modal_open {
            return;
        }
        if let Some(panel) = self.connections_panel.clone() {
            panel.update(cx, |panel, cx| panel.request_editor_close(window, cx));
        } else {
            self.close_connection_editor_modal(window, cx);
        }
    }

    fn close_connection_editor_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.connections_modal_open {
            return;
        }
        self.connections_modal_open = false;
        self.connections_modal_suspended_for_preferences = false;
        self.preferences_panel
            .update(cx, |panel, cx| panel.set_return_to_host_editor(false, cx));
        self.connections_modal_generation = self.connections_modal_generation.wrapping_add(1);
        let return_focus = self.connections_modal_return_focus.take();
        let generation = self.connections_modal_generation;
        let root_entity = cx.entity();
        cx.notify();
        window.on_next_frame(move |window, app| {
            root_entity.update(app, |root, cx| {
                if root.connections_modal_generation != generation || window.has_active_prompt() {
                    return;
                }
                if root.root_confirmation_owner.is_some() {
                    root.focus_root_confirmation(window, cx);
                    return;
                }
                if terminal_input_modal_blocked(
                    logical_input_modal_blocked(
                        root.connections_modal_is_active(),
                        root.snippet_editor_modal_open,
                        false,
                        root.pending_quit_intent.is_some(),
                    ),
                    root.quick_open_modal_open,
                ) {
                    return;
                }
                if let Some(focus_handle) = return_focus {
                    if root.focus_handle.contains(&focus_handle, window) {
                        window.focus(&focus_handle, cx);
                    } else {
                        window.focus(&root.focus_handle, cx);
                    }
                } else {
                    window.focus(&root.focus_handle, cx);
                }
                root.cancel_unfocused_pane_compositions(window, cx);
            });
        });
    }

    fn create_local_terminal(
        &mut self,
        _: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.create_terminal_for_target(TerminalTargetRequest::ProfileDefaultLocal, window, cx);
    }

    fn create_terminal_for_target(
        &mut self,
        target_request: TerminalTargetRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.host_shutdown_requested
            || self.pending_quit_intent.is_some()
            || self.quit_ready_intent.is_some()
        {
            return;
        }
        if self.workspace_load_pending {
            self.status = Some("The workspace is still loading. Try creating a terminal again shortly.".into());
            cx.notify();
            return;
        }
        self.status = Some(
            match &target_request {
                TerminalTargetRequest::ProfileDefaultLocal
                | TerminalTargetRequest::DirectLocal { .. } => "Starting the local terminal…",
                TerminalTargetRequest::ProfileLocal { .. } => "Starting the local host…",
                TerminalTargetRequest::ExplicitHost { .. }
                | TerminalTargetRequest::RetryHost { .. } => "Connecting the terminal…",
            }
            .into(),
        );

        let recovery_reserved_height = recovery_banner_height(&self.configuration_recovery);
        let size =
            terminal_size_for_window(window, recovery_reserved_height, &self.terminal_metrics);
        let host_id = match &target_request {
            TerminalTargetRequest::ExplicitHost { host_id, .. }
            | TerminalTargetRequest::RetryHost { host_id, .. } => Some(host_id),
            _ => None,
        };
        let cached_host_display_name = match &target_request {
            TerminalTargetRequest::ProfileLocal { profile_id } => self
                .host_navigation
                .as_ref()
                .and_then(|navigation| navigation.read(cx).display_profile_name_for(profile_id)),
            TerminalTargetRequest::ProfileDefaultLocal
            | TerminalTargetRequest::DirectLocal { .. } => self
                .host_navigation
                .as_ref()
                .and_then(|navigation| navigation.read(cx).display_default_profile_name()),
            _ => host_id.and_then(|host_id| {
                self.host_navigation
                    .as_ref()
                    .and_then(|navigation| navigation.read(cx).display_name_for(host_id))
            }),
        };
        let tab_title = terminal_tab_title(&target_request, cached_host_display_name);
        let (target, pane, transient, retry_lease) = match target_request {
            TerminalTargetRequest::ProfileDefaultLocal => {
                let (pane, transient) = workspace_pane_for_terminal_target(None, &tab_title, None);
                (None, pane, transient, None)
            }
            TerminalTargetRequest::ProfileLocal { profile_id } => {
                let (mut pane, _) = workspace_pane_for_terminal_target(None, &tab_title, None);
                pane.profile_id = Some(profile_id.clone());
                pane.target = Some(WorkspaceTargetRef::Local {
                    profile_id: Some(profile_id),
                });
                (None, pane, false, None)
            }
            TerminalTargetRequest::DirectLocal { target } => {
                let target = SessionTarget::Local(target);
                let (pane, transient) =
                    workspace_pane_for_terminal_target(Some(&target), &tab_title, None);
                (Some(target), pane, transient, None)
            }
            TerminalTargetRequest::ExplicitHost { host_id, target } => {
                let (pane, transient) =
                    workspace_pane_for_terminal_target(Some(&target), &tab_title, Some(&host_id));
                (Some(target), pane, transient, None)
            }
            TerminalTargetRequest::RetryHost {
                host_id,
                target,
                lease,
            } => {
                let (pane, transient) =
                    workspace_pane_for_terminal_target(Some(&target), &tab_title, Some(&host_id));
                (Some(target), pane, transient || lease.is_some(), lease)
            }
        };
        let pending_target = pane.target.clone().filter(|_| pane.remote_host_id.is_some());
        if pending_target.is_some()
            && self
                .pending_terminal_creations
                .iter()
                .any(|creation| creation.target == pending_target)
        {
            self.status = Some(crate::locale::text(
                "This host is already being connected.",
            ));
            cx.notify();
            return;
        }
        let reservation = match self.reserve_new_workspace_terminal_tab(
            pane,
            tab_title.to_string(),
            size,
            transient,
            cx,
        ) {
            Ok(reservation) => reservation,
            Err(error) => {
                self.status = Some(error);
                cx.notify();
                return;
            }
        };
        let pane_id = reservation.pane_id.clone();
        self.set_center_panel(CenterPanel::Terminal, window, cx);
        self.remember_new_workspace_pane_focus_intent(
            reservation.tab_id.clone(),
            pane_id.clone(),
            reservation.generation,
            window,
            cx,
        );
        if self
            .workspace_runtime
            .set_pending_size(&pane_id, size)
            .is_err()
        {
            self.cancel_workspace_restore(&pane_id);
            let _ = self.workspace_runtime.remove_empty_pane(&pane_id);
            self.workspace_runtime
                .remove_tab_layout(&reservation.tab_id);
            self.status = Some("The window size for the terminal pane could not be kept.".into());
            self.refresh_workspace_views(cx);
            cx.notify();
            return;
        }

        if let Some(target) = target {
            self.add_pending_terminal_creation(
                reservation.tab_id.clone(),
                pane_id.clone(),
                reservation.generation,
                pending_target,
                tab_title,
            );
            if let Err(error) = self.open_workspace_terminal_pane(
                terminal_open::WorkspaceTerminalOpenRequest {
                    tab_id: reservation.tab_id.clone(),
                    pane_id: pane_id.clone(),
                    kind: WorkspaceTerminalOpenKind::Direct(target),
                    size,
                    lease: retry_lease,
                    transient: reservation.transient,
                    generation: reservation.generation,
                    cancellation: reservation.cancellation.clone(),
                },
                cx,
            ) {
                if !self.rollback_unpublished_terminal_creation(
                    &reservation.tab_id,
                    &pane_id,
                    reservation.generation,
                ) {
                    reservation.cancellation.cancel();
                    self.finish_pending_terminal_creation(
                        &reservation.tab_id,
                        &pane_id,
                        reservation.generation,
                    );
                }
                self.status = Some(error);
                self.refresh_workspace_views(cx);
                cx.notify();
            }
        } else {
            self.restore_workspace_pane(reservation.tab_id.clone(), reservation.pane, cx);
            let generation = self
                .workspace_restore_generations
                .get(&pane_id)
                .copied()
                .unwrap_or(reservation.generation);
            self.add_pending_terminal_creation(
                reservation.tab_id,
                pane_id,
                generation,
                pending_target,
                tab_title,
            );
        }
    }

    fn rollback_unpublished_terminal_creation(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        generation: u64,
    ) -> bool {
        let has_workspace_resource_operation =
            self.workspace_resource_operations.contains_key(pane_id);
        let rolled_back = rollback_unpublished_terminal_creation_state(
            &mut self.workspace_runtime,
            self.workspace_controller.as_ref(),
            has_workspace_resource_operation,
            &mut self.workspace_restore_generations,
            &mut self.workspace_restore_cancellations,
            &mut self.pending_terminal_creations,
            &mut self.pending_pane_focus_intent,
            tab_id,
            pane_id,
            generation,
        );
        if rolled_back {
            self.container_exec_refresh_targets.remove(pane_id);
            self.terminal_link_discovery_caches.remove(pane_id);
        }
        rolled_back
    }

    fn add_pending_terminal_creation(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        generation: u64,
        target: Option<WorkspaceTargetRef>,
        title: SharedString,
    ) {
        self.pending_terminal_creations.push(PendingTerminalCreation {
            owner: PendingTerminalCreationOwner { tab_id, pane_id, generation },
            target,
            title,
        });
    }

    fn is_creating_session(&self) -> bool {
        !self.pending_terminal_creations.is_empty()
    }

    fn finish_pending_terminal_creation(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        generation: u64,
    ) -> bool {
        let before = self.pending_terminal_creations.len();
        self.pending_terminal_creations
            .retain(|creation| !creation.owner.matches(tab_id, pane_id, generation));
        self.pending_terminal_creations.len() != before
    }

    fn cancel_pending_terminal_creation_for_pane(&mut self, pane_id: &PaneId, generation: u64) {
        self.pending_terminal_creations.retain(|creation| {
            creation.owner.pane_id != *pane_id || creation.owner.generation != generation
        });
    }
    fn handle_workbench_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root_modal_open = terminal_input_modal_blocked(
            self.connections_modal_is_active()
                || self.connection_prompt_modal_open
                || self.root_confirmation_owner.is_some()
                || self.snippet_editor_modal_open
                || self.split_target_picker.read(cx).is_open()
                || self
                    .workspace_tabs_view
                    .read(cx)
                    .is_create_target_picker_open(),
            self.quick_open_modal_open,
        );
        if root_modal_open
            && keybinding_focus::modal_key_uses_platform_text(&window.context_stack(), event)
        {
            return;
        }
        if self.split_target_picker.read(cx).is_open()
            || self
                .workspace_tabs_view
                .read(cx)
                .is_create_target_picker_open()
        {
            cx.stop_propagation();
            return;
        }
        if self.quick_open_modal_open {
            cx.stop_propagation();
            return;
        }
        if self.connection_prompt_modal_open {
            if event.keystroke.key.eq_ignore_ascii_case("escape")
                && let Some(panel) = self.connections_panel.clone()
            {
                panel.update(cx, |panel, cx| panel.cancel_root_confirmation(cx));
            }
            cx.stop_propagation();
            return;
        }
        if self.root_confirmation_owner.is_some() {
            if event.keystroke.key.eq_ignore_ascii_case("escape") {
                self.cancel_root_confirmation(cx);
            }
            // Buttons and their focus trap own Tab/Enter; Root blocks application chords and pane input.
            cx.stop_propagation();
            return;
        }
        if self.snippet_editor_modal_open {
            if event.keystroke.key.eq_ignore_ascii_case("escape") {
                snippet_editor::handle_escape(self, cx);
            }
            cx.stop_propagation();
            return;
        }
        if self.connections_modal_is_active() {
            if event.keystroke.key.eq_ignore_ascii_case("escape") {
                self.request_close_connection_editor(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if self.preferences_tab_is_selected() {
            let key = event.keystroke.key.to_ascii_lowercase();
            if key == "escape" {
                let panel = self.preferences_panel.clone();
                panel.update(cx, |panel, cx| panel.handle_escape(window, cx));
                cx.stop_propagation();
                return;
            }
            if key == "f" && event.keystroke.modifiers.secondary(cx) {
                let panel = self.preferences_panel.clone();
                panel.update(cx, |panel, cx| panel.focus_navigation_search(window, cx));
                cx.stop_propagation();
                return;
            }
        }
        if event.keystroke.key.eq_ignore_ascii_case("escape")
            && let Some(panel) = self.connections_panel.clone()
            && panel.read(cx).has_pending_deletion_confirmation()
        {
            panel.update(cx, |panel, cx| {
                panel.cancel_pending_deletion_confirmation(cx)
            });
            cx.stop_propagation();
            return;
        }
        if event.keystroke.key.eq_ignore_ascii_case("escape")
            && let Some((preview, _, _)) = self.pending_workspace_split_preview(cx)
            && self
                .workspace_resource_operations
                .get(&preview.pane_id)
                .is_some_and(|entry| {
                    entry.operation_id() == preview.operation_id && !entry.cancel_requested()
                })
            && self.cancel_unadmitted_workspace_split(&preview, cx)
        {
            cx.stop_propagation();
            return;
        }
        self.observe_keybinding_focus(window, cx);
        let contexts = window.context_stack();
        let is_modal = self.workspace_modal_active(window, cx);
        if !is_modal
            && self.focus_handle.is_focused(window)
            && let Some(binding) = self.logical_focused_terminal_view_binding(cx)
            && !self.pane_input_handlers.contains_key(&binding.session_id)
            && self.handle_terminal_history_key_down(binding, event, window, cx)
        {
            cx.stop_propagation();
            return;
        }
        let focus_scope = keybinding_focus::classify_focus_scope(&contexts, is_modal);
        let ime_composing = focus_scope == keybindings::KeybindingFocusScope::Terminal
            && self.pane_input_handlers.values().any(|registration| {
                let input = registration.entity.read(cx);
                input.focus_handle().is_focused(window) && input.is_composing()
            });
        let text_input_focused = keybinding_focus::is_text_input_context(&contexts);
        app_keybindings::handle_app_key_down(
            self,
            event,
            focus_scope,
            ime_composing,
            text_input_focused,
            window,
            cx,
        );
    }

    fn workspace_modal_active(&self, window: &Window, cx: &Context<Self>) -> bool {
        terminal_input_modal_blocked(
            window.has_active_prompt()
                || self.pending_quit_intent.is_some()
                || self.connections_modal_is_active()
                || self.connection_prompt_modal_open
                || self.root_confirmation_owner.is_some()
                || self.snippet_editor_modal_open
                || self.split_target_picker.read(cx).is_open()
                || self
                    .workspace_tabs_view
                    .read(cx)
                    .is_create_target_picker_open(),
            self.quick_open_modal_open,
        )
    }

    fn workspace_key_context(&self, window: &Window, cx: &Context<Self>) -> gpui_kit::KeyContext {
        let mut context = gpui_kit::KeyContext::default();
        context.add(crate::keybindings::KeybindingContext::Workspace.as_gpui_identifier());
        if self.focus_handle.is_focused(window)
            && !self.workspace_modal_active(window, cx)
            && self
                .logical_focused_terminal_view_binding(cx)
                .is_some_and(|binding| !self.pane_input_handlers.contains_key(&binding.session_id))
        {
            context.add(crate::terminal_input_handler::TERMINAL_INPUT_CONTEXT);
        }
        context
    }

    fn observe_keybinding_focus(&mut self, window: &Window, cx: &mut Context<Self>) {
        let focused = window.focused(cx);
        if self.keybinding_focus.observe(focused.clone()) {
            self.keybinding_runtime.clear_pending();
            self.keybinding_runtime.clear_terminal_shortcut_keys();
        }
        if self
            .pending_pane_focus_intent
            .as_ref()
            .is_some_and(|intent| focused.as_ref() != intent.expected_focus.as_ref())
        {
            self.clear_pending_pane_focus();
        }
        self.cancel_unfocused_pane_compositions(window, cx);
    }

    fn clear_keybinding_chord(&mut self) {
        self.keybinding_focus.reset();
        self.keybinding_runtime.clear_pending();
        self.keybinding_runtime.clear_terminal_shortcut_keys();
    }

    fn suspend_suggestions_for_ime(&mut self, binding: &UiSessionBinding, cx: &mut Context<Self>) {
        self.keybinding_runtime.clear_pending();
        self.keybinding_runtime.clear_terminal_shortcut_keys();
        if self.suggestion_menu_binding.as_ref() == Some(binding)
            || self.is_active_suggestion_binding(binding)
        {
            self.terminal_command_suggestions.clear();
            self.suggestion_menu_binding = None;
            self.sync_suggestion_menu(cx);
        }
    }

    fn handle_pane_key_up(
        &mut self,
        input_handler: Entity<PaneTerminalInputHandler>,
        event: &KeyUpEvent,
        cx: &mut Context<Self>,
    ) {
        let binding = input_handler.read(cx).binding().clone();
        if !self
            .pane_input_handlers
            .get(&binding.session_id)
            .is_some_and(|registered| registered.binding == binding)
        {
            return;
        }
        if self
            .keybinding_runtime
            .release_terminal_shortcut_key(&event.keystroke)
        {
            cx.stop_propagation();
            return;
        }
        if input_handler.read(cx).is_composing() {
            self.suspend_suggestions_for_ime(&binding, cx);
            cx.stop_propagation();
            return;
        }
        let Some(key) = terminal_key(&event.keystroke.key) else {
            return;
        };
        let modes = self
            .terminal_snapshot_for_binding(&binding)
            .map(|snapshot| snapshot.modes)
            .unwrap_or_default();
        let Some(input) = terminal_keyboard::terminal_key_release_input(
            key,
            self.terminal_input_modifiers(event.keystroke.modifiers),
            modes,
        ) else {
            cx.stop_propagation();
            return;
        };
        let _ = input_handler.update(cx, |handler, cx| handler.emit_input_event(input, cx));
        cx.stop_propagation();
    }

    fn terminal_input_modifiers(&self, modifiers: gpui_kit::Modifiers) -> InputModifiers {
        #[cfg(target_os = "macos")]
        let mut modifiers = input_modifiers(modifiers);
        #[cfg(not(target_os = "macos"))]
        let modifiers = input_modifiers(modifiers);
        #[cfg(target_os = "macos")]
        {
            let option_is_meta = preferences::interaction_policy(self)
                .map(|policy| policy.mac_option_is_meta())
                .unwrap_or_else(|| TerminalSettings::default().mac_option_is_meta);
            if !option_is_meta {
                modifiers.alt = false;
            }
        }
        modifiers
    }

    fn set_reported_focus_session(
        &mut self,
        session_id: Option<SessionId>,
        cx: &mut Context<Self>,
    ) {
        let session_id = session_id.filter(|session_id| {
            self.pane_input_handlers
                .get(session_id)
                .is_some_and(|handler| {
                    self.session_command_owner(session_id).as_ref() == Some(&handler.binding.owner)
                })
        });
        if self.reported_focus_session == session_id {
            return;
        }
        if let Some(previous) = self.reported_focus_session.take()
            && self.session_command_owner(&previous).is_some()
        {
            self.enqueue_bound_focus_report(&previous, false, cx);
        }
        if let Some(session_id) = session_id
            && self.enqueue_bound_focus_report(&session_id, true, cx)
        {
            self.reported_focus_session = Some(session_id);
        }
    }

    fn enqueue_bound_focus_report(
        &mut self,
        session_id: &SessionId,
        focused: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(registration) = self.pane_input_handlers.get(session_id) else {
            return false;
        };
        let binding = registration.binding.clone();
        if self.session_command_owner(session_id).as_ref() != Some(&binding.owner) {
            return false;
        }
        self.enqueue_session_command(
            SessionCommand::UiInput(Box::new(session_queue::UiInputWork::new(
                UiTerminalInputRequest {
                    binding,
                    expected_context: None,
                    projection: UiInputProjection::Tracked,
                    event: TerminalInputEvent::Focus(focused),
                },
                None,
            ))),
            cx,
        )
    }

    fn remember_key_commit(&mut self, session_id: SessionId, text: String, cx: &mut Context<Self>) {
        self.key_commit_generation = self.key_commit_generation.wrapping_add(1).max(1);
        let generation = self.key_commit_generation;
        if self.pending_key_commits.len() >= 32 {
            self.pending_key_commits.pop_front();
        }
        self.pending_key_commits.push_back(PendingKeyCommit {
            session_id,
            text,
            generation,
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEY_TEXT_COMMIT_WINDOW).await;
            let _ = this.update(cx, |view, _| {
                view.pending_key_commits
                    .retain(|pending| pending.generation > generation);
            });
        })
        .detach();
    }

    fn consume_duplicate_key_commit(&mut self, session_id: &SessionId, text: &str) -> bool {
        let Some(index) = self
            .pending_key_commits
            .iter()
            .position(|pending| &pending.session_id == session_id && pending.text == text)
        else {
            return false;
        };
        self.pending_key_commits.remove(index);
        true
    }

    pub(crate) fn resize_workspace_pane_from_canvas(
        &mut self,
        pane_id: PaneId,
        size: TerminalSize,
        cx: &mut Context<Self>,
    ) {
        let Some(session_id) = self.workspace_runtime.session_for_pane(&pane_id).cloned() else {
            return;
        };
        if !session_command_pump::allow_canvas_resize_after_failure(
            &mut self.failed_session_resizes,
            &session_id,
            size,
        ) {
            return;
        }
        let needs_resize = self
            .workspace_runtime
            .resize_needs_enqueue(&pane_id, size)
            .unwrap_or(false);
        if !needs_resize {
            return;
        }
        self.enqueue_session_command(SessionCommand::Resize { session_id, size }, cx);
    }

    pub(super) fn resize_active_terminal(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
    }

    fn active_session_id(&self) -> Option<SessionId> {
        let controller = self.workspace_controller.as_ref()?;
        let snapshot = controller.snapshot();
        let tab_id = snapshot.active_tab_id.as_ref()?;
        let tab = snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)?;
        let layout = tab.terminal_layout()?;
        let pane_id = snapshot
            .focused_pane_id
            .as_ref()
            .filter(|pane_id| layout.contains_pane(pane_id))
            .cloned()
            .or_else(|| layout.pane_ids().into_iter().next())?;
        self.workspace_runtime.session_for_pane(&pane_id).cloned()
    }

    fn focused_terminal_session_id(&self) -> Option<SessionId> {
        (self.center_panel == CenterPanel::Terminal)
            .then(|| self.active_session_id())
            .flatten()
    }

    fn refresh_commands_session(&mut self, cx: &mut Context<Self>) {
        if !self.tab_tool_contents_are_current() {
            return;
        }
        let (binding, presentation) = self.current_commands_target(cx);
        let session_id = binding.as_ref().map(|binding| binding.session_id.clone());
        if let Some(commands) = self.commands_view.as_ref() {
            commands.update(cx, |view, cx| {
                view.set_session(session_id, cx);
                view.set_session_binding(binding, cx);
                view.set_target_presentation(presentation, cx);
            });
        }
    }

    fn refresh_commands_target_presentation(&self, cx: &mut Context<Self>) {
        if !self.tab_tool_contents_are_current() {
            return;
        }
        let (_, presentation) = self.current_commands_target(cx);
        if let Some(commands) = self.commands_view.as_ref() {
            commands.update(cx, |view, cx| {
                view.set_target_presentation(presentation, cx);
            });
        }
    }

    fn current_commands_target(
        &self,
        cx: &Context<Self>,
    ) -> (
        Option<UiSessionBinding>,
        Option<crate::features::commands::CommandsTargetPresentation>,
    ) {
        let Some(controller) = self.workspace_controller.as_ref() else {
            return (None, None);
        };
        let snapshot = controller.snapshot();
        let binding = Self::resolve_active_commands_binding(
            snapshot,
            &self.workspace_runtime,
            |session_id| {
                self.pane_input_handlers
                    .get(session_id)
                    .map(|registration| &registration.binding)
            },
        );
        let presentation = binding.as_ref().and_then(|binding| {
            Self::resolve_commands_target_presentation(binding, snapshot, |pane_id| {
                self.workspace_pane_title(pane_id, cx).to_string()
            })
        });
        (binding, presentation)
    }

    fn resolve_active_commands_binding<'a>(
        snapshot: &dustterm_application::workspace::WorkspaceSessionSnapshot,
        runtime: &WorkspaceRuntime,
        mut binding_for_session: impl FnMut(&SessionId) -> Option<&'a UiSessionBinding>,
    ) -> Option<UiSessionBinding> {
        let tab_id = snapshot.active_tab_id.as_ref()?;
        let tab = snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)?;
        let layout = tab.terminal_layout()?;
        let pane_id = snapshot
            .focused_pane_id
            .as_ref()
            .filter(|pane_id| layout.contains_pane(pane_id))
            .cloned()
            .or_else(|| layout.pane_ids().into_iter().next())?;
        let pane = runtime.pane(&pane_id)?;
        if pane.tab_id != *tab_id || pane.phase != RuntimePanePhase::Ready {
            return None;
        }
        let session_id = pane.session_id.as_ref()?;
        let binding = binding_for_session(session_id)?;
        if binding.session_id != *session_id
            || binding.owner
                != (SessionOwner::Ui {
                    tab_id: tab_id.clone(),
                    pane_id,
                })
        {
            return None;
        }
        Some(binding.clone())
    }

    fn resolve_commands_target_presentation(
        binding: &UiSessionBinding,
        snapshot: &WorkspaceSessionSnapshot,
        mut pane_label_for: impl FnMut(&PaneId) -> String,
    ) -> Option<crate::features::commands::CommandsTargetPresentation> {
        let SessionOwner::Ui { tab_id, pane_id } = &binding.owner else {
            return None;
        };
        if snapshot.active_tab_id.as_ref() != Some(tab_id) {
            return None;
        }
        let tab = snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)?;
        if !tab
            .terminal_layout()
            .is_some_and(|layout| layout.contains_pane(pane_id))
        {
            return None;
        }
        let label = merge_commands_target_labels(tab.title(), &pane_label_for(pane_id))?;
        Some(crate::features::commands::CommandsTargetPresentation {
            binding: binding.clone(),
            label,
        })
    }

    pub(super) fn current_logs_target(
        &self,
        _cx: &Context<Self>,
    ) -> Option<crate::features::commands::LogsTarget> {
        let controller = self.workspace_controller.as_ref()?;
        let snapshot = controller.snapshot();
        let tab_id = snapshot.active_tab_id.as_ref()?;
        let tab = snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)?;
        let layout = tab.terminal_layout()?;
        let pane_id = snapshot
            .focused_pane_id
            .as_ref()
            .filter(|pane_id| layout.contains_pane(pane_id))?;
        let pane = self.workspace_runtime.pane(pane_id)?;
        if pane.tab_id != *tab_id || pane.phase != RuntimePanePhase::Ready {
            return None;
        }
        let session_id = pane.session_id.as_ref()?;
        let registration = self.pane_input_handlers.get(session_id)?;
        let binding = registration.binding.clone();
        if binding.session_id != *session_id
            || binding.owner
                != (SessionOwner::Ui {
                    tab_id: tab_id.clone(),
                    pane_id: pane_id.clone(),
                })
        {
            return None;
        }
        let target = pane.target.as_ref()?;
        let trusted_host = match (target, pane.persisted.target.as_ref()) {
            (SessionTarget::Ssh(ssh), Some(WorkspaceTargetRef::Ssh { host_id }))
                if host_id == &ssh.host_id
                    && pane
                        .persisted
                        .remote_host_id
                        .as_ref()
                        .is_none_or(|persisted_host| persisted_host == host_id) =>
            {
                None
            }
            (SessionTarget::Telnet(_), Some(WorkspaceTargetRef::Telnet { host_id }))
                if pane
                    .persisted
                    .remote_host_id
                    .as_ref()
                    .is_none_or(|persisted_host| persisted_host == host_id) =>
            {
                Some(host_id.clone())
            }
            (SessionTarget::Serial(_), Some(WorkspaceTargetRef::Serial { host_id }))
                if pane
                    .persisted
                    .remote_host_id
                    .as_ref()
                    .is_none_or(|persisted_host| persisted_host == host_id) =>
            {
                Some(host_id.clone())
            }
            (SessionTarget::Local(_), Some(WorkspaceTargetRef::Local { .. }))
            | (SessionTarget::Container(_), Some(WorkspaceTargetRef::DockerContainer { .. })) => {
                None
            }
            _ => return None,
        };
        crate::features::commands::LogsTarget::from_ui_target(binding, target, trusted_host)
    }

    fn handle_context_panel_event(
        &mut self,
        event: crate::features::context::ContextPanelEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::features::context::{ContextNavigationTarget, ContextPanelEvent};

        match event {
            ContextPanelEvent::OpenLink {
                identity,
                candidate_id,
            } => self.open_context_terminal_link(&identity, candidate_id, cx),
            ContextPanelEvent::Navigate(target) => match target {
                ContextNavigationTarget::Host(host_id) => {
                    self.reveal_host_in_navigation(&host_id, cx);
                    self.refresh_context_panel_projection(cx);
                }
                ContextNavigationTarget::Tab(tab_id) => {
                    self.activate_workspace_tab(&tab_id, window, cx);
                }
                ContextNavigationTarget::Pane(pane_id) => {
                    let Some(tab_id) = self
                        .workspace_runtime
                        .pane(&pane_id)
                        .map(|pane| pane.tab_id.clone())
                    else {
                        return;
                    };
                    self.activate_workspace_tab(&tab_id, window, cx);
                    self.focus_workspace_pane(tab_id, pane_id, window, cx);
                }
            },
        }
    }

    fn open_context_terminal_link(
        &self,
        identity: &TerminalLinkSnapshotIdentity,
        candidate_id: TerminalLinkCandidateId,
        cx: &mut Context<Self>,
    ) {
        if self.center_panel != CenterPanel::Terminal {
            return;
        }
        let Some(controller) = self.workspace_controller.as_ref() else {
            return;
        };
        let controller_snapshot = controller.snapshot();
        let Some(tab_id) = controller_snapshot.active_tab_id.as_ref() else {
            return;
        };
        let Some(tab) = controller_snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)
        else {
            return;
        };
        let Some(layout) = tab.terminal_layout() else {
            return;
        };
        let Some(pane_id) = controller_snapshot
            .focused_pane_id
            .as_ref()
            .filter(|focused| layout.contains_pane(focused))
            .cloned()
            .or_else(|| layout.pane_ids().into_iter().next())
        else {
            return;
        };
        let expected_owner = SessionOwner::Ui {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        };
        if identity.binding.owner != expected_owner {
            return;
        }

        let Some(runtime_pane) = self.workspace_runtime.pane(&pane_id) else {
            return;
        };
        let Some(runtime_snapshot) = runtime_pane.snapshot.as_ref() else {
            return;
        };
        if runtime_pane.tab_id != *tab_id
            || runtime_pane.phase != RuntimePanePhase::Ready
            || runtime_pane.session_id.as_ref() != Some(&identity.binding.session_id)
            || runtime_snapshot.session_id != identity.binding.session_id
        {
            return;
        }
        let Some(registration) = self.pane_input_handlers.get(&identity.binding.session_id) else {
            return;
        };
        if registration.binding != identity.binding {
            return;
        }
        let current_identity = TerminalLinkSnapshotIdentity {
            binding: registration.binding.clone(),
            revision: runtime_snapshot.revision,
            scrollback_offset: runtime_snapshot.scrollback_offset,
            size: runtime_snapshot.size,
        };
        if &current_identity != identity {
            return;
        }
        let Some(raw_link) = self
            .terminal_link_discovery_caches
            .get(&pane_id)
            .and_then(|cache| cache.resolve(identity, candidate_id))
        else {
            return;
        };
        let Ok(link) = crate::features::terminal_tools::validate_terminal_link(raw_link.as_str())
        else {
            return;
        };
        cx.open_url(link.as_str());
    }

    pub(super) fn terminal_link_snapshot_for_context(
        &self,
        pane_id: &PaneId,
    ) -> Option<Arc<TerminalLinkSnapshot>> {
        self.terminal_link_discovery_caches
            .get(pane_id)?
            .snapshot()
            .cloned()
    }
}

impl EventEmitter<RootViewEvent> for RootView {}

impl Drop for RootView {
    fn drop(&mut self) {
        for cancellation in self.workspace_restore_cancellations.values() {
            cancellation.cancel();
        }
    }
}

fn merge_commands_target_labels(tab_title: &str, pane_title: &str) -> Option<String> {
    let tab_title = tab_title.trim();
    let pane_title = pane_title.trim();
    match (tab_title.is_empty(), pane_title.is_empty()) {
        (true, true) => None,
        (true, false) => Some(pane_title.to_owned()),
        (false, true) => Some(tab_title.to_owned()),
        (false, false) if tab_title == pane_title => Some(tab_title.to_owned()),
        (false, false) => Some(format!("{tab_title} · {pane_title}")),
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(stopping) = self.render_host_shutdown(window, cx) {
            return stopping;
        }
        self.reconcile_tab_tool_contents(window, cx);
        self.sync_pending_root_confirmation(window, cx);
        self.restore_workspace_files(window, cx);
        self.ensure_workspace_render_entities(window, cx);
        let theme = ThemeTokens::current(window, cx);
        preferences::sync_window_background_appearance_deferred(window, theme.materials, cx);
        let active_workspace_tab = self.workspace_controller.as_ref().and_then(|controller| {
            let snapshot = controller.snapshot();
            let active_tab_id = snapshot.active_tab_id.as_ref()?;
            snapshot
                .terminal_tabs
                .iter()
                .find(|tab| tab.id() == active_tab_id)
                .cloned()
        });
        if self.center_panel == CenterPanel::Terminal
            && active_workspace_tab.is_none()
            && !window.has_active_prompt()
            && window.focused(cx).is_none()
        {
            window.focus(&self.focus_handle, cx);
        }

        let center_content =
            self.render_center_content(active_workspace_tab.as_ref(), window, cx);
        let center_key_context = if self.center_panel == CenterPanel::Terminal {
            crate::keybindings::KeybindingContext::Terminal.as_gpui_identifier()
        } else {
            crate::keybindings::KeybindingContext::TextInput.as_gpui_identifier()
        };
        let center_content = div()
            .id("workbench-center-key-context")
            .size_full()
            .key_context(center_key_context)
            .child(center_content)
            .into_any_element();

        let tool_panels = self.workbench_tool_panels(window, cx);
        let mut top_banners = Vec::new();
        if let Some(notice) = self.render_quit_preparation_failure(window, cx) {
            top_banners.push(notice);
        }
        if let Some(panel) = self
            .workspace_orphan_cleanup_panel
            .as_ref()
            .filter(|panel| !panel.read(cx).is_empty())
        {
            top_banners.push(panel.clone().into_any_element());
        }
        let workbench =
            workbench::render_workbench(self, center_content, tool_panels, top_banners, window, cx)
                .into_any_element();
        let workbench = div()
            .id("workbench-app-key-context")
            .size_full()
            .key_context(crate::keybindings::KeybindingContext::App.as_gpui_identifier())
            .on_action(cx.listener(
                |root, action: &crate::panels::content::ContentStateChanged, _, cx| {
                    root.content_state_changed(action, cx);
                },
            ))
            .child(
                div()
                    .id("workbench-workspace-key-context")
                    .size_full()
                    .key_context(self.workspace_key_context(window, cx))
                    .track_focus(&self.focus_handle)
                    .on_key_down(cx.listener(|root, event, window, cx| {
                        root.handle_workbench_key_down(event, window, cx);
                    }))
                    .on_key_up(cx.listener(|root, event: &KeyUpEvent, _, cx| {
                        if root
                            .keybinding_runtime
                            .release_terminal_shortcut_key(&event.keystroke)
                        {
                            cx.stop_propagation();
                        }
                    }))
                    .child(workbench),
            );

        let mut workbench_shell = div()
            .id("workbench-with-orphan-cleanup")
            .size_full()
            .flex()
            .flex_col()
            .relative();
        workbench_shell = workbench_shell.child(
            div()
                .id("workbench-interactive-content")
                .flex_1()
                .min_h(px(0.))
                .child(workbench),
        );
        if let Some(recovery) = self.render_workspace_persistence_recovery(window, cx)
        {
            workbench_shell = workbench_shell.child(recovery);
        }
        if !self.connections_modal_is_active()
            && let Some(quick_open) = self.quick_open_view.clone()
        {
            workbench_shell = workbench_shell.child(quick_open);
        }
        let background = crate::terminal_background::render_layers(
            preferences::background_settings(self),
            theme,
        );
        let background_status =
            if self.connections_modal_is_active() {
                None
            } else {
                background.status
            };
        div()
            .id("workbench-background-composition")
            .size_full()
            .relative()
            .overflow_hidden()
            .capture_key_down(
                cx.listener(|root, event: &gpui_kit::KeyDownEvent, window, cx| {
                    if !event.is_held
                        && event.keystroke.key.eq_ignore_ascii_case("escape")
                        && root.cancel_workbench_drag(window, cx)
                    {
                        root.keybinding_runtime.clear_pending();
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                }),
            )
            .child(
                div()
                    .id("workbench-background-layer")
                    .absolute()
                    .inset_0()
                    .size_full()
                    .child(background.underlay),
            )
            .child(
                div()
                    .id("workbench-interactive-layer")
                    .absolute()
                    .inset_0()
                    .size_full()
                    .child(workbench_shell),
            )
            .when_some(background_status, |root, status| {
                root.child(
                    div()
                        .id("workbench-background-status")
                        .absolute()
                        .inset_0()
                        .size_full()
                        .child(status),
                )
            })
            .into_any_element()
    }
}

fn empty_workbench_slot(message: &'static str, color: gpui_kit::Hsla) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .text_color(color)
        .child(crate::locale::text(message))
        .into_any_element()
}
fn input_modifiers(modifiers: gpui_kit::Modifiers) -> InputModifiers {
    InputModifiers {
        shift: modifiers.shift,
        alt: modifiers.alt,
        control: modifiers.control,
        super_key: modifiers.platform,
    }
}

fn terminal_key(key: &str) -> Option<TerminalKey> {
    let normalized = key.to_ascii_lowercase();
    Some(match normalized.as_str() {
        "enter" | "return" => TerminalKey::Enter,
        "tab" => TerminalKey::Tab,
        "backtab" => TerminalKey::BackTab,
        "backspace" => TerminalKey::Backspace,
        "escape" | "esc" => TerminalKey::Escape,
        "up" | "arrowup" => TerminalKey::Up,
        "down" | "arrowdown" => TerminalKey::Down,
        "left" | "arrowleft" => TerminalKey::Left,
        "right" | "arrowright" => TerminalKey::Right,
        "home" => TerminalKey::Home,
        "end" => TerminalKey::End,
        "insert" => TerminalKey::Insert,
        "delete" => TerminalKey::Delete,
        "pageup" => TerminalKey::PageUp,
        "pagedown" => TerminalKey::PageDown,
        "space" => TerminalKey::Character(' '),
        name if name.len() > 1 && name.starts_with('f') => {
            let number = name[1..].parse().ok()?;
            if !(1..=35).contains(&number) {
                return None;
            }
            TerminalKey::Function(number)
        }
        _ => {
            let mut characters = normalized.chars();
            let character = characters.next()?;
            if characters.next().is_some() {
                return None;
            }
            TerminalKey::Character(character)
        }
    })
}

fn tracked_projection_for_input(
    owner: &SessionOwner,
    event: &PaneTerminalInputEvent,
) -> UiInputProjection {
    if !matches!(owner, SessionOwner::Ui { .. }) {
        return UiInputProjection::Invalidates;
    }
    let tracked = match (&event.event, event.text_origin) {
        (TerminalInputEvent::Text(_), Some(PaneTextOrigin::Plain)) => true,
        (TerminalInputEvent::KeyWithText { event, .. }, None) => {
            event.phase == KeyPhase::Release
                || (!event.modifiers.control && !event.modifiers.alt && !event.modifiers.super_key)
        }
        (TerminalInputEvent::Key(key), None) => {
            key.phase == KeyPhase::Release
                || (key.modifiers == InputModifiers::default()
                    && matches!(
                        key.key,
                        TerminalKey::Backspace
                            | TerminalKey::Delete
                            | TerminalKey::Left
                            | TerminalKey::Right
                            | TerminalKey::Home
                            | TerminalKey::End
                    ))
        }
        _ => false,
    };
    if tracked {
        UiInputProjection::Tracked
    } else {
        UiInputProjection::Invalidates
    }
}

fn terminal_size_for_window(
    window: &mut Window,
    reserved_height: f32,
    metrics: &TerminalMetrics,
) -> TerminalSize {
    let cell_width = metrics.cell_width(window).as_f32();
    let viewport = window.viewport_size();
    let content_width =
        (viewport.width.as_f32() - SIDEBAR_WIDTH - TOOL_RAIL_WIDTH - metrics.inset * 2.0)
            .max(cell_width);
    let content_height = (viewport.height.as_f32()
        - TAB_BAR_HEIGHT
        - STATUS_BAR_HEIGHT
        - metrics.inset * 2.0
        - reserved_height)
        .max(metrics.line_height);
    let columns = (content_width / cell_width)
        .floor()
        .clamp(1.0, f32::from(u16::MAX)) as u16;
    let rows = (content_height / metrics.line_height)
        .floor()
        .clamp(1.0, f32::from(u16::MAX)) as u16;
    TerminalSize::new(
        columns,
        rows,
        content_width.min(f32::from(u16::MAX)) as u16,
        content_height.min(f32::from(u16::MAX)) as u16,
    )
    .unwrap_or_default()
}

fn safe_relative_configuration_path(value: &str) -> String {
    let components = value.split(['/', '\\']).collect::<Vec<_>>();
    if value.is_empty()
        || value.starts_with('/')
        || value.starts_with('\\')
        || value.contains(':')
        || components.is_empty()
        || components.iter().any(|component| {
            component.is_empty()
                || matches!(*component, "." | "..")
                || component.chars().any(char::is_control)
        })
    {
        return "(invalid relative path)".to_owned();
    }

    components.join("/")
}

fn recovery_banner_height(state: &ConfigurationRecoveryState) -> f32 {
    if state.mode != ConfigurationMode::ReadOnlyRecovery {
        return 0.0;
    }
    RECOVERY_BANNER_HEADER_HEIGHT + RECOVERY_ISSUE_ROW_HEIGHT * state.issues.len() as f32
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CloseRetryFocusSource {
    Keyboard,
    Pointer,
}

pub(crate) fn close_retry_focus_source(
    keyboard_close_focus: Option<&FocusHandle>,
) -> CloseRetryFocusSource {
    if keyboard_close_focus.is_some() {
        CloseRetryFocusSource::Keyboard
    } else {
        CloseRetryFocusSource::Pointer
    }
}

#[cfg(test)]
#[path = "../tests/unit/workspace_persistence_recovery_extra.rs"]
mod workspace_persistence_recovery_extra_tests;

#[cfg(test)]
#[path = "../tests/unit/root_commands_session_binding.rs"]
mod commands_session_binding_tests;

fn workspace_session_notice(
    state: Option<&dustterm_application::workspace::WorkspaceSessionLoad>,
    error: Option<&str>,
) -> Option<SharedString> {
    use dustterm_application::workspace::{WorkspaceSessionInvalidReason, WorkspaceSessionLoad};

    if let Some(error) = error {
        return Some(crate::locale::text(format!(
            "Reading the workspace failed; the original data was not changed: {error}"
        )));
    }
    match state? {
        WorkspaceSessionLoad::Missing => None,
        WorkspaceSessionLoad::Loaded { .. } => None,
        WorkspaceSessionLoad::Invalid { reason } => {
            let reason = match reason {
                WorkspaceSessionInvalidReason::MalformedJson => "JSON format error",
                WorkspaceSessionInvalidReason::InvalidRoot => "The root structure is invalid",
                WorkspaceSessionInvalidReason::InvalidSchema => "A required field or the layout is invalid",
                WorkspaceSessionInvalidReason::CredentialMaterial => "Contains credential content that must not be saved",
            };
            Some(crate::locale::text(format!(
                "The workspace file is invalid ({reason}); the original data was not changed."
            )))
        }
        WorkspaceSessionLoad::Unsupported { version } => {
            Some(format!("This version does not support workspace version v{version}; the original data was not changed.").into())
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/root_workspace_ui.rs"]
mod workspace_ui_tests;
