//! Draws the sections of the server tools.

use gpui_kit::{
    App, ClickEvent, Context, Hsla, IntoElement, KeyDownEvent, Pixels, Render, RenderOnce,
    SharedString, Window,
    assets::IconName,
    base::Selectable as _,
    component::{
        ActiveTheme as _, Disableable,
        button::{Button, ButtonVariants},
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px, relative,
};
use std::time::Instant;
use unicode_segmentation::UnicodeSegmentation;

use crate::theme::ThemeTokens;

use super::{OperationsSection, OperationsView, state::SectionPhase};

mod compose_yaml;
pub(super) mod container_panel;
mod forwarding;
pub(super) mod server;
pub(super) mod tmux;

impl Render for OperationsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.self_entity.is_none() {
            self.self_entity = Some(cx.entity().downgrade());
        }
        self.ensure_inputs(window, cx);
        if !self.initialized {
            self.initialized = true;
            if self.active {
                self.start_visible_services(cx);
                self.reload_non_server(cx);
            }
        }
        if self.active
            && self.section_selection.is_fixed()
            && self.section_selection.active() == OperationsSection::Tmux
        {
            self.restore_deferred_tmux_feedback();
        }
        let entrance_now = Instant::now();
        if self.section_selection.is_fixed() {
            if cx.reduce_motion() {
                self.settle_fixed_data_entrance();
            } else if self.active && self.fixed_data_entrance_is_running(entrance_now) {
                window.request_animation_frame();
            }
        }
        let theme = ThemeTokens::current(window, cx);
        let theme = if self.compact_layout {
            theme.for_tool_panel()
        } else {
            theme
        };
        let dedicated_header = self.section_selection.is_fixed();
        let fill_compose_yaml = self.compact_layout
            && self.section_selection.active() == OperationsSection::Containers
            && matches!(
                self.container_host.page(),
                container_panel::ContainerHostPage::ComposeProject { .. }
            )
            && self.container_host.project_tab() == container_panel::ComposeProjectTab::Yaml;
        let mut section_content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .when(self.compact_layout, |body| body.gap_2())
            .when(fill_compose_yaml, |body| body.h_full().min_h_0());
        let scroll_handle = self.operations_scroll.clone();
        match self.section_selection.active() {
            OperationsSection::ServerInfo => {
                section_content = section_content.child(self.render_server(theme, cx));
            }
            OperationsSection::Containers => {
                section_content = section_content.child(self.render_containers(theme, window, cx));
            }
            OperationsSection::Tmux => {
                section_content = section_content.child(self.render_tmux(theme, cx));
            }
            OperationsSection::PortForwards => {
                section_content = section_content.child(self.render_forwards(theme, window, cx));
            }
        }
        let body = div()
            .id("operations-scroll-content")
            .w_full()
            .flex()
            .flex_col()
            .gap_3()
            .when(self.compact_layout, |body| {
                body.flex_1()
                    .min_h_0()
                    .gap_2()
                    .track_scroll(&scroll_handle)
                    .when(fill_compose_yaml, |body| body.overflow_hidden())
                    .when(!fill_compose_yaml, |body| body.overflow_y_scroll())
            })
            .child(section_content)
            .when_some(
                self.status
                    .as_ref()
                    .filter(|_| {
                        !self.compact_layout
                            && !self.status_is_success
                            && self.section_selection.active() != OperationsSection::ServerInfo
                    })
                    .map(|message| self.dismissible_error_banner(message, theme)),
                |view, banner| view.child(banner),
            )
            .when(
                self.container_output.has_state()
                    && !(self.compact_layout
                        && self.section_selection.active() == OperationsSection::Containers)
                    && !matches!(
                        self.container_panel_context,
                        Some(super::ContainerPanelContext::ContainerInfo { .. })
                    ),
                |view| {
                    let mut output = div().w_full().flex().flex_col().gap_1();
                    if self.container_output.phase() == super::DetailReadPhase::Loading {
                        output = output.child(
                            div()
                                .text_size(theme.text_xs)
                                .text_color(theme.muted)
                                .child(crate::locale::text("Loading…")),
                        );
                    }
                    if let Some(message) = self.container_output.feedback() {
                        output = output.child(error_row(message, theme));
                    }
                    if let Some(snapshot) = self.container_output.data() {
                        output = output.child(
                            div()
                                .w_full()
                                .text_size(theme.text_sm)
                                .child(snapshot.display_text()),
                        );
                    }
                    let title = self
                        .container_output_target_label
                        .clone()
                        .unwrap_or_else(|| crate::locale::text("Output").to_string());
                    view.child(section(title, output, theme, self.compact_layout))
                },
            );
        let mut root = div()
            .id("operations-view")
            .size_full()
            .flex()
            .flex_col()
            .bg(if self.compact_layout {
                theme.tool_panel_surface
            } else {
                theme.materials.shell
            })
            .text_color(theme.foreground)
            .on_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                let modifiers = event.keystroke.modifiers;
                if !modifiers.control
                    && !modifiers.platform
                    && !modifiers.alt
                    && !modifiers.shift
                    && event.keystroke.key.eq_ignore_ascii_case("escape")
                    && view.handle_container_escape(window, cx)
                {
                    cx.stop_propagation();
                }
            }));
        if self.compact_layout {
            root = root
                .gap_2()
                .overflow_hidden()
                .p(theme.metrics.panel_padding)
                .when(!dedicated_header, |root| {
                    root.child(self.render_header(theme, cx))
                })
                .when(!self.section_selection.is_fixed(), |view| {
                    view.child(self.render_section_navigation(cx))
                })
                .child(body);
        } else {
            root = root
                .gap_3()
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .p_4()
                .when(!dedicated_header, |root| {
                    root.child(self.render_header(theme, cx))
                })
                .when(!self.section_selection.is_fixed(), |view| {
                    view.child(self.render_section_navigation(cx))
                })
                .child(body);
        }
        root
    }
}

