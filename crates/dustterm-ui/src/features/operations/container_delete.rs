//! Deleting a container uses the name and target the user saw, not the row selected later.

use gpui_kit::{
    AnyElement, ClipboardItem, Context, Entity, IntoElement, Subscription, Window,
    assets::IconName,
    component::{
        ActiveTheme as _, Disableable,
        button::{Button, ButtonVariants},
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::*,
};
use dustterm_domain::operations::{ContainerAction, ContainerTarget};

use super::{
    OperationsEvent, OperationsView, container_panel::ContainerPanelActionTicket,
    state::ContainerMutationRequest,
};
use crate::{theme::ThemeTokens, ui_button::icon_button};

pub(super) struct ContainerDeleteConfirmation {
    target: ContainerTarget,
    name: String,
    action: ContainerAction,
    ticket: ContainerPanelActionTicket,
    input: Entity<InputState>,
    _subscription: Subscription,
}

impl OperationsView {
    pub(super) fn request_remove_container(
        &mut self,
        target: ContainerTarget,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_container_lifecycle_confirmation(
            target,
            name,
            ContainerAction::Remove,
            window,
            cx,
        );
    }

    pub(super) fn dismiss_container_delete_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.container_delete_confirmation.take().is_none() {
            return;
        }
        cx.emit(OperationsEvent::RootConfirmationChanged);
        cx.notify();
    }

    pub(super) fn request_container_lifecycle_confirmation(
        &mut self,
        target: ContainerTarget,
        name: String,
        action: ContainerAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy
            || self.root_confirmation_active()
            || name.is_empty()
            || !self.container_mutation_allowed(&target)
        {
            return;
        }
        let ticket = self.container_action_ticket(Some(target.clone()));
        if !self.container_action_ticket_is_current(&ticket, Some(&target)) {
            return;
        }
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(name.clone()));
        let subscription = cx.subscribe(&input, |view, _, event, cx| {
            if matches!(
                event,
                InputEvent::PressEnter {
                    secondary: false,
                    shift: false
                }
            ) {
                view.confirm_container_delete(cx);
            }
            cx.notify();
        });
        self.container_delete_confirmation = Some(ContainerDeleteConfirmation {
            target,
            name,
            action,
            ticket,
            input,
            _subscription: subscription,
        });
        self.status = None;
        cx.emit(OperationsEvent::RootConfirmationChanged);
        cx.notify();
    }

    pub(super) fn confirm_container_delete(&mut self, cx: &mut Context<Self>) {
        let Some(confirmation) = self.container_delete_confirmation.as_ref() else {
            return;
        };
        if self.busy
            || (confirmation.action == ContainerAction::Remove
                && confirmation.input.read(cx).value().as_str() != confirmation.name)
        {
            return;
        }
        if !self
            .container_action_ticket_is_current(&confirmation.ticket, Some(&confirmation.target))
            || !self.container_mutation_allowed(&confirmation.target)
        {
            self.container_delete_confirmation = None;
            self.status = Some(
                crate::locale::text(
                    "The container target or list changed. Refresh and select it again.",
                )
                .to_string(),
            );
            cx.emit(OperationsEvent::RootConfirmationChanged);
            cx.notify();
            return;
        }
        let confirmation = self
            .container_delete_confirmation
            .take()
            .expect("checked confirmation");
        self.request_container_mutation(
            ContainerMutationRequest {
                target: confirmation.target,
                action: confirmation.action,
                force: false,
            },
            &confirmation.ticket,
            cx,
        );
        cx.emit(OperationsEvent::RootConfirmationChanged);
        cx.notify();
    }

    pub(super) fn focus_container_delete(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(confirmation) = self.container_delete_confirmation.as_ref() else {
            return false;
        };
        if confirmation.action != ContainerAction::Remove {
            return false;
        }
        confirmation
            .input
            .update(cx, |input, cx| input.focus(window, cx));
        true
    }

    pub(super) fn render_container_delete(
        &self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let confirmation = self.container_delete_confirmation.as_ref()?;
        let removing = confirmation.action == ContainerAction::Remove;
        let current_input = confirmation.input.read(cx).value().to_string();
        let matches_name = current_input == confirmation.name;
        let show_mismatch_error = removing && !current_input.is_empty() && !matches_name;
        let can_delete = !self.busy
            && (!removing || matches_name)
            && self.container_action_ticket_is_current(
                &confirmation.ticket,
                Some(&confirmation.target),
            );
        let (title, description, default_helper) =
            container_lifecycle_copy(confirmation.action, &confirmation.name);
        let helper = if show_mismatch_error {
            crate::locale::text("The entered name does not match the target container name.")
        } else if removing && matches_name {
            crate::locale::text("Container name matches; ready to delete.")
        } else {
            default_helper
        };
        let mono_font = cx.theme().mono_font_family.clone();
        let copy_name = confirmation.name.clone();
        let confirm = Button::new("container-delete-submit")
            .icon(IconName::Check)
            .label(title.clone())
            .disabled(!can_delete)
            .on_click(cx.listener(|view, _, _, cx| view.confirm_container_delete(cx)));
        let confirm = match confirmation.action {
            ContainerAction::Stop | ContainerAction::Remove => confirm.danger(),
            ContainerAction::Restart | ContainerAction::Start => confirm.primary(),
        };
        Some(
            div()
                .id("container-delete-confirmation")
                .w_full()
                .h_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .text_color(theme.foreground)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(theme.metrics.section_gap)
                        .border_b_1()
                        .border_color(theme.border)
                        .px(theme.metrics.dialog_padding)
                        .py(theme.metrics.section_gap)
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap_1()
                                .child(
                                    div()
                                        .text_size(theme.text_heading)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .child(title),
                                )
                                .child(
                                    div()
                                        .text_size(theme.text_sm)
                                        .text_color(theme.muted)
                                        .child(description),
                                ),
                        )
                        .child(
                            icon_button(
                                "container-confirm-close",
                                IconName::Close,
                                crate::locale::text("Close dialog"),
                            )
                            .w(theme.metrics.control_height)
                            .h(theme.metrics.control_height)
                            .rounded(theme.control_radius)
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.dismiss_container_delete_confirmation(cx)
                            })),
                        ),
                )
                .child(
                    div()
                        .id("container-lifecycle-confirmation-body")
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(theme.metrics.gap)
                        .px(theme.metrics.dialog_padding)
                        .py(theme.metrics.section_gap)
                        .when(removing, |surface| {
                            let badge_name = confirmation.name.clone();
                            let copy_tooltip = crate::locale::text("Copy container name");
                            surface.child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(theme.metrics.gap)
                                    .child(
                                        div()
                                            .w_full()
                                            .min_w_0()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(theme.metrics.gap)
                                            .child(
                                                div()
                                                    .text_size(theme.text_xs)
                                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                                    .text_color(theme.field_label)
                                                    .child(crate::locale::text("Container name")),
                                            )
                                            .child(
                                                div()
                                                    .min_w_0()
                                                    .flex()
                                                    .items_center()
                                                    .gap_1()
                                                    .px_2()
                                                    .py_0p5()
                                                    .rounded(theme.radius_sm)
                                                    .bg(theme.secondary)
                                                    .child(
                                                        div()
                                                            .min_w_0()
                                                            .truncate()
                                                            .font_family(mono_font)
                                                            .text_size(theme.text_xs)
                                                            .text_color(theme.foreground)
                                                            .child(badge_name),
                                                    )
                                                    .child(
                                                        icon_button(
                                                            "container-delete-copy-name",
                                                            IconName::Copy,
                                                            copy_tooltip.clone(),
                                                        )
                                                        .tooltip(copy_tooltip)
                                                        .on_click(move |_, _, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    copy_name.clone(),
                                                                ),
                                                            );
                                                        }),
                                                    ),
                                            ),
                                    )
                                    .child(gpui_kit::Styled::h(
                                        Input::new(&confirmation.input),
                                        theme.metrics.control_height,
                                    )),
                            )
                        })
                        .child(
                            div()
                                .text_size(theme.text_xs)
                                .text_color(if show_mismatch_error {
                                    theme.error
                                } else {
                                    theme.muted
                                })
                                .child(helper),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .border_t_1()
                        .border_color(theme.border)
                        .px(theme.metrics.dialog_padding)
                        .py(theme.metrics.section_gap)
                        .child(
                            crate::ui_surface::dialog_actions(theme)
                                .child(
                                    Button::new("container-delete-cancel")
                                        .ghost()
                                        .icon(IconName::X)
                                        .label(crate::locale::text("Cancel"))
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            view.cancel_root_confirmation(cx)
                                        })),
                                )
                                .child(confirm),
                        ),
                )
                .into_any_element(),
        )
    }
}

fn container_lifecycle_copy(
    action: ContainerAction,
    name: &str,
) -> (
    gpui_kit::SharedString,
    gpui_kit::SharedString,
    gpui_kit::SharedString,
) {
    use crate::locale::text;
    match action {
        ContainerAction::Stop => (
            text("Stop container"),
            text(format!(
                "Stopping {name} interrupts processes running inside it."
            )),
            text("The container can be started again after it stops."),
        ),
        ContainerAction::Restart => (
            text("Restart container"),
            text(format!(
                "Restarting {name} stops and then starts the container."
            )),
            text("Use when a service is stuck or needs to reload its configuration."),
        ),
        ContainerAction::Remove => (
            text("Delete container"),
            text(format!(
                "Deleting {name} removes the container. Data that is not persisted may be lost."
            )),
            text("Enter the full container name to confirm deletion."),
        ),
        ContainerAction::Start => (
            text("Start container"),
            text(format!("Start {name}.")),
            text("Enter the container terminal after it starts."),
        ),
    }
}
