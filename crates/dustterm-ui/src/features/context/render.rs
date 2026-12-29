//! Look of the context panel.

use gpui_kit::{
    ClickEvent, Context, IntoElement, Window, component::button::Button, div, prelude::*, px,
};

use crate::theme::ThemeTokens;

mod sections;

pub(super) const LOCAL_MACHINE_ID: &str = "machine-local";

pub(super) fn machine_display_label(machine_id: &str) -> gpui_kit::SharedString {
    if machine_id == LOCAL_MACHINE_ID {
        crate::locale::text("Local machine")
    } else {
        machine_id.to_owned().into()
    }
}

use super::{
    ContextArtifactCategory, ContextArtifactIndexState, ContextConnectionKind,
    ContextConnectionStatus, ContextDiagnosticSeverity, ContextLocationConfidence,
    ContextLocationSource, ContextNavigationTarget, ContextPanel, ContextPanelEvent,
    ContextProjectionStatus, ContextSection, ContextSourceStatus,
};

impl ContextPanel {
    pub(super) fn render_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        let projection = self.projection.clone();
        let mut body = div()
            .id("context-inspector-body")
            .flex_1()
            .min_h(px(0.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_3();

        body = body.child(self.render_target_section(theme, cx));
        body = body.child(self.render_workspace_section(theme, cx));
        body = body.child(self.render_location_section(theme, cx));
        body = body.child(self.render_resources_section(theme, cx));
        body = body.child(self.render_discoveries_section(theme, cx));
        body = body.child(render_sources(theme, &projection.sources));
        body = body.child(render_diagnostics(theme, &projection.diagnostics));

        div()
            .id("context-inspector")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(theme.materials.shell)
            .text_color(theme.foreground)
            .child(self.render_header(theme, cx))
            .child(body)
    }

    fn render_header(&mut self, theme: ThemeTokens, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("context-inspector-header")
            .w_full()
            .h(px(48.))
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .bg(theme.panel)
            .child(
                div()
                    .flex_1()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(crate::locale::text("Context")),
            )
            .child(
                div()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(projection_status_label(self.projection.status)),
            )
            .child(
                Button::new("context-inspector-refresh")
                    .compact()
                    .label(crate::locale::text("Refresh"))
                    .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| panel.refresh(cx))),
            )
    }

    fn render_target_section(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let collapsed = self.section_collapsed(ContextSection::Target);
        let mut section = section_container("context-target", theme).child(section_header(
            ContextSection::Target,
            crate::locale::text("Current target"),
            collapsed,
            cx,
        ));
        if !collapsed {
            section = section.child(section_content(
                "context-target-content",
                theme,
                render_target_card(self, theme, cx),
            ));
        }
        section
    }
}

fn section_header(
    section: ContextSection,
    title: gpui_kit::SharedString,
    collapsed: bool,
    cx: &mut Context<ContextPanel>,
) -> Button {
    Button::new(format!("context-section-{section:?}"))
        .w_full()
        .compact()
        .label(if collapsed {
            crate::locale::text(format!("▸ {title}"))
        } else {
            crate::locale::text(format!("▾ {title}"))
        })
        .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
            panel.toggle_section(section, cx);
        }))
}

fn section_container(id: &'static str, theme: ThemeTokens) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .rounded_md()
        .bg(theme.panel)
}

fn section_content(
    id: &'static str,
    theme: ThemeTokens,
    content: impl IntoElement,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .px_2()
        .py_1()
        .bg(theme.panel)
        .child(content)
}

fn detail_row(
    label: gpui_kit::SharedString,
    value: impl IntoElement,
    theme: ThemeTokens,
) -> gpui_kit::Div {
    div()
        .w_full()
        .flex()
        .items_start()
        .gap_2()
        .child(
            div()
                .w(px(92.))
                .flex_shrink_0()
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(theme.text_xs)
                .text_color(theme.foreground)
                .child(value),
        )
}

