//! Focus and input of terminal panes. Losing the focus drops only unfinished composition; the
//! session and queued input stay.

use gpui_kit::{AppContext as _, Context, Entity, Window};
use dustterm_application::sessions::{
    TerminalCommandContext, UiInputProjection, UiSessionBinding, UiTerminalInputRequest,
};
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};
use dustterm_terminal::input::{KeyPhase, TerminalInputEvent, TerminalKeyEvent};

use super::pane_input::{
    PaneTerminalInputEvent, PaneTerminalInputHandler, PaneTerminalViewportEvent, PaneTextOrigin,
};
use super::{
    CachedTerminalCommandContext, CenterPanel, PaneInputRegistration, PendingPaneFocusIntent,
    RootView, RuntimePanePhase, SessionCommand, logical_input_modal_blocked, pane_input,
    terminal_input_modal_blocked, terminal_wheel, tracked_projection_for_input,
};

pub(super) fn advance_new_workspace_pane_focus_restore_generation(
    intent: Option<&mut PendingPaneFocusIntent>,
    tab_id: &TabId,
    pane_id: &PaneId,
    previous_generation: u64,
    generation: u64,
) -> bool {
    let Some(intent) = intent else {
        return false;
    };
    if intent.tab_id != *tab_id
        || intent.pane_id != *pane_id
        || intent.session_id.is_some()
        || intent.restore_generation != Some(previous_generation)
    {
        return false;
    }
    intent.restore_generation = Some(generation);
    true
}

