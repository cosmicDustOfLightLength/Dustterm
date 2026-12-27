//! Sections of the context panel.

use gpui_kit::{
    ClickEvent, Context, IntoElement,
    component::{
        Disableable,
        button::{Button, ButtonVariants},
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px,
};

use crate::theme::ThemeTokens;

use super::{
    super::{
        ContextArtifactIndexState, ContextNavigationTarget, ContextPanel, ContextPanelEvent,
        ContextSection,
    },
    artifact_category_label_en, artifact_index_label,
    connection_kind_label_en, connection_status_label, detail_row,
    empty_note, location_confidence_label, location_source_label, section_container,
    section_content, section_header,
};

fn render_runtime_counts(
    ready: usize,
    pending: usize,
    failed: usize,
    theme: ThemeTokens,
) -> impl IntoElement {
    let values = [
        (crate::locale::text("Ready"), ready),
        (crate::locale::text("Pending"), pending),
        (crate::locale::text("Failed"), failed),
    ];
    let mut row = div()
        .id("context-runtime-status-counts")
        .w_full()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_1();
    for (label, count) in values {
        row = row.child(
            div()
                .flex_1()
                .min_w(px(72.))
                .flex()
                .items_center()
                .justify_between()
                .gap_1()
                .px_2()
                .py_1()
                .rounded_sm()
                .bg(theme.secondary)
                .child(
                    div()
                        .min_w(px(0.))
                        .flex_shrink_1()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(label),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(theme.text_xs)
                        .text_color(theme.foreground)
                        .child(count.to_string()),
                ),
        );
    }
    row
}

impl ContextPanel {
    pub(super) fn render_workspace_section(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let projection = self.projection.clone();
        let collapsed = self.section_collapsed(ContextSection::Workspace);
        let mut section = section_container("context-workspace", theme).child(section_header(
            ContextSection::Workspace,
            crate::locale::text("Workspace"),
            collapsed,
            cx,
        ));
        if !collapsed {
            let machine_identity = projection.machine_id.clone();
            let machine_label = machine_identity
                .as_deref()
                .map(super::machine_display_label)
                .or_else(|| {
                    projection
                        .selected_host_id
                        .as_ref()
                        .map(|host_id| host_id.to_string().into())
                })
                .unwrap_or_else(|| crate::locale::text("Not selected"));
            let machine_value = match machine_identity.as_deref() {
                Some(super::LOCAL_MACHINE_ID) => {
                    let machine_tooltip = machine_identity
                        .clone()
                        .unwrap_or_else(|| super::LOCAL_MACHINE_ID.to_owned());
                    div()
                        .id("context-machine-identity")
                        .tooltip(move |window, cx| {
                            Tooltip::new(machine_tooltip.clone()).build(window, cx)
                        })
                        .child(machine_label)
                        .into_any_element()
                }
                _ => div().child(machine_label).into_any_element(),
            };
            let mut content = section_content(
                "context-workspace-content",
                theme,
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(detail_row(
                        crate::locale::text("Workspace"),
                        crate::locale::text(projection.subject_title.clone()),
                        theme,
                    ))
                    .child(detail_row(
                        crate::locale::text("Machine"),
                        machine_value,
                        theme,
                    )),
            );
            if projection.tabs.is_empty() {
                content = content.child(empty_note("There are no navigable tabs.", theme));
            } else {
                let mut tabs = div()
                    .id("context-tab-list")
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pt_2();
                for tab in &projection.tabs {
                    let target = ContextNavigationTarget::Tab(tab.tab_id.clone());
                    let selected = tab.active;
                    let label = crate::locale::text(format!(
                        "{} · {}{}",
                        tab.title,
                        connection_kind_label_en(tab.kind),
                        if selected { " · active" } else { "" }
                    ));
                    tabs = tabs.child(
                        Button::new(format!("context-tab-{}", tab.tab_id.as_str()))
                            .w_full()
                            .compact()
                            .label(label)
                            .when(selected, Button::primary)
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.emit(ContextPanelEvent::Navigate(target.clone()));
                            })),
                    );
                }
                content = content.child(tabs);
            }
            section = section.child(content);
        }
        section
    }

    pub(super) fn render_location_section(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let location = self.projection.location.clone();
        let collapsed = self.section_collapsed(ContextSection::Location);
        let mut section = section_container("context-location", theme).child(section_header(
            ContextSection::Location,
            crate::locale::text("Location"),
            collapsed,
            cx,
        ));
        if !collapsed {
            let path = location
                .path
                .clone()
                .unwrap_or_else(|| crate::locale::text("Unavailable").to_string());
            section = section.child(section_content(
                "context-location-content",
                theme,
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(detail_row(crate::locale::text("Path"), path, theme))
                    .child(detail_row(
                        crate::locale::text("Source"),
                        location_source_label(location.source),
                        theme,
                    ))
                    .child(detail_row(
                        crate::locale::text("Confidence"),
                        location_confidence_label(location.confidence),
                        theme,
                    )),
            ));
        }
        section
    }

    pub(super) fn render_resources_section(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let projection = self.projection.clone();
        let collapsed = self.section_collapsed(ContextSection::Resources);
        let mut section = section_container("context-resources", theme).child(section_header(
            ContextSection::Resources,
            crate::locale::text("Resources and runtime"),
            collapsed,
            cx,
        ));
        if !collapsed {
            let pane = projection.active_pane.as_ref();
            let mut content = section_content(
                "context-resources-content",
                theme,
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(detail_row(
                        crate::locale::text("Tabs"),
                        projection.runtime.tab_count.to_string(),
                        theme,
                    ))
                    .child(detail_row(
                        crate::locale::text("Panes"),
                        projection.runtime.pane_count.to_string(),
                        theme,
                    ))
                    .child(render_runtime_counts(
                        projection.runtime.ready_pane_count,
                        projection.runtime.pending_pane_count,
                        projection.runtime.failed_pane_count,
                        theme,
                    )),
            );
            if let Some(pane) = pane {
                let target = ContextNavigationTarget::Pane(pane.pane_id.clone());
                content = content.child(
                    Button::new(format!("context-active-pane-{}", pane.pane_id.as_str()))
                        .w_full()
                        .compact()
                        .label(crate::locale::text(format!("Active pane: {}", pane.title)))
                        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                            cx.emit(ContextPanelEvent::Navigate(target.clone()));
                        })),
                );
                content = content
                    .child(detail_row(
                        crate::locale::text("Connection"),
                        connection_status_label(pane.status),
                        theme,
                    ))
                    .child(detail_row(
                        crate::locale::text("Grid"),
                        format!("{} × {}", pane.columns, pane.rows),
                        theme,
                    ))
                    .child(detail_row(
                        crate::locale::text("Shell"),
                        pane.shell
                            .clone()
                            .unwrap_or_else(|| crate::locale::text("Unknown").to_string()),
                        theme,
                    ));
            } else {
                content = content.child(empty_note(
                    "The active tab has no available terminal pane.",
                    theme,
                ));
            }
            content = content.child(detail_row(
                crate::locale::text("Round-trip latency"),
                projection.runtime.latency_ms.map_or_else(
                    || crate::locale::text("Not collected").to_string(),
                    |latency| format!("{latency} ms"),
                ),
                theme,
            ));
            content = content.child(detail_row(
                crate::locale::text("tmux"),
                projection.runtime.tmux_attached.map_or_else(
                    || crate::locale::text("Not collected").to_string(),
                    |attached| {
                        if attached {
                            crate::locale::text("Attached").to_string()
                        } else {
                            crate::locale::text("Not attached").to_string()
                        }
                    },
                ),
                theme,
            ));
            section = section.child(content);
        }
        section
    }

    pub(super) fn render_discoveries_section(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let links = self.projection.terminal_links.clone();
        let commands = self.command_artifacts.clone();
        let collapsed = self.section_collapsed(ContextSection::Discoveries);
        let mut section = section_container("context-discoveries", theme).child(section_header(
            ContextSection::Discoveries,
            crate::locale::text("Safe discoveries"),
            collapsed,
            cx,
        ));
        if !collapsed {
            let content = section_content(
                "context-discoveries-content",
                theme,
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(render_terminal_links(&links, theme, cx))
                    .child(render_command_summaries(&commands, theme)),
            );
            section = section.child(content);
        }
        section
    }
}

