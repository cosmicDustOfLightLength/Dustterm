//! The group of connected serial ports: it fills and empties itself and is never saved.

use std::{path::PathBuf, sync::Arc, time::Duration};

use dustterm_application::{
    ApplicationTaskExecutor,
    platform::DesktopNotificationService,
    connections::{
        SerialPortDescriptor, SerialPortService,
        management::{HostGroup, HostManagementService, ManagedHost},
        serial_port_hosts::{
            compare_serial_port_names, serial_port_description, serial_port_host_id,
            serial_port_is_busy,
            serial_port_is_connected, serial_port_name,
        },
    },
    preferences::settings::SerialPortSettings,
};
use dustterm_domain::{connections::RemoteProtocol, identity::HostId};
use gpui_kit::{
    Context, Entity,
    component::menu::{PopupMenu, PopupMenuItem},
};

use super::host_navigation::{HostNavigation, HostNavigationEvent};
use crate::features::serial_toolbar::speed_choices;

pub(super) const SERIAL_GROUP_ID: &str = "dustterm.serial-ports";
/// Kept in the window state next to the expanded groups. The group starts expanded, so only the
/// opposite has to be remembered.
pub(super) const SERIAL_GROUP_COLLAPSED: &str = "dustterm.serial-ports.collapsed";
const PAUSE: Duration = Duration::from_secs(1);

/// What the dot of a serial port tells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SerialPortState {
    /// The device is not in the system.
    Missing,
    /// Also when it is open in Dustterm itself.
    Free,
    Busy,
}

#[derive(Default)]
pub(super) struct SerialPortGroup {
    ports: Vec<SerialPortDescriptor>,
    settings: SerialPortSettings,
    hosts: Vec<ManagedHost>,
}

impl SerialPortGroup {
    pub(super) fn lamp_blink(&self) -> u64 {
        self.settings.lamp_blink.into()
    }

    pub(super) fn shows_data_rate(&self) -> bool {
        self.settings.show_data_rate
    }

    pub(super) fn group_name(&self) -> gpui_kit::SharedString {
        super::host_icon_select::program_group_name(&self.settings.group_name, "Connected serial ports")
    }

    pub(super) fn group_icon(&self) -> Option<String> {
        Some(self.settings.group_icon.clone()).filter(|icon| !icon.is_empty())
    }

    pub(super) fn pinned(&self) -> bool {
        self.settings.group_pinned
    }

    pub(super) fn visible(&self) -> bool {
        self.settings.show_group
    }

    pub(super) fn hosts(&self) -> &[ManagedHost] {
        &self.hosts
    }

    pub(super) fn state_of(&self, host: &ManagedHost) -> SerialPortState {
        let device = host.serial.as_ref().and_then(|serial| serial.device.to_str());
        let Some(device) = device.filter(|device| serial_port_is_connected(device, &self.ports))
        else {
            return SerialPortState::Missing;
        };
        if serial_port_is_busy(device, &self.ports) {
            SerialPortState::Busy
        } else {
            SerialPortState::Free
        }
    }

    pub(super) fn filtered(&self, query: &str) -> Vec<ManagedHost> {
        let query = query.trim().to_lowercase();
        self.hosts
            .iter()
            .filter(|host| {
                query.is_empty()
                    || host.name.to_lowercase().contains(&query)
                    || host
                        .note
                        .as_ref()
                        .is_some_and(|note| note.to_lowercase().contains(&query))
            })
            .cloned()
            .collect()
    }

