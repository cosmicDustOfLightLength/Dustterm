//! Connected serial ports as hosts that are never saved to a file.

use dustterm_domain::{
    connections::{HostEndpoint, RemoteProtocol},
    identity::HostId,
    preferences::ConfigRevision,
    sessions::SerialSessionTarget,
};

use super::{
    SerialPortDescriptor,
    management::{HostAuthenticationMode, HostSftpOptions, HostTerminalOptions, ManagedHost},
};
use crate::preferences::settings::SerialPortSettings;

/// The dot keeps these identifiers apart from saved hosts, which are named by a UUID.
const PREFIX: &str = "serial-port.";

/// The identifier is stable, so an open tab and its port find each other after a restart.
pub fn serial_port_host_id(port: &str) -> Option<HostId> {
    device_host_id(PREFIX, port)
}

/// The port behind an identifier, or `None` for a saved host.
pub fn serial_port_name(host_id: &HostId) -> Option<String> {
    device_name(PREFIX, host_id.as_str())
}

/// Writes the name of a device into an identifier with the characters allowed there.
pub(super) fn device_host_id(prefix: &str, name: &str) -> Option<HostId> {
    let mut id = prefix.to_owned();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() {
            id.push(char::from(byte));
        } else {
            id.push_str(&format!("_{byte:02x}"));
        }
    }
    (!name.trim().is_empty())
        .then(|| HostId::parse(&id).ok())
        .flatten()
}

/// The device behind an identifier made by [`device_host_id`] with the same prefix.
pub(super) fn device_name(prefix: &str, id: &str) -> Option<String> {
    let mut encoded = id.strip_prefix(prefix)?.bytes();
    let mut name = Vec::new();
    while let Some(byte) = encoded.next() {
        name.push(match byte {
            b'_' => {
                let digits = [encoded.next()?, encoded.next()?];
                u8::from_str_radix(std::str::from_utf8(&digits).ok()?, 16).ok()?
            }
            byte => byte,
        });
    }
    let name = String::from_utf8(name).ok()?;
    (!name.trim().is_empty() && !name.chars().any(char::is_control)).then_some(name)
}

pub(super) fn serial_port_host(
    host_id: &HostId,
    settings: &SerialPortSettings,
) -> Option<ManagedHost> {
    let name = serial_port_name(host_id)?;
    let speed = settings.speed_of(&name);
    Some(ManagedHost {
        icon: None,
        id: host_id.clone(),
        group_id: None,
        name: name.clone(),
        note: None,
        protocol: RemoteProtocol::Serial,
        endpoint: HostEndpoint {
            host: name.clone(),
            port: 0,
            username: String::new(),
        },
        authentication: None,
        authentication_mode: HostAuthenticationMode::Agent,
        serial: Some(SerialSessionTarget {
            baud_rate: speed,
            ..SerialSessionTarget::new(name.into())
        }),
        tags: Vec::new(),
        sort_order: 0,
        alive_check: None,
        connect_timeout_ms: 30_000,
        keepalive_interval_ms: None,
        terminal_options: HostTerminalOptions::default(),
        sftp_options: HostSftpOptions {
            enabled: false,
            ..HostSftpOptions::default()
        },
        created_at: String::new(),
        updated_at: String::new(),
        revision: ConfigRevision::from_sha256("serial-port".to_owned()),
    })
}

/// What is connected, such as "USB-SERIAL CH340". Windows repeats the port name in brackets.
pub fn serial_port_description(port: &SerialPortDescriptor) -> Option<String> {
    let text = port.product.as_deref().or(port.manufacturer.as_deref())?;
    let text = text.replace(&format!("({})", port.name), "");
    let text = text.trim();
    (!text.is_empty() && !text.chars().any(char::is_control)).then(|| text.to_owned())
}

