//! Host tree on the left; it only sends requests with a HostId.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use gpui_kit::{
    AppContext as _, Bounds, ClickEvent, Context, DragMoveEvent, Entity, EventEmitter, Focusable as _,
    IntoElement, KeyDownEvent, MouseButton, MouseUpEvent, Pixels, Point, Render, ScrollHandle,
    StatefulInteractiveElement, Subscription, Task, Window,
    base::TestSupportExt as _,
    component::{
        Disableable, FocusableExt as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
        spinner::Spinner,
    },
    div,
    prelude::*,
    px,
};
use dustterm_application::{
    ApplicationTaskExecutor, ConfigurationChangeService,
    configuration_changes::ConfigurationChangeMessage,
    connections::{
        android::{AndroidDevice, android_device_serial},
        management::{
            HostGroup, HostGroupDraft, HostManagementService, ManagedHost,
        },
        serial_port_hosts::{serial_port_key, serial_port_name},
    },
    platform::window_state::HostNavigationWindowState,
    preferences::{InterfaceDensity, ProfileService, VersionedProfile},
    workspace::{WorkspacePinnedContainer, WorkspaceTargetRef},
};
use dustterm_domain::{
    connections::RemoteProtocol,
    identity::HostId,
    preferences::{ConfigRevision, ConfigurationMode, ConfigurationRecoveryState},
};
use tokio_util::sync::CancellationToken;

use crate::features::workspace_controller::WorkspaceSplitTargetOption;
use crate::theme::{ThemeTokens, UiMetrics};

use super::host_reachability::{HostAlive, HostReachabilityState};
use super::serial_lamps::{DataRates, SerialLamps, render_lamps};
use super::android_group::{
    ANDROID_GROUP_COLLAPSED, ANDROID_GROUP_ID, AndroidGroup, android_row,
};
use super::serial_port_group::{
    SERIAL_GROUP_COLLAPSED, SERIAL_GROUP_ID, SerialPortGroup, SerialPortState,
    serial_port_menu,
};
use super::host_icons::{
    HostIconKind, host_icon, local_host_icon_name, remote_protocol_icon_name,
};

const DUPLICATE_OPEN_GUARD: Duration = Duration::from_millis(650);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct HostNavigationLayoutMetrics {
    control_height: f32,
    action_width: f32,
    header_gap: f32,
    header_padding_x: f32,
    header_padding_y: f32,
    row_height: f32,
    group_header_height: f32,
    tree_gap: f32,
    section_gap: f32,
    list_padding_x: f32,
    list_padding_bottom: f32,
    row_padding_x: f32,
    row_gap: f32,
    icon_size: f32,
    child_indent: f32,
}

