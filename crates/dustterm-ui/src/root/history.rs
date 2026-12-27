//! Reusing history, managing recordings and opening their folder or file.

use std::sync::Arc;

use gpui_kit::{AppContext as _, Context, Entity, Subscription, WeakEntity, Window};
use dustterm_application::{
    commands::SnippetExecutionService, configuration_directory::ConfigurationDirectoryKind,
    preferences::ToolRailToolId,
};
use dustterm_domain::{files::FileEndpoint, identity::SessionId};

use crate::features::{
    commands::{LogsPanelTab, LogsRecordingEvent, LogsTerminalFillCompleted, LogsView},
    workspace_panes::PaneRecordingAction,
};

use super::{AppServices, CenterPanel, RootView};

impl RootView {
    pub(super) fn create_logs_view(
        services: &AppServices,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<LogsView>> {
        let commands = services.commands.clone()?;
        let fill = Arc::new(SnippetExecutionService::new(
            commands.clone(),
            services.sessions.clone(),
        ));
        let executor = services.executor.clone();
        let session_logs = services.session_logs.clone();
        Some(cx.new(|cx| {
            let mut view = LogsView::new(commands, executor, window, cx);
            view.set_terminal_fill_service(Some(fill), cx);
            view.set_session_logs_service(session_logs, cx);
            view
        }))
    }

    pub(super) fn subscribe_logs_view(
        view: Option<&Entity<LogsView>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        let Some(view) = view else {
            return Vec::new();
        };
        let fill_sub = cx.subscribe_in(
            view,
            window,
            |root, source, event: &LogsTerminalFillCompleted, window, cx| {
                if root.center_panel != CenterPanel::Terminal
                    || !root.tab_tool_contents_are_current()
                    || root.tool_panel_focus_is_blocked_except_snippet_editor(window, cx, false)
                    || root.quick_open_modal_open
                    || window.focused(cx) != event.expected_focus
                    || root
                        .logs_view
                        .as_ref()
                        .is_none_or(|view| view.entity_id() != source.entity_id())
                    || !source.read(cx).terminal_fill_completion_is_current(event)
                    || root.logical_focused_terminal_view_binding(cx).as_ref()
                        != Some(&event.binding)
                {
                    return;
                }
                let panels = root
                    .tool_rail_state
                    .clone()
                    .project(&root.current_tool_rail_settings())
                    .panels;
                if ![panels.attached, panels.left, panels.bottom, panels.center]
                    .contains(&Some(ToolRailToolId::Logs))
                {
                    return;
                }
                let Some(handler) = root
                    .pane_input_handlers
                    .get(&event.binding.session_id)
                    .filter(|registration| registration.binding == event.binding)
                    .map(|registration| registration.entity.clone())
                else {
                    return;
                };
                let Some(tools) = root.workspace_tools.get(&event.binding.session_id).cloned()
                else {
                    return;
                };
                root.focus_terminal_canvas_target(&event.binding, handler, tools, window, cx);
            },
        );
        let recording_sub = cx.subscribe_in(
            view,
            window,
            |root, source, event: &LogsRecordingEvent, window, cx| {
                if root
                    .logs_view
                    .as_ref()
                    .is_none_or(|view| view.entity_id() != source.entity_id())
                {
                    return;
                }
                match event.clone() {
                    LogsRecordingEvent::OpenInEditor { path } => {
                        let opened = root.open_file_endpoint_with_lease(
                            FileEndpoint::Local { path },
                            None,
                            window,
                            cx,
                        );
                        if !opened {
                            root.set_action_status(
                                "Could not open the recording in the editor right now.",
                                cx,
                            );
                        }
                    }
                    LogsRecordingEvent::RevealInFolder { file_name } => {
                        root.reveal_session_log_file(file_name, cx);
                    }
                    LogsRecordingEvent::OpenDirectory => {
                        root.open_session_logs_directory(cx);
                    }
                    LogsRecordingEvent::StopActiveRecording { session_id } => {
                        root.stop_recording_for_session_from_logs(
                            session_id,
                            Some(source.downgrade()),
                            cx,
                        );
                    }
                    LogsRecordingEvent::StartActiveRecording {
                        tab_id,
                        pane_id,
                        format,
                    } => {
                        root.handle_pane_recording_action(
                            tab_id,
                            pane_id,
                            PaneRecordingAction::Start(format),
                            window,
                            cx,
                        );
                    }
                    LogsRecordingEvent::ExportActiveTerminal { tab_id, pane_id } => {
                        root.export_pane_terminal_output(tab_id, pane_id, window, cx);
                    }
                    LogsRecordingEvent::SaveCommandAsSnippet { command } => {
                        root.open_new_snippet_from_history(command, window, cx);
                    }
                }
            },
        );
        vec![fill_sub, recording_sub]
    }

    fn open_new_snippet_from_history(
        &mut self,
        command: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_tool_panel_visible(ToolRailToolId::Snippets, window, cx);
        let Some(commands) = self.commands_view.clone() else {
            self.set_action_status("The snippet editor is unavailable.", cx);
            return;
        };
        commands.update(cx, |view, cx| {
            view.open_new_snippet_from_command(command, window, cx);
        });
    }

    pub(super) fn finish_recording_stop_for_logs(
        &mut self,
        logs_source: Option<WeakEntity<LogsView>>,
        session_id: &SessionId,
        error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let mut notified_entity = None;
        if let Some(source) = logs_source.and_then(|weak| weak.upgrade()) {
            notified_entity = Some(source.entity_id());
            source.update(cx, |view, cx| {
                view.finish_stop_recording(session_id, error.clone(), cx);
            });
        }
        if let Some(current) = self.logs_view.clone()
            && notified_entity != Some(current.entity_id())
        {
            current.update(cx, |view, cx| {
                view.finish_stop_recording(session_id, error, cx);
            });
        }
    }

    pub(super) fn open_recordings_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.services.session_logs.is_none() {
            self.set_action_status("Terminal recording is unavailable.", cx);
            return;
        }
        let tool = ToolRailToolId::Logs;
        let panels = self
            .tool_rail_state
            .clone()
            .project(&self.current_tool_rail_settings())
            .panels;
        let already_visible = [panels.attached, panels.left, panels.bottom, panels.center]
            .contains(&Some(tool))
            || self.tool_rail_rendered_compact == (true, Some(tool));
        if !already_visible {
            self.activate_tool_rail_panel_from_shortcut(tool, window, cx);
        }
        if let Some(view) = self.logs_view.clone() {
            view.update(cx, |view, cx| {
                view.select_tab(LogsPanelTab::Recordings, cx);
            });
        }
        cx.notify();
    }

