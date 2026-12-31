//! Input state of the host editor; it only produces drafts for the use cases.

use std::{collections::HashSet, path::PathBuf};

use gpui_kit::{
    AppContext as _, Context, Entity, EntityId, Focusable as _, ScrollAnchor, ScrollHandle,
    SharedString, Subscription, Window,
    component::{
        input::{InputEvent, InputState, TextareaState},
        searchable_list::SearchableListItem,
        select::{SelectEvent, SelectState},
    },
};
use dustterm_application::{
    AppError,
    connections::{
        management::{
            EditableHostCredentials, HostAuthenticationMode, HostCredentialChange,
            HostCredentialSlot, HostDraft, HostGroup, HostSftpOptions, HostTerminalOptions,
            ManagedHost,
        },
        reachability::AliveCheck,
        serial_port_hosts::serial_port_name,
    },
};
use dustterm_domain::{
    connections::{
        HostEndpoint, RemoteProtocol,
        SshAuthentication, SshHostKeyPolicy,
    },
    sessions::{
        SerialDataBits, SerialFlowControl, SerialParity, SerialSessionTarget, SerialStopBits,
    },
};
use zeroize::Zeroizing;

use super::host_icon_select::{HostIconSelect, HostIconSelectEvent, icon_select};
use super::{
    editor_text::{ListSeparator, format_list, parse_list},
    panel::ConnectionsPanel,
};

pub(super) struct HostEditor {
    pub(super) original: Option<ManagedHost>,
    pub(super) protocol: RemoteProtocol,
    pub(super) section: HostEditorSection,
    pub(super) validation_issue: Option<HostEditorValidationIssue>,
    pub(super) scroll_handle: ScrollHandle,
    pub(super) validation_anchor: ScrollAnchor,
    pub(super) authentication_mode: HostAuthenticationMode,
    pub(super) private_key_input_mode: PrivateKeyInputMode,
    pub(super) selected_group: Option<String>,
    pub(super) icon: Option<String>,
    pub(super) icon_select: Entity<HostIconSelect>,
    pub(super) alive_check: Option<AliveCheck>,
    pub(super) plain_shell: bool,
    pub(super) forward_agent: bool,
    pub(super) host_key_policy: SshHostKeyPolicy,
    pub(super) sftp_enabled: bool,
    pub(super) preserve_mtime: bool,
    pub(super) follow_source_symlinks: bool,
    pub(super) serial_data_bits: SerialDataBits,
    pub(super) serial_stop_bits: SerialStopBits,
    pub(super) serial_parity: SerialParity,
    pub(super) serial_flow_control: SerialFlowControl,
    pub(super) inputs: HostEditorInputs,
    pub(super) private_key_file_source: bool,
    loaded_target_password: Option<Zeroizing<String>>,
    loaded_target_private_key: Option<Zeroizing<String>>,
    loaded_target_passphrase: Option<Zeroizing<String>>,
    touched_secret_inputs: HashSet<EntityId>,
    pub(super) group_select: Entity<SelectState<Vec<HostGroupOption>>>,
    pub(super) serial_data_bits_select:
        Entity<SelectState<Vec<SerialSelectOption<SerialDataBits>>>>,
    pub(super) serial_stop_bits_select:
        Entity<SelectState<Vec<SerialSelectOption<SerialStopBits>>>>,
    pub(super) serial_parity_select: Entity<SelectState<Vec<SerialSelectOption<SerialParity>>>>,
    pub(super) serial_flow_select: Entity<SelectState<Vec<SerialSelectOption<SerialFlowControl>>>>,
    baseline: HostEditorBaseline,
    protocol_drafts: Vec<(RemoteProtocol, HostProtocolDraft)>,
    _probe_subscriptions: Vec<Subscription>,
    _group_select_subscription: Subscription,
    _icon_select_subscription: Subscription,
    _serial_select_subscriptions: Vec<Subscription>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PrivateKeyInputMode {
    File,
    Paste,
}

#[derive(Clone)]
pub(super) struct HostGroupOption {
    id: Option<String>,
    name: SharedString,
}

impl SearchableListItem for HostGroupOption {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        self.name.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.id
    }
}