fn host_navigation_layout_metrics(
    density: InterfaceDensity,
    rem_size: Pixels,
) -> HostNavigationLayoutMetrics {
    let mut metrics = match density {
        InterfaceDensity::Compact => HostNavigationLayoutMetrics {
            control_height: 28.,
            action_width: 24.,
            header_gap: 6.,
            header_padding_x: 10.,
            header_padding_y: 10.,
            row_height: 40.,
            group_header_height: 32.,
            tree_gap: 7.,
            section_gap: 4.,
            list_padding_x: 10.,
            list_padding_bottom: 10.,
            row_padding_x: 9.,
            row_gap: 8.,
            icon_size: 28.,
            child_indent: 14.,
        },
        InterfaceDensity::Comfortable => HostNavigationLayoutMetrics {
            control_height: 32.,
            action_width: 26.,
            header_gap: 8.,
            header_padding_x: 12.,
            header_padding_y: 14.,
            row_height: 48.,
            group_header_height: 32.,
            tree_gap: 10.,
            section_gap: 4.,
            list_padding_x: 12.,
            list_padding_bottom: 12.,
            row_padding_x: 10.,
            row_gap: 10.,
            icon_size: 30.,
            child_indent: 14.,
        },
        InterfaceDensity::Spacious => HostNavigationLayoutMetrics {
            control_height: 36.,
            action_width: 28.,
            header_gap: 8.,
            header_padding_x: 14.,
            header_padding_y: 16.,
            row_height: 54.,
            group_header_height: 32.,
            tree_gap: 12.,
            section_gap: 4.,
            list_padding_x: 14.,
            list_padding_bottom: 14.,
            row_padding_x: 12.,
            row_gap: 12.,
            icon_size: 32.,
            child_indent: 14.,
        },
    };
    let scale = rem_size.as_f32() / 16.;
    metrics.control_height = UiMetrics::resolve(density, rem_size)
        .control_height
        .as_f32();
    metrics.action_width *= scale;
    metrics.header_gap *= scale;
    metrics.header_padding_x *= scale;
    metrics.header_padding_y *= scale;
    metrics.row_height *= scale;
    metrics.group_header_height *= scale;
    metrics.tree_gap *= scale;
    metrics.section_gap *= scale;
    metrics.list_padding_x *= scale;
    metrics.list_padding_bottom *= scale;
    metrics.row_padding_x *= scale;
    metrics.row_gap *= scale;
    metrics.icon_size *= scale;
    metrics.child_indent *= scale;
    metrics
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HostNavigationEvent {
    CreateLocalProfileRequested {
        group_id: Option<String>,
    },
    LocalProfileSelected {
        profile_id: String,
    },
    LocalProfileConnectRequested {
        profile_id: String,
        new_tab: bool,
    },
    EditLocalProfileRequested {
        profile_id: String,
    },
    CopyLocalProfileRequested {
        profile_id: String,
    },
    DeleteLocalProfileRequested {
        profile_id: String,
    },
    HostSelected {
        host_id: HostId,
    },
    EditHostRequested {
        host_id: HostId,
    },
    CopyHostRequested {
        host_id: HostId,
    },
    CopyHostAsSshRequested {
        host_id: HostId,
    },
    DeleteHostRequested {
        host_id: HostId,
    },
    ConnectRequested {
        host_id: HostId,
        /// Chosen in the menu, so a tab that is already open does not matter.
        new_tab: bool,
    },
    OpenSftpRequested {
        host_id: HostId,
    },
    CreateSftpTransferTabRequested {
        host_id: HostId,
    },
    PinnedContainerSelected {
        stable_id: String,
    },
    PinnedContainerOpenRequested {
        stable_id: String,
    },
    PinnedContainerRemoveRequested {
        stable_id: String,
    },
    PinnedContainerDetailsRequested {
        stable_id: String,
    },
    PinnedContainerFilesRequested {
        stable_id: String,
    },
    OpenSftpWorkbenchRequested,
    CreateHostRequested {
        group_id: Option<String>,
        group_explicit: bool,
    },
    CreateGroupRequested,
    RenameGroupRequested {
        group_id: String,
    },
    DeleteGroupRequested {
        group_id: String,
    },
    ImportSshConfigRequested,
    SerialPortSpeedChosen {
        port: String,
        speed: u32,
    },
    /// Neighbours in the order set with the mouse; it is kept in the settings.
    OrderChanged {
        ids: Vec<String>,
    },
    /// The group of serial ports or of phones; it is kept in the settings.
    DeviceGroupPinRequested {
        serial_ports: bool,
        pinned: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SavedNavigationTarget {
    Host(HostId),
    LocalProfile(String),
}

fn apply_saved_navigation_target(
    selected_host: &mut Option<HostId>,
    selected_profile: &mut Option<String>,
    target: SavedNavigationTarget,
) {
    match target {
        SavedNavigationTarget::Host(host_id) => {
            *selected_host = Some(host_id);
            *selected_profile = None;
        }
        SavedNavigationTarget::LocalProfile(profile_id) => {
            *selected_host = None;
            *selected_profile = Some(profile_id);
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostSessionStatus {
    Opening,
    Ready,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostSessionProjection {
    pub host_id: HostId,
    pub status: HostSessionStatus,
}

#[derive(Clone, Copy)]
enum HostAction {
    Edit,
    Copy,
    CopyAsSsh,
    Delete,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct HostContextMenuActions {
    show_primary: bool,
    show_open_files: bool,
    show_transfer_tab: bool,
}

#[derive(Clone, Copy)]
enum LocalProfileAction {
    Edit,
    Copy,
    Delete,
}

#[derive(Clone, Copy)]
enum GroupAction {
    CreateHost,
    Rename,
    Delete,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HostNavigationDrag {
    source_navigation: gpui_kit::EntityId,
    host_id: HostId,
    revision: ConfigRevision,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HostGroupDrag {
    source_navigation: gpui_kit::EntityId,
    group_id: String,
    pinned: bool,
}

/// Where the dragged row or group would land.
#[derive(Clone, Debug, Eq, PartialEq)]
struct DropPlace {
    target: String,
    after: bool,
}

#[derive(Clone, Copy)]
struct HostMoveSnapshot<'a> {
    group_id: Option<&'a str>,
    revision: &'a ConfigRevision,
    local: bool,
}

struct PendingHostMove {
    host_id: HostId,
    destination: Option<String>,
    destination_name: String,
    phase: HostMovePhase,
}

enum HostMovePhase {
    Saving,
    AwaitingReadback(dustterm_application::AppResult<()>),
}

pub struct HostNavigation {
    pub(super) hosts: HostManagementService,
    profiles: Option<ProfileService>,
    pub(super) executor: ApplicationTaskExecutor,
    recovery: ConfigurationRecoveryState,
    density: InterfaceDensity,
    search: String,
    search_input: Entity<InputState>,
    _search_subscription: Subscription,
    pub(super) rows: Vec<ManagedHost>,
    profile_rows: Vec<VersionedProfile>,
    default_profile_name: Option<gpui_kit::SharedString>,
    default_profile_task: Option<Task<()>>,
    groups: Vec<HostGroup>,
    group_revision: Option<ConfigRevision>,
    pub(super) selected_host: Option<HostId>,
    pub(super) selected_profile: Option<String>,
    pinned_containers: Vec<WorkspacePinnedContainer>,
    selected_machine_id: Option<String>,
    session_projection: HashMap<HostId, HostSessionStatus>,
    /// Hosts, local profiles, phones and pinned containers that have an open tab.
    /// Serial ports are listed by their key, because several rows can mean one port.
    open_tabs: HashSet<String>,
    /// Keys of serial ports that a tab is connected to.
    connected_ports: HashSet<String>,
    open_tab_icon: Option<gpui_kit::assets::IconName>,
    pub(super) reachability: HostReachabilityState,
    pub(super) serial_ports: SerialPortGroup,
    pub(super) android: AndroidGroup,
    pub(super) serial_lamps: SerialLamps,
    pub(super) data_rates: DataRates,
    collapsed_groups: HashSet<String>,
    search_collapsed_groups: HashSet<String>,
    group_state_initialized: bool,
    restored_navigation_state: Option<HostNavigationWindowState>,
    pending_restored_scroll: Option<i32>,
    reveal_saved_target: bool,
    pending_host_move: Option<PendingHostMove>,
    pending_group_pins: HashSet<String>,
    last_open_request: Option<(HostId, Instant)>,
    pub(super) feedback: Option<NavigationFeedback>,
    loading: bool,
    status: Option<String>,
    status_dismissed: bool,
    reload_pending: bool,
    catalog_generation: u64,
    configuration_changes: Option<ConfigurationChangeService>,
    configuration_watch_cancellation: CancellationToken,
    configuration_watch_started: bool,
    host_tree_scroll_handle: ScrollHandle,
    search_tree_scroll_handle: ScrollHandle,
    active_host_drag: Option<HostNavigationDrag>,
    active_group_drag: Option<HostGroupDrag>,
    drop_place: Option<DropPlace>,
    /// Places set with the mouse, by id.
    order: HashMap<String, usize>,
    host_drag_task: Option<Task<()>>,
    host_drag_generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct NavigationFeedback {
    pub(super) message: String,
    pub(super) is_error: bool,
}

impl EventEmitter<HostNavigationEvent> for HostNavigation {}

impl HostNavigation {
    pub fn new(
        hosts: HostManagementService,
        profiles: Option<ProfileService>,
        executor: ApplicationTaskExecutor,
        recovery: ConfigurationRecoveryState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        super::ssh_config_import_dialog::register_navigation(window, cx);
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(crate::locale::text("Search")));
        let search_subscription = cx.subscribe(&search_input, |navigation, input, event, cx| {
            if matches!(event, InputEvent::Change) {
                let search = input.read(cx).value().to_string();
                if navigation.search != search {
                    navigation.search_collapsed_groups.clear();
                }
                if navigation.search.trim().is_empty() != search.trim().is_empty() {
                    navigation
                        .search_tree_scroll_handle
                        .set_offset(Point::default());
                }
                navigation.search = search;
                cx.notify();
            }
        });
        let mut navigation = Self {
            hosts,
            profiles,
            executor,
            recovery,
            density: InterfaceDensity::Compact,
            search: String::new(),
            search_input,
            _search_subscription: search_subscription,
            rows: Vec::new(),
            profile_rows: Vec::new(),
            default_profile_name: None,
            default_profile_task: None,
            groups: Vec::new(),
            group_revision: None,
            selected_host: None,
            selected_profile: None,
            pinned_containers: Vec::new(),
            selected_machine_id: None,
            session_projection: HashMap::new(),
            open_tabs: HashSet::new(),
            connected_ports: HashSet::new(),
            open_tab_icon: Some(gpui_kit::assets::IconName::AppWindow),
            reachability: HostReachabilityState::default(),
            serial_ports: SerialPortGroup::default(),
            android: AndroidGroup::default(),
            serial_lamps: SerialLamps::default(),
            data_rates: DataRates::default(),
            collapsed_groups: HashSet::new(),
            search_collapsed_groups: HashSet::new(),
            group_state_initialized: false,
            restored_navigation_state: None,
            pending_restored_scroll: None,
            reveal_saved_target: false,
            pending_host_move: None,
            pending_group_pins: HashSet::new(),
            last_open_request: None,
            feedback: None,
            loading: false,
            status: None,
            status_dismissed: false,
            reload_pending: false,
            catalog_generation: 0,
            configuration_changes: None,
            configuration_watch_cancellation: CancellationToken::new(),
            configuration_watch_started: false,
            host_tree_scroll_handle: ScrollHandle::new(),
            search_tree_scroll_handle: ScrollHandle::new(),
            active_host_drag: None,
            active_group_drag: None,
            drop_place: None,
            order: HashMap::new(),
            host_drag_task: None,
            host_drag_generation: 0,
        };
        navigation.reload(cx);
        navigation
    }

    pub fn refresh_locale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Search"), window, cx);
        });
        cx.notify();
    }

    pub fn set_interface_density(&mut self, density: InterfaceDensity, cx: &mut Context<Self>) {
        if self.density == density {
            return;
        }
        self.density = density;
        cx.notify();
    }

    pub fn with_configuration_changes(mut self, service: ConfigurationChangeService) -> Self {
        self.configuration_changes = Some(service);
        self
    }

    fn start_configuration_watch(&mut self, cx: &mut Context<Self>) {
        if self.configuration_watch_started {
            return;
        }
        let Some(service) = self.configuration_changes.clone() else {
            return;
        };
        self.configuration_watch_started = true;
        let mut subscription = service.subscribe();
        let cancellation = self.configuration_watch_cancellation.child_token();
        cx.spawn(async move |this, cx| {
            loop {
                match subscription.recv(cancellation.clone()).await {
                    ConfigurationChangeMessage::Changed(event) => {
                        let hosts_changed = event.full_rescan_required
                            || event
                                .relative_paths
                                .iter()
                                .any(|path| is_navigation_configuration_path(path));
                        let _ = this.update(cx, |navigation, cx| {
                            navigation.recovery = event.recovery_state;
                            if hosts_changed {
                                navigation.reload(cx);
                            } else {
                                cx.notify();
                            }
                        });
                    }
                    ConfigurationChangeMessage::RescanRequired => {
                        let recovery = service.recovery_state();
                        let _ = this.update(cx, |navigation, cx| {
                            navigation.recovery = recovery;
                            navigation.reload(cx);
                        });
                    }
                    ConfigurationChangeMessage::Cancelled | ConfigurationChangeMessage::Closed => {
                        break;
                    }
                }
            }
        })
        .detach();
    }

    fn host_move_snapshot(&self, host_id: &HostId) -> Option<HostMoveSnapshot<'_>> {
        if let Some(host) = self.rows.iter().find(|host| &host.id == host_id) {
            return Some(HostMoveSnapshot {
                group_id: host.group_id.as_deref(),
                revision: &host.revision,
                local: false,
            });
        }
        self.profile_rows
            .iter()
            .find(|row| row.profile.id == host_id.as_str())
            .map(|row| HostMoveSnapshot {
                group_id: row.profile.sidebar_group_id.as_deref(),
                revision: &row.revision,
                local: true,
            })
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            self.reload_pending = true;
            return;
        }
        self.loading = true;
        self.default_profile_task = None;
        self.default_profile_name = None;
        self.status_dismissed = false;
        let generation = self.catalog_generation;
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    let catalog = hosts.list_catalog().await?;
                    let groups = hosts.load_groups().await?;
                    Ok((catalog, groups))
                })
                .await;
            cx.update(|app| {
                let _ =
                    this.update(app, |navigation, cx| {
                        navigation.loading = false;
                        if generation != navigation.catalog_generation {
                            navigation.reload_pending = true;
                        } else {
                            match result {
                                Ok((catalog, groups)) => {
                                    navigation.rows = catalog.hosts;
                                    navigation.reconcile_groups(groups.groups);
                                    navigation.group_revision = groups.revision;
                                    navigation.status = None;
                                    navigation.profile_rows = catalog
                                        .local_hosts
                                        .into_iter()
                                        .map(|host| {
                                            super::local_hosts::local_host_projection(
                                                host,
                                                Default::default(),
                                            )
                                        })
                                        .collect();
                                    navigation.reveal_saved_group();
                                    if navigation.selected_host.as_ref().is_some_and(|selected| {
                                        navigation.host(selected).is_none()
                                    }) {
                                        navigation.selected_host = None;
                                    }
                                    if navigation.selected_profile.as_ref().is_some_and(
                                        |selected| {
                                            !navigation
                                                .profile_rows
                                                .iter()
                                                .any(|row| &row.profile.id == selected)
                                        },
                                    ) {
                                        navigation.selected_profile = None;
                                    }
                                    navigation.finish_host_move_readback();
                                    if !navigation.reload_pending {
                                        navigation.load_default_profile_name(cx);
                                    }
                                }
                                Err(error) => navigation.status = Some(load_error_message(&error)),
                            }
                        }
                        cx.notify();
                        if navigation.reload_pending {
                            navigation.reload_pending = false;
                            navigation.reload(cx);
                        }
                    });
            });
        })
        .detach();
        cx.notify();
    }

    fn load_default_profile_name(&mut self, cx: &mut Context<Self>) {
        let Some(profiles) = self.profiles.clone() else {
            return;
        };
        let executor = self.executor.clone();
        self.default_profile_task = Some(cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move { profiles.list_profiles().await })
                .await;
            match result {
                Ok(profiles) => {
                    let _ = this.update(cx, |navigation, cx| {
                        navigation.default_profile_name = unique_default_profile_name(&profiles);
                        cx.notify();
                    });
                }
                Err(error) => {
                    tracing::warn!(code = ?error.public_code(), "Reading the default terminal template name failed")
                }
            }
        }));
    }

    fn finish_host_move_readback(&mut self) {
        let Some(pending) = self.pending_host_move.take() else {
            return;
        };
        let HostMovePhase::AwaitingReadback(save_result) = pending.phase else {
            self.pending_host_move = Some(pending);
            return;
        };
        let at_destination = self
            .host_move_snapshot(&pending.host_id)
            .is_some_and(|snapshot| snapshot.group_id == pending.destination.as_deref());
        let confirmed = save_result.is_ok();
        let message = match save_result {
            Ok(()) if at_destination => {
                crate::locale::text(format!("Host moved to ‘{}’.", pending.destination_name))
                    .to_string()
            }
            Ok(()) => {
                crate::locale::text("The host changed after the move. Check its current location.")
                    .to_string()
            }
            Err(error)
                if error.public_code() == dustterm_application::PublicErrorCode::OutcomeUnknown
                    && at_destination =>
            {
                self.feedback = Some(NavigationFeedback {
                    message: crate::locale::text(format!(
                        "Current location verified: {}",
                        pending.destination_name
                    ))
                    .to_string(),
                    is_error: false,
                });
                return;
            }
            Err(error) => {
                self.feedback = Some(NavigationFeedback {
                    message: crate::locale::static_text(error.public_message()).to_owned(),
                    is_error: true,
                });
                return;
            }
        };
        let is_error = !confirmed || !at_destination;
        self.feedback = Some(NavigationFeedback { message, is_error });
    }

    pub fn display_name_for(&self, host_id: &HostId) -> Option<gpui_kit::SharedString> {
        self.host(host_id)
            .map(|host| host.name.clone())
            .or_else(|| serial_port_name(host_id))
            .map(Into::into)
    }

    /// The icon chosen for a saved host, by the identifier of a remote or of a local host.
    pub(crate) fn chosen_icon(&self, host: &str) -> Option<gpui_kit::assets::IconName> {
        let remote = self.rows.iter().find(|row| row.id.as_str() == host);
        let name = match remote {
            Some(row) => row.icon.as_deref(),
            None => self
                .profile_rows
                .iter()
                .find(|row| row.profile.id == host)
                .and_then(|row| row.profile.icon.as_deref()),
        };
        super::host_icon_select::chosen_icon(name).or_else(|| {
            android_device_serial(host).map(|_| gpui_kit::assets::IconName::Smartphone)
        })
    }

    pub fn display_names(&self) -> HashMap<HostId, gpui_kit::SharedString> {
        self.rows
            .iter()
            .chain(self.serial_ports.hosts())
            .map(|host| (host.id.clone(), host.name.clone().into()))
            .collect()
    }

    pub(crate) fn endpoint_subtitles(&self) -> HashMap<HostId, gpui_kit::SharedString> {
        self.rows
            .iter()
            .chain(self.serial_ports.hosts())
            .map(|host| {
                let protocol = host_protocol_label(host.protocol);
                (
                    host.id.clone(),
                    format!("{} · {protocol}", host_endpoint_label(host)).into(),
                )
            })
            .collect()
    }

    pub fn display_profile_name_for(&self, profile_id: &str) -> Option<gpui_kit::SharedString> {
        self.profile_rows
            .iter()
            .find(|row| row.profile.id == profile_id)
            .map(|row| row.profile.name.clone().into())
            .or_else(|| self.android.name_of(profile_id))
    }

    pub fn display_default_profile_name(&self) -> Option<gpui_kit::SharedString> {
        if self.loading {
            return None;
        }
        self.default_profile_name.clone()
    }

    pub(crate) fn split_target_options(&self, query: &str) -> Vec<WorkspaceSplitTargetOption> {
        let ports = self.serial_ports.filtered(query).into_iter().map(|mut port| {
            port.group_id = Some(SERIAL_GROUP_ID.to_owned());
            port
        });
        let mut options = ports
            .chain(split_target_hosts(&self.rows, &self.groups, query))
            .filter_map(|host| {
                let (target, protocol_label) = match host.protocol {
                    RemoteProtocol::Ssh => (
                        WorkspaceTargetRef::Ssh {
                            host_id: host.id.clone(),
                        },
                        "SSH",
                    ),
                    RemoteProtocol::Telnet => (
                        WorkspaceTargetRef::Telnet {
                            host_id: host.id.clone(),
                        },
                        "Telnet",
                    ),
                    RemoteProtocol::Serial => (
                        WorkspaceTargetRef::Serial {
                            host_id: host.id.clone(),
                        },
                        "Serial port",
                    ),
                    RemoteProtocol::Sftp => return None,
                };
                Some(WorkspaceSplitTargetOption {
                    target,
                    detail: Some(format!("{protocol_label} · {}", host_endpoint_label(&host))),
                    title: host.name,
                    group_id: host.group_id,
                })
            })
            .collect::<Vec<_>>();
        options.extend(
            filtered_profiles(&self.profile_rows, &self.groups, query)
                .into_iter()
                .map(|row| WorkspaceSplitTargetOption {
                    target: WorkspaceTargetRef::Local {
                        profile_id: Some(row.profile.id.clone()),
                    },
                    title: row.profile.name,
                    detail: Some(row.profile.shell),
                    group_id: row.profile.sidebar_group_id,
                }),
        );
        options.extend(self.android.split_targets(query));
        options
    }

    pub(crate) fn split_target_groups(&self) -> Vec<HostGroup> {
        let serial = (!self.serial_ports.hosts().is_empty()).then(|| self.serial_ports.as_group());
        self.with_device_groups(
            serial,
            self.android.as_group(),
            self.groups.clone(),
            |group| &group.id,
        )
    }

    /// Pinned groups come first. The order set with the mouse holds among the pinned ones and
    /// among the others; without it, groups of devices stand above or below the saved ones.
    fn with_device_groups<T>(
        &self,
        serial_ports: Option<T>,
        phones: Option<T>,
        saved: Vec<T>,
        id_of: impl Fn(&T) -> &str,
    ) -> Vec<T> {
        let (serial_above, serial_below) = if self.serial_ports.pinned() {
            (serial_ports, None)
        } else {
            (None, serial_ports)
        };
        let (phones_above, phones_below) = if self.android.pinned() {
            (phones, None)
        } else {
            (None, phones)
        };
        let mut groups = serial_above
            .into_iter()
            .chain(phones_above)
            .chain(saved)
            .chain(serial_below)
            .chain(phones_below)
            .collect::<Vec<_>>();
        groups.sort_by_key(|group| {
            let id = id_of(group);
            (!self.is_pinned(id), place_of(&self.order, id))
        });
        groups
    }

    pub(crate) fn split_target_loading(&self) -> bool {
        self.loading
    }

    pub(crate) fn split_target_status(&self) -> Option<String> {
        self.status.clone()
    }

    fn request_local_profile(&mut self, profile_id: String, new_tab: bool, cx: &mut Context<Self>) {
        if !self
            .profile_rows
            .iter()
            .any(|row| row.profile.id == profile_id)
        {
            self.status = Some(
                crate::locale::text("This local host no longer exists. Refresh the list.")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        cx.emit(HostNavigationEvent::LocalProfileConnectRequested { profile_id, new_tab });
    }

    fn select_local_profile(&mut self, profile_id: String, cx: &mut Context<Self>) {
        if !self
            .profile_rows
            .iter()
            .any(|row| row.profile.id == profile_id)
        {
            return;
        }
        self.selected_profile = Some(profile_id.clone());
        self.selected_host = None;
        self.feedback = None;
        cx.emit(HostNavigationEvent::LocalProfileSelected { profile_id });
        cx.notify();
    }

    fn select_pinned_container(&mut self, stable_id: String, cx: &mut Context<Self>) {
        if !self
            .pinned_containers
            .iter()
            .any(|container| container.stable_id() == stable_id)
        {
            return;
        }
        self.selected_machine_id = Some(stable_id.clone());
        self.selected_host = None;
        self.selected_profile = None;
        cx.emit(HostNavigationEvent::PinnedContainerSelected { stable_id });
        cx.notify();
    }

    fn request_open_pinned_container(&mut self, stable_id: String, cx: &mut Context<Self>) {
        if !self
            .pinned_containers
            .iter()
            .any(|container| container.stable_id() == stable_id)
        {
            return;
        }
        self.selected_machine_id = Some(stable_id.clone());
        self.selected_host = None;
        self.selected_profile = None;
        cx.emit(HostNavigationEvent::PinnedContainerOpenRequested { stable_id });
        cx.notify();
    }

    fn request_pinned_container_details(&mut self, stable_id: String, cx: &mut Context<Self>) {
        if self
            .pinned_containers
            .iter()
            .any(|container| container.stable_id() == stable_id)
        {
            cx.emit(HostNavigationEvent::PinnedContainerDetailsRequested { stable_id });
        }
    }

    fn request_pinned_container_files(&mut self, stable_id: String, cx: &mut Context<Self>) {
        if self
            .pinned_containers
            .iter()
            .any(|container| container.stable_id() == stable_id)
        {
            cx.emit(HostNavigationEvent::PinnedContainerFilesRequested { stable_id });
        }
    }

    fn request_remove_pinned_container(&mut self, stable_id: String, cx: &mut Context<Self>) {
        if self
            .pinned_containers
            .iter()
            .any(|container| container.stable_id() == stable_id)
        {
            cx.emit(HostNavigationEvent::PinnedContainerRemoveRequested { stable_id });
        }
    }

    fn request_create_host(
        &mut self,
        group_id: Option<String>,
        group_explicit: bool,
        cx: &mut Context<Self>,
    ) {
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "Configuration is read-only during recovery; a connection cannot be added.",
                )
                .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        if group_id
            .as_ref()
            .is_some_and(|id| !self.groups.iter().any(|group| &group.id == id))
        {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text("The group changed. Refresh and try again.")
                    .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        cx.emit(HostNavigationEvent::CreateHostRequested {
            group_id,
            group_explicit,
        });
    }

    fn request_create_local_profile(&mut self, group_id: Option<String>, cx: &mut Context<Self>) {
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.status = Some(
                crate::locale::text(
                    "Configuration is read-only during recovery; a local host cannot be created.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        if group_id
            .as_ref()
            .is_some_and(|id| !self.groups.iter().any(|group| &group.id == id))
        {
            self.status =
                Some(crate::locale::text("The group changed. Refresh and try again.").to_string());
            cx.notify();
            return;
        }
        cx.emit(HostNavigationEvent::CreateLocalProfileRequested { group_id });
    }

    fn request_local_profile_action(
        &mut self,
        profile_id: String,
        action: LocalProfileAction,
        cx: &mut Context<Self>,
    ) {
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "Local hosts are view-only during configuration recovery.",
                )
                .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        if !self
            .profile_rows
            .iter()
            .any(|row| row.profile.id == profile_id)
        {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "This local host no longer exists. Refresh the list and try again.",
                )
                .to_string(),
                is_error: true,
            });
            self.reload(cx);
            cx.notify();
            return;
        }
        cx.emit(local_profile_action_event(profile_id, action));
    }

    pub fn set_session_projection(
        &mut self,
        projection: Vec<HostSessionProjection>,
        cx: &mut Context<Self>,
    ) {
        let mut next: HashMap<HostId, HostSessionStatus> = HashMap::new();
        for item in projection {
            next.entry(item.host_id)
                .and_modify(|status| *status = merge_session_status(*status, item.status))
                .or_insert(item.status);
        }
        if self.session_projection == next {
            return;
        }
        self.session_projection = next;
        self.reachability.check_again();
        cx.notify();
    }

    pub(crate) fn set_open_tabs(
        &mut self,
        open: HashSet<String>,
        connected_ports: HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        if self.open_tabs != open || self.connected_ports != connected_ports {
            self.open_tabs = open;
            self.connected_ports = connected_ports;
            cx.notify();
        }
    }

    pub(crate) fn set_open_tab_icon(&mut self, name: &str, cx: &mut Context<Self>) {
        let icon = super::host_icon_select::chosen_icon(Some(name));
        if self.open_tab_icon != icon {
            self.open_tab_icon = icon;
            cx.notify();
        }
    }

    /// The icon of a row that has an open tab.
    pub(super) fn open_tab_icon(&self, id: &str) -> Option<gpui_kit::assets::IconName> {
        self.open_tab_icon.filter(|_| self.open_tabs.contains(id))
    }

    pub(crate) fn set_pinned_container_projection(
        &mut self,
        pinned_containers: Vec<WorkspacePinnedContainer>,
        selected_machine_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.pinned_containers == pinned_containers
            && self.selected_machine_id == selected_machine_id
        {
            return;
        }
        self.pinned_containers = pinned_containers;
        self.selected_machine_id = selected_machine_id;
        cx.notify();
    }

    pub(crate) fn ssh_host_group_id(&self, host_id: &HostId) -> Option<Option<String>> {
        self.rows
            .iter()
            .find(|host| &host.id == host_id && host.protocol == RemoteProtocol::Ssh)
            .map(|host| host.group_id.clone())
    }

    fn select_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        self.selected_host = Some(host_id.clone());
        self.selected_profile = None;
        self.feedback = None;
        cx.emit(HostNavigationEvent::HostSelected { host_id });
        cx.notify();
    }

    pub(crate) fn select_host_in_list(
        &mut self,
        host_id: &HostId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.host(host_id).is_none() {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "This host no longer exists. Refresh the list and try again.",
                )
                .to_string(),
                is_error: true,
            });
            self.reload(cx);
            cx.notify();
            return false;
        }
        if let Some(group_id) = self
            .rows
            .iter()
            .find(|host| &host.id == host_id)
            .and_then(|host| host.group_id.as_ref())
        {
            self.collapsed_groups.remove(group_id);
            self.search_collapsed_groups.remove(group_id);
        }
        self.select_host(host_id.clone(), cx);
        true
    }

    pub(crate) fn select_saved_host(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        self.reveal_saved_target = true;
        apply_saved_navigation_target(
            &mut self.selected_host,
            &mut self.selected_profile,
            SavedNavigationTarget::Host(host_id),
        );
        self.feedback = None;
        self.reload(cx);
        cx.notify();
    }

    pub(crate) fn select_saved_profile(&mut self, profile_id: String, cx: &mut Context<Self>) {
        self.reveal_saved_target = true;
        apply_saved_navigation_target(
            &mut self.selected_host,
            &mut self.selected_profile,
            SavedNavigationTarget::LocalProfile(profile_id),
        );
        self.feedback = None;
        self.reload(cx);
        cx.notify();
    }

    fn request_connect(&mut self, host_id: HostId, new_tab: bool, cx: &mut Context<Self>) {
        let Some(host) = self.host(&host_id) else {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "This host no longer exists. Refresh the list and try again.",
                )
                .to_string(),
                is_error: true,
            });
            self.reload(cx);
            cx.notify();
            return;
        };
        let protocol = host.protocol;
        match primary_host_action(protocol) {
            HostPrimaryAction::Connect => {
                self.select_host(host_id.clone(), cx);
                cx.emit(HostNavigationEvent::ConnectRequested { host_id, new_tab });
            }
            HostPrimaryAction::OpenSftp => self.request_open_sftp(host_id, cx),
        }
    }

    fn request_open_sftp(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        if !self.ensure_host_sftp_available(&host_id, cx) {
            return;
        }
        if self.suppress_duplicate_open(&host_id) {
            return;
        }
        self.select_host(host_id.clone(), cx);
        cx.emit(HostNavigationEvent::OpenSftpRequested { host_id });
    }

    fn request_create_sftp_transfer_tab(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        if !self.ensure_host_sftp_available(&host_id, cx) {
            return;
        }
        if self.suppress_duplicate_open(&host_id) {
            return;
        }
        self.select_host(host_id.clone(), cx);
        cx.emit(HostNavigationEvent::CreateSftpTransferTabRequested { host_id });
    }

    fn ensure_host_sftp_available(&mut self, host_id: &HostId, cx: &mut Context<Self>) -> bool {
        let Some(host) = self.rows.iter().find(|host| &host.id == host_id) else {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "This host no longer exists; no SFTP action was performed.",
                )
                .to_string(),
                is_error: true,
            });
            self.reload(cx);
            cx.notify();
            return false;
        };
        if host_context_menu_actions(host).show_transfer_tab {
            return true;
        }

        self.feedback = Some(NavigationFeedback {
            message: if matches!(host.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp) {
                crate::locale::text(
                    "SFTP is disabled for this host. Enable it in file transfer settings.",
                )
            } else {
                crate::locale::text("This protocol does not support SFTP.")
            }
            .to_string(),
            is_error: true,
        });
        cx.notify();
        false
    }

    fn suppress_duplicate_open(&mut self, host_id: &HostId) -> bool {
        if self
            .last_open_request
            .as_ref()
            .is_some_and(|(last_id, at)| last_id == host_id && at.elapsed() < DUPLICATE_OPEN_GUARD)
        {
            return true;
        }
        self.last_open_request = Some((host_id.clone(), Instant::now()));
        false
    }

    fn request_host_action(&mut self, host_id: HostId, action: HostAction, cx: &mut Context<Self>) {
        self.select_host(host_id.clone(), cx);
        let event = match action {
            HostAction::Edit => HostNavigationEvent::EditHostRequested { host_id },
            HostAction::Copy => HostNavigationEvent::CopyHostRequested { host_id },
            HostAction::CopyAsSsh => {
                if !self
                    .rows
                    .iter()
                    .any(|host| host.id == host_id && host.protocol == RemoteProtocol::Sftp)
                {
                    return;
                }
                HostNavigationEvent::CopyHostAsSshRequested { host_id }
            }
            HostAction::Delete => HostNavigationEvent::DeleteHostRequested { host_id },
        };
        cx.emit(event);
    }

    fn request_group_action(
        &mut self,
        group_id: String,
        action: GroupAction,
        cx: &mut Context<Self>,
    ) {
        if !self.groups.iter().any(|group| group.id == group_id) {
            return;
        }
        let event = match action {
            GroupAction::CreateHost => HostNavigationEvent::CreateHostRequested {
                group_id: Some(group_id),
                group_explicit: true,
            },
            GroupAction::Rename => HostNavigationEvent::RenameGroupRequested { group_id },
            GroupAction::Delete => HostNavigationEvent::DeleteGroupRequested { group_id },
        };
        cx.emit(event);
    }

    fn request_group_pin(&mut self, group_id: String, pinned: bool, cx: &mut Context<Self>) {
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "Groups cannot be pinned during read-only configuration recovery.",
                )
                .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        if self.pending_group_pins.contains(&group_id) {
            return;
        }
        let Some(group) = self
            .groups
            .iter()
            .find(|group| group.id == group_id)
            .cloned()
        else {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "This group no longer exists. Refresh the list and try again.",
                )
                .to_string(),
                is_error: true,
            });
            self.reload(cx);
            cx.notify();
            return;
        };
        let Some(sort_order) = group_sort_order_after_pin(&self.groups, &group_id, pinned) else {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "The group sort order reached its limit and cannot be changed.",
                )
                .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        };
        if sort_order == group.sort_order {
            return;
        }
        let Some(expected_revision) = self.group_revision.clone() else {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "The group revision is unavailable. Refresh the list and try again.",
                )
                .to_string(),
                is_error: true,
            });
            self.reload(cx);
            cx.notify();
            return;
        };

        self.pending_group_pins.insert(group_id.clone());
        self.feedback = None;
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        let draft = HostGroupDraft {
            id: Some(group.id.clone()),
            name: group.name.clone(),
            icon: group.icon.clone(),
            sort_order,
        };
        let group_name = group.name;
        cx.spawn(async move |this, cx| {
            let execution_result = executor
                .run(move |_| async move {
                    let saved = hosts.save_group(draft, Some(expected_revision)).await;
                    let readback = hosts.load_groups().await;
                    Ok((saved, readback))
                })
                .await;
            let _ = this.update(cx, |navigation, cx| {
                navigation.pending_group_pins.remove(&group_id);
                match execution_result {
                    Ok((save_result, readback_result)) => match readback_result {
                        Ok(snapshot) => {
                            let persisted = snapshot
                                .groups
                                .iter()
                                .find(|group| group.id == group_id)
                                .is_some_and(|group| is_group_pinned(group.sort_order) == pinned);
                            navigation.groups = snapshot.groups;
                            navigation.group_revision = snapshot.revision;
                            navigation.feedback = Some(if persisted {
                                NavigationFeedback {
                                    message: if pinned {
                                        crate::locale::text(
                                            format!("‘{group_name}’ is pinned."),
                                        )
                                    } else {
                                        crate::locale::text(
                                            format!("‘{group_name}’ is unpinned."),
                                        )
                                    }
                                    .to_string(),
                                    is_error: false,
                                }
                            } else {
                                NavigationFeedback {
                                    message: save_result.err().map_or_else(
                                        || crate::locale::text(
                                            "The pin state could not be confirmed. Refresh and try again.",
                                        ).to_string(),
                                        |error| crate::locale::static_text(error.public_message()).to_owned(),
                                    ),
                                    is_error: true,
                                }
                            });
                        }
                        Err(readback_error) => {
                            let message = save_result
                                .err()
                                .map(|error| crate::locale::static_text(error.public_message()).to_owned())
                                .unwrap_or_else(|| load_error_message(&readback_error));
                            navigation.feedback = Some(NavigationFeedback {
                                message,
                                is_error: true,
                            });
                            navigation.reload(cx);
                        }
                    },
                    Err(error) => {
                        let public_message = crate::locale::static_text(error.public_message()).to_owned();
                        navigation.feedback = Some(NavigationFeedback {
                            message: crate::locale::text(
                                format!("The group pin result is unknown: {public_message}"),
                            )
                            .to_string(),
                            is_error: true,
                        });
                        navigation.reload(cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn request_copy_host_address(&mut self, host_id: HostId, cx: &mut Context<Self>) {
        let Some(host) = self.rows.iter().find(|host| host.id == host_id) else {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "This host no longer exists. Refresh the list and try again.",
                )
                .to_string(),
                is_error: true,
            });
            self.reload(cx);
            cx.notify();
            return;
        };
        if host.protocol == RemoteProtocol::Serial || host.endpoint.host.trim().is_empty() {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text("This host has no network address to copy.")
                    .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        let address = host.endpoint.host.trim().to_owned();
        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(address));
        self.feedback = Some(NavigationFeedback {
            message: crate::locale::text("Host address copied.").to_string(),
            is_error: false,
        });
        cx.notify();
    }

    fn begin_host_drag(
        &mut self,
        drag: HostNavigationDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_host_drag();
        self.active_host_drag = Some(drag);
        self.watch_drag(window, cx);
    }

    fn begin_group_drag(
        &mut self,
        drag: HostGroupDrag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_host_drag();
        self.active_group_drag = Some(drag);
        self.watch_drag(window, cx);
    }

    fn drag_is_current(&self) -> bool {
        self.recovery.mode != ConfigurationMode::ReadOnlyRecovery
            && match (&self.active_host_drag, &self.active_group_drag) {
                (Some(drag), _) => self
                    .host_move_snapshot(&drag.host_id)
                    .is_some_and(|snapshot| snapshot.revision == &drag.revision),
                (None, Some(drag)) => self.is_pinned(&drag.group_id) == drag.pinned,
                (None, None) => false,
            }
    }

    /// Scrolls the list at its edges, and ends the drag when its source has changed.
    fn watch_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_place = None;
        self.host_drag_generation = self.host_drag_generation.wrapping_add(1).max(1);
        let generation = self.host_drag_generation;
        let scroll_handle = if self.search.trim().is_empty() {
            self.host_tree_scroll_handle.clone()
        } else {
            self.search_tree_scroll_handle.clone()
        };
        let mut window_context = window.to_async(cx);
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
                let pointer = window_context
                    .update(|window, app| app.has_active_drag().then(|| window.mouse_position()))
                    .ok()
                    .flatten();
                let source_is_current = this
                    .update(cx, |navigation, _| {
                        navigation.host_drag_generation == generation
                            && navigation.drag_is_current()
                    })
                    .unwrap_or(false);
                if !source_is_current {
                    let _ = window_context.update(|window, app| {
                        if app.has_active_drag() {
                            app.stop_active_drag(window);
                        }
                    });
                    break;
                }
                let Some(pointer) = pointer else {
                    break;
                };
                if let Some(next_offset) = next_host_drag_scroll_offset(
                    pointer,
                    scroll_handle.bounds(),
                    scroll_handle.offset(),
                    scroll_handle.max_offset(),
                ) {
                    scroll_handle.set_offset(next_offset);
                    let _ = this.update(cx, |navigation, cx| {
                        if navigation.host_drag_generation == generation {
                            cx.notify();
                        }
                    });
                }
            }
            let _ = this.update(cx, |navigation, cx| {
                if navigation.host_drag_generation == generation {
                    navigation.stop_host_drag();
                    cx.notify();
                }
            });
        });
        self.host_drag_task = Some(task);
    }

    fn stop_host_drag(&mut self) {
        self.host_drag_generation = self.host_drag_generation.wrapping_add(1).max(1);
        self.host_drag_task = None;
        self.active_host_drag = None;
        self.active_group_drag = None;
        // The place stays: a release of the button ends the drag before the row gets the drop.
    }

    pub(crate) fn set_host_list_order(&mut self, order: &[String], cx: &mut Context<Self>) {
        let order = order.iter().cloned().zip(0..).collect();
        if self.order != order {
            self.order = order;
            cx.notify();
        }
    }

    fn is_pinned(&self, group_id: &str) -> bool {
        match group_id {
            SERIAL_GROUP_ID => self.serial_ports.pinned(),
            ANDROID_GROUP_ID => self.android.pinned(),
            _ => self
                .groups
                .iter()
                .any(|group| group.id == group_id && is_group_pinned(group.sort_order)),
        }
    }

    /// A filtered list shows only some neighbours, so their order cannot be changed there.
    fn can_reorder(&self) -> bool {
        self.search.trim().is_empty()
            && self.recovery.mode != ConfigurationMode::ReadOnlyRecovery
            && !self.loading
            && self.status.is_none()
            && self.pending_host_move.is_none()
    }

    fn show_drop_place(
        &mut self,
        target: &str,
        pointer: Point<Pixels>,
        bounds: Bounds<Pixels>,
        allowed: bool,
        cx: &mut Context<Self>,
    ) {
        let place = (allowed && self.can_reorder() && bounds.contains(&pointer)).then(|| DropPlace {
            target: target.to_owned(),
            after: pointer.y > bounds.center().y,
        });
        let shown_here = self.drop_place.as_ref().is_some_and(|place| place.target == target);
        if (place.is_some() || shown_here) && self.drop_place != place {
            self.drop_place = place;
            cx.notify();
        }
    }

    fn drop_line(&self, target: &str, theme: ThemeTokens) -> Option<gpui_kit::Div> {
        if self.active_host_drag.is_none() && self.active_group_drag.is_none() {
            return None;
        }
        let place = self.drop_place.as_ref().filter(|place| place.target == target)?;
        let line = div()
            .absolute()
            .left_0()
            .right_0()
            .h(px(2.))
            .rounded_full()
            .bg(theme.accent);
        Some(if place.after { line.bottom_0() } else { line.top_0() })
    }

    /// Hosts and local terminals of a group in the order of the list.
    fn row_ids(&self, group: Option<&str>) -> Vec<String> {
        let inside = |id: Option<&str>| {
            effective_navigation_group(id, &self.groups).as_deref() == group
        };
        let hosts = self
            .rows
            .iter()
            .filter(|host| inside(host.group_id.as_deref()))
            .cloned()
            .collect::<Vec<_>>();
        let profiles = self
            .profile_rows
            .iter()
            .filter(|row| inside(row.profile.sidebar_group_id.as_deref()))
            .cloned()
            .collect::<Vec<_>>();
        group_navigation_items(&hosts, &profiles, &[], "", &self.order)
            .iter()
            .filter_map(|item| orderable_id(item).map(str::to_owned))
            .collect()
    }

    fn drop_host(
        &mut self,
        drag: &HostNavigationDrag,
        group: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let place = self.drop_place.take();
        self.stop_host_drag();
        cx.notify();
        if let Some(place) = place.filter(|_| self.can_reorder()) {
            let ids = self.row_ids(group.as_deref());
            self.place_beside(ids, drag.host_id.as_str(), &place, cx);
        }
        self.request_move_host(drag.host_id.clone(), group, drag.revision.clone(), cx);
    }

    fn drop_group(&mut self, drag: &HostGroupDrag, cx: &mut Context<Self>) {
        let place = self.drop_place.take();
        self.stop_host_drag();
        cx.notify();
        if let Some(place) = place.filter(|_| self.can_reorder()) {
            let ids = self.with_device_groups(
                Some(SERIAL_GROUP_ID.to_owned()),
                Some(ANDROID_GROUP_ID.to_owned()),
                navigation_group_ids(&self.groups),
                String::as_str,
            );
            self.place_beside(ids, &drag.group_id, &place, cx);
        }
    }

    fn place_beside(
        &mut self,
        ids: Vec<String>,
        moved: &str,
        place: &DropPlace,
        cx: &mut Context<Self>,
    ) {
        if let Some(ids) = placed_beside(ids, moved, place) {
            cx.emit(HostNavigationEvent::OrderChanged { ids });
        }
    }

    pub(crate) fn cancel_host_drag(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.active_host_drag.is_none() && self.active_group_drag.is_none() {
            return false;
        }
        if !cx.has_active_drag() {
            self.stop_host_drag();
            return false;
        }
        if !cx.stop_active_drag(window) {
            return false;
        }
        self.stop_host_drag();
        cx.notify();
        true
    }

    fn host_move_target_is_actionable(
        &self,
        drag: &HostNavigationDrag,
        destination: Option<&str>,
        navigation_id: gpui_kit::EntityId,
    ) -> bool {
        drag.source_navigation == navigation_id
            && self.recovery.mode != ConfigurationMode::ReadOnlyRecovery
            && self.pending_host_move.is_none()
            && !self.loading
            && self.status.is_none()
            && destination.is_none_or(|id| self.groups.iter().any(|group| group.id == id))
            && self
                .host_move_snapshot(&drag.host_id)
                .is_some_and(|snapshot| {
                    snapshot.revision == &drag.revision && snapshot.group_id != destination
                })
    }

    fn request_move_host(
        &mut self,
        host_id: HostId,
        destination: Option<String>,
        expected_revision: ConfigRevision,
        cx: &mut Context<Self>,
    ) {
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text("Hosts cannot be moved during read-only recovery.")
                    .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        if self.loading {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text("The host list is refreshing. Try again shortly.")
                    .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        if self.status.is_some() {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "The host list could not be read. Refresh and try again.",
                )
                .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        if self.pending_host_move.is_some() {
            return;
        }
        if destination
            .as_ref()
            .is_some_and(|id| !self.groups.iter().any(|group| &group.id == id))
        {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "The destination group changed. Refresh and try again.",
                )
                .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        let Some(snapshot) = self.host_move_snapshot(&host_id) else {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text("This host no longer exists. Refresh the list.")
                    .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        };
        if snapshot.revision != &expected_revision {
            self.feedback = Some(NavigationFeedback {
                message: crate::locale::text(
                    "The host configuration changed. Refresh and try again.",
                )
                .to_string(),
                is_error: true,
            });
            cx.notify();
            return;
        }
        if snapshot.group_id == destination.as_deref() {
            return;
        }
        let local = snapshot.local;
        let destination_name = destination.as_ref().map_or_else(
            || crate::locale::text("Ungrouped").to_string(),
            |id| {
                self.groups
                    .iter()
                    .find(|group| &group.id == id)
                    .map(|group| group.name.clone())
                    .unwrap_or_else(|| id.clone())
            },
        );
        if local {
            self.select_local_profile(host_id.as_str().to_owned(), cx);
        } else {
            self.select_host(host_id.clone(), cx);
        }
        self.pending_host_move = Some(PendingHostMove {
            host_id: host_id.clone(),
            destination: destination.clone(),
            destination_name,
            phase: HostMovePhase::Saving,
        });
        self.feedback = None;
        let hosts = self.hosts.clone();
        let executor = self.executor.clone();
        let request_host_id = host_id.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    hosts
                        .move_host_to_group(request_host_id, destination, expected_revision)
                        .await
                })
                .await;
            let _ = this.update(cx, |navigation, cx| {
                let matches_request =
                    navigation
                        .pending_host_move
                        .as_ref()
                        .is_some_and(|pending| {
                            pending.host_id == host_id
                                && matches!(pending.phase, HostMovePhase::Saving)
                        });
                if !matches_request {
                    return;
                }
                if let Some(pending) = navigation.pending_host_move.as_mut() {
                    pending.phase = HostMovePhase::AwaitingReadback(result);
                }
                navigation.catalog_generation =
                    navigation.catalog_generation.wrapping_add(1).max(1);
                navigation.reload(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn reconcile_groups(&mut self, groups: Vec<HostGroup>) {
        let previous = self
            .groups
            .iter()
            .map(|group| group.id.as_str())
            .collect::<HashSet<_>>();
        let current = groups
            .iter()
            .map(|group| group.id.as_str())
            .collect::<HashSet<_>>();
        if self.group_state_initialized {
            self.collapsed_groups
                .retain(|id| is_device_group(id) || current.contains(id.as_str()));
            self.collapsed_groups
                .extend(current.difference(&previous).map(|id| (*id).to_owned()));
        } else {
            self.collapsed_groups = if groups.len() == 1 {
                HashSet::new()
            } else {
                groups.iter().map(|group| group.id.clone()).collect()
            };
            self.group_state_initialized = true;
        }
        self.groups = groups;
        if let Some(state) = self.restored_navigation_state.take() {
            self.apply_window_state(state);
        }
    }

    fn apply_window_state(&mut self, state: HostNavigationWindowState) {
        let expanded = state.expanded_group_ids.into_iter().collect::<HashSet<_>>();
        self.collapsed_groups = self
            .groups
            .iter()
            .filter(|group| !expanded.contains(&group.id))
            .map(|group| group.id.clone())
            .chain(
                DEVICE_GROUPS
                    .iter()
                    .filter(|(_, collapsed)| expanded.contains(*collapsed))
                    .map(|(group, _)| (*group).to_owned()),
            )
            .collect();
        self.pending_restored_scroll = Some(state.scroll_offset.min(0));
    }

    pub(crate) fn restore_window_state(
        &mut self,
        state: Option<HostNavigationWindowState>,
        cx: &mut Context<Self>,
    ) {
        if let Some(state) = state {
            if self.group_state_initialized {
                self.apply_window_state(state);
            } else {
                self.restored_navigation_state = Some(state);
            }
            cx.notify();
        }
    }

    pub(crate) fn window_state(&self) -> Option<HostNavigationWindowState> {
        if !self.group_state_initialized {
            return None;
        }
        let expanded_group_ids = self
            .groups
            .iter()
            .filter(|group| !self.collapsed_groups.contains(&group.id))
            .map(|group| group.id.clone())
            .chain(
                DEVICE_GROUPS
                    .iter()
                    .filter(|(group, _)| self.collapsed_groups.contains(*group))
                    .map(|(_, collapsed)| (*collapsed).to_owned()),
            )
            .collect();
        let offset = self
            .pending_restored_scroll
            .unwrap_or_else(|| self.host_tree_scroll_handle.offset().y.as_f32() as i32);
        Some(HostNavigationWindowState {
            expanded_group_ids,
            scroll_offset: offset.min(0),
        })
    }

    fn active_collapsed_groups(&self) -> &HashSet<String> {
        if self.search.trim().is_empty() {
            &self.collapsed_groups
        } else {
            &self.search_collapsed_groups
        }
    }

    fn visible_group_ids(&self) -> Vec<String> {
        self.with_device_groups(
            self.serial_group_items().map(|_| SERIAL_GROUP_ID.to_owned()),
            self.android_group_items().map(|_| ANDROID_GROUP_ID.to_owned()),
            self.visible_saved_group_ids(),
            String::as_str,
        )
    }

    /// Ports to show, or `None` when the whole group is hidden.
    fn serial_group_items(&self) -> Option<Vec<GroupNavigationItem>> {
        let ports = self.serial_ports.filtered(&self.search);
        (self.serial_ports.visible()
            && should_render_saved_group_header(
                &self.serial_ports.group_name(),
                &self.search,
                !ports.is_empty(),
            ))
        .then(|| {
            ports
                .into_iter()
                .map(|port| GroupNavigationItem::RemoteHost(Box::new(port)))
                .collect()
        })
    }

    /// Phones to show, or `None` when the whole group is hidden.
    fn android_group_items(&self) -> Option<Vec<GroupNavigationItem>> {
        let devices = self.android.filtered(&self.search);
        (self.android.visible()
            && should_render_saved_group_header(
                &self.android.group_name(),
                &self.search,
                !devices.is_empty(),
            ))
        .then(|| {
            devices
                .into_iter()
                .map(|device| GroupNavigationItem::Android(Box::new(device)))
                .collect()
        })
    }

    fn visible_saved_group_ids(&self) -> Vec<String> {
        if self.search.trim().is_empty() {
            return navigation_group_ids(&self.groups);
        }
        let hosts = filtered_hosts(&self.rows, &self.groups, &self.search);
        let profiles = filtered_profiles(&self.profile_rows, &self.groups, &self.search);
        self.groups
            .iter()
            .filter(|group| {
                let matches_host = hosts
                    .iter()
                    .any(|host| host.group_id.as_deref() == Some(&group.id));
                let matches_profile = profiles
                    .iter()
                    .any(|row| row.profile.sidebar_group_id.as_deref() == Some(&group.id));
                let matches_container = self.pinned_containers.iter().any(|container| {
                    pinned_container_matches_query(container, &self.search)
                        && container.target.host_id.as_ref().is_some_and(|host_id| {
                            self.rows.iter().any(|host| {
                                &host.id == host_id
                                    && host.protocol == RemoteProtocol::Ssh
                                    && host.group_id.as_deref() == Some(&group.id)
                            })
                        })
                });
                should_render_saved_group_header(
                    &group.name,
                    &self.search,
                    matches_host || matches_profile || matches_container,
                )
            })
            .map(|group| group.id.clone())
            .collect()
    }

    fn reveal_saved_group(&mut self) {
        if !std::mem::take(&mut self.reveal_saved_target) {
            return;
        }
        let host_group = self.selected_host.as_ref().and_then(|id| {
            self.rows
                .iter()
                .find(|row| &row.id == id)
                .and_then(|row| row.group_id.as_ref())
        });
        let profile_group = self.selected_profile.as_ref().and_then(|id| {
            self.profile_rows
                .iter()
                .find(|row| &row.profile.id == id)
                .and_then(|row| row.profile.sidebar_group_id.as_ref())
        });
        if let Some(group_id) = host_group.or(profile_group) {
            self.collapsed_groups.remove(group_id);
        }
    }

    fn toggle_group(&mut self, group_id: String, cx: &mut Context<Self>) {
        let collapsed = if self.search.trim().is_empty() {
            &mut self.collapsed_groups
        } else {
            &mut self.search_collapsed_groups
        };
        if !collapsed.remove(&group_id) {
            collapsed.insert(group_id);
        }
        cx.notify();
    }

    fn toggle_all_groups(&mut self, cx: &mut Context<Self>) {
        let group_ids = self.visible_group_ids();
        if group_ids.is_empty() {
            return;
        }
        let collapsed = if self.search.trim().is_empty() {
            &mut self.collapsed_groups
        } else {
            &mut self.search_collapsed_groups
        };
        if all_groups_are_collapsed(&group_ids, collapsed) {
            collapsed.clear();
        } else {
            *collapsed = group_ids.into_iter().collect();
        }
        cx.notify();
    }
}

impl Render for HostNavigation {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.group_state_initialized
            && self.pending_restored_scroll.is_some()
            && self.search.trim().is_empty()
        {
            let navigation = cx.entity().downgrade();
            window.on_next_frame(move |_, cx| {
                let _ = navigation.update(cx, |navigation, cx| {
                    if let Some(offset) = navigation.pending_restored_scroll.take() {
                        navigation
                            .host_tree_scroll_handle
                            .set_offset(Point::new(px(0.), px(offset as f32)));
                        cx.notify();
                    }
                });
            });
        }
        self.start_configuration_watch(cx);
        let theme = ThemeTokens::current(window, cx).for_workbench();
        let metrics = host_navigation_layout_metrics(self.density, window.rem_size());
        let search_focused = self
            .search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let mut content = div()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_color(theme.foreground)
            .child(render_navigation_header(
                self,
                theme,
                search_focused,
                metrics,
                window,
                cx,
            ));

        let mut filtered = filtered_hosts(&self.rows, &self.groups, self.search.as_str());
        for container in &self.pinned_containers {
            if !pinned_container_matches_query(container, self.search.as_str()) {
                continue;
            }
            let Some(host_id) = container.target.host_id.as_ref() else {
                continue;
            };
            if filtered.iter().any(|host| &host.id == host_id) {
                continue;
            }
            if let Some(host) = self
                .rows
                .iter()
                .find(|host| &host.id == host_id && host.protocol == RemoteProtocol::Ssh)
            {
                filtered.push(host.clone());
            }
        }
        let filtered_profiles =
            filtered_profiles(&self.profile_rows, &self.groups, self.search.as_str());
        let has_visible_saved_group = self.groups.iter().any(|group| {
            should_render_saved_group_header(&group.name, self.search.as_str(), false)
        });
        if self.recovery.mode == ConfigurationMode::ReadOnlyRecovery {
            content = content.child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(theme.secondary)
                    .text_size(theme.text_xs)
                    .text_color(theme.error)
                    .child(crate::locale::text(
                        "Configuration is in read-only recovery mode; hosts are view-only.",
                    )),
            );
        }

        let mut host_tree = div()
            .id("host-navigation-tree")
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .gap(px(metrics.tree_gap))
            .px(px(metrics.list_padding_x))
            .pb(px(metrics.list_padding_bottom))
            .overflow_y_scroll()
            .track_scroll(if self.search.trim().is_empty() {
                &self.host_tree_scroll_handle
            } else {
                &self.search_tree_scroll_handle
            });

        let has_cached_catalog = self.group_state_initialized;
        let waiting_for_first_catalog = self.loading && !has_cached_catalog;
        if !self.loading
            && !has_cached_catalog
            && let Some(status) = self.status.clone()
        {
            host_tree = host_tree.child(
                div()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .text_color(theme.error)
                    .child(crate::locale::text(status))
                    .child(
                        Button::new("host-navigation-retry")
                            .compact()
                            .label(crate::locale::text("Retry"))
                            .on_click(cx.listener(|navigation, _: &ClickEvent, _, cx| {
                                navigation.reload(cx)
                            })),
                    ),
            );
        } else if !waiting_for_first_catalog
            && filtered.is_empty()
            && filtered_profiles.is_empty()
            && !has_visible_saved_group
            && self.serial_group_items().is_none()
        {
            host_tree = host_tree.child(empty_state(
                self.rows.is_empty()
                    && self.profile_rows.is_empty()
                    && self.search.trim().is_empty(),
                self.recovery.mode == ConfigurationMode::ReadOnlyRecovery,
                theme,
            ));
        } else if !waiting_for_first_catalog {
            host_tree = render_tree_groups(
                self,
                (&filtered, &filtered_profiles),
                theme,
                metrics,
                window,
                cx,
                host_tree,
            );
        }
        content = content.child(host_tree.test_support());

        let floating_feedback = self.feedback.as_ref().map_or_else(
            || {
                (has_cached_catalog && !self.status_dismissed)
                    .then(|| self.status.as_ref().map(|message| (message.clone(), true)))
                    .flatten()
            },
            |feedback| Some((feedback.message.clone(), feedback.is_error)),
        );
        if self.active_host_drag.is_none()
            && self.active_group_drag.is_none()
            && let Some((message, is_error)) = floating_feedback
        {
            content = content.child(
                div()
                    .absolute()
                    .left_2()
                    .right_2()
                    .bottom_2()
                    .p_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(if is_error { theme.error } else { theme.border })
                    .bg(theme.panel)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme.text_xs)
                            .text_color(if is_error { theme.error } else { theme.muted })
                            .child(crate::locale::text(message)),
                    )
                    .when(self.status.is_some() && has_cached_catalog, |overlay| {
                        overlay.child(
                            Button::new("host-navigation-retry-read")
                                .compact()
                                .label(crate::locale::text("Retry read"))
                                .on_click(cx.listener(|navigation, _: &ClickEvent, _, cx| {
                                    navigation.reload(cx)
                                })),
                        )
                    })
                    .child(
                        Button::new("host-navigation-dismiss-feedback")
                            .compact()
                            .ghost()
                            .icon(IconName::Close)
                            .accessibility_label(crate::locale::text("Dismiss feedback"))
                            .on_click(cx.listener(|navigation, _: &ClickEvent, _, cx| {
                                navigation.feedback = None;
                                navigation.status_dismissed = true;
                                cx.notify();
                            })),
                    ),
            );
        }

        let entity = cx.entity().clone();
        let local_entity = entity.clone();
        let group_entity = entity.clone();
        let create_entity = entity.clone();
        let readonly = self.recovery.mode == ConfigurationMode::ReadOnlyRecovery;
        div()
            .id("host-navigation")
            .relative()
            .w_full()
            .h_full()
            .capture_any_mouse_up(cx.listener(|navigation, _: &MouseUpEvent, _, cx| {
                navigation.stop_host_drag();
                cx.notify();
            }))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|navigation, _: &MouseUpEvent, _, cx| {
                    navigation.stop_host_drag();
                    cx.notify();
                }),
            )
            .child(content.context_menu(move |menu, window, app| {
                let refresh_entity = entity.clone();
                let mut menu = menu.item(
                    PopupMenuItem::new(crate::locale::text("Refresh hosts"))
                        .icon(gpui_kit::assets::IconName::RefreshCw)
                        .on_click(move |_, _, app| {
                            refresh_entity.update(app, |navigation, cx| navigation.reload(cx));
                        }),
                );
                if !readonly {
                    let create_group_entity = group_entity.clone();
                    let create_local_entity = local_entity.clone();
                    menu = menu
                        .separator()
                        .item(
                            PopupMenuItem::new(crate::locale::text("New host…"))
                                .icon(gpui_kit::assets::IconName::Plus)
                                .on_click({
                                    let create_entity = create_entity.clone();
                                    move |_, _, app| {
                                        create_entity.update(app, |navigation, cx| {
                                            navigation.request_create_host(None, false, cx);
                                        });
                                    }
                                }),
                        )
                        .item(
                            PopupMenuItem::new(crate::locale::text("New local host…"))
                                .icon(local_host_icon_name())
                                .on_click(move |_, _, app| {
                                    create_local_entity.update(app, |navigation, cx| {
                                        navigation.request_create_local_profile(None, cx);
                                    });
                                }),
                        )
                        .item(
                            PopupMenuItem::new(crate::locale::text("New group…"))
                                .icon(gpui_kit::assets::IconName::FolderPlus)
                                .on_click(move |_, _, app| {
                                    create_group_entity.update(app, |_, cx| {
                                        cx.emit(HostNavigationEvent::CreateGroupRequested);
                                    });
                                }),
                        );
                    if super::ssh_config_import_dialog::available(window, app) {
                        let import_entity = entity.clone();
                        menu = menu.separator().item(
                            PopupMenuItem::new(crate::locale::text("Import SSH Config…"))
                                .icon(gpui_kit::assets::IconName::Download)
                                .on_click(move |_, window, app| {
                                    let import_entity = import_entity.clone();
                                    window.defer(app, move |_, app| {
                                        import_entity.update(app, |_, cx| {
                                            cx.emit(HostNavigationEvent::ImportSshConfigRequested);
                                        });
                                    });
                                }),
                        );
                    }
                }
                menu
            }))
    }
}

