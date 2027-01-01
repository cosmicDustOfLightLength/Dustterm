//! Draws the navigation, the host summary and the actions.

use gpui_kit::{
    AnyElement, ClickEvent, Context, Focusable, InteractiveElement as _, IntoElement, Render,
    StatefulInteractiveElement as _, Window,
    assets::IconName,
    component::{
        Disableable, FocusTrapElement as _, Sizable as _,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::Input,
    },
    div,
    prelude::*,
    px, rems,
};
use dustterm_application::connections::management::ManagedHost;
use dustterm_application::preferences::VersionedProfile;
use dustterm_domain::preferences::{ConfigurationMode, TerminalProfile};

use gpui_kit::component::select::Select;

use crate::theme::ThemeTokens;
use crate::ui_button::icon_button;

use super::{
    form_render::render_editor,
    panel::ConnectionsPanel,
};

impl ConnectionsPanel {
    pub(crate) fn render_root_confirmation_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.start_configuration_watch(cx);
        let theme = ThemeTokens::current(window, cx);
        let layers = confirmation_layers(self, theme, true, cx);
        (!layers.is_empty()).then(|| {
            div()
                .id("workbench-connections-confirmation-layer")
                .debug_selector(|| "workbench-connections-confirmation-layer".to_owned())
                .absolute()
                .inset_0()
                .occlude()
                .on_click(|_, _, cx| cx.stop_propagation())
                .children(layers)
                .into_any_element()
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ConnectionsConfirmationLayer {
    HostDeletion,
    GroupDeletion,
    LocalHostDeletion,
}

pub(super) fn confirmation_layer_plan(
    host_deletion: bool,
    group_deletion: bool,
    local_host_deletion: bool,
) -> Vec<ConnectionsConfirmationLayer> {
    let mut layers = Vec::new();
    if host_deletion {
        layers.push(ConnectionsConfirmationLayer::HostDeletion);
    }
    if group_deletion {
        layers.push(ConnectionsConfirmationLayer::GroupDeletion);
    }
    if local_host_deletion {
        layers.push(ConnectionsConfirmationLayer::LocalHostDeletion);
    }
    layers
}

pub(super) fn root_confirmation_layer_plan(
    host_deletion: bool,
    group_deletion: bool,
    local_host_deletion: bool,
) -> Vec<ConnectionsConfirmationLayer> {
    confirmation_layer_plan(
        host_deletion,
        group_deletion,
        local_host_deletion,
    )
}

fn confirmation_layers(
    panel: &mut ConnectionsPanel,
    theme: ThemeTokens,
    root_only: bool,
    cx: &mut Context<ConnectionsPanel>,
) -> Vec<AnyElement> {
    let plan = if root_only {
        root_confirmation_layer_plan(
            panel.host_deletion_confirmation_visible(),
            panel.group_deletion_confirmation_visible(),
            panel.local_hosts.pending_delete.is_some(),
        )
    } else {
        confirmation_layer_plan(
            panel.host_deletion_confirmation_visible(),
            panel.group_deletion_confirmation_visible(),
            panel.local_hosts.pending_delete.is_some(),
        )
    };
    let pending_host_deletion = panel.pending_host_deletion.clone();
    let pending_local_delete = panel.local_hosts.pending_delete.clone();
    plan.into_iter()
        .filter_map(|layer| match layer {
            ConnectionsConfirmationLayer::HostDeletion => {
                let pending = pending_host_deletion.as_ref()?;
                let host = panel
                    .rows
                    .iter()
                    .find(|host| host.id == pending.host_id)
                    .cloned()?;
                Some(render_host_deletion_confirmation(panel, &host, theme, cx))
            }
            ConnectionsConfirmationLayer::GroupDeletion => {
                Some(render_group_deletion_confirmation(panel, theme, cx))
            }
            ConnectionsConfirmationLayer::LocalHostDeletion => {
                let pending = pending_local_delete.as_ref()?;
                Some(render_local_host_deletion_confirmation(
                    panel, pending, theme, cx,
                ))
            }
        })
        .collect()
}

impl Render for ConnectionsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.start_configuration_watch(cx);
        self.refresh_clean_editor(window, cx);
        let theme = ThemeTokens::current(window, cx);
        let readonly = self.recovery.mode == ConfigurationMode::ReadOnlyRecovery;
        let editing = self.editor_open();
        let editing_group = self.presentation.shows_group_editor();
        let content = if editing {
            render_editor(self, theme, window, cx).into_any_element()
        } else if editing_group {
            render_group_rename_editor(self, readonly, theme, cx).into_any_element()
        } else if let Some(profile) = self
            .local_hosts
            .selected
            .as_ref()
            .map(|row| row.profile.clone())
        {
            render_local_host_details(self, &profile, theme, cx).into_any_element()
        } else if self.local_hosts.loading && self.local_hosts.selected_id.is_some() {
            local_host_loading_state(theme).into_any_element()
        } else {
            empty_selection(theme).into_any_element()
        };
        let body = div()
            .flex_1()
            .min_h(px(0.))
            .flex()
            .overflow_hidden()
            .child(content);

        let mut panel = div()
            .id("connections-panel")
            .capture_key_down(cx.listener(|panel, event, window, cx| {
                panel.handle_confirmation_escape(event, window, cx);
                panel.handle_editor_save_key(event, window, cx);
            }))
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.background)
            .text_color(theme.foreground);
        panel = panel.child(body);
        if editing && editing_group {
            let focus_handle = self.group_name_input.read(cx).focus_handle(cx);
            panel = panel.child(
                div()
                    .id("connections-inline-group-overlay")
                    .absolute()
                    .inset_0()
                    .occlude()
                    .p_4()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme.background.opacity(0.8))
                    .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                        panel.cancel_group_rename(window, cx)
                    }))
                    .child(
                        div()
                            .id("connections-inline-group-card")
                            .w_full()
                            .max_w(rems(32.0))
                            .h(rems(24.0))
                            .max_h_full()
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .rounded_lg()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.panel)
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(render_group_rename_editor(self, readonly, theme, cx))
                            .focus_trap("connections-inline-group-focus-trap", &focus_handle),
                    ),
            );
        }
        if !editing
            && !editing_group
            && (self.local_hosts.save_outcome_unknown || self.local_hosts.cleanup_pending)
            && self.local_hosts.pending_delete.is_none()
        {
            panel = panel.child(render_local_host_unknown_banner(self, theme, cx));
        }
        if !editing {
            let status = if self.local_hosts.selected.is_some() {
                self.local_hosts
                    .status
                    .clone()
                    .or_else(|| self.status.clone())
            } else {
                self.status.clone()
            };
            panel = panel.child(render_status(status, theme));
        }

        panel = panel.children(confirmation_layers(self, theme, false, cx));

        panel
    }
}

