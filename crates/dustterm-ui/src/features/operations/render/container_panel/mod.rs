//! Containers, Compose projects and details for the host of the terminal.

mod detail;
mod info;
mod list;
mod project;

use gpui_kit::{
    AnyElement, ClickEvent, Context, ElementId, IntoElement, Pixels, SharedString, Window,
    assets::IconName,
    base::Selectable as _,
    component::{
        Disableable,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    div,
    prelude::*,
    px,
};
use dustterm_domain::{
    identity::HostId,
    operations::{
        ComposeAction, ComposeProjectTarget, ContainerAction, ContainerRuntime, ContainerStatus,
        ContainerSummary, ContainerTarget,
    },
};

use crate::{theme::ThemeTokens, ui_button::icon_button};

use super::super::{
    ContainerPanelContext, ContainerPanelUnavailableReason, ContainerReadKind, OperationsEvent,
    OperationsView, container_panel::ContainerPanelActionTicket, state::ContainerMutationRequest,
};

#[cfg(test)]
#[allow(unused_imports)]
use detail::{ContainerStatsDisplay, container_stats_display, format_container_stats_raw};
#[cfg(test)]
#[allow(unused_imports)]
use list::{
    compose_project_element_key, container_row_titles, container_summary, filter_compose_projects,
};
#[cfg(test)]
#[allow(unused_imports)]
use project::{ComposeProjectDisplayMetadata, compose_project_display_metadata};

pub(super) const CONTAINER_MENU_WIDTH: Pixels = px(176.);


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ContainerRowActivation {
    Inspect,
    Enter,
}

pub(super) fn container_row_activation(
    project_detail: bool,
    event: &ClickEvent,
    status: ContainerStatus,
) -> ContainerRowActivation {
    if project_detail {
        return ContainerRowActivation::Inspect;
    }
    if matches!(event, ClickEvent::Keyboard(click) if click.button == gpui_kit::KeyboardButton::Enter)
        && status == ContainerStatus::Running
    {
        return ContainerRowActivation::Enter;
    }
    ContainerRowActivation::Inspect
}

impl OperationsView {
    pub(in crate::features::operations) fn set_host_container_include_stopped(
        &mut self,
        include_stopped: bool,
        cx: &mut Context<Self>,
    ) {
        if self.container_host.set_include_stopped(include_stopped) {
            self.load_containers(cx);
        }
    }

    pub(super) fn clear_container_list_filters(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        if !self.container_search.is_empty() {
            self.container_search.clear();
            changed = true;
        }
        if let Some(inputs) = self.inputs.as_ref() {
            inputs.container_search.update(cx, |input, cx| {
                if !input.value().is_empty() {
                    input.set_value(String::new(), window, cx);
                }
            });
        }
        if !self.container_host.include_stopped() {
            self.set_host_container_include_stopped(true, cx);
            return;
        }
        if changed {
            cx.notify();
        }
    }

    pub(super) fn container_default_files_path(&self, target: &ContainerTarget) -> String {
        self.container_inspect
            .data()
            .filter(|details| &details.target == target)
            .and_then(|details| details.working_dir.as_deref())
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .unwrap_or("/")
            .to_owned()
    }

    pub(super) fn request_container_pin(
        &mut self,
        container: ContainerSummary,
        ticket: &ContainerPanelActionTicket,
        cx: &mut Context<Self>,
    ) {
        let target = container.target.clone();
        if ticket.target.as_ref() != Some(&target)
            || !self.container_action_ticket_is_current(ticket, Some(&target))
        {
            return;
        }
        match self.container_panel_context.as_ref() {
            Some(
                ContainerPanelContext::Host { .. } | ContainerPanelContext::WorkspaceHost { .. },
            ) => {}
            None if !self.section_selection.is_fixed() => {}
            _ => return,
        }

        self.container_host.select_container_row(target.clone());
        cx.emit(OperationsEvent::ContainerPinRequested {
            context: ticket.context.clone(),
            target,
            container: Box::new(container),
        });
        cx.notify();
    }

    pub(super) fn open_host_container_inspector(
        &mut self,
        target: ContainerTarget,
        tab: Option<HostContainerTab>,
        project_origin: Option<ComposeProjectTarget>,
        cx: &mut Context<Self>,
    ) {
        let ticket = self.container_action_ticket(Some(target.clone()));
        self.leave_container_page_scroll();
        match project_origin {
            Some(project) => {
                self.container_host
                    .select_container_in_project(target.clone(), project, tab);
            }
            None => {
                self.container_host
                    .select_container_for_inspection(target.clone(), tab);
            }
        }
        let kind = match self.container_host.container_tab() {
            HostContainerTab::Details => ContainerReadKind::Inspect,
            HostContainerTab::Stats => ContainerReadKind::Stats,
        };
        self.request_container_read(target, kind, &ticket, cx);
        cx.notify();
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::features::operations) enum ContainerHostGroupMode {
    #[default]
    Compose,
    Status,
    Flat,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::features::operations) enum ComposeProjectTab {
    #[default]
    Overview,
    Containers,
    Yaml,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::features::operations) enum HostContainerTab {
    #[default]
    Details,
    Stats,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::features::operations) enum ContainerHostPage {
    #[default]
    List,
    ComposeProject {
        target: ComposeProjectTarget,
    },
    Container {
        target: ContainerTarget,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ContainerHostScope {
    host_id: Option<HostId>,
    runtime: ContainerRuntime,
}

#[derive(Clone, Debug)]
pub(in crate::features::operations) struct ContainerHostPresentation {
    scope: Option<ContainerHostScope>,
    include_stopped: bool,
    group_mode: ContainerHostGroupMode,
    page: ContainerHostPage,
    project_tab: ComposeProjectTab,
    container_tab: HostContainerTab,
    container_origin: Option<ComposeProjectTarget>,
    selected_project: Option<ComposeProjectTarget>,
    selected_container: Option<ContainerTarget>,
    expanded_projects: Vec<ComposeProjectTarget>,
    stats_raw_expanded: bool,
}

impl Default for ContainerHostPresentation {
    fn default() -> Self {
        Self {
            scope: None,
            include_stopped: true,
            group_mode: ContainerHostGroupMode::Compose,
            page: ContainerHostPage::List,
            project_tab: ComposeProjectTab::Overview,
            container_tab: HostContainerTab::Details,
            container_origin: None,
            selected_project: None,
            selected_container: None,
            expanded_projects: Vec::new(),
            stats_raw_expanded: false,
        }
    }
}

impl ContainerHostPresentation {
    pub(in crate::features::operations) fn reset_for_target(
        &mut self,
        host_id: Option<&HostId>,
        runtime: ContainerRuntime,
    ) -> bool {
        let next_scope = Some(ContainerHostScope {
            host_id: host_id.cloned(),
            runtime,
        });
        if self.scope == next_scope {
            return false;
        }
        self.page = ContainerHostPage::List;
        self.expanded_projects.clear();
        self.project_tab = ComposeProjectTab::Overview;
        self.container_tab = HostContainerTab::Details;
        self.container_origin = None;
        self.selected_project = None;
        self.selected_container = None;
        self.stats_raw_expanded = false;
        self.scope = next_scope;
        true
    }

    pub(in crate::features::operations) fn include_stopped(&self) -> bool {
        self.include_stopped
    }

    pub(in crate::features::operations) fn set_include_stopped(
        &mut self,
        include_stopped: bool,
    ) -> bool {
        let changed = self.include_stopped != include_stopped;
        self.include_stopped = include_stopped;
        changed
    }

    pub(in crate::features::operations) fn group_mode(&self) -> ContainerHostGroupMode {
        self.group_mode
    }

    pub(in crate::features::operations) fn set_group_mode(
        &mut self,
        group_mode: ContainerHostGroupMode,
    ) -> bool {
        let changed = self.group_mode != group_mode;
        self.group_mode = group_mode;
        changed
    }

    pub(in crate::features::operations) fn page(&self) -> &ContainerHostPage {
        &self.page
    }

    pub(in crate::features::operations) fn is_project_expanded(
        &self,
        target: &ComposeProjectTarget,
    ) -> bool {
        self.expanded_projects
            .iter()
            .any(|expanded| expanded == target)
    }

    pub(in crate::features::operations) fn is_project_selected(
        &self,
        target: &ComposeProjectTarget,
    ) -> bool {
        self.selected_project.as_ref() == Some(target)
    }

    pub(in crate::features::operations) fn is_container_selected(
        &self,
        target: &ContainerTarget,
    ) -> bool {
        self.selected_container.as_ref() == Some(target)
    }

    pub(in crate::features::operations) fn toggle_project_expanded(
        &mut self,
        target: ComposeProjectTarget,
    ) {
        if let Some(index) = self
            .expanded_projects
            .iter()
            .position(|expanded| expanded == &target)
        {
            self.expanded_projects.remove(index);
        } else {
            self.expanded_projects.push(target);
        }
    }

    pub(in crate::features::operations) fn navigate_to_list(&mut self) {
        self.page = ContainerHostPage::List;
        self.container_origin = None;
        self.stats_raw_expanded = false;
    }

    pub(in crate::features::operations) fn select_project(&mut self, target: ComposeProjectTarget) {
        self.selected_project = Some(target.clone());
        self.selected_container = None;
        self.container_origin = None;
        self.project_tab = ComposeProjectTab::Overview;
        self.stats_raw_expanded = false;
        self.page = ContainerHostPage::ComposeProject { target };
    }

    pub(in crate::features::operations) fn select_container_row(
        &mut self,
        target: ContainerTarget,
    ) {
        let on_project_page = matches!(self.page, ContainerHostPage::ComposeProject { .. });
        self.selected_container = Some(target);
        if !on_project_page {
            self.selected_project = None;
        }
    }

    pub(in crate::features::operations) fn select_container_for_inspection(
        &mut self,
        target: ContainerTarget,
        tab: Option<HostContainerTab>,
    ) {
        self.select_container_with_origin(target, None, tab);
    }

    pub(in crate::features::operations) fn select_container_in_project(
        &mut self,
        target: ContainerTarget,
        project: ComposeProjectTarget,
        tab: Option<HostContainerTab>,
    ) {
        self.select_container_with_origin(target, Some(project), tab);
    }

    fn select_container_with_origin(
        &mut self,
        target: ContainerTarget,
        origin: Option<ComposeProjectTarget>,
        tab: Option<HostContainerTab>,
    ) {
        if self.selected_container.as_ref() != Some(&target) {
            self.stats_raw_expanded = false;
        }
        self.selected_container = Some(target.clone());
        self.selected_project = origin.clone();
        self.container_origin = origin;
        if self.container_origin.is_some() {
            self.project_tab = ComposeProjectTab::Containers;
        }
        if let Some(tab) = tab {
            self.container_tab = tab;
        }
        self.page = ContainerHostPage::Container { target };
    }

    pub(in crate::features::operations) fn return_to_project(
        &mut self,
        project: ComposeProjectTarget,
    ) {
        self.selected_project = Some(project.clone());
        self.container_origin = None;
        self.project_tab = ComposeProjectTab::Containers;
        self.stats_raw_expanded = false;
        self.page = ContainerHostPage::ComposeProject { target: project };
    }

    pub(in crate::features::operations) fn container_origin(
        &self,
    ) -> Option<&ComposeProjectTarget> {
        self.container_origin.as_ref()
    }

    pub(in crate::features::operations) fn set_project_tab(&mut self, next_tab: ComposeProjectTab) {
        self.project_tab = next_tab;
    }

    pub(in crate::features::operations) fn set_container_tab(
        &mut self,
        next_tab: HostContainerTab,
    ) {
        self.container_tab = next_tab;
    }

    pub(in crate::features::operations) fn project_tab(&self) -> ComposeProjectTab {
        self.project_tab
    }

    pub(in crate::features::operations) fn container_tab(&self) -> HostContainerTab {
        self.container_tab
    }

    pub(super) fn stats_raw_expanded(&self) -> bool {
        self.stats_raw_expanded
    }

    pub(super) fn toggle_stats_raw_expanded(&mut self) {
        self.stats_raw_expanded = !self.stats_raw_expanded;
    }
}

pub(super) fn render(
    view: &mut OperationsView,
    context: &ContainerPanelContext,
    theme: ThemeTokens,
    cx: &mut Context<OperationsView>,
) -> AnyElement {
    match context {
        ContainerPanelContext::Unavailable { reason } => render_unavailable(*reason, theme),
        ContainerPanelContext::Host { .. } | ContainerPanelContext::WorkspaceHost { .. } => {
            render_host(view, theme, cx)
        }
        ContainerPanelContext::ContainerInfo {
            target,
            terminal_running,
            ..
        } => info::render_container_info(view, target, *terminal_running, theme, cx),
    }
}

fn render_unavailable(reason: ContainerPanelUnavailableReason, theme: ThemeTokens) -> AnyElement {
    let en = reason.label();
    super::section_page(
        crate::locale::text("Containers"),
        crate::ui_surface::panel_empty_state(
            theme,
            IconName::Container,
            crate::locale::text("Containers unavailable"),
            Some(crate::locale::text(en)),
        ),
        theme,
        true,
        true,
    )
    .into_any_element()
}

fn render_host(
    view: &mut OperationsView,
    theme: ThemeTokens,
    cx: &mut Context<OperationsView>,
) -> AnyElement {
    match view.container_host.page().clone() {
        ContainerHostPage::List => list::render_host_list(view, theme, cx),
        ContainerHostPage::ComposeProject { target } => {
            project::render_host_project(view, target, theme, cx)
        }
        ContainerHostPage::Container { target } => {
            detail::render_host_container(view, target, theme, cx)
        }
    }
}

pub(super) fn segmented_tab_button(
    id: impl Into<ElementId>,
    label: SharedString,
    selected: bool,
    theme: ThemeTokens,
) -> Button {
    let segment_height = theme.metrics.control_height - px(4.);
    Button::new(id)
        .compact()
        .ghost()
        .tab_stop(true)
        .selected(selected)
        .flex_1()
        .min_w_0()
        .h(segment_height)
        .rounded(theme.radius_sm)
        .px_2()
        .when(selected, |button| {
            button
                .bg(theme.surface_selected())
                .text_color(theme.selected_foreground)
        })
        .when(!selected, |button| button.text_color(theme.muted))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(theme.text_xs)
                .font_weight(if selected {
                    gpui_kit::FontWeight::MEDIUM
                } else {
                    gpui_kit::FontWeight::NORMAL
                })
                .child(label),
        )
}

pub(super) fn header_icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
    theme: ThemeTokens,
) -> Button {
    icon_button(id, icon, label)
        .w(theme.metrics.control_height)
        .h(theme.metrics.control_height)
        .rounded(theme.control_radius)
}

pub(super) fn can_run_host_container_action(
    status: ContainerStatus,
    action: ContainerAction,
) -> bool {
    match action {
        ContainerAction::Start => !matches!(
            status,
            ContainerStatus::Running | ContainerStatus::Restarting
        ),
        ContainerAction::Stop => matches!(
            status,
            ContainerStatus::Running | ContainerStatus::Paused | ContainerStatus::Restarting
        ),
        ContainerAction::Restart => {
            matches!(status, ContainerStatus::Running | ContainerStatus::Paused)
        }
        ContainerAction::Remove => !matches!(
            status,
            ContainerStatus::Running | ContainerStatus::Restarting
        ),
    }
}

pub(super) fn container_action_label(action: ContainerAction) -> SharedString {
    match action {
        ContainerAction::Start => crate::locale::text("Start"),
        ContainerAction::Stop => crate::locale::text("Stop"),
        ContainerAction::Restart => crate::locale::text("Restart"),
        ContainerAction::Remove => crate::locale::text("Remove"),
    }
}

pub(super) fn container_status_group_label(status: ContainerStatus) -> SharedString {
    match status {
        ContainerStatus::Running => crate::locale::text("Running"),
        ContainerStatus::Exited => crate::locale::text("Stopped"),
        ContainerStatus::Paused => crate::locale::text("Paused"),
        ContainerStatus::Restarting => crate::locale::text("Restarting"),
        ContainerStatus::Created => crate::locale::text("Created"),
        ContainerStatus::Dead => crate::locale::text("Dead"),
        ContainerStatus::Unknown => crate::locale::text("Unknown"),
    }
}

pub(super) fn container_status_color(
    status: ContainerStatus,
    theme: ThemeTokens,
) -> gpui_kit::Hsla {
    match status {
        ContainerStatus::Running => theme.success,
        ContainerStatus::Dead => theme.error,
        ContainerStatus::Paused | ContainerStatus::Restarting => theme.warning,
        ContainerStatus::Exited | ContainerStatus::Created | ContainerStatus::Unknown => {
            theme.muted
        }
    }
}

pub(super) fn container_group_mode_label(mode: ContainerHostGroupMode) -> SharedString {
    match mode {
        ContainerHostGroupMode::Compose => "Compose".into(),
        ContainerHostGroupMode::Status => crate::locale::text("Status"),
        ContainerHostGroupMode::Flat => crate::locale::text("Flat"),
    }
}

pub(super) fn container_runtime_label(runtime: ContainerRuntime) -> &'static str {
    match runtime {
        ContainerRuntime::Docker => "Docker",
        ContainerRuntime::Podman => "Podman",
    }
}

pub(super) fn alternate_container_runtime(runtime: ContainerRuntime) -> ContainerRuntime {
    match runtime {
        ContainerRuntime::Docker => ContainerRuntime::Podman,
        ContainerRuntime::Podman => ContainerRuntime::Docker,
    }
}

#[allow(
    clippy::too_many_arguments)]