fn effective_navigation_group(group_id: Option<&str>, groups: &[HostGroup]) -> Option<String> {
    group_id
        .filter(|id| groups.iter().any(|group| group.id == *id))
        .map(str::to_owned)
}

fn filtered_hosts(rows: &[ManagedHost], groups: &[HostGroup], query: &str) -> Vec<ManagedHost> {
    let query = query.trim().to_lowercase();
    let group_names = groups
        .iter()
        .map(|group| (group.id.as_str(), group.name.to_lowercase()))
        .collect::<std::collections::HashMap<_, _>>();
    rows.iter()
        .filter(|host| {
            query.is_empty()
                || host.name.to_lowercase().contains(&query)
                || host.endpoint.host.to_lowercase().contains(&query)
                || host
                    .tags
                    .iter()
                    .any(|tag| tag.to_lowercase().contains(&query))
                || host
                    .group_id
                    .as_deref()
                    .and_then(|group_id| group_names.get(group_id))
                    .is_some_and(|name| name.contains(&query))
        })
        .cloned()
        .collect()
}

fn split_target_hosts(rows: &[ManagedHost], groups: &[HostGroup], query: &str) -> Vec<ManagedHost> {
    filtered_hosts(rows, groups, query)
        .into_iter()
        .filter(|host| {
            matches!(
                host.protocol,
                RemoteProtocol::Ssh | RemoteProtocol::Telnet | RemoteProtocol::Serial
            )
        })
        .collect()
}