fn render_terminal_links(
    links: &super::super::ContextTerminalLinkIndex,
    theme: ThemeTokens,
    cx: &mut Context<ContextPanel>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let mut content = div()
        .id("context-terminal-links")
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .child(detail_row(
            crate::locale::text("Terminal links"),
            artifact_index_label(&links.state),
            theme,
        ));

    match links.state {
        ContextArtifactIndexState::NotConnected => {
            content = content.child(empty_note(
                "The terminal link index is not connected.",
                theme,
            ));
        }
        ContextArtifactIndexState::Unavailable => {
            content = content.child(empty_note(
                "Terminal links are unavailable for this pane.",
                theme,
            ));
        }
        ContextArtifactIndexState::Loading => {
            content = content.child(empty_note("Indexing the current terminal viewport.", theme));
        }
        ContextArtifactIndexState::Partial => {
            content = content.child(empty_note(
                "The scan budget was reached; this list may be incomplete.",
                theme,
            ));
        }
        ContextArtifactIndexState::Stale => {
            content = content.child(empty_note(
                "The viewport changed; cached links are read-only.",
                theme,
            ));
        }
        ContextArtifactIndexState::Available if links.entries.is_empty() => {
            content = content.child(empty_note(
                "No links were found in the current viewport.",
                theme,
            ));
        }
        ContextArtifactIndexState::Available => {}
    }

    let can_open = matches!(
        links.state,
        ContextArtifactIndexState::Available | ContextArtifactIndexState::Partial
    );
    for (index, entry) in links.entries.iter().enumerate() {
        let identity = links.identity.clone();
        let candidate_id = entry.id;
        let label = crate::locale::text(format!(
            "{} · {} · {}",
            index + 1,
            link_source_label_en(entry.source),
            entry.label
        ));
        content = content.child(
            Button::new(format!("context-terminal-link-{index}"))
                .w_full()
                .compact()
                .label(label)
                .disabled(!can_open || identity.is_none())
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    if let Some(identity) = identity.clone() {
                        cx.emit(ContextPanelEvent::OpenLink {
                            identity,
                            candidate_id,
                        });
                    }
                })),
        );
    }
    content
}