impl OperationsView {
    pub(super) fn clear_expanded_tmux_sessions(&mut self) {
        self.tmux_panel.expanded_session_ids.clear();
    }

    pub(super) fn retain_expanded_tmux_sessions(
        &mut self,
        sessions: &[dustterm_domain::operations::TmuxSession],
    ) {
        self.tmux_panel
            .expanded_session_ids
            .retain(|id| sessions.iter().any(|session| &session.id == id));
    }

    pub(super) fn handle_container_escape(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.section_selection.active() != OperationsSection::Containers
            || self.root_confirmation_active()
            || !matches!(
                self.container_panel_context,
                None | Some(super::ContainerPanelContext::Host { .. })
                    | Some(super::ContainerPanelContext::WorkspaceHost { .. })
            )
        {
            return false;
        }
        match self.container_host.page().clone() {
            container_panel::ContainerHostPage::ComposeProject { .. }
                if self.container_host.project_tab()
                    == container_panel::ComposeProjectTab::Yaml =>
            {
                self.return_from_compose_yaml(cx);
                true
            }
            container_panel::ContainerHostPage::Container { .. } => {
                if let Some(origin) = self.container_host.container_origin().cloned() {
                    self.container_host.return_to_project(origin);
                    self.restore_container_project_scroll();
                } else {
                    self.back_to_container_list();
                }
                cx.notify();
                true
            }
            container_panel::ContainerHostPage::ComposeProject { .. } => {
                self.back_to_container_list();
                cx.notify();
                true
            }
            container_panel::ContainerHostPage::List => {
                if self.container_search.is_empty()
                    || self
                        .inputs
                        .as_ref()
                        .is_some_and(|inputs| inputs.container_search.read(cx).is_composing())
                {
                    return false;
                }
                self.container_search.clear();
                if let Some(inputs) = self.inputs.as_ref() {
                    inputs.container_search.update(cx, |input, cx| {
                        input.set_value(String::new(), window, cx);
                    });
                }
                cx.notify();
                true
            }
        }
    }