    pub(super) fn as_group(&self) -> HostGroup {
        HostGroup {
            id: SERIAL_GROUP_ID.to_owned(),
            name: self.group_name().to_string(),
            icon: self.group_icon(),
            sort_order: i64::MIN,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn rebuild(&mut self, service: &HostManagementService) {
        self.hosts.clear();
        if !self.settings.show_group {
            return;
        }
        for port in &self.ports {
            let Some(id) = serial_port_host_id(&port.name) else {
                continue;
            };
            if self.hosts.iter().any(|host| host.id == id) {
                continue;
            }
            if let Some(mut host) = service.serial_port_host(&id) {
                host.note = serial_port_description(port);
                self.hosts.push(host);
            }
        }
        self.hosts
            .sort_by(|left, right| compare_serial_port_names(&left.name, &right.name));
    }
}

impl HostNavigation {
    /// A saved host or a connected serial port.
    pub(super) fn host(&self, host_id: &HostId) -> Option<&ManagedHost> {
        self.rows
            .iter()
            .chain(self.serial_ports.hosts())
            .find(|host| &host.id == host_id)
    }

    /// The device of a saved serial host or of a port that is not connected now.
    pub(crate) fn serial_device(&self, host_id: &HostId) -> Option<PathBuf> {
        match self.host(host_id) {
            Some(host) => host.serial.as_ref().map(|serial| serial.device.clone()),
            None => serial_port_name(host_id).map(PathBuf::from),
        }
    }

    pub(crate) fn set_serial_port_settings(
        &mut self,
        settings: &SerialPortSettings,
        cx: &mut Context<Self>,
    ) {
        if self.serial_ports.settings == *settings {
            return;
        }
        self.serial_ports.settings = settings.clone();
        self.hosts.set_serial_port_settings(settings.clone());
        self.serial_ports.rebuild(&self.hosts);
        cx.notify();
    }

    pub(crate) fn watch_serial_ports(
        &mut self,
        service: Arc<SerialPortService>,
        notifications: Option<Arc<DesktopNotificationService>>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            // The ports of the last listing; nothing is known after a pause in the listings.
            let mut known: Option<Vec<SerialPortDescriptor>> = None;
            loop {
                let Ok(executor) = this.update(cx, |navigation, _| {
                    let saved = |host: &ManagedHost| host.protocol == RemoteProtocol::Serial;
                    (navigation.serial_ports.visible()
                        || navigation.serial_ports.settings.notify_changes
                        || navigation.rows.iter().any(saved))
                        .then(|| navigation.executor.clone())
                }) else {
                    return;
                };
                if executor.is_none() {
                    known = None;
                }
                if let Some(executor) = executor {
                    let service = service.clone();
                    let ports = executor
                        .clone()
                        .run(move |cancel| async move { service.list(cancel).await })
                        .await;
                    // After a failed listing the last known ports stay until the next try.
                    if let Ok(ports) = ports {
                        let changes = known.as_deref().map(|known| port_changes(known, &ports));
                        known = Some(ports.clone());
                        let _ = this.update(cx, |navigation, cx| {
                            navigation.set_connected_ports(ports, cx);
                            if navigation.serial_ports.settings.notify_changes
                                && let Some((notifications, changes)) =
                                    notifications.clone().zip(changes)
                            {
                                announce(notifications, changes, executor, cx);
                            }
                        });
                    }
                }
                cx.background_executor().timer(PAUSE).await;
            }
        })
        .detach();
    }

    pub(super) fn set_connected_ports(
        &mut self,
        mut ports: Vec<SerialPortDescriptor>,
        cx: &mut Context<Self>,
    ) {
        ports.sort_by(|left, right| compare_serial_port_names(&left.name, &right.name));
        if self.serial_ports.ports == ports {
            return;
        }
        self.serial_ports.ports = ports;
        self.serial_ports.rebuild(&self.hosts);
        if self
            .selected_host
            .as_ref()
            .is_some_and(|selected| self.host(selected).is_none())
        {
            self.selected_host = None;
        }
        cx.notify();
    }
}

struct PortChanges {
    connected: Vec<String>,
    disconnected: Vec<String>,
}

