//! Forms of the server tools; arguments never pass through a shell string.

use gpui_kit::{
    AppContext as _, Context, Entity, SharedString, Subscription, Window,
    component::{
        input::{InputEvent, InputState},
        searchable_list::SearchableListItem,
        select::{SelectEvent, SelectState},
    },
};
use dustterm_application::operations::{ManagedPortForwardSnapshot, PortForwardDefinition};
use dustterm_domain::{
    identity::HostId,
    operations::{
        ForwardEndpoint, ForwardKind, ForwardState, PortForwardConfig, ProxyApplyScope,
        ProxyProtocol, RemoteAccessScope,
    },
};
use std::net::IpAddr;

use super::OperationsView;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ForwardBindScope {
    Loopback,
    AllInterfaces,
    Custom,
}

impl ForwardBindScope {
    pub(super) fn from_host(host: &str) -> Self {
        let host = host.trim();
        if host.eq_ignore_ascii_case("localhost") {
            return Self::Loopback;
        }
        match host.parse::<IpAddr>() {
            Ok(address) if address.is_loopback() => Self::Loopback,
            Ok(address) if address.is_unspecified() => Self::AllInterfaces,
            _ => Self::Custom,
        }
    }

    pub(super) fn resolve_host(self, custom_host: &str) -> String {
        match self {
            Self::Loopback => "127.0.0.1".to_owned(),
            Self::AllInterfaces => "0.0.0.0".to_owned(),
            Self::Custom => {
                let host = custom_host.trim();
                if host.is_empty() {
                    "127.0.0.1".to_owned()
                } else {
                    host.to_owned()
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ForwardFormDrafts {
    local_bind_host: String,
    local_custom_bind_host: String,
    local_bind_scope: ForwardBindScope,
    local_listen_port: String,
    remote_bind_host: String,
    remote_custom_bind_host: String,
    remote_bind_scope: ForwardBindScope,
    remote_listen_port: String,
    host_target_host: String,
    host_target_port: String,
    local_target_host: String,
    local_target_port: String,
    local_socks_port: String,
}

impl ForwardFormDrafts {
    fn main_defaults() -> Self {
        Self {
            local_bind_host: "127.0.0.1".to_owned(),
            local_custom_bind_host: "127.0.0.1".to_owned(),
            local_bind_scope: ForwardBindScope::Loopback,
            local_listen_port: "15432".to_owned(),
            remote_bind_host: "127.0.0.1".to_owned(),
            remote_custom_bind_host: "127.0.0.1".to_owned(),
            remote_bind_scope: ForwardBindScope::Loopback,
            remote_listen_port: "18080".to_owned(),
            host_target_host: "127.0.0.1".to_owned(),
            host_target_port: "5432".to_owned(),
            local_target_host: "127.0.0.1".to_owned(),
            local_target_port: "3000".to_owned(),
            local_socks_port: "1080".to_owned(),
        }
    }
}

#[derive(Clone)]
pub(super) struct ForwardBindScopeOption {
    scope: ForwardBindScope,
    label: SharedString,
}

impl SearchableListItem for ForwardBindScopeOption {
    type Value = ForwardBindScope;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.scope
    }
}

fn forward_bind_scope_options() -> Vec<ForwardBindScopeOption> {
    [
        (
            ForwardBindScope::Loopback,
            crate::locale::text("Local only (127.0.0.1)"),
        ),
        (
            ForwardBindScope::AllInterfaces,
            crate::locale::text("All interfaces (0.0.0.0)"),
        ),
        (
            ForwardBindScope::Custom,
            crate::locale::text("Custom address"),
        ),
    ]
    .into_iter()
    .map(|(scope, label)| ForwardBindScopeOption { scope, label })
    .collect()
}

pub(super) struct OperationsInputs {
    pub(super) container_search: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
    pub(super) tmux_name: Entity<InputState>,
    pub(super) tmux_working_directory: Entity<InputState>,
    pub(super) tmux_rename: Entity<InputState>,
    pub(super) forward_name: Entity<InputState>,
    pub(super) forward_bind_scope: Entity<SelectState<Vec<ForwardBindScopeOption>>>,
    pub(super) forward_bind_host: Entity<InputState>,
    pub(super) forward_bind_port: Entity<InputState>,
    pub(super) forward_destination_host: Entity<InputState>,
    pub(super) forward_destination_port: Entity<InputState>,
    forward_drafts: ForwardFormDrafts,
    pub(super) forward_form_open: bool,
}

impl OperationsInputs {
    pub(super) fn reset_forward_drafts(&mut self) {
        self.forward_drafts = ForwardFormDrafts::main_defaults();
    }

    pub(super) fn window_transfer_blocked(&self, _cx: &gpui_kit::App) -> bool {
        self.forward_form_open
    }

    pub(super) fn refresh_locale(&self, window: &mut Window, cx: &mut Context<OperationsView>) {
        let bind_scope = self
            .forward_bind_scope
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(ForwardBindScope::Loopback);
        self.forward_bind_scope.update(cx, |select, cx| {
            select.set_items(forward_bind_scope_options(), window, cx);
            select.set_selected_value(&bind_scope, window, cx);
        });
        self.container_search.update(cx, |state, cx| {
            state.set_placeholder(
                crate::locale::text("Search name, image, or Compose project"),
                window,
                cx,
            );
        });
        self.tmux_name.update(cx, |state, cx| {
            state.set_placeholder(crate::locale::text("tmux session name"), window, cx);
        });
        self.tmux_working_directory.update(cx, |state, cx| {
            state.set_placeholder(
                crate::locale::text("Working directory (optional)"),
                window,
                cx,
            );
        });
        self.tmux_rename.update(cx, |state, cx| {
            state.set_placeholder(crate::locale::text("New session name"), window, cx);
        });
        self.forward_name.update(cx, |state, cx| {
            state.set_placeholder(crate::locale::text("e.g. PostgreSQL tunnel"), window, cx);
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OperationsFormError {
    EmptyProgram,
    InvalidProgram,
    InvalidArgument,
    MissingSshHost,
    InvalidForwardName,
    InvalidBindEndpoint,
    InvalidDestinationEndpoint,
    MissingDestination,
}

impl OperationsFormError {
    pub(super) fn message(self) -> String {
        let en = match self {
            Self::EmptyProgram => "Enter a program inside the container.",
            Self::InvalidProgram => "The program cannot contain whitespace or control characters.",
            Self::InvalidArgument => "Arguments cannot contain control characters.",
            Self::MissingSshHost => "Select an explicit SSH host before creating a forward.",
            Self::InvalidForwardName => "Enter a forward name without control characters.",
            Self::InvalidBindEndpoint => {
                "The listen address or port is invalid; port must be between 1 and 65535."
            }
            Self::InvalidDestinationEndpoint => {
                "The destination address or port is invalid; port must be between 1 and 65535."
            }
            Self::MissingDestination => "This forward type requires a destination endpoint.",
        };
        crate::locale::text(en).to_string()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ForwardFormTransition {
    Add,
    Cancel,
    CreateSucceeded,
    CreateFailed,
}

pub(super) fn next_forward_form_open(
    currently_open: bool,
    transition: ForwardFormTransition,
) -> bool {
    match transition {
        ForwardFormTransition::Add => true,
        ForwardFormTransition::Cancel | ForwardFormTransition::CreateSucceeded => false,
        ForwardFormTransition::CreateFailed => currently_open,
    }
}

impl OperationsView {
    pub(super) fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inputs.is_some() {
            return;
        }
        let container_search = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text(
                "Search projects, services, images, ports, or IDs",
            ))
        });
        let search_subscription = cx.subscribe(&container_search, |view, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                view.container_search = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        let forward_bind_host = cx.new(|cx| InputState::new(window, cx));
        let bind_host_change_subscription =
            cx.subscribe(&forward_bind_host, |view, input, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let custom_scope = view.inputs.as_ref().is_some_and(|inputs| {
                        inputs
                            .forward_bind_scope
                            .read(cx)
                            .selected_value()
                            .is_some_and(|scope| *scope == ForwardBindScope::Custom)
                    });
                    if custom_scope {
                        let host = input.read(cx).value().to_string();
                        if let Some(inputs) = view.inputs.as_mut() {
                            match view.forward_kind {
                                ForwardKind::Local | ForwardKind::Dynamic => {
                                    inputs.forward_drafts.local_custom_bind_host = host;
                                }
                                ForwardKind::Remote | ForwardKind::RemoteDynamic => {
                                    inputs.forward_drafts.remote_custom_bind_host = host;
                                }
                            }
                        }
                    }
                    cx.notify();
                }
            });
        let forward_bind_scope = cx.new(|cx| {
            SelectState::new(
                forward_bind_scope_options(),
                Some(gpui_kit::component::IndexPath::new(0)),
                window,
                cx,
            )
        });
        let bind_scope_subscription = cx.subscribe_in(
            &forward_bind_scope,
            window,
            |view, _, event: &SelectEvent<Vec<ForwardBindScopeOption>>, window, cx| {
                let SelectEvent::Confirm(Some(scope)) = event else {
                    return;
                };
                let Some(inputs) = view.inputs.as_ref() else {
                    return;
                };
                let current_host = inputs
                    .forward_bind_host
                    .update(cx, |state, _| state.value().to_string());
                let next_host = if *scope == ForwardBindScope::Custom {
                    match view.forward_kind {
                        ForwardKind::Local | ForwardKind::Dynamic => {
                            inputs.forward_drafts.local_custom_bind_host.clone()
                        }
                        ForwardKind::Remote | ForwardKind::RemoteDynamic => {
                            inputs.forward_drafts.remote_custom_bind_host.clone()
                        }
                    }
                } else {
                    scope.resolve_host(&current_host)
                };
                inputs
                    .forward_bind_host
                    .update(cx, |state, cx| state.set_value(next_host, window, cx));
                cx.notify();
            },
        );
        let mut inputs = OperationsInputs {
            container_search,
            _subscriptions: vec![
                search_subscription,
                bind_scope_subscription,
                bind_host_change_subscription,
            ],
            tmux_name: cx.new(|cx| {
                InputState::new(window, cx).placeholder(crate::locale::text("tmux session name"))
            }),
            tmux_working_directory: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(crate::locale::text("Working directory (optional)"))
            }),
            tmux_rename: cx.new(|cx| {
                InputState::new(window, cx).placeholder(crate::locale::text("New session name"))
            }),
            forward_name: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(crate::locale::text("e.g. PostgreSQL tunnel"))
            }),
            forward_bind_scope,
            forward_bind_host,
            forward_bind_port: cx.new(|cx| InputState::new(window, cx)),
            forward_destination_host: cx.new(|cx| InputState::new(window, cx)),
            forward_destination_port: cx.new(|cx| InputState::new(window, cx)),
            forward_drafts: ForwardFormDrafts::main_defaults(),
            forward_form_open: false,
        };
        for input in [inputs.tmux_name.clone(), inputs.tmux_rename.clone()] {
            inputs
                ._subscriptions
                .push(cx.subscribe(&input, |_, _, event, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                }));
        }
        for input in [
            inputs.tmux_name.clone(),
            inputs.tmux_working_directory.clone(),
            inputs.tmux_rename.clone(),
            inputs.forward_name.clone(),
            inputs.forward_bind_host.clone(),
            inputs.forward_bind_port.clone(),
            inputs.forward_destination_host.clone(),
            inputs.forward_destination_port.clone(),
        ] {
            inputs
                ._subscriptions
                .push(cx.subscribe(&input, |view, _, event, cx| {
                    if !matches!(
                        event,
                        InputEvent::PressEnter {
                            secondary: false,
                            shift: false
                        }
                    ) {
                        return;
                    }
                    if view.tmux_dialog_context.is_some()
                        || view
                            .inputs
                            .as_ref()
                            .is_some_and(|inputs| inputs.forward_form_open)
                    {
                        view.confirm_root_confirmation(cx);
                    }
                }));
        }
        self.inputs = Some(inputs);
    }