pub(super) fn group_select_options(groups: &[HostGroup]) -> Vec<HostGroupOption> {
    let mut options = Vec::with_capacity(groups.len() + 1);
    options.push(HostGroupOption {
        id: None,
        name: crate::locale::text("Ungrouped"),
    });
    options.extend(groups.iter().map(|group| HostGroupOption {
        id: Some(group.id.clone()),
        name: SharedString::from(group.name.clone()),
    }));
    options
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HostEditorSection {
    Properties,
    Authentication,
    Terminal,
    Network,
    Transfer,
}

impl HostEditorSection {
    pub(super) fn for_protocol(protocol: RemoteProtocol) -> &'static [Self] {
        match protocol {
            RemoteProtocol::Ssh => &[
                Self::Properties,
                Self::Network,
                Self::Terminal,
                Self::Transfer,
            ],
            RemoteProtocol::Sftp => &[
                Self::Properties,
                Self::Network,
                Self::Transfer,
            ],
            RemoteProtocol::Serial => &[Self::Properties, Self::Terminal],
            RemoteProtocol::Telnet => &[Self::Properties],
        }
    }

    pub(super) fn normalize(protocol: RemoteProtocol, section: Self) -> Self {
        if Self::for_protocol(protocol).contains(&section) {
            section
        } else {
            Self::Properties
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum HostEditorField {
    Name,
    Group,
    Host,
    Port,
    Username,
    Authentication,
    PrivateKey,
    Note,
    SerialBaud,
    Network,
    Terminal,
    Transfer,
    SftpRemoteDirectory,
    Tags,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct HostEditorValidationIssue {
    pub(super) field: HostEditorField,
    pub(super) section: HostEditorSection,
    pub(super) message: String,
}

impl HostEditorValidationIssue {
    pub(super) fn from_error(error: &AppError, message: String) -> Option<Self> {
        let (field, section) = match error.public_message() {
            "The host name must be 1 to 128 visible characters" => {
                (HostEditorField::Name, HostEditorSection::Properties)
            }
            "The selected host group no longer exists; refresh and select again" => {
                (HostEditorField::Group, HostEditorSection::Properties)
            }
            "The host address is required, and network protocols need a non-zero port" => {
                (HostEditorField::Host, HostEditorSection::Properties)
            }
            "The serial endpoint must come from the device path and contain no network port or username"
            | "The serial device path must be valid UTF-8" => {
                (HostEditorField::Host, HostEditorSection::Properties)
            }
            "The connection port must be 1 to 65535" => {
                (HostEditorField::Port, HostEditorSection::Properties)
            }
            "This protocol needs a valid username" => {
                (HostEditorField::Username, HostEditorSection::Properties)
            }
            "Host tags cannot contain control characters"
            | "Serial parameters belong in the serial settings, not in the host tags"
            | "Invalid tag format; put a tag that contains a comma in double quotes and double any inner quotes" => {
                (HostEditorField::Tags, HostEditorSection::Properties)
            }
            "The baud rate must be 300 to 4000000"
            | "A serial connection needs complete serial parameters"
            | "The serial baud rate must be greater than zero" => {
                (HostEditorField::SerialBaud, HostEditorSection::Properties)
            }
            "SSH timeout must be 1 to 600 seconds"
            | "SSH keepalive must be 0 to 600 seconds"
            | "SSH timeout and keepalive must be between 1 and 600 seconds" => {
                (HostEditorField::Network, HostEditorSection::Network)
            }
            "The SSH terminal type or default directory is invalid" => {
                (HostEditorField::Terminal, HostEditorSection::Terminal)
            }
            "SFTP host concurrency must be 1 to 8" | "The SFTP start directory or host concurrency is invalid" => {
                (HostEditorField::Transfer, HostEditorSection::Transfer)
            }
            "The SFTP start directory is invalid" => (
                HostEditorField::SftpRemoteDirectory,
                HostEditorSection::Transfer,
            ),
            "Password authentication needs a new password or the saved vault credential."
            | "Private key authentication needs a key path or an existing private key credential."
            | "The host authentication mode does not match the credential fields"
            | "This protocol does not accept saved connection credentials"
            | "The private key path cannot contain control characters" => (
                HostEditorField::Authentication,
                HostEditorSection::Properties,
            ),
            "Enter either the private key text or a private key file path, not both"
            | "Choose a private key file or switch to pasted content"
            | "Paste the private key or switch to a file" => {
                (HostEditorField::PrivateKey, HostEditorSection::Properties)
            }
            "Host notes cannot exceed 4096 characters or contain unsupported control characters" => {
                (HostEditorField::Note, HostEditorSection::Properties)
            }
            _ => return None,
        };
        Some(Self {
            field,
            section,
            message,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HostEditorBaseline {
    common: HostEditorCommonBaseline,
    protocol: HostProtocolBaseline,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HostEditorCommonBaseline {
    name: String,
    tags: String,
    selected_group: Option<String>,
    icon: Option<String>,
    alive_check: Option<AliveCheck>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HostProtocolBaseline {
    protocol: RemoteProtocol,
    authentication_mode: HostAuthenticationMode,
    private_key_file_source: bool,
    plain_shell: bool,
    forward_agent: bool,
    host_key_policy: SshHostKeyPolicy,
    sftp_enabled: bool,
    preserve_mtime: bool,
    follow_source_symlinks: bool,
    serial_data_bits: SerialDataBits,
    serial_stop_bits: SerialStopBits,
    serial_parity: SerialParity,
    serial_flow_control: SerialFlowControl,
    inputs: Vec<String>,
    note: String,
}

fn has_unsaved_protocol_draft(
    current_protocol_dirty: bool,
    mut cached_protocol_dirty: impl Iterator<Item = bool>,
) -> bool {
    current_protocol_dirty || cached_protocol_dirty.any(|dirty| dirty)
}

pub(super) fn private_key_file_source_selected(path: &str, has_saved_private_key: bool) -> bool {
    !path.trim().is_empty() && has_saved_private_key
}

fn should_clear_saved_private_key_for_file_source(
    file_source_selected: bool,
    path: &str,
    has_saved_private_key: bool,
) -> bool {
    file_source_selected && !path.trim().is_empty() && has_saved_private_key
}

#[derive(Clone)]
pub(super) struct HostEditorInputs {
    pub(super) name: Entity<InputState>,
    pub(super) host: Entity<InputState>,
    pub(super) port: Entity<InputState>,
    pub(super) username: Entity<InputState>,
    pub(super) tags: Entity<InputState>,
    pub(super) secret: Entity<InputState>,
    pub(super) key_path: Entity<InputState>,
    pub(super) private_key: Entity<TextareaState>,
    pub(super) note: Entity<TextareaState>,
    pub(super) passphrase: Entity<InputState>,
    pub(super) serial_baud: Entity<InputState>,
    pub(super) connect_timeout: Entity<InputState>,
    pub(super) keepalive: Entity<InputState>,
    pub(super) term: Entity<InputState>,
    pub(super) working_directory: Entity<InputState>,
    pub(super) sftp_local_directory: Entity<InputState>,
    pub(super) sftp_remote_directory: Entity<InputState>,
    pub(super) sftp_concurrency: Entity<InputState>,
}

#[derive(Clone)]
struct HostProtocolDraft {
    inputs: HostEditorInputs,
    baseline: HostEditorBaseline,
    protocol_dirty_when_hidden: bool,
    authentication_mode: HostAuthenticationMode,
    private_key_input_mode: PrivateKeyInputMode,
    private_key_file_source: bool,
    plain_shell: bool,
    forward_agent: bool,
    host_key_policy: SshHostKeyPolicy,
    sftp_enabled: bool,
    preserve_mtime: bool,
    follow_source_symlinks: bool,
    serial_data_bits: SerialDataBits,
    serial_stop_bits: SerialStopBits,
    serial_parity: SerialParity,
    serial_flow_control: SerialFlowControl,
}

impl HostProtocolDraft {
    fn capture(editor: &HostEditor, cx: &gpui_kit::App) -> Self {
        Self {
            inputs: editor.inputs.clone(),
            baseline: editor.baseline.clone(),
            protocol_dirty_when_hidden: editor.current_protocol_is_dirty(cx),
            authentication_mode: editor.authentication_mode,
            private_key_input_mode: editor.private_key_input_mode,
            private_key_file_source: editor.private_key_file_source,
            plain_shell: editor.plain_shell,
            forward_agent: editor.forward_agent,
            host_key_policy: editor.host_key_policy,
            sftp_enabled: editor.sftp_enabled,
            preserve_mtime: editor.preserve_mtime,
            follow_source_symlinks: editor.follow_source_symlinks,
            serial_data_bits: editor.serial_data_bits,
            serial_stop_bits: editor.serial_stop_bits,
            serial_parity: editor.serial_parity,
            serial_flow_control: editor.serial_flow_control,
        }
    }

    fn apply(self, editor: &mut HostEditor) {
        editor.inputs = self.inputs;
        editor.baseline = self.baseline;
        editor.authentication_mode = self.authentication_mode;
        editor.private_key_input_mode = self.private_key_input_mode;
        editor.private_key_file_source = self.private_key_file_source;
        editor.plain_shell = self.plain_shell;
        editor.forward_agent = self.forward_agent;
        editor.host_key_policy = self.host_key_policy;
        editor.sftp_enabled = self.sftp_enabled;
        editor.preserve_mtime = self.preserve_mtime;
        editor.follow_source_symlinks = self.follow_source_symlinks;
        editor.serial_data_bits = self.serial_data_bits;
        editor.serial_stop_bits = self.serial_stop_bits;
        editor.serial_parity = self.serial_parity;
        editor.serial_flow_control = self.serial_flow_control;
    }
}

#[derive(Clone)]
pub(super) struct SerialSelectOption<T> {
    value: T,
    label: SharedString,
}

impl<T: Clone + PartialEq> SearchableListItem for SerialSelectOption<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

impl HostEditor {
    pub(super) fn new(
        host: Option<ManagedHost>,
        groups: &[HostGroup],
        window: &mut Window,
        cx: &mut Context<ConnectionsPanel>,
    ) -> Self {
        Self::new_with_protocol(host, groups, RemoteProtocol::Ssh, window, cx)
    }

    pub(super) fn new_with_protocol(
        host: Option<ManagedHost>,
        groups: &[HostGroup],
        requested_protocol: RemoteProtocol,
        window: &mut Window,
        cx: &mut Context<ConnectionsPanel>,
    ) -> Self {
        let scroll_handle = ScrollHandle::new();
        let validation_anchor = ScrollAnchor::for_handle(scroll_handle.clone());
        let protocol = initial_host_editor_protocol(
            host.as_ref().map(|value| value.protocol),
            requested_protocol,
        );
        let authentication_mode = host.as_ref().map_or_else(
            || default_authentication(protocol),
            |value| value.authentication_mode,
        );
        let endpoint = host.as_ref().map(|value| &value.endpoint);
        let selected_group = host
            .as_ref()
            .and_then(|value| value.group_id.clone())
            .filter(|id| groups.iter().any(|group| &group.id == id));
        let group_select =
            cx.new(|cx| SelectState::new(group_select_options(groups), None, window, cx));
        group_select.update(cx, |select, cx| {
            select.set_selected_value(&selected_group, window, cx);
        });
        let group_select_subscription = cx.subscribe(
            &group_select,
            |panel, _, event: &SelectEvent<Vec<HostGroupOption>>, cx| {
                if let SelectEvent::Confirm(Some(group_id)) = event {
                    panel.select_editor_group(group_id.clone(), cx);
                }
            },
        );
        let icon = host.as_ref().and_then(|value| value.icon.clone());
        let icon_select = icon_select(
            icon.as_ref(),
            crate::locale::text("Default for the connection type"),
            window,
            cx,
        );
        let icon_select_subscription = cx.subscribe(
            &icon_select,
            |panel, _, event: &HostIconSelectEvent, cx| {
                if let SelectEvent::Confirm(Some(icon)) = event {
                    panel.select_editor_icon(icon.clone(), cx);
                }
            },
        );
        let serial = host.as_ref().and_then(|value| value.serial.as_ref());
        let serial_device = serial.map(|value| value.device.to_string_lossy().into_owned());
        let serial_data_bits = serial.map_or(SerialDataBits::Eight, |value| value.data_bits);
        let serial_stop_bits = serial.map_or(SerialStopBits::One, |value| value.stop_bits);
        let serial_parity = serial.map_or(SerialParity::None, |value| value.parity);
        let serial_flow_control =
            serial.map_or(SerialFlowControl::None, |value| value.flow_control);
        let serial_data_bits_select =
            cx.new(|cx| SelectState::new(serial_data_bits_options(), None, window, cx));
        serial_data_bits_select.update(cx, |select, cx| {
            select.set_selected_value(&serial_data_bits, window, cx);
        });
        let serial_stop_bits_select =
            cx.new(|cx| SelectState::new(serial_stop_bits_options(), None, window, cx));
        serial_stop_bits_select.update(cx, |select, cx| {
            select.set_selected_value(&serial_stop_bits, window, cx);
        });
        let serial_parity_select =
            cx.new(|cx| SelectState::new(serial_parity_options(), None, window, cx));
        serial_parity_select.update(cx, |select, cx| {
            select.set_selected_value(&serial_parity, window, cx);
        });
        let serial_flow_select =
            cx.new(|cx| SelectState::new(serial_flow_options(), None, window, cx));
        serial_flow_select.update(cx, |select, cx| {
            select.set_selected_value(&serial_flow_control, window, cx);
        });
        let serial_select_subscriptions = vec![
            cx.subscribe(
                &serial_data_bits_select,
                |panel, _, event: &SelectEvent<Vec<SerialSelectOption<SerialDataBits>>>, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        if let Some(editor) = panel.editor.as_mut() {
                            editor.serial_data_bits = *value;
                        }
                        panel.reset_connection_probe();
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(
                &serial_stop_bits_select,
                |panel, _, event: &SelectEvent<Vec<SerialSelectOption<SerialStopBits>>>, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        if let Some(editor) = panel.editor.as_mut() {
                            editor.serial_stop_bits = *value;
                        }
                        panel.reset_connection_probe();
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(
                &serial_parity_select,
                |panel, _, event: &SelectEvent<Vec<SerialSelectOption<SerialParity>>>, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        if let Some(editor) = panel.editor.as_mut() {
                            editor.serial_parity = *value;
                        }
                        panel.reset_connection_probe();
                        cx.notify();
                    }
                },
            ),
            cx.subscribe(
                &serial_flow_select,
                |panel, _, event: &SelectEvent<Vec<SerialSelectOption<SerialFlowControl>>>, cx| {
                    if let SelectEvent::Confirm(Some(value)) = event {
                        if let Some(editor) = panel.editor.as_mut() {
                            editor.serial_flow_control = *value;
                        }
                        panel.reset_connection_probe();
                        cx.notify();
                    }
                },
            ),
        ];
        let private_key_path = host
            .as_ref()
            .and_then(|value| value.authentication.as_ref())
            .and_then(|auth| match auth {
                SshAuthentication::PrivateKey { path, .. } => path.as_ref(),
                _ => None,
            })
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        let private_key = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(crate::locale::text(
                    "Paste private key text (choose this or a key file)",
                ))
                .auto_grow(3, 8)
        });
        let note = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(crate::locale::text("Host note (optional)"))
                .auto_grow(2, 5)
        });
        note.update(cx, |state, cx| {
            state.set_value(
                host.as_ref()
                    .and_then(|value| value.note.as_deref())
                    .unwrap_or_default()
                    .to_owned(),
                window,
                cx,
            )
        });
        let inputs = HostEditorInputs {
            connect_timeout: create_input(
                window,
                cx,
                "30",
                &host
                    .as_ref()
                    .map_or(30, |value| value.connect_timeout_ms / 1000)
                    .to_string(),
                false,
            ),
            keepalive: create_input(
                window,
                cx,
                dustterm_domain::connections::DEFAULT_SSH_KEEPALIVE_SECONDS.to_string(),
                &host
                    .as_ref()
                    .map_or(
                        u64::from(dustterm_domain::connections::DEFAULT_SSH_KEEPALIVE_SECONDS),
                        |value| value.keepalive_interval_ms.unwrap_or(0) / 1000,
                    )
                    .to_string(),
                false,
            ),
            term: create_input(
                window,
                cx,
                "xterm-256color",
                host.as_ref()
                    .and_then(|value| value.terminal_options.term.as_deref())
                    .unwrap_or_default(),
                false,
            ),
            working_directory: create_input(
                window,
                cx,
                "/home/user",
                host.as_ref()
                    .and_then(|value| value.terminal_options.initial_working_directory.as_deref())
                    .unwrap_or_default(),
                false,
            ),
            sftp_local_directory: create_input(
                window,
                cx,
                "",
                &host
                    .as_ref()
                    .and_then(|value| value.sftp_options.local_start_directory.as_ref())
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                false,
            ),
            sftp_remote_directory: create_input(
                window,
                cx,
                "/",
                host.as_ref()
                    .and_then(|value| value.sftp_options.remote_start_directory.as_deref())
                    .unwrap_or_default(),
                false,
            ),
            sftp_concurrency: create_input(
                window,
                cx,
                "",
                &host
                    .as_ref()
                    .and_then(|value| value.sftp_options.concurrency)
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                false,
            ),
            name: create_input(
                window,
                cx,
                crate::locale::text("Host name"),
                host.as_ref().map_or("", |value| &value.name),
                false,
            ),
            host: create_input(
                window,
                cx,
                host_input_placeholder(protocol),
                serial_device
                    .as_deref()
                    .or_else(|| endpoint.map(|value| value.host.as_str()))
                    .unwrap_or_default(),
                false,
            ),
            port: create_input(
                window,
                cx,
                crate::locale::text("Port"),
                &endpoint.map_or_else(|| default_port(protocol), |value| value.port.to_string()),
                false,
            ),
            username: create_input(
                window,
                cx,
                username_input_placeholder(protocol),
                endpoint.map_or("", |value| value.username.as_str()),
                false,
            ),
            tags: create_input(
                window,
                cx,
                crate::locale::text("Comma separated; quote tags containing commas"),
                &host.as_ref().map_or_else(String::new, |value| {
                    format_list(&value.tags, ListSeparator::Commas)
                }),
                false,
            ),
            secret: create_input(window, cx, crate::locale::text("Enter password"), "", true),
            key_path: create_input(
                window,
                cx,
                crate::locale::text("Private key file path"),
                &private_key_path,
                false,
            ),
            private_key,
            note,
            passphrase: create_input(
                window,
                cx,
                crate::locale::text("Key passphrase (optional)"),
                "",
                true,
            ),
            serial_baud: create_input(
                window,
                cx,
                crate::locale::text("Baud rate 300–4000000"),
                &serial.map_or_else(|| "9600".to_owned(), |value| value.baud_rate.to_string()),
                false,
            ),
        };
        let mut editor = Self {
            section: HostEditorSection::Properties,
            validation_issue: None,
            selected_group,
            alive_check: host.as_ref().and_then(|value| value.alive_check),
            plain_shell: starts_plain_shell(host.as_ref()),
            forward_agent: host
                .as_ref()
                .is_some_and(|value| value.terminal_options.forward_agent),
            host_key_policy: host.as_ref().map_or(SshHostKeyPolicy::AutoTrust, |value| {
                value.terminal_options.host_key_policy
            }),
            sftp_enabled: host.as_ref().is_none_or(|value| {
                HostSftpOptions::enabled_for(value.protocol, value.sftp_options.enabled)
            }),
            preserve_mtime: host
                .as_ref()
                .is_none_or(|value| value.sftp_options.preserve_mtime),
            follow_source_symlinks: host
                .as_ref()
                .is_some_and(|value| value.sftp_options.follow_source_symlinks),
            serial_data_bits,
            serial_stop_bits,
            serial_parity,
            serial_flow_control,
            protocol,
            authentication_mode,
            private_key_input_mode: if host.as_ref().is_some_and(|host| {
                matches!(
                    host.authentication,
                    Some(SshAuthentication::PrivateKey {
                        secret: Some(_),
                        ..
                    })
                )
            }) {
                PrivateKeyInputMode::Paste
            } else {
                PrivateKeyInputMode::File
            },
            scroll_handle,
            validation_anchor,
            inputs,
            private_key_file_source: false,
            loaded_target_password: None,
            loaded_target_private_key: None,
            loaded_target_passphrase: None,
            touched_secret_inputs: HashSet::new(),
            group_select,
            icon,
            icon_select,
            serial_data_bits_select,
            serial_stop_bits_select,
            serial_parity_select,
            serial_flow_select,
            original: host,
            baseline: HostEditorBaseline {
                common: HostEditorCommonBaseline {
                    name: String::new(),
                    tags: String::new(),
                    selected_group: None,
                    icon: None,
                    alive_check: None,
                },
                protocol: HostProtocolBaseline {
                    protocol,
                    authentication_mode,
                    private_key_file_source: false,
                    plain_shell: false,
                    forward_agent: false,
                    host_key_policy: SshHostKeyPolicy::AutoTrust,
                    sftp_enabled: true,
                    preserve_mtime: true,
                    follow_source_symlinks: false,
                    serial_data_bits,
                    serial_stop_bits,
                    serial_parity,
                    serial_flow_control,
                    inputs: Vec::new(),
                    note: String::new(),
                },
            },
            protocol_drafts: Vec::new(),
            _probe_subscriptions: Vec::new(),
            _group_select_subscription: group_select_subscription,
            _icon_select_subscription: icon_select_subscription,
            _serial_select_subscriptions: serial_select_subscriptions,
        };
        editor.baseline = editor.snapshot(cx);
        editor.subscribe_probe_invalidations(window, cx);
        editor
    }

    pub(super) fn refresh_locale(&self, window: &mut Window, cx: &mut Context<ConnectionsPanel>) {
        let placeholders = [
            (&self.inputs.name, crate::locale::text("Host name")),
            (&self.inputs.host, host_input_placeholder(self.protocol)),
            (&self.inputs.port, crate::locale::text("Port")),
            (
                &self.inputs.username,
                username_input_placeholder(self.protocol),
            ),
            (
                &self.inputs.tags,
                crate::locale::text("Comma separated; quote tags containing commas"),
            ),
            (&self.inputs.secret, crate::locale::text("Enter password")),
            (
                &self.inputs.key_path,
                crate::locale::text("Private key file path"),
            ),
            (
                &self.inputs.passphrase,
                crate::locale::text("Key passphrase (optional)"),
            ),
            (
                &self.inputs.serial_baud,
                crate::locale::text("Baud rate 300–4000000"),
            ),
        ];
        for (input, placeholder) in placeholders {
            set_input_placeholder(input, placeholder, window, cx);
        }
        self.serial_parity_select.update(cx, |select, cx| {
            select.set_items(serial_parity_options(), window, cx);
        });
        self.serial_flow_select.update(cx, |select, cx| {
            select.set_items(serial_flow_options(), window, cx);
        });
    }

    pub(super) fn duplicate(
        host: &ManagedHost,
        groups: &[HostGroup],
        window: &mut Window,
        cx: &mut Context<ConnectionsPanel>,
    ) -> Self {
        let mut editor = Self::new(Some(host.clone()), groups, window, cx);
        editor.original = None;
        let name = if serial_port_name(&host.id).is_some() {
            host.name.clone()
        } else {
            format!("{} - copy", host.name)
        };
        editor
            .inputs
            .name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        editor.baseline = editor.snapshot(cx);
        editor.subscribe_probe_invalidations(window, cx);
        editor
    }

    pub(super) fn subscribe_probe_invalidations(
        &mut self,
        window: &Window,
        cx: &mut Context<ConnectionsPanel>,
    ) {
        let mut subscriptions: Vec<Subscription> = self
            .input_entities()
            .iter()
            .map(|input| {
                cx.subscribe(input, |panel, changed_input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let is_programmatic_echo = panel.editor.as_mut().is_some_and(|editor| {
                            if editor.is_echoed_secret_input(&changed_input, cx) {
                                true
                            } else {
                                editor.record_touched_secret_input(&changed_input);
                                false
                            }
                        });
                        if !is_programmatic_echo {
                            panel.reset_connection_probe();
                        }
                        cx.notify();
                    }
                })
            })
            .collect();
        for (input, field) in [
            (self.inputs.name.clone(), HostEditorField::Name),
            (self.inputs.tags.clone(), HostEditorField::Tags),
        ] {
            subscriptions.push(cx.subscribe(
                &input,
                move |panel, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        let cleared = panel.editor.as_mut().and_then(|editor| {
                            editor.clear_metadata_validation(field, input.entity_id())
                        });
                        if cleared.is_some() && cleared.as_deref() == panel.status.as_deref() {
                            panel.status = None;
                        }
                        cx.notify();
                    }
                },
            ));
        }
        subscriptions.push(cx.subscribe(
            &self.inputs.note,
            |panel, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let cleared = panel.editor.as_mut().and_then(|editor| {
                        editor.clear_metadata_validation(HostEditorField::Note, input.entity_id())
                    });
                    if cleared.is_some() && cleared.as_deref() == panel.status.as_deref() {
                        panel.status = None;
                    }
                    cx.notify();
                }
            },
        ));
        let private_key = self.inputs.private_key.clone();
        let window_handle = window.window_handle();
        subscriptions.push(cx.subscribe(
            &private_key,
            move |panel, emitted, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let mut is_programmatic_echo = false;
                    let key_path = panel.editor.as_mut().and_then(|editor| {
                        if editor.inputs.private_key.entity_id() != emitted.entity_id() {
                            return None;
                        }
                        let current = editor.inputs.private_key.read(cx).value();
                        if editor
                            .loaded_target_private_key
                            .as_deref()
                            .is_some_and(|saved| saved.as_str() == current.as_ref())
                        {
                            is_programmatic_echo = true;
                            return None;
                        }
                        editor.touched_secret_inputs.insert(emitted.entity_id());
                        if current.trim().is_empty() {
                            return None;
                        }
                        editor.private_key_file_source = false;
                        editor.private_key_input_mode = PrivateKeyInputMode::Paste;
                        Some(editor.inputs.key_path.clone())
                    });
                    if let Some(key_path) = key_path {
                        let _ = cx.update_window(window_handle, move |_, window, app| {
                            key_path.update(app, |input, cx| {
                                input.set_value(String::new(), window, cx)
                            });
                        });
                    }
                    if !is_programmatic_echo {
                        panel.reset_connection_probe();
                    }
                    cx.notify();
                }
            },
        ));
        let key_path = self.inputs.key_path.clone();
        let key_path_window_handle = window.window_handle();
        subscriptions.push(cx.subscribe(
            &key_path,
            move |panel, emitted, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let private_key = panel.editor.as_mut().and_then(|editor| {
                        if editor.inputs.key_path.entity_id() != emitted.entity_id() {
                            return None;
                        }
                        let path = editor.inputs.key_path.read(cx).value().to_string();
                        editor.private_key_file_source = private_key_file_source_selected(
                            &path,
                            editor.has_target_private_key(),
                        );
                        if !path.trim().is_empty() {
                            editor.private_key_input_mode = PrivateKeyInputMode::File;
                        }
                        (!path.trim().is_empty()).then(|| editor.inputs.private_key.clone())
                    });
                    if let Some(private_key) = private_key {
                        let _ = cx.update_window(key_path_window_handle, move |_, window, app| {
                            private_key.update(app, |state, cx| {
                                state.set_value(String::new(), window, cx)
                            });
                        });
                    }
                    panel.reset_connection_probe();
                    cx.notify();
                }
            },
        ));
        self._probe_subscriptions = subscriptions;
    }

    pub(super) fn select_private_key_input_mode(
        &mut self,
        mode: PrivateKeyInputMode,
        window: &mut Window,
        cx: &mut Context<ConnectionsPanel>,
    ) {
        if self.private_key_input_mode == mode {
            return;
        }
        self.private_key_input_mode = mode;
        let focus = match mode {
            PrivateKeyInputMode::File => {
                self.inputs
                    .private_key
                    .update(cx, |input, cx| input.set_value("", window, cx));
                self.private_key_file_source = private_key_file_source_selected(
                    &read_input(&self.inputs.key_path, cx),
                    self.has_target_private_key(),
                );
                self.inputs.key_path.read(cx).focus_handle(cx)
            }
            PrivateKeyInputMode::Paste => {
                clear_input(&self.inputs.key_path, window, cx);
                self.private_key_file_source = false;
                if self.inputs.private_key.read(cx).value().is_empty()
                    && let Some(saved) = self.loaded_target_private_key.as_ref()
                {
                    let restored = saved.as_str().to_owned();
                    self.inputs
                        .private_key
                        .update(cx, |input, cx| input.set_value(restored, window, cx));
                }
                self.inputs.private_key.read(cx).focus_handle(cx)
            }
        };
        self.validation_issue = None;
        window.focus(&focus, cx);
    }

    pub(super) fn private_key_focus_handle(&self, cx: &gpui_kit::App) -> gpui_kit::FocusHandle {
        match self.private_key_input_mode {
            PrivateKeyInputMode::File => self.inputs.key_path.read(cx).focus_handle(cx),
            PrivateKeyInputMode::Paste => self.inputs.private_key.read(cx).focus_handle(cx),
        }
    }

    fn clear_metadata_validation(
        &mut self,
        field: HostEditorField,
        input: gpui_kit::EntityId,
    ) -> Option<String> {
        let expected = match field {
            HostEditorField::Name => self.inputs.name.entity_id(),
            HostEditorField::Tags => self.inputs.tags.entity_id(),
            HostEditorField::Note => self.inputs.note.entity_id(),
            _ => return None,
        };
        if expected != input
            || !self
                .validation_issue
                .as_ref()
                .is_some_and(|issue| issue.field == field)
        {
            return None;
        }
        self.validation_issue.take().map(|issue| issue.message)
    }

    pub(super) fn apply_loaded_credentials(
        &mut self,
        credentials: EditableHostCredentials,
        window: &mut Window,
        cx: &mut Context<ConnectionsPanel>,
    ) {
        let apply_input = |input: &Entity<InputState>,
                           value: &Zeroizing<String>,
                           touched: &HashSet<EntityId>,
                           window: &mut Window,
                           cx: &mut Context<ConnectionsPanel>| {
            if !touched.contains(&input.entity_id()) {
                input.update(cx, |state, cx| {
                    state.set_value(value.as_str().to_owned(), window, cx);
                });
            }
        };

        match self.protocol {
            RemoteProtocol::Ssh | RemoteProtocol::Sftp => {
                if let Some(password) = credentials.target_password {
                    apply_input(
                        &self.inputs.secret,
                        &password,
                        &self.touched_secret_inputs,
                        window,
                        cx,
                    );
                    self.loaded_target_password = Some(password);
                }
                if let Some(private_key) = credentials.target_private_key {
                    if !self
                        .touched_secret_inputs
                        .contains(&self.inputs.private_key.entity_id())
                    {
                        self.inputs.private_key.update(cx, |state, cx| {
                            state.set_value(private_key.as_str().to_owned(), window, cx);
                        });
                    }
                    self.loaded_target_private_key = Some(private_key);
                }
                if let Some(passphrase) = credentials.target_passphrase {
                    apply_input(
                        &self.inputs.passphrase,
                        &passphrase,
                        &self.touched_secret_inputs,
                        window,
                        cx,
                    );
                    self.loaded_target_passphrase = Some(passphrase);
                }
            }
            RemoteProtocol::Telnet | RemoteProtocol::Serial => {}
        }
    }

    fn loaded_primary_secret(&self) -> Option<&Zeroizing<String>> {
        match self.protocol {
            RemoteProtocol::Ssh | RemoteProtocol::Sftp => self.loaded_target_password.as_ref(),
            RemoteProtocol::Telnet | RemoteProtocol::Serial => None,
        }
    }

    fn is_echoed_secret_input(
        &self,
        changed_input: &Entity<InputState>,
        cx: &gpui_kit::App,
    ) -> bool {
        let changed_id = changed_input.entity_id();
        let current = changed_input.read(cx).value();
        let matches_loaded = |loaded: Option<&Zeroizing<String>>| {
            loaded.is_some_and(|saved| saved.as_str() == current.as_ref())
        };
        if self.inputs.secret.entity_id() == changed_id {
            return matches_loaded(self.loaded_primary_secret());
        }
        if self.inputs.passphrase.entity_id() == changed_id {
            return matches_loaded(self.loaded_target_passphrase.as_ref());
        }
        false
    }

    fn record_touched_secret_input(&mut self, changed_input: &Entity<InputState>) {
        let changed_id = changed_input.entity_id();
        let is_secret_input = self.inputs.secret.entity_id() == changed_id
            || self.inputs.passphrase.entity_id() == changed_id;
        if is_secret_input {
            self.touched_secret_inputs.insert(changed_id);
        }
    }

    fn input_entities(&self) -> Vec<Entity<InputState>> {
        vec![
            self.inputs.connect_timeout.clone(),
            self.inputs.keepalive.clone(),
            self.inputs.term.clone(),
            self.inputs.working_directory.clone(),
            self.inputs.sftp_local_directory.clone(),
            self.inputs.sftp_remote_directory.clone(),
            self.inputs.sftp_concurrency.clone(),
            self.inputs.host.clone(),
            self.inputs.port.clone(),
            self.inputs.username.clone(),
            self.inputs.secret.clone(),
            self.inputs.key_path.clone(),
            self.inputs.passphrase.clone(),
            self.inputs.serial_baud.clone(),
        ]
    }

    pub(super) fn preselect_group(
        &mut self,
        group_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<ConnectionsPanel>,
    ) {
        self.group_select.update(cx, |select, cx| {
            select.set_selected_value(&group_id, window, cx);
        });
        self.selected_group = group_id;
        self.baseline = self.snapshot(cx);
    }

    pub(super) fn select_group_after_inline_create(
        &mut self,
        groups: &[HostGroup],
        group_id: String,
        window: &mut Window,
        cx: &mut Context<ConnectionsPanel>,
    ) {
        self.group_select.update(cx, |select, cx| {
            select.set_items(group_select_options(groups), window, cx);
            select.set_selected_value(&Some(group_id.clone()), window, cx);
            select.focus(window, cx);
        });
        self.selected_group = Some(group_id);
        self.validation_issue = None;
    }

    pub(super) fn is_dirty(&self, cx: &gpui_kit::App) -> bool {
        self.common_snapshot(cx) != self.baseline.common
            || has_unsaved_protocol_draft(
                self.current_protocol_is_dirty(cx),
                self.protocol_drafts
                    .iter()
                    .map(|(_, draft)| draft.protocol_dirty_when_hidden),
            )
    }

    fn current_protocol_is_dirty(&self, cx: &gpui_kit::App) -> bool {
        self.protocol_snapshot(cx) != self.baseline.protocol
            || secret_input_is_dirty(&self.inputs.secret, self.loaded_primary_secret(), cx)
            || secret_textarea_is_dirty(
                &self.inputs.private_key,
                self.loaded_target_private_key.as_ref(),
                cx,
            )
            || secret_input_is_dirty(
                &self.inputs.passphrase,
                self.loaded_target_passphrase.as_ref(),
                cx,
            )
    }

    fn snapshot(&self, cx: &gpui_kit::App) -> HostEditorBaseline {
        HostEditorBaseline {
            common: self.common_snapshot(cx),
            protocol: self.protocol_snapshot(cx),
        }
    }

    fn protocol_snapshot(&self, cx: &gpui_kit::App) -> HostProtocolBaseline {
        HostProtocolBaseline {
            protocol: self.protocol,
            authentication_mode: self.authentication_mode,
            private_key_file_source: self.private_key_file_source,
            plain_shell: self.plain_shell,
            forward_agent: self.forward_agent,
            host_key_policy: self.host_key_policy,
            sftp_enabled: self.sftp_enabled,
            preserve_mtime: self.preserve_mtime,
            follow_source_symlinks: self.follow_source_symlinks,
            serial_data_bits: self.serial_data_bits,
            serial_stop_bits: self.serial_stop_bits,
            serial_parity: self.serial_parity,
            serial_flow_control: self.serial_flow_control,
            inputs: [
                &self.inputs.connect_timeout,
                &self.inputs.keepalive,
                &self.inputs.term,
                &self.inputs.working_directory,
                &self.inputs.sftp_local_directory,
                &self.inputs.sftp_remote_directory,
                &self.inputs.sftp_concurrency,
                &self.inputs.host,
                &self.inputs.port,
                &self.inputs.username,
                &self.inputs.key_path,
                &self.inputs.serial_baud,
            ]
            .into_iter()
            .map(|input| read_input(input, cx))
            .collect(),
            note: self.inputs.note.read(cx).value().to_string(),
        }
    }

    fn common_snapshot(&self, cx: &gpui_kit::App) -> HostEditorCommonBaseline {
        HostEditorCommonBaseline {
            name: read_input(&self.inputs.name, cx),
            tags: read_input(&self.inputs.tags, cx),
            selected_group: self.selected_group.clone(),
            icon: self.icon.clone(),
            alive_check: self.alive_check,
        }
    }

    pub(super) fn to_draft(
        &self,
        groups: &[HostGroup],
        cx: &mut Context<ConnectionsPanel>,
    ) -> Result<HostDraft, AppError> {
        let name = read_input(&self.inputs.name, cx).trim().to_owned();
        let host = read_input(&self.inputs.host, cx).trim().to_owned();
        let username = read_input(&self.inputs.username, cx).trim().to_owned();
        let port_text = read_input(&self.inputs.port, cx);
        let port = if self.protocol == RemoteProtocol::Serial {
            0
        } else {
            parse_port(&port_text, self.protocol)?
        };
        let pasted_private_key = self.inputs.private_key.read(cx).value().to_string();
        if matches!(self.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp)
            && self.authentication_mode == HostAuthenticationMode::PrivateKey
            && self.private_key_input_mode == PrivateKeyInputMode::File
            && read_input(&self.inputs.key_path, cx).trim().is_empty()
        {
            return Err(AppError::invalid("Choose a private key file or switch to pasted content"));
        }
        if matches!(self.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp)
            && self.authentication_mode == HostAuthenticationMode::PrivateKey
            && self.private_key_input_mode == PrivateKeyInputMode::Paste
            && (self.loaded_target_private_key.is_some() || !self.has_target_private_key())
            && pasted_private_key.trim().is_empty()
        {
            return Err(AppError::invalid("Paste the private key or switch to a file"));
        }
        let echoed_saved_private_key = self
            .loaded_target_private_key
            .as_deref()
            .map(String::as_str)
            == Some(pasted_private_key.as_str());
        if matches!(self.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp)
            && self.authentication_mode == HostAuthenticationMode::PrivateKey
            && !echoed_saved_private_key
            && !pasted_private_key.trim().is_empty()
            && !read_input(&self.inputs.key_path, cx).trim().is_empty()
        {
            return Err(AppError::invalid("Enter either the private key text or a private key file path, not both"));
        }
        if let Some(group_id) = &self.selected_group
            && !groups.iter().any(|group| &group.id == group_id)
        {
            return Err(AppError::not_found(
                "The selected host group no longer exists; refresh and select again",
            ));
        }
        let original_authentication = self
            .original
            .as_ref()
            .and_then(|value| value.authentication.clone());
        let authentication = match (self.protocol, self.authentication_mode) {
            (RemoteProtocol::Ssh | RemoteProtocol::Sftp, HostAuthenticationMode::Agent) => {
                Some(SshAuthentication::Agent)
            }
            (RemoteProtocol::Ssh | RemoteProtocol::Sftp, HostAuthenticationMode::NoAuth) => {
                Some(SshAuthentication::NoAuth)
            }
            (RemoteProtocol::Ssh | RemoteProtocol::Sftp, HostAuthenticationMode::Password) => {
                match original_authentication {
                    Some(SshAuthentication::Password { secret }) => {
                        Some(SshAuthentication::Password { secret })
                    }
                    _ => None,
                }
            }
            (RemoteProtocol::Ssh | RemoteProtocol::Sftp, HostAuthenticationMode::PrivateKey) => {
                let prior = original_authentication;
                let (secret, passphrase) = match prior {
                    Some(SshAuthentication::PrivateKey {
                        secret, passphrase, ..
                    }) => (secret, passphrase),
                    _ => (None, None),
                };
                Some(SshAuthentication::PrivateKey {
                    path: optional_path(&read_input(&self.inputs.key_path, cx))?,
                    secret,
                    passphrase,
                })
            }
            _ => None,
        };
        let serial = if self.protocol == RemoteProtocol::Serial {
            let target = SerialSessionTarget {
                device: PathBuf::from(&host),
                baud_rate: parse_baud(&read_input(&self.inputs.serial_baud, cx))?,
                data_bits: self.serial_data_bits,
                stop_bits: self.serial_stop_bits,
                parity: self.serial_parity,
                flow_control: self.serial_flow_control,
            };
            Some(target)
        } else {
            None
        };
        let endpoint = if let Some(serial) = &serial {
            let device = serial
                .device
                .to_str()
                .ok_or_else(|| AppError::invalid("The serial device path must be valid UTF-8"))?;
            HostEndpoint {
                host: device.to_owned(),
                port: 0,
                username: String::new(),
            }
        } else {
            HostEndpoint {
                host,
                port,
                username,
            }
        };
        let tags = parse_list(&read_input(&self.inputs.tags, cx), ListSeparator::Commas).map_err(
            |_| AppError::invalid("Invalid tag format; put a tag that contains a comma in double quotes and double any inner quotes"),
        )?;
        Ok(HostDraft {
            icon: self.icon.clone(),
            id: self.original.as_ref().map(|value| value.id.clone()),
            group_id: self.selected_group.clone(),
            name,
            note: dustterm_application::connections::management::normalize_host_note(Some(
                self.inputs.note.read(cx).value().to_string(),
            )),
            protocol: self.protocol,
            endpoint,
            authentication,
            authentication_mode: self.authentication_mode,
            serial,
            tags,
            sort_order: self.original.as_ref().map_or(0, |value| value.sort_order),
            alive_check: self
                .alive_check
                .filter(|_| self.protocol != RemoteProtocol::Serial),
            connect_timeout_ms: if matches!(
                self.protocol,
                RemoteProtocol::Ssh | RemoteProtocol::Sftp
            ) {
                u64::from(
                    parse_option_number(
                        &read_input(&self.inputs.connect_timeout, cx),
                        1,
                        600,
                        "SSH timeout must be 1 to 600 seconds",
                    )?
                    .unwrap_or(30),
                ) * 1000
            } else {
                self.original
                    .as_ref()
                    .map_or(30_000, |host| host.connect_timeout_ms)
            },
            keepalive_interval_ms: if matches!(
                self.protocol,
                RemoteProtocol::Ssh | RemoteProtocol::Sftp
            ) {
                parse_option_number(
                    &read_input(&self.inputs.keepalive, cx),
                    0,
                    600,
                    "SSH keepalive must be 0 to 600 seconds",
                )?
                .or(Some(
                    dustterm_domain::connections::DEFAULT_SSH_KEEPALIVE_SECONDS,
                ))
                .filter(|value| *value != 0)
                .map(|value| u64::from(value) * 1000)
            } else {
                self.original.as_ref().map_or(
                    Some(dustterm_domain::connections::DEFAULT_SSH_KEEPALIVE_MS),
                    |host| host.keepalive_interval_ms,
                )
            },
            terminal_options: if self.protocol == RemoteProtocol::Ssh {
                HostTerminalOptions {
                    term: optional_option_text(&read_input(&self.inputs.term, cx)),
                    initial_working_directory: optional_option_text(&read_input(
                        &self.inputs.working_directory,
                        cx,
                    )),
                    plain_shell: self.plain_shell,
                    forward_agent: self.forward_agent,
                    host_key_policy: self.host_key_policy,
                }
            } else {
                let mut options = self
                    .original
                    .as_ref()
                    .map(|host| host.terminal_options.clone())
                    .unwrap_or_default();
                if self.protocol == RemoteProtocol::Sftp {
                    options.host_key_policy = self.host_key_policy;
                }
                options
            },
            sftp_options: match self.protocol {
                RemoteProtocol::Ssh if !self.sftp_enabled => {
                    let mut options = self
                        .original
                        .as_ref()
                        .map(|host| host.sftp_options.clone())
                        .unwrap_or_default();
                    options.enabled = false;
                    options
                }
                RemoteProtocol::Ssh | RemoteProtocol::Sftp => HostSftpOptions {
                    enabled: self.protocol == RemoteProtocol::Sftp || self.sftp_enabled,
                    local_start_directory: optional_option_text(&read_input(
                        &self.inputs.sftp_local_directory,
                        cx,
                    ))
                    .map(PathBuf::from),
                    remote_start_directory: optional_option_text(&read_input(
                        &self.inputs.sftp_remote_directory,
                        cx,
                    )),
                    preserve_mtime: self.preserve_mtime,
                    follow_source_symlinks: self.follow_source_symlinks,
                    concurrency: parse_option_number(
                        &read_input(&self.inputs.sftp_concurrency, cx),
                        1,
                        8,
                        "SFTP host concurrency must be 1 to 8",
                    )?,
                },
                _ => self
                    .original
                    .as_ref()
                    .map(|host| host.sftp_options.clone())
                    .unwrap_or_default(),
            },
        })
    }

    pub(super) fn credential_changes(
        &mut self,
        cx: &mut Context<ConnectionsPanel>,
    ) -> Vec<HostCredentialChange> {
        let mut changes = Vec::new();
        match self.protocol {
            RemoteProtocol::Ssh | RemoteProtocol::Sftp => match self.authentication_mode {
                HostAuthenticationMode::Password => {
                    append_secret_credential_change(
                        &mut changes,
                        HostCredentialSlot::TargetPassword,
                        self.loaded_target_password.as_ref(),
                        read_input(&self.inputs.secret, cx),
                    );
                }
                HostAuthenticationMode::PrivateKey => {
                    let key = self.inputs.private_key.read(cx).value().to_string();
                    if should_clear_saved_private_key_for_file_source(
                        self.private_key_file_source,
                        &read_input(&self.inputs.key_path, cx),
                        self.has_target_private_key(),
                    ) {
                        changes.push(HostCredentialChange::Clear {
                            slot: HostCredentialSlot::TargetPrivateKey,
                        });
                    } else if key.trim().is_empty() {
                        if self.loaded_target_private_key.is_some() {
                            changes.push(HostCredentialChange::Clear {
                                slot: HostCredentialSlot::TargetPrivateKey,
                            });
                        }
                    } else if self
                        .loaded_target_private_key
                        .as_deref()
                        .map(String::as_str)
                        != Some(key.as_str())
                    {
                        push_replace_textarea(
                            &mut changes,
                            HostCredentialSlot::TargetPrivateKey,
                            key,
                        );
                    }
                    append_secret_credential_change(
                        &mut changes,
                        HostCredentialSlot::TargetKeyPassphrase,
                        self.loaded_target_passphrase.as_ref(),
                        read_input(&self.inputs.passphrase, cx),
                    );
                }
                HostAuthenticationMode::Agent | HostAuthenticationMode::NoAuth => {}
            },
            RemoteProtocol::Telnet | RemoteProtocol::Serial => {}
        }
        changes
    }

    pub(super) fn clear_secrets(
        &mut self,
        window: &mut Window,
        cx: &mut Context<ConnectionsPanel>,
    ) {
        self.loaded_target_password = None;
        self.loaded_target_private_key = None;
        self.loaded_target_passphrase = None;
        self.touched_secret_inputs.clear();
        clear_input(&self.inputs.secret, window, cx);
        clear_textarea(&self.inputs.private_key, window, cx);
        clear_input(&self.inputs.passphrase, window, cx);
        for (_, draft) in &mut self.protocol_drafts {
            clear_input(&draft.inputs.secret, window, cx);
            clear_textarea(&draft.inputs.private_key, window, cx);
            clear_input(&draft.inputs.passphrase, window, cx);
        }
    }

    pub(super) fn switch_new_protocol(
        &mut self,
        protocol: RemoteProtocol,
        window: &mut Window,
        cx: &mut Context<ConnectionsPanel>,
    ) -> bool {
        if self.original.is_some() || self.protocol == protocol {
            return false;
        }
        self.protocol_drafts
            .retain(|(saved_protocol, _)| *saved_protocol != self.protocol);
        self.protocol_drafts
            .push((self.protocol, HostProtocolDraft::capture(self, cx)));
        let restored = self
            .protocol_drafts
            .iter()
            .position(|(saved_protocol, _)| *saved_protocol == protocol)
            .map(|index| self.protocol_drafts.remove(index).1);
        let restored_existing_draft = if let Some(draft) = restored {
            draft.apply(self);
            true
        } else {
            self.inputs = self.new_protocol_inputs(protocol, window, cx);
            self.authentication_mode = default_authentication(protocol);
            self.private_key_input_mode = PrivateKeyInputMode::File;
            self.plain_shell = true;
            self.forward_agent = false;
            self.host_key_policy = SshHostKeyPolicy::AutoTrust;
            self.sftp_enabled = true;
            self.preserve_mtime = true;
            self.follow_source_symlinks = false;
            self.serial_data_bits = SerialDataBits::Eight;
            self.serial_stop_bits = SerialStopBits::One;
            self.serial_parity = SerialParity::None;
            self.serial_flow_control = SerialFlowControl::None;
            self.private_key_file_source = false;
            false
        };
        self.protocol = protocol;
        if !restored_existing_draft {
            let common_baseline = self.baseline.common.clone();
            self.baseline = self.snapshot(cx);
            self.baseline.common = common_baseline;
        }
        self.section = HostEditorSection::Properties;
        self.validation_issue = None;
        self.scroll_handle.set_offset(Default::default());
        self.subscribe_probe_invalidations(window, cx);
        true
    }

    fn new_protocol_inputs(
        &self,
        protocol: RemoteProtocol,
        window: &mut Window,
        cx: &mut Context<ConnectionsPanel>,
    ) -> HostEditorInputs {
        let name = self.inputs.name.clone();
        let tags = self.inputs.tags.clone();
        let private_key = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(crate::locale::text(
                    "Paste private key text (choose this or a key file)",
                ))
                .auto_grow(3, 8)
        });
        let note = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(crate::locale::text("Host note (optional)"))
                .auto_grow(2, 5)
        });
        HostEditorInputs {
            name,
            host: create_input(window, cx, host_input_placeholder(protocol), "", false),
            port: create_input(
                window,
                cx,
                crate::locale::text("Port"),
                &default_port(protocol).to_string(),
                false,
            ),
            username: create_input(window, cx, username_input_placeholder(protocol), "", false),
            tags,
            secret: create_input(window, cx, crate::locale::text("Enter password"), "", true),
            key_path: create_input(
                window,
                cx,
                crate::locale::text("Private key file path"),
                "",
                false,
            ),
            private_key,
            note,
            passphrase: create_input(
                window,
                cx,
                crate::locale::text("Key passphrase (optional)"),
                "",
                true,
            ),
            serial_baud: create_input(
                window,
                cx,
                crate::locale::text("Baud rate 300–4000000"),
                "9600",
                false,
            ),
            connect_timeout: create_input(window, cx, "30", "30", false),
            keepalive: create_input(
                window,
                cx,
                dustterm_domain::connections::DEFAULT_SSH_KEEPALIVE_SECONDS.to_string(),
                &dustterm_domain::connections::DEFAULT_SSH_KEEPALIVE_SECONDS.to_string(),
                false,
            ),
            term: create_input(window, cx, "xterm-256color", "xterm-256color", false),
            working_directory: create_input(window, cx, "/home/user", "", false),
            sftp_local_directory: create_input(window, cx, "", "", false),
            sftp_remote_directory: create_input(window, cx, "/", "/", false),
            sftp_concurrency: create_input(window, cx, "", "", false),
        }
    }

    pub(super) fn has_target_private_key(&self) -> bool {
        self.original.as_ref().is_some_and(|host| {
            matches!(
                host.authentication.as_ref(),
                Some(SshAuthentication::PrivateKey {
                    secret: Some(_),
                    ..
                })
            )
        })
    }
}

