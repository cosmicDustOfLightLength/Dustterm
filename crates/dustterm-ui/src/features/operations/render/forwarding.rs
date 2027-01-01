//! Port forwarding list and its form.

use super::super::forms::{ForwardBindScope, ForwardBindScopeOption};
use super::super::state::SectionPhase;
use super::super::{OperationsEvent, OperationsView};
use super::{localized_text, section_page};
use crate::theme::ThemeTokens;
use crate::ui_button::icon_button;
use gpui_kit::{
    AnyElement, ClickEvent, Context, ElementId, Entity, Hsla, IntoElement, SharedString, Window,
    assets::IconName,
    base::Button as BaseButton,
    component::{
        ActiveTheme as _, Disableable, Icon,
        button::{Button, ButtonVariants},
        input::Input,
        menu::{DropdownMenu as _, PopupMenuItem},
        select::Select,
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px, relative,
};
use dustterm_application::PublicErrorCode;
use dustterm_application::operations::ManagedPortForwardSnapshot;
use dustterm_domain::identity::HostId;
use dustterm_domain::operations::{ForwardKind, ForwardState};
use std::net::IpAddr;

fn forward_action_button(
    theme: ThemeTokens,
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    icon_button(id, icon, label.clone())
        .w(theme.metrics.control_height)
        .h(theme.metrics.control_height)
        .rounded(theme.control_radius)
        .tooltip(label)
}

fn copy_forward_text(value: &str, cx: &mut Context<OperationsView>) {
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(value.to_owned()));
    let verified = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .is_some_and(|text| text == value);
    if !verified {
        cx.emit(OperationsEvent::ForwardError {
            message: crate::locale::text("Clipboard could not be verified; retry.").to_string(),
        });
    }
}

fn forward_name_placeholder() -> SharedString {
    crate::locale::text("Optional, auto-named if empty")
}

fn apply_forward_name_placeholder(
    view: &OperationsView,
    window: &mut Window,
    cx: &mut Context<OperationsView>,
) {
    if let Some(inputs) = view.inputs.as_ref() {
        inputs.forward_name.update(cx, |state, cx| {
            state.set_placeholder(forward_name_placeholder(), window, cx);
        });
    }
}

fn sync_forward_name_placeholder(
    view: &OperationsView,
    window: &mut Window,
    cx: &mut Context<OperationsView>,
) {
    let expected = forward_name_placeholder();
    let applied = window.use_keyed_state("operations-forward-name-placeholder", cx, |_, _| {
        SharedString::default()
    });
    if applied.read(cx) != &expected
        && let Some(inputs) = view.inputs.as_ref()
    {
        inputs.forward_name.update(cx, |state, cx| {
            state.set_placeholder(expected.clone(), window, cx);
        });
        applied.update(cx, |stored, _| *stored = expected);
    }
}

fn forward_menu_target_is_current(
    view: &OperationsView,
    expected: &ManagedPortForwardSnapshot,
    generation: u64,
) -> bool {
    view.active
        && view.target_generation == generation
        && view.forwards.data().is_some_and(|rows| {
            rows.iter().any(|row| {
                row.forward.id == expected.forward.id
                    && row.forward.config == expected.forward.config
                    && row.forward.state == expected.forward.state
                    && row.persistent == expected.persistent
            })
        })
}