fn port_changes(before: &[SerialPortDescriptor], now: &[SerialPortDescriptor]) -> PortChanges {
    let missing_in = |other: &[SerialPortDescriptor], ports: &[SerialPortDescriptor]| {
        let mut ports: Vec<_> = ports
            .iter()
            .filter(|port| !other.iter().any(|known| known.name == port.name))
            .collect();
        ports.sort_by(|left, right| compare_serial_port_names(&left.name, &right.name));
        ports
            .into_iter()
            .map(|port| match serial_port_description(port) {
                Some(description) => format!("{}: {description}", port.name),
                None => port.name.clone(),
            })
            .collect()
    };
    PortChanges {
        connected: missing_in(before, now),
        disconnected: missing_in(now, before),
    }
}

/// Runs beside the listing of ports, because a system service may answer slowly.
fn announce(
    notifications: Arc<DesktopNotificationService>,
    changes: PortChanges,
    executor: ApplicationTaskExecutor,
    cx: &mut Context<HostNavigation>,
) {
    if changes.connected.is_empty() && changes.disconnected.is_empty() {
        return;
    }
    cx.spawn(async move |_, _| {
        let result = executor
            .run(move |_| async move {
                for (connected, ports) in
                    [(false, changes.disconnected), (true, changes.connected)]
                {
                    if !ports.is_empty() {
                        notifications
                            .notify_serial_ports(connected, &ports.join(", "))
                            .await?;
                    }
                }
                Ok(())
            })
            .await;
        if let Err(error) = result {
            tracing::warn!(
                event = "SERIAL_PORT_NOTIFICATION_FAILED",
                code = error.public_code().as_str()
            );
        }
    })
    .detach();
}

/// Items for a port that is not saved: the speed of the next connection and saving it as a host.
pub(super) fn serial_port_menu(
    menu: PopupMenu,
    entity: Entity<HostNavigation>,
    host: &ManagedHost,
    readonly: bool,
    window: &mut gpui_kit::Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let Some(port) = serial_port_name(&host.id).filter(|_| !readonly) else {
        return menu;
    };
    let speed = host.serial.as_ref().map_or(0, |serial| serial.baud_rate);
    let speed_entity = entity.clone();
    let host_id = host.id.clone();
    menu.submenu(
        crate::locale::text("Port speed"),
        window,
        cx,
        move |mut menu, _, _| {
            for choice in speed_choices(speed) {
                let entity = speed_entity.clone();
                let port = port.clone();
                menu = menu.item(
                    PopupMenuItem::new(choice.to_string())
                        .checked(choice == speed)
                        .on_click(move |_, _, app| {
                            entity.update(app, |_, cx| {
                                cx.emit(HostNavigationEvent::SerialPortSpeedChosen {
                                    port: port.clone(),
                                    speed: choice,
                                });
                            });
                        }),
                );
            }
            menu
        },
    )
    .separator()
    .item(
        PopupMenuItem::new(crate::locale::text("Save as host…"))
            .icon(gpui_kit::assets::IconName::Plus)
            .on_click(move |_, _, app| {
                entity.update(app, |_, cx| {
                    cx.emit(HostNavigationEvent::CopyHostRequested {
                        host_id: host_id.clone(),
                    });
                });
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn port(name: &str, product: Option<&str>) -> SerialPortDescriptor {
        SerialPortDescriptor {
            name: name.to_owned(),
            manufacturer: None,
            product: product.map(str::to_owned),
            vendor_id: None,
            product_id: None,
            busy: false,
        }
    }

    #[test]
    fn only_plugged_in_and_unplugged_ports_are_announced() {
        let before = [port("COM3", None), port("COM5", Some("CP210x (COM5)"))];
        let mut taken = port("COM3", None);
        taken.busy = true;
        let now = [taken, port("COM16", Some("USB-SERIAL CH340 (COM16)")), port("COM7", None)];
        let changes = port_changes(&before, &now);
        assert_eq!(changes.connected, ["COM7", "COM16: USB-SERIAL CH340"]);
        assert_eq!(changes.disconnected, ["COM5: CP210x"]);
        let none = port_changes(&now, &now);
        assert!(none.connected.is_empty() && none.disconnected.is_empty());
    }
}
