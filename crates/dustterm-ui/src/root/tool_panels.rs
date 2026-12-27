//! Creates the tool panels and avoids conflicts with the workspace.

use std::path::PathBuf;

use gpui_kit::{
    AnyElement, AnyView, AppContext as _, Context, Entity, FocusHandle, KeyDownEvent, Window,
    component::WindowExt as _, div, prelude::*, px,
};
use dustterm_application::{
    platform::external_launch::ExternalTargetLease,
    preferences::{ToolRailPanelPlacement, ToolRailSettings, ToolRailToolId},
    sessions::UiSessionBinding,
    transfers::TransferOrigin,
};
use dustterm_domain::{
    files::FileEndpoint,
    identity::{HostId, TabId},
};

use crate::{
    features::commands::SnippetHostMoveRequested,
    features::operations::{OperationsEvent, OperationsSection, OperationsView},
    panels::tools::{ProjectionTicket, ToolContext, ToolProjection, ToolScope},
    theme::ThemeTokens,
};

use crate::features::operations::{
    ActiveOperationsPaneTarget, ToolRailOperationTarget, resolve_tool_rail_operation_target,
};

use super::{
    AppServices, CenterPanel, RootView, SessionOwner, SessionTarget, WorkspaceTargetRef,
    keybinding_focus,
    keybindings::KeybindingFocusScope,
    logical_input_modal_blocked,
    workbench::{
        ToolRailLayout, ToolRailPanelSlots, WorkbenchToolPanelRenderers, WorkbenchToolPanels,
        attached_dock_default_width, focused_workspace_pane,
    },
    workspace_runtime::RuntimePanePhase,
};

pub(super) struct ToolRailPlacementFocusIntent {
    tool: ToolRailToolId,
    navigation_generation: u64,
    expected_focus: FocusHandle,
}

struct SnippetHostFocusIntent {
    target: SnippetHostMoveRequested,
    commands: Entity<crate::features::commands::CommandsView>,
    search_focus: FocusHandle,
    expected_focus: FocusHandle,
    navigation_generation: u64,
    focus_generation: u64,
}

impl RootView {

    fn active_operations_pane_target(&self) -> ActiveOperationsPaneTarget {
        if !center_preserves_terminal_file_context(self.center_panel) {
            return ActiveOperationsPaneTarget::Absent;
        }
        let Some(controller) = self.workspace_controller.as_ref() else {
            return ActiveOperationsPaneTarget::Absent;
        };
        let snapshot = controller.snapshot();
        let Some(tab_id) = snapshot.active_tab_id.as_ref() else {
            return ActiveOperationsPaneTarget::Absent;
        };
        let Some(tab) = snapshot.terminal_tabs.iter().find(|tab| tab.id() == tab_id) else {
            return ActiveOperationsPaneTarget::Unavailable;
        };
        let Some(layout) = tab.terminal_layout() else {
            return ActiveOperationsPaneTarget::Absent;
        };
        if snapshot
            .focused_pane_id
            .as_ref()
            .is_none_or(|pane_id| !layout.contains_pane(pane_id))
        {
            return ActiveOperationsPaneTarget::Unavailable;
        }
        match self
            .active_terminal_files_target()
            .map(|(endpoint, _, _)| endpoint)
        {
            Some(FileEndpoint::Local { .. }) => ActiveOperationsPaneTarget::Local,
            Some(FileEndpoint::Remote { host_id, .. }) => ActiveOperationsPaneTarget::Ssh(host_id),
            _ => ActiveOperationsPaneTarget::Unavailable,
        }
    }

    fn tool_rail_operation_target(&self) -> ToolRailOperationTarget {
        resolve_tool_rail_operation_target(
            self.active_operations_pane_target(),
            self.selected_host_id.clone(),
        )
    }

    fn remember_tool_rail_placement_focus(
        &mut self,
        tool: ToolRailToolId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear_pending_pane_focus();
        let navigation_generation = self.pane_focus_intent_generation;
        let Some(expected_focus) = window.focused(cx) else {
            return;
        };
        self.pending_tool_rail_placement_focus = Some(ToolRailPlacementFocusIntent {
            tool,
            navigation_generation,
            expected_focus,
        });
        cx.defer_in(window, move |root, window, cx| {
            if !root
                .pending_tool_rail_placement_focus
                .as_ref()
                .is_some_and(|intent| {
                    intent.tool == tool && intent.navigation_generation == navigation_generation
                })
            {
                return;
            }
            if navigation_generation != root.pane_focus_intent_generation
                || root.tool_panel_overlay_focus_is_blocked(window, cx)
            {
                root.pending_tool_rail_placement_focus = None;
                return;
            }
            if let Some(expected_focus) = window.focused(cx) {
                if let Some(intent) = root.pending_tool_rail_placement_focus.as_mut() {
                    intent.expected_focus = expected_focus;
                }
            } else {
                root.pending_tool_rail_placement_focus = None;
            }
        });
    }

