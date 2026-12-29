//! Icons for host types and protocols, defined once for every place that shows them.

use gpui_kit::{assets::IconName, component::Icon};
use dustterm_domain::connections::RemoteProtocol;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HostIconKind {
    Remote(RemoteProtocol),
    Local,
}

pub(crate) const fn host_icon_name(kind: HostIconKind) -> IconName {
    match kind {
        HostIconKind::Remote(RemoteProtocol::Ssh) => IconName::Server,
        HostIconKind::Remote(RemoteProtocol::Sftp) => IconName::FolderOpen,
        HostIconKind::Remote(RemoteProtocol::Telnet) => IconName::Terminal,
        HostIconKind::Remote(RemoteProtocol::Serial) => IconName::Cable,
        HostIconKind::Local => IconName::SquareTerminal,
    }
}

pub(crate) const fn remote_protocol_icon_name(protocol: RemoteProtocol) -> IconName {
    host_icon_name(HostIconKind::Remote(protocol))
}

pub(crate) const fn editor_protocol_icon_name(protocol: Option<RemoteProtocol>) -> IconName {
    match protocol {
        Some(protocol) => remote_protocol_icon_name(protocol),
        None => host_icon_name(HostIconKind::Local),
    }
}

pub(crate) const fn local_host_icon_name() -> IconName {
    host_icon_name(HostIconKind::Local)
}

/// The icon chosen by the user or, without a choice, the one of the host type.
pub(crate) fn host_icon(chosen: Option<&str>, kind: HostIconKind) -> Icon {
    Icon::new(super::host_icon_select::chosen_icon(chosen).unwrap_or(host_icon_name(kind)))
}

#[cfg(test)]
#[path = "../../../tests/unit/connections_host_icons.rs"]
mod tests;