fn forward_matches_host(forward: &ManagedPortForwardSnapshot, host_id: Option<&HostId>) -> bool {
    host_id.is_some_and(|host_id| forward.forward.config.host_id == *host_id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForwardScenarioCard {
    LocalForward,
    RemoteForward,
    LocalSocks,
    RemoteSocks,
}

fn forward_scenario_card(kind: ForwardKind) -> ForwardScenarioCard {
    match kind {
        ForwardKind::Local => ForwardScenarioCard::LocalForward,
        ForwardKind::Remote => ForwardScenarioCard::RemoteForward,
        ForwardKind::Dynamic => ForwardScenarioCard::LocalSocks,
        ForwardKind::RemoteDynamic => ForwardScenarioCard::RemoteSocks,
    }
}

fn forward_kind_for_scenario(scenario: ForwardScenarioCard) -> ForwardKind {
    match scenario {
        ForwardScenarioCard::LocalForward => ForwardKind::Local,
        ForwardScenarioCard::RemoteForward => ForwardKind::Remote,
        ForwardScenarioCard::LocalSocks => ForwardKind::Dynamic,
        ForwardScenarioCard::RemoteSocks => ForwardKind::RemoteDynamic,
    }
}

fn forward_topology_arrow(kind: ForwardKind, compact_layout: bool) -> IconName {
    let remote_to_local = matches!(kind, ForwardKind::Remote | ForwardKind::RemoteDynamic);
    match (compact_layout, remote_to_local) {
        (false, false) => IconName::ArrowRight,
        (false, true) => IconName::ArrowLeft,
        (true, false) => IconName::ArrowDown,
        (true, true) => IconName::ArrowUp,
    }
}

fn forward_direction_labels(kind: ForwardKind) -> (SharedString, SharedString) {
    let (flow_en, option_en) = match kind {
        ForwardKind::Local => ("Local → host", "-L"),
        ForwardKind::Remote => ("Host → local", "-R"),
        ForwardKind::Dynamic => ("Local → host network", "-D"),
        ForwardKind::RemoteDynamic => ("Host → local network", "remote -R SOCKS"),
    };
    (crate::locale::text(flow_en), crate::locale::text(option_en))
}

fn forward_kind_badge(kind: ForwardKind) -> &'static str {
    match kind {
        ForwardKind::Local => "-L",
        ForwardKind::Remote => "-R",
        ForwardKind::Dynamic => "-D",
        ForwardKind::RemoteDynamic => "SOCKS",
    }
}

fn forward_state_sort_rank(state: ForwardState) -> u8 {
    match state {
        ForwardState::Active => 0,
        ForwardState::Starting | ForwardState::Closing => 1,
        ForwardState::Failed => 2,
        ForwardState::Stopped => 3,
    }
}

fn forward_state_presentation(state: ForwardState, theme: ThemeTokens) -> (Hsla, SharedString) {
    match state {
        ForwardState::Active => (theme.success, crate::locale::text("Running")),
        ForwardState::Starting => (theme.warning, crate::locale::text("Starting")),
        ForwardState::Closing => (theme.warning, crate::locale::text("Stopping")),
        ForwardState::Stopped => (theme.muted, crate::locale::text("Stopped")),
        ForwardState::Failed => (theme.error, crate::locale::text("Failed")),
    }
}

fn forward_failure_reason(code: PublicErrorCode) -> SharedString {
    match code {
        PublicErrorCode::Invalid => {
            crate::locale::text("Invalid tunnel configuration; check listen or target ports.")
        }
        PublicErrorCode::NotFound => {
            crate::locale::text("Target host or tunnel definition was not found.")
        }
        PublicErrorCode::Unsupported => {
            crate::locale::text("This forwarding mode is not supported on the current connection.")
        }
        PublicErrorCode::CapabilityNotSupported => {
            crate::locale::text("The remote SSH server does not allow this forwarding capability.")
        }
        PublicErrorCode::Conflict => crate::locale::text(
            "The listen port is already in use or conflicts with another tunnel.",
        ),
        PublicErrorCode::Cancelled => crate::locale::text("Tunnel operation was cancelled."),
        PublicErrorCode::Infrastructure => {
            crate::locale::text("The SSH channel or network connection failed.")
        }
        PublicErrorCode::OutcomeUnknown => {
            crate::locale::text("Tunnel outcome is unknown; refresh the list to verify.")
        }
        PublicErrorCode::AuthenticationFailed => {
            crate::locale::text("SSH authentication failed; check host credentials.")
        }
        PublicErrorCode::Timeout => {
            crate::locale::text("Establishing the forward or remote listener timed out.")
        }
        PublicErrorCode::RemoteExit => {
            crate::locale::text("The remote SSH session closed and terminated the forward.")
        }
        PublicErrorCode::ConfigurationCorrupt => {
            crate::locale::text("Host or tunnel configuration is corrupt; check config files.")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForwardListViewState {
    InitialLoading,
    InitialFailed,
    Empty,
    Populated,
}

fn forward_list_view_state(
    has_data: bool,
    filtered_is_empty: bool,
    phase: SectionPhase,
) -> ForwardListViewState {
    if !has_data {
        return match phase {
            SectionPhase::Failed | SectionPhase::Cancelled => ForwardListViewState::InitialFailed,
            SectionPhase::NotLoaded | SectionPhase::Loading | SectionPhase::Ready => {
                ForwardListViewState::InitialLoading
            }
        };
    }
    if filtered_is_empty {
        ForwardListViewState::Empty
    } else {
        ForwardListViewState::Populated
    }
}

fn compact_endpoint_label(endpoint: &str) -> String {
    for prefix in ["127.0.0.1:", "localhost:", "[::1]:"] {
        if let Some(port) = endpoint.strip_prefix(prefix) {
            return format!(":{port}");
        }
    }
    endpoint.to_owned()
}

fn forward_route_summary(forward: &ManagedPortForwardSnapshot) -> (SharedString, SharedString) {
    let (host_endpoint, local_endpoint) = forward_session_endpoints(forward);
    let compact_local = compact_endpoint_label(&local_endpoint);
    let compact_host = compact_endpoint_label(&host_endpoint);
    match forward.forward.config.kind {
        ForwardKind::Local => (
            crate::locale::text(format!("Local {compact_local} → Host {compact_host}")),
            crate::locale::text(format!("Local {local_endpoint} → Host {host_endpoint}")),
        ),
        ForwardKind::Remote => (
            crate::locale::text(format!("Host {compact_host} → Local {compact_local}")),
            crate::locale::text(format!("Host {host_endpoint} → Local {local_endpoint}")),
        ),
        ForwardKind::Dynamic => (
            crate::locale::text(format!("Local {compact_local} → Host network")),
            crate::locale::text(format!("Local {local_endpoint} → Host network")),
        ),
        ForwardKind::RemoteDynamic => (
            crate::locale::text(format!("Host {compact_host} → Local network")),
            crate::locale::text(format!("Host {host_endpoint} → Local network")),
        ),
    }
}

fn forward_route_tooltip(full_route: &str, failure_code: Option<PublicErrorCode>) -> SharedString {
    match failure_code {
        Some(code) => {
            let reason = forward_failure_reason(code);
            crate::locale::text(format!("{full_route}\nFailure: {reason}"))
        }
        None => SharedString::from(full_route.to_owned()),
    }
}

fn forward_inline_tag(label: SharedString, color: Hsla, theme: ThemeTokens) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .px_1p5()
        .py_0p5()
        .rounded(theme.radius_sm)
        .bg(color.opacity(0.12))
        .text_size(theme.text_xs)
        .line_height(relative(1.2))
        .text_color(color)
        .child(label)
}

impl OperationsView {
    pub(super) fn render_forwards(
        &self,
        theme: ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        sync_forward_name_placeholder(self, window, cx);
        let mono_font = cx.theme().mono_font_family.clone();
        let selected_host = super::super::resolve_forward_add_host(
            self.tool_rail_target.as_ref(),
            self.host_target.as_ref(),
        );
        let data_opacity = self.fixed_data_entrance_opacity();
        if self.section_selection.is_fixed() && selected_host.is_none() {
            let hint_en =
                super::super::forward_unavailable_hint(self.tool_rail_container_target.as_ref());
            return section_page(
                crate::locale::text("SSH tunnels"),
                crate::ui_surface::panel_empty_state(
                    theme,
                    IconName::Network,
                    crate::locale::text("SSH tunnels"),
                    Some(crate::locale::text(hint_en)),
                ),
                theme,
                self.compact_layout,
                true,
            );
        }

        let mut rows = self
            .forwards
            .data()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|forward| {
                !self.section_selection.is_fixed()
                    || forward_matches_host(forward, selected_host.as_ref())
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|row| forward_state_sort_rank(row.forward.state));

        let view_state = forward_list_view_state(
            self.forwards.data().is_some(),
            rows.is_empty(),
            self.forwards.phase(),
        );

        let endpoint_label = selected_host
            .as_ref()
            .map(|host_id| {
                self.host_subtitles
                    .get(host_id)
                    .map(|subtitle| forward_host_endpoint_label(subtitle.as_ref()).to_owned())
                    .unwrap_or_else(|| self.host_display_label(host_id))
            })
            .unwrap_or_else(|| self.tool_rail_target_label());
        let count_label = self
            .forwards
            .data()
            .map(|_| crate::locale::text(format!("{}", rows.len())));
        let endpoint_tooltip = endpoint_label.clone();
        let can_cancel_mutation = self.can_cancel_mutation();
        let mutation_cancel_requested = self.mutation_cancel_requested();

        let mut body = div().w_full().flex().flex_col().gap(theme.metrics.gap);
        body = body.child(
            crate::ui_surface::panel_header(theme)
                .id("operations-forward-header-card")
                .w_full()
                .flex_col()
                .items_stretch()
                .gap(theme.metrics.gap / 2.)
                .px_0()
                .pt_0()
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(theme.metrics.gap)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(theme.metrics.gap)
                                .child(
                                    Icon::new(IconName::Network)
                                        .size(theme.metrics.icon_size)
                                        .text_color(theme.accent),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(theme.text_sm)
                                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                        .text_color(theme.foreground)
                                        .child(crate::locale::text("SSH tunnels")),
                                )
                                .when_some(count_label, |row, count| {
                                    row.child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(theme.text_xs)
                                            .text_color(theme.muted)
                                            .child(count),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    forward_action_button(
                                        theme,
                                        "operations-forward-add",
                                        IconName::Plus,
                                        crate::locale::text("Add tunnel"),
                                    )
                                    .disabled(
                                        self.busy
                                            || self.forward_save_pending.is_some()
                                            || !self.can_add_forward(),
                                    )
                                    .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                                        view.prepare_forward_add(window, cx);
                                        apply_forward_name_placeholder(view, window, cx);
                                    })),
                                )
                                .child(
                                    forward_action_button(
                                        theme,
                                        "operations-forwards-refresh",
                                        IconName::RefreshCw,
                                        crate::locale::text("Refresh tunnel list"),
                                    )
                                    .debug_selector(|| "rr-forwards-refresh".to_owned())
                                    .loading_icon(IconName::RefreshCw)
                                    .loading(self.forwards.phase() == SectionPhase::Loading)
                                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                        view.load_forwards(cx)
                                    })),
                                ),
                        ),
                )
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(theme.metrics.gap)
                        .child(
                            div()
                                .id(format!("forward-panel-target-{}", cx.entity_id().as_u64()))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono_font.clone())
                                .text_size(theme.text_xs)
                                .text_color(theme.muted)
                                .tooltip(move |window, cx| {
                                    Tooltip::new(endpoint_tooltip.clone()).build(window, cx)
                                })
                                .child(endpoint_label),
                        )
                        .when(
                            can_cancel_mutation,
                            |row| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap_1()
                                        .when(can_cancel_mutation, |actions| {
                                            actions.child(
                                                Button::new("operations-forward-cancel-mutation")
                                                    .compact()
                                                    .ghost()
                                                    .icon(IconName::X)
                                                    .label(if mutation_cancel_requested {
                                                        crate::locale::text(
                                                            "Cancelling…",
                                                        )
                                                    } else {
                                                        crate::locale::text(
                                                            "Cancel",
                                                        )
                                                    })
                                                    .disabled(mutation_cancel_requested)
                                                    .on_click(cx.listener(
                                                        |view, _: &ClickEvent, _, cx| {
                                                            view.cancel_operation_mutation(cx);
                                                        },
                                                    )),
                                            )
                                        }),
                                )
                            },
                        ),
                ),
        );

        let mut sessions = div().w_full().flex().flex_col().gap(theme.metrics.gap);
        match view_state {
            ForwardListViewState::InitialLoading => {
                sessions = sessions.min_h(theme.metrics.control_height * 3.);
            }
            ForwardListViewState::InitialFailed => {
                let title = if self.forwards.phase() == SectionPhase::Cancelled {
                    crate::locale::text("Tunnel list load cancelled")
                } else {
                    crate::locale::text("Failed to load tunnel list")
                };
                let detail = self
                    .forwards
                    .error()
                    .map(|error| SharedString::from(error.to_owned()))
                    .or_else(|| {
                        Some(crate::locale::text(
                            "Unable to read tunnel state for this host. Try again.",
                        ))
                    });
                sessions = sessions.child(
                    crate::ui_surface::panel_empty_state(
                        theme,
                        IconName::CircleAlert,
                        title,
                        detail,
                    )
                    .id("operations-forwards-initial-failed")
                    .child(
                        Button::new("operations-forwards-retry")
                            .compact()
                            .outline()
                            .icon(IconName::RotateCw)
                            .label(crate::locale::text("Retry"))
                            .on_click(
                                cx.listener(|view, _: &ClickEvent, _, cx| view.load_forwards(cx)),
                            ),
                    ),
                );
            }
            ForwardListViewState::Empty => {
                sessions = sessions.child(
                    crate::ui_surface::panel_empty_state(
                        theme,
                        IconName::Network,
                        crate::locale::text("No tunnels on this host"),
                        Some(crate::locale::text(
                            "Supports local/remote port forwarding and SOCKS5 proxies.",
                        )),
                    )
                    .id("operations-forwards-empty")
                    .child(
                        Button::new("operations-forward-empty-add")
                            .compact()
                            .outline()
                            .icon(IconName::Plus)
                            .label(crate::locale::text("Add tunnel…"))
                            .disabled(
                                self.busy
                                    || self.forward_save_pending.is_some()
                                    || !self.can_add_forward(),
                            )
                            .on_click(cx.listener(|view, _: &ClickEvent, window, cx| {
                                view.prepare_forward_add(window, cx);
                                apply_forward_name_placeholder(view, window, cx);
                            })),
                    ),
                );
            }
            ForwardListViewState::Populated => {
                for forward in rows {
                    sessions = sessions.child(self.render_forward_card(
                        forward,
                        theme,
                        mono_font.clone(),
                        window,
                        cx,
                    ));
                }
            }
        }

        body = body.child(sessions.when(data_opacity < 1.0, |sessions| {
            sessions.opacity(data_opacity)
        }));

        section_page(
            crate::locale::text("SSH tunnels"),
            body,
            theme,
            self.compact_layout,
            self.section_selection.is_fixed(),
        )
    }

    fn render_forward_card(
        &self,
        forward: ManagedPortForwardSnapshot,
        theme: ThemeTokens,
        mono_font: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = forward.forward.id.clone();
        let detail_state =
            window.use_keyed_state(format!("operations-forward-details-{id}"), cx, |_, _| false);
        let details_open = *detail_state.read(cx);
        let header_toggle_state = detail_state.clone();
        let button_toggle_state = detail_state;

        let copy_address = forward_copy_address(&forward);
        let kind = forward.forward.config.kind;
        let state = forward.forward.state;
        let is_remote_socks = kind == ForwardKind::RemoteDynamic;
        let is_local_socks = kind == ForwardKind::Dynamic;
        let is_socks = is_remote_socks || is_local_socks;
        let (host_endpoint, local_endpoint) = forward_session_endpoints(&forward);
        let (compact_route, full_route) = forward_route_summary(&forward);
        let failure_reason = forward.failure_code.map(forward_failure_reason);
        let route_tooltip = forward_route_tooltip(full_route.as_ref(), forward.failure_code);
        let route_accessible = route_tooltip.clone();

        let proxy_url = forward_proxy_url(&forward);
        let export_command = (is_remote_socks && state == ForwardState::Active)
            .then(|| proxy_url.as_deref().map(forward_proxy_export))
            .flatten();
        let (state_color, state_description) = forward_state_presentation(state, theme);

        let has_meta_tags = !forward.persistent;

        let header = div()
            .id(format!("operations-forward-card-header-{id}"))
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .cursor_pointer()
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                header_toggle_state.update(cx, |expanded, cx| {
                    *expanded = !*expanded;
                    cx.notify();
                });
            }))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_1p5()
                            .py_0p5()
                            .rounded(theme.radius_sm)
                            .bg(theme.surface_hover())
                            .font_family(mono_font.clone())
                            .text_size(theme.text_xs)
                            .line_height(relative(1.2))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .text_color(theme.accent)
                            .child(forward_kind_badge(kind)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme.text_sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child(forward.forward.config.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_2()
                            .py_0p5()
                            .rounded(theme.radius_sm)
                            .bg(state_color.opacity(0.12))
                            .text_size(theme.text_xs)
                            .line_height(relative(1.2))
                            .text_color(state_color)
                            .child(state_description),
                    ),
            )
            .when(has_meta_tags, |content| {
                content.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .when(!forward.persistent, |tags| {
                            tags.child(forward_inline_tag(
                                crate::locale::text("Temp"),
                                theme.muted,
                                theme,
                            ))
                        }),
                )
            })
            .child(
                div()
                    .id(format!("operations-forward-route-{id}"))
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_size(theme.text_xs)
                    .font_family(mono_font.clone())
                    .text_color(theme.muted)
                    .child(compact_route)
                    .tooltip(move |window, cx| {
                        Tooltip::new(route_tooltip.clone()).build(window, cx)
                    })
                    .aria_label(route_accessible),
            )
            .when_some(
                (state == ForwardState::Failed)
                    .then(|| failure_reason.clone())
                    .flatten(),
                |content, reason| {
                    content.child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(theme.text_xs)
                            .text_color(theme.error)
                            .child(reason),
                    )
                },
            );

        let mut actions = div().w_full().flex().flex_wrap().items_center().gap_1();
        match state {
            ForwardState::Stopped if forward.persistent => {
                let start_id = id.clone();
                actions = actions.child(
                    forward_action_button(
                        theme,
                        format!("forward-start-{id}"),
                        IconName::Play,
                        crate::locale::text("Start tunnel"),
                    )
                    .disabled(self.busy)
                    .on_click(cx.listener(
                        move |view, _: &ClickEvent, _, cx| {
                            view.start_saved_forward(start_id.clone(), cx)
                        },
                    )),
                );
            }
            ForwardState::Stopped => {
                let retry_id = id.clone();
                actions = actions.child(
                    forward_action_button(
                        theme,
                        format!("forward-start-{id}"),
                        IconName::Play,
                        crate::locale::text("Start tunnel"),
                    )
                    .disabled(self.busy)
                    .on_click(cx.listener(
                        move |view, _: &ClickEvent, _, cx| view.retry_forward(retry_id.clone(), cx),
                    )),
                );
            }
            ForwardState::Failed => {
                let retry_id = id.clone();
                actions = actions.child(
                    forward_action_button(
                        theme,
                        format!("forward-retry-{id}"),
                        IconName::RotateCw,
                        crate::locale::text("Retry tunnel"),
                    )
                    .disabled(self.busy)
                    .on_click(cx.listener(
                        move |view, _: &ClickEvent, _, cx| view.retry_forward(retry_id.clone(), cx),
                    )),
                );
            }
            ForwardState::Starting => {
                actions = actions.child(
                    forward_action_button(
                        theme,
                        format!("forward-starting-{id}"),
                        IconName::LoaderCircle,
                        crate::locale::text("Starting tunnel"),
                    )
                    .loading(true)
                    .disabled(true),
                );
            }
            ForwardState::Closing => {
                actions = actions.child(
                    forward_action_button(
                        theme,
                        format!("forward-closing-{id}"),
                        IconName::LoaderCircle,
                        crate::locale::text("Stopping tunnel"),
                    )
                    .loading(true)
                    .disabled(true),
                );
            }
            ForwardState::Active => {
                let stop_id = id.clone();
                actions = actions.child(
                    forward_action_button(
                        theme,
                        format!("forward-stop-{id}"),
                        IconName::Square,
                        crate::locale::text("Stop tunnel"),
                    )
                    .disabled(self.busy)
                    .on_click(cx.listener(
                        move |view, _: &ClickEvent, _, cx| view.stop_forward(stop_id.clone(), cx),
                    )),
                );
            }
        }

        let copied_address = copy_address.clone();
        actions = actions.child(
            forward_action_button(
                theme,
                format!("forward-copy-address-{id}"),
                IconName::Copy,
                if is_socks {
                    crate::locale::text("Copy proxy URL")
                } else {
                    crate::locale::text("Copy address")
                },
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                copy_forward_text(&copied_address, cx);
            })),
        );

        actions = actions.child(
            forward_action_button(
                theme,
                format!("forward-details-{id}"),
                if details_open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
                if details_open {
                    crate::locale::text("Hide details")
                } else {
                    crate::locale::text("Show details")
                },
            )
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                button_toggle_state.update(cx, |expanded, cx| {
                    *expanded = !*expanded;
                    cx.notify();
                });
            })),
        );

        let entity = cx.entity().clone();
        let menu_forward = forward.clone();
        let menu_generation = self.target_generation;
        let menu_busy = self.busy;
        let menu_selector = format!("rr-forward-more-{id}");
        actions = actions.child(
            forward_action_button(
                theme,
                format!("forward-more-{id}"),
                IconName::Ellipsis,
                crate::locale::text(
                    format!("More tunnel actions for {}", forward.forward.config.name),
                ),
            )
            .debug_selector(move || menu_selector.clone())
            .dropdown_menu(move |menu, _, _| {
                let mut menu = crate::ui_popup::context_menu(menu, Some(px(280.)))
                    .max_h(px(400.))
                    .scrollable(true);
                menu = menu.item(
                    PopupMenuItem::new(crate::locale::text("Edit tunnel"))
                        .icon(IconName::Pencil)
                        .disabled(menu_busy)
                        .on_click({
                            let entity = entity.clone();
                            let expected = menu_forward.clone();
                            move |_, window, app| {
                                entity.update(app, |view, cx| {
                                    if forward_menu_target_is_current(
                                        view,
                                        &expected,
                                        menu_generation,
                                    ) {
                                        view.prepare_forward_edit(expected.clone(), window, cx);
                                        apply_forward_name_placeholder(view, window, cx);
                                    }
                                });
                            }
                        }),
                );

                if let Some(command) = export_command.clone() {
                    menu = menu.item(
                        PopupMenuItem::new(crate::locale::text("Copy proxy export command"))
                            .icon(IconName::Copy)
                            .on_click({
                                let entity = entity.clone();
                                move |_, _, app| {
                                    entity.update(app, |_, cx| copy_forward_text(&command, cx));
                                }
                            }),
                    );
                }

                menu = menu.item(PopupMenuItem::separator());
                menu.item(
                    PopupMenuItem::new(if menu_forward.persistent {
                        crate::locale::text("Delete tunnel")
                    } else {
                        crate::locale::text("Stop temporary tunnel")
                    })
                    .danger()
                    .icon(IconName::Trash)
                    .disabled(menu_busy)
                    .on_click({
                        let entity = entity.clone();
                        let expected = menu_forward.clone();
                        move |_, _, app| {
                            entity.update(app, |view, cx| {
                                if !forward_menu_target_is_current(
                                    view,
                                    &expected,
                                    menu_generation,
                                ) || view.busy
                                {
                                    return;
                                }
                                if expected.persistent {
                                    view.request_delete_forward_definition(
                                        expected.forward.id.clone(),
                                        cx,
                                    );
                                } else {
                                    view.stop_forward(expected.forward.id.clone(), cx);
                                }
                            });
                        }
                    }),
                )
            }),
        );

        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(if state == ForwardState::Failed {
                theme.error.opacity(0.35)
            } else {
                theme.border
            })
            .bg(theme.muted_surface())
            .child(header)
            .child(actions);

        if details_open {
            let (direction, _) = forward_direction_labels(kind);
            let origin = if forward.persistent {
                crate::locale::text("Saved")
            } else {
                crate::locale::text("Temporary")
            };
            let facts_grid = div()
                .w_full()
                .grid()
                .grid_cols(if self.compact_layout { 1 } else { 2 })
                .gap(if self.compact_layout {
                    theme.metrics.gap / 2.
                } else {
                    theme.metrics.gap
                })
                .child(forward_detail_fact(
                    crate::locale::text("Direction"),
                    direction,
                    theme,
                    mono_font.clone(),
                    self.compact_layout,
                ))
                .child(forward_detail_fact(
                    crate::locale::text("Source"),
                    origin,
                    theme,
                    mono_font.clone(),
                    self.compact_layout,
                ))
                .child(forward_detail_fact(
                    crate::locale::text("Local endpoint"),
                    local_endpoint,
                    theme,
                    mono_font.clone(),
                    self.compact_layout,
                ))
                .child(forward_detail_fact(
                    crate::locale::text("Host endpoint"),
                    host_endpoint,
                    theme,
                    mono_font.clone(),
                    self.compact_layout,
                ));

            let mut details = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(theme.metrics.gap)
                .pt_2()
                .border_t_1()
                .border_color(theme.border)
                .child(facts_grid);

            if let Some(proxy_url) = proxy_url.as_ref()
                && is_socks
            {
                let copy_url = proxy_url.clone();
                details = details.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .rounded(theme.radius_sm)
                        .bg(theme.content_surface())
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(theme.text_xs)
                                .font_family(mono_font.clone())
                                .text_color(theme.foreground)
                                .child(proxy_url.clone()),
                        )
                        .child(
                            forward_action_button(
                                theme,
                                format!("forward-detail-copy-proxy-{id}"),
                                IconName::Copy,
                                crate::locale::text("Copy proxy URL"),
                            )
                            .on_click(cx.listener(
                                move |_, _: &ClickEvent, _, cx| {
                                    copy_forward_text(&copy_url, cx);
                                },
                            )),
                        ),
                );
            }

            if let Some(reason) = failure_reason {
                details = details.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .flex()
                        .items_start()
                        .gap_1p5()
                        .px_2()
                        .py_1p5()
                        .rounded(theme.radius_sm)
                        .bg(theme.error.opacity(0.08))
                        .child(
                            Icon::new(IconName::CircleAlert)
                                .size(theme.metrics.icon_size)
                                .text_color(theme.error),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(theme.text_xs)
                                .text_color(theme.error)
                                .child(reason),
                        ),
                );
            }

            card = card.child(details);
        }

        card
    }

    pub(in crate::features::operations) fn render_forward_form_modal(
        &self,
        theme: ThemeTokens,
        available_width: f32,
        available_height: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(inputs) = self.inputs.as_ref() else {
            return div()
                .p_4()
                .text_color(theme.foreground)
                .child(crate::locale::text(
                    "Form inputs are unavailable. Close this dialog and reopen it.",
                ))
                .into_any_element();
        };

        let mono_font = cx.theme().mono_font_family.clone();
        let compact_layout = available_width.min(1024.) < 720.;
        let kind = self.forward_kind;
        let remote_listener = matches!(kind, ForwardKind::Remote | ForwardKind::RemoteDynamic);
        let host_id = self.forward_form_host_id();
        let host_summary = host_id.as_ref().map_or_else(
            || {
                div()
                    .mt_1()
                    .text_size(theme.text_xs)
                    .line_height(relative(1.4))
                    .text_color(theme.muted)
                    .child(crate::locale::text(
                        "This form has no frozen SSH host. Cancel it and reopen from an explicit SSH host.",
                    ))
                    .into_any_element()
            },
            |host_id| {
                let host_label = self
                    .host_subtitles
                    .get(host_id)
                    .map(|subtitle| forward_host_endpoint_label(subtitle.as_ref()).to_owned())
                    .unwrap_or_else(|| self.host_display_label(host_id));
                let host_tooltip = host_label.clone();
                div()
                    .id("operations-forward-frozen-host-summary")
                    .mt_1()
                    .font_family(mono_font.clone())
                    .text_size(theme.text_xs)
                    .line_height(relative(1.4))
                    .text_color(theme.muted)
                    .truncate()
                    .child(host_label)
                    .tooltip(move |window, cx| {
                        Tooltip::new(host_tooltip.clone()).build(window, cx)
                    })
                    .into_any_element()
            },
        );

        let disabled = self.busy || self.forward_save_pending.is_some();
        let current_scenario = forward_scenario_card(kind);
        let selected_scenario_border = theme.accent.opacity(0.45);
        let mut scenario_picker = div()
            .w_full()
            .grid()
            .grid_cols(if compact_layout { 2 } else { 4 })
            .gap(theme.metrics.gap);

        for (scenario, title, description, option) in [
            (
                ForwardScenarioCard::LocalForward,
                crate::locale::text("Local forward"),
                crate::locale::text("Host service to local port"),
                "-L",
            ),
            (
                ForwardScenarioCard::RemoteForward,
                crate::locale::text("Remote forward"),
                crate::locale::text("Local service to host port"),
                "-R",
            ),
            (
                ForwardScenarioCard::LocalSocks,
                crate::locale::text("Local SOCKS"),
                crate::locale::text("Local SOCKS5 via host"),
                "-D",
            ),
            (
                ForwardScenarioCard::RemoteSocks,
                crate::locale::text("Remote SOCKS"),
                crate::locale::text("Host SOCKS5 via local net"),
                "SOCKS",
            ),
        ] {
            let selected = scenario == current_scenario;
            let next_kind = forward_kind_for_scenario(scenario);
            scenario_picker = scenario_picker.child(
                BaseButton::new(format!("forward-scenario-{scenario:?}"))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .items_start()
                    .justify_start()
                    .gap_1()
                    .p_3()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(theme.tool_panel_border)
                    .bg(theme.muted_surface())
                    .selected(selected)
                    .styles(|styles| {
                        styles
                            .selected(|style| {
                                style
                                    .border_color(selected_scenario_border)
                                    .bg(theme.surface_selected())
                                    .text_color(theme.selected_foreground)
                            })
                            .disabled(|style| style.opacity(0.55))
                    })
                    .when(!disabled && !selected, |button| {
                        button.hover(|style| {
                            style
                                .border_color(theme.tool_panel_border)
                                .bg(theme.surface_hover())
                        })
                    })
                    .focus_visible(|style| style.border_2().border_color(theme.accent))
                    .accessibility_label(crate::locale::text(format!(
                        "{title} ({option}); {description}"
                    )))
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_1p5()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(theme.text_sm)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(if selected {
                                        theme.selected_foreground
                                    } else {
                                        theme.foreground
                                    })
                                    .child(title),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(theme.radius_sm)
                                    .bg(theme.surface_hover())
                                    .text_size(theme.text_xs)
                                    .line_height(relative(1.2))
                                    .text_color(if selected {
                                        theme.selected_foreground
                                    } else {
                                        theme.muted
                                    })
                                    .font_family(mono_font.clone())
                                    .child(option),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .text_size(theme.text_xs)
                            .line_height(relative(1.35))
                            .text_color(theme.muted)
                            .child(description),
                    )
                    .disabled(disabled)
                    .on_click(cx.listener(move |view, _: &ClickEvent, window, cx| {
                        view.switch_forward_kind(next_kind, window, cx);
                    })),
            );
        }

        let cancel_disabled = self.busy;
        let header = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_start()
            .justify_between()
            .gap(theme.metrics.section_gap)
            .px(theme.metrics.dialog_padding)
            .py(theme.metrics.section_gap)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(theme.text_heading)
                            .line_height(relative(1.4))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(if self.forward_edit_expected.is_some() {
                                crate::locale::text("Edit SSH tunnel")
                            } else {
                                crate::locale::text("Add SSH tunnel")
                            }),
                    )
                    .child(host_summary),
            )
            .child(
                forward_action_button(
                    theme,
                    "forward-form-close",
                    IconName::X,
                    crate::locale::text("Close dialog"),
                )
                .disabled(cancel_disabled)
                .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                    view.cancel_forward_form(cx);
                })),
            );

        let mut content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(theme.metrics.section_gap)
            .px(theme.metrics.dialog_padding)
            .py(theme.metrics.section_gap)
            .child(scenario_picker)
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(field_label(crate::locale::text("Name"), theme))
                            .child(
                                div()
                                    .text_size(theme.text_xs)
                                    .text_color(theme.muted)
                                    .child(forward_name_placeholder()),
                            ),
                    )
                    .child(forward_form_input(&inputs.forward_name, theme, disabled)),
            );

        let bind_host = self.input_value(&inputs.forward_bind_host, cx);
        let bind_port = self.input_value(&inputs.forward_bind_port, cx);
        let bind_mode = inputs
            .forward_bind_scope
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or_else(|| bind_scope_mode(&bind_host));
        let bind_fields = bind_address_fields(
            BindAddressFieldSpec {
                scope_label: crate::locale::text(if remote_listener {
                    "Host listen scope"
                } else {
                    "Local listen scope"
                }),
                port_label: crate::locale::text(match kind {
                    ForwardKind::Dynamic => "Local SOCKS port",
                    ForwardKind::RemoteDynamic => "Host SOCKS port",
                    ForwardKind::Local => "Local listen port",
                    ForwardKind::Remote => "Host listen port",
                }),
                scope_select: &inputs.forward_bind_scope,
                selected_scope: bind_mode,
                host_input: &inputs.forward_bind_host,
                port_input: &inputs.forward_bind_port,
                id_prefix: "forward-bind",
                disabled,
            },
            theme,
        );

        let destination_fields = endpoint_fields(
            crate::locale::text(if remote_listener {
                "Local destination address"
            } else {
                "Host destination address"
            }),
            &inputs.forward_destination_host,
            &inputs.forward_destination_port,
            crate::locale::text(if remote_listener {
                "Local destination port"
            } else {
                "Host destination port"
            }),
            theme,
            "forward-destination",
            disabled,
        )
        .into_any_element();

        let host_socks_hint = endpoint_value_preview(
            crate::locale::text("Traffic egress"),
            crate::locale::text("Routes through SSH host network"),
            None,
            theme,
            mono_font.clone(),
        );
        let preview_command = forward_socks_proxy_preview(&bind_host, &bind_port);
        let preview_port_valid = forward_socks_preview_port(&bind_port).is_some();
        let copy_preview_command = preview_command.clone();
        let copy_preview_button = forward_action_button(
            theme,
            "forward-socks-preview-copy",
            IconName::Copy,
            crate::locale::text("Copy proxy export command"),
        )
        .disabled(!preview_port_valid)
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            copy_forward_text(&copy_preview_command, cx);
        }))
        .into_any_element();
        let local_socks_hint = endpoint_value_preview(
            crate::locale::text("Remote command preview"),
            preview_command,
            Some(copy_preview_button),
            theme,
            mono_font.clone(),
        );

        let (local_content, host_content) = match kind {
            ForwardKind::Local => (bind_fields, destination_fields),
            ForwardKind::Remote => (destination_fields, bind_fields),
            ForwardKind::Dynamic => (bind_fields, host_socks_hint),
            ForwardKind::RemoteDynamic => (local_socks_hint, bind_fields),
        };
        let (local_title, host_title) = match kind {
            ForwardKind::Local => (
                crate::locale::text("Local listener"),
                crate::locale::text("Host destination service"),
            ),
            ForwardKind::Remote => (
                crate::locale::text("Local target service"),
                crate::locale::text("Host listener"),
            ),
            ForwardKind::Dynamic => (
                crate::locale::text("Local SOCKS listener"),
                crate::locale::text("Host network egress"),
            ),
            ForwardKind::RemoteDynamic => (
                crate::locale::text("Local network egress"),
                crate::locale::text("Host SOCKS listener"),
            ),
        };
        let (local_description, host_description) = match kind {
            ForwardKind::Local => (
                crate::locale::text("Local apps connect here"),
                crate::locale::text("Target reachable from SSH host"),
            ),
            ForwardKind::Remote => (
                crate::locale::text("Service running on this device"),
                crate::locale::text("Remote clients connect here"),
            ),
            ForwardKind::Dynamic => (
                crate::locale::text("Configure local apps with SOCKS5"),
                crate::locale::text("Traffic exits via SSH host"),
            ),
            ForwardKind::RemoteDynamic => (
                crate::locale::text("Traffic exits via this device"),
                crate::locale::text("Remote shell uses this proxy"),
            ),
        };

        let local_panel = endpoint_panel(
            crate::locale::text("Local"),
            local_title,
            local_description,
            local_content,
            theme,
        );
        let host_panel = endpoint_panel(
            crate::locale::text("SSH host"),
            host_title,
            host_description,
            host_content,
            theme,
        );
        let (flow_label, openssh_label) = forward_direction_labels(kind);
        let arrow_icon = forward_topology_arrow(kind, compact_layout);
        let direction_arrow = div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(theme.metrics.gap)
            .when(compact_layout, |view| view.w_full())
            .when(!compact_layout, |view| view.min_w(px(56.)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(theme.metrics.control_height)
                    .h(theme.metrics.control_height)
                    .rounded_full()
                    .border_1()
                    .border_color(theme.accent.opacity(0.3))
                    .bg(theme.surface_selected())
                    .text_color(theme.selected_foreground)
                    .child(Icon::new(arrow_icon).size(theme.metrics.icon_size)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .text_size(theme.text_xs)
                    .line_height(relative(1.35))
                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                    .text_color(theme.muted)
                    .child(flow_label)
                    .child(div().font_family(mono_font).child(openssh_label)),
            );

        let mut endpoints = div().w_full().gap(theme.metrics.gap);
        endpoints = if compact_layout {
            endpoints.flex().flex_col()
        } else {
            endpoints.flex().items_stretch()
        };
        content = content.child(
            endpoints
                .child(local_panel)
                .child(direction_arrow)
                .child(host_panel),
        );

        if is_exposed_bind(&bind_host) {
            let warning = if remote_listener {
                crate::locale::text(
                    "Other devices may reach this listener on the SSH host; server policy can still restrict it.",
                )
            } else {
                crate::locale::text("Other devices on the local network may be able to connect.")
            };
            content = content.child(
                div()
                    .w_full()
                    .flex()
                    .items_start()
                    .gap_2()
                    .p_3()
                    .rounded(theme.control_radius)
                    .border_1()
                    .border_color(theme.warning.opacity(0.28))
                    .bg(theme.warning.opacity(0.10))
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .size(theme.metrics.icon_size)
                            .text_color(theme.warning),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme.text_xs)
                            .text_color(theme.warning)
                            .child(warning),
                    ),
            );
        }

        let form_error_banner = self.forward_form_error().map(|message| {
            div()
                .id("forward-form-error-banner")
                .w_full()
                .flex_shrink_0()
                .flex()
                .items_start()
                .gap_2()
                .px(theme.metrics.dialog_padding)
                .py(theme.metrics.gap)
                .border_t_1()
                .border_color(theme.error.opacity(0.28))
                .bg(theme.error.opacity(0.08))
                .child(
                    Icon::new(IconName::CircleAlert)
                        .size(theme.metrics.icon_size)
                        .text_color(theme.error),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme.text_xs)
                        .line_height(relative(1.4))
                        .text_color(theme.error)
                        .child(message.to_owned()),
                )
        });

        let submit_disabled =
            self.busy || (self.forward_save_pending.is_none() && !self.can_save_forward());
        let is_edit = self.forward_edit_expected.is_some();
        let default_start = self.default_start_after_forward_save();
        let can_cancel_mutation = self.can_cancel_mutation();
        let cancel_mutation_requested = self.mutation_cancel_requested();

        let mut footer_actions = crate::ui_surface::dialog_actions(theme).w_full();
        if self.busy && can_cancel_mutation {
            footer_actions = footer_actions.child(
                Button::new("forward-cancel-mutation")
                    .h(theme.metrics.control_height)
                    .text_size(theme.text_sm)
                    .line_height(relative(1.4))
                    .rounded(theme.control_radius)
                    .ghost()
                    .icon(IconName::X)
                    .label(if cancel_mutation_requested {
                        crate::locale::text("Cancelling…")
                    } else {
                        crate::locale::text("Cancel operation")
                    })
                    .disabled(cancel_mutation_requested)
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        view.cancel_operation_mutation(cx);
                    })),
            );
        }

        if self.forward_save_pending.is_none() {
            footer_actions = footer_actions.child(
                Button::new("forward-cancel")
                    .h(theme.metrics.control_height)
                    .text_size(theme.text_sm)
                    .line_height(relative(1.4))
                    .rounded(theme.control_radius)
                    .ghost()
                    .icon(IconName::X)
                    .label(crate::locale::text("Cancel"))
                    .disabled(cancel_disabled)
                    .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                        view.cancel_forward_form(cx);
                    })),
            );
        }

        if self.forward_save_pending.is_some() {
            footer_actions = footer_actions
                .child(
                    Button::new("forward-archive-review")
                        .h(theme.metrics.control_height)
                        .text_size(theme.text_sm)
                        .line_height(relative(1.4))
                        .rounded(theme.control_radius)
                        .secondary()
                        .icon(IconName::Check)
                        .label(crate::locale::text("Dismiss review"))
                        .disabled(self.busy)
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            view.archive_forward_save_review(cx);
                        })),
                )
                .child(
                    Button::new("forward-start")
                        .h(theme.metrics.control_height)
                        .text_size(theme.text_sm)
                        .line_height(relative(1.4))
                        .rounded(theme.control_radius)
                        .primary()
                        .icon(IconName::RefreshCw)
                        .loading(self.busy)
                        .loading_icon(IconName::RefreshCw)
                        .label(crate::locale::text("Check save status"))
                        .disabled(submit_disabled)
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            view.reconcile_forward_save(cx);
                        })),
                );
        } else if default_start {
            footer_actions = footer_actions
                .child(
                    Button::new("forward-save-only")
                        .h(theme.metrics.control_height)
                        .text_size(theme.text_sm)
                        .line_height(relative(1.4))
                        .rounded(theme.control_radius)
                        .secondary()
                        .icon(IconName::Save)
                        .label(crate::locale::text("Save only"))
                        .disabled(submit_disabled)
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            view.save_forward(false, cx);
                        })),
                )
                .child(
                    Button::new("forward-start")
                        .h(theme.metrics.control_height)
                        .text_size(theme.text_sm)
                        .line_height(relative(1.4))
                        .rounded(theme.control_radius)
                        .primary()
                        .icon(if is_edit {
                            IconName::Check
                        } else {
                            IconName::Play
                        })
                        .loading(self.busy)
                        .label(crate::locale::text("Save & start"))
                        .disabled(submit_disabled)
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            view.save_forward(true, cx);
                        })),
                );
        } else {
            footer_actions = footer_actions
                .child(
                    Button::new("forward-save-and-start")
                        .h(theme.metrics.control_height)
                        .text_size(theme.text_sm)
                        .line_height(relative(1.4))
                        .rounded(theme.control_radius)
                        .secondary()
                        .icon(IconName::Play)
                        .label(crate::locale::text("Save & start"))
                        .disabled(submit_disabled)
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            view.save_forward(true, cx);
                        })),
                )
                .child(
                    Button::new("forward-start")
                        .h(theme.metrics.control_height)
                        .text_size(theme.text_sm)
                        .line_height(relative(1.4))
                        .rounded(theme.control_radius)
                        .primary()
                        .icon(IconName::Check)
                        .loading(self.busy)
                        .label(crate::locale::text("Save changes"))
                        .disabled(submit_disabled)
                        .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                            view.save_forward(false, cx);
                        })),
                );
        }

        let footer = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .px(theme.metrics.dialog_padding)
            .py(theme.metrics.section_gap)
            .border_t_1()
            .border_color(theme.border)
            .child(footer_actions);

        div()
            .id("forward-form-modal")
            .w_full()
            .max_h(px(available_height))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .text_color(theme.foreground)
            .when_some(self.confirmation_focus.as_ref(), |view, focus| {
                view.track_focus(focus)
            })
            .child(header)
            .child(
                div()
                    .id("forward-form-modal-content")
                    .w_full()
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .child(content),
            )
            .when_some(form_error_banner, |modal, banner| modal.child(banner))
            .child(footer)
            .into_any_element()
    }
}