pub(super) fn container_actions_menu(
    container: &ContainerSummary,
    ticket: &ContainerPanelActionTicket,
    busy: bool,
    pending: bool,
    project_origin: Option<&ComposeProjectTarget>,
    in_header: bool,
    theme: ThemeTokens,
    id: String,
    cx: &mut Context<OperationsView>,
) -> impl IntoElement + 'static {
    let entity = cx.entity().clone();
    let show_details = id != "container-inspector-more";
    let target = container.target.clone();
    let debug_selector = format!("rr-container-more-{}", target.container_id);
    let container_name = container.name.clone();
    let container_snapshot = container.clone();
    let status = container.status;
    let menu_ticket = ticket.clone();
    let origin = project_origin.cloned();
    let trigger = if in_header {
        header_icon_button(
            id,
            IconName::Ellipsis,
            crate::locale::text(format!("More actions for {}", container.name)),
            theme,
        )
    } else {
        icon_button(
            id,
            IconName::Ellipsis,
            crate::locale::text(format!("More actions for {}", container.name)),
        )
        .rounded(theme.radius_sm)
    };
    trigger
        .debug_selector(move || debug_selector)
        .loading(pending)
        .dropdown_menu(move |mut menu, _, _| {
            menu = crate::ui_popup::context_menu(menu, Some(CONTAINER_MENU_WIDTH));
            if show_details {
                menu = menu.item(
                    PopupMenuItem::new(crate::locale::text("View details"))
                        .icon(IconName::Info)
                        .on_click({
                            let target = target.clone();
                            let ticket = menu_ticket.clone();
                            let entity = entity.clone();
                            let origin = origin.clone();
                            move |_, _, app| {
                                entity.update(app, |view, cx| {
                                    if view
                                        .container_action_ticket_is_current(&ticket, Some(&target))
                                    {
                                        view.open_host_container_inspector(
                                            target.clone(),
                                            Some(HostContainerTab::Details),
                                            origin.clone(),
                                            cx,
                                        );
                                    }
                                });
                            }
                        }),
                );
            }
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Logs"))
                    .icon(IconName::ScrollText)
                    .disabled(busy)
                    .on_click({
                        let target = target.clone();
                        let ticket = menu_ticket.clone();
                        let entity = entity.clone();
                        move |_, _, app| {
                            entity.update(app, |view, cx| {
                                if !view.container_action_ticket_is_current(&ticket, Some(&target))
                                {
                                    return;
                                }
                                view.container_host.select_container_row(target.clone());
                                view.request_container_logs(target.clone(), &ticket, cx);
                                cx.notify();
                            });
                        }
                    }),
            );
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Open files"))
                    .icon(IconName::FolderOpen)
                    .disabled(busy)
                    .on_click({
                        let target = target.clone();
                        let ticket = menu_ticket.clone();
                        let entity = entity.clone();
                        move |_, _, app| {
                            entity.update(app, |view, cx| {
                                if !view.container_action_ticket_is_current(&ticket, Some(&target))
                                {
                                    return;
                                }
                                view.container_host.select_container_row(target.clone());
                                let path = view.container_default_files_path(&target);
                                view.request_open_container_files(target.clone(), path, cx);
                                cx.notify();
                            });
                        }
                    }),
            );
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Pin"))
                    .icon(IconName::Pin)
                    .disabled(busy)
                    .on_click({
                        let container = container_snapshot.clone();
                        let ticket = menu_ticket.clone();
                        let entity = entity.clone();
                        move |_, _, app| {
                            entity.update(app, |view, cx| {
                                view.request_container_pin(container.clone(), &ticket, cx);
                            });
                        }
                    }),
            );
            menu = menu.item(PopupMenuItem::separator());
            for action in [
                ContainerAction::Start,
                ContainerAction::Stop,
                ContainerAction::Restart,
                ContainerAction::Remove,
            ] {
                let target = target.clone();
                let name = container_name.clone();
                let ticket = menu_ticket.clone();
                let entity = entity.clone();
                let label = container_action_label(action);
                let icon = match action {
                    ContainerAction::Start => IconName::Play,
                    ContainerAction::Stop => IconName::Square,
                    ContainerAction::Restart => IconName::RotateCw,
                    ContainerAction::Remove => IconName::Trash,
                };
                let enabled = can_run_host_container_action(status, action);
                let is_destructive =
                    matches!(action, ContainerAction::Stop | ContainerAction::Remove);
                let on_click =
                    move |_: &ClickEvent, window: &mut Window, app: &mut gpui_kit::App| {
                        entity.update(app, |view, cx| {
                            if !view.container_action_ticket_is_current(&ticket, Some(&target)) {
                                return;
                            }
                            view.container_host.select_container_row(target.clone());
                            match action {
                                ContainerAction::Start => view.request_container_mutation(
                                    ContainerMutationRequest {
                                        target: target.clone(),
                                        action,
                                        force: false,
                                    },
                                    &ticket,
                                    cx,
                                ),
                                ContainerAction::Stop | ContainerAction::Restart => view
                                    .request_container_lifecycle_confirmation(
                                        target.clone(),
                                        name.clone(),
                                        action,
                                        window,
                                        cx,
                                    ),
                                ContainerAction::Remove => view.request_remove_container(
                                    target.clone(),
                                    name.clone(),
                                    window,
                                    cx,
                                ),
                            }
                            cx.notify();
                        });
                    };
                let item = PopupMenuItem::new(label)
                    .icon(icon)
                    .when(is_destructive, |item| item.danger())
                    .disabled(!enabled || busy)
                    .on_click(on_click);
                menu = menu.item(item);
            }
            menu
        })
}