fn render_local_host_details(
    panel: &mut ConnectionsPanel,
    profile: &TerminalProfile,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let profile_id = profile.id.clone();
    let can_write = panel.recovery.mode != ConfigurationMode::ReadOnlyRecovery
        && !panel.local_hosts.loading
        && !panel.local_hosts.saving
        && !panel.local_hosts.save_outcome_unknown
        && !panel.local_hosts.cleanup_pending;
    let can_connect = !panel.local_hosts.loading && !panel.local_hosts.save_outcome_unknown;
    let mut detail = div()
        .id("connections-local-host-details")
        .size_full()
        .flex()
        .flex_col()
        .gap_4()
        .overflow_y_scroll()
        .p_6()
        .bg(theme.background)
        .child(
            div()
                .w_full()
                .flex()
                .items_start()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(
                            div()
                                .text_size(px(23.))
                                .font_weight(gpui_kit::FontWeight::BOLD)
                                .child(profile.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(13.))
                                .text_color(theme.muted)
                                .child(crate::locale::text("Local host")),
                        ),
                )
                .child(
                    Button::new("connections-local-host-deselect")
                        .compact()
                        .ghost()
                        .label(crate::locale::text("Deselect"))
                        .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                            panel.select_local_host(None, window, cx)
                        })),
                ),
        );

    detail = detail.child(local_host_configuration_card(profile, theme));

    let connect_profile_id = profile_id.clone();
    let edit_profile_id = profile_id.clone();
    let duplicate_profile_id = profile_id.clone();
    let delete_profile_id = profile_id;
    let actions = div()
        .w_full()
        .flex()
        .flex_wrap()
        .gap_2()
        .child(
            Button::new("connections-local-host-connect")
                .compact()
                .when(true, Button::primary)
                .label(crate::locale::text("Open terminal"))
                .disabled(!can_connect)
                .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                    panel.request_connect_local_host(connect_profile_id.clone(), cx)
                })),
        )
        .child({
            let label = crate::locale::text("Edit local host");
            icon_button(
                "connections-local-host-edit",
                gpui_kit::assets::IconName::Pencil,
                label.clone(),
            )
            .with_size(gpui_kit::component::Size::Medium)
            .tooltip(label)
            .disabled(!can_write)
            .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                panel.begin_edit_local_host(edit_profile_id.clone(), window, cx)
            }))
        });
    let actions = if can_write {
        actions
            .child(
                Button::new("connections-local-host-duplicate")
                    .compact()
                    .label(crate::locale::text("Duplicate config…"))
                    .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                        panel.begin_duplicate_local_host(duplicate_profile_id.clone(), window, cx)
                    })),
            )
            .child(
                Button::new("connections-local-host-delete")
                    .compact()
                    .danger()
                    .label(crate::locale::text("Delete…"))
                    .on_click(cx.listener(move |panel, _: &ClickEvent, window, cx| {
                        panel.request_delete_local_host(delete_profile_id.clone(), window, cx)
                    })),
            )
    } else {
        actions
    };
    detail.child(actions)
}

