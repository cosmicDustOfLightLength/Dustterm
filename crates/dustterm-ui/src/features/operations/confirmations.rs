//! Texts for dangerous operations; the root layer shows the dialog.

use gpui_kit::{
    AnyElement, ClickEvent, Context, IntoElement, Window,
    assets::IconName,
    component::{
        Disableable,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
};
use dustterm_domain::operations::{ComposeAction, ContainerRuntime, ForwardKind};

use super::forms::{ForwardFormTransition, next_forward_form_open};
use super::{ContainerPanelContext, OperationsEvent, OperationsView};
use crate::theme::ThemeTokens;

impl OperationsView {
    pub(crate) fn is_forward_form_open(&self) -> bool {
        self.inputs
            .as_ref()
            .is_some_and(|inputs| inputs.forward_form_open)
    }

    pub(crate) fn request_tmux_create_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.root_confirmation_active()
            || self.tmux.phase() != super::state::SectionPhase::Ready
            || !super::actions::tmux_session_creation_enabled(
                self.busy,
                self.tmux_target_available(),
                self.tmux.data().map(|snapshot| &snapshot.capability),
            )
        {
            return;
        }
        self.ensure_inputs(window, cx);
        let target = self.tmux_target();
        let frozen_working_directory = self
            .tmux_attach_binding
            .as_ref()
            .filter(|binding| binding.target.matches_tmux_target(&target))
            .and_then(|binding| binding.working_directory.clone());
        let target_label = target
            .host_id
            .as_ref()
            .map(|host_id| self.host_display_label(host_id))
            .unwrap_or_else(|| crate::locale::text("Local").to_string());
        let existing_names = self
            .tmux
            .data()
            .map(|snapshot| {
                snapshot
                    .sessions
                    .iter()
                    .map(|session| session.name.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
        let name = super::render::tmux::default_tmux_session_name(
            frozen_working_directory.as_deref(),
            &target_label,
            &timestamp,
            &existing_names,
        );
        self.tmux_create_cwd_snapshot = Some(frozen_working_directory.clone());
        if let Some(inputs) = self.inputs.as_ref() {
            inputs
                .tmux_name
                .update(cx, |state, cx| state.set_value(name, window, cx));
            inputs.tmux_working_directory.update(cx, |state, cx| {
                state.set_value(
                    frozen_working_directory.clone().unwrap_or_default(),
                    window,
                    cx,
                );
            });
        }
        self.tmux_dialog_context = Some((target, self.tmux_view_generation));
        self.tmux_create_form_open = true;
        self.status = None;
        cx.emit(OperationsEvent::RootConfirmationChanged);
        cx.notify();
    }

    pub(super) fn request_tmux_rename_dialog(
        &mut self,
        session_id: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy
            || self.root_confirmation_active()
            || !self.tmux_target_available()
            || self.tmux.phase() != super::state::SectionPhase::Ready
        {
            return;
        }
        let Some(session) = self.tmux.data().and_then(|snapshot| {
            snapshot
                .sessions
                .iter()
                .find(|session| session.id == session_id)
                .cloned()
        }) else {
            return;
        };
        let name = session.name.clone();
        self.prepare_tmux_rename(session_id, name, window, cx);
        self.tmux_dialog_context = Some((self.tmux_target(), self.tmux_view_generation));
        self.tmux_dialog_session = Some(session);
        self.status = None;
        cx.emit(OperationsEvent::RootConfirmationChanged);
        cx.notify();
    }

    pub(super) fn request_tmux_kill_dialog(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.busy
            || self.root_confirmation_active()
            || !self.tmux_target_available()
            || self.tmux.phase() != super::state::SectionPhase::Ready
        {
            return;
        }
        let Some(session) = self.tmux.data().and_then(|snapshot| {
            snapshot
                .sessions
                .iter()
                .find(|session| session.id == session_id)
                .cloned()
        }) else {
            return;
        };
        self.tmux_dialog_context = Some((self.tmux_target(), self.tmux_view_generation));
        self.tmux_dialog_session = Some(session);
        self.tmux_pending_kill = Some(session_id);
        self.status = None;
        cx.emit(OperationsEvent::RootConfirmationChanged);
        cx.notify();
    }

    pub(super) fn tmux_dialog_submission_enabled(&self) -> bool {
        !self.busy
            && self.active
            && self.tmux_target_available()
            && self.tmux.phase() == super::state::SectionPhase::Ready
            && self
                .tmux_dialog_context
                .as_ref()
                .is_some_and(|(target, generation)| {
                    target == &self.tmux_target() && *generation == self.tmux_view_generation
                })
            && self.tmux_dialog_session_is_current()
    }

    fn tmux_dialog_session_is_current(&self) -> bool {
        self.tmux_dialog_session.as_ref().is_none_or(|expected| {
            super::state::tmux_confirmation_session_matches(
                expected,
                self.tmux.data().and_then(|snapshot| {
                    snapshot
                        .sessions
                        .iter()
                        .find(|session| session.id == expected.id)
                }),
            )
        })
    }

    pub(super) fn reconcile_tmux_dialog_session(&mut self, cx: &mut Context<Self>) {
        let Some(expected) = self.tmux_dialog_session.as_ref() else {
            return;
        };
        if self.busy || expected.created_at.is_some() && self.tmux_dialog_session_is_current() {
            return;
        }
        self.clear_tmux_dialog();
        let notice = crate::locale::text(
            "The session changed or its original identity could not be verified. Select it again.",
        );
        self.status = Some(match self.status.take() {
            Some(previous) => format!("{previous}\n{notice}"),
            None => notice.to_string(),
        });
        cx.emit(OperationsEvent::RootConfirmationChanged);
        cx.notify();
    }

    pub(super) fn ensure_tmux_dialog_current(&mut self, cx: &mut Context<Self>) -> bool {
        if self.tmux_dialog_submission_enabled() {
            return true;
        }
        let same_context = self.active
            && self.tmux_target_available()
            && self
                .tmux_dialog_context
                .as_ref()
                .is_some_and(|(target, generation)| {
                    target == &self.tmux_target() && *generation == self.tmux_view_generation
                });
        if !same_context || !self.tmux_dialog_session_is_current() {
            self.clear_tmux_dialog();
            self.status = Some(
                crate::locale::text(
                    "The tmux target or session changed. Verify it and reopen the operation.",
                )
                .to_string(),
            );
            cx.emit(OperationsEvent::RootConfirmationChanged);
        } else if self.status.is_none() {
            self.status = Some(
                crate::locale::text("Refresh sessions and wait for verification to finish.")
                    .to_string(),
            );
        }
        cx.notify();
        false
    }

    pub(crate) fn clear_tmux_dialog(&mut self) {
        self.tmux_create_form_open = false;
        self.tmux_rename_target = None;
        self.tmux_pending_kill = None;
        self.tmux_dialog_context = None;
        self.tmux_create_cwd_snapshot = None;
        self.tmux_dialog_session = None;
    }

    pub(crate) fn root_confirmation_max_width(&self) -> f32 {
        if self
            .inputs
            .as_ref()
            .is_some_and(|inputs| inputs.forward_form_open)
        {
            1024.
        } else if self.container_delete_confirmation.is_some() || self.tmux_dialog_context.is_some()
        {
            576.
        } else {
            680.
        }
    }

    pub(crate) fn root_confirmation_active(&self) -> bool {
        self.compose_pending_down.is_some()
            || self.container_delete_confirmation.is_some()
            || self.forward_pending_delete.is_some()
            || self.tmux_dialog_context.is_some()
            || self
                .inputs
                .as_ref()
                .is_some_and(|inputs| inputs.forward_form_open)
    }

    pub(crate) fn focus_root_confirmation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_container_delete(window, cx) {
            return;
        }
        let input = self.inputs.as_ref().and_then(|inputs| {
            if self.tmux_create_form_open {
                Some(inputs.tmux_name.clone())
            } else if self.tmux_rename_target.is_some() {
                Some(inputs.tmux_rename.clone())
            } else if inputs.forward_form_open {
                Some(inputs.forward_name.clone())
            } else {
                None
            }
        });
        if let Some(input) = input {
            input.update(cx, |input, cx| input.focus(window, cx));
            return;
        }
        if self.tmux_dialog_context.is_some() || self.container_delete_confirmation.is_some() {
            return;
        }
        let focus = self
            .confirmation_focus
            .get_or_insert_with(|| cx.focus_handle());
        window.focus(focus, cx);
    }

    pub(crate) fn cancel_forward_form(&mut self, cx: &mut Context<Self>) {
        if !self
            .inputs
            .as_ref()
            .is_some_and(|inputs| inputs.forward_form_open)
        {
            return;
        }
        self.cancel_root_confirmation(cx);
    }

    pub(crate) fn cancel_root_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.container_delete_confirmation.is_some() {
            self.dismiss_container_delete_confirmation(cx);
            return;
        }
        if self.busy {
            return;
        }
        if self.forward_save_pending.is_some() {
            self.archive_forward_save_review(cx);
            return;
        }
        self.compose_pending_down = None;
        self.container_delete_confirmation = None;
        self.compose_pending_context = None;
        self.confirmed_compose_down = None;
        self.forward_pending_delete = None;
        self.clear_tmux_dialog();
        if let Some(inputs) = self.inputs.as_mut() {
            inputs.reset_forward_drafts();
            inputs.forward_form_open =
                next_forward_form_open(inputs.forward_form_open, ForwardFormTransition::Cancel);
        }
        self.forward_edit_expected = None;
        self.forward_edit_was_active = false;
        self.forward_edit_transient_id = None;
        self.forward_add_host_expected = None;
        self.forward_form_error = None;
        self.status = None;
        self.status_is_success = false;
        cx.emit(OperationsEvent::RootConfirmationChanged);
        cx.notify();
    }

    pub(crate) fn confirm_root_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if let Some(pending) = self.forward_save_pending.as_ref() {
            if self.is_forward_form_open()
                && self.forward_form_host_id().as_ref() == Some(&pending.config.host_id)
            {
                self.reconcile_forward_save(cx);
            }
            return;
        }
        if self.is_forward_form_open() {
            self.save_forward(self.default_start_after_forward_save(), cx);
            return;
        }
        if self.container_delete_confirmation.is_some() {
            self.confirm_container_delete(cx);
            return;
        }
        if self.tmux_dialog_context.is_some() {
            if self.tmux_create_form_open {
                self.create_tmux_session(cx);
            } else if self.tmux_rename_target.is_some() {
                self.rename_tmux_session(cx);
            } else if let Some(session_id) = self.tmux_pending_kill.clone() {
                self.kill_tmux_session(session_id, cx);
            }
            return;
        }
        if let Some(target) = self.compose_pending_down.clone() {
            if !self.compose_mutation_allowed(&target) {
                self.compose_pending_down = None;
                self.compose_pending_context = None;
                self.confirmed_compose_down = None;
                self.status = Some(
                    crate::locale::text(
                        "The Compose target or list changed. Refresh and select it again.",
                    )
                    .to_string(),
                );
                cx.emit(OperationsEvent::RootConfirmationChanged);
                cx.notify();
                return;
            }
            self.compose_pending_down = None;
            let context = self.compose_pending_context.take();
            cx.emit(OperationsEvent::RootConfirmationChanged);
            if let Some(context) = context {
                if self.active
                    && self.container_panel_context.as_ref() == Some(&context)
                    && matches!(
                        context,
                        ContainerPanelContext::Host { .. }
                            | ContainerPanelContext::WorkspaceHost { .. }
                    )
                    && self.host_target == target.host_id
                    && self.runtime == target.runtime
                {
                    self.confirmed_compose_down = Some((context.clone(), target.clone()));
                    cx.emit(OperationsEvent::ComposeMutationRequested {
                        context,
                        target,
                        action: ComposeAction::Down,
                    });
                }
            } else {
                self.execute_compose(target, ComposeAction::Down, cx);
            }
        } else if let Some((expected, _)) = self.forward_pending_delete.clone() {
            self.delete_forward_definition(expected, cx);
        }
    }

    pub(crate) fn render_root_confirmation(
        &self,
        theme: ThemeTokens,
        available_width: f32,
        available_height: f32,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let theme = if self.compact_layout {
            theme.for_tool_panel()
        } else {
            theme
        };
        if self.container_delete_confirmation.is_some() {
            return self.render_container_delete(theme, cx);
        }
        if self.tmux_dialog_context.is_some() {
            return self.render_tmux_dialog(theme, available_width, cx);
        }
        if self
            .inputs
            .as_ref()
            .is_some_and(|inputs| inputs.forward_form_open)
        {
            return Some(self.render_forward_form_modal(
                theme,
                available_width,
                available_height,
                cx,
            ));
        }
        let (title, summary_rows, warning_note, confirm_label) = if let Some(target) =
            self.compose_pending_down.as_ref()
        {
            let host = target.host_id.as_ref().map_or_else(
                || crate::locale::text("Local").to_string(),
                |host_id| self.host_display_label(host_id),
            );
            let runtime = runtime_display_label(target.runtime);
            let rows = vec![
                (crate::locale::text("Target"), format!("{host} · {runtime}")),
                (
                    crate::locale::text("Compose project"),
                    target.project.clone(),
                ),
                (crate::locale::text("Directory"), target.working_dir.clone()),
                (
                    crate::locale::text("Config files"),
                    target.config_files.join(" → "),
                ),
            ];
            (
                crate::locale::text("Remove Compose project"),
                rows,
                crate::locale::text(
                    "Containers and project networks will be removed while persistent volumes are preserved. You can start the project again here.",
                ),
                crate::locale::text("Confirm down"),
            )
        } else {
            let (expected, _) = self.forward_pending_delete.as_ref()?;
            let host = self.host_display_label(&expected.config.host_id);
            let kind = forward_kind_display_label(expected.config.kind);
            let destination = expected.config.destination.as_ref().map_or_else(
                || crate::locale::text("SOCKS5 dynamic destination").to_string(),
                ToString::to_string,
            );
            let rows = vec![
                (
                    crate::locale::text("Tunnel name"),
                    expected.config.name.clone(),
                ),
                (crate::locale::text("SSH host"), host),
                (crate::locale::text("Type"), kind.to_string()),
                (
                    crate::locale::text("Listen"),
                    expected.config.bind.to_string(),
                ),
                (crate::locale::text("Destination"), destination),
            ];
            (
                crate::locale::text("Delete port forward"),
                rows,
                crate::locale::text(
                    "If this tunnel is currently running, it will be stopped before its saved definition is deleted. This cannot be undone.",
                ),
                crate::locale::text("Confirm delete"),
            )
        };
        let cancel_mutation_requested = self.mutation_cancel_requested();
        Some(
            div()
                .id("operations-root-confirmation")
                .w_full()
                .flex()
                .flex_col()
                .gap_3()
                .p_4()
                .bg(theme.materials.chrome)
                .text_color(theme.foreground)
                .rounded_lg()
                .when_some(self.confirmation_focus.as_ref(), |view, focus| {
                    view.track_focus(focus)
                })
                .child(
                    div()
                        .text_size(theme.text_heading)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .p_3()
                        .rounded(theme.radius)
                        .bg(theme.secondary)
                        .children(summary_rows.into_iter().map(|(label, value)| {
                            div()
                                .w_full()
                                .min_w_0()
                                .flex()
                                .items_start()
                                .gap_2()
                                .child(
                                    div()
                                        .w_24()
                                        .flex_shrink_0()
                                        .text_size(theme.text_xs)
                                        .text_color(theme.muted)
                                        .child(label),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_size(theme.text_sm)
                                        .text_color(theme.foreground)
                                        .child(value),
                                )
                        })),
                )
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(warning_note),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .justify_end()
                        .gap_2()
                        .when(self.busy && self.can_cancel_mutation(), |actions| {
                            actions.child(
                                Button::new("operations-root-confirm-cancel-mutation")
                                    .compact()
                                    .ghost()
                                    .icon(IconName::X)
                                    .label(if cancel_mutation_requested {
                                        crate::locale::text("Cancelling…")
                                    } else {
                                        crate::locale::text("Cancel operation")
                                    })
                                    .disabled(cancel_mutation_requested)
                                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                        view.cancel_operation_mutation(cx)
                                    })),
                            )
                        })
                        .child(
                            Button::new("operations-root-confirm-cancel")
                                .compact()
                                .ghost()
                                .icon(IconName::X)
                                .label(crate::locale::text("Cancel"))
                                .disabled(self.busy)
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                    view.cancel_root_confirmation(cx)
                                })),
                        )
                        .child(
                            Button::new("operations-root-confirm-submit")
                                .compact()
                                .danger()
                                .icon(IconName::Trash)
                                .label(confirm_label)
                                .disabled(self.busy)
                                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                    view.confirm_root_confirmation(cx)
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn runtime_display_label(runtime: ContainerRuntime) -> &'static str {
    match runtime {
        ContainerRuntime::Docker => "Docker",
        ContainerRuntime::Podman => "Podman",
    }
}

fn forward_kind_display_label(kind: ForwardKind) -> gpui_kit::SharedString {
    match kind {
        ForwardKind::Local => crate::locale::text("Local forward (-L)"),
        ForwardKind::Remote => crate::locale::text("Remote forward (-R)"),
        ForwardKind::Dynamic => crate::locale::text("Local SOCKS5 proxy (-D)"),
        ForwardKind::RemoteDynamic => crate::locale::text("Remote SOCKS5 proxy (-R)"),
    }
}