#[allow(
    clippy::too_many_arguments)]
pub(super) fn compose_actions_menu(
    target: &ComposeProjectTarget,
    ticket: &ContainerPanelActionTicket,
    disabled: bool,
    loading: bool,
    in_header: bool,
    theme: ThemeTokens,
    id: String,
    cx: &mut Context<OperationsView>,
) -> impl IntoElement + 'static {
    let entity = cx.entity().clone();
    let show_details = id != "container-project-inspector-more";
    let debug_selector = if id == "container-project-inspector-more" {
        "rr-compose-project-more".to_owned()
    } else {
        format!(
            "rr-compose-project-more-{}",
            list::compose_project_element_key(target)
        )
    };
    let target = target.clone();
    let ticket = ticket.clone();
    let trigger = if in_header {
        header_icon_button(
            id,
            IconName::Ellipsis,
            crate::locale::text(format!(
                "More actions for Compose project {}",
                target.project
            )),
            theme,
        )
    } else {
        icon_button(
            id,
            IconName::Ellipsis,
            crate::locale::text(format!(
                "More actions for Compose project {}",
                target.project
            )),
        )
        .rounded(theme.radius_sm)
    };
    trigger
        .loading(loading)
        .debug_selector(move || debug_selector)
        .dropdown_menu(move |mut menu, _, _| {
            menu = crate::ui_popup::context_menu(menu, Some(CONTAINER_MENU_WIDTH));
            if show_details {
                menu = menu.item(
                    PopupMenuItem::new(crate::locale::text("View details"))
                        .icon(IconName::Info)
                        .on_click({
                            let entity = entity.clone();
                            let target = target.clone();
                            let ticket = ticket.clone();
                            move |_, _, app| {
                                entity.update(app, |view, cx| {
                                    if view.container_action_ticket_is_current(&ticket, None) {
                                        view.leave_container_page_scroll();
                                        view.container_host.select_project(target.clone());
                                        cx.notify();
                                    }
                                });
                            }
                        }),
                );
                menu = menu.item(PopupMenuItem::separator());
            }
            for (action, en, icon) in [
                (ComposeAction::Up, "Start", IconName::Play),
                (ComposeAction::Stop, "Stop", IconName::Square),
                (ComposeAction::Restart, "Restart", IconName::RotateCw),
                (ComposeAction::Down, "Remove", IconName::Trash),
            ] {
                let entity = entity.clone();
                let target = target.clone();
                let ticket = ticket.clone();
                let label = crate::locale::text(en);
                let is_destructive = matches!(action, ComposeAction::Stop | ComposeAction::Down);
                let item = PopupMenuItem::new(label)
                    .icon(icon)
                    .when(is_destructive, |item| item.danger())
                    .disabled(disabled)
                    .on_click(move |_, _, app| {
                        entity.update(app, |view, cx| {
                            view.request_compose_mutation(target.clone(), action, &ticket, cx);
                        });
                    });
                menu = menu.item(item);
            }
            menu
        })
}