fn forward_form_input(
    input: &Entity<gpui_kit::component::input::InputState>,
    theme: ThemeTokens,
    disabled: bool,
) -> AnyElement {
    gpui_kit::Styled::h(
        Input::new(input).disabled(disabled).w_full(),
        theme.metrics.control_height,
    )
    .px(theme.metrics.gap * 1.5)
    .rounded(theme.control_radius)
    .border_1()
    .border_color(theme.strong_border())
    .bg(theme.field_surface())
    .text_size(theme.text_sm)
    .line_height(relative(1.4))
    .font_weight(gpui_kit::FontWeight::MEDIUM)
    .when(!disabled, |input| {
        input
    })
    .into_any_element()
}

fn endpoint_fields(
    host_label: impl IntoElement,
    host_input: &Entity<gpui_kit::component::input::InputState>,
    port_input: &Entity<gpui_kit::component::input::InputState>,
    port_label: impl IntoElement,
    theme: ThemeTokens,
    id_prefix: &'static str,
    disabled: bool,
) -> impl IntoElement {
    div()
        .id(id_prefix)
        .w_full()
        .flex()
        .flex_col()
        .gap(theme.metrics.gap)
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label(host_label, theme))
                .child(forward_form_input(host_input, theme, disabled)),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label(port_label, theme))
                .child(forward_form_input(port_input, theme, disabled)),
        )
}