fn unique_default_profile_name(rows: &[VersionedProfile]) -> Option<gpui_kit::SharedString> {
    let mut defaults = rows.iter().filter(|row| row.profile.is_default);
    let profile = defaults.next()?;
    if defaults.next().is_some() {
        return None;
    }
    let name = profile.profile.name.trim();
    (!name.is_empty()).then(|| gpui_kit::SharedString::from(name.to_owned()))
}

fn filtered_profiles(
    rows: &[VersionedProfile],
    groups: &[HostGroup],
    query: &str,
) -> Vec<VersionedProfile> {
    let query = query.trim().to_lowercase();
    let group_names = groups
        .iter()
        .map(|group| (group.id.as_str(), group.name.to_lowercase()))
        .collect::<std::collections::HashMap<_, _>>();
    rows.iter()
        .filter(|row| {
            if query.is_empty() {
                return true;
            }
            row.profile.name.to_lowercase().contains(&query)
                || row.profile.shell.to_lowercase().contains(&query)
                || row
                    .profile
                    .sidebar_group_id
                    .as_deref()
                    .and_then(|id| group_names.get(id))
                    .is_some_and(|name| name.contains(&query))
        })
        .cloned()
        .collect()
}

#[derive(Clone)]
enum GroupNavigationItem {
    RemoteHost(Box<ManagedHost>),
    LocalHost(Box<VersionedProfile>),
    PinnedContainer(Box<WorkspacePinnedContainer>),
    Android(Box<AndroidDevice>),
}