pub(super) fn initial_host_editor_protocol(
    saved_protocol: Option<RemoteProtocol>,
    requested_protocol: RemoteProtocol,
) -> RemoteProtocol {
    saved_protocol.unwrap_or(requested_protocol)
}

fn append_secret_credential_change(
    changes: &mut Vec<HostCredentialChange>,
    slot: HostCredentialSlot,
    loaded: Option<&Zeroizing<String>>,
    current: String,
) {
    if let Some(saved) = loaded {
        if current == saved.as_str() {
            return;
        }
        if current.is_empty() {
            changes.push(HostCredentialChange::Clear { slot });
        } else {
            push_replace(changes, slot, current);
        }
    } else if !current.is_empty() {
        push_replace(changes, slot, current);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/connections_form.rs"]
mod tests;

pub(super) fn set_input_placeholder(
    input: &Entity<InputState>,
    placeholder: SharedString,
    window: &mut Window,
    cx: &mut Context<ConnectionsPanel>,
) {
    input.update(cx, |state, cx| {
        state.set_placeholder(placeholder, window, cx)
    });
}

fn parse_option_number(
    value: &str,
    minimum: u16,
    maximum: u16,
    message: &'static str,
) -> Result<Option<u16>, AppError> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse::<u16>()
        .ok()
        .filter(|value| (minimum..=maximum).contains(value))
        .map(Some)
        .ok_or_else(|| AppError::invalid(message))
}

fn optional_option_text(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

pub(super) fn create_input(
    window: &mut Window,
    cx: &mut Context<ConnectionsPanel>,
    placeholder: impl Into<SharedString>,
    value: &str,
    masked: bool,
) -> Entity<InputState> {
    let placeholder = placeholder.into();
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder.clone())
            .default_value(value)
    });
    if masked {
        input.update(cx, |state, cx| state.set_masked(true, window, cx));
    }
    input
}