struct BindAddressFieldSpec<'a> {
    scope_label: SharedString,
    port_label: SharedString,
    scope_select: &'a Entity<gpui_kit::component::select::SelectState<Vec<ForwardBindScopeOption>>>,
    selected_scope: ForwardBindScope,
    host_input: &'a Entity<gpui_kit::component::input::InputState>,
    port_input: &'a Entity<gpui_kit::component::input::InputState>,
    id_prefix: &'static str,
    disabled: bool,
}

fn bind_address_fields(fields: BindAddressFieldSpec<'_>, theme: ThemeTokens) -> AnyElement {
    let BindAddressFieldSpec {
        scope_label,
        port_label,
        scope_select,
        selected_scope,
        host_input,
        port_input,
        id_prefix,
        disabled,
    } = fields;
    let scope_field = div()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .child(field_label(scope_label.clone(), theme))
        .child(
            Select::new(scope_select)
                .w_full()
                .h(theme.metrics.control_height)
                .rounded(theme.control_radius)
                .border_1()
                .border_color(theme.strong_border())
                .bg(theme.field_surface())
                .text_size(theme.text_sm)
                .line_height(relative(1.4))
                .when(!disabled, |select| {
                    select
                })
                .disabled(disabled)
                .accessibility_label(scope_label),
        );
    let mut address = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(theme.metrics.gap)
        .child(scope_field);
    if selected_scope == ForwardBindScope::Custom {
        address = address.child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label(
                    crate::locale::text("Custom listen address"),
                    theme,
                ))
                .child(forward_form_input(host_input, theme, disabled)),
        );
    }

    div()
        .id(id_prefix)
        .w_full()
        .flex()
        .flex_col()
        .gap(theme.metrics.gap)
        .child(address)
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_1()
                .child(field_label(port_label, theme))
                .child(forward_form_input(port_input, theme, disabled)),
        )
        .into_any_element()
}