    fn dismissible_error_banner(&self, message: &str, theme: ThemeTokens) -> gpui_kit::AnyElement {
        let weak = self.self_entity.clone();
        let mut row = div()
            .id("operations-dismissible-feedback")
            .w_full()
            .min_w_0()
            .flex()
            .items_start()
            .justify_between()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(theme.radius_sm)
            .bg(theme.error.opacity(0.08))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(theme.text_xs)
                    .text_color(theme.error)
                    .child(message.to_owned()),
            );
        if let Some(weak) = weak {
            row = row.child(
                Button::new("operations-feedback-dismiss")
                    .compact()
                    .ghost()
                    .icon(IconName::Close)
                    .accessibility_label(crate::locale::text("Dismiss notice"))
                    .on_click(move |_: &ClickEvent, _, cx| {
                        let _ = weak.update(cx, |view, cx| view.clear_status(cx));
                    }),
            );
        }
        row.into_any_element()
    }

    fn compact_operation_feedback(&self, theme: ThemeTokens) -> Option<gpui_kit::AnyElement> {
        if !self.compact_layout
            || self.status_is_success
            || self.section_selection.active() == OperationsSection::ServerInfo
        {
            return None;
        }
        self.status
            .as_ref()
            .map(|message| self.dismissible_error_banner(message, theme))
    }

    fn render_section_navigation(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let active_section = self.section_selection.active();
        let nav_button =
            |id: &'static str,
             label: SharedString,
             section: OperationsSection,
             cx: &mut Context<Self>| {
                let active = active_section == section;
                Button::new(id)
                    .compact()
                    .ghost()
                    .selected(active)
                    .toggled(active)
                    .label(label)
                    .on_click(cx.listener(move |view, _: &ClickEvent, _, cx| {
                        view.select_section(section, cx)
                    }))
            };
        let server_info = nav_button(
            "operations-section-server-info",
            crate::locale::text("Server"),
            OperationsSection::ServerInfo,
            cx,
        );
        let tmux = nav_button(
            "operations-section-tmux",
            "tmux".into(),
            OperationsSection::Tmux,
            cx,
        );
        let forwards = nav_button(
            "operations-section-port-forwards",
            crate::locale::text("Port forwards"),
            OperationsSection::PortForwards,
            cx,
        );

        div()
            .id("operations-section-navigation")
            .w_full()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(server_info)
            .child(tmux)
            .child(forwards)
    }

    fn render_header(&self, theme: ThemeTokens, cx: &mut Context<Self>) -> impl IntoElement {
        let title = match self.section_selection.active() {
            OperationsSection::ServerInfo => crate::locale::text("Server info"),
            OperationsSection::Containers => crate::locale::text("Containers"),
            OperationsSection::Tmux => crate::locale::text("tmux"),
            OperationsSection::PortForwards => crate::locale::text("Port forwards"),
        };
        let icon = section_icon(self.section_selection.active());
        let refresh_label = if self.section_selection.is_fixed() {
            crate::locale::text("Refresh")
        } else {
            crate::locale::text("Refresh all")
        };
        let container_refresh = (self.section_selection.is_fixed()
            && self.section_selection.active() == OperationsSection::Containers)
            .then(|| {
                let target = match self.container_panel_context.as_ref() {
                    Some(super::ContainerPanelContext::ContainerInfo { target, .. }) => {
                        Some(target.clone())
                    }
                    _ => None,
                };
                let info_refresh = target
                    .clone()
                    .map(|target| (target, self.container_info_tab));
                (
                    self.runtime,
                    self.container_action_ticket(target),
                    info_refresh,
                )
            });
        let refresh = Button::new("operations-refresh")
            .compact()
            .ghost()
            .icon(IconName::RefreshCw)
            .label(refresh_label)
            .on_click(cx.listener({
                let container_refresh = container_refresh.clone();
                move |view, _: &ClickEvent, _, cx| {
                    if let Some((_, ticket, Some((target, kind)))) = container_refresh.as_ref() {
                        if view.container_info_tab == *kind {
                            view.request_container_read(target.clone(), *kind, ticket, cx);
                        }
                    } else if let Some((runtime, ticket, None)) = container_refresh.as_ref() {
                        view.request_container_panel_refresh(*runtime, ticket, cx);
                    } else {
                        view.reload(cx);
                    }
                }
            }));
        let target_label = self.host_target.as_ref().map_or_else(
            || crate::locale::text("Local").to_string(),
            |host| server::operations_target_label(host, &self.host_display_names),
        );
        let mut target_label_element = div()
            .id("operations-target-label")
            .min_w_0()
            .flex_1()
            .text_size(theme.text_xs)
            .text_color(theme.muted)
            .truncate()
            .child(target_label.clone());
        if let Some(host_id) = self.host_target.as_ref() {
            let id = host_id.as_str();
            let target_tooltip = crate::locale::text(format!("Host ID: {id}"));
            target_label_element = target_label_element
                .tooltip(move |window, cx| Tooltip::new(target_tooltip.clone()).build(window, cx))
                .aria_label(crate::locale::text(format!(
                    "{target_label}; Host ID: {id}"
                )));
        }
        div()
            .w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .p_2()
            .rounded_md()
            .bg(theme.materials.chrome)
            .when(!self.compact_layout, |header| {
                header.child(
                    div()
                        .flex_1()
                        .text_size(theme.text_title)
                        .font_weight(gpui_kit::FontWeight::BOLD)
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(gpui_kit::component::Icon::new(icon).text_color(theme.muted))
                        .child(if self.section_selection.is_fixed() {
                            title.clone()
                        } else {
                            crate::locale::text("Operations")
                        }),
                )
            })
            .when(
                self.compact_layout && self.section_selection.is_fixed(),
                |header| {
                    header.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(theme.text_sm)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child(gpui_kit::component::Icon::new(icon).text_color(theme.muted))
                            .child(title.clone()),
                    )
                },
            )
            .child(target_label_element)
            .child(refresh)
            .when_some(
                self.mutation_cancellation.as_ref(),
                |header, cancellation| {
                    let cancel_requested = cancellation.is_cancelled();
                    header.child(
                        Button::new("operations-cancel-current-mutation")
                            .compact()
                            .ghost()
                            .icon(IconName::X)
                            .label(if cancel_requested {
                                crate::locale::text("Cancelling…")
                            } else {
                                crate::locale::text("Cancel operation")
                            })
                            .disabled(cancel_requested)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                view.cancel_operation_mutation(cx)
                            })),
                    )
                },
            )
    }

    fn render_containers(
        &mut self,
        theme: ThemeTokens,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let context = self.container_panel_context.clone().unwrap_or(
            super::ContainerPanelContext::Unavailable {
                reason: super::ContainerPanelUnavailableReason::NoTerminal,
            },
        );
        container_panel::render(self, &context, theme, cx)
    }
}