pub(super) fn read_input(input: &Entity<InputState>, cx: &gpui_kit::App) -> String {
    input.read(cx).value().to_string()
}

fn secret_input_is_dirty(
    input: &Entity<InputState>,
    loaded: Option<&Zeroizing<String>>,
    cx: &gpui_kit::App,
) -> bool {
    let value = input.read(cx).value();
    match loaded {
        Some(saved) => value.as_ref() != saved.as_str(),
        None => !value.is_empty(),
    }
}

fn secret_textarea_is_dirty(
    input: &Entity<TextareaState>,
    loaded: Option<&Zeroizing<String>>,
    cx: &gpui_kit::App,
) -> bool {
    let value = input.read(cx).value();
    match loaded {
        Some(saved) => value.as_ref() != saved.as_str(),
        None => !value.is_empty(),
    }
}

pub(super) fn clear_input(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<ConnectionsPanel>,
) {
    input.update(cx, |state, cx| state.set_value(String::new(), window, cx));
}

pub(super) fn clear_textarea(
    input: &Entity<TextareaState>,
    window: &mut Window,
    cx: &mut Context<ConnectionsPanel>,
) {
    input.update(cx, |state, cx| state.set_value(String::new(), window, cx));
}

fn push_replace(changes: &mut Vec<HostCredentialChange>, slot: HostCredentialSlot, secret: String) {
    if !secret.is_empty() {
        changes.push(HostCredentialChange::Replace {
            slot,
            secret: dustterm_application::connections::credentials::SecretValue::new(secret),
        });
    }
}