/// Groups of connected devices, which are not saved, with the mark kept while one is collapsed.
const DEVICE_GROUPS: [(&str, &str); 2] = [
    (SERIAL_GROUP_ID, SERIAL_GROUP_COLLAPSED),
    (ANDROID_GROUP_ID, ANDROID_GROUP_COLLAPSED),
];

fn is_device_group(id: &str) -> bool {
    DEVICE_GROUPS.iter().any(|(group, _)| *group == id)
}

fn group_navigation_items(
    hosts: &[ManagedHost],
    profiles: &[VersionedProfile],
    pinned_containers: &[WorkspacePinnedContainer],
    query: &str,
    order: &HashMap<String, usize>,
) -> Vec<GroupNavigationItem> {
    let mut items = hosts
        .iter()
        .cloned()
        .map(|host| GroupNavigationItem::RemoteHost(Box::new(host)))
        .chain(
            profiles
                .iter()
                .cloned()
                .map(|profile| GroupNavigationItem::LocalHost(Box::new(profile))),
        )
        .collect::<Vec<_>>();
    items.sort_by(|left, right| {
        let (left_order, left_name, left_kind, left_id) = match left {
            GroupNavigationItem::RemoteHost(host) => {
                (host.sort_order, host.name.as_str(), 1_u8, host.id.as_str())
            }
            GroupNavigationItem::LocalHost(profile) => (
                profile.profile.sort_order,
                profile.profile.name.as_str(),
                0_u8,
                profile.profile.id.as_str(),
            ),
            GroupNavigationItem::PinnedContainer(container) => (
                0,
                container.name.as_str(),
                2_u8,
                container.target.container_id.as_str(),
            ),
            GroupNavigationItem::Android(device) => {
                (0, device.name(), 3_u8, device.serial.as_str())
            }
        };
        let (right_order, right_name, right_kind, right_id) = match right {
            GroupNavigationItem::RemoteHost(host) => {
                (host.sort_order, host.name.as_str(), 1_u8, host.id.as_str())
            }
            GroupNavigationItem::LocalHost(profile) => (
                profile.profile.sort_order,
                profile.profile.name.as_str(),
                0_u8,
                profile.profile.id.as_str(),
            ),
            GroupNavigationItem::PinnedContainer(container) => (
                0,
                container.name.as_str(),
                2_u8,
                container.target.container_id.as_str(),
            ),
            GroupNavigationItem::Android(device) => {
                (0, device.name(), 3_u8, device.serial.as_str())
            }
        };
        place_of(order, left_id)
            .cmp(&place_of(order, right_id))
            .then_with(|| left_order.cmp(&right_order))
            .then_with(|| left_name.cmp(right_name))
            .then_with(|| left_kind.cmp(&right_kind))
            .then_with(|| left_id.cmp(right_id))
    });
    let mut projected = Vec::with_capacity(items.len() + pinned_containers.len());
    for item in items {
        let parent_host_id = match &item {
            GroupNavigationItem::RemoteHost(host) if host.protocol == RemoteProtocol::Ssh => {
                Some(host.id.clone())
            }
            _ => None,
        };
        projected.push(item);
        if let Some(host_id) = parent_host_id {
            projected.extend(
                pinned_containers
                    .iter()
                    .filter(|container| {
                        container.target.host_id.as_ref() == Some(&host_id)
                            && pinned_container_matches_query(container, query)
                    })
                    .cloned()
                    .map(Box::new)
                    .map(GroupNavigationItem::PinnedContainer),
            );
        }
    }
    projected
}

fn pinned_container_matches_query(container: &WorkspacePinnedContainer, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty()
        || container.name.to_lowercase().contains(&query)
        || container.description.to_lowercase().contains(&query)
        || container
            .target
            .container_id
            .to_lowercase()
            .contains(&query)
}

fn local_host_accessibility_label(name: &str) -> gpui_kit::SharedString {
    crate::locale::text(format!(
        "Local host: {name}; double-click or press Enter to open"
    ))
}

fn local_profile_action_event(
    profile_id: String,
    action: LocalProfileAction,
) -> HostNavigationEvent {
    match action {
        LocalProfileAction::Edit => HostNavigationEvent::EditLocalProfileRequested { profile_id },
        LocalProfileAction::Copy => HostNavigationEvent::CopyLocalProfileRequested { profile_id },
        LocalProfileAction::Delete => {
            HostNavigationEvent::DeleteLocalProfileRequested { profile_id }
        }
    }
}

fn profile_group_is_ungrouped(group_id: Option<&str>, groups: &[HostGroup]) -> bool {
    group_id.is_none_or(|id| !groups.iter().any(|group| group.id == id))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HostPrimaryAction {
    Connect,
    OpenSftp,
}

pub(super) fn host_protocol_label(protocol: RemoteProtocol) -> &'static str {
    match protocol {
        RemoteProtocol::Ssh => "SSH",
        RemoteProtocol::Sftp => "SFTP",
        RemoteProtocol::Telnet => "Telnet",
        RemoteProtocol::Serial => "Serial port",
    }
}

fn primary_host_action(protocol: RemoteProtocol) -> HostPrimaryAction {
    if protocol == RemoteProtocol::Sftp {
        HostPrimaryAction::OpenSftp
    } else {
        HostPrimaryAction::Connect
    }
}

fn host_context_menu_actions(host: &ManagedHost) -> HostContextMenuActions {
    let can_sftp = super::panel::host_sftp_capable(host.protocol, host.sftp_options.enabled);
    HostContextMenuActions {
        show_primary: host.protocol != RemoteProtocol::Sftp || can_sftp,
        show_open_files: can_sftp && host.protocol != RemoteProtocol::Sftp,
        show_transfer_tab: can_sftp,
    }
}

pub(super) fn is_open_gesture(event: &ClickEvent) -> bool {
    event.is_keyboard() || event.click_count() == 2
}

fn should_render_saved_group_header(
    group_name: &str,
    query: &str,
    has_filtered_items: bool,
) -> bool {
    if has_filtered_items {
        return true;
    }
    let query = query.trim().to_lowercase();
    query.is_empty() || group_name.to_lowercase().contains(&query)
}

/// What was never placed with the mouse comes last.
fn place_of(order: &HashMap<String, usize>, id: &str) -> usize {
    order.get(id).copied().unwrap_or(usize::MAX)
}

/// The new order, or `None` when nothing changes.
fn placed_beside(ids: Vec<String>, moved: &str, place: &DropPlace) -> Option<Vec<String>> {
    let mut placed = ids.clone();
    placed.retain(|id| id != moved);
    let target = placed.iter().position(|id| *id == place.target)?;
    placed.insert(target + usize::from(place.after), moved.to_owned());
    (placed != ids).then_some(placed)
}

/// Connected ports, phones and containers have places of their own.
fn orderable_id(item: &GroupNavigationItem) -> Option<&str> {
    match item {
        GroupNavigationItem::RemoteHost(host) => {
            serial_port_name(&host.id).is_none().then(|| host.id.as_str())
        }
        GroupNavigationItem::LocalHost(row) => Some(&row.profile.id),
        GroupNavigationItem::PinnedContainer(_) | GroupNavigationItem::Android(_) => None,
    }
}

fn is_group_pinned(sort_order: i64) -> bool {
    sort_order < 0
}

fn group_sort_order_after_pin(groups: &[HostGroup], group_id: &str, pinned: bool) -> Option<i64> {
    let group = groups.iter().find(|group| group.id == group_id)?;
    if is_group_pinned(group.sort_order) == pinned {
        return Some(group.sort_order);
    }
    if pinned {
        groups
            .iter()
            .map(|group| group.sort_order)
            .fold(0_i64, i64::min)
            .checked_sub(10)
    } else {
        groups
            .iter()
            .filter(|group| !is_group_pinned(group.sort_order))
            .map(|group| group.sort_order)
            .fold(0_i64, i64::max)
            .checked_add(10)
    }
}

fn navigation_group_ids(groups: &[HostGroup]) -> Vec<String> {
    groups.iter().map(|group| group.id.clone()).collect()
}

fn all_groups_are_collapsed(group_ids: &[String], collapsed: &HashSet<String>) -> bool {
    !group_ids.is_empty() && group_ids.iter().all(|id| collapsed.contains(id))
}

/// The action also stands inside a sentence; a menu item starts with a capital letter.
fn capitalized(label: &str) -> gpui_kit::SharedString {
    let mut letters = label.chars();
    letters.next().map_or_else(Default::default, |first| {
        first.to_uppercase().chain(letters).collect::<String>().into()
    })
}

fn host_primary_action_label(protocol: RemoteProtocol) -> gpui_kit::SharedString {
    match protocol {
        RemoteProtocol::Sftp => crate::locale::text("open files"),
        RemoteProtocol::Telnet => crate::locale::text("connect the Telnet terminal"),
        RemoteProtocol::Serial => crate::locale::text("connect the serial terminal"),
        RemoteProtocol::Ssh => crate::locale::text("open the SSH terminal"),
    }
}

fn render_navigation_header(
    navigation: &mut HostNavigation,
    theme: ThemeTokens,
    search_focused: bool,
    metrics: HostNavigationLayoutMetrics,
    _window: &Window,
    cx: &mut Context<HostNavigation>,
) -> impl IntoElement {
    let group_ids = navigation.visible_group_ids();
    let all_collapsed = all_groups_are_collapsed(&group_ids, navigation.active_collapsed_groups());
    let action_count = 2.0;
    let action_gaps = (action_count - 1.) * 2.;
    let search = div()
        .id("host-navigation-search-frame")
        .test_support()
        .flex_1()
        .min_w(px(0.))
        .h(px(metrics.control_height))
        .flex()
        .items_center()
        .gap_1()
        .px_2()
        .rounded_lg()
        .border_1()
        .border_color(if search_focused {
            theme.accent
        } else {
            theme.border
        })
        .bg(if search_focused {
            theme.panel
        } else {
            theme.secondary.opacity(0.18)
        })
        .hover(move |style| {
            if search_focused {
                style.border_color(theme.accent).bg(theme.panel)
            } else {
                style
                    .border_color(theme.strong_border())
                    .bg(theme.field_hover_surface())
            }
        })
        .child(
            Input::new(&navigation.search_input)
                .appearance(false)
                .flex_1()
                .min_w_0()
                .px_0()
                .aria_label(crate::locale::text("Search hosts"))
                .prefix(
                    div()
                        .id("host-navigation-search-icon")
                        .test_support()
                        .text_color(theme.subtle)
                        .child(IconName::Search),
                ),
        )
        .when(!navigation.search.is_empty(), |frame| {
            let label = crate::locale::text("Clear search");
            let search_input = navigation.search_input.clone();
            frame.child(
                Button::new("host-navigation-clear-search")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .on_click(move |_, window, cx| {
                        search_input.update(cx, |input, cx| {
                            input.clean(window, cx);
                            input.focus(window, cx);
                        });
                    }),
            )
        });
    let actions = div()
        .w(px(metrics.action_width * action_count + action_gaps))
        .flex_shrink_0()
        .flex()
        .gap(px(2.))
        .items_center();
    let actions = actions.child(
        Button::new("host-navigation-refresh")
            .compact()
            .ghost()
            .w(px(metrics.action_width))
            .h(px(metrics.control_height))
            .icon(IconName::RefreshCw)
            .loading(navigation.loading)
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(theme.sidebar.opacity(0.))
                    .foreground(theme.muted)
                    .hover(theme.hover)
                    .active(theme.selected),
            )
            .accessibility_label(crate::locale::text("Refresh hosts"))
            .tooltip(crate::locale::text("Refresh hosts"))
            .on_click(cx.listener(|navigation, _: &ClickEvent, _, cx| navigation.reload(cx))),
    );
    let actions = actions.child(
        Button::new("host-navigation-toggle-groups")
            .compact()
            .ghost()
            .w(px(metrics.action_width))
            .h(px(metrics.control_height))
            .icon(if all_collapsed {
                gpui_kit::assets::IconName::ChevronsUpDown
            } else {
                gpui_kit::assets::IconName::ChevronsDownUp
            })
            .custom(
                ButtonCustomVariant::new(cx)
                    .color(theme.sidebar.opacity(0.))
                    .foreground(theme.muted)
                    .hover(theme.hover)
                    .active(theme.selected),
            )
            .accessibility_label(if all_collapsed {
                crate::locale::text("Expand all groups")
            } else {
                crate::locale::text("Collapse all groups")
            })
            .tooltip(if all_collapsed {
                crate::locale::text("Expand all groups")
            } else {
                crate::locale::text("Collapse all groups")
            })
            .disabled(group_ids.is_empty())
            .on_click(
                cx.listener(|navigation, _: &ClickEvent, _, cx| navigation.toggle_all_groups(cx)),
            ),
    );
    div()
        .id("host-navigation-header")
        .w_full()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(metrics.header_gap))
        .px(px(metrics.header_padding_x))
        .pt(px(metrics.header_padding_y))
        .pb(px(metrics.header_padding_y - 2.))
        .child(search)
        .child(actions)
}