fn render_local_host_unknown_banner(
    panel: &mut ConnectionsPanel,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let reading = panel.local_hosts.loading || panel.local_hosts.readback_in_progress;
    let disabled = reading || panel.local_hosts.saving;
    div()
        .id("connections-local-host-unknown-reconciliation")
        .w_full()
        .px_4()
        .py_3()
        .flex()
        .items_center()
        .gap_3()
        .bg(theme.panel)
        .border_1()
        .border_color(theme.warning)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child(if panel.local_hosts.cleanup_pending {
                    crate::locale::text(
                        "The local host change is complete; some old credentials still need cleanup. Retry cleanup.",
                    )
                } else {
                    crate::locale::text(
                        "A local host change has an unknown result. It will not be replayed; read back and review the stored configuration first.",
                    )
                }),
        )
        .child(
            Button::new("connections-review-local-host-unknown-banner")
                .compact()
                .icon(IconName::RefreshCw)
                .label(if reading {
                    crate::locale::text("Reviewing…")
                } else {
                    crate::locale::text("Refresh and review")
                })
                .disabled(disabled)
                .when(!disabled, Button::primary)
                .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                    panel.review_local_host_unknown(cx)
                })),
        )
}

fn local_host_loading_state(theme: ThemeTokens) -> impl IntoElement {
    div()
        .id("connections-local-host-loading")
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.background)
        .text_size(theme.text_body)
        .text_color(theme.muted)
        .child(crate::locale::text("Loading local host…"))
}

fn local_host_configuration_card(
    profile: &TerminalProfile,
    theme: ThemeTokens,
) -> impl IntoElement {
    let mut card = div()
        .id("connections-local-host-configuration")
        .w_full()
        .p_4()
        .flex()
        .flex_col()
        .gap_3()
        .rounded_md()
        .bg(theme.panel)
        .child(
            div()
                .text_size(px(14.))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(crate::locale::text("Launch settings")),
        )
        .child(local_host_detail_row(
            crate::locale::text("Shell"),
            profile.shell.clone(),
            theme,
        ));

    if !profile.args.is_empty() {
        card = card.child(
            div()
                .w_full()
                .flex()
                .gap_2()
                .child(local_host_detail_label(
                    crate::locale::text("Arguments"),
                    theme,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .children(profile.args.iter().enumerate().map(|(index, argument)| {
                            div()
                                .id(format!("connections-local-host-argument-{index}"))
                                .text_size(theme.text_xs)
                                .text_color(theme.foreground)
                                .child(if argument.is_empty() {
                                    "\"\"".to_owned()
                                } else {
                                    argument.clone()
                                })
                        })),
                ),
        );
    }

    card = card.child(local_host_detail_row(
        crate::locale::text("Working directory"),
        profile
            .cwd
            .clone()
            .unwrap_or_else(|| crate::locale::text("System default").to_string()),
        theme,
    ));

    if !profile.env.is_empty() {
        let names = profile.env.keys().cloned().collect::<Vec<_>>().join(" · ");
        card = card.child(local_host_detail_row(
            crate::locale::text("Environment"),
            crate::locale::text(format!("{names} (values hidden)")).to_string(),
            theme,
        ));
    }

    card
}

fn local_host_detail_row(
    label: impl Into<gpui_kit::SharedString>,
    value: impl Into<gpui_kit::SharedString>,
    theme: ThemeTokens,
) -> impl IntoElement {
    let label: gpui_kit::SharedString = label.into();
    let value: gpui_kit::SharedString = value.into();
    div()
        .w_full()
        .flex()
        .gap_3()
        .child(local_host_detail_label(label, theme))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(theme.text_xs)
                .text_color(theme.foreground)
                .child(value),
        )
}