fn push_replace_textarea(
    changes: &mut Vec<HostCredentialChange>,
    slot: HostCredentialSlot,
    secret: String,
) {
    if !secret.is_empty() {
        changes.push(HostCredentialChange::Replace {
            slot,
            secret: dustterm_application::connections::credentials::SecretValue::new(secret),
        });
    }
}

fn parse_port(value: &str, protocol: RemoteProtocol) -> Result<u16, AppError> {
    if protocol == RemoteProtocol::Serial {
        return Ok(0);
    }
    value
        .parse::<u16>()
        .ok()
        .filter(|port| *port > 0)
        .ok_or_else(|| AppError::invalid("The connection port must be 1 to 65535"))
}

fn optional_path(value: &str) -> Result<Option<PathBuf>, AppError> {
    let value = value.trim();
    if value.chars().any(char::is_control) {
        return Err(AppError::invalid("The private key path cannot contain control characters"));
    }
    Ok((!value.is_empty()).then(|| PathBuf::from(value)))
}

fn parse_baud(value: &str) -> Result<u32, AppError> {
    let baud = value
        .parse::<u32>()
        .ok()
        .filter(|baud| (300..=4_000_000).contains(baud))
        .ok_or_else(|| AppError::invalid("The baud rate must be 300 to 4000000"))?;
    Ok(baud)
}