fn empty_note(en: &'static str, theme: ThemeTokens) -> gpui_kit::Div {
    div()
        .w_full()
        .px_2()
        .py_1()
        .text_size(theme.text_xs)
        .text_color(theme.muted)
        .child(crate::locale::text(en))
}

fn render_target_card(
    panel: &mut ContextPanel,
    theme: ThemeTokens,
    cx: &mut Context<ContextPanel>,
) -> gpui_kit::AnyElement {
    let target = panel.projection.active_target.clone();
    let Some(target) = target else {
        return empty_note("No target is available.", theme).into_any_element();
    };
    let mut card = div()
        .id("context-target-card")
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .child(detail_row(
            crate::locale::text("Kind"),
            crate::locale::text(connection_kind_label_en(target.kind)),
            theme,
        ))
        .child(detail_row(
            crate::locale::text("Name"),
            target.label.clone(),
            theme,
        ));
    if let Some(host_id) = target.host_id.clone() {
        let navigation = ContextNavigationTarget::Host(host_id.clone());
        card = card.child(
            Button::new(format!("context-host-{}", host_id.as_str()))
                .w_full()
                .compact()
                .label(crate::locale::text(format!("Host: {}", host_id.as_str())))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(ContextPanelEvent::Navigate(navigation.clone()));
                })),
        );
    }
    if let Some(container_id) = target.container_id.as_ref() {
        card = card.child(detail_row(
            crate::locale::text("Container"),
            container_id.clone(),
            theme,
        ));
    }
    if target.reference.is_some() {
        card = card.child(detail_row(
            crate::locale::text("Reference"),
            target.reference.clone().unwrap_or_default(),
            theme,
        ));
    }
    card.into_any_element()
}

fn projection_status_label(status: ContextProjectionStatus) -> gpui_kit::SharedString {
    match status {
        ContextProjectionStatus::NoWorkspace => crate::locale::text("No workspace"),
        ContextProjectionStatus::Restoring => crate::locale::text("Restoring"),
        ContextProjectionStatus::Ready => crate::locale::text("Ready"),
        ContextProjectionStatus::Partial => crate::locale::text("Partial data"),
        ContextProjectionStatus::Unavailable => crate::locale::text("Unavailable"),
    }
}

fn location_source_label(source: ContextLocationSource) -> gpui_kit::SharedString {
    match source {
        ContextLocationSource::LiveShellIntegration => crate::locale::text("Live shell state"),
        ContextLocationSource::PersistedCurrentDirectory => {
            crate::locale::text("Persisted current directory")
        }
        ContextLocationSource::ConfiguredStartDirectory => {
            crate::locale::text("Configured start directory")
        }
        ContextLocationSource::WorkspaceFile => crate::locale::text("Workspace file"),
        ContextLocationSource::Unavailable => crate::locale::text("Not collected"),
    }
}

fn location_confidence_label(confidence: ContextLocationConfidence) -> gpui_kit::SharedString {
    match confidence {
        ContextLocationConfidence::High => crate::locale::text("High"),
        ContextLocationConfidence::Medium => crate::locale::text("Medium"),
        ContextLocationConfidence::Low => crate::locale::text("Low"),
        ContextLocationConfidence::Unknown => crate::locale::text("Unknown"),
    }
}

fn connection_status_label(status: ContextConnectionStatus) -> gpui_kit::SharedString {
    match status {
        ContextConnectionStatus::Ready => crate::locale::text("Ready"),
        ContextConnectionStatus::Starting => crate::locale::text("Starting"),
        ContextConnectionStatus::Restoring => crate::locale::text("Restoring"),
        ContextConnectionStatus::Closing => crate::locale::text("Closing"),
        ContextConnectionStatus::Failed => crate::locale::text("Failed"),
        ContextConnectionStatus::Offline => crate::locale::text("Offline"),
    }
}