    pub(super) fn refresh_recordings_panel(&mut self, cx: &mut Context<Self>) {
        if let Some(view) = self.logs_view.clone() {
            view.update(cx, |view, cx| {
                view.refresh_recordings(cx);
            });
        }
    }

    pub(super) fn open_session_logs_directory(&mut self, cx: &mut Context<Self>) {
        let Some(directory_service) = self.services.configuration_directory.clone() else {
            self.set_action_status("Opening directories is unavailable in this build.", cx);
            return;
        };
        let executor = self.services.executor.clone();
        cx.spawn(async move |root, cx| {
            let result = executor
                .run(move |cancel| async move {
                    directory_service
                        .open(ConfigurationDirectoryKind::SessionLogs, cancel)
                        .await
                })
                .await;
            let _ = root.update(cx, |root, cx| {
                if let Err(error) = result {
                    root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn reveal_session_log_file(&mut self, file_name: String, cx: &mut Context<Self>) {
        let Some(directory_service) = self.services.configuration_directory.clone() else {
            self.set_action_status("Revealing files is unavailable in this build.", cx);
            return;
        };
        let executor = self.services.executor.clone();
        cx.spawn(async move |root, cx| {
            let result = executor
                .run(move |cancel| async move {
                    directory_service
                        .reveal_session_log(file_name, cancel)
                        .await
                })
                .await;
            let _ = root.update(cx, |root, cx| {
                if let Err(error) = result {
                    root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                    cx.notify();
                }
            });
        })
        .detach();
    }
}
