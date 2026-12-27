//! Describes, creates and owns the tools of a window.

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    pin::Pin,
    sync::Arc,
    time::Instant,
};

use gpui_kit::{
    AnyView, App, EntityId, SharedString, Window, assets::IconName,
};
use dustterm_application::{
    AppError, AppResult, preferences::ToolRailToolId,
    sessions::UiSessionBinding,
};
use dustterm_domain::identity::{HostId, TabId};

#[path = "builtin_tools.rs"]
mod builtin_tools;

pub(crate) const BUILTIN_TOOLS: [ToolRailToolId; 7] = [
    ToolRailToolId::Sftp,
    ToolRailToolId::Snippets,
    ToolRailToolId::Tmux,
    ToolRailToolId::Ports,
    ToolRailToolId::System,
    ToolRailToolId::Logs,
    ToolRailToolId::Containers,
];

#[derive(Clone)]
pub struct ToolPresentation {
    label: SharedString,
    description: SharedString,
    icon: IconName,
}

impl ToolPresentation {
    pub fn new(
        label: impl Into<SharedString>,
        description: impl Into<SharedString>,
        icon: IconName,
    ) -> Self {
        Self {
            label: label.into(),
            description: description.into(),
            icon,
        }
    }

    pub fn label(&self) -> SharedString {
        self.label.clone()
    }

    pub fn description(&self) -> SharedString {
        self.description.clone()
    }