fn container_inspect(
    details: &dustterm_domain::operations::ContainerInspect,
    theme: ThemeTokens,
) -> impl IntoElement {
    let theme = theme.for_inspector();
    let command = details
        .entrypoint
        .iter()
        .chain(details.command.iter())
        .cloned()
        .collect::<Vec<_>>();
    let runtime = match details.target.runtime {
        dustterm_domain::operations::ContainerRuntime::Docker => "docker",
        dustterm_domain::operations::ContainerRuntime::Podman => "podman",
    };
    let container_id = details.id.clone();
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(container_detail_row(
                    &localized_text("Image"),
                    details.image.clone(),
                    theme,
                ))
                .child(container_detail_row(
                    &localized_text("Status"),
                    details.status.clone(),
                    theme,
                ))
                .child(container_detail_row(
                    &localized_text("Runtime"),
                    runtime,
                    theme,
                ))
                .child(container_detail_value(
                    &localized_text("Full ID"),
                    container_id,
                    true,
                    theme,
                ))
                .child(container_detail_row(
                    &localized_text("Working directory"),
                    details.working_dir.as_deref().unwrap_or("-"),
                    theme,
                ))
                .child(container_detail_row(
                    &localized_text("User"),
                    details.user.as_deref().unwrap_or("-"),
                    theme,
                )),
        )
        .child(container_detail_chips(
            &localized_text("Ports"),
            &details.ports,
            theme,
        ))
        .child(container_detail_chips(
            &localized_text("Networks"),
            &details.networks,
            theme,
        ))
        .child(container_detail_chips(
            &localized_text("Command"),
            &command,
            theme,
        ))
        .when(!details.labels.is_empty(), |view| {
            let values = details
                .labels
                .iter()
                .take(6)
                .map(|(key, value)| format!("{key} = {value}"))
                .collect::<Vec<_>>();
            view.child(container_detail_chips("Labels", &values, theme))
        })
}