fn local_host_detail_label(
    label: impl Into<gpui_kit::SharedString>,
    theme: ThemeTokens,
) -> impl IntoElement {
    let label: gpui_kit::SharedString = label.into();
    div()
        .w(px(112.))
        .flex_shrink_0()
        .text_size(theme.text_xs)
        .text_color(theme.muted)
        .child(label)
}

fn render_group_rename_editor(
    panel: &mut ConnectionsPanel,
    readonly: bool,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> impl IntoElement {
    let disabled =
        readonly || panel.configuration_mutation_busy || panel.group_save_reconciliation.is_some();
    let creating = panel.editing_group_id.is_none();
    let save_label = if panel.configuration_mutation_busy {
        crate::locale::text("Saving…")
    } else if creating {
        crate::locale::text("Create group")
    } else {
        crate::locale::text("Save")
    };
    let reconciliation_view = panel.group_save_reconciliation.map(|state| match state {
        super::panel::GroupSaveReconciliation::NeedsReadback => div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(theme.text_xs)
            .text_color(theme.warning)
            .child(crate::locale::text(
                "The save outcome is unknown. Read current configuration first; the prior request will not be replayed.",
            ))
            .child(
                Button::new("connections-verify-group-save")
                    .compact()
                    .icon(IconName::RefreshCw)
                    .label(if panel.loading {
                        crate::locale::text("Checking…")
                    } else {
                        crate::locale::text("Refresh and review")
                    })
                    .disabled(panel.loading || panel.configuration_mutation_busy)
                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                        panel.verify_group_save_outcome(cx)
                    }))
                    .into_any_element(),
            )
            .into_any_element(),
        super::panel::GroupSaveReconciliation::AwaitingUserDecision => {
            let draft_name = panel
                .group_name_input
                .update(cx, |input, _| input.value().to_string());
            let review_facts = super::panel::group_save_review_facts(
                &panel.groups,
                panel.editing_group_id.as_deref(),
                &draft_name,
            );
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_2()
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child(crate::locale::text(
                    "Configuration was re-read (current facts only; this does not confirm the prior save):",
                ))
                .child(div().text_color(theme.foreground).child(review_facts))
                .child(
                    Button::new("connections-acknowledge-group-review")
                        .compact()
                        .icon(IconName::Check)
                        .label(crate::locale::text(
                            "Reviewed; allow a new save",
                        ))
                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                            panel.acknowledge_group_save_review(cx)
                        }))
                        .into_any_element(),
                )
                .into_any_element()
        }
    });
    div()
        .id("connections-group-rename-editor")
        .flex_1()
        .min_w(px(0.))
        .min_h(px(0.))
        .flex()
        .justify_center()
        .p_6()
        .overflow_y_scroll()
        .child(
            div()
                .w_full()
                .max_w(px(560.))
                .flex()
                .flex_col()
                .gap_4()
                .child(
                    div()
                        .text_size(theme.text_body)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(if creating {
                            crate::locale::text("New group")
                        } else {
                            crate::locale::text("Edit group")
                        }),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(theme.text_xs)
                                .text_color(theme.muted)
                                .child(crate::locale::text("Group name")),
                        )
                        .child(
                            Input::new(&panel.group_name_input)
                                .w_full()
                                .disabled(disabled),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_size(theme.text_xs)
                                .text_color(theme.muted)
                                .child(crate::locale::text("Icon")),
                        )
                        .child(
                            Select::new(&panel.group_icon_select)
                                .w_full()
                                .h(theme.metrics.control_height)
                                .disabled(disabled)
                                .accessibility_label(crate::locale::text("Icon"))
                                .search_placeholder(crate::locale::text(
                                    "Search, for example router, ssh or phone",
                                ))
                                .placeholder(crate::locale::text("No icon")),
                        ),
                )
                .children(reconciliation_view)
                .when(panel.editor_open(), |content| {
                    content.child(render_status(panel.status.clone(), theme))
                })
                .child(
                    div()
                        .w_full()
                        .flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("connections-cancel-group-rename")
                                .compact()
                                .ghost()
                                .icon(IconName::X)
                                .label(crate::locale::text("Cancel"))
                                .disabled(panel.configuration_mutation_busy)
                                .on_click(cx.listener(|panel, _: &ClickEvent, window, cx| {
                                    panel.cancel_group_rename(window, cx)
                                })),
                        )
                        .child(
                            Button::new("connections-save-group-editor")
                                .compact()
                                .icon(IconName::Check)
                                .label(save_label)
                                .disabled(disabled)
                                .when(!disabled, Button::primary)
                                .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                    panel.create_group(cx)
                                })),
                        ),
                ),
        )
}