pub(super) fn container_cancel_button(
    view: &OperationsView,
    loading: bool,
    in_header: bool,
    theme: ThemeTokens,
    id: String,
    cx: &mut Context<OperationsView>,
) -> Option<AnyElement> {
    let cancellation = view.mutation_cancellation.as_ref().filter(|_| loading)?;
    let button = if in_header {
        header_icon_button(
            id,
            IconName::X,
            crate::locale::text("Cancel container operation"),
            theme,
        )
    } else {
        icon_button(
            id,
            IconName::X,
            crate::locale::text("Cancel container operation"),
        )
        .rounded(theme.radius_sm)
    };
    Some(
        button
            .disabled(cancellation.is_cancelled())
            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| view.cancel_operation_mutation(cx)))
            .into_any_element(),
    )
}

pub(super) fn container_read_error_row(message: &str, theme: ThemeTokens) -> impl IntoElement {
    let display_message = super::add_container_detail_soft_breaks(message);
    div()
        .w_full()
        .min_w_0()
        .p_2()
        .rounded(theme.radius_sm)
        .bg(theme.error.opacity(0.08))
        .text_size(theme.text_xs)
        .text_color(theme.error)
        .child(display_message)
}

pub(super) fn copy_button(
    value: String,
    id: &str,
    accessible_label: SharedString,
) -> impl IntoElement {
    icon_button(id.to_owned(), IconName::Copy, accessible_label.clone())
        .tooltip(accessible_label)
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(value.clone()));
        })
}

#[cfg(test)]
#[path = "../../../../../tests/unit/operations_render_container.rs"]
mod container_render_tests;