    pub fn icon(&self) -> IconName {
        self.icon
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolScope {
    Window,
    Tab,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ToolContext {
    active_tab: Option<TabId>,
    selected_host: Option<HostId>,
    active_terminal: Option<UiSessionBinding>,
}

impl ToolContext {
    pub fn new(active_tab: Option<TabId>, selected_host: Option<HostId>) -> Self {
        Self {
            active_tab,
            selected_host,
            active_terminal: None,
        }
    }

    pub fn active_tab(&self) -> Option<&TabId> {
        self.active_tab.as_ref()
    }

    pub fn selected_host(&self) -> Option<&HostId> {
        self.selected_host.as_ref()
    }

    pub fn with_active_terminal(mut self, binding: Option<UiSessionBinding>) -> Self {
        self.active_terminal = binding;
        self
    }

    pub fn active_terminal(&self) -> Option<&UiSessionBinding> {
        self.active_terminal.as_ref()
    }
}

pub type ToolCloseFuture = Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'static>>;

pub trait ToolFactory: Send + Sync + 'static {
    fn tool_id(&self) -> &str;

    fn presentation(&self) -> ToolPresentation;

    fn scope(&self) -> ToolScope;

    fn is_applicable(&self, _context: &ToolContext) -> bool {
        true
    }

    fn create(
        &self,
        context: &ToolContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AppResult<Box<dyn ToolInstance>>;
}

pub trait ToolInstance {
    fn view(&self) -> AnyView;

    fn context_changed(&mut self, _context: &ToolContext, _cx: &mut App) -> AppResult<()> {
        Ok(())
    }

    fn visibility_changed(
        &mut self,
        _visible: bool,
        _window_active: bool,
        _cx: &mut App,
    ) -> AppResult<()> {
        Ok(())
    }

    fn focus(&mut self, _window: &mut Window, _cx: &mut App) -> AppResult<()> {
        Ok(())
    }

    fn begin_close(&mut self, deadline: Instant, cx: &mut App) -> AppResult<ToolCloseFuture>;
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum InstanceScope {
    Window,
    NoTab,
    Tab(TabId),
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct InstanceKey {
    tool: ToolRailToolId,
    scope: InstanceScope,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolCloseToken {
    key: InstanceKey,
    generation: u64,
    deadline: Instant,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolPhase {
    Open,
    Closing,
    CloseFailed,
    Closed,
}

struct HostedTool {
    instance: Box<dyn ToolInstance>,
    context: ToolContext,
    visibility: Option<(bool, bool)>,
    context_unconfirmed: bool,
    visibility_unconfirmed: bool,
    phase: ToolPhase,
    closing_generation: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ToolProjection {
    pub(crate) context: ToolContext,
    pub(crate) visible: Vec<ToolRailToolId>,
    pub(crate) window_active: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ProjectionTicket {
    generation: u64,
}

#[derive(Default)]
pub struct ToolPanels {
    factories: BTreeMap<ToolRailToolId, Arc<dyn ToolFactory>>,
    instances: BTreeMap<InstanceKey, HostedTool>,
    next_generation: u64,
    projection: Option<ToolProjection>,
    projection_generation: u64,
    attempted_projection_generation: Option<u64>,
    #[cfg_attr(not(test), allow(dead_code))]
    attempted_projection_generations: Vec<u64>,
    #[cfg_attr(not(test), allow(dead_code))]
    unavailable_fallback_renders: usize,
    builtin_views: BTreeMap<ToolRailToolId, Option<EntityId>>,
}

impl ToolPanels {
    pub(crate) fn stage_projection(&mut self, projection: ToolProjection) -> ProjectionTicket {
        if self.projection.as_ref() != Some(&projection) {
            self.projection = Some(projection);
            self.projection_generation = self.projection_generation.wrapping_add(1).max(1);
        }
        ProjectionTicket {
            generation: self.projection_generation,
        }
    }

    pub(crate) fn projection_is_current(&self, ticket: ProjectionTicket) -> bool {
        self.projection.is_some() && self.projection_generation == ticket.generation
    }

    pub(crate) fn projection_lifecycle_needs_attempt(&self, ticket: ProjectionTicket) -> bool {
        self.projection_is_current(ticket)
            && self.attempted_projection_generation != Some(ticket.generation)
    }

    pub(crate) fn mark_projection_lifecycle_attempted(&mut self, ticket: ProjectionTicket) {
        if !self.projection_is_current(ticket) {
            return;
        }
        self.attempted_projection_generation = Some(ticket.generation);
        if cfg!(test) {
            self.attempted_projection_generations
                .push(ticket.generation);
        }
    }

    pub(crate) fn note_unavailable_fallback_render(&mut self) {
        if cfg!(test) {
            self.unavailable_fallback_renders = self.unavailable_fallback_renders.saturating_add(1);
        }
    }

    pub(crate) fn set_builtin_view(
        &mut self,
        tool: ToolRailToolId,
        scope: ToolScope,
        view: Option<AnyView>,
        context: &ToolContext,
    ) -> AppResult<bool> {
        if !BUILTIN_TOOLS.contains(&tool) {
            return Err(AppError::invalid("Not a built-in tool identity"));
        }
        if self.factories.contains_key(&tool) && !self.builtin_views.contains_key(&tool) {
            return Err(AppError::conflict("The tool factory identity is duplicated"));
        }
        let key = InstanceKey {
            tool,
            scope: match scope {
                ToolScope::Window => InstanceScope::Window,
                ToolScope::Tab => context
                    .active_tab()
                    .cloned()
                    .map_or(InstanceScope::NoTab, InstanceScope::Tab),
            },
        };
        let view_id = view.as_ref().map(AnyView::entity_id);
        let replaced = self
            .instances
            .get(&key)
            .is_some_and(|entry| Some(entry.instance.view().entity_id()) != view_id);
        if replaced
            && self
                .instances
                .get(&key)
                .is_some_and(|entry| entry.phase != ToolPhase::Open)
        {
            return Err(AppError::conflict("The tool instance is closing"));
        }
        if self.builtin_views.get(&tool) == Some(&view_id) && !replaced {
            return Ok(false);
        }
        let presentation =
            builtin_presentation(tool).ok_or_else(|| AppError::invalid("The built-in tool has no display declaration"))?;
        self.factories.insert(
            tool,
            Arc::new(builtin_tools::BuiltinToolFactory {
                tool,
                scope,
                presentation,
                view: view.as_ref().map(AnyView::downgrade),
            }),
        );
        self.builtin_views.insert(tool, view_id);
        if replaced {
            self.instances.remove(&key);
        }
        Ok(true)
    }

    pub fn registered_tools(&self) -> Vec<ToolRailToolId> {
        BUILTIN_TOOLS
            .iter()
            .copied()
            .chain(
                self.factories
                    .keys()
                    .filter(|tool| !BUILTIN_TOOLS.contains(tool))
                    .copied(),
            )
            .collect()
    }

    pub fn presentation(&self, tool: ToolRailToolId) -> Option<ToolPresentation> {
        builtin_presentation(tool).or_else(|| {
            self.factories
                .get(&tool)
                .map(|factory| factory.presentation())
        })
    }

    pub fn is_applicable(&self, tool: ToolRailToolId, context: &ToolContext) -> bool {
        if builtin_presentation(tool).is_some() {
            return true;
        }
        self.factories.get(&tool).is_some_and(|factory| {
            (factory.scope() == ToolScope::Window || context.active_tab().is_some())
                && factory.is_applicable(context)
        })
    }

    pub fn ensure(
        &mut self,
        tool: ToolRailToolId,
        context: &ToolContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AppResult<()> {
        let key = self.instance_key(tool, context)?;
        if let Some(entry) = self.instances.get(&key) {
            return if entry.phase == ToolPhase::Open {
                Ok(())
            } else {
                Err(AppError::conflict("The tool instance is closing"))
            };
        }
        let factory = self
            .factories
            .get(&tool)
            .cloned()
            .ok_or_else(|| AppError::not_found("The tool factory does not exist"))?;
        let instance = factory.create(context, window, cx)?;
        self.instances.insert(
            key,
            HostedTool {
                instance,
                context: context.clone(),
                visibility: None,
                context_unconfirmed: false,
                visibility_unconfirmed: false,
                phase: ToolPhase::Open,
                closing_generation: None,
            },
        );
        Ok(())
    }

    pub fn view(&self, tool: ToolRailToolId, context: &ToolContext) -> Option<AnyView> {
        let key = self.instance_key(tool, context).ok()?;
        let entry = self.instances.get(&key)?;
        (entry.phase == ToolPhase::Open && entry.context == *context).then(|| entry.instance.view())
    }

    pub fn view_for_mount(
        &self,
        tool: ToolRailToolId,
        context: &ToolContext,
        window_active: bool,
    ) -> Option<AnyView> {
        let key = self.instance_key(tool, context).ok()?;
        let entry = self.instances.get(&key)?;
        let view = entry.instance.view();
        (entry.phase == ToolPhase::Open
            && entry.context == *context
            && !entry.context_unconfirmed
            && !entry.visibility_unconfirmed
            && entry.visibility == Some((true, window_active))
            && self
                .builtin_views
                .get(&tool)
                .is_none_or(|current| *current == Some(view.entity_id())))
        .then_some(view)
    }

    pub fn visibility_changed(
        &mut self,
        tool: ToolRailToolId,
        context: &ToolContext,
        visible: bool,
        window_active: bool,
        cx: &mut App,
    ) -> AppResult<()> {
        let key = self.instance_key(tool, context)?;
        let entry = self
            .instances
            .get_mut(&key)
            .ok_or_else(|| AppError::not_found("The tool instance does not exist"))?;
        if entry.phase != ToolPhase::Open {
            return Err(AppError::conflict("The tool instance is closing"));
        }
        let desired = Some((visible, window_active));
        if entry.visibility != desired || entry.visibility_unconfirmed {
            entry.visibility_unconfirmed = true;
            entry
                .instance
                .visibility_changed(visible, window_active, cx)?;
            entry.visibility = desired;
            entry.visibility_unconfirmed = false;
        }
        Ok(())
    }

    pub(crate) fn unconfirmed_tools(&self) -> Vec<ToolRailToolId> {
        self.instances
            .iter()
            .filter(|(_, entry)| {
                entry.phase == ToolPhase::Open
                    && (entry.context_unconfirmed || entry.visibility_unconfirmed)
            })
            .map(|(key, _)| key.tool)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn sync_visibility(
        &mut self,
        context: &ToolContext,
        visible_tools: &[ToolRailToolId],
        window_active: bool,
        cx: &mut App,
    ) -> AppResult<()> {
        let active_keys = visible_tools
            .iter()
            .filter_map(|tool| self.instance_key(*tool, context).ok())
            .collect::<Vec<_>>();
        let mut first_error = None;
        for (key, entry) in &mut self.instances {
            if entry.phase != ToolPhase::Open {
                continue;
            }
            let matches_context = match &key.scope {
                InstanceScope::Window => true,
                InstanceScope::NoTab => context.active_tab().is_none(),
                InstanceScope::Tab(tab) => context.active_tab() == Some(tab),
            };
            let prior_context_unconfirmed = entry.context_unconfirmed;
            let prior_visibility_unconfirmed = entry.visibility_unconfirmed;
            let mut context_ready = true;
            if matches_context && (entry.context != *context || prior_context_unconfirmed) {
                entry.context_unconfirmed = true;
                match entry.instance.context_changed(context, cx) {
                    Ok(()) => {
                        entry.context = context.clone();
                        entry.context_unconfirmed = false;
                    }
                    Err(error) => {
                        context_ready = false;
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
            }
            let next = (active_keys.contains(key) && context_ready, window_active);
            if entry.visibility != Some(next) || prior_visibility_unconfirmed {
                entry.visibility_unconfirmed = true;
                match entry.instance.visibility_changed(next.0, next.1, cx) {
                    Ok(()) => {
                        entry.visibility = Some(next);
                        entry.visibility_unconfirmed = false;
                    }
                    Err(error) => {
                        if first_error.is_none() {
                            first_error = Some(error);
                        }
                    }
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub fn tools_for_tab(&self, tab_id: &TabId) -> Vec<ToolRailToolId> {
        self.instances
            .keys()
            .filter_map(|key| {
                matches!(&key.scope, InstanceScope::Tab(tab) if tab == tab_id).then_some(key.tool)
            })
            .collect()
    }

    pub fn phase(&self, tool: ToolRailToolId, context: &ToolContext) -> Option<ToolPhase> {
        let key = self.instance_key_unchecked(tool, context).ok()?;
        self.instances.get(&key).map(|entry| entry.phase)
    }

    pub fn all_instance_contexts(&self) -> Vec<(ToolRailToolId, ToolContext)> {
        self.instances
            .iter()
            .map(|(key, entry)| (key.tool, entry.context.clone()))
            .collect()
    }

    pub fn focus(
        &mut self,
        tool: ToolRailToolId,
        context: &ToolContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AppResult<()> {
        let key = self.instance_key(tool, context)?;
        let entry = self
            .instances
            .get_mut(&key)
            .ok_or_else(|| AppError::not_found("The tool instance does not exist"))?;
        if entry.phase != ToolPhase::Open {
            return Err(AppError::conflict("The tool instance is closing"));
        }
        entry.instance.focus(window, cx)
    }

    pub fn begin_close(
        &mut self,
        tool: ToolRailToolId,
        context: &ToolContext,
        deadline: Instant,
        cx: &mut App,
    ) -> AppResult<(ToolCloseToken, ToolCloseFuture)> {
        let key = self.instance_key_unchecked(tool, context)?;
        let entry = self
            .instances
            .get_mut(&key)
            .ok_or_else(|| AppError::not_found("The tool instance does not exist"))?;
        if matches!(entry.phase, ToolPhase::Closing | ToolPhase::Closed) {
            return Err(AppError::conflict("The tool instance is closing or closed"));
        }
        if deadline <= Instant::now() {
            return Err(AppError::Timeout {
                operation: "Close tool instance",
            });
        }
        let generation = self
            .next_generation
            .checked_add(1)
            .ok_or_else(|| AppError::conflict("The tool close generation is exhausted"))?;
        let future = match entry.instance.begin_close(deadline, cx) {
            Ok(future) => future,
            Err(error) => {
                entry.phase = ToolPhase::CloseFailed;
                return Err(error);
            }
        };
        self.next_generation = generation;
        entry.phase = ToolPhase::Closing;
        entry.closing_generation = Some(generation);
        Ok((
            ToolCloseToken {
                key,
                generation,
                deadline,
            },
            future,
        ))
    }

    pub fn complete_close(
        &mut self,
        token: ToolCloseToken,
        result: AppResult<()>,
    ) -> AppResult<()> {
        let entry = self
            .instances
            .get_mut(&token.key)
            .ok_or_else(|| AppError::not_found("The tool instance does not exist"))?;
        if entry.phase != ToolPhase::Closing || entry.closing_generation != Some(token.generation) {
            return Err(AppError::conflict("The tool close receipt expired"));
        }
        entry.closing_generation = None;
        if result.is_ok() && Instant::now() > token.deadline {
            entry.phase = ToolPhase::CloseFailed;
            return Err(AppError::Timeout {
                operation: "Close tool instance",
            });
        }
        match result {
            Ok(()) => {
                entry.phase = ToolPhase::Closed;
                Ok(())
            }
            Err(error) => {
                entry.phase = ToolPhase::CloseFailed;
                Err(error)
            }
        }
    }

    pub fn finalize_close(&mut self, tool: ToolRailToolId, context: &ToolContext) -> AppResult<()> {
        let key = self.instance_key_unchecked(tool, context)?;
        match self.instances.get(&key).map(|entry| entry.phase) {
            Some(ToolPhase::Closed) => {
                self.instances.remove(&key);
                Ok(())
            }
            Some(_) => Err(AppError::conflict("The tool instance has not finished closing")),
            None => Err(AppError::not_found("The tool instance does not exist")),
        }
    }

    fn instance_key(&self, tool: ToolRailToolId, context: &ToolContext) -> AppResult<InstanceKey> {
        if !self.is_applicable(tool, context) {
            return Err(AppError::invalid("The tool does not apply to the current workspace"));
        }
        self.instance_key_unchecked(tool, context)
    }

    fn instance_key_unchecked(
        &self,
        tool: ToolRailToolId,
        context: &ToolContext,
    ) -> AppResult<InstanceKey> {
        let factory = self
            .factories
            .get(&tool)
            .ok_or_else(|| AppError::not_found("The tool factory does not exist"))?;
        let scope = match factory.scope() {
            ToolScope::Window => InstanceScope::Window,
            ToolScope::Tab => match context.active_tab().cloned() {
                Some(tab) => InstanceScope::Tab(tab),
                None if self.builtin_views.contains_key(&tool) => InstanceScope::NoTab,
                None => return Err(AppError::invalid("A tab tool needs an active tab")),
            },
        };
        Ok(InstanceKey { tool, scope })
    }
}

#[cfg(test)]
#[path = "../../tests/unit/tool_panels_test_support.rs"]
mod test_support;

pub(crate) fn builtin_presentation(tool: ToolRailToolId) -> Option<ToolPresentation> {
    let (label, description, icon) = match tool {
        ToolRailToolId::Sftp => (
            crate::locale::text("Files"),
            crate::locale::text("SSH/SFTP and container file browsing"),
            IconName::FolderOpen,
        ),
        ToolRailToolId::Snippets => (
            crate::locale::text("Command snippets"),
            crate::locale::text("Reusable script index"),
            IconName::FileText,
        ),
        ToolRailToolId::Tmux => (
            crate::locale::text("tmux sessions"),
            crate::locale::text("Session, window, and pane management"),
            IconName::PanelsTopLeft,
        ),
        ToolRailToolId::Ports => (
            crate::locale::text("Port forwards"),
            crate::locale::text("SSH port forwarding"),
            IconName::Network,
        ),
        ToolRailToolId::System => (
            crate::locale::text("Server information"),
            crate::locale::text("CPU, memory, network, and disk status"),
            IconName::Activity,
        ),
        ToolRailToolId::Logs => (
            crate::locale::text("Command history"),
            crate::locale::text("Recent commands from this terminal"),
            IconName::RotateCcwClock,
        ),
        ToolRailToolId::Containers => (
            crate::locale::text("Containers"),
            crate::locale::text("Docker, Podman, and Compose containers on the current SSH host"),
            IconName::Container,
        ),
        ToolRailToolId::Context => return None,
    };
    Some(ToolPresentation::new(label, description, icon))
}