fn deletion_confirmation_overlay(
    id: &'static str,
    card_debug_id: &'static str,
    theme: ThemeTokens,
    card: AnyElement,
    dismiss: Option<impl Fn(&ClickEvent, &mut Window, &mut gpui_kit::App) + 'static>,
) -> AnyElement {
    div()
        .id(id)
        .debug_selector(move || format!("{id}-bounds"))
        .absolute()
        .inset_0()
        .occlude()
        .p(theme.metrics.panel_padding)
        .flex()
        .items_center()
        .justify_center()
        .bg(theme.dialog_scrim)
        .when_some(dismiss, |overlay, dismiss| overlay.on_click(dismiss))
        .child(
            div()
                .id(card_debug_id)
                .debug_selector(move || card_debug_id.to_owned())
                .w(rems(30.0))
                .max_w_full()
                .max_h_full()
                .overflow_y_scroll()
                .rounded(theme.radius_dialog)
                .border_1()
                .border_color(theme.border)
                .bg(theme.panel)
                .text_color(theme.foreground)
                .shadow_lg()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(card),
        )
        .into_any_element()
}

fn render_group_deletion_confirmation(
    panel: &mut ConnectionsPanel,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> AnyElement {
    let Some(pending) = panel.pending_group_deletion.clone() else {
        return div().into_any_element();
    };
    let group = panel
        .groups
        .iter()
        .find(|group| group.id == pending.group_id);
    let group_name = group.map_or_else(
        || crate::locale::text("this group"),
        |group| crate::locale::text(group.name.clone()),
    );
    let affected = panel.affected_hosts_in_group(&pending.group_id);
    let consequence = if affected == 0 {
        crate::locale::text("This group has no hosts and will be removed directly.").to_string()
    } else if pending.delete_hosts {
        crate::locale::text(
            if affected == 1 {
                "Permanently deletes this group and its 1 host configuration without closing open terminals.".to_owned()
            } else {
                format!(
                    "Permanently deletes this group and its {affected} host configurations without closing open terminals."
                )
            },
        )
        .to_string()
    } else {
        crate::locale::text(if affected == 1 {
            "Only the group is deleted; 1 host in this group will become ungrouped.".to_owned()
        } else {
            format!(
                "Only the group is deleted; {affected} hosts in this group will become ungrouped."
            )
        })
        .to_string()
    };
    let confirm_label = if panel.configuration_mutation_busy {
        crate::locale::text("Deleting…")
    } else if affected == 0 {
        crate::locale::text("Delete")
    } else if pending.delete_hosts {
        crate::locale::text("Delete group & hosts")
    } else {
        crate::locale::text("Delete group only")
    };
    let mut card = div()
        .id("connections-delete-group-confirmation")
        .w_full()
        .p(theme.metrics.dialog_padding)
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(theme.text_heading)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(crate::locale::text(format!("Delete group “{group_name}”?"))),
        );
    if affected > 0 {
        let include_label = crate::locale::text(if affected == 1 {
            "Also delete 1 host in this group".to_owned()
        } else {
            format!("Also delete {affected} hosts in this group")
        });
        card = card.child(
            div()
                .w_full()
                .px_3()
                .py_2()
                .rounded(theme.control_radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .child(
                    Checkbox::new("connections-delete-group-include-hosts")
                        .w_full()
                        .label(include_label)
                        .checked(pending.delete_hosts)
                        .disabled(panel.configuration_mutation_busy)
                        .on_change(cx.listener(|panel, checked: &bool, _, cx| {
                            panel.set_group_deletion_include_hosts(*checked, cx)
                        })),
                ),
        );
    }
    card = card.child(
        div()
            .text_size(theme.text_sm)
            .text_color(theme.muted)
            .child(consequence),
    );
    if let Some(error) = pending.error {
        card = card.child(
            div()
                .text_size(theme.text_xs)
                .text_color(theme.error)
                .child(crate::locale::text(error)),
        );
    }
    card =
        card.child(
            crate::ui_surface::dialog_actions(theme)
                .w_full()
                .child(
                    Button::new("connections-delete-group-cancel")
                        .compact()
                        .ghost()
                        .icon(IconName::X)
                        .label(crate::locale::text("Cancel"))
                        .disabled(panel.configuration_mutation_busy)
                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                            panel.cancel_group_deletion(cx)
                        })),
                )
                .child(
                    Button::new("connections-delete-group-confirm")
                        .compact()
                        .danger()
                        .icon(IconName::Trash)
                        .label(confirm_label)
                        .disabled(panel.configuration_mutation_busy)
                        .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                            panel.confirm_group_deletion(cx)
                        })),
                ),
        );
    deletion_confirmation_overlay(
        "connections-delete-group-overlay",
        "rr-connections-delete-group-card",
        theme,
        card.into_any_element(),
        Some(cx.listener(|panel, _: &ClickEvent, _, cx| {
            panel.cancel_pending_deletion_confirmation(cx)
        })),
    )
}