    pub(super) fn prepare_tmux_rename(
        &mut self,
        session_id: String,
        session_name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ensure_inputs(window, cx);
        if let Some(inputs) = &self.inputs {
            inputs.tmux_rename.update(cx, |state, cx| {
                state.set_value(session_name, window, cx);
            });
        }
        self.tmux_rename_target = Some(session_id);
        cx.notify();
    }

    pub(crate) fn prepare_forward_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.forward_save_pending.is_some() {
            return;
        }
        let Some(add_host_expected) = super::resolve_forward_add_host(
            self.tool_rail_target.as_ref(),
            self.host_target.as_ref(),
        ) else {
            return;
        };
        self.ensure_inputs(window, cx);
        if let Some(inputs) = self.inputs.as_ref() {
            inputs
                .forward_name
                .update(cx, |state, cx| state.set_value(String::new(), window, cx));
            if let Some(inputs) = self.inputs.as_mut() {
                inputs.forward_drafts = ForwardFormDrafts::main_defaults();
                inputs.forward_form_open =
                    next_forward_form_open(inputs.forward_form_open, ForwardFormTransition::Add);
            }
        }
        self.forward_kind = ForwardKind::Local;
        self.restore_forward_form_draft(ForwardKind::Local, window, cx);
        self.forward_edit_expected = None;
        self.forward_edit_was_active = false;
        self.forward_edit_transient_id = None;
        self.forward_add_host_expected = Some(add_host_expected);
        self.forward_form_error = None;
        self.forward_save_pending = None;
        self.compose_pending_down = None;
        self.compose_pending_context = None;
        self.confirmed_compose_down = None;
        self.forward_pending_delete = None;
        self.status = None;
        self.status_is_success = false;
        cx.emit(super::OperationsEvent::RootConfirmationChanged);
        cx.notify();
    }

    pub(super) fn prepare_forward_edit(
        &mut self,
        forward: ManagedPortForwardSnapshot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.forward_save_pending.is_some() {
            return;
        }
        self.ensure_inputs(window, cx);
        if let Some(inputs) = self.inputs.as_mut() {
            inputs.reset_forward_drafts();
        }
        if let Some(inputs) = self.inputs.as_ref() {
            let config = &forward.forward.config;
            inputs.forward_name.update(cx, |state, cx| {
                state.set_value(config.name.clone(), window, cx)
            });
            inputs.forward_bind_host.update(cx, |state, cx| {
                state.set_value(config.bind.host.clone(), window, cx)
            });
            inputs.forward_bind_scope.update(cx, |select, cx| {
                select.set_selected_value(
                    &ForwardBindScope::from_host(&config.bind.host),
                    window,
                    cx,
                );
            });
            inputs.forward_bind_port.update(cx, |state, cx| {
                state.set_value(config.bind.port.get().to_string(), window, cx)
            });
            let (destination_host, destination_port) = config.destination.as_ref().map_or_else(
                || (String::new(), String::new()),
                |destination| (destination.host.clone(), destination.port.get().to_string()),
            );
            inputs.forward_destination_host.update(cx, |state, cx| {
                state.set_value(destination_host, window, cx)
            });
            inputs.forward_destination_port.update(cx, |state, cx| {
                state.set_value(destination_port, window, cx)
            });
            if let Some(inputs) = self.inputs.as_mut() {
                inputs.forward_form_open = true;
            }
            self.forward_kind = config.kind;
            self.forward_edit_was_active = matches!(
                forward.forward.state,
                ForwardState::Active | ForwardState::Starting
            );
            self.forward_edit_transient_id =
                (!forward.persistent).then(|| forward.forward.id.clone());
            self.forward_edit_expected = Some(PortForwardDefinition {
                id: forward.forward.id.clone(),
                config: config.clone(),
            });
            self.forward_add_host_expected = None;
            self.forward_form_error = None;
            self.forward_save_pending = None;
            self.compose_pending_down = None;
            self.compose_pending_context = None;
            self.confirmed_compose_down = None;
            self.forward_pending_delete = None;
            self.status = None;
            self.status_is_success = false;
            cx.emit(super::OperationsEvent::RootConfirmationChanged);
            cx.notify();
        }
        self.capture_forward_form_draft(forward.forward.config.kind, cx);
    }

    pub(super) fn input_value(&self, input: &Entity<InputState>, cx: &mut Context<Self>) -> String {
        let value = input.update(cx, |state, _| state.value().to_string());
        let Some(inputs) = self.inputs.as_ref().filter(|inputs| {
            inputs.forward_bind_host.entity_id() == input.entity_id()
                || inputs.forward_name.entity_id() == input.entity_id()
        }) else {
            return value;
        };
        if inputs.forward_name.entity_id() == input.entity_id() {
            if value.trim().is_empty() {
                let Some(host_id) = self.forward_form_host_id() else {
                    return value;
                };
                let host_name = self.host_display_label(&host_id);
                return default_forward_name(&host_name, self.forward_kind);
            }
            return value;
        }
        let scope = inputs
            .forward_bind_scope
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or_else(|| ForwardBindScope::from_host(&value));
        scope.resolve_host(&value)
    }

    pub(super) fn switch_forward_kind(
        &mut self,
        next_kind: ForwardKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.forward_kind == next_kind {
            return;
        }
        self.capture_forward_form_draft(self.forward_kind, cx);
        self.forward_kind = next_kind;
        self.restore_forward_form_draft(next_kind, window, cx);
        cx.notify();
    }

    fn capture_forward_form_draft(&mut self, kind: ForwardKind, cx: &mut Context<Self>) {
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let bind_host = inputs
            .forward_bind_host
            .update(cx, |state, _| state.value().to_string());
        let bind_port = inputs
            .forward_bind_port
            .update(cx, |state, _| state.value().to_string());
        let bind_scope = inputs
            .forward_bind_scope
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(ForwardBindScope::from_host(&bind_host));
        let destination_host = inputs
            .forward_destination_host
            .update(cx, |state, _| state.value().to_string());
        let destination_port = inputs
            .forward_destination_port
            .update(cx, |state, _| state.value().to_string());
        let Some(inputs) = self.inputs.as_mut() else {
            return;
        };
        let drafts = &mut inputs.forward_drafts;

        match kind {
            ForwardKind::Local => {
                drafts.local_bind_host = bind_host;
                if bind_scope == ForwardBindScope::Custom {
                    drafts.local_custom_bind_host = drafts.local_bind_host.clone();
                }
                drafts.local_bind_scope = bind_scope;
                drafts.local_listen_port = bind_port;
                drafts.host_target_host = destination_host;
                drafts.host_target_port = destination_port;
            }
            ForwardKind::Remote => {
                drafts.remote_bind_host = bind_host;
                if bind_scope == ForwardBindScope::Custom {
                    drafts.remote_custom_bind_host = drafts.remote_bind_host.clone();
                }
                drafts.remote_bind_scope = bind_scope;
                drafts.remote_listen_port = bind_port;
                drafts.local_target_host = destination_host;
                drafts.local_target_port = destination_port;
            }
            ForwardKind::Dynamic => {
                drafts.local_bind_host = bind_host;
                if bind_scope == ForwardBindScope::Custom {
                    drafts.local_custom_bind_host = drafts.local_bind_host.clone();
                }
                drafts.local_bind_scope = bind_scope;
                drafts.local_socks_port = bind_port;
            }
            ForwardKind::RemoteDynamic => {
                drafts.remote_bind_host = bind_host;
                if bind_scope == ForwardBindScope::Custom {
                    drafts.remote_custom_bind_host = drafts.remote_bind_host.clone();
                }
                drafts.remote_bind_scope = bind_scope;
                drafts.remote_listen_port = bind_port;
            }
        }
    }

    fn restore_forward_form_draft(
        &mut self,
        kind: ForwardKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let drafts = inputs.forward_drafts.clone();
        let (bind_host, bind_scope, bind_port, destination_host, destination_port) = match kind {
            ForwardKind::Local => (
                drafts.local_bind_host,
                drafts.local_bind_scope,
                drafts.local_listen_port,
                drafts.host_target_host,
                drafts.host_target_port,
            ),
            ForwardKind::Remote => (
                drafts.remote_bind_host,
                drafts.remote_bind_scope,
                drafts.remote_listen_port,
                drafts.local_target_host,
                drafts.local_target_port,
            ),
            ForwardKind::Dynamic => (
                drafts.local_bind_host,
                drafts.local_bind_scope,
                drafts.local_socks_port,
                String::new(),
                String::new(),
            ),
            ForwardKind::RemoteDynamic => (
                drafts.remote_bind_host,
                drafts.remote_bind_scope,
                drafts.remote_listen_port,
                String::new(),
                String::new(),
            ),
        };
        inputs
            .forward_bind_host
            .update(cx, |state, cx| state.set_value(bind_host, window, cx));
        inputs
            .forward_bind_port
            .update(cx, |state, cx| state.set_value(bind_port, window, cx));
        inputs.forward_bind_scope.update(cx, |select, cx| {
            select.set_selected_value(&bind_scope, window, cx)
        });
        inputs.forward_destination_host.update(cx, |state, cx| {
            state.set_value(destination_host, window, cx)
        });
        inputs.forward_destination_port.update(cx, |state, cx| {
            state.set_value(destination_port, window, cx)
        });
    }
}