fn default_port(protocol: RemoteProtocol) -> String {
    match protocol {
        RemoteProtocol::Ssh | RemoteProtocol::Sftp => "22",
        RemoteProtocol::Telnet => "23",
        RemoteProtocol::Serial => "0",
    }
    .to_owned()
}

pub(super) fn username_input_placeholder(protocol: RemoteProtocol) -> SharedString {
    match protocol {
        RemoteProtocol::Ssh | RemoteProtocol::Sftp => crate::locale::text("SSH username"),
        RemoteProtocol::Telnet => crate::locale::text("Username (optional)"),
        RemoteProtocol::Serial => crate::locale::text("Username"),
    }
}

pub(super) fn host_input_placeholder(protocol: RemoteProtocol) -> SharedString {
    match protocol {
        RemoteProtocol::Serial => crate::locale::text("Device path"),
        RemoteProtocol::Ssh
        | RemoteProtocol::Sftp
        | RemoteProtocol::Telnet => crate::locale::text("Host address"),
    }
}

fn serial_data_bits_options() -> Vec<SerialSelectOption<SerialDataBits>> {
    [
        (SerialDataBits::Five, "5"),
        (SerialDataBits::Six, "6"),
        (SerialDataBits::Seven, "7"),
        (SerialDataBits::Eight, "8"),
    ]
    .into_iter()
    .map(|(value, label)| SerialSelectOption {
        value,
        label: SharedString::from(label),
    })
    .collect()
}