fn render_host_deletion_confirmation(
    panel: &mut ConnectionsPanel,
    host: &ManagedHost,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> AnyElement {
    let error = panel
        .pending_host_deletion
        .as_ref()
        .and_then(|pending| pending.error.clone());
    let mut card = div()
        .id("connections-delete-host-confirmation")
        .w_full()
        .p(theme.metrics.dialog_padding)
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(theme.text_heading)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(crate::locale::text(
                    format!("Delete host “{}”?", host.name),
                )),
        )
        .child(
            div()
                .text_size(theme.text_sm)
                .text_color(theme.muted)
                .child(crate::locale::text(
                    "Permanently deletes this host configuration without closing open terminals. Credentials still referenced elsewhere are safely retained.",
                )),
        );
    if let Some(error) = error {
        card = card.child(
            div()
                .text_size(theme.text_xs)
                .text_color(theme.error)
                .child(crate::locale::text(error)),
        );
    }
    card = card.child(
        crate::ui_surface::dialog_actions(theme)
            .w_full()
            .child(
                Button::new("connections-delete-host-cancel")
                    .compact()
                    .ghost()
                    .icon(IconName::X)
                    .label(crate::locale::text("Cancel"))
                    .disabled(panel.configuration_mutation_busy)
                    .on_click(
                        cx.listener(|panel, _: &ClickEvent, _, cx| panel.cancel_host_deletion(cx)),
                    ),
            )
            .child(
                Button::new("connections-delete-host-confirm")
                    .compact()
                    .danger()
                    .icon(IconName::Trash)
                    .label(if panel.configuration_mutation_busy {
                        crate::locale::text("Deleting…")
                    } else {
                        crate::locale::text("Delete configuration")
                    })
                    .disabled(panel.configuration_mutation_busy)
                    .on_click(
                        cx.listener(|panel, _: &ClickEvent, _, cx| panel.confirm_host_deletion(cx)),
                    ),
            ),
    );
    deletion_confirmation_overlay(
        "connections-delete-host-overlay",
        "rr-connections-delete-host-card",
        theme,
        card.into_any_element(),
        Some(cx.listener(|panel, _: &ClickEvent, _, cx| {
            panel.cancel_pending_deletion_confirmation(cx)
        })),
    )
}