    pub(super) fn complete_tool_rail_placement_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(intent) = self.pending_tool_rail_placement_focus.as_ref() else {
            return;
        };
        let tool = intent.tool;
        let navigation_generation = intent.navigation_generation;
        cx.on_next_frame(window, move |root, window, cx| {
            if !root
                .pending_tool_rail_placement_focus
                .as_ref()
                .is_some_and(|intent| {
                    intent.tool == tool && intent.navigation_generation == navigation_generation
                })
            {
                return;
            }
            if navigation_generation != root.pane_focus_intent_generation
                || root
                    .pending_tool_rail_placement_focus
                    .as_ref()
                    .is_none_or(|intent| {
                        window.focused(cx).as_ref() != Some(&intent.expected_focus)
                    })
                || root.tool_panel_overlay_focus_is_blocked(window, cx)
            {
                root.pending_tool_rail_placement_focus = None;
                return;
            }
            cx.on_next_frame(window, move |root, window, cx| {
                if !root
                    .pending_tool_rail_placement_focus
                    .as_ref()
                    .is_some_and(|intent| {
                        intent.tool == tool && intent.navigation_generation == navigation_generation
                    })
                {
                    return;
                }
                let Some(intent) = root.pending_tool_rail_placement_focus.take() else {
                    return;
                };
                let settings = root.current_tool_rail_settings();
                let panels = root.tool_rail_state.project(&settings).panels;
                let center_host_mounted = window.window_handle() == root.window_handle
                    && !root.compact_host_drawer_open
                    && !root.compact_tool_drawer_open
                    && root
                        .focus_handle
                        .contains(&root.compact_drawer_focus_handle, window);
                if center_tool_placement_focus_is_current(
                    navigation_generation,
                    root.pane_focus_intent_generation,
                    window.focused(cx).as_ref() == Some(&intent.expected_focus),
                    panels.center == Some(tool),
                    center_host_mounted,
                    root.tool_panel_overlay_focus_is_blocked(window, cx),
                ) && !root
                    .compact_drawer_focus_handle
                    .contains_focused(window, cx)
                {
                    root.clear_pending_pane_focus();
                    window.focus(&root.compact_drawer_focus_handle, cx);
                }
            });
        });
    }

    pub(super) fn new_files_panel(
        services: &AppServices,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::features::files::FilesPane>> {
        let files = services.files.clone()?;
        let transfers = services.transfers.clone()?;
        let endpoint = services.initial_file_endpoint.clone()?;
        let executor = services.executor.clone();
        let targets = crate::features::files::FileTargetNameLookup::new(
            services.hosts.clone(),
            services.operations.clone(),
        );
        Some(cx.new(|cx| {
            let mut panel = crate::features::files::FilesPane::new(
                files, transfers, executor, targets, endpoint,
            );
            panel.set_interface_density(
                dustterm_application::preferences::InterfaceDensity::Compact,
                cx,
            );
            panel
        }))
    }

    pub(super) fn current_tool_rail_settings(&self) -> ToolRailSettings {
        self.settings_snapshot
            .as_ref()
            .map(|snapshot| snapshot.tool_rail.clone())
            .unwrap_or_default()
    }

    pub(super) fn tool_context(&self, cx: &Context<Self>) -> ToolContext {
        let tab = self
            .workspace_controller
            .as_ref()
            .and_then(|controller| controller.snapshot().active_tab_id.clone());
        let binding = self
            .current_logs_target(cx)
            .map(|target| target.binding().clone());
        ToolContext::new(tab, self.selected_host_id.clone()).with_active_terminal(binding)
    }

    pub(super) fn toggle_tool_rail_panel(
        &mut self,
        tool: ToolRailToolId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_tool_rail_active_tab();
        self.pending_tool_rail_placement_focus = None;
        let settings = self.current_tool_rail_settings();
        let before = self.tool_rail_state.project(&settings);

        if tool == ToolRailToolId::Snippets
            && (!contains_tool(before.panels, tool)
                || (before.panels.attached == Some(tool) && self.right_dock_collapsed))
            && !self.return_workspace_before_snippets_rail(window, cx)
        {
            return;
        }

        if before.panels.attached == Some(tool) && self.right_dock_collapsed {
            self.right_dock_collapsed = false;
            if tool == ToolRailToolId::Sftp {
                self.try_bind_files_from_active_terminal(cx);
            }
            cx.notify();
            return;
        }

        self.tool_rail_state.toggle(&settings, tool);
        let after = self.tool_rail_state.project(&settings);
        if before.panels.attached != after.panels.attached {
            let next_default = after
                .panels
                .attached
                .map(|next_tool| self.current_attached_default_width(next_tool));
            self.tool_rail_state
                .set_attached_tool(after.panels.attached, next_default);
            self.prepare_attached_dock_width_restore(after.panels.attached);
        }
        if after.panels.attached == Some(tool) {
            self.right_dock_collapsed = false;
        }
        if tool == ToolRailToolId::Snippets
            && contains_tool(after.panels, tool)
            && let Some(commands) = self.commands_view.clone()
        {
            commands.update(cx, |commands, cx| commands.select_snippets(cx));
        }
        if tool == ToolRailToolId::Sftp && contains_tool(after.panels, tool) {
            self.try_bind_files_from_active_terminal(cx);
        }
        if contains_tool(before.panels, tool) && !contains_tool(after.panels, tool) {
            self.focus_workspace_after_hiding_tool_panel(window, cx);
        } else if center_tool_panel_focus_on_open(
            before.panels,
            after.panels,
            tool,
            self.tool_panel_overlay_focus_is_blocked(window, cx),
        ) {
            self.remember_tool_rail_placement_focus(tool, window, cx);
            self.complete_tool_rail_placement_focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn tool_panel_overlay_focus_is_blocked(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> bool {
        self.tool_panel_focus_is_blocked_except_snippet_editor(window, cx, false)
    }

    pub(super) fn tool_panel_focus_is_blocked_except_snippet_editor(
        &self,
        window: &Window,
        cx: &Context<Self>,
        allow_snippet_editor: bool,
    ) -> bool {
        let snippet_editor_owns_focus = allow_snippet_editor
            && self.snippet_editor_modal_open
            && window.focused(cx).is_some_and(|focused| {
                focused == self.snippet_editor_modal_focus_handle
                    || self
                        .snippet_editor_modal_focus_handle
                        .contains(&focused, window)
            });
        let window_active = window.is_window_active();
        !window_active
            || window.has_active_prompt()
            || self.host_shutdown_requested
            || self.connection_prompt_modal_open
            || self.split_target_picker.read(cx).is_open()
            || logical_input_modal_blocked(
                self.connections_modal_is_active(),
                self.snippet_editor_modal_open && !snippet_editor_owns_focus,
                self.root_confirmation_owner.is_some(),
                self.pending_quit_intent.is_some() || self.quit_ready_intent.is_some(),
            )
            || (keybinding_focus::classify_focus_scope(&window.context_stack(), false)
                == KeybindingFocusScope::Modal
                && !snippet_editor_owns_focus)
    }

    pub(super) fn dismiss_center_tool_panel(
        &mut self,
        rendered_tool: ToolRailToolId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.current_tool_rail_settings();
        let panels = self.tool_rail_state.project(&settings).panels;
        if center_tool_panel_close_is_current(
            rendered_tool,
            panels,
            self.tool_rail_rendered_compact.0,
            self.tool_panel_overlay_focus_is_blocked(window, cx),
        ) {
            self.toggle_tool_rail_panel(rendered_tool, window, cx);
        }
    }

    pub(super) fn dismiss_compact_drawer(
        &mut self,
        rendered_tool: Option<ToolRailToolId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !compact_drawer_close_is_current(
            rendered_tool,
            self.tool_rail_rendered_compact,
            (self.compact_host_drawer_open, self.compact_tool_drawer_open),
            self.tool_panel_overlay_focus_is_blocked(window, cx),
        ) {
            return;
        }
        if let Some(tool) = rendered_tool {
            let settings = self.current_tool_rail_settings();
            let before = self.tool_rail_state.project(&settings).panels;
            if !self.tool_rail_state.close(&settings, tool) {
                return;
            }
            let after = self.tool_rail_state.project(&settings).panels;
            if before.attached != after.attached {
                let next_default = after
                    .attached
                    .map(|next_tool| self.current_attached_default_width(next_tool));
                self.tool_rail_state
                    .set_attached_tool(after.attached, next_default);
                self.prepare_attached_dock_width_restore(after.attached);
            }
        }
        self.clear_pending_pane_focus();
        self.pending_tool_rail_placement_focus = None;
        self.close_compact_drawer(window, cx);
    }

    pub(super) fn handle_center_tool_panel_key_down(
        &mut self,
        rendered_tool: ToolRailToolId,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.current_tool_rail_settings();
        let panels = self.tool_rail_state.project(&settings).panels;
        if !self.tool_rail_rendered_compact.0
            && let Some(tool) = center_tool_panel_escape_target(
                &event.keystroke.key,
                rendered_tool,
                panels,
                self.compact_drawer_focus_handle
                    .contains_focused(window, cx),
                self.tool_panel_overlay_focus_is_blocked(window, cx),
            )
        {
            cx.stop_propagation();
            self.dismiss_center_tool_panel(tool, window, cx);
        }
    }

    pub(super) fn handle_docked_tool_panel_key_down(
        &mut self,
        placement: ToolRailPanelPlacement,
        rendered_tool: ToolRailToolId,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let settings = self.current_tool_rail_settings();
        let panels = self.tool_rail_state.project(&settings).panels;
        if let Some(tool) = docked_tool_panel_escape_target(
            &event.keystroke.key,
            rendered_tool,
            placement,
            panels,
            self.tool_rail_rendered_compact.0,
            self.right_dock_collapsed,
            self.tool_panel_overlay_focus_is_blocked(window, cx),
        ) {
            cx.stop_propagation();
            self.toggle_tool_rail_panel(tool, window, cx);
        }
    }

    pub(super) fn handle_compact_drawer_key_down(
        &mut self,
        rendered_tool: Option<ToolRailToolId>,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if compact_drawer_escape_is_current(
            &event.keystroke.key,
            rendered_tool,
            self.tool_rail_rendered_compact,
            (self.compact_host_drawer_open, self.compact_tool_drawer_open),
            self.compact_drawer_focus_handle
                .contains_focused(window, cx),
            self.tool_panel_overlay_focus_is_blocked(window, cx),
        ) {
            cx.stop_propagation();
            self.dismiss_compact_drawer(rendered_tool, window, cx);
        }
    }

    fn focus_workspace_after_hiding_tool_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.has_active_prompt()
            || logical_input_modal_blocked(
                self.connections_modal_is_active(),
                self.snippet_editor_modal_open,
                self.root_confirmation_owner.is_some(),
                self.pending_quit_intent.is_some(),
            )
            || keybinding_focus::classify_focus_scope(&window.context_stack(), false)
                == KeybindingFocusScope::Modal
        {
            return;
        }

        self.clear_pending_pane_focus();
        if self.center_panel == CenterPanel::Terminal {
            let target = self.workspace_controller.as_ref().and_then(|controller| {
                let snapshot = controller.snapshot();
                Some((
                    snapshot.active_tab_id.clone()?,
                    focused_workspace_pane(snapshot)?,
                ))
            });
            if let Some((tab_id, pane_id)) = target {
                self.request_workspace_pane_focus(tab_id, pane_id, window, cx);
                return;
            }
        }

        self.set_reported_focus_session(None, cx);
        let editor_focused = self.center_panel == CenterPanel::Editor
            && self.file_editor_workspace.clone().is_some_and(|editor| {
                editor.update(cx, |workspace, cx| {
                    workspace.focus_active_editor(window, cx)
                })
            });
        if !editor_focused {
            window.focus(&self.focus_handle, cx);
        }
        self.cancel_unfocused_pane_compositions(window, cx);
    }

    fn active_terminal_files_target(
        &self,
    ) -> Option<(FileEndpoint, Option<ExternalTargetLease>, UiSessionBinding)> {
        if !center_preserves_terminal_file_context(self.center_panel) {
            return None;
        }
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
        let binding = &self.pane_input_handlers.get(session_id)?.binding;
        if !ui_binding_matches_pane(binding, session_id, tab_id, pane_id) {
            return None;
        }
        if let Some(lease) = pane.external_lease.as_ref()
            && !matches!(
                pane.target.as_ref(),
                Some(SessionTarget::Ssh(ssh)) if &ssh.host_id == lease.host_id()
            )
        {
            return None;
        }
        let target = pane.target.as_ref()?;
        let current_cwd = pane
            .current_working_directory
            .as_deref()
            .or(pane.persisted.current_cwd.as_deref());
        let endpoint = match target {
            SessionTarget::Ssh(_) => ssh_files_endpoint(
                target,
                pane.persisted.target.as_ref(),
                pane.persisted.remote_host_id.as_ref(),
                current_cwd,
                pane.persisted.cwd.as_deref(),
            )?,
            SessionTarget::Local(_) => local_files_endpoint(
                target,
                pane.persisted.target.as_ref(),
                pane.persisted.remote_host_id.as_ref(),
                pane.persisted.profile_id.as_deref(),
                current_cwd,
                pane.persisted.cwd.as_deref(),
                self.services.initial_file_endpoint.as_ref(),
            )?,
            _ => return None,
        };
        let lease = pane.external_lease.clone();
        Some((endpoint, lease, binding.clone()))
    }

    pub(super) fn active_file_browser_target(
        &self,
    ) -> Option<(FileEndpoint, Option<ExternalTargetLease>)> {
        if self.center_panel != CenterPanel::Editor {
            return None;
        }
        let tab_id = self
            .workspace_controller
            .as_ref()?
            .snapshot()
            .active_tab_id
            .as_ref()?;
        self.workspace_files.file_browser_target(tab_id)
    }

    pub(super) fn try_bind_files_from_active_terminal(&mut self, cx: &mut Context<Self>) {
        if !self.tab_tool_contents_are_current() {
            return;
        }
        let (endpoint, lease, binding, origin) = self
            .active_terminal_files_target()
            .map(|(endpoint, lease, binding)| {
                let origin = match &binding.owner {
                    SessionOwner::Ui { pane_id, .. } => {
                        Some(TransferOrigin::TerminalPane(pane_id.clone()))
                    }
                    _ => None,
                };
                (Some(endpoint), lease, Some(binding), origin)
            })
            .or_else(|| {
                let (endpoint, lease) = self.active_file_browser_target()?;
                let tab_id = self
                    .workspace_controller
                    .as_ref()?
                    .snapshot()
                    .active_tab_id
                    .clone()?;
                Some((
                    Some(endpoint),
                    lease,
                    None,
                    Some(TransferOrigin::WorkspaceFile(tab_id)),
                ))
            })
            .unwrap_or((None, None, None, None));
        let workspace_origins = match origin.as_ref() {
            Some(TransferOrigin::WorkspaceFile(id)) => {
                Some(self.workspace_files.host_transfer_origins(id))
            }
            _ => None,
        };
        if let Some(files) = self.sftp_panel.clone() {
            let right_browser_context = match origin.as_ref() {
                Some(TransferOrigin::WorkspaceFile(id)) => {
                    self.workspace_files.take_right_browser_context(id)
                }
                _ => None,
            };
            files.update(cx, move |files, cx| {
                files.set_transfer_origin(origin.clone(), cx);
                match (origin, endpoint) {
                    (Some(TransferOrigin::WorkspaceFile(workspace_id)), Some(endpoint)) => {
                        if let Some(snapshot) = right_browser_context
                            && !files.restore_file_browser_context(snapshot, cx)
                        {
                            tracing::debug!("The target side panel already has state or the snapshot is invalid; this handover was dropped");
                        }
                        files.set_file_workspace_target(workspace_id, endpoint, lease, cx);
                        if let Some(origins) = workspace_origins {
                            files.set_transfer_query_scope(
                                dustterm_application::transfers::TransferQueryScope::origins(
                                    origins,
                                ),
                                cx,
                            );
                        }
                    }
                    (_, endpoint) => {
                        files.set_current_terminal_target(endpoint, lease, binding, cx)
                    }
                }
            });
        }
    }

    pub(super) fn remap_tool_rail_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_tool_rail_active_tab();
        let settings = self.current_tool_rail_settings();
        let previous_tool = self.tool_rail_state.attached_tool();
        let layout = self.tool_rail_state.project(&settings);
        if previous_tool != layout.panels.attached {
            let next_default = layout
                .panels
                .attached
                .map(|next_tool| self.current_attached_default_width(next_tool));
            self.tool_rail_state
                .set_attached_tool(layout.panels.attached, next_default);
            self.prepare_attached_dock_width_restore(layout.panels.attached);
        }
        self.reconcile_snippets_host(window, cx);
        cx.notify();
    }

    pub(super) fn record_user_attached_width(
        &mut self,
        tool: ToolRailToolId,
        width: gpui_kit::Pixels,
        cx: &mut Context<Self>,
    ) {
        let Some(content) = super::workbench::workbench_content_dimension(
            width,
            super::workbench::RESIZABLE_EDGE_GUTTER,
            130,
            1_360,
        ) else {
            return;
        };
        if self.right_dock_collapsed || !self.tool_rail_state.remember_user_resize(tool, width) {
            return;
        }

        self.workbench_layout_restore_generation =
            self.workbench_layout_restore_generation.wrapping_add(1);
        self.workbench_dock_restore_pending = false;
        self.workbench_dock_restore_width = None;
        if self.window_role == super::WindowRole::Primary {
            let mut layout = self.current_workbench_layout_intent();
            if self.tool_rail_state.attached_width(tool).is_some() {
                for shared_tool in [
                    ToolRailToolId::Sftp,
                    ToolRailToolId::Containers,
                    ToolRailToolId::Snippets,
                    ToolRailToolId::Tmux,
                    ToolRailToolId::Ports,
                    ToolRailToolId::System,
                    ToolRailToolId::Logs,
                ] {
                    layout.dock_panel_widths.insert(shared_tool, content);
                }
            } else {
                layout.dock_panel_widths.clear();
            }
            self.request_workbench_layout_intent(layout, cx);
        } else {
            self.secondary_workbench_layout_customized = true;
        }
        cx.notify();
    }

    pub(super) fn current_attached_default_width(&self, _tool: ToolRailToolId) -> gpui_kit::Pixels {
        attached_dock_default_width(self.tool_rail_state.viewport_width())
    }

    pub(super) fn prepare_attached_dock_width_restore(&mut self, tool: Option<ToolRailToolId>) {
        self.workbench_layout_restore_generation =
            self.workbench_layout_restore_generation.wrapping_add(1);
        if let Some(tool) = tool {
            let default = self.current_attached_default_width(tool);
            self.workbench_dock_restore_width =
                Some(self.tool_rail_state.attached_width(tool).unwrap_or(default));
            self.workbench_dock_restore_pending = true;
        } else {
            self.workbench_dock_restore_width = None;
            self.workbench_dock_restore_pending = false;
        }
    }

    pub(super) fn sync_tool_rail_active_tab(&mut self) {
        let (active_tab_id, live_tab_ids) = self
            .workspace_controller
            .as_ref()
            .map(|controller| {
                let snapshot = controller.snapshot();
                (
                    snapshot.active_tab_id.clone(),
                    snapshot
                        .terminal_tabs
                        .iter()
                        .map(|tab| tab.id().clone())
                        .collect::<Vec<TabId>>(),
                )
            })
            .unwrap_or_default();
        if let Some(collapsed) = self.tool_rail_state.activate_tab(
            active_tab_id,
            &live_tab_ids,
            self.right_dock_collapsed,
        ) {
            self.right_dock_collapsed = collapsed;
        }
    }

    fn project_tool_rail(&mut self, cx: &Context<Self>) -> (ToolRailLayout, ToolContext) {
        let settings = self.current_tool_rail_settings();
        self.sync_tool_rail_active_tab();
        let previous_tool = self.tool_rail_state.attached_tool();
        let mut layout = self.tool_rail_state.project(&settings);
        let context = self.tool_context(cx);
        for slot in [
            &mut layout.panels.attached,
            &mut layout.panels.left,
            &mut layout.panels.top,
            &mut layout.panels.bottom,
            &mut layout.panels.center,
        ] {
            if slot.is_some_and(|tool| {
                !self.tool_instances.is_applicable(tool, &context)
            }) {
                *slot = None;
            }
        }
        if previous_tool != layout.panels.attached {
            let next_default = layout
                .panels
                .attached
                .map(|tool| self.current_attached_default_width(tool));
            self.tool_rail_state
                .set_attached_tool(layout.panels.attached, next_default);
            self.prepare_attached_dock_width_restore(layout.panels.attached);
        }
        (layout, context)
    }

    fn projection_for_layout(
        &mut self,
        layout: &ToolRailLayout,
        context: &ToolContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ToolProjection {
        let window_active = window.is_window_active();

        let visible = [
            layout.panels.attached,
            layout.panels.left,
            layout.panels.top,
            layout.panels.bottom,
            layout.panels.center,
        ]
        .into_iter()
        .flatten()
        .filter(|tool| {
            self.tool_instances.is_applicable(*tool, context)
                && super::workbench::tool_rail_panel_mounted(self, layout.panels, *tool, window, cx)
        })
        .collect();
        ToolProjection {
            context: context.clone(),
            visible,
            window_active,
        }
    }

    pub(super) fn sync_tool_projection_before_first_draw(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reconcile_tab_tool_contents(window, cx);
        if !self.tab_tool_contents_are_current() {
            return;
        }
        let (layout, context) = self.project_tool_rail(cx);
        let projection = self.projection_for_layout(&layout, &context, window, cx);
        let ticket = self.tool_instances.stage_projection(projection.clone());
        self.apply_tool_projection(ticket, projection, window, cx);
    }

    pub(super) fn workbench_tool_panels(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> WorkbenchToolPanels {
        let (layout, context) = self.project_tool_rail(cx);
        let theme = ThemeTokens::current(window, cx);
        let projection = self.projection_for_layout(&layout, &context, window, cx);
        let window_active = projection.window_active;
        let test_visible_tools = cfg!(test).then(|| projection.visible.clone());
        let ticket = self.tool_instances.stage_projection(projection.clone());
        cx.defer_in(window, move |root, window, cx| {
            root.apply_tool_projection(ticket, projection, window, cx);
        });

        let mut renderers = WorkbenchToolPanelRenderers::default();
        for tool in self.tool_instances.registered_tools() {
            let mounted = self
                .tool_instances
                .view_for_mount(tool, &context, window_active);
            if cfg!(test)
                && mounted.is_none()
                && test_visible_tools
                    .as_ref()
                    .is_some_and(|visible| visible.contains(&tool))
            {
                self.tool_instances.note_unavailable_fallback_render();
            }
            let renderer = mounted.map_or_else(
                || tool_unavailable_renderer(tool, theme),
                |view| view.into_any_element(),
            );
            renderers.insert(tool, renderer);
        }

        WorkbenchToolPanels { layout, renderers }
    }

    fn apply_tool_projection(
        &mut self,
        ticket: ProjectionTicket,
        projection: ToolProjection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.tool_instances.projection_is_current(ticket) {
            return;
        }
        let needs_attempt = self.tool_instances.projection_lifecycle_needs_attempt(ticket);
        let mut did_attempt = false;
        if needs_attempt {
            self.tool_instances
                .mark_projection_lifecycle_attempted(ticket);
            did_attempt = true;
            for (tool, section) in [
                (ToolRailToolId::Containers, OperationsSection::Containers),
                (ToolRailToolId::Tmux, OperationsSection::Tmux),
                (ToolRailToolId::Ports, OperationsSection::PortForwards),
                (ToolRailToolId::System, OperationsSection::ServerInfo),
            ] {
                if projection.visible.contains(&tool) {
                    let _ = self.ensure_operations_panel(tool, section, window, cx);
                }
            }
            if projection.visible.contains(&ToolRailToolId::Sftp) {
                self.ensure_sftp_panel(window, cx);
            }
        }
        let previous_mounts = projection
            .visible
            .iter()
            .map(|tool| {
                self.tool_instances
                    .view_for_mount(*tool, &projection.context, projection.window_active)
                    .map(|view| view.entity_id())
            })
            .collect::<Vec<_>>();
        let changed = self.refresh_builtin_tool_instances(&projection, window, cx);
        if projection.visible.contains(&ToolRailToolId::Sftp) {
            self.try_bind_files_from_active_terminal(cx);
        }
        self.refresh_operations_panel_targets(cx);
        self.sync_shared_panel_activity(&projection.visible, projection.window_active, window, cx);
        if did_attempt {
            if !self.tool_instances.projection_is_current(ticket) {
                return;
            }
            match self.tool_instances.sync_visibility(
                &projection.context,
                &projection.visible,
                projection.window_active,
                cx,
            ) {
                Ok(()) => {
                    if self
                        .status
                        .as_ref()
                        .is_some_and(|status| {
                            status.contains("status not confirmed")
                                || status.contains("stan niepotwierdzony")
                        })
                    {
                        self.status = None;
                    }
                }
                Err(error) => {
                    let unconfirmed = self
                        .tool_instances
                        .unconfirmed_tools()
                        .into_iter()
                        .map(|tool| tool.as_str().to_owned())
                        .collect::<Vec<_>>()
                        .join(", ");
                    let subject = if unconfirmed.is_empty() {
                        "Tools".to_owned()
                    } else {
                        format!("Tool {unconfirmed}")
                    };
                    self.status = Some(
                        crate::locale::text(format!(
                            "{subject} status not confirmed: {error}; reopen the tool to retry"
                        )),
                    );
                }
            }
        }
        let mounts_changed = projection
            .visible
            .iter()
            .map(|tool| {
                self.tool_instances
                    .view_for_mount(*tool, &projection.context, projection.window_active)
                    .map(|view| view.entity_id())
            })
            .ne(previous_mounts);
        if did_attempt || changed || mounts_changed {
            cx.notify();
        }
    }

    fn refresh_builtin_tool_instances(
        &mut self,
        projection: &ToolProjection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.tab_tool_contents_are_current()
            || self.tab_tool_contents_tab_id.as_ref() != projection.context.active_tab()
        {
            return false;
        }
        let operation = |tool| {
            self.tool_rail_operations_views
                .get(&tool)
                .cloned()
                .map(AnyView::from)
        };
        let entries: [(ToolRailToolId, ToolScope, Option<AnyView>); 7] = [
            (
                ToolRailToolId::Sftp,
                ToolScope::Tab,
                self.sftp_panel.clone().map(AnyView::from),
            ),
            (
                ToolRailToolId::Snippets,
                ToolScope::Tab,
                self.commands_view.clone().map(AnyView::from),
            ),
            (
                ToolRailToolId::Tmux,
                ToolScope::Tab,
                operation(ToolRailToolId::Tmux),
            ),
            (
                ToolRailToolId::Ports,
                ToolScope::Tab,
                operation(ToolRailToolId::Ports),
            ),
            (
                ToolRailToolId::System,
                ToolScope::Tab,
                operation(ToolRailToolId::System),
            ),
            (
                ToolRailToolId::Logs,
                ToolScope::Tab,
                self.logs_view.clone().map(AnyView::from),
            ),
            (
                ToolRailToolId::Containers,
                ToolScope::Window,
                operation(ToolRailToolId::Containers),
            ),
        ];
        let mut changed = false;
        for (tool, scope, view) in entries {
            match self
                .tool_instances
                .set_builtin_view(tool, scope, view, &projection.context)
            {
                Ok(updated) => changed |= updated,
                Err(error) => {
                    self.status = Some(format!("Tool {} could not be prepared: {error}", tool.as_str()).into())
                }
            }
            if projection.visible.contains(&tool)
                && self.tool_instances.phase(tool, &projection.context).is_none()
            {
                match self
                    .tool_instances
                    .ensure(tool, &projection.context, window, cx)
                {
                    Ok(()) => changed = true,
                    Err(error) => {
                        self.status =
                            Some(format!("Tool {} could not be opened: {error}", tool.as_str()).into())
                    }
                }
            }
        }
        if changed
            && let Err(error) = self.tool_instances.sync_visibility(
                &projection.context,
                &projection.visible,
                projection.window_active,
                cx,
            )
        {
            self.status = Some(format!("Synchronizing the tool state failed: {error}").into());
        }
        changed
    }

    pub(super) fn ensure_sftp_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sftp_panel.is_some() {
            return;
        }
        let panel = Self::new_files_panel(&self.services, cx);
        if let Some(panel) = panel.as_ref() {
            let density = super::preferences::current_interface_density(self);
            let preferred_view_mode = self.preferred_files_view_mode;
            panel.update(cx, |panel, cx| {
                panel.set_compact_layout(true, cx);
                panel.set_interface_density(density, cx);
                panel.set_file_view_mode(preferred_view_mode, cx);
            });
        }
        let subscriptions = panel
            .as_ref()
            .map(|panel| Self::subscribe_files_pane_events(panel, window, cx));
        self.sftp_panel = panel;
        self._sftp_panel_subscriptions = subscriptions;
    }

    pub(super) fn snippets_mounted_in_tool_rail(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let settings = self.current_tool_rail_settings();
        let panels = self.tool_rail_state.project(&settings).panels;
        super::workbench::tool_rail_panel_mounted(
            self,
            panels,
            ToolRailToolId::Snippets,
            window,
            cx,
        )
    }

    pub(super) fn release_snippets_tool_rail(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_tool_rail_active_tab();
        let settings = self.current_tool_rail_settings();
        let before = self.tool_rail_state.project(&settings).panels;
        if !self
            .tool_rail_state
            .close(&settings, ToolRailToolId::Snippets)
        {
            return;
        }
        let after = self.tool_rail_state.project(&settings).panels;
        if before.attached != after.attached {
            let next_default = after
                .attached
                .map(|tool| self.current_attached_default_width(tool));
            self.tool_rail_state
                .set_attached_tool(after.attached, next_default);
            self.prepare_attached_dock_width_restore(after.attached);
        }
        if self.compact_tool_drawer_open
            && self.tool_rail_rendered_compact.1 == Some(ToolRailToolId::Snippets)
        {
            self.close_compact_drawer_for_center_navigation(window, cx);
        }
        cx.notify();
    }

    pub(super) fn reconcile_snippets_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_tool_rail_active_tab();
        if self.center_panel != CenterPanel::Commands || self.commands_view.is_none() {
            return;
        }
        let settings = self.current_tool_rail_settings();
        let panels = self.tool_rail_state.project(&settings).panels;
        if !contains_tool(panels, ToolRailToolId::Snippets) {
            return;
        }
        if !self.snippet_editor_modal_open
            && super::workbench::tool_rail_panel_mounted(
                self,
                panels,
                ToolRailToolId::Snippets,
                window,
                cx,
            )
        {
            self.restore_workspace_for_snippets_rail(window, cx);
        } else {
            self.release_snippets_tool_rail(window, cx);
        }
    }

    pub(super) fn return_workspace_before_snippets_rail(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.center_panel != CenterPanel::Commands {
            return true;
        }
        if self.connections_modal_is_active() {
            return false;
        }
        self.restore_workspace_for_snippets_rail(window, cx);
        self.center_panel != CenterPanel::Commands
    }

    fn restore_workspace_for_snippets_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active_tab = self.workspace_controller.as_ref().and_then(|controller| {
            let snapshot = controller.snapshot();
            snapshot.active_tab_id.as_ref().and_then(|id| {
                snapshot
                    .terminal_tabs
                    .iter()
                    .any(|tab| tab.id() == id)
                    .then(|| id.clone())
            })
        });
        if let Some(tab_id) = active_tab {
            self.activate_workspace_tab_surface(&tab_id, false, window, cx);
        } else {
            self.center_panel = CenterPanel::Terminal;
            self.clear_pending_pane_focus();
            self.clear_keybinding_chord();
            self.pending_key_commits.clear();
            self.set_reported_focus_session(None, cx);
            self.refresh_commands_session(cx);
            self.refresh_workspace_views(cx);
            self.request_visible_workspace_snapshots(cx);
            self.refresh_active_suggestion_context(cx);
            self.cancel_unfocused_pane_compositions(window, cx);
            cx.notify();
        }
    }

    pub(super) fn move_snippets_host(
        &mut self,
        target: SnippetHostMoveRequested,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> dustterm_application::AppResult<()> {
        use dustterm_application::AppError;

        if !self.tab_tool_contents_are_current() {
            return Err(AppError::conflict("The snippet view of the current tab is not ready"));
        }
        if self.commands_view.is_none() {
            return Err(AppError::not_found("The snippet service is not configured"));
        }
        if self.tool_panel_overlay_focus_is_blocked(window, cx) {
            return Err(AppError::conflict("Finish the current action before moving snippets"));
        }
        self.sync_tool_rail_active_tab();
        match target {
            SnippetHostMoveRequested::ToolRail => {
                if self.center_panel != CenterPanel::Commands {
                    return Err(AppError::conflict("Snippets are no longer in the workspace"));
                }
                if !self.return_workspace_before_snippets_rail(window, cx) {
                    return Err(AppError::conflict("The current workspace could not be restored"));
                }
                self.ensure_tool_panel_visible(ToolRailToolId::Snippets, window, cx);
                if self.tool_rail_rendered_compact.0 && !self.compact_tool_drawer_open {
                    self.show_compact_tool_panel(ToolRailToolId::Snippets, window, cx);
                }
                if self.center_panel == CenterPanel::Commands
                    || !self.snippets_mounted_in_tool_rail(window, cx)
                {
                    return Err(AppError::conflict("The snippets tool could not be moved to the toolbar"));
                }
            }
            SnippetHostMoveRequested::Center => {
                if self.center_panel == CenterPanel::Commands
                    || !self.snippets_mounted_in_tool_rail(window, cx)
                {
                    return Err(AppError::conflict("Snippets are no longer in the toolbar"));
                }
                self.set_center_panel(CenterPanel::Commands, window, cx);
                if self.center_panel != CenterPanel::Commands {
                    return Err(AppError::conflict("The snippets page could not be moved to the workspace"));
                }
            }
        }
        self.open_snippets_content(window, cx);
        let Some(commands) = self.commands_view.clone() else {
            return Err(AppError::not_found("The snippet service is not configured"));
        };
        if commands.update(cx, |commands, cx| commands.focus_snippets(window, cx))
            && let Some(search_focus) = window.focused(cx)
        {
            self.pending_tool_rail_placement_focus = None;
            self.clear_pending_pane_focus();
            let expected_focus =
                if target == SnippetHostMoveRequested::ToolRail && self.compact_tool_drawer_open {
                    self.compact_drawer_focus_handle.clone()
                } else {
                    self.focus_handle.clone()
                };
            window.focus(&expected_focus, cx);
            let intent = SnippetHostFocusIntent {
                target,
                commands,
                search_focus,
                expected_focus,
                navigation_generation: self.surface_navigation_generation,
                focus_generation: self.pane_focus_intent_generation,
            };
            cx.on_next_frame(window, move |root, window, cx| {
                root.complete_snippets_host_focus(intent, 4, false, window, cx);
            });
        }
        Ok(())
    }

    fn complete_snippets_host_focus(
        &mut self,
        intent: SnippetHostFocusIntent,
        remaining_frames: u8,
        rendered_new_host: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.window_handle() != self.window_handle
            || self.surface_navigation_generation != intent.navigation_generation
            || self.pane_focus_intent_generation != intent.focus_generation
            || window.focused(cx).as_ref() != Some(&intent.expected_focus)
            || self.commands_view.as_ref() != Some(&intent.commands)
            || !self.tab_tool_contents_are_current()
            || self.tool_panel_overlay_focus_is_blocked(window, cx)
            || window.has_active_dialog(cx)
        {
            return;
        }
        let target_is_current = match intent.target {
            SnippetHostMoveRequested::Center => self.center_panel == CenterPanel::Commands,
            SnippetHostMoveRequested::ToolRail => {
                self.center_panel != CenterPanel::Commands
                    && self.snippets_mounted_in_tool_rail(window, cx)
            }
        };
        if !target_is_current {
            return;
        }
        if rendered_new_host && self.focus_handle.contains(&intent.search_focus, window) {
            window.focus(&intent.search_focus, cx);
        } else if remaining_frames > 0 {
            cx.on_next_frame(window, move |root, window, cx| {
                root.complete_snippets_host_focus(intent, remaining_frames - 1, true, window, cx);
            });
        }
    }

    pub(super) fn open_snippets_content(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_tool_rail_active_tab();
        self.reconcile_tab_tool_contents(window, cx);
        self.reconcile_snippets_host(window, cx);
        let Some(commands) = self.commands_view.clone() else {
            self.status = Some(crate::locale::text("The snippet editor is unavailable."));
            cx.notify();
            return;
        };
        let focus_blocked = self.tool_panel_overlay_focus_is_blocked(window, cx);
        if self.center_panel == CenterPanel::Commands {
            commands.update(cx, |commands, cx| {
                commands.select_snippets(cx);
                if !focus_blocked {
                    commands.focus_snippets(window, cx);
                }
            });
            return;
        }
        let mounted = self.snippets_mounted_in_tool_rail(window, cx);
        if !mounted {
            let settings = self.current_tool_rail_settings();
            let panels = self.tool_rail_state.project(&settings).panels;
            if contains_tool(panels, ToolRailToolId::Snippets) {
                self.ensure_tool_panel_visible(ToolRailToolId::Snippets, window, cx);
            } else {
                self.set_center_panel(CenterPanel::Commands, window, cx);
            }
        }
        self.cancel_visible_transfer_preparation(cx);
        self.cancel_file_sftp_selections(cx);
        self.surface_navigation_generation = self.surface_navigation_generation.wrapping_add(1);
        commands.update(cx, |commands, cx| {
            commands.select_snippets(cx);
            if !focus_blocked {
                commands.focus_snippets(window, cx);
            }
        });
        cx.notify();
    }

    pub(super) fn refresh_context_panel_projection(&mut self, cx: &mut Context<Self>) {
        let projection = self.context_workspace_projection();
        if let Some(panel) = self.context_panel.clone() {
            panel.update(cx, move |panel, cx| {
                if panel.projection() != &projection {
                    panel.set_projection(projection, cx);
                }
            });
        }
    }

    pub(super) fn refresh_tool_rail_panel_theme(&mut self, cx: &mut Context<Self>) {
        let theme_mode = self.theme_mode;
        let views = self
            .tool_rail_operations_views
            .values()
            .cloned()
            .chain(self.operations_view.iter().cloned())
            .collect::<Vec<_>>();
        for view in views {
            view.update(cx, |view, cx| view.set_theme_mode(theme_mode, cx));
        }
    }

    fn ensure_operations_panel(
        &mut self,
        tool: ToolRailToolId,
        section: OperationsSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<OperationsView>> {
        if let Some(view) = self.tool_rail_operations_views.get(&tool).cloned() {
            return Some(view);
        }
        let operations = self.services.operations.clone()?;
        let executor = self.services.executor.clone();
        let initial_tool_target = self.tool_rail_operation_target();
        let (initial_container_context, initial_ports_container_target) =
            if tool == ToolRailToolId::Containers || tool == ToolRailToolId::Ports {
                let (context, ports_target) = self.current_container_panel_projection();
                (
                    Some(context),
                    (tool == ToolRailToolId::Ports)
                        .then_some(ports_target)
                        .flatten(),
                )
            } else {
                (None, None)
            };
        let view = cx.new(|_| {
            let view = OperationsView::new_panel(operations, executor, section);
            match (
                tool,
                initial_container_context,
                initial_ports_container_target,
            ) {
                (ToolRailToolId::Containers, Some(context), _) => {
                    view.with_initial_container_panel_context(context)
                }
                (ToolRailToolId::Ports, _, Some(target)) => {
                    view.with_initial_ports_container_target(initial_tool_target, target)
                }
                _ => view.with_initial_tool_rail_target(initial_tool_target),
            }
        });
        let theme_mode = self.theme_mode;
        view.update(cx, |view, cx| view.set_theme_mode(theme_mode, cx));
        let subscription = cx.subscribe_in(&view, window, |root, source, event, window, cx| {
            let panes_before = root
                .workspace_runtime
                .panes()
                .map(|(pane_id, _)| pane_id.clone())
                .collect::<Vec<_>>();
            if let OperationsEvent::RootConfirmationChanged = event {
                let is_current = root
                    .tool_rail_operations_views
                    .values()
                    .any(|current| current.entity_id() == source.entity_id());
                if !is_current {
                    return;
                }
                let active = source.read(cx).root_confirmation_active();
                root.sync_operations_root_confirmation(source.clone(), active, window, cx);
            } else if let OperationsEvent::ContainerExecRequested { target, .. } = event {
                let target = target.clone();
                super::operations::handle_operations_event(root, event, source, window, cx);
                if let Some((pane_id, _)) =
                    root.workspace_runtime.panes().find(|(pane_id, pane)| {
                        !panes_before.contains(pane_id)
                            && pane.phase == RuntimePanePhase::RestorePending
                    })
                {
                    root.container_exec_refresh_targets.insert(
                        pane_id.clone(),
                        super::ContainerExecRefreshTarget {
                            operations: source.clone(),
                            host_id: target.host_id,
                            runtime: target.runtime,
                        },
                    );
                }
            } else {
                super::operations::handle_operations_event(root, event, source, window, cx);
            }
        });
        self.tool_rail_operations_views.insert(tool, view.clone());
        self._tool_rail_operations_subscriptions
            .insert(tool, subscription);
        Some(view)
    }

    pub(super) fn refresh_operations_panel_targets(&mut self, cx: &mut Context<Self>) {
        let tools_current = self.tab_tool_contents_are_current();
        let tmux_binding = super::operations::focused_tmux_quickref_binding(self);
        let tmux_attach_binding = super::operations::focused_tmux_attach_binding(self);
        let tmux_current_session_id = super::operations::focused_tmux_current_session_id(self);
        let tmux_current_session_name = super::operations::focused_tmux_current_session_name(self);
        let fixed_target = self.tool_rail_operation_target();
        let (container_context, ports_container_target) = self.current_container_panel_projection();
        let host_display_names = self
            .host_navigation
            .as_ref()
            .map(|navigation| navigation.read(cx).display_names())
            .unwrap_or_default();
        let host_subtitles = self
            .host_navigation
            .as_ref()
            .map(|navigation| navigation.read(cx).endpoint_subtitles())
            .unwrap_or_default();
        if let Some(view) = self.logs_view.clone() {
            view.update(cx, |view, cx| {
                view.set_host_display_names(host_display_names.clone(), cx);
            });
        }
        let views = self
            .tool_rail_operations_views
            .iter()
            .filter(|_| tools_current)
            .map(|(tool, view)| (view.clone(), Some(fixed_target.clone()), Some(*tool)))
            .chain(
                self.operations_view
                    .iter()
                    .cloned()
                    .map(|view| (view, None, None)),
            )
            .collect::<Vec<_>>();
        let selected_host_id = self.selected_host_id.clone();
        for (view, fixed_target, tool) in views {
            view.update(cx, |view, cx| {
                view.set_host_display_names(host_display_names.clone(), cx);
                view.set_host_subtitles(host_subtitles.clone(), cx);
                if tool == Some(ToolRailToolId::Containers) {
                    view.set_container_panel_context(container_context.clone(), cx);
                } else if let Some(target) = fixed_target {
                    if tool == Some(ToolRailToolId::Ports) {
                        view.set_tool_rail_target_with_container_target(
                            target,
                            ports_container_target.clone(),
                            cx,
                        );
                    } else {
                        view.set_tool_rail_target(target, cx);
                    }
                } else {
                    view.set_host_target(selected_host_id.clone(), cx);
                }
                view.set_tmux_quickref_binding(tmux_binding.clone(), cx);
                view.set_tmux_attach_binding(tmux_attach_binding.clone(), cx);
                view.set_tmux_current_session_id(tmux_current_session_id.clone(), cx);
                view.set_tmux_current_session_name(tmux_current_session_name.clone(), cx);
            });
        }
    }

    fn sync_shared_panel_activity(
        &mut self,
        visible_tools: &[ToolRailToolId],
        window_active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(files_pane) = self.sftp_panel.clone() {
            let sftp_active = window_active && visible_tools.contains(&ToolRailToolId::Sftp);
            files_pane.update(cx, |files_pane, cx| {
                files_pane.set_compact_layout(true, cx);
                files_pane.set_active(sftp_active, cx);
            });
        }
        if !self.snippet_editor_modal_open
            && let Some(commands_view) = self.commands_view.clone()
        {
            let compact = visible_tools.contains(&ToolRailToolId::Snippets);
            commands_view.update(cx, |commands_view, cx| {
                commands_view.set_compact_layout(compact, window, cx);
            });
        }
        let operation_views = self
            .tool_rail_operations_views
            .iter()
            .map(|(tool, view)| (*tool, view.clone()))
            .collect::<Vec<_>>();
        for (tool, view) in operation_views {
            let active = window_active && visible_tools.contains(&tool);
            view.update(cx, |view, cx| {
                view.set_compact_layout(true, cx);
                view.set_active(active, cx);
            });
        }

        let context_active = window_active && visible_tools.contains(&ToolRailToolId::Context);
        if let Some(panel) = self.context_panel.clone() {
            panel.update(cx, |panel, cx| panel.set_active(context_active, cx));
        }

        let logs_active = window_active && visible_tools.contains(&ToolRailToolId::Logs);
        let current_target = self.current_logs_target(cx).map(|target| {
            let Some(controller) = self.workspace_controller.as_ref() else {
                return target;
            };
            let Some(pane_id) = controller.snapshot().focused_pane_id.as_ref() else {
                return target;
            };
            if self.workspace_runtime.pane(pane_id).is_none() {
                return target;
            }
            target.with_pane_detail(pane_id, self.workspace_pane_title(pane_id, cx).to_string())
        });
        let snippet_command_source = current_target.as_ref().and_then(|target| {
            let binding = target.binding();
            let tools = self.workspace_tools.get(&binding.session_id)?;
            let block = tools
                .read(cx)
                .latest_submitted_command_block(&binding.session_id, cx)?;
            Some(crate::features::commands::SnippetCommandBlockSource {
                binding: binding.clone(),
                block_id: block.id,
                session_generation: block.session_generation,
                capture_revision: block.capture_revision,
                command: block.command,
            })
        });
        let theme_mode = self.theme_mode;
        if cfg!(test) {
            self.projected_logs_target_for_test = current_target.clone();
        }
        if let Some(view) = self.logs_view.clone() {
            view.update(cx, |view, cx| {
                view.set_target(current_target.clone(), cx);
                view.set_theme_mode(theme_mode, cx);
                view.set_active(logs_active, cx);
            });
        }
        if let Some(view) = self.commands_view.clone() {
            let configuration_actions = self.services.commands_configuration_actions();
            view.update(cx, |view, cx| {
                view.set_snippet_history_target(current_target, cx);
                view.set_snippet_command_source(snippet_command_source, cx);
                view.set_configuration_actions(configuration_actions, cx);
            });
        }
    }
}

fn center_preserves_terminal_file_context(center: CenterPanel) -> bool {
    matches!(center, CenterPanel::Terminal | CenterPanel::Editor)
}

fn ssh_files_endpoint(
    target: &SessionTarget,
    persisted_target: Option<&WorkspaceTargetRef>,
    persisted_remote_host_id: Option<&HostId>,
    current_cwd: Option<&str>,
    cwd: Option<&str>,
) -> Option<FileEndpoint> {
    let SessionTarget::Ssh(ssh) = target else {
        return None;
    };
    let WorkspaceTargetRef::Ssh { host_id } = persisted_target? else {
        return None;
    };
    if host_id != &ssh.host_id
        || persisted_remote_host_id.is_some_and(|persisted| persisted != host_id)
    {
        return None;
    }
    let target_cwd = ssh
        .working_directory
        .as_deref()
        .and_then(|path| path.to_str());
    [current_cwd, cwd, target_cwd, Some(".")]
        .into_iter()
        .flatten()
        .find_map(|path| FileEndpoint::remote(host_id.clone(), path).ok())
}

fn local_files_endpoint(
    target: &SessionTarget,
    persisted_target: Option<&WorkspaceTargetRef>,
    persisted_remote_host_id: Option<&HostId>,
    persisted_profile_id: Option<&str>,
    current_cwd: Option<&str>,
    cwd: Option<&str>,
    initial_file_endpoint: Option<&FileEndpoint>,
) -> Option<FileEndpoint> {
    let SessionTarget::Local(local) = target else {
        return None;
    };
    let WorkspaceTargetRef::Local { profile_id } = persisted_target? else {
        return None;
    };
    if persisted_remote_host_id.is_some()
        || profile_id
            .as_deref()
            .zip(persisted_profile_id)
            .is_some_and(|(target_profile, pane_profile)| target_profile != pane_profile)
    {
        return None;
    }

    let persisted_directory = [current_cwd, cwd]
        .into_iter()
        .flatten()
        .find(|path| !path.is_empty())
        .map(PathBuf::from);
    let configured_directory = match initial_file_endpoint {
        Some(FileEndpoint::Local { path }) => Some(path.clone()),
        Some(FileEndpoint::Remote { .. } | FileEndpoint::Container { .. }) | None => None,
    };
    persisted_directory
        .or_else(|| local.working_directory.clone())
        .or(configured_directory)
        .map(|path| FileEndpoint::Local { path })
}

fn ui_binding_matches_pane(
    binding: &UiSessionBinding,
    session_id: &dustterm_domain::identity::SessionId,
    tab_id: &dustterm_domain::identity::TabId,
    pane_id: &dustterm_domain::identity::PaneId,
) -> bool {
    binding.session_id == *session_id
        && binding.owner
            == (SessionOwner::Ui {
                tab_id: tab_id.clone(),
                pane_id: pane_id.clone(),
            })
}

fn panels_has_tool(panels: ToolRailPanelSlots, tool: ToolRailToolId) -> bool {
    panels.attached == Some(tool)
        || panels.left == Some(tool)
        || panels.top == Some(tool)
        || panels.bottom == Some(tool)
        || panels.center == Some(tool)
}

fn contains_tool(panels: ToolRailPanelSlots, tool: ToolRailToolId) -> bool {
    panels_has_tool(panels, tool)
}

pub(super) fn expanded_center_tool_panel(
    panels: ToolRailPanelSlots,
    compact_panels: bool,
) -> Option<ToolRailToolId> {
    if compact_panels { None } else { panels.center }
}

fn center_tool_panel_focus_on_open(
    before: ToolRailPanelSlots,
    after: ToolRailPanelSlots,
    tool: ToolRailToolId,
    focus_blocked: bool,
) -> bool {
    !focus_blocked && after.center == Some(tool) && before.center != after.center
}

fn center_tool_placement_focus_is_current(
    requested_generation: u64,
    current_generation: u64,
    focus_unchanged: bool,
    center_owner_matches: bool,
    center_host_mounted: bool,
    focus_blocked: bool,
) -> bool {
    requested_generation == current_generation
        && focus_unchanged
        && center_owner_matches
        && center_host_mounted
        && !focus_blocked
}

fn compact_drawer_escape_is_current(
    key: &str,
    rendered_tool: Option<ToolRailToolId>,
    compact_projection: (bool, Option<ToolRailToolId>),
    drawers_open: (bool, bool),
    focus_in_surface: bool,
    focus_blocked: bool,
) -> bool {
    key.eq_ignore_ascii_case("escape")
        && focus_in_surface
        && compact_drawer_close_is_current(
            rendered_tool,
            compact_projection,
            drawers_open,
            focus_blocked,
        )
}

fn compact_drawer_close_is_current(
    rendered_tool: Option<ToolRailToolId>,
    compact_projection: (bool, Option<ToolRailToolId>),
    drawers_open: (bool, bool),
    focus_blocked: bool,
) -> bool {
    if !compact_projection.0 || focus_blocked {
        return false;
    }
    match rendered_tool {
        Some(tool) => drawers_open == (false, true) && compact_projection.1 == Some(tool),
        None => drawers_open == (true, false),
    }
}

fn center_tool_panel_close_is_current(
    rendered_tool: ToolRailToolId,
    panels: ToolRailPanelSlots,
    compact_panels: bool,
    focus_blocked: bool,
) -> bool {
    expanded_center_tool_panel(panels, compact_panels) == Some(rendered_tool) && !focus_blocked
}

fn center_tool_panel_escape_target(
    key: &str,
    rendered_tool: ToolRailToolId,
    panels: ToolRailPanelSlots,
    focus_in_surface: bool,
    focus_blocked: bool,
) -> Option<ToolRailToolId> {
    (key.eq_ignore_ascii_case("escape")
        && panels.center == Some(rendered_tool)
        && focus_in_surface
        && !focus_blocked)
        .then_some(rendered_tool)
}

fn docked_tool_panel_escape_target(
    key: &str,
    rendered_tool: ToolRailToolId,
    placement: ToolRailPanelPlacement,
    panels: ToolRailPanelSlots,
    compact_panels: bool,
    attached_dock_collapsed: bool,
    focus_blocked: bool,
) -> Option<ToolRailToolId> {
    let current_owner = match placement {
        ToolRailPanelPlacement::Attached => panels.attached,
        ToolRailPanelPlacement::Left => panels.left,
        ToolRailPanelPlacement::Top => panels.top,
        ToolRailPanelPlacement::Bottom => panels.bottom,
        ToolRailPanelPlacement::Center => panels.center,
    };
    let placement_is_docked = matches!(
        placement,
        ToolRailPanelPlacement::Attached
            | ToolRailPanelPlacement::Left
            | ToolRailPanelPlacement::Top
            | ToolRailPanelPlacement::Bottom
    );
    (key.eq_ignore_ascii_case("escape")
        && placement_is_docked
        && !compact_panels
        && !(placement == ToolRailPanelPlacement::Attached && attached_dock_collapsed)
        && current_owner == Some(rendered_tool)
        && !focus_blocked)
        .then_some(rendered_tool)
}

fn unavailable_panel(id: &'static str, en_message: &'static str, theme: ThemeTokens) -> AnyElement {
    div()
        .id(id)
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p_4()
        .text_size(px(12.))
        .text_color(theme.muted)
        .child(crate::locale::text(en_message))
        .into_any_element()
}

fn tool_unavailable_renderer(tool: ToolRailToolId, theme: ThemeTokens) -> AnyElement {
    let (id, en) = match tool {
        ToolRailToolId::Sftp => (
            "tool-sftp-unavailable",
            "File and transfer services are unavailable.",
        ),
        ToolRailToolId::Snippets => (
            "tool-snippets-unavailable",
            "Command services are unavailable.",
        ),
        ToolRailToolId::Logs => ("tool-logs-unavailable", "Command history is unavailable."),
        ToolRailToolId::Containers
        | ToolRailToolId::Tmux
        | ToolRailToolId::Ports
        | ToolRailToolId::System => (
            operations_unavailable_id(tool),
            "Operations services are unavailable.",
        ),
        _ => (
            "tool-unavailable",
            "The tool is unavailable. Try opening it again.",
        ),
    };
    unavailable_panel(id, en, theme)
}

fn operations_unavailable_id(tool: ToolRailToolId) -> &'static str {
    match tool {
        ToolRailToolId::Containers => "tool-containers-unavailable",
        ToolRailToolId::Tmux => "tool-tmux-unavailable",
        ToolRailToolId::Ports => "tool-ports-unavailable",
        ToolRailToolId::System => "tool-system-unavailable",
        _ => "tool-operations-unavailable",
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_tool_panels.rs"]
mod tests;