fn container_detail_row(
    label: impl Into<String>,
    value: impl Into<String>,
    theme: ThemeTokens,
) -> impl IntoElement + 'static {
    container_detail_value(label, value, false, theme.for_inspector())
}

#[derive(IntoElement)]
struct MonoDetailText {
    text: String,
    size: Pixels,
    color: Hsla,
}

impl RenderOnce for MonoDetailText {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mono_font = cx.theme().mono_font_family.clone();
        div()
            .w_full()
            .min_w_0()
            .font_family(mono_font)
            .text_size(self.size)
            .line_height(relative(1.4))
            .text_color(self.color)
            .child(self.text)
    }
}

fn container_detail_value(
    label: impl Into<String>,
    value: impl Into<String>,
    mono: bool,
    theme: ThemeTokens,
) -> impl IntoElement + 'static {
    let label = label.into();
    let value: String = value.into();
    let display_value = if value.trim().is_empty() {
        "-".to_owned()
    } else {
        add_container_detail_soft_breaks(&value)
    };
    let value_element = if mono {
        MonoDetailText {
            text: display_value,
            size: theme.text_xs,
            color: theme.foreground,
        }
        .into_any_element()
    } else {
        div()
            .w_full()
            .min_w_0()
            .text_size(theme.text_sm)
            .line_height(relative(1.4))
            .text_color(theme.foreground)
            .child(display_value)
            .into_any_element()
    };
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            div()
                .w_full()
                .min_w_0()
                .text_size(theme.text_xs)
                .line_height(relative(1.4))
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(theme.muted)
                .child(label),
        )
        .child(value_element)
}

fn container_detail_chips(
    label: impl Into<String>,
    values: &[String],
    theme: ThemeTokens,
) -> impl IntoElement + 'static {
    let chips = values
        .iter()
        .map(|value| {
            div()
                .min_w_0()
                .max_w_full()
                .rounded_lg()
                .bg(theme.secondary)
                .px_2()
                .py_1()
                .child(MonoDetailText {
                    text: add_container_detail_soft_breaks(value),
                    size: theme.text_xs,
                    color: theme.subtle,
                })
        })
        .collect::<Vec<_>>();
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(theme.metrics.gap)
        .child(
            div()
                .text_size(theme.text_xs)
                .line_height(relative(1.4))
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(theme.muted)
                .child(label.into()),
        )
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(chips)
                .when(values.is_empty(), |view| {
                    view.text_size(theme.text_sm)
                        .text_color(theme.muted)
                        .child("-")
                }),
        )
}