/// Windows ignores the case and also takes the long form `\\.\COM16`.
fn plain_name(name: &str) -> String {
    name.trim_start_matches(r"\\.\").to_lowercase()
}

/// The same for every name of one port: `COM16`, `\\.\com16`, or a Linux link to the device.
pub fn serial_port_key(device: &str) -> String {
    let path = device
        .starts_with('/')
        .then(|| std::fs::canonicalize(device).ok())
        .flatten();
    plain_name(path.as_deref().and_then(|path| path.to_str()).unwrap_or(device))
}

/// Whether another program has the port of a host.
pub fn serial_port_is_busy(device: &str, ports: &[SerialPortDescriptor]) -> bool {
    ports.iter().filter(|port| port.busy).any(|port| {
        plain_name(&port.name) == plain_name(device)
            // Linux links such as /dev/serial/by-id lead to the listed port.
            || (device.starts_with('/')
                && std::fs::canonicalize(device).is_ok_and(|path| path.as_os_str() == port.name.as_str()))
    })
}

/// Whether the device of a host is among the connected ports.
pub fn serial_port_is_connected(device: &str, ports: &[SerialPortDescriptor]) -> bool {
    ports.iter().any(|port| plain_name(&port.name) == plain_name(device))
        // Linux links such as /dev/serial/by-id are not listed.
        || (device.starts_with('/') && std::path::Path::new(device).exists())
}

/// `COM3` before `COM16`.
pub fn compare_serial_port_names(left: &str, right: &str) -> std::cmp::Ordering {
    let split = |name: &str| {
        let base = name.trim_end_matches(|character: char| character.is_ascii_digit());
        let number = name[base.len()..].parse::<u64>().ok();
        (base.to_owned(), number)
    };
    split(left)
        .cmp(&split(right))
        .then_with(|| left.cmp(right))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_of_one_port_have_one_key() {
        assert_eq!(serial_port_key(r"\\.\COM16"), serial_port_key("com16"));
        assert_ne!(serial_port_key("COM1"), serial_port_key("COM16"));
    }

    #[test]
    fn a_port_and_its_identifier_lead_to_each_other() {
        for port in ["COM16", "/dev/ttyUSB0", "/dev/cu.usb-żółty_1"] {
            let id = serial_port_host_id(port).unwrap();
            assert!(
                id.as_str()
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
            );
            assert_eq!(serial_port_name(&id).as_deref(), Some(port));
        }
        assert_eq!(serial_port_host_id(" "), None);
        assert_eq!(serial_port_name(&HostId::new()), None);
        assert_eq!(serial_port_name(&HostId::parse("serial-port._0a").unwrap()), None);
        assert_eq!(serial_port_name(&HostId::parse("serial-port._f").unwrap()), None);
    }

    #[test]
    fn the_speed_of_the_port_wins_over_the_default() {
        let mut settings = SerialPortSettings::default();
        settings.speeds.insert("COM16".to_owned(), 9_600);
        let speed = |port: &str| {
            let host = serial_port_host(&serial_port_host_id(port).unwrap(), &settings).unwrap();
            assert_eq!(host.name, port);
            host.serial.unwrap().baud_rate
        };
        assert_eq!(speed("COM16"), 9_600);
        assert_eq!(speed("COM3"), 115_200);
    }

    #[test]
    fn descriptions_do_not_repeat_the_port() {
        let mut port = SerialPortDescriptor {
            name: "COM16".to_owned(),
            manufacturer: Some("wch.cn".to_owned()),
            product: Some("USB-SERIAL CH340 (COM16)".to_owned()),
            vendor_id: None,
            product_id: None,
            busy: false,
        };
        assert_eq!(serial_port_description(&port).as_deref(), Some("USB-SERIAL CH340"));
        port.product = None;
        assert_eq!(serial_port_description(&port).as_deref(), Some("wch.cn"));
        port.manufacturer = None;
        assert_eq!(serial_port_description(&port), None);
    }

    #[test]
    fn a_saved_device_is_found_among_connected_ports() {
        let ports = [SerialPortDescriptor {
            name: "COM16".to_owned(),
            manufacturer: None,
            product: None,
            vendor_id: None,
            product_id: None,
            busy: false,
        }];
        for device in ["COM16", "com16", r"\\.\COM16"] {
            assert!(serial_port_is_connected(device, &ports), "{device}");
        }
        for device in ["COM1", "COM160", "/dev/no-such-port"] {
            assert!(!serial_port_is_connected(device, &ports), "{device}");
        }
    }

    #[test]
    fn ports_are_sorted_by_number() {
        let mut ports = ["COM16", "COM3", "/dev/ttyUSB1", "/dev/ttyACM0"];
        ports.sort_by(|left, right| compare_serial_port_names(left, right));
        assert_eq!(ports, ["/dev/ttyACM0", "/dev/ttyUSB1", "COM3", "COM16"]);
    }
}