fn endpoint_panel(
    side: impl IntoElement,
    title: impl IntoElement,
    description: impl IntoElement,
    content: AnyElement,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .items_start()
        .gap(theme.metrics.gap)
        .p_3()
        .rounded(theme.radius)
        .border_1()
        .border_color(theme.tool_panel_border)
        .child(
            div()
                .flex()
                .px_2()
                .py_0p5()
                .rounded(theme.radius_sm)
                .border_1()
                .border_color(theme.tool_panel_border)
                .bg(theme.field_surface())
                .text_size(theme.text_xs)
                .line_height(relative(1.3))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(theme.foreground)
                .child(side),
        )
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap_0p5()
                .child(
                    div()
                        .text_size(theme.text_sm)
                        .line_height(relative(1.4))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(theme.foreground)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(theme.text_xs)
                        .line_height(relative(1.35))
                        .text_color(theme.muted)
                        .child(description),
                ),
        )
        .child(div().w_full().child(content))
}

fn endpoint_value_preview(
    label: impl IntoElement,
    value: impl IntoElement,
    trailing_action: Option<AnyElement>,
    theme: ThemeTokens,
    mono_font: SharedString,
) -> AnyElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .child(field_label(label, theme))
        .child(
            div()
                .w_full()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(theme.control_radius)
                .border_1()
                .border_color(theme.tool_panel_border)
                .bg(theme.field_surface())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme.text_xs)
                        .line_height(relative(1.45))
                        .font_family(mono_font)
                        .text_color(theme.foreground)
                        .whitespace_normal()
                        .child(value),
                )
                .when_some(trailing_action, |box_div, action| box_div.child(action)),
        )
        .into_any_element()
}