fn add_container_detail_soft_breaks(value: &str) -> String {
    const TOKEN_BREAK_INTERVAL: usize = 12;

    let mut display = String::with_capacity(
        value
            .len()
            .saturating_add(value.len() / TOKEN_BREAK_INTERVAL),
    );
    let mut token_graphemes = 0;
    let mut graphemes = value.graphemes(true).peekable();
    let is_natural_break = |grapheme: &str| {
        grapheme.chars().any(|character| {
            character.is_whitespace()
                || matches!(
                    character,
                    '/' | '\\' | '.' | ':' | '_' | '-' | '·' | ',' | ';' | '='
                )
        })
    };
    let is_soft_break_delimiter = |grapheme: &str| {
        grapheme.chars().any(|character| {
            matches!(
                character,
                '/' | '\\' | '.' | ':' | '_' | '-' | '·' | ',' | ';' | '='
            )
        })
    };
    while let Some(grapheme) = graphemes.next() {
        display.push_str(grapheme);
        if is_natural_break(grapheme) {
            token_graphemes = 0;
            if is_soft_break_delimiter(grapheme)
                && graphemes.peek().is_some_and(|next| !is_natural_break(next))
            {
                display.push('\u{200b}');
            }
        } else {
            token_graphemes += 1;
            if token_graphemes == TOKEN_BREAK_INTERVAL
                && graphemes.peek().is_some_and(|next| !is_natural_break(next))
            {
                display.push('\u{200b}');
                token_graphemes = 0;
            }
        }
    }
    display
}

fn localized_text(en_us: &str) -> String {
    crate::locale::text(en_us).to_string()
}

fn error_row(message: &str, theme: ThemeTokens) -> impl IntoElement {
    div()
        .text_size(theme.text_xs)
        .text_color(theme.error)
        .child(message.to_owned())
}

fn section(
    title: impl Into<SharedString>,
    content: impl IntoElement,
    theme: ThemeTokens,
    compact: bool,
) -> impl IntoElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .when(compact, |section| section.gap_1().p_2())
        .when(!compact, |section| section.p_3())
        .rounded_md()
        .bg(theme.content_surface())
        .child(
            div()
                .text_size(theme.text_body)
                .font_weight(gpui_kit::FontWeight::BOLD)
                .child(title.into()),
        )
        .child(content)
}

fn section_page(
    title: impl Into<SharedString>,
    content: impl IntoElement,
    theme: ThemeTokens,
    compact: bool,
    fixed: bool,
) -> impl IntoElement {
    section_page_with_fill(title, content, theme, compact, fixed, false)
}

fn section_page_with_fill(
    title: impl Into<SharedString>,
    content: impl IntoElement,
    theme: ThemeTokens,
    compact: bool,
    fixed: bool,
    fill_height: bool,
) -> impl IntoElement {
    let title = title.into();
    let flattened = is_fixed_compact_operations_panel(compact, fixed);
    let mut page = div()
        .w_full()
        .flex()
        .flex_col()
        .gap_2()
        .when(fill_height, |page| page.h_full().min_h_0());
    if !flattened {
        page = page
            .when(compact, |page| page.gap_1().p_2())
            .when(!compact, |page| page.p_3())
            .rounded_md();
    }
    if !fixed {
        page = page.child(
            div()
                .text_size(if compact {
                    theme.text_sm
                } else {
                    theme.text_heading
                })
                .font_weight(gpui_kit::FontWeight::BOLD)
                .child(title),
        );
    }
    page.child(content)
}

fn is_fixed_compact_operations_panel(compact: bool, fixed: bool) -> bool {
    compact && fixed
}

fn section_icon(section: OperationsSection) -> IconName {
    match section {
        OperationsSection::ServerInfo => IconName::Activity,
        OperationsSection::Containers => IconName::Container,
        OperationsSection::Tmux => IconName::PanelsTopLeft,
        OperationsSection::PortForwards => IconName::Network,
    }
}

fn tmux_attach_guidance(attach_ready: bool, has_binding: bool) -> Option<&'static str> {
    if attach_ready {
        None
    } else if has_binding {
        Some("The focused terminal does not match this list; switch to the matching terminal.")
    } else {
        Some("Focus a terminal for this target to attach.")
    }
}

pub(super) fn bounded_text(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_owned();
    }
    let mut result = value.chars().take(limit).collect::<String>();
    result.push_str(crate::locale::text("\n… (truncated in UI)").as_ref());
    result
}

#[cfg(test)]
#[path = "../../../tests/unit/operations_render_tmux.rs"]
mod tmux_tests;