fn render_tree_groups(
    navigation: &mut HostNavigation,
    filtered_items: (&[ManagedHost], &[VersionedProfile]),
    theme: ThemeTokens,
    metrics: HostNavigationLayoutMetrics,
    window: &mut Window,
    cx: &mut Context<HostNavigation>,
    mut tree: gpui_kit::Stateful<gpui_kit::Div>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let (filtered, filtered_profiles) = filtered_items;
    let mut saved = Vec::new();
    for group in navigation.groups.clone() {
        let hosts = filtered
            .iter()
            .filter(|host| host.group_id.as_deref() == Some(&group.id))
            .cloned()
            .collect::<Vec<_>>();
        let profiles = filtered_profiles
            .iter()
            .filter(|row| row.profile.sidebar_group_id.as_deref() == Some(&group.id))
            .cloned()
            .collect::<Vec<_>>();
        let items = group_navigation_items(
            &hosts,
            &profiles,
            &navigation.pinned_containers,
            navigation.search.as_str(),
            &navigation.order,
        );
        let has_filtered_items = !items.is_empty();
        if !should_render_saved_group_header(
            &group.name,
            navigation.search.as_str(),
            has_filtered_items,
        ) {
            continue;
        }
        saved.push(HostGroupRenderItems {
            group_id: group.id.clone(),
            label: crate::locale::text(group.name.clone()),
            items,
        });
    }
    let serial_ports = navigation
        .serial_group_items()
        .map(|items| HostGroupRenderItems {
            group_id: SERIAL_GROUP_ID.to_owned(),
            label: navigation.serial_ports.group_name(),
            items,
        });
    let phones = navigation
        .android_group_items()
        .map(|items| HostGroupRenderItems {
            group_id: ANDROID_GROUP_ID.to_owned(),
            label: navigation.android.group_name(),
            items,
        });
    for group in navigation.with_device_groups(serial_ports, phones, saved, |group| &group.group_id) {
        tree = render_host_group(navigation, group, theme, metrics, window, cx, tree);
    }

    let ungrouped = filtered
        .iter()
        .filter(|host| {
            host.group_id.is_none()
                || !navigation
                    .groups
                    .iter()
                    .any(|group| Some(group.id.as_str()) == host.group_id.as_deref())
        })
        .cloned()
        .collect::<Vec<_>>();
    let ungrouped_profiles = filtered_profiles
        .iter()
        .filter(|row| {
            profile_group_is_ungrouped(row.profile.sidebar_group_id.as_deref(), &navigation.groups)
        })
        .cloned()
        .collect::<Vec<_>>();
    let ungrouped_items = group_navigation_items(
        &ungrouped,
        &ungrouped_profiles,
        &navigation.pinned_containers,
        navigation.search.as_str(),
        &navigation.order,
    );
    if !ungrouped_items.is_empty() {
        let mut section = div()
            .id("host-navigation-section-ungrouped")
            .w_full()
            .rounded_lg()
            .flex()
            .flex_col()
            .gap(px(metrics.section_gap));
        for item in ungrouped_items {
            section = section.child(ordered_item_row(
                navigation, item, None, theme, metrics, window, cx,
            ));
        }
        let section = host_drop_target(section, cx.entity().clone(), None, theme);
        tree = tree.child(section);
    }

    let show_root_label = navigation
        .active_host_drag
        .as_ref()
        .is_some_and(|drag| navigation.host_move_target_is_actionable(drag, None, cx.entity_id()));
    let root_drop = div()
        .id("host-navigation-root-drop")
        .w_full()
        .min_h(gpui_kit::rems(2.0))
        .flex_1()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded_lg()
        .text_size(theme.text_xs)
        .text_color(theme.muted)
        .when(show_root_label, |target| {
            target
                .aria_label(crate::locale::text("Move to Ungrouped"))
                .child(crate::locale::text("Move to Ungrouped"))
        });
    tree = tree.child(host_drop_target(
        root_drop,
        cx.entity().clone(),
        None,
        theme,
    ));
    tree
}

fn host_group_accessibility_label(
    label: &str,
    count: usize,
    collapsed: bool,
    pinned: bool,
) -> gpui_kit::SharedString {
    let (state_en, action_en) = if collapsed {
        ("collapsed", "Press Enter or Space to expand")
    } else {
        ("expanded", "Press Enter or Space to collapse")
    };
    if pinned {
        crate::locale::text(format!(
            "Group: {label}, pinned, {count} items, {state_en}. {action_en}."
        ))
    } else {
        crate::locale::text(format!(
            "Group: {label}, {count} items, {state_en}. {action_en}."
        ))
    }
}

struct HostGroupRenderItems {
    group_id: String,
    label: gpui_kit::SharedString,
    items: Vec<GroupNavigationItem>,
}

fn host_drop_target(
    target: gpui_kit::Stateful<gpui_kit::Div>,
    entity: Entity<HostNavigation>,
    destination: Option<String>,
    theme: ThemeTokens,
) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    let navigation_id = entity.entity_id();
    let highlight_entity = entity.clone();
    let highlight_destination = destination.clone();
    target
        .test_support()
        .border_1()
        .border_color(theme.sidebar.opacity(0.))
        .drag_over::<HostNavigationDrag>(move |style, drag, _, app| {
            if highlight_entity.read(app).host_move_target_is_actionable(
                drag,
                highlight_destination.as_deref(),
                navigation_id,
            ) {
                style.border_color(theme.accent).bg(theme.selected)
            } else {
                style
            }
        })
        .on_drop(move |drag: &HostNavigationDrag, _, app| {
            entity.update(app, |navigation, cx| {
                navigation.stop_host_drag();
                if drag.source_navigation == navigation_id {
                    navigation.request_move_host(
                        drag.host_id.clone(),
                        destination.clone(),
                        drag.revision.clone(),
                        cx,
                    );
                }
                cx.notify();
            });
        })
}

fn render_host_group(
    navigation: &mut HostNavigation,
    items: HostGroupRenderItems,
    theme: ThemeTokens,
    metrics: HostNavigationLayoutMetrics,
    window: &mut Window,
    cx: &mut Context<HostNavigation>,
    tree: gpui_kit::Stateful<gpui_kit::Div>,
) -> gpui_kit::Stateful<gpui_kit::Div> {
    let HostGroupRenderItems {
        group_id,
        label,
        items,
    } = items;
    let count = items.len();
    let collapsed = navigation.active_collapsed_groups().contains(&group_id);
    let saved_group = navigation.groups.iter().find(|group| group.id == group_id);
    let pinned = navigation.is_pinned(&group_id);
    let icon = match group_id.as_str() {
        SERIAL_GROUP_ID => navigation.serial_ports.group_icon(),
        ANDROID_GROUP_ID => navigation.android.group_icon(),
        _ => saved_group.and_then(|group| group.icon.clone()),
    };
    let icon = super::host_icon_select::chosen_icon(icon.as_deref());
    let pin_pending = navigation.pending_group_pins.contains(&group_id);
    let group_for_toggle = group_id.clone();
    let header = Button::new(format!("host-navigation-group-{group_id}"))
        .ghost()
        .w_full()
        .h(px(metrics.group_header_height))
        .min_w(px(0.))
        .flex_shrink_0()
        .px_2()
        .flex()
        .items_center()
        .gap_1()
        .rounded_lg()
        .border_1()
        .border_color(theme.sidebar.opacity(0.))
        .bg(theme.sidebar.opacity(0.))
        .text_color(theme.muted)
        .custom(
            ButtonCustomVariant::new(cx)
                .color(theme.sidebar.opacity(0.))
                .foreground(theme.muted)
                .hover(theme.hover)
                .active(theme.selected),
        )
        .child(
            Icon::new(if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            })
            .size(px(12.))
            .text_color(theme.muted),
        )
        .children(icon.map(|icon| {
            Icon::new(icon).size(px(14.)).flex_shrink_0().text_color(theme.muted)
        }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .min_w(px(0.))
                        .flex_shrink_1()
                        .truncate()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(label.clone()),
                )
                .when(pinned, |label_row| {
                    label_row.child(
                        div()
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .gap(px(3.))
                            .px_1()
                            .rounded_full()
                            .bg(theme.secondary)
                            .text_color(theme.muted)
                            .text_size(theme.text_xs)
                            .child(
                                Icon::new(gpui_kit::assets::IconName::Pin)
                                    .size(px(10.))
                                    .text_color(theme.muted),
                            )
                            .child(crate::locale::text("Pinned")),
                    )
                }),
        )
        .child(
            div()
                .min_w(px(22.))
                .h(px(22.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .px_1()
                .rounded_full()
                .bg(theme.secondary)
                .text_center()
                .text_color(theme.muted)
                .text_size(theme.text_xs)
                .child(count.to_string()),
        )
        .accessibility_label(host_group_accessibility_label(
            &label, count, collapsed, pinned,
        ))
        .on_click(cx.listener(move |navigation, _: &ClickEvent, _, cx| {
            navigation.toggle_group(group_for_toggle.clone(), cx)
        }));
    let header = if navigation.recovery.mode != ConfigurationMode::ReadOnlyRecovery
        && (saved_group.is_some() || is_device_group(&group_id))
    {
        let entity = cx.entity().clone();
        let menu_group_id = group_id.clone();
        header
            .context_menu(move |menu, _, _| {
                group_context_menu(
                    menu,
                    entity.clone(),
                    menu_group_id.clone(),
                    pinned,
                    pin_pending,
                )
            })
            .into_any_element()
    } else {
        header.into_any_element()
    };
    let header = if navigation.can_reorder() {
        let drag = HostGroupDrag {
            source_navigation: cx.entity_id(),
            group_id: group_id.clone(),
            pinned,
        };
        let entity = cx.entity().clone();
        div()
            .id(format!("host-navigation-group-drag-{group_id}"))
            .w_full()
            .on_drag(drag, move |drag, cursor_offset, window, app| {
                entity.update(app, |navigation, cx| {
                    navigation.begin_group_drag(drag.clone(), window, cx);
                });
                app.new(|_| HostDragPreview {
                    title: label.clone(),
                    icon: Icon::new(icon.unwrap_or(gpui_kit::assets::IconName::Folder)),
                    cursor_offset,
                })
            })
            .child(header)
            .into_any_element()
    } else {
        header
    };
    let mut section = div()
        .id(format!("host-navigation-section-{group_id}"))
        .w_full()
        .rounded_lg()
        .flex()
        .flex_col()
        .gap(px(metrics.section_gap))
        .child(header);
    let devices = is_device_group(&group_id);
    if devices && count == 0 && !collapsed {
        let note = if group_id == SERIAL_GROUP_ID {
            crate::locale::text("No serial port is connected")
        } else {
            navigation.android.empty_note()
        };
        section = section.child(
            div()
                .id(format!("host-navigation-empty-{group_id}"))
                .w_full()
                .px_2()
                .pb_1()
                .pl(px(metrics.child_indent + 8.))
                .text_size(theme.text_xs)
                .text_color(theme.subtle)
                .child(note),
        );
    }
    if !collapsed {
        for item in items {
            section = section.child(div().w_full().pl(px(metrics.child_indent)).child(
                ordered_item_row(
                    navigation,
                    item,
                    Some(group_id.clone()),
                    theme,
                    metrics,
                    window,
                    cx,
                ),
            ));
        }
    }
    let line = navigation.drop_line(&group_id, theme);
    let place = div()
        .id(format!("host-navigation-group-place-{group_id}"))
        .relative()
        .w_full()
        .flex_shrink_0()
        .on_drop(cx.listener(|navigation, drag: &HostGroupDrag, _, cx| {
            if drag.source_navigation == cx.entity_id() {
                navigation.drop_group(drag, cx);
            }
        }));
    let target = group_id.clone();
    let place = place.on_drag_move::<HostGroupDrag>(cx.listener(
        move |navigation, event: &DragMoveEvent<HostGroupDrag>, _, cx| {
            let drag = event.drag(cx);
            let allowed = drag.source_navigation == cx.entity_id()
                && drag.group_id != target
                && drag.pinned == pinned;
            let pointer = event.event.position;
            navigation.show_drop_place(&target, pointer, event.bounds, allowed, cx);
        },
    ));
    let place = if devices {
        // Saved hosts cannot be moved here.
        place.child(section.test_support())
    } else {
        place.child(host_drop_target(section, cx.entity().clone(), Some(group_id), theme))
    };
    tree.child(place.children(line))
}

/// A row that takes hosts dropped above or below it.
fn ordered_item_row(
    navigation: &mut HostNavigation,
    item: GroupNavigationItem,
    group: Option<String>,
    theme: ThemeTokens,
    metrics: HostNavigationLayoutMetrics,
    window: &mut Window,
    cx: &mut Context<HostNavigation>,
) -> gpui_kit::AnyElement {
    let id = orderable_id(&item).map(str::to_owned);
    let row = navigation_item_row(navigation, item, theme, metrics, window, cx);
    let Some(id) = id else {
        return row;
    };
    let line = navigation.drop_line(&id, theme);
    div()
        .id(format!("host-navigation-place-{id}"))
        .relative()
        .w_full()
        .child(row)
        .children(line)
        .on_drag_move::<HostNavigationDrag>(cx.listener(
            move |navigation, event: &DragMoveEvent<HostNavigationDrag>, _, cx| {
                let drag = event.drag(cx);
                let allowed =
                    drag.source_navigation == cx.entity_id() && drag.host_id.as_str() != id;
                let pointer = event.event.position;
                navigation.show_drop_place(&id, pointer, event.bounds, allowed, cx);
            },
        ))
        .on_drop(cx.listener(move |navigation, drag: &HostNavigationDrag, _, cx| {
            if drag.source_navigation == cx.entity_id() {
                navigation.drop_host(drag, group.clone(), cx);
            }
        }))
        .into_any_element()
}

fn navigation_item_row(
    navigation: &mut HostNavigation,
    item: GroupNavigationItem,
    theme: ThemeTokens,
    metrics: HostNavigationLayoutMetrics,
    window: &mut Window,
    cx: &mut Context<HostNavigation>,
) -> gpui_kit::AnyElement {
    match item {
        GroupNavigationItem::LocalHost(profile) => {
            let selected =
                navigation.selected_profile.as_deref() == Some(profile.profile.id.as_str());
            let pending = navigation
                .pending_host_move
                .as_ref()
                .is_some_and(|pending| pending.host_id.as_str() == profile.profile.id);
            let move_blocked = navigation.pending_host_move.is_some();
            let open_icon = navigation.open_tab_icon(&profile.profile.id);
            local_profile_row(
                *profile,
                LocalProfileRowState {
                    selected,
                    open_icon,
                    readonly: navigation.recovery.mode == ConfigurationMode::ReadOnlyRecovery,
                    pending,
                    move_blocked,
                    catalog_available: !navigation.loading && navigation.status.is_none(),
                },
                theme,
                metrics,
                window,
                cx,
            )
            .into_any_element()
        }
        GroupNavigationItem::Android(device) => {
            android_row(navigation, *device, theme, metrics, window, cx)
        }
        GroupNavigationItem::RemoteHost(host) => {
            host_row(navigation, *host, theme, metrics, window, cx).into_any_element()
        }
        GroupNavigationItem::PinnedContainer(container) => {
            pinned_container_row(navigation, *container, theme, metrics, window, cx)
                .into_any_element()
        }
    }
}

pub(super) fn navigation_row_button(
    id: impl Into<gpui_kit::ElementId>,
    selected: bool,
    theme: ThemeTokens,
    metrics: HostNavigationLayoutMetrics,
) -> Button {
    Button::new(id)
        .ghost()
        .focus_ring(false)
        .focus_visible(|style| style.border_color(theme.accent))
        .w_full()
        .h(px(metrics.row_height))
        .px(px(metrics.row_padding_x))
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(metrics.row_gap))
        .rounded_lg()
        .border_1()
        .border_color(theme.sidebar.opacity(0.))
        .bg(if selected {
            theme.selected
        } else {
            theme.sidebar.opacity(0.)
        })
        .text_color(theme.foreground)
}

fn local_shell_label(shell: &str) -> gpui_kit::SharedString {
    let shell = shell.trim();
    let stem = std::path::Path::new(shell)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty());
    match stem {
        Some(stem) => {
            let name = stem.to_owned();
            crate::locale::text(name)
        }
        None => crate::locale::text("Default shell"),
    }
}

#[derive(Clone, Copy)]
struct LocalProfileRowState {
    open_icon: Option<gpui_kit::assets::IconName>,
    selected: bool,
    readonly: bool,
    pending: bool,
    move_blocked: bool,
    catalog_available: bool,
}