fn serial_stop_bits_options() -> Vec<SerialSelectOption<SerialStopBits>> {
    [(SerialStopBits::One, "1"), (SerialStopBits::Two, "2")]
        .into_iter()
        .map(|(value, label)| SerialSelectOption {
            value,
            label: SharedString::from(label),
        })
        .collect()
}

fn serial_parity_options() -> Vec<SerialSelectOption<SerialParity>> {
    [
        (SerialParity::None, crate::locale::text("None")),
        (SerialParity::Even, crate::locale::text("Even")),
        (SerialParity::Odd, crate::locale::text("Odd")),
    ]
    .into_iter()
    .map(|(value, label)| SerialSelectOption { value, label })
    .collect()
}

fn serial_flow_options() -> Vec<SerialSelectOption<SerialFlowControl>> {
    [
        (SerialFlowControl::None, crate::locale::text("None")),
        (
            SerialFlowControl::Software,
            crate::locale::text("Software flow control"),
        ),
        (
            SerialFlowControl::Hardware,
            crate::locale::text("Hardware flow control"),
        ),
    ]
    .into_iter()
    .map(|(value, label)| SerialSelectOption { value, label })
    .collect()
}

/// A new SSH host starts the usual way; the extras are turned on by the user.
pub(super) fn starts_plain_shell(host: Option<&ManagedHost>) -> bool {
    host.is_none_or(|host| {
        host.protocol != RemoteProtocol::Ssh || host.terminal_options.plain_shell
    })
}

pub(super) fn default_authentication(protocol: RemoteProtocol) -> HostAuthenticationMode {
    match protocol {
        RemoteProtocol::Ssh | RemoteProtocol::Sftp => {
            HostAuthenticationMode::Password
        }
        RemoteProtocol::Telnet | RemoteProtocol::Serial => HostAuthenticationMode::Agent,
    }
}