fn source_status_label(status: ContextSourceStatus) -> gpui_kit::SharedString {
    match status {
        ContextSourceStatus::Available => crate::locale::text("Available"),
        ContextSourceStatus::Loading => crate::locale::text("Loading"),
        ContextSourceStatus::Stale => crate::locale::text("Stale"),
        ContextSourceStatus::Unavailable => crate::locale::text("Unavailable"),
        ContextSourceStatus::Error => crate::locale::text("Error"),
    }
}

fn render_sources(
    theme: ThemeTokens,
    sources: &[super::projection::ContextSourceSummary],
) -> impl IntoElement {
    let mut content = div()
        .id("context-sources")
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .p_3()
        .rounded_md()
        .bg(theme.panel)
        .child(
            div()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(crate::locale::text("Data freshness")),
        );
    if sources.is_empty() {
        content = content.child(empty_note("No data sources are reported.", theme));
    } else {
        for source in sources {
            let updated = source.updated_at.as_deref().unwrap_or("—");
            content = content.child(detail_row(
                crate::locale::text(source.source.clone()),
                crate::locale::text(format!(
                    "{} · {updated}",
                    source_status_label(source.status)
                )),
                theme,
            ));
        }
    }
    content
}

fn render_diagnostics(
    theme: ThemeTokens,
    diagnostics: &[super::projection::ContextDiagnosticSummary],
) -> impl IntoElement {
    let mut content = div()
        .id("context-diagnostics")
        .w_full()
        .flex()
        .flex_col()
        .gap_1()
        .p_3()
        .rounded_md()
        .bg(theme.panel)
        .child(
            div()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(crate::locale::text("Diagnostics")),
        );
    if diagnostics.is_empty() {
        content = content.child(empty_note("No diagnostics.", theme));
    } else {
        for diagnostic in diagnostics {
            let severity = match diagnostic.severity {
                ContextDiagnosticSeverity::Info => crate::locale::text("Info"),
                ContextDiagnosticSeverity::Warning => crate::locale::text("Warning"),
                ContextDiagnosticSeverity::Error => crate::locale::text("Error"),
            };
            content = content.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .text_size(theme.text_xs)
                    .text_color(if diagnostic.severity == ContextDiagnosticSeverity::Error {
                        theme.error
                    } else {
                        theme.foreground
                    })
                    .child(format!("{} · {}", severity, diagnostic.code))
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_size(theme.text_xs)
                            .text_color(theme.muted)
                            .child(diagnostic.summary.clone()),
                    ),
            );
        }
    }
    content
}

fn artifact_index_label(state: &ContextArtifactIndexState) -> gpui_kit::SharedString {
    match state {
        ContextArtifactIndexState::Available => crate::locale::text("Available"),
        ContextArtifactIndexState::Partial => crate::locale::text("Partial results"),
        ContextArtifactIndexState::Loading => crate::locale::text("Loading"),
        ContextArtifactIndexState::Stale => crate::locale::text("Stale"),
        ContextArtifactIndexState::NotConnected => crate::locale::text("Not connected"),
        ContextArtifactIndexState::Unavailable => crate::locale::text("Unavailable"),
    }
}


fn artifact_category_label_en(category: ContextArtifactCategory) -> &'static str {
    match category {
        ContextArtifactCategory::Link => "Link",
        ContextArtifactCategory::Command => "Command",
    }
}


fn connection_kind_label_en(kind: ContextConnectionKind) -> &'static str {
    match kind {
        ContextConnectionKind::Terminal => "Terminal",
        ContextConnectionKind::Local => "Local",
        ContextConnectionKind::Ssh => "SSH",
        ContextConnectionKind::Telnet => "Telnet",
        ContextConnectionKind::Serial => "Serial port",
        ContextConnectionKind::Container => "Container",
        ContextConnectionKind::FileWorkspace => "File workspace",
        ContextConnectionKind::Unsupported => "Unsupported",
    }
}