impl RootView {
    pub(super) fn ensure_pane_input_handler(
        &mut self,
        session_id: SessionId,
        owner: SessionOwner,
        cx: &mut Context<Self>,
    ) -> Option<Entity<PaneTerminalInputHandler>> {
        if self.session_command_owner(&session_id).as_ref() != Some(&owner) {
            return None;
        }
        if self
            .terminal_view_bindings
            .get(&session_id)
            .is_some_and(|binding| binding.owner == owner)
            && !self.pane_input_handlers.contains_key(&session_id)
        {
            return None;
        }
        if let Some(current) = self.pane_input_handlers.get(&session_id)
            && current.binding.owner == owner
        {
            return Some(current.entity.clone());
        }

        if self
            .pane_input_handlers
            .get(&session_id)
            .is_some_and(|current| current.binding.owner != owner)
        {
            self.invalidate_pane_input_handler(&session_id, cx);
        }
        if self.pane_input_binding_failures.contains(&session_id)
            || self
                .pane_input_binding_requests
                .get(&session_id)
                .is_some_and(|request| request.owner == owner)
        {
            return None;
        }
        self.pane_input_binding_requests.remove(&session_id);

        self.pane_input_binding_request_generation = self
            .pane_input_binding_request_generation
            .wrapping_add(1)
            .max(1);
        let request_generation = self.pane_input_binding_request_generation;
        self.pane_input_binding_requests.insert(
            session_id.clone(),
            super::terminal_open::PaneInputBindingRequest {
                generation: request_generation,
                owner: owner.clone(),
                output_during_lookup: None,
            },
        );
        let executor = self.services.executor.clone();
        let sessions = self.services.sessions.clone();
        let requested_session = session_id.clone();
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let lookup_session = requested_session.clone();
            let result = executor
                .run(
                    move |_| async move { sessions.terminal_command_context(lookup_session).await },
                )
                .await;
            let _ = cx.update_window(window_handle, move |_, window, app| {
                let _ = this.update(app, |root, cx| {
                    let request_is_current = root
                        .pane_input_binding_requests
                        .get(&requested_session)
                        .is_some_and(|request| {
                            request.generation == request_generation && request.owner == owner
                        });
                    if !request_is_current {
                        return;
                    }
                    root.pane_input_binding_requests.remove(&requested_session);
                    if root.session_command_owner(&requested_session).as_ref() != Some(&owner) {
                        return;
                    }
                    match result {
                        Ok(context)
                            if context.session_id == requested_session
                                && context.owner == owner =>
                        {
                            root.pane_input_binding_failures.remove(&requested_session);
                            root.install_pane_input_handler(
                                UiSessionBinding {
                                    session_id: context.session_id.clone(),
                                    owner: context.owner.clone(),
                                    session_generation: context.session_generation,
                                },
                                context,
                                window,
                                cx,
                            );
                        }
                        Ok(_) => {
                            root.pane_input_binding_failures
                                .insert(requested_session.clone());
                            let message = "The terminal input binding does not match the session owner; input was turned off.";
                            root.status = Some(message.into());
                            cx.notify();
                        }
                        Err(error) => {
                            root.pane_input_binding_failures
                                .insert(requested_session.clone());
                            root.status = Some(crate::locale::static_text(error.public_message()).to_owned().into());
                            cx.notify();
                        }
                    }
                });
            });
        })
        .detach();
        None
    }

    pub(super) fn install_pane_input_handler(
        &mut self,
        binding: UiSessionBinding,
        context: TerminalCommandContext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if context.session_id != binding.session_id
            || context.owner != binding.owner
            || context.session_generation != binding.session_generation
        {
            return;
        }
        if self
            .pane_input_handlers
            .get(&binding.session_id)
            .is_some_and(|current| current.binding == binding)
        {
            self.terminal_view_bindings
                .insert(binding.session_id.clone(), binding.clone());
            self.command_line_projection
                .observe_context(&binding, &context);
            self.terminal_command_contexts.insert(
                binding.session_id.clone(),
                CachedTerminalCommandContext {
                    binding: binding.clone(),
                    context: context.clone(),
                },
            );
            self.refresh_active_suggestion_context(cx);
            self.refresh_commands_session(cx);
            self.restore_pending_pane_focus(&binding, cx);
            self.resume_bound_workspace_snapshot(&binding, cx);
            return;
        }
        if matches!(binding.owner, SessionOwner::Ui { .. })
            && window.is_window_active()
            && !window.has_active_prompt()
            && self
                .pane_input_handlers
                .get(&binding.session_id)
                .is_some_and(|old| {
                    old.binding.owner == binding.owner
                        && self.pane_input_binding_is_focused(&old.binding, window, cx)
                })
        {
            self.focus_reconnect_anchor(&binding, window, cx);
        }
        let keyword_state = self.take_keyword_state_for_binding(&binding);
        self.invalidate_pane_input_handler(&binding.session_id, cx);
        self.restore_keyword_state(binding.session_id.clone(), keyword_state);
        self.terminal_view_bindings
            .insert(binding.session_id.clone(), binding.clone());
        let input = cx.new(|input_cx| {
            PaneTerminalInputHandler::new(binding.clone(), input_cx.focus_handle())
        });
        let subscription = cx.subscribe_in(
            &input,
            window,
            |root, input, event: &PaneTerminalInputEvent, window, cx| {
                if root.quick_select_blocks_input(&event.binding)
                    || root.keyboard_copy_blocks_input(&event.binding)
                {
                    return;
                }
                if super::paste_confirm::intercept(root, input, event, window, cx) {
                    return;
                }
                root.handle_pane_input_event(event, cx);
            },
        );
        let focus_handle = input.read(cx).focus_handle();
        let viewport_subscription = cx.subscribe(
            &input,
            |root, _input, event: &PaneTerminalViewportEvent, cx| {
                if root
                    .pane_input_handlers
                    .get(&event.binding.session_id)
                    .is_some_and(|registration| registration.binding == event.binding)
                    && root.logical_focused_pane_binding(cx).as_ref() == Some(&event.binding)
                {
                    root.handle_terminal_viewport_scroll(event.binding.clone(), 0, cx);
                }
            },
        );
        let blur_session = binding.session_id.clone();
        let focus_out_subscription = cx.on_blur(&focus_handle, window, move |root, window, cx| {
            root.cancel_quick_select_for_session(&blur_session, cx);
            root.cancel_keyboard_copy_for_session(&blur_session, cx);
            root.cancel_unfocused_pane_compositions(window, cx);
            cx.notify();
        });
        let focus_in_subscription = cx.on_focus(&focus_handle, window, |_, _, cx| {
            cx.notify();
        });
        self.pane_input_handlers.insert(
            binding.session_id.clone(),
            PaneInputRegistration {
                binding: binding.clone(),
                entity: input,
                _subscription: subscription,
                _viewport_subscription: viewport_subscription,
                _focus_out_subscription: focus_out_subscription,
                _focus_in_subscription: focus_in_subscription,
            },
        );
        self.command_line_projection
            .observe_context(&binding, &context);
        self.terminal_command_contexts.insert(
            binding.session_id.clone(),
            CachedTerminalCommandContext {
                binding: binding.clone(),
                context: context.clone(),
            },
        );
        self.refresh_active_suggestion_context(cx);
        self.refresh_commands_session(cx);
        if self.logical_focused_pane_binding(cx).as_ref() == Some(&binding)
            && self
                .status
                .as_deref()
                .is_some_and(super::terminal_keyboard::is_transient_disconnect_status)
        {
            self.status = None;
        }
        self.restore_pending_pane_focus(&binding, cx);
        self.resume_bound_workspace_snapshot(&binding, cx);
        if let SessionOwner::Ui { tab_id, pane_id } = &binding.owner {
            self.request_keyword_trigger_snapshot(
                tab_id.clone(),
                pane_id.clone(),
                binding.session_id.clone(),
                cx,
            );
        }
        cx.notify();
    }

    fn resume_bound_workspace_snapshot(
        &mut self,
        binding: &UiSessionBinding,
        cx: &mut Context<Self>,
    ) {
        let SessionOwner::Ui { tab_id, pane_id } = &binding.owner else {
            return;
        };
        if self.terminal_view_bindings.get(&binding.session_id) == Some(binding)
            && self.workspace_tab_is_visible(tab_id)
            && self.workspace_runtime.snapshot_needs_refresh(pane_id)
        {
            self.request_workspace_pane_snapshot(tab_id.clone(), pane_id.clone(), cx);
        }
    }

    fn restore_pending_pane_focus(&mut self, binding: &UiSessionBinding, cx: &mut Context<Self>) {
        let Some(intent) = self.pending_pane_focus_intent.clone() else {
            return;
        };
        if self.center_panel != CenterPanel::Terminal
            || intent
                .session_id
                .as_ref()
                .is_some_and(|session_id| session_id != &binding.session_id)
            || binding.owner
                != (SessionOwner::Ui {
                    tab_id: intent.tab_id.clone(),
                    pane_id: intent.pane_id.clone(),
                })
        {
            return;
        }
        let Some(pane) = self.workspace_runtime.pane(&intent.pane_id) else {
            self.pending_pane_focus_intent = None;
            return;
        };
        if pane.tab_id != intent.tab_id
            || pane.phase != RuntimePanePhase::Ready
            || pane.session_id.as_ref() != Some(&binding.session_id)
            || intent.restore_generation.is_some_and(|generation| {
                self.workspace_restore_generations.get(&intent.pane_id) != Some(&generation)
            })
        {
            self.pending_pane_focus_intent = None;
            return;
        }
        let active_matches = self
            .workspace_controller
            .as_ref()
            .is_some_and(|controller| {
                let snapshot = controller.snapshot();
                snapshot.active_tab_id.as_ref() == Some(&intent.tab_id)
                    && snapshot.focused_pane_id.as_ref() == Some(&intent.pane_id)
            });
        let Some(registration) = self.pane_input_handlers.get(&binding.session_id) else {
            return;
        };
        if !active_matches || registration.binding != *binding {
            self.pending_pane_focus_intent = None;
            return;
        }

        let handler = registration.entity.clone();
        let binding = binding.clone();
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let _ = cx.update_window(window_handle, move |_, window, app| {
                let _ = this.update(app, |root, cx| {
                    let intent_is_current = root
                        .pending_pane_focus_intent
                        .as_ref()
                        .is_some_and(|current| current.generation == intent.generation);
                    if !intent_is_current {
                        return;
                    }
                    let modal_clear = !window.has_active_prompt()
                        && !root.host_shutdown_requested
                        && !root.connection_prompt_modal_open
                        && !root.quick_open_modal_open
                        && !root.split_target_picker.read(cx).is_open()
                        && !logical_input_modal_blocked(
                            root.connections_modal_is_active(),
                            root.snippet_editor_modal_open,
                            root.root_confirmation_owner.is_some(),
                            root.pending_quit_intent.is_some(),
                        );
                    let focus_unchanged = window.is_window_active()
                        && modal_clear
                        && window.focused(cx) == intent.expected_focus;
                    let pane_is_current =
                        root.workspace_controller
                            .as_ref()
                            .is_some_and(|controller| {
                                let snapshot = controller.snapshot();
                                snapshot.active_tab_id.as_ref() == Some(&intent.tab_id)
                                    && snapshot.focused_pane_id.as_ref() == Some(&intent.pane_id)
                            })
                            && root.center_panel == CenterPanel::Terminal
                            && root
                                .workspace_runtime
                                .pane(&intent.pane_id)
                                .is_some_and(|pane| {
                                    pane.phase == RuntimePanePhase::Ready
                                        && pane.tab_id == intent.tab_id
                                        && pane.session_id.as_ref() == Some(&binding.session_id)
                                })
                            && intent.restore_generation.is_none_or(|generation| {
                                root.workspace_restore_generations.get(&intent.pane_id)
                                    == Some(&generation)
                            })
                            && root
                                .pane_input_handlers
                                .get(&binding.session_id)
                                .is_some_and(|current| current.binding == binding);
                    if focus_unchanged && pane_is_current {
                        window.focus(&handler.read(cx).focus_handle(), cx);
                        root.pending_pane_focus_intent = None;
                    } else if !window.is_window_active()
                        && modal_clear
                        && pane_is_current
                        && window.focused(cx) == intent.expected_focus
                    {
                        window.focus(&handler.read(cx).focus_handle(), cx);
                        root.pending_pane_focus_intent = None;
                    } else {
                        root.pending_pane_focus_intent = None;
                    }
                    root.cancel_unfocused_pane_compositions(window, cx);
                });
            });
        })
        .detach();
    }

    pub(super) fn request_workspace_pane_focus(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pane_focus_intent_generation =
            self.pane_focus_intent_generation.wrapping_add(1).max(1);
        let session_id = self.workspace_runtime.session_for_pane(&pane_id).cloned();
        let owner = SessionOwner::Ui {
            tab_id: tab_id.clone(),
            pane_id: pane_id.clone(),
        };
        let session_action = self.session_action_projection(&pane_id);
        let input_handler = session_id.as_ref().and_then(|session_id| {
            self.pane_input_binding_failures.remove(session_id);
            if let Some(action) = session_action.as_ref().filter(|action| action.busy) {
                if action.is_automatic_connecting()
                    && !self
                        .pane_input_binding_requests
                        .get(session_id)
                        .is_some_and(|request| request.output_during_lookup.is_some())
                {
                    self.request_snapshot_binding_reconcile(
                        tab_id.clone(),
                        pane_id.clone(),
                        session_id.clone(),
                        cx,
                    );
                }
                return None;
            }
            self.ensure_pane_input_handler(session_id.clone(), owner.clone(), cx)
        });
        if let Some(input_handler) = input_handler {
            window.focus(&input_handler.read(cx).focus_handle(), cx);
            self.pending_pane_focus_intent = None;
        } else if let Some(binding) = session_id
            .as_ref()
            .and_then(|session_id| self.terminal_view_bindings.get(session_id))
            .filter(|binding| {
                binding.owner == owner
                    && is_retired_history_binding(
                        self.terminal_view_bindings.get(&binding.session_id),
                        binding,
                        self.pane_input_handlers.contains_key(&binding.session_id),
                    )
                    && self.logical_focused_terminal_view_binding(cx).as_ref() == Some(*binding)
                    && window.is_window_active()
                    && !window.has_active_prompt()
                    && !self.host_shutdown_requested
                    && !self.connection_prompt_modal_open
            })
            .cloned()
        {
            self.focus_reconnect_anchor(&binding, window, cx);
        } else {
            self.pending_pane_focus_intent = Some(PendingPaneFocusIntent {
                generation: self.pane_focus_intent_generation,
                tab_id: tab_id.clone(),
                pane_id: pane_id.clone(),
                session_id: session_id.clone(),
                restore_generation: self.workspace_restore_generations.get(&pane_id).copied(),
                expected_focus: window.focused(cx),
            });
        }
        self.set_reported_focus_session(session_id, cx);
        self.cancel_unfocused_pane_compositions(window, cx);
    }

    pub(super) fn remember_new_workspace_pane_focus_intent(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        restore_generation: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.pane_focus_intent_generation =
            self.pane_focus_intent_generation.wrapping_add(1).max(1);
        self.pending_pane_focus_intent = Some(PendingPaneFocusIntent {
            generation: self.pane_focus_intent_generation,
            tab_id,
            pane_id,
            session_id: None,
            restore_generation: Some(restore_generation),
            expected_focus: window.focused(cx),
        });
    }

    pub(super) fn remember_reconnect_pane_focus_intent(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        session_id: SessionId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        self.pane_focus_intent_generation =
            self.pane_focus_intent_generation.wrapping_add(1).max(1);
        self.pending_pane_focus_intent = Some(PendingPaneFocusIntent {
            generation: self.pane_focus_intent_generation,
            tab_id,
            pane_id,
            session_id: Some(session_id),
            restore_generation: None,
            expected_focus: window.focused(cx),
        });
    }

    pub(super) fn clear_pending_pane_focus(&mut self) {
        self.pending_pane_focus_intent = None;
        self.pane_focus_intent_generation =
            self.pane_focus_intent_generation.wrapping_add(1).max(1);
    }

    pub(super) fn invalidate_pane_input_handler(
        &mut self,
        session_id: &SessionId,
        cx: &mut Context<Self>,
    ) {
        self.cancel_quick_select_for_session(session_id, cx);
        self.cancel_keyboard_copy_for_session(session_id, cx);
        self.invalidate_serial_toolbar(session_id);
        self.invalidate_keyword_triggers(session_id);
        self.invalidate_ssh_drop(session_id);
        self.cancel_terminal_drag_for_session(session_id, cx);
        self.suspend_terminal_search(session_id, cx);
        self.terminal_tools_runtime.cancel_session(session_id);
        self.session_commands.cancel_pending(session_id);
        self.terminal_view_bindings.remove(session_id);
        self.visual_bells.remove(session_id);
        self.failed_session_resizes.remove(session_id);
        self.pane_input_binding_requests.remove(session_id);
        self.pane_input_binding_failures.remove(session_id);
        terminal_wheel::remove(&mut self.terminal_wheels, session_id);
        if let Some(cached) = self.terminal_command_contexts.remove(session_id) {
            self.command_line_projection
                .invalidate_binding(&cached.binding);
        }
        if let Some(registration) = self.pane_input_handlers.remove(session_id) {
            registration
                .entity
                .update(cx, |handler, cx| handler.invalidate(cx));
        }
        if self
            .suggestion_menu_binding
            .as_ref()
            .is_some_and(|binding| &binding.session_id == session_id)
        {
            self.terminal_command_suggestions.clear();
            self.suggestion_menu_binding = None;
            self.sync_suggestion_menu(cx);
        }
        self.refresh_commands_session(cx);
    }

    pub(super) fn retire_pane_input_handler_for_history(
        &mut self,
        session_id: &SessionId,
        observed_binding: Option<UiSessionBinding>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let binding =
            observed_binding.or_else(|| self.terminal_view_bindings.get(session_id).cloned());
        let should_focus_history = binding.as_ref().is_some_and(|binding| {
            let logical_binding_matches =
                self.logical_focused_terminal_view_binding(cx).as_ref() == Some(binding);
            let handler_is_focused =
                self.pane_input_handlers
                    .get(session_id)
                    .is_some_and(|registration| {
                        registration.binding == *binding
                            && registration
                                .entity
                                .read(cx)
                                .focus_handle()
                                .is_focused(window)
                    });
            let search_is_open = self
                .workspace_tools
                .get(session_id)
                .is_some_and(|tools| tools.read(cx).search_overlay().is_some());
            let app_overlay_is_open = self.host_shutdown_requested
                || self.connection_prompt_modal_open
                || self.quit_ready_intent.is_some();
            should_focus_terminal_history_after_exit(
                window.is_window_active(),
                window.has_active_prompt(),
                logical_binding_matches,
                handler_is_focused,
                search_is_open,
                app_overlay_is_open,
            )
        });
        let pane_id = self.workspace_runtime.pane_for_session(session_id).cloned();
        if let (Some(pane_id), Some(binding)) = (pane_id.as_ref(), binding.as_ref()) {
            let _ = self
                .workspace_runtime
                .retire_history_binding(pane_id, binding.clone());
        }
        let dropped = self.session_commands.cancel_pending(session_id);
        let in_flight_history_resize = self
            .session_commands
            .in_flight_history_resize_size(session_id);
        if let Some(pane_id) = pane_id {
            if dropped.history_resize_commands > 0 {
                let _ = self
                    .workspace_runtime
                    .reset_pending_history_view_resize_after_queue_cancel(
                        &pane_id,
                        session_id,
                        in_flight_history_resize,
                    );
            }
            let _ = self
                .workspace_runtime
                .clear_pending_transport_resize_after_exit(&pane_id, session_id);
        }
        let already_retired_same_binding = !self.pane_input_handlers.contains_key(session_id)
            && binding.is_some()
            && self.terminal_view_bindings.get(session_id) == binding.as_ref();
        if already_retired_same_binding {
            return;
        }
        self.invalidate_pane_input_handler(session_id, cx);
        if should_focus_history && let Some(binding) = binding.as_ref() {
            self.focus_reconnect_anchor(binding, window, cx);
        }
        if let Some(binding) = binding {
            self.terminal_view_bindings
                .insert(session_id.clone(), binding);
            self.reconcile_workspace_search_visibility(cx);
        }
    }

    fn focus_reconnect_anchor(
        &mut self,
        binding: &UiSessionBinding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        if let SessionOwner::Ui { tab_id, pane_id } = &binding.owner {
            self.remember_reconnect_pane_focus_intent(
                tab_id.clone(),
                pane_id.clone(),
                binding.session_id.clone(),
                window,
                cx,
            );
        }
    }

    pub(super) fn logical_focused_pane_binding(
        &self,
        cx: &Context<RootView>,
    ) -> Option<UiSessionBinding> {
        self.logical_focused_terminal_view_binding(cx)
            .filter(|binding| {
                self.pane_input_handlers
                    .get(&binding.session_id)
                    .is_some_and(|registration| registration.binding == *binding)
            })
    }

    pub(super) fn logical_focused_terminal_view_binding(
        &self,
        cx: &Context<RootView>,
    ) -> Option<UiSessionBinding> {
        if self.split_target_picker.read(cx).is_open() {
            return None;
        }
        if terminal_input_modal_blocked(
            logical_input_modal_blocked(
                self.connections_modal_is_active(),
                self.snippet_editor_modal_open,
                self.root_confirmation_owner.is_some(),
                self.pending_quit_intent.is_some(),
            ),
            self.quick_open_modal_open,
        ) {
            return None;
        }

        if self.center_panel != CenterPanel::Terminal {
            return None;
        }
        let snapshot = self.workspace_controller.as_ref()?.snapshot();
        let tab_id = snapshot.active_tab_id.as_ref()?;
        let active_tab = snapshot
            .terminal_tabs
            .iter()
            .find(|tab| tab.id() == tab_id)?;
        let layout = active_tab.terminal_layout()?;
        let pane_id = snapshot
            .focused_pane_id
            .as_ref()
            .filter(|pane_id| layout.contains_pane(pane_id))
            .cloned()
            .or_else(|| layout.pane_ids().into_iter().next())?;
        let pane = self.workspace_runtime.pane(&pane_id)?;
        let history_binding = self.terminal_view_bindings.get(pane.session_id.as_ref()?)?;
        let close_failed_history = pane.phase == RuntimePanePhase::CloseFailed
            && self
                .workspace_runtime
                .close_failed_history_binding_matches(&pane_id, history_binding);
        if (pane.phase != RuntimePanePhase::Ready && !close_failed_history)
            || &pane.tab_id != tab_id
        {
            return None;
        }
        let session_id = pane.session_id.as_ref()?;
        let binding = self.terminal_view_bindings.get(session_id)?;
        let expected_owner = SessionOwner::Ui {
            tab_id: tab_id.clone(),
            pane_id,
        };
        (binding.session_id == *session_id && binding.owner == expected_owner)
            .then(|| binding.clone())
    }

    pub(super) fn pane_input_binding_is_focused(
        &self,
        binding: &UiSessionBinding,
        window: &Window,
        cx: &Context<Self>,
    ) -> bool {
        let Some(registration) = self.pane_input_handlers.get(&binding.session_id) else {
            return false;
        };
        let focus_handle_is_focused = registration
            .entity
            .read(cx)
            .focus_handle()
            .is_focused(window);
        pane_input::input_binding_is_focused(
            binding,
            &registration.binding,
            self.logical_focused_pane_binding(cx).as_ref(),
            focus_handle_is_focused,
        )
    }

    pub(super) fn cancel_unfocused_pane_compositions(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let logical_binding = self.logical_focused_pane_binding(cx);
        let logical_view_binding = self.logical_focused_terminal_view_binding(cx);
        let drag_sessions = self
            .terminal_view_bindings
            .values()
            .filter(|binding| {
                let physical_focus = self
                    .pane_input_handlers
                    .get(&binding.session_id)
                    .map(|registration| {
                        registration
                            .entity
                            .read(cx)
                            .focus_handle()
                            .is_focused(window)
                    })
                    .unwrap_or_else(|| self.focus_handle.is_focused(window));
                !window.is_window_active()
                    || !physical_focus
                    || logical_view_binding.as_ref() != Some(*binding)
            })
            .map(|binding| binding.session_id.clone())
            .collect::<Vec<_>>();
        for session_id in drag_sessions {
            self.cancel_terminal_drag_for_session(&session_id, cx);
        }
        let to_cancel = self
            .pane_input_handlers
            .values()
            .filter_map(|registration| {
                let has_physical_focus = registration
                    .entity
                    .read(cx)
                    .focus_handle()
                    .is_focused(window);
                let is_current = window.is_window_active()
                    && has_physical_focus
                    && logical_binding.as_ref() == Some(&registration.binding);
                (!is_current && registration.entity.read(cx).needs_focus_loss_cancellation())
                    .then(|| registration.entity.clone())
            })
            .collect::<Vec<_>>();
        for handler in to_cancel {
            handler.update(cx, |handler, cx| handler.cancel_for_focus_loss(cx));
        }
    }

    pub(super) fn cancel_terminal_drag_for_session(
        &mut self,
        session_id: &SessionId,
        cx: &mut Context<Self>,
    ) {
        if let Some(tools) = self.workspace_tools.get(session_id) {
            tools.update(cx, |tools, cx| tools.cancel_canvas_selection_gesture(cx));
        }
    }

    pub(super) fn handle_pane_input_event(
        &mut self,
        event: &PaneTerminalInputEvent,
        cx: &mut Context<Self>,
    ) {
        let text_probe = if pane_input::ime_diagnostics_enabled() {
            match &event.event {
                TerminalInputEvent::Text(text) => Some((
                    text.encode_utf16().count() as u64,
                    event.binding.session_generation,
                )),
                _ => None,
            }
        } else {
            None
        };
        if let Some((utf16_units, session_generation)) = text_probe {
            tracing::info!(
                event = "TERMINAL_IME_DIAGNOSTIC",
                phase = 20_u64,
                count = utf16_units,
                ime_session_generation = session_generation
            );
        }
        let Some(registration) = self.pane_input_handlers.get(&event.binding.session_id) else {
            if text_probe.is_some() {
                tracing::info!(
                    event = "TERMINAL_IME_DIAGNOSTIC",
                    phase = 21_u64,
                    ime_reason = 1_u64
                );
            }
            return;
        };
        let is_key_release = matches!(
            &event.event,
            TerminalInputEvent::Key(TerminalKeyEvent {
                phase: KeyPhase::Release,
                ..
            })
        );
        if registration.binding != event.binding
            || (!is_key_release
                && self.logical_focused_pane_binding(cx).as_ref() != Some(&event.binding))
        {
            if text_probe.is_some() {
                tracing::info!(
                    event = "TERMINAL_IME_DIAGNOSTIC",
                    phase = 21_u64,
                    ime_reason = if registration.binding != event.binding {
                        2_u64
                    } else {
                        3_u64
                    }
                );
            }
            return;
        }
        if matches!(
            (&event.event, event.text_origin),
            (
                TerminalInputEvent::Text(text),
                Some(PaneTextOrigin::Plain)
            ) if self.consume_duplicate_key_commit(&event.binding.session_id, text)
        ) {
            if text_probe.is_some() {
                tracing::info!(
                    event = "TERMINAL_IME_DIAGNOSTIC",
                    phase = 21_u64,
                    ime_reason = 4_u64
                );
            }
            return;
        }
        if text_probe.is_some() {
            tracing::info!(event = "TERMINAL_IME_DIAGNOSTIC", phase = 22_u64);
        }
        if super::session_queue::is_broadcastable_input(&event.event)
            && !self.typed_sessions.contains(&event.binding.session_id)
        {
            self.typed_sessions
                .insert(event.binding.session_id.clone());
        }
        let broadcast_active = matches!(&event.binding.owner, SessionOwner::Ui { .. })
            && self.center_panel == CenterPanel::Terminal
            && self.focused_terminal_session_id().as_ref() == Some(&event.binding.session_id)
            && self.broadcast_session_ids.is_some();
        if broadcast_active {
            self.terminal_command_suggestions.clear();
            self.suggestion_menu_binding = None;
            self.sync_suggestion_menu(cx);
            self.enqueue_session_command(
                SessionCommand::Input {
                    session_id: event.binding.session_id.clone(),
                    event: event.event.clone(),
                },
                cx,
            );
            return;
        }
        let projection = if self
            .pane_input_handlers
            .get(&event.binding.session_id)
            .is_some_and(|registration| registration.entity.read(cx).is_composing())
        {
            UiInputProjection::Invalidates
        } else {
            tracked_projection_for_input(&event.binding.owner, event)
        };
        let suspended_suggestions = self.is_active_suggestion_binding(&event.binding)
            && !matches!(&event.event, TerminalInputEvent::Focus(_))
            && !is_key_release;
        if suspended_suggestions {
            self.terminal_command_suggestions
                .suspend_for_pending_input();
            self.sync_suggestion_menu(cx);
        }
        let plain_text_origin = matches!(
            (&event.event, event.text_origin),
            (TerminalInputEvent::Text(_), Some(PaneTextOrigin::Plain))
        );
        let accepted = self.enqueue_session_command(
            SessionCommand::UiInput(Box::new({
                let mut work = super::session_queue::UiInputWork::new(
                    UiTerminalInputRequest {
                        binding: event.binding.clone(),
                        expected_context: None,
                        projection,
                        event: event.event.clone(),
                    },
                    None,
                );
                work.plain_text_origin = plain_text_origin;
                work
            })),
            cx,
        );
        if !accepted && suspended_suggestions {
            let mode = self.terminal_command_suggestions.active_mode();
            self.request_suggestion_snapshot(event.binding.clone(), mode, false, cx);
        }
    }
}

fn should_focus_terminal_history_after_exit(
    window_is_active: bool,
    prompt_is_open: bool,
    logical_binding_matches: bool,
    handler_is_focused: bool,
    search_is_open: bool,
    app_overlay_is_open: bool,
) -> bool {
    window_is_active
        && !prompt_is_open
        && logical_binding_matches
        && handler_is_focused
        && !search_is_open
        && !app_overlay_is_open
}

fn is_retired_history_binding(
    current_binding: Option<&UiSessionBinding>,
    expected_binding: &UiSessionBinding,
    has_input_handler: bool,
) -> bool {
    !has_input_handler && current_binding == Some(expected_binding)
}

#[cfg(test)]
#[path = "../../tests/unit/root_pane_input_focus.rs"]
mod history_focus_tests;