fn local_profile_row(
    row: VersionedProfile,
    state: LocalProfileRowState,
    theme: ThemeTokens,
    metrics: HostNavigationLayoutMetrics,
    window: &mut Window,
    cx: &mut Context<HostNavigation>,
) -> impl IntoElement + 'static {
    let LocalProfileRowState {
        selected,
        open_icon,
        readonly,
        pending,
        move_blocked,
        catalog_available,
    } = state;
    let id = row.profile.id.clone();
    let dom_id = id.clone();
    let focus_handle = window
        .use_keyed_state(
            format!("host-navigation-profile-focus-{dom_id}"),
            cx,
            |_, cx| cx.focus_handle(),
        )
        .read(cx)
        .clone();
    let name = row.profile.name.clone();
    let accessible_name = name.clone();
    let chosen_icon = row.profile.icon.clone();
    let shell = row.profile.shell.clone();
    let group_id = row.profile.sidebar_group_id.clone();
    let entity = cx.entity().clone();
    let click_id = id.clone();
    let move_host_id = HostId::parse(&id).ok();
    let move_revision = row.revision.clone();
    let drag = move_host_id.clone().map(|host_id| HostNavigationDrag {
        source_navigation: cx.entity_id(),
        host_id,
        revision: move_revision.clone(),
    });
    let can_drag = !readonly && !move_blocked && catalog_available && drag.is_some();
    let drag_entity = cx.entity().clone();
    let preview_title: gpui_kit::SharedString = name.clone().into();
    let row =
        navigation_row_button(
            format!("host-navigation-profile-{dom_id}"),
            selected,
            theme,
            metrics,
        )
        .track_focus(&focus_handle)
        .child(
            host_row_icon_container(selected, true, theme, metrics)
                .relative()
                .child(host_icon(chosen_icon.as_deref(), HostIconKind::Local).size(theme.metrics.icon_size))
                .children(open_icon.map(|icon| open_tab_mark(icon, selected, theme))),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .items_start()
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(13.))
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(name),
                )
                .child(
                    div()
                        .w_full()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(theme.text_xs)
                        .text_color(theme.muted)
                        .child(local_shell_label(&shell)),
                ),
        )
        .child(
            div()
                .w_4()
                .flex_shrink_0()
                .flex()
                .justify_center()
                .when(pending, |slot| {
                    slot.child(Spinner::new().small().color(theme.muted))
                }),
        )
        .accessibility_label({
            let label = local_host_accessibility_label(&accessible_name);
            if can_drag {
                crate::locale::text(format!("{label}; drag to a group"))
            } else {
                label
            }
        })
        .on_click(
            cx.listener(move |navigation, event: &ClickEvent, window, cx| {
                if is_open_gesture(event) {
                    navigation.request_local_profile(click_id.clone(), false, cx);
                } else if event.click_count() == 1 {
                    window.focus(&focus_handle, cx);
                    navigation.select_local_profile(click_id.clone(), cx);
                }
            }),
        )
        .context_menu(move |menu, window, cx| {
            let open_entity = entity.clone();
            let open_id = id.clone();
            let mut menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Open local host"))
                    .icon(local_host_icon_name())
                    .on_click(move |_, _, app| {
                        open_entity.update(app, |navigation, cx| {
                            navigation.request_local_profile(open_id.clone(), true, cx)
                        });
                    }),
            );
            if !readonly {
                let create_entity = entity.clone();
                let create_group =
                    effective_navigation_group(group_id.as_deref(), &entity.read(cx).groups);
                menu = menu.separator().item(
                    PopupMenuItem::new(crate::locale::text("Add connection to this group…"))
                        .icon(gpui_kit::assets::IconName::FolderPlus)
                        .on_click(move |_, _, app| {
                            create_entity.update(app, |navigation, cx| {
                                navigation.request_create_host(create_group.clone(), true, cx);
                            });
                        }),
                );
                let edit_entity = entity.clone();
                let edit_id = id.clone();
                menu = menu.separator().item(
                    PopupMenuItem::new(crate::locale::text("Edit…"))
                        .icon(gpui_kit::assets::IconName::Pencil)
                        .on_click(move |_, _, app| {
                            edit_entity.update(app, |navigation, cx| {
                                navigation.request_local_profile_action(
                                    edit_id.clone(),
                                    LocalProfileAction::Edit,
                                    cx,
                                )
                            });
                        }),
                );
                let copy_entity = entity.clone();
                let copy_id = id.clone();
                menu = menu.item(
                    PopupMenuItem::new(crate::locale::text("Duplicate local host…"))
                        .icon(gpui_kit::assets::IconName::Copy)
                        .on_click(move |_, _, app| {
                            copy_entity.update(app, |navigation, cx| {
                                navigation.request_local_profile_action(
                                    copy_id.clone(),
                                    LocalProfileAction::Copy,
                                    cx,
                                )
                            });
                        }),
                );
                if let Some(host_id) = move_host_id.clone() {
                    menu = append_host_move_menu(
                        menu,
                        entity.clone(),
                        host_id,
                        move_revision.clone(),
                        window,
                        cx,
                    );
                }
                let delete_entity = entity.clone();
                let delete_id = id.clone();
                menu = menu.item(
                    PopupMenuItem::new(crate::locale::text("Delete local host…"))
                        .icon(gpui_kit::assets::IconName::Trash)
                        .danger()
                        .on_click(move |_, _, app| {
                            delete_entity.update(app, |navigation, cx| {
                                navigation.request_local_profile_action(
                                    delete_id.clone(),
                                    LocalProfileAction::Delete,
                                    cx,
                                )
                            });
                        }),
                );
            }
            menu
        });
    if can_drag && let Some(drag) = drag {
        div()
            .id(format!("host-navigation-profile-drag-{dom_id}"))
            .w_full()
            .on_drag(drag, move |drag, cursor_offset, window, app| {
                drag_entity.update(app, |navigation, cx| {
                    navigation.begin_host_drag(drag.clone(), window, cx);
                });
                app.new(|_| HostDragPreview {
                    title: preview_title.clone(),
                    icon: host_icon(chosen_icon.as_deref(), HostIconKind::Local),
                    cursor_offset,
                })
            })
            .child(row)
            .into_any_element()
    } else {
        row.into_any_element()
    }
}

fn append_host_move_menu(
    menu: PopupMenu,
    entity: Entity<HostNavigation>,
    host_id: HostId,
    revision: ConfigRevision,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let navigation = entity.read(cx);
    let current_group = navigation
        .host_move_snapshot(&host_id)
        .and_then(|snapshot| snapshot.group_id)
        .and_then(|group| effective_navigation_group(Some(group), &navigation.groups));
    if current_group.is_none() && navigation.groups.is_empty() {
        return menu;
    }
    let groups = navigation.groups.clone();
    let blocked = navigation.pending_host_move.is_some();
    menu.separator().submenu_with_icon(
        Some(gpui_kit::assets::IconName::FolderInput.into()),
        crate::locale::text("Move to group"),
        window,
        cx,
        move |mut submenu, _, _| {
            if current_group.is_some() {
                let entity = entity.clone();
                let id = host_id.clone();
                let revision = revision.clone();
                submenu = submenu.item(
                    PopupMenuItem::new(crate::locale::text("Ungrouped"))
                        .icon(gpui_kit::assets::IconName::FolderOutput)
                        .disabled(blocked)
                        .on_click(move |_, _, app| {
                            entity.update(app, |navigation, cx| {
                                navigation.request_move_host(id.clone(), None, revision.clone(), cx)
                            });
                        }),
                );
            }
            for group in &groups {
                if current_group.as_deref() == Some(group.id.as_str()) {
                    continue;
                }
                let entity = entity.clone();
                let id = host_id.clone();
                let destination = group.id.clone();
                let revision = revision.clone();
                let icon = super::host_icon_select::chosen_icon(group.icon.as_deref())
                    .unwrap_or(gpui_kit::assets::IconName::Folder);
                submenu = submenu.item(
                    PopupMenuItem::new(group.name.clone())
                        .icon(icon)
                        .disabled(blocked)
                        .on_click(move |_, _, app| {
                            entity.update(app, |navigation, cx| {
                                navigation.request_move_host(
                                    id.clone(),
                                    Some(destination.clone()),
                                    revision.clone(),
                                    cx,
                                )
                            });
                        }),
                );
            }
            submenu
        },
    )
}

fn group_pin_item(pinned: bool) -> PopupMenuItem {
    if pinned {
        PopupMenuItem::new(crate::locale::text("Unpin group"))
            .icon(gpui_kit::assets::IconName::PinOff)
    } else {
        PopupMenuItem::new(crate::locale::text("Pin group")).icon(gpui_kit::assets::IconName::Pin)
    }
}

fn group_context_menu(
    menu: PopupMenu,
    entity: gpui_kit::Entity<HostNavigation>,
    group_id: String,
    pinned: bool,
    pin_pending: bool,
) -> PopupMenu {
    if is_device_group(&group_id) {
        // Its hosts come by themselves; the name and the icon are in the settings.
        return menu.item(group_pin_item(pinned).on_click(move |_, _, app| {
            entity.update(app, |_, cx| {
                cx.emit(HostNavigationEvent::DeviceGroupPinRequested {
                    serial_ports: group_id == SERIAL_GROUP_ID,
                    pinned: !pinned,
                });
            });
        }));
    }
    let create_entity = entity.clone();
    let create_id = group_id.clone();
    let menu = menu.item(
        PopupMenuItem::new(crate::locale::text("New host in this group…"))
            .icon(gpui_kit::assets::IconName::Plus)
            .on_click(move |_, _, app| {
                create_entity.update(app, |navigation, cx| {
                    navigation.request_group_action(create_id.clone(), GroupAction::CreateHost, cx)
                });
            }),
    );
    let profile_entity = entity.clone();
    let profile_group_id = group_id.clone();
    let menu = menu.item(
        PopupMenuItem::new(crate::locale::text("New local host in this group…"))
            .icon(local_host_icon_name())
            .on_click(move |_, _, app| {
                profile_entity.update(app, |navigation, cx| {
                    navigation.request_create_local_profile(Some(profile_group_id.clone()), cx)
                });
            }),
    );
    let rename_entity = entity.clone();
    let rename_id = group_id.clone();
    let menu = menu.separator().item(
        PopupMenuItem::new(crate::locale::text("Edit group"))
            .icon(gpui_kit::assets::IconName::Pencil)
            .on_click(move |_, _, app| {
                rename_entity.update(app, |navigation, cx| {
                    navigation.request_group_action(rename_id.clone(), GroupAction::Rename, cx)
                });
            }),
    );
    let pin_entity = entity.clone();
    let pin_id = group_id.clone();
    let pin_item = group_pin_item(pinned)
    .disabled(pin_pending)
    .on_click(move |_, _, app| {
        pin_entity.update(app, |navigation, cx| {
            navigation.request_group_pin(pin_id.clone(), !pinned, cx)
        });
    });
    let menu = menu.item(pin_item);
    let delete_entity = entity.clone();
    let delete_id = group_id;
    menu.item(
        PopupMenuItem::new(crate::locale::text("Delete group…"))
            .danger()
            .icon(gpui_kit::assets::IconName::Trash)
            .on_click(move |_, _, app| {
                delete_entity.update(app, |navigation, cx| {
                    navigation.request_group_action(delete_id.clone(), GroupAction::Delete, cx)
                });
            }),
    )
    .separator()
    .item({
        let new_group_entity = entity.clone();
        PopupMenuItem::new(crate::locale::text("New group…"))
            .icon(gpui_kit::assets::IconName::FolderPlus)
            .on_click(move |_, _, app| {
                new_group_entity.update(app, |_, cx| {
                    cx.emit(HostNavigationEvent::CreateGroupRequested);
                });
            })
    })
}

fn pinned_container_row(
    navigation: &mut HostNavigation,
    container: WorkspacePinnedContainer,
    theme: ThemeTokens,
    metrics: HostNavigationLayoutMetrics,
    window: &mut Window,
    cx: &mut Context<HostNavigation>,
) -> impl IntoElement + 'static {
    let stable_id = container.stable_id();
    let focus_handle = window
        .use_keyed_state(
            format!("host-navigation-container-focus-{stable_id}"),
            cx,
            |_, cx| cx.focus_handle(),
        )
        .read(cx)
        .clone();
    let name = container.name.clone();
    let description = container.description.clone();
    let selected = navigation.selected_machine_id.as_deref() == Some(stable_id.as_str());
    let click_id = stable_id.clone();
    let keyboard_id = stable_id.clone();
    let open_entity = cx.entity().clone();
    let open_id = stable_id.clone();
    let remove_entity = cx.entity().clone();
    let remove_id = stable_id.clone();
    let details_entity = cx.entity().clone();
    let details_id = stable_id.clone();
    let files_entity = cx.entity().clone();
    let files_id = stable_id.clone();
    let row = navigation_row_button(
        format!("host-navigation-container-{stable_id}"),
        selected,
        theme,
        metrics,
    )
    .track_focus(&focus_handle)
    .child(
        host_row_icon_container(selected, true, theme, metrics)
            .relative()
            .child(Icon::new(gpui_kit::assets::IconName::Box).size(theme.metrics.icon_size))
            .children(
                navigation
                    .open_tab_icon(&stable_id)
                    .map(|icon| open_tab_mark(icon, selected, theme)),
            ),
    )
    .child(
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .items_start()
            .gap(px(1.))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(theme.text_sm)
                    .text_color(theme.foreground)
                    .child(name.clone()),
            )
            .child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(theme.text_xs)
                    .text_color(theme.subtle)
                    .child(description),
            ),
    )
    .accessibility_label(crate::locale::text(format!(
        "Container: {name}; click to select, press Enter or double-click to open a terminal"
    )))
    .on_click(
        cx.listener(move |navigation, event: &ClickEvent, window, cx| {
            if is_open_gesture(event) {
                navigation.request_open_pinned_container(click_id.clone(), cx);
            } else if event.click_count() == 1 {
                window.focus(&focus_handle, cx);
                navigation.select_pinned_container(click_id.clone(), cx);
            }
        }),
    )
    .on_key_down(
        cx.listener(move |navigation, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key.eq_ignore_ascii_case("enter")
                && !event.keystroke.modifiers.modified()
            {
                window.prevent_default();
                cx.stop_propagation();
                navigation.request_open_pinned_container(keyboard_id.clone(), cx);
            }
        }),
    )
    .context_menu(move |menu, _, _| {
        let open_entity = open_entity.clone();
        let open_id = open_id.clone();
        let remove_entity = remove_entity.clone();
        let remove_id = remove_id.clone();
        let details_entity = details_entity.clone();
        let details_id = details_id.clone();
        let files_entity = files_entity.clone();
        let files_id = files_id.clone();
        let menu = menu.item(
            PopupMenuItem::new(crate::locale::text("Open container terminal"))
                .icon(IconName::SquareTerminal)
                .on_click(move |_, _, app| {
                    open_entity.update(app, |navigation, cx| {
                        navigation.request_open_pinned_container(open_id.clone(), cx)
                    });
                }),
        );
        let menu = menu.item(
            PopupMenuItem::new(crate::locale::text("Container details"))
                .icon(gpui_kit::assets::IconName::Info)
                .on_click(move |_, _, app| {
                    details_entity.update(app, |navigation, cx| {
                        navigation.request_pinned_container_details(details_id.clone(), cx);
                    });
                }),
        );
        let menu = menu.item(
            PopupMenuItem::new(crate::locale::text("Open files"))
                .icon(gpui_kit::assets::IconName::FolderOpen)
                .on_click(move |_, _, app| {
                    files_entity.update(app, |navigation, cx| {
                        navigation.request_pinned_container_files(files_id.clone(), cx);
                    });
                }),
        );
        menu.separator().item(
            PopupMenuItem::new(crate::locale::text("Remove from sidebar"))
                .danger()
                .icon(gpui_kit::assets::IconName::Trash)
                .on_click(move |_, _, app| {
                    remove_entity.update(app, |navigation, cx| {
                        navigation.request_remove_pinned_container(remove_id.clone(), cx)
                    });
                }),
        )
    });

    div().w_full().pl_4().child(row)
}