fn forward_socks_preview_port(bind_port: &str) -> Option<u16> {
    bind_port
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
}

fn forward_socks_proxy_preview(bind_host: &str, bind_port: &str) -> String {
    let host = match bind_host.trim() {
        "" | "0.0.0.0" => "127.0.0.1",
        "::" => "::1",
        host => host,
    };
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    let port = forward_socks_preview_port(bind_port)
        .map_or_else(|| "<port>".to_owned(), |port| port.to_string());
    let proxy_url = format!("socks5h://{host}:{port}");
    forward_proxy_export(&proxy_url)
}

/// Shell command that makes programs on the server use the tunnel.
fn forward_proxy_export(proxy_url: &str) -> String {
    format!("export ALL_PROXY='{}'", proxy_url.replace('\'', "'\\''"))
}

fn field_label(label: impl IntoElement, theme: ThemeTokens) -> impl IntoElement {
    div()
        .text_size(theme.text_xs)
        .line_height(relative(1.35))
        .font_weight(gpui_kit::FontWeight::MEDIUM)
        .text_color(theme.muted)
        .child(label)
}

#[cfg_attr(not(test), allow(dead_code))]
fn forward_host_label(
    host_id: &dustterm_domain::identity::HostId,
    display_name: Option<&str>,
) -> String {
    let display_name = display_name.map(str::trim).filter(|name| !name.is_empty());
    let display_name = display_name
        .and_then(|name| name.strip_prefix("SSH ·").map(str::trim).or(Some(name)))
        .filter(|name| !name.is_empty() && *name != host_id.as_str());
    display_name.map_or_else(|| localized_text("SSH host"), str::to_owned)
}

