//! Connects open serial terminals again when their device comes back.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use dustterm_domain::{
    identity::{PaneId, TabId},
    sessions::SessionTarget,
};
use dustterm_application::{
    connections::serial_port_hosts::serial_port_is_connected, workspace::WorkspaceTargetRef,
};
use gpui_kit::{App, Context, Window};

use super::{RootView, workspace_runtime::RuntimePanePhase};

const PAUSE: Duration = Duration::from_secs(1);
/// A fresh port may refuse for a moment, or another program may hold it.
const TRIES: u8 = 15;

#[derive(Default)]
pub(super) struct SerialReconnects {
    tries: HashMap<PaneId, u8>,
    /// Their failures are expected and not shown as messages.
    quiet: HashSet<PaneId>,
    /// Disconnected by the user, for example to flash the device with another program.
    pub(super) released: HashSet<PaneId>,
}

impl SerialReconnects {
    /// Chooses the panes to connect now. A device that disappears gets all its tries back.
    fn due(&mut self, lost: Vec<(PaneId, bool)>) -> Vec<PaneId> {
        self.tries
            .retain(|pane_id, _| lost.iter().any(|(id, present)| id == pane_id && *present));
        lost.into_iter()
            .filter(|(_, present)| *present)
            .filter_map(|(pane_id, _)| {
                let tries = self.tries.entry(pane_id.clone()).or_default();
                (*tries < TRIES).then(|| {
                    *tries += 1;
                    pane_id
                })
            })
            .collect()
    }

    pub(super) fn take_quiet(&mut self, pane_id: &PaneId) -> bool {
        self.quiet.remove(pane_id)
    }
}

struct LostPort {
    pane_id: PaneId,
    tab_id: TabId,
    device: String,
}

impl RootView {
    pub(super) fn watch_lost_serial_ports(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(service) = self.services.serial_ports.clone() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(PAUSE).await;
                let Ok((executor, wanted)) = this.update(cx, |root, cx| {
                    let wanted = !root.lost_serial_ports(cx).is_empty();
                    if !wanted {
                        root.serial_reconnects.tries.clear();
                    }
                    (root.services.executor.clone(), wanted)
                }) else {
                    return;
                };
                if !wanted {
                    continue;
                }
                let service = service.clone();
                let Ok(ports) = executor
                    .run(move |cancel| async move { service.list(cancel).await })
                    .await
                else {
                    continue;
                };
                let _ = this.update_in(cx, |root, window, cx| {
                    let present = |device: &str| serial_port_is_connected(device, &ports);
                    root.reconnect_serial_ports(present, window, cx);
                });
            }
        })
        .detach();
    }

    /// Open tabs whose device is gone or could not be opened.
    fn lost_serial_ports(&self, cx: &App) -> Vec<LostPort> {
        let enabled = self
            .settings_snapshot
            .as_ref()
            .is_some_and(|settings| settings.serial_ports.auto_reconnect);
        if !enabled || self.host_shutdown_requested {
            return Vec::new();
        }
        self.workspace_runtime
            .panes()
            .filter(|(pane_id, _)| !self.serial_reconnects.released.contains(*pane_id))
            .filter_map(|(pane_id, pane)| {
                let device = match (pane.target.as_ref(), pane.persisted.target.as_ref()) {
                    (Some(SessionTarget::Serial(target)), _) => target.device.clone(),
                    (None, Some(WorkspaceTargetRef::Serial { host_id })) => {
                        let hosts = self.host_navigation.as_ref()?.read(cx);
                        hosts.serial_device(host_id)?
                    }
                    _ => return None,
                };
                let lost = match pane.phase {
                    RuntimePanePhase::Ready => {
                        self.pane_session_disconnected(pane_id)
                            && self
                                .session_action_projection(pane_id)
                                .is_some_and(|action| !action.busy)
                    }
                    // Restored at start or opened while the device was not there.
                    RuntimePanePhase::RestoreFailed => pane.session_id.is_none(),
                    _ => false,
                };
                lost.then(|| LostPort {
                    pane_id: pane_id.clone(),
                    tab_id: pane.tab_id.clone(),
                    device: device.to_string_lossy().into_owned(),
                })
            })
            .collect()
    }

    fn reconnect_serial_ports(
        &mut self,
        present: impl Fn(&str) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lost = self.lost_serial_ports(cx);
        let due = self.serial_reconnects.due(
            lost.iter()
                .map(|port| (port.pane_id.clone(), present(&port.device)))
                .collect(),
        );
        for port in lost.into_iter().filter(|port| due.contains(&port.pane_id)) {
            let Some(pane) = self.workspace_runtime.pane(&port.pane_id) else {
                continue;
            };
            tracing::info!(device = port.device, "The serial device is back; connecting its tab");
            if pane.phase == RuntimePanePhase::RestoreFailed {
                let persisted = pane.persisted.clone();
                let split_pending = self
                    .workspace_controller
                    .as_ref()
                    .is_none_or(|controller| controller.pending_resource_operation().is_some());
                if !split_pending {
                    self.restore_workspace_pane(port.tab_id, persisted, cx);
                }
            } else if let Some(action) = self.session_action_projection(&port.pane_id) {
                self.serial_reconnects.quiet.insert(port.pane_id.clone());
                self.reconnect_workspace_pane(
                    port.tab_id,
                    port.pane_id,
                    action.binding,
                    window,
                    cx,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_returning_device_is_tried_a_limited_number_of_times() {
        let pane = PaneId::new();
        let mut reconnects = SerialReconnects::default();
        let mut due = |present| reconnects.due(vec![(pane.clone(), present)]).len();
        assert_eq!(due(false), 0);
        for _ in 0..TRIES {
            assert_eq!(due(true), 1);
        }
        assert_eq!(due(true), 0);
        assert_eq!(due(false), 0);
        assert_eq!(due(true), 1);
    }
}