fn host_row(
    navigation: &mut HostNavigation,
    host: ManagedHost,
    theme: ThemeTokens,
    metrics: HostNavigationLayoutMetrics,
    window: &mut Window,
    cx: &mut Context<HostNavigation>,
) -> impl IntoElement + 'static {
    let host_id = host.id.clone();
    let dom_id = host_id.as_str().to_owned();
    let focus_handle = window
        .use_keyed_state(
            format!("host-navigation-host-focus-{dom_id}"),
            cx,
            |_, cx| cx.focus_handle(),
        )
        .read(cx)
        .clone();
    let protocol = host.protocol;
    let chosen_icon = host.icon.clone();
    let menu_actions = host_context_menu_actions(&host);
    let can_copy_network_address =
        protocol != RemoteProtocol::Serial && !host.endpoint.host.trim().is_empty();
    let lamps = host
        .serial
        .as_ref()
        .filter(|_| protocol == RemoteProtocol::Serial)
        .map(|serial| {
            let device = serial.device.to_str().unwrap_or_default();
            (navigation.serial_lamps.of(device), navigation.data_rates.of(device))
        });
    let shows_rate = lamps.is_some_and(|(_, rate)| rate.is_some());
    let endpoint = host_endpoint_label(&host);
    let name = host.name.clone();
    let selected = navigation.selected_host.as_ref() == Some(&host_id);
    let pending = navigation
        .pending_host_move
        .as_ref()
        .is_some_and(|pending| pending.host_id == host_id);
    let session_status = navigation.session_projection.get(&host_id).copied();
    let port_key = host
        .serial
        .as_ref()
        .filter(|_| protocol == RemoteProtocol::Serial)
        .map(|serial| serial_port_key(&serial.device.to_string_lossy()));
    let port_in_use = port_key
        .as_ref()
        .is_some_and(|key| navigation.connected_ports.contains(key));
    let open_icon = navigation.open_tab_icon(port_key.as_deref().unwrap_or(host_id.as_str()));
    let (dot_color, dot_label) = if port_in_use {
        port_dot(SerialPortState::Free, theme)
    } else if protocol == RemoteProtocol::Serial {
        port_dot(navigation.serial_ports.state_of(&host), theme)
    } else {
        alive_dot(navigation.reachability.of(&host), theme)
    };
    let dot_label = with_session_label(dot_label, session_status);
    let readonly = navigation.recovery.mode == ConfigurationMode::ReadOnlyRecovery;
    let groups = navigation.groups.clone();
    let current_group = effective_navigation_group(host.group_id.as_deref(), &groups);
    let click_id = host_id.clone();
    let menu_entity = cx.entity().clone();
    let menu_id = host_id.clone();
    let open_label = if menu_actions.show_primary {
        host_primary_action_label(protocol)
    } else {
        crate::locale::text("SFTP is disabled")
    };
    // A connected port cannot be connected again.
    let (menu_open_label, menu_open_icon) = if port_in_use {
        (
            crate::locale::text("Show the open tab"),
            gpui_kit::assets::IconName::AppWindow,
        )
    } else {
        (capitalized(&open_label), remote_protocol_icon_name(protocol))
    };
    let primary_action = primary_host_action(protocol);
    let menu_group_id = current_group.clone();
    let connected_port = serial_port_name(&host_id).is_some();
    let can_drag = !readonly
        && !connected_port
        && navigation.pending_host_move.is_none()
        && !navigation.loading
        && navigation.status.is_none();
    let drag = HostNavigationDrag {
        source_navigation: cx.entity_id(),
        host_id: host_id.clone(),
        revision: host.revision.clone(),
    };
    let drag_entity = cx.entity().clone();
    let preview_title: gpui_kit::SharedString = name.clone().into();

    let row = navigation_row_button(
        format!("host-navigation-host-{dom_id}"),
        selected,
        theme,
        metrics,
    )
    .track_focus(&focus_handle)
    .min_w(px(0.))
    .when_some(
        host.note.clone().filter(|_| connected_port),
        |row, device| row.tooltip(format!("{name}, {device}")),
    )
    .custom(
        ButtonCustomVariant::new(cx)
            .color(if selected {
                theme.selected
            } else {
                theme.sidebar.opacity(0.)
            })
            .foreground(theme.foreground)
            .hover(if selected {
                theme.selected
            } else {
                theme.hover
            })
            .active(theme.selected),
    )
    .child(
        host_row_icon_container(selected, true, theme, metrics)
            .relative()
            .child(
                host_icon(chosen_icon.as_deref(), HostIconKind::Remote(protocol))
                    .size(theme.metrics.icon_size),
            )
            .child(host_dot(dot_color, selected, theme))
            .children(open_icon.map(|icon| open_tab_mark(icon, selected, theme))),
    )
    .child(
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .items_start()
            .gap(px(1.))
            .child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .min_w(px(0.))
                            .truncate()
                            .when(shows_rate, |mut name| {
                                // A long name gives way to the numbers, but only down to "COM16".
                                name.style().flex_shrink = Some(1_000.);
                                name.min_w(px(46.))
                            })
                            .text_size(px(13.))
                            .font_weight(gpui_kit::FontWeight::MEDIUM)
                            .child(name.clone()),
                    )
                    .children(
                        lamps.map(|(lamps, rate)| render_lamps(lamps, rate, theme, window)),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_w(px(0.))
                    .truncate()
                    .text_size(theme.text_xs)
                    .text_color(theme.subtle)
                    .child(endpoint),
            ),
    )
    // An open port needs no spinner; its data rate takes that place.
    .when(!shows_rate, |row| {
        row.child(
            div()
                .w_4()
                .flex_shrink_0()
                .flex()
                .justify_center()
                .when(pending, |slot| {
                    slot.child(Spinner::new().small().color(theme.muted))
                }),
        )
    })
    .accessibility_label({
        let label = if menu_actions.show_primary {
            crate::locale::text(format!(
                "{name}; click to select, double-click or press Enter to {open_label}"
            ))
        } else {
            crate::locale::text(format!("{name}; SFTP is disabled"))
        };
        if can_drag {
            crate::locale::text(format!("{label}; drag to a group"))
        } else {
            label
        }
    })
    .tooltip(dot_label)
    .on_click(
        cx.listener(move |navigation, event: &ClickEvent, window, cx| {
            if is_open_gesture(event) {
                navigation.request_connect(click_id.clone(), false, cx);
            } else if event.click_count() == 1 {
                window.focus(&focus_handle, cx);
                navigation.select_host(click_id.clone(), cx);
            }
        }),
    )
    .context_menu(move |menu, window, cx| {
        let mut menu = menu;
        if menu_actions.show_primary {
            let action_entity = menu_entity.clone();
            let action_id = menu_id.clone();
            let action_label = menu_open_label.clone();
            menu = menu.item(
                PopupMenuItem::new(action_label)
                    .icon(menu_open_icon)
                    .on_click(move |_, _, app| {
                        action_entity.update(app, |navigation, cx| match primary_action {
                            HostPrimaryAction::Connect => {
                                navigation.request_connect(action_id.clone(), true, cx)
                            }
                            HostPrimaryAction::OpenSftp => {
                                navigation.request_open_sftp(action_id.clone(), cx)
                            }
                        });
                    }),
            );
        }
        if connected_port {
            return serial_port_menu(menu, menu_entity.clone(), &host, readonly, window, cx);
        }
        if menu_actions.show_open_files {
            let files_entity = menu_entity.clone();
            let files_id = menu_id.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Open files"))
                    .icon(gpui_kit::assets::IconName::FolderOpen)
                    .on_click(move |_, _, app| {
                        files_entity.update(app, |navigation, cx| {
                            navigation.request_open_sftp(files_id.clone(), cx)
                        });
                    }),
            );
        }
        if menu_actions.show_transfer_tab {
            menu = menu.separator();
            let transfer_entity = menu_entity.clone();
            let transfer_id = menu_id.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("New transfer tab"))
                    .icon(gpui_kit::assets::IconName::ArrowLeftRight)
                    .on_click(move |_, _, app| {
                        transfer_entity.update(app, |navigation, cx| {
                            navigation.request_create_sftp_transfer_tab(transfer_id.clone(), cx)
                        });
                    }),
            );
        }
        if !readonly {
            let group_entity = menu_entity.clone();
            let group_id = menu_group_id.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Add connection to this group…"))
                    .icon(gpui_kit::assets::IconName::FolderPlus)
                    .on_click(move |_, _, app| {
                        group_entity.update(app, |navigation, cx| {
                            navigation.request_create_host(group_id.clone(), true, cx)
                        });
                    }),
            );
        }
        if can_copy_network_address {
            let address_entity = menu_entity.clone();
            let address_id = menu_id.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Copy host IP / hostname"))
                    .icon(gpui_kit::assets::IconName::Copy)
                    .on_click(move |_, _, app| {
                        address_entity.update(app, |navigation, cx| {
                            navigation.request_copy_host_address(address_id.clone(), cx)
                        });
                    }),
            );
        }

        if !readonly {
            menu = menu.separator();
            let edit_entity = menu_entity.clone();
            let edit_id = menu_id.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Edit…"))
                    .icon(gpui_kit::assets::IconName::Pencil)
                    .on_click(move |_, _, app| {
                        edit_entity.update(app, |navigation, cx| {
                            navigation.request_host_action(edit_id.clone(), HostAction::Edit, cx)
                        });
                    }),
            );
            let copy_entity = menu_entity.clone();
            let copy_id = menu_id.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Copy host configuration…"))
                    .icon(gpui_kit::assets::IconName::Copy)
                    .on_click(move |_, _, app| {
                        copy_entity.update(app, |navigation, cx| {
                            navigation.request_host_action(copy_id.clone(), HostAction::Copy, cx)
                        });
                    }),
            );
            if protocol == RemoteProtocol::Sftp {
                let copy_entity = menu_entity.clone();
                let copy_id = menu_id.clone();
                menu = menu.item(
                    PopupMenuItem::new(crate::locale::text("Duplicate as SSH host…"))
                        .icon(gpui_kit::assets::IconName::Copy)
                        .on_click(move |_, _, app| {
                            copy_entity.update(app, |navigation, cx| {
                                navigation.request_host_action(
                                    copy_id.clone(),
                                    HostAction::CopyAsSsh,
                                    cx,
                                );
                            });
                        }),
                );
            }
            menu = append_host_move_menu(
                menu,
                menu_entity.clone(),
                menu_id.clone(),
                host.revision.clone(),
                window,
                cx,
            );
            let delete_entity = menu_entity.clone();
            let delete_id = menu_id.clone();
            menu = menu.separator().item(
                PopupMenuItem::new(crate::locale::text("Delete connection…"))
                    .danger()
                    .icon(gpui_kit::assets::IconName::Trash)
                    .on_click(move |_, _, app| {
                        delete_entity.update(app, |navigation, cx| {
                            navigation.request_host_action(
                                delete_id.clone(),
                                HostAction::Delete,
                                cx,
                            )
                        });
                    }),
            );
        }
        menu
    });
    if can_drag {
        div()
            .id(format!("host-navigation-host-drag-{dom_id}"))
            .w_full()
            .on_drag(drag, move |drag, cursor_offset, window, app| {
                drag_entity.update(app, |navigation, cx| {
                    navigation.begin_host_drag(drag.clone(), window, cx);
                });
                app.new(|_| HostDragPreview {
                    title: preview_title.clone(),
                    icon: host_icon(chosen_icon.as_deref(), HostIconKind::Remote(protocol)),
                    cursor_offset,
                })
            })
            .child(row)
            .into_any_element()
    } else {
        row.into_any_element()
    }
}

fn empty_state(is_first_empty: bool, read_only: bool, theme: ThemeTokens) -> impl IntoElement {
    div()
        .w_full()
        .p_4()
        .flex()
        .flex_col()
        .items_center()
        .gap_2()
        .text_color(theme.muted)
        .child(
            div()
                .p_2()
                .rounded_md()
                .bg(theme.secondary)
                .text_color(theme.accent)
                .child(if is_first_empty {
                    gpui_kit::assets::IconName::Server
                } else {
                    gpui_kit::assets::IconName::Search
                }),
        )
        .child(
            div()
                .text_size(theme.text_sm)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .child(if is_first_empty {
                    crate::locale::text("No connections yet")
                } else {
                    crate::locale::text("No matching connections")
                }),
        )
        .when(is_first_empty, |empty| {
            empty.child(
                div()
                    .text_size(theme.text_xs)
                    .text_color(theme.subtle)
                    .text_center()
                    .child(if read_only {
                        crate::locale::text("Configuration is read-only.")
                    } else {
                        crate::locale::text("Use + below to add or import.")
                    }),
            )
        })
}

fn next_host_drag_scroll_offset(
    pointer: Point<Pixels>,
    viewport: Bounds<Pixels>,
    current_offset: Point<Pixels>,
    max_offset: Point<Pixels>,
) -> Option<Point<Pixels>> {
    const EDGE_ZONE: f32 = 28.;
    const MAX_STEP: f32 = 8.;
    if !viewport.contains(&pointer) {
        return None;
    }
    let distance_from_top = (pointer.y - viewport.top()).as_f32();
    let distance_from_bottom = (viewport.bottom() - pointer.y).as_f32();
    let mut next = current_offset;
    if (0.0..EDGE_ZONE).contains(&distance_from_top) {
        next.y += px(MAX_STEP * (1.0 - distance_from_top / EDGE_ZONE));
    } else if (0.0..EDGE_ZONE).contains(&distance_from_bottom) {
        next.y -= px(MAX_STEP * (1.0 - distance_from_bottom / EDGE_ZONE));
    } else {
        return None;
    }
    next.y = next.y.clamp(-max_offset.y, px(0.));
    (next != current_offset).then_some(next)
}

struct HostDragPreview {
    title: gpui_kit::SharedString,
    icon: Icon,
    cursor_offset: Point<Pixels>,
}

impl Render for HostDragPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx).for_workbench();
        div().child(
            div()
                .relative()
                .left(self.cursor_offset.x)
                .top(self.cursor_offset.y)
                .debug_selector(|| "host-navigation-drag-preview".into())
                .ml_3()
                .mt_3()
                .px_3()
                .py_2()
                .max_w(gpui_kit::rems(16.0))
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.panel)
                .text_color(theme.foreground)
                .child(self.icon.clone().size_4())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .whitespace_nowrap()
                        .child(self.title.clone()),
                ),
        )
    }
}

pub(super) fn host_row_icon_container(
    selected: bool,
    enabled: bool,
    theme: ThemeTokens,
    metrics: HostNavigationLayoutMetrics,
) -> gpui_kit::Div {
    let background = if selected {
        theme.panel
    } else {
        theme.secondary
    };
    let border = if selected {
        theme.accent.opacity(0.35)
    } else {
        theme.border.opacity(0.45)
    };
    let foreground = if !enabled {
        theme.muted
    } else if selected {
        theme.accent
    } else {
        theme.foreground
    };
    div()
        .size(px(metrics.icon_size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.control_radius)
        .border_1()
        .border_color(border)
        .bg(background)
        .text_color(foreground)
}

/// Green and red only when the check is on and has an answer.
fn alive_dot(alive: HostAlive, theme: ThemeTokens) -> (gpui_kit::Hsla, Option<&'static str>) {
    match alive {
        HostAlive::NotChecked => (theme.subtle, None),
        HostAlive::Checking => (theme.subtle, Some("Checking whether the host answers")),
        HostAlive::Yes => (theme.success, Some("The host answers")),
        HostAlive::No => (theme.error, Some("The host does not answer")),
    }
}

fn port_dot(port: SerialPortState, theme: ThemeTokens) -> (gpui_kit::Hsla, Option<&'static str>) {
    match port {
        SerialPortState::Missing => (theme.subtle, Some("The device is not connected")),
        SerialPortState::Free => (theme.success, Some("The device is connected")),
        SerialPortState::Busy => (
            theme.error,
            Some("At the last check another program had the port"),
        ),
    }
}

fn with_session_label(
    label: Option<&'static str>,
    session: Option<HostSessionStatus>,
) -> gpui_kit::SharedString {
    match (label.map(crate::locale::text), session) {
        (None, _) => session_status_label(session),
        (Some(label), None) => label,
        (Some(label), Some(_)) => format!("{label} · {}", session_status_label(session)).into(),
    }
}

pub(super) fn host_dot(color: gpui_kit::Hsla, selected: bool, theme: ThemeTokens) -> impl IntoElement {
    let cutout = if selected {
        theme.selected
    } else {
        theme.sidebar
    };
    div()
        .absolute()
        .bottom(px(-2.))
        .right(px(-2.))
        .size(px(9.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(cutout)
        .child(div().size(px(5.)).rounded_full().bg(color))
}

/// Tells in the corner of the icon that the row has an open tab.
pub(super) fn open_tab_mark(
    icon: gpui_kit::assets::IconName,
    selected: bool,
    theme: ThemeTokens,
) -> impl IntoElement {
    let cutout = if selected {
        theme.selected
    } else {
        theme.sidebar
    };
    div()
        .absolute()
        .top(px(-5.))
        .right(px(-5.))
        .size(px(14.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .bg(cutout)
        .child(
            Icon::new(icon)
                .size(px(11.))
                .text_color(theme.accent),
        )
}

fn session_status_label(status: Option<HostSessionStatus>) -> gpui_kit::SharedString {
    match status {
        Some(HostSessionStatus::Opening) => crate::locale::text("A workspace session is opening"),
        Some(HostSessionStatus::Ready) => crate::locale::text("This host has a ready session"),
        Some(HostSessionStatus::Failed) => {
            crate::locale::text("A session for this host failed to open")
        }
        None => crate::locale::text("No open workspace session"),
    }
}

fn host_endpoint_label(host: &ManagedHost) -> gpui_kit::SharedString {
    // A serial port has no network port; its speed is what tells two setups apart.
    if let (RemoteProtocol::Serial, Some(serial)) = (host.protocol, &host.serial) {
        let speed = serial.baud_rate;
        if serial_port_name(&host.id).is_none() {
            return format!("{}, speed: {speed}", serial.device.display()).into();
        }
        // The name of a connected port is already shown above.
        return match host.note.as_deref() {
            Some(device) => format!("speed: {speed} · {device}").into(),
            None => format!("speed: {speed}").into(),
        };
    }
    let endpoint = &host.endpoint;
    if endpoint.username.trim().is_empty() {
        format!("{}:{}", endpoint.host, endpoint.port).into()
    } else {
        format!("{}@{}:{}", endpoint.username, endpoint.host, endpoint.port).into()
    }
}

fn is_navigation_configuration_path(path: &str) -> bool {
    let path = path.replace('\\', "/");
    path == "hosts/groups.toml"
        || (path.starts_with("hosts/") && path.ends_with(".toml"))
        || (path.starts_with("profiles/") && path.ends_with(".toml"))
        || path.starts_with("profile-transactions/")
}

fn load_error_message(error: &dustterm_application::AppError) -> String {
    let english = match error.public_code() {
        dustterm_application::PublicErrorCode::ConfigurationCorrupt => {
            "Host configuration needs recovery"
        }
        dustterm_application::PublicErrorCode::Cancelled => "Loading the host list was cancelled",
        _ => "Could not load the host list",
    };
    crate::locale::text(english).to_string()
}

impl Drop for HostNavigation {
    fn drop(&mut self) {
        self.configuration_watch_cancellation.cancel();
        self.host_drag_task = None;
    }
}

fn merge_session_status(left: HostSessionStatus, right: HostSessionStatus) -> HostSessionStatus {
    match (left, right) {
        (HostSessionStatus::Ready, _) | (_, HostSessionStatus::Ready) => HostSessionStatus::Ready,
        (HostSessionStatus::Opening, _) | (_, HostSessionStatus::Opening) => {
            HostSessionStatus::Opening
        }
        _ => HostSessionStatus::Failed,
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/host_navigation.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/unit/host_navigation_drag.rs"]
mod drag_tests;