fn forward_host_endpoint_label(subtitle: &str) -> &str {
    subtitle.strip_suffix(" · SSH").unwrap_or(subtitle)
}

#[cfg_attr(not(test), allow(dead_code))]
fn forward_host_id_detail(host_id: &dustterm_domain::identity::HostId) -> String {
    crate::locale::text(format!("Host ID: {}", host_id.as_str())).to_string()
}

fn is_exposed_bind(host: &str) -> bool {
    let host = host.trim();
    if host.eq_ignore_ascii_case("localhost") {
        return false;
    }
    match host.parse::<IpAddr>() {
        Ok(address) => !address.is_loopback(),
        Err(_) => !host.is_empty(),
    }
}

fn bind_scope_mode(host: &str) -> ForwardBindScope {
    ForwardBindScope::from_host(host)
}

fn forward_detail_fact(
    label: SharedString,
    value: impl Into<SharedString>,
    theme: ThemeTokens,
    mono_font: SharedString,
    compact_layout: bool,
) -> impl IntoElement {
    let value: SharedString = value.into();
    if compact_layout {
        div()
            .w_full()
            .min_w_0()
            .flex()
            .items_baseline()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(label),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(theme.text_xs)
                    .font_family(mono_font)
                    .text_color(theme.foreground)
                    .child(value),
            )
    } else {
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(
                div()
                    .w_full()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(label),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_size(theme.text_xs)
                    .font_family(mono_font)
                    .text_color(theme.foreground)
                    .child(value),
            )
    }
}

