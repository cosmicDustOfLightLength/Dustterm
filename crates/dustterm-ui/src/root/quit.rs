//! Quitting; the desktop part closes the actual resources.

use std::time::{Duration, Instant};

use gpui_kit::{
    AnyElement, ClickEvent, Context, IntoElement, SharedString, Window,
    assets::IconName,
    base::StyledExt as _,
    component::{
        Disableable as _,
        button::{Button, ButtonVariants as _},
        spinner::Spinner,
    },
    div,
    prelude::*,
    px, rems,
};

use super::{RootView, terminal_open};

#[path = "content_shutdown.rs"]
mod content_shutdown;

const HOST_SHUTDOWN_BUDGET: Duration = Duration::from_secs(12);

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuitIntent {
    Exit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RootViewEvent {
    OpenNewWindow,
    DetachTabToNewWindow(super::DetachedTabTransfer),
    MergeTabToPrimaryWindow(super::DetachedTabTransfer),
    SecondaryWindowCloseReady {
        window_id: u64,
    },
    SecondaryWindowCloseCancelled {
        window_id: u64,
    },
    SecondaryWindowCloseReadyForRound {
        window_id: u64,
        round_id: u64,
    },
    SecondaryWindowCloseCancelledForRound {
        window_id: u64,
        round_id: u64,
    },
    PreferencesCommitted,
    HostDirectoryCommitted,
    CoordinateGlobalQuit {
        intent: QuitIntent,
    },
    QuitReady {
        intent: QuitIntent,
        deadline: Instant,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RootHostLifecycle {
    Running,
    Stopping,
    StopFailed,
    Stopped,
}

pub(super) fn quit_preparation_is_running(
    lifecycle: RootHostLifecycle,
    host_shutdown_requested: bool,
) -> bool {
    lifecycle == RootHostLifecycle::Running && !host_shutdown_requested
}

fn workspace_quit_preparation_in_flight(
    lifecycle: RootHostLifecycle,
    host_shutdown_requested: bool,
) -> bool {
    lifecycle == RootHostLifecycle::Stopping && !host_shutdown_requested
}

struct HostShutdownPresentation {
    title: SharedString,
    detail: Option<SharedString>,
    retry_exit: bool,
}

fn can_retry_exit(lifecycle: RootHostLifecycle) -> bool {
    lifecycle == RootHostLifecycle::StopFailed
}

fn host_shutdown_presentation_for_role(
    requested: bool,
    lifecycle: RootHostLifecycle,
    failure: Option<&SharedString>,
    is_secondary: bool,
) -> Option<HostShutdownPresentation> {
    use crate::locale::text;

    if !requested {
        return None;
    }
    let retry_exit = can_retry_exit(lifecycle);
    let title = if is_secondary {
        if retry_exit {
            text("Could not close window")
        } else {
            text("Closing window")
        }
    } else if retry_exit {
        text("Dustterm could not quit")
    } else {
        text("Quitting Dustterm")
    };
    Some(HostShutdownPresentation {
        title,
        detail: failure.filter(|_| retry_exit).cloned(),
        retry_exit,
    })
}

fn window_close_policy(
    requested: bool,
    tray_owner_installed: bool,
    preparation_blocked: bool,
) -> dustterm_application::platform::window_state::ClosePolicy {
    use dustterm_application::platform::window_state::{ClosePolicy, close_policy};
    if requested || preparation_blocked {
        ClosePolicy::RequestQuit
    } else {
        close_policy(tray_owner_installed)
    }
}

fn workspace_quit_preparation_failure(
    result: &terminal_open::WorkspaceSnapshotSaveCompletion,
) -> Option<SharedString> {
    Some(match result {
        terminal_open::WorkspaceSnapshotSaveCompletion::Conflict => crate::locale::text(
            "Workspace changes conflict with another window; exit was cancelled.",
        ),
        terminal_open::WorkspaceSnapshotSaveCompletion::ReadbackConfirmedUncommitted => {
            crate::locale::text(
                "Workspace changes were not committed; exit was cancelled.",
            )
        }
        terminal_open::WorkspaceSnapshotSaveCompletion::OutcomeUnknown => crate::locale::text(
            "The workspace save result is unknown; exit was cancelled.",
        ),
        terminal_open::WorkspaceSnapshotSaveCompletion::Busy => crate::locale::text(
            "Workspace operations are still pending; exit was cancelled.",
        ),
        terminal_open::WorkspaceSnapshotSaveCompletion::Failed(message) => message.clone(),
        terminal_open::WorkspaceSnapshotSaveCompletion::NoChanges
        | terminal_open::WorkspaceSnapshotSaveCompletion::Saved => return None,
    })
}

impl RootView {
    fn cancel_quit_for_connection_changes(&mut self, cx: &mut Context<Self>) -> bool {
        let reason = self
            .connections_panel
            .as_ref()
            .and_then(|panel| panel.read(cx).quit_block_reason(cx));
        let Some(reason) = reason else {
            return false;
        };
        if self.connections_modal_suspended_for_preferences {
            self.connections_modal_suspended_for_preferences = false;
            self.preferences_panel
                .update(cx, |panel, cx| panel.set_return_to_host_editor(false, cx));
            if self.connections_modal_open {
                let window_handle = self.window_handle;
                cx.spawn(async move |this, cx| {
                    let _ = cx.update_window(window_handle, |_, window, app| {
                        let _ = this.update(app, |root, cx| {
                            if root.connections_modal_is_active()
                                && !root.connection_prompt_modal_open
                            {
                                let modal = root.connections_modal_focus_handle.clone();
                                window.focus(&modal, cx);
                                root.focus_connection_editor(window, cx);
                            }
                        });
                    });
                })
                .detach();
            }
        }
        self.pending_quit_intent = None;
        self.status = Some(reason.into());
        self.cancel_secondary_close(cx);
        cx.notify();
        true
    }

    pub fn request_coordinated_quit(
        &mut self,
        intent: QuitIntent,
        cx: &mut Context<Self>,
    ) -> bool {
        self.request_quit(intent, cx)
    }

    pub fn finish_forwarded_quit(
        &mut self,
        accepted: bool,
        cx: &mut Context<Self>,
    ) {
        let message = if accepted {
            "The exit request was handed to the main window."
        } else {
            "The main window could not receive the exit request; try again."
        };
        self.report_host_status(message, cx);
    }

    pub fn cancel_coordinated_quit(&mut self, cx: &mut Context<Self>) {
        self.report_host_status("Exit was cancelled; a secondary window is still in use.", cx);
    }

    pub fn request_quit(&mut self, intent: QuitIntent, cx: &mut Context<Self>) -> bool {
        if self.window_transfer_preparing.is_some() || self.pending_window_transfer.is_some() {
            self.status = Some("Moving the terminal tab; wait before exiting.".into());
            cx.notify();
            return false;
        }
        if self.quit_ready_emitted || self.pending_quit_intent.is_some() {
            return false;
        }
        if self.host_lifecycle != RootHostLifecycle::Running {
            if can_retry_exit(self.host_lifecycle) && intent == QuitIntent::Exit {
                if matches!(self.window_role, super::WindowRole::Secondary { .. }) {
                    return self.retry_host_shutdown(cx);
                }
                self.pending_quit_intent = Some(QuitIntent::Exit);
                self.emit_quit_ready(cx);
                return true;
            }
            return false;
        }
        if matches!(self.window_role, super::WindowRole::Secondary { .. })
            && self.secondary_close.is_none()
        {
            cx.emit(RootViewEvent::CoordinateGlobalQuit { intent });
            return true;
        }
        if self.window_role == super::WindowRole::Primary
            && self
                .window_coordinator
                .as_ref()
                .is_some_and(|coordinator| coordinator.borrow().has_secondaries())
        {
            cx.emit(RootViewEvent::CoordinateGlobalQuit { intent });
            return true;
        }
        self.failed_quit_intent = None;
        if self.cancel_quit_for_connection_changes(cx) {
            return false;
        }
        self.pending_quit_intent = Some(intent);
        let preferences = self.preferences_panel.clone();
        if preferences.read(cx).is_workbench_layout_save_in_flight() {
            cx.notify();
            return false;
        }
        if !preferences.update(cx, |panel, cx| panel.request_quit(cx)) {
            return false;
        }
        self.continue_quit_after_preferences(cx)
    }

    pub fn report_quit_failure(
        &mut self,
        intent: QuitIntent,
        safe_message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        if !self.quit_ready_emitted || self.quit_ready_intent.as_ref() != Some(&intent) {
            return;
        }
        self.quit_ready_emitted = false;
        self.quit_ready_intent = None;
        self.pending_quit_intent = None;
        self.failed_quit_intent = Some(intent);
        self.host_lifecycle = RootHostLifecycle::StopFailed;
        let safe_message = safe_message.into();
        self.host_failure_message = Some(safe_message.clone());
        self.status = Some(safe_message);
        cx.notify();
    }

    pub fn host_lifecycle(&self) -> RootHostLifecycle {
        self.host_lifecycle
    }

    pub fn retry_host_shutdown(&mut self, cx: &mut Context<Self>) -> bool {
        if self.host_lifecycle != RootHostLifecycle::StopFailed {
            return false;
        }
        let Some(intent) = self.failed_quit_intent.clone() else {
            return false;
        };
        if !self.content_host.scopes().is_empty()
            || !self.tool_instances.all_instance_contexts().is_empty()
        {
            self.begin_content_shutdown(intent, Instant::now() + HOST_SHUTDOWN_BUDGET, cx);
            return true;
        }
        self.pending_quit_intent = Some(intent);
        self.emit_quit_ready(cx);
        true
    }

    pub(super) fn continue_quit_after_preferences(&mut self, cx: &mut Context<Self>) -> bool {
        if !quit_preparation_is_running(self.host_lifecycle, self.host_shutdown_requested) {
            return false;
        }
        if self.cancel_quit_for_connection_changes(cx) {
            return false;
        }
        let preferences = self.preferences_panel.clone();
        preferences.update(cx, |panel, cx| panel.flush_pending_workbench_layout(cx));
        let owner_has_pending = preferences.read(cx).has_pending_workbench_layout();
        if !super::workbench::workbench_layout_receipts_complete(
            &self.workbench_layout_intent,
            owner_has_pending,
        ) {
            if owner_has_pending && !preferences.read(cx).is_workbench_layout_save_in_flight() {
                self.pending_quit_intent = None;
                self.workbench_layout_save_error = Some(crate::locale::text(
                    "Layout is unsaved. Use the status bar to reload, verify or explicitly retry, then quit again.",
                ));
            }
            cx.notify();
            return false;
        }
        let Some(editor) = self.file_editor_workspace.as_ref() else {
            self.emit_quit_ready(cx);
            return true;
        };
        if editor.update(cx, |workspace, cx| workspace.request_quit(cx)) {
            self.emit_quit_ready(cx);
            true
        } else {
            false
        }
    }

    pub(super) fn emit_quit_ready(&mut self, cx: &mut Context<Self>) {
        if workspace_quit_preparation_in_flight(self.host_lifecycle, self.host_shutdown_requested) {
            return;
        }
        if self.host_lifecycle == RootHostLifecycle::Running
            && self.pending_quit_intent.is_some()
            && self.cancel_quit_for_connection_changes(cx)
        {
            return;
        }
        if self.host_lifecycle == RootHostLifecycle::Running
            && self.pending_quit_intent.is_some()
            && !super::workbench::workbench_layout_receipts_complete(
                &self.workbench_layout_intent,
                self.preferences_panel
                    .read(cx)
                    .has_pending_workbench_layout(),
            )
        {
            let _ = self.continue_quit_after_preferences(cx);
            return;
        }
        let Some(intent) = self.pending_quit_intent.take() else {
            return;
        };
        // Desktop retries after a failed/partial shutdown must not call application services again.
        if self.host_lifecycle != RootHostLifecycle::Running {
            let deadline = Instant::now() + HOST_SHUTDOWN_BUDGET;
            if self.content_host.scopes().is_empty()
                && self.tool_instances.all_instance_contexts().is_empty()
            {
                self.emit_quit_ready_event(intent, deadline, cx);
            } else {
                self.begin_content_shutdown(intent, deadline, cx);
            }
            return;
        }
        self.pending_quit_intent = Some(intent.clone());
        if self.services.workspace_sessions.is_none() {
            let has_extension_tab =
                self.workspace_controller
                    .as_ref()
                    .is_some_and(|controller| {
                        controller.snapshot().terminal_tabs.iter().any(|tab| {
                        matches!(
                            tab,
                            dustterm_application::workspace::WorkspaceSessionTab::Extension { .. }
                        )
                    })
                    })
                    || self.content_host.scopes().iter().any(|scope| {
                        matches!(scope, _)
                    });
            if has_extension_tab {
                self.finish_quit_after_workspace_save(
                    intent,
                    terminal_open::WorkspaceSnapshotSaveCompletion::Failed(crate::locale::text(
                        "Some tabs are unsaved because workspace persistence is unavailable.",
                    )),
                    cx,
                );
                return;
            }
            self.finish_quit_after_workspace_save(
                intent,
                terminal_open::WorkspaceSnapshotSaveCompletion::NoChanges,
                cx,
            );
            return;
        }
        if self.workspace_load_pending {
            self.finish_quit_after_workspace_save(
                intent,
                terminal_open::WorkspaceSnapshotSaveCompletion::Busy,
                cx,
            );
            return;
        }

        self.host_lifecycle = RootHostLifecycle::Stopping;
        self.persist_workspace_snapshot_with_completion(
            move |root, result, cx| root.finish_quit_after_workspace_save(intent, result, cx),
            cx,
        );
    }

    fn finish_quit_after_workspace_save(
        &mut self,
        intent: QuitIntent,
        result: terminal_open::WorkspaceSnapshotSaveCompletion,
        cx: &mut Context<Self>,
    ) {
        if self.host_shutdown_requested {
            return;
        }
        if self.pending_quit_intent.as_ref() != Some(&intent) {
            self.host_lifecycle = RootHostLifecycle::Running;
            cx.notify();
            return;
        }
        match result {
            terminal_open::WorkspaceSnapshotSaveCompletion::NoChanges
            | terminal_open::WorkspaceSnapshotSaveCompletion::Saved => {
                if self.cancel_quit_for_connection_changes(cx) {
                    self.host_lifecycle = RootHostLifecycle::Running;
                    return;
                }
                if !super::workbench::workbench_layout_receipts_complete(
                    &self.workbench_layout_intent,
                    self.preferences_panel
                        .read(cx)
                        .has_pending_workbench_layout(),
                ) {
                    self.host_lifecycle = RootHostLifecycle::Running;
                    self.pending_quit_intent = None;
                    if self.workbench_layout_save_error.is_none() {
                        self.request_quit(intent, cx);
                    }
                    cx.notify();
                    return;
                }
                self.pending_quit_intent = None;
                self.begin_content_shutdown(intent, Instant::now() + HOST_SHUTDOWN_BUDGET, cx);
            }
            result => {
                let message = workspace_quit_preparation_failure(&result)
                    .expect("failure completion must carry a preparation error");
                self.pending_quit_intent = None;
                self.quit_ready_emitted = false;
                self.quit_ready_intent = None;
                self.failed_quit_intent = None;
                self.host_lifecycle = RootHostLifecycle::Running;
                self.quit_preparation_failure = Some(message.clone());
                self.workspace_persistence_notice_dismissed = false;
                self.status = Some(message);
                self.cancel_secondary_close(cx);
                cx.notify();
            }
        }
    }

    fn emit_quit_ready_event(
        &mut self,
        intent: QuitIntent,
        deadline: Instant,
        cx: &mut Context<Self>,
    ) {
        self.quit_preparation_failure = None;
        self.host_lifecycle = RootHostLifecycle::Stopping;
        self.host_shutdown_requested = true;
        self.quit_ready_emitted = true;
        self.quit_ready_intent = Some(intent.clone());
        cx.emit(RootViewEvent::QuitReady { intent, deadline });
    }

    pub(super) fn show_preferences_quit_confirmation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !quit_preparation_is_running(self.host_lifecycle, self.host_shutdown_requested)
            || self.pending_quit_intent.is_none()
        {
            return;
        }
        if self.connections_modal_is_active()
            || self.connection_prompt_modal_open
            || self.root_confirmation_owner.is_some()
            || self.snippet_editor_modal_open
            || self.quick_open_modal_open
            || self.split_target_picker.read(cx).is_open()
            || self
                .workspace_tabs_view
                .read(cx)
                .is_create_target_picker_open()
        {
            self.preferences_panel
                .update(cx, |panel, cx| panel.cancel_quit(cx));
            self.status = Some(crate::locale::text(
                "Finish the current dialog, then quit again to review unsaved settings.",
            ));
            cx.notify();
            return;
        }
        self.open_preferences_tab(window, cx);
    }

    pub(super) fn handle_preferences_quit_result(
        &mut self,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) {
        if self.host_shutdown_requested {
            return;
        }
        if !confirmed {
            self.pending_quit_intent = None;
            self.quit_preparation_failure = None;
            self.cancel_secondary_close(cx);
            return;
        }
        let _ = self.continue_quit_after_preferences(cx);
    }

    pub(super) fn handle_window_close_request(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.window_role, super::WindowRole::Secondary { .. }) {
            self.request_secondary_window_close(None, window, cx);
            return;
        }
        let policy = window_close_policy(
            self.host_shutdown_requested,
            self.tray_owner_installed
                && self
                    .settings_snapshot
                    .as_ref()
                    .is_none_or(|settings| settings.startup.close_to_tray),
            self.quit_preparation_failure.is_some(),
        );
        if matches!(
            policy,
            dustterm_application::platform::window_state::ClosePolicy::HideToTray
        ) && window.supports_visibility_control()
        {
            if window.set_window_visibility(false).is_ok() {
                return;
            }
            self.report_host_status("The window could not be hidden to the tray; checking whether it is safe to exit", cx);
        }
        let _ = self.request_quit(QuitIntent::Exit, cx);
    }

    pub(super) fn quit_without_saving_workspace(&mut self, cx: &mut Context<Self>) -> bool {
        if self.quit_preparation_failure.is_none()
            || self.host_shutdown_requested
            || self.quit_ready_emitted
            || self.pending_quit_intent.is_some()
        {
            return false;
        }
        if self.window_transfer_preparing.is_some() || self.pending_window_transfer.is_some() {
            self.status = Some("Moving the terminal tab; wait before exiting.".into());
            cx.notify();
            return false;
        }
        if self.host_lifecycle != RootHostLifecycle::Running {
            return self.request_quit(QuitIntent::Exit, cx);
        }
        if matches!(self.window_role, super::WindowRole::Secondary { .. })
            && self.secondary_close.is_none()
        {
            cx.emit(RootViewEvent::CoordinateGlobalQuit {
                intent: QuitIntent::Exit,
            });
            return true;
        }
        if self.window_role == super::WindowRole::Primary
            && self
                .window_coordinator
                .as_ref()
                .is_some_and(|coordinator| coordinator.borrow().has_secondaries())
        {
            cx.emit(RootViewEvent::CoordinateGlobalQuit {
                intent: QuitIntent::Exit,
            });
            return true;
        }
        self.quit_preparation_failure = None;
        self.failed_quit_intent = None;
        self.pending_quit_intent = None;
        self.begin_content_shutdown(QuitIntent::Exit, Instant::now() + HOST_SHUTDOWN_BUDGET, cx);
        true
    }

    pub(super) fn render_quit_preparation_failure(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let message = self.quit_preparation_failure.clone()?;
        let theme = crate::theme::ThemeTokens::current(window, cx);
        let actions_disabled = self.pending_quit_intent.is_some();
        Some(
            div()
                .id("quit-preparation-failure")
                .bg(theme.materials.panel)
                .text_color(theme.foreground)
                .border_b_1()
                .border_color(theme.border)
                .w_full()
                .px(theme.metrics.panel_padding)
                .py(theme.metrics.gap)
                .flex()
                .flex_wrap()
                .items_center()
                .gap(theme.metrics.gap)
                .child(
                    div()
                        .flex_1()
                        .min_w(px(160.))
                        .text_size(theme.text_sm)
                        .text_color(theme.error)
                        .child(crate::locale::text(message)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(theme.metrics.gap)
                        .child(
                            Button::new("quit-preparation-retry")
                                .compact()
                                .icon(IconName::RefreshCw)
                                .label(crate::locale::text("Retry quitting"))
                                .disabled(actions_disabled)
                                .on_click(cx.listener(|root, _: &ClickEvent, _, cx| {
                                    root.request_quit(QuitIntent::Exit, cx);
                                })),
                        )
                        .child(
                            Button::new("quit-preparation-force-exit")
                                .compact()
                                .danger()
                                .icon(IconName::LogOut)
                                .label(crate::locale::text("Quit without saving"))
                                .disabled(actions_disabled)
                                .on_click(cx.listener(|root, _: &ClickEvent, _, cx| {
                                    root.quit_without_saving_workspace(cx);
                                })),
                        )
                        .child(
                            Button::new("quit-preparation-cancel")
                                .compact()
                                .ghost()
                                .icon(IconName::ArrowLeft)
                                .label(crate::locale::text("Keep working"))
                                .disabled(actions_disabled)
                                .on_click(cx.listener(|root, _: &ClickEvent, _, cx| {
                                    root.quit_preparation_failure = None;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_host_shutdown(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.host_shutdown_requested {
            return None;
        }
        let is_secondary = matches!(self.window_role, super::WindowRole::Secondary { .. });
        let presentation = host_shutdown_presentation_for_role(
            self.host_shutdown_requested,
            self.host_lifecycle,
            self.host_failure_message.as_ref(),
            is_secondary,
        )?;
        if !self.host_shutdown_view_shown {
            window.focus(&self.focus_handle, cx);
            self.keybinding_runtime.clear_pending();
            self.host_shutdown_view_shown = true;
        }
        let theme = crate::theme::ThemeTokens::current(window, cx);
        let title_content = div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .px_3()
            .flex()
            .items_center()
            .text_color(theme.foreground)
            .child("Dustterm")
            .into_any_element();
        #[cfg(target_os = "windows")]
        let title_bar = super::windows_title_bar::windows_workbench_title_bar(
            title_content,
            None,
            theme.materials.chrome,
            theme,
            window,
        );
        #[cfg(not(target_os = "windows"))]
        let title_bar = {
            let root = cx.entity();
            gpui_kit::component::TitleBar::new()
                .h(px(36.))
                .bg(theme.materials.chrome)
                .on_close_window(move |_: &ClickEvent, window, app| {
                    root.update(app, |root, cx| root.handle_window_close_request(window, cx));
                })
                .child(title_content)
                .into_any_element()
        };
        let mut actions = div().flex().flex_wrap().gap_2();
        if presentation.retry_exit {
            let exit = Button::new("host-shutdown-retry-exit").on_click(cx.listener(
                |root, _: &ClickEvent, _, cx| {
                    root.request_quit(QuitIntent::Exit, cx);
                },
            ));
            actions = actions.child(if is_secondary {
                exit.label(crate::locale::text("Retry closing"))
            } else {
                exit.label(crate::locale::text("Retry quitting"))
            });
        }
        Some(
            div()
                .id("host-shutdown-view")
                .size_full()
                .track_focus(&self.focus_handle)
                .key_context(crate::keybindings::KeybindingContext::App.as_gpui_identifier())
                .on_key_down(cx.listener(|root, event: &gpui_kit::KeyDownEvent, _, cx| {
                    if event.prefer_character_input {
                        root.keybinding_runtime.clear_pending();
                        return;
                    }
                    use super::keybindings::{KeybindingDispatch, KeybindingFocusScope};
                    match root.keybinding_runtime.dispatch(
                        &event.keystroke,
                        KeybindingFocusScope::App,
                        false,
                        false,
                        event.is_held,
                    ) {
                        KeybindingDispatch::Action(
                            crate::keybindings::KeybindingAction::ApplicationQuit,
                        ) => {
                            root.request_quit(QuitIntent::Exit, cx);
                            cx.stop_propagation();
                        }
                        KeybindingDispatch::Pending => cx.stop_propagation(),
                        _ => {}
                    }
                }))
                .flex()
                .flex_col()
                .bg(theme.materials.panel)
                .text_color(theme.foreground)
                .child(title_bar)
                .child(
                    div()
                        .id("host-shutdown-notice")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p_6()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .w_full()
                                .max_w(rems(26.))
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_3()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .when(!presentation.retry_exit, |row| {
                                            row.child(div().flex_none().child(Spinner::new()))
                                        })
                                        .child(
                                            div()
                                                .min_w_0()
                                                .text_lg()
                                                .font_semibold()
                                                .child(presentation.title),
                                        ),
                                )
                                .when_some(presentation.detail, |body, detail| {
                                    body.child(
                                        div().text_sm().text_color(theme.muted).child(detail),
                                    )
                                })
                                .when(presentation.retry_exit, |body| body.child(actions)),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_quit_recovery.rs"]
mod tests;