pub(super) fn default_forward_name(host_name: &str, kind: ForwardKind) -> String {
    let flag = match kind {
        ForwardKind::Local => "-L",
        ForwardKind::Remote | ForwardKind::RemoteDynamic => "-R",
        ForwardKind::Dynamic => "-D",
    };
    format!("{} {flag}", host_name.trim())
}

pub(super) fn container_command(
    program: &str,
    arguments: Vec<String>,
) -> Result<Vec<String>, OperationsFormError> {
    let program = program.trim();
    if program.is_empty() {
        return Err(OperationsFormError::EmptyProgram);
    }
    if program.chars().any(char::is_whitespace) || program.chars().any(char::is_control) {
        return Err(OperationsFormError::InvalidProgram);
    }
    if arguments
        .iter()
        .any(|argument| argument.chars().any(char::is_control))
    {
        return Err(OperationsFormError::InvalidArgument);
    }
    let mut command = Vec::with_capacity(arguments.len() + 1);
    command.push(program.to_owned());
    command.extend(arguments);
    Ok(command)
}

pub(super) fn forward_config(
    host_id: Option<HostId>,
    name: &str,
    kind: ForwardKind,
    bind_host: &str,
    bind_port: &str,
    destination_host: &str,
    destination_port: &str,
) -> Result<PortForwardConfig, OperationsFormError> {
    let host_id = host_id.ok_or(OperationsFormError::MissingSshHost)?;
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(OperationsFormError::InvalidForwardName);
    }
    let bind = endpoint(
        bind_host,
        bind_port,
        OperationsFormError::InvalidBindEndpoint,
    )?;
    let dynamic = matches!(kind, ForwardKind::Dynamic | ForwardKind::RemoteDynamic);
    let destination = if dynamic {
        None
    } else if destination_host.trim().is_empty() && destination_port.trim().is_empty() {
        return Err(OperationsFormError::MissingDestination);
    } else {
        Some(endpoint(
            destination_host,
            destination_port,
            OperationsFormError::InvalidDestinationEndpoint,
        )?)
    };
    let remote_access_scope = remote_access_scope(kind, bind_host);
    Ok(PortForwardConfig {
        host_id,
        name: name.to_owned(),
        kind,
        bind,
        destination,
        proxy_protocol: dynamic.then_some(ProxyProtocol::Socks5),
        remote_access_scope,
        proxy_apply_scope: ProxyApplyScope::None,
    })
}