fn forward_session_endpoints(
    forward: &dustterm_application::operations::ManagedPortForwardSnapshot,
) -> (String, String) {
    let config = &forward.forward.config;
    let listener = forward
        .actual_bind
        .as_ref()
        .unwrap_or(&config.bind)
        .to_string();
    let destination = || {
        config
            .destination
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|| localized_text("Not set"))
    };

    match config.kind {
        ForwardKind::Local => (destination(), listener),
        ForwardKind::Remote => (listener, destination()),
        ForwardKind::Dynamic => (localized_text("Host network egress"), listener),
        ForwardKind::RemoteDynamic => (listener, localized_text("Dustterm local network egress")),
    }
}

fn forward_proxy_url(
    forward: &dustterm_application::operations::ManagedPortForwardSnapshot,
) -> Option<String> {
    if !matches!(
        forward.forward.config.kind,
        ForwardKind::Dynamic | ForwardKind::RemoteDynamic
    ) {
        return None;
    }
    if let Some(proxy_url) = forward
        .proxy_url
        .as_deref()
        .filter(|proxy_url| proxy_url.starts_with("socks5h://"))
    {
        return Some(proxy_url.to_owned());
    }

    let bind = forward
        .actual_bind
        .as_ref()
        .unwrap_or(&forward.forward.config.bind);
    let host = match bind.host.as_str() {
        "0.0.0.0" => "127.0.0.1",
        "::" => "::1",
        host => host,
    };
    dustterm_domain::operations::ForwardEndpoint::new(host, bind.port.get())
        .ok()
        .map(|endpoint| format!("socks5h://{endpoint}"))
}

fn forward_copy_address(
    forward: &dustterm_application::operations::ManagedPortForwardSnapshot,
) -> String {
    if let Some(proxy_url) = forward_proxy_url(forward) {
        return proxy_url;
    }
    let (host_endpoint, local_endpoint) = forward_session_endpoints(forward);
    if forward.forward.config.kind == ForwardKind::Remote {
        host_endpoint
    } else {
        local_endpoint
    }
}

#[cfg(test)]
#[path = "../../../../tests/unit/operations_render_forwarding.rs"]
mod tests;