fn render_command_summaries(
    commands: &super::super::ContextArtifactIndex,
    theme: ThemeTokens,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let mut content = div()
        .id("context-command-blocks")
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .child(detail_row(
            crate::locale::text("Command blocks"),
            artifact_index_label(&commands.state),
            theme,
        ));
    match commands.state {
        ContextArtifactIndexState::NotConnected => {
            content = content.child(empty_note(
                "The OSC 133 command-block source is not connected.",
                theme,
            ));
        }
        ContextArtifactIndexState::Unavailable => {
            content = content.child(empty_note(
                "Command-block state is unavailable for the active terminal.",
                theme,
            ));
        }
        ContextArtifactIndexState::Loading => {
            content = content.child(empty_note(
                "Reading command-block state for the active terminal.",
                theme,
            ));
        }
        ContextArtifactIndexState::Partial => {
            content = content.child(empty_note(
                "Only trusted status summaries are shown; command text is filtered.",
                theme,
            ));
        }
        ContextArtifactIndexState::Stale => {
            content = content.child(empty_note("The command-block snapshot is stale.", theme));
        }
        ContextArtifactIndexState::Available => {}
    }
    if commands.entries.is_empty()
        && matches!(
            commands.state,
            ContextArtifactIndexState::Available | ContextArtifactIndexState::Partial
        )
    {
        content = content.child(empty_note(
            "There are no command blocks in this session.",
            theme,
        ));
    }
    for (index, entry) in commands.entries.iter().enumerate() {
        content = content.child(detail_row(
            crate::locale::text(format!(
                "{} · {}",
                artifact_category_label_en(entry.category),
                index + 1
            )),
            entry.title.clone(),
            theme,
        ));
    }
    content
}

fn link_source_label_en(source: crate::terminal_canvas::TerminalLinkSource) -> &'static str {
    match source {
        crate::terminal_canvas::TerminalLinkSource::Osc8 => "OSC8 link",
        crate::terminal_canvas::TerminalLinkSource::Text => "Text link",
    }
}