fn remote_access_scope(kind: ForwardKind, bind_host: &str) -> Option<RemoteAccessScope> {
    if !matches!(kind, ForwardKind::Remote | ForwardKind::RemoteDynamic) {
        return None;
    }
    if bind_host.trim().eq_ignore_ascii_case("localhost") {
        return Some(RemoteAccessScope::Loopback);
    }
    let Ok(address) = bind_host.trim().parse::<IpAddr>() else {
        return Some(RemoteAccessScope::Custom);
    };
    Some(match address {
        IpAddr::V4(address) if address.is_loopback() => RemoteAccessScope::Loopback,
        IpAddr::V6(address) if address.is_loopback() => RemoteAccessScope::Loopback,
        IpAddr::V4(address) if address.is_unspecified() => RemoteAccessScope::AllInterfaces,
        IpAddr::V6(address) if address.is_unspecified() => RemoteAccessScope::AllInterfaces,
        IpAddr::V4(address) if address.is_private() => RemoteAccessScope::PrivateNetwork,
        IpAddr::V6(address) if address.segments()[0] & 0xfe00 == 0xfc00 => {
            RemoteAccessScope::PrivateNetwork
        }
        _ => RemoteAccessScope::Custom,
    })
}

fn endpoint(
    host: &str,
    port: &str,
    error_kind: OperationsFormError,
) -> Result<ForwardEndpoint, OperationsFormError> {
    let port = port.trim().parse::<u16>().map_err(|_| error_kind)?;
    ForwardEndpoint::new(host, port).map_err(|_| error_kind)
}

#[cfg(test)]
#[path = "../../../tests/unit/operations_forms.rs"]
mod tests;
