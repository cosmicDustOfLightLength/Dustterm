//! RX and TX lamps of serial ports: dark at rest, blinking while bytes pass, as on old modems.

use std::{collections::HashMap, sync::Arc, time::Duration};

use dustterm_application::sessions::{SerialDebugRegistry, SerialTraffic};
use dustterm_domain::connections::RemoteProtocol;
use gpui_kit::{BoxShadow, Context, Hsla, IntoElement, div, point, prelude::*, px, rgb};

use super::host_navigation::HostNavigation;
use crate::theme::ThemeTokens;

/// Nothing is open, so there is nothing to show.
const IDLE: Duration = Duration::from_millis(300);
const AMBER: u32 = 0xffb000;
const GREEN: u32 = 0x5dff6e;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Lamps {
    pub(super) rx: bool,
    pub(super) tx: bool,
}

#[derive(Default)]
pub(super) struct SerialLamps {
    ports: HashMap<String, (SerialTraffic, Lamps)>,
}

impl SerialLamps {
    pub(super) fn of(&self, device: &str) -> Lamps {
        self.ports
            .get(device)
            .map(|(_, lamps)| *lamps)
            .unwrap_or_default()
    }

    /// Takes the counters of the open ports. Returns whether any lamp changed.
    fn update(&mut self, open: Vec<(String, SerialTraffic)>) -> bool {
        let before = std::mem::take(&mut self.ports);
        let mut changed = before
            .iter()
            .any(|(device, (_, lamps))| {
                *lamps != Lamps::default() && !open.iter().any(|(name, _)| name == device)
            });
        for (device, now) in open {
            let (seen, lit) = before.get(&device).copied().unwrap_or_default();
            // A lit lamp always goes dark for one step, so steady traffic blinks. Bytes that
            // came meanwhile are not marked as seen and light it again.
            let step = |now: u64, seen: u64, lit: bool| {
                let light = !lit && now != seen && now != 0;
                (if lit { seen } else { now }, light)
            };
            let (received, rx) = step(now.received, seen.received, lit.rx);
            let (sent, tx) = step(now.sent, seen.sent, lit.tx);
            let lamps = Lamps { rx, tx };
            changed |= lamps != lit;
            self.ports
                .insert(device, (SerialTraffic { received, sent }, lamps));
        }
        changed
    }
}

impl HostNavigation {
    pub(crate) fn watch_serial_traffic(
        &mut self,
        registry: Arc<dyn SerialDebugRegistry>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Ok(pause) = this.update(cx, |navigation, cx| {
                let mut open = navigation
                    .rows
                    .iter()
                    .chain(navigation.serial_ports.hosts())
                    .filter(|host| host.protocol == RemoteProtocol::Serial)
                    .filter_map(|host| host.serial.as_ref()?.device.to_str())
                    .filter_map(|device| Some((device.to_owned(), registry.traffic(device)?)))
                    .collect::<Vec<_>>();
                // A saved host and the connected port can be the same device.
                open.sort_by(|left, right| left.0.cmp(&right.0));
                open.dedup_by(|left, right| left.0 == right.0);
                // How long a lamp stays lit, and the pause before it can light again.
                let blink = Duration::from_millis(navigation.serial_ports.lamp_blink());
                let pause = if open.is_empty() { IDLE } else { blink };
                if navigation.serial_lamps.update(open) {
                    cx.notify();
                }
                pause
            }) {
                cx.background_executor().timer(pause).await;
            }
        })
        .detach();
    }
}

pub(super) fn render_lamps(lamps: Lamps, theme: ThemeTokens) -> impl IntoElement {
    let lamp = |id: &'static str, label: &'static str, lit: bool, color: u32| {
        let color: Hsla = rgb(color).into();
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(3.))
            .child(label)
            .child(
                div()
                    .size(px(7.))
                    .rounded_full()
                    .border_1()
                    .border_color(color.opacity(if lit { 1. } else { 0.35 }))
                    .bg(color.opacity(if lit { 1. } else { 0.1 }))
                    .when(lit, |lamp| {
                        lamp.shadow(vec![BoxShadow {
                            color: color.opacity(0.7),
                            offset: point(px(0.), px(0.)),
                            blur_radius: px(5.),
                            spread_radius: px(1.),
                            inset: false,
                        }])
                    }),
            )
    };
    div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .gap(px(6.))
        .text_size(px(9.))
        .text_color(theme.subtle)
        .child(lamp("serial-lamp-rx", "RX", lamps.rx, AMBER))
        .child(lamp("serial-lamp-tx", "TX", lamps.tx, GREEN))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lamp_lights_for_new_bytes_and_blinks_in_steady_traffic() {
        let mut lamps = SerialLamps::default();
        let mut step = |received, sent| {
            let open = vec![("COM16".to_owned(), SerialTraffic { received, sent })];
            let changed = lamps.update(open);
            (changed, lamps.of("COM16").rx, lamps.of("COM16").tx)
        };
        assert_eq!(step(0, 0), (false, false, false));
        assert_eq!(step(5, 0), (true, true, false));
        assert_eq!(step(5, 0), (true, false, false));
        assert_eq!(step(5, 0), (false, false, false));

        // Bytes that come while the lamp is lit light it again after the pause.
        assert_eq!(step(5, 1), (true, false, true));
        assert_eq!(step(5, 2), (true, false, false));
        assert_eq!(step(5, 2), (true, false, true));
        assert_eq!(step(5, 2), (true, false, false));
        assert_eq!(step(5, 2), (false, false, false));

        // Closed while lit, then opened again with new counters.
        assert_eq!(step(6, 2), (true, true, false));
        assert!(lamps.update(Vec::new()));
        assert_eq!(lamps.of("COM16"), Lamps::default());
        assert!(!lamps.update(Vec::new()));
    }
}