fn render_local_host_deletion_confirmation(
    panel: &mut ConnectionsPanel,
    pending: &VersionedProfile,
    theme: ThemeTokens,
    cx: &mut Context<ConnectionsPanel>,
) -> AnyElement {
    let profile_id = &pending.profile.id;
    let readonly = panel.recovery.mode == ConfigurationMode::ReadOnlyRecovery;
    let saving = panel.local_hosts.saving;
    let outcome_unknown = panel.local_hosts.save_outcome_unknown;
    let reading = panel.local_hosts.loading || panel.local_hosts.readback_in_progress;
    let detail = if outcome_unknown {
        crate::locale::text(
            "The delete receipt is unknown and will not be retried. Read back and review the stored configuration first.",
        )
    } else if saving {
        crate::locale::text("Waiting for the delete result. Do not submit it again.")
    } else if readonly {
        crate::locale::text(
            "Configuration is read-only during recovery; this request can only be cancelled.",
        )
    } else {
        crate::locale::text(
            "Only the local host configuration is deleted; already-open terminals are not closed.",
        )
    };
    let card = div()
        .id("connections-delete-local-host-confirmation")
        .w_full()
        .p(theme.metrics.dialog_padding)
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(theme.text_heading)
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(crate::locale::text(format!(
                    "Delete local host “{}”?",
                    pending.profile.name
                ))),
        )
        .child(
            div()
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child(crate::locale::text(format!("Exact target: {}", profile_id))),
        )
        .child(
            div()
                .text_size(theme.text_sm)
                .text_color(theme.muted)
                .child(detail),
        );

    let mut actions = crate::ui_surface::dialog_actions(theme).w_full().child(
        Button::new("connections-delete-local-host-cancel")
            .compact()
            .ghost()
            .icon(IconName::X)
            .label(crate::locale::text("Cancel"))
            .disabled(saving || outcome_unknown)
            .on_click(
                cx.listener(|panel, _: &ClickEvent, _, cx| panel.cancel_delete_local_host(cx)),
            ),
    );
    if outcome_unknown {
        actions = actions.child(
            Button::new("connections-review-local-host-delete")
                .compact()
                .icon(IconName::RefreshCw)
                .label(if reading {
                    crate::locale::text("Reviewing…")
                } else {
                    crate::locale::text("Refresh and review")
                })
                .disabled(reading || saving)
                .when(!reading && !saving, Button::primary)
                .on_click(
                    cx.listener(|panel, _: &ClickEvent, _, cx| panel.review_local_host_unknown(cx)),
                ),
        );
    } else {
        actions = actions.child(
            Button::new("connections-delete-local-host-confirm")
                .compact()
                .danger()
                .icon(IconName::Trash)
                .label(if saving {
                    crate::locale::text("Deleting…")
                } else {
                    crate::locale::text("Delete configuration")
                })
                .disabled(
                    readonly || panel.local_hosts.loading || panel.local_hosts.mutation_blocked(),
                )
                .on_click(
                    cx.listener(|panel, _: &ClickEvent, _, cx| panel.confirm_delete_local_host(cx)),
                ),
        );
    }

    deletion_confirmation_overlay(
        "connections-delete-local-host-overlay",
        "rr-connections-delete-local-host-card",
        theme,
        card.child(actions).into_any_element(),
        Some(cx.listener(|panel, _: &ClickEvent, _, cx| {
            panel.cancel_pending_deletion_confirmation(cx)
        })),
    )
}

fn empty_selection(theme: ThemeTokens) -> impl IntoElement {
    div()
        .id("connections-empty-state")
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_2()
        .bg(theme.background)
        .child(
            div()
                .text_size(px(17.))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(crate::locale::text("Select a host")),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(theme.muted)
                .child(crate::locale::text(
                    "Create a connection, then find and manage it in the groups on the left.",
                )),
        )
}

fn render_status(status: Option<String>, theme: ThemeTokens) -> impl IntoElement {
    match status {
        Some(status) => div()
            .w_full()
            .min_h(px(30.))
            .px_4()
            .py_1()
            .bg(theme.panel)
            .text_size(theme.text_xs)
            .text_color(theme.muted)
            .child(crate::locale::text(status)),
        None => div().h(px(0.)).overflow_hidden(),
    }
}
