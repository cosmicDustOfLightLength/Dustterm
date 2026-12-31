//! RX and TX lamps of serial ports and phones: dark at rest, blinking while bytes pass, as on
//! old modems.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use dustterm_application::sessions::{SerialDebugRegistry, SerialTraffic};
use dustterm_domain::connections::RemoteProtocol;
use gpui_kit::{
    BoxShadow, Context, Div, Hsla, IntoElement, Pixels, Render, Task, Window, div, point,
    prelude::*, px, rgb,
};

use super::host_navigation::HostNavigation;
use crate::theme::ThemeTokens;

/// Nothing is open, so there is nothing to show.
const IDLE: Duration = Duration::from_millis(300);
/// The data rate is counted over at least this time; a shorter one makes the number jump.
const RATE_TIME: Duration = Duration::from_millis(500);
const AMBER: u32 = 0xffbf00;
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

/// Bytes per second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct DataRate {
    received: f64,
    sent: f64,
}

#[derive(Default)]
pub(super) struct DataRates {
    ports: HashMap<String, (Instant, SerialTraffic, DataRate)>,
}

impl DataRates {
    pub(super) fn of(&self, device: &str) -> Option<DataRate> {
        self.ports.get(device).map(|(_, _, rate)| *rate)
    }

    /// Takes the counters of the open ports. Returns whether any shown rate changed.
    fn update(&mut self, now: Instant, open: &[(String, SerialTraffic)]) -> bool {
        let before = self.ports.len();
        self.ports
            .retain(|device, _| open.iter().any(|(name, _)| name == device));
        let mut changed = self.ports.len() != before;
        for (device, traffic) in open {
            let Some((since, counted, rate)) = self.ports.get_mut(device) else {
                self.ports
                    .insert(device.clone(), (now, *traffic, DataRate::default()));
                changed = true;
                continue;
            };
            let time = now.saturating_duration_since(*since);
            // A port opened again counts from zero.
            let reopened = traffic.received < counted.received || traffic.sent < counted.sent;
            if time < RATE_TIME && !reopened {
                continue;
            }
            let of = |now: u64, then: u64| {
                now.checked_sub(then)
                    .filter(|_| !reopened)
                    .map_or(0., |bytes| bytes as f64 / time.as_secs_f64())
            };
            let new = DataRate {
                received: of(traffic.received, counted.received),
                sent: of(traffic.sent, counted.sent),
            };
            changed |= new != *rate;
            (*since, *counted, *rate) = (now, *traffic, new);
        }
        changed
    }
}

/// At most three digits: the host list is narrow.
fn rate_text(bytes: f64) -> String {
    let (value, unit) = if bytes < 1024. {
        return format!("{bytes:.0}B/s");
    } else if bytes < 1024. * 1024. {
        (bytes / 1024., "KB/s")
    } else {
        (bytes / 1024. / 1024., "MB/s")
    };
    if value < 9.95 {
        format!("{value:.1}{unit}")
    } else {
        format!("{value:.0}{unit}")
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
                let rated =
                    if navigation.serial_ports.shows_data_rate() { open.as_slice() } else { &[] };
                let rates_changed = navigation.data_rates.update(Instant::now(), rated);
                let blink = navigation.serial_ports.lamp_blink();
                let pause = lamp_pause(open.is_empty(), blink);
                if navigation.serial_lamps.update(open) | rates_changed {
                    cx.notify();
                }
                pause
            }) {
                cx.background_executor().timer(pause).await;
            }
        })
        .detach();
    }

    /// Apart from the ports, because the lamps of phones have their own blink time.
    pub(crate) fn watch_phone_traffic(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Ok(pause) = this.update(cx, |navigation, cx| {
                let open = navigation.android_traffic();
                let rated =
                    if navigation.android.shows_data_rate() { open.as_slice() } else { &[] };
                let rates_changed = navigation.phone_rates.update(Instant::now(), rated);
                let pause = lamp_pause(open.is_empty(), navigation.android.lamp_blink());
                if navigation.phone_lamps.update(open) | rates_changed {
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

/// How long a lamp stays lit, and the pause before it can light again.
fn lamp_pause(idle: bool, blink: u64) -> Duration {
    if idle { IDLE } else { Duration::from_millis(blink) }
}

const TEXT_SIZE: Pixels = px(9.);

/// How far the middle of capital letters is below the middle of the line. Fonts differ here:
/// the letters of Segoe UI on Windows sit lower than those of most Linux fonts.
fn letters_below_middle(window: &Window) -> Pixels {
    let text = window.text_system();
    let font = text.resolve_font(&window.text_style().font());
    let ascent = text.ascent(font, TEXT_SIZE);
    // Some systems give the descent as a negative number.
    let descent = text.descent(font, TEXT_SIZE).abs();
    // Not every system knows the height of the letters.
    let letters = text.cap_height(font, TEXT_SIZE);
    let letters = if letters > TEXT_SIZE * 0.5 { letters } else { TEXT_SIZE * 0.72 };
    (ascent - descent - letters) / 2.
}

fn diode(lit: bool, color: u32) -> Div {
    let color: Hsla = rgb(color).into();
    div()
        .flex_shrink_0()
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
        })
}

/// Larger lamps for the settings. They blink with the chosen time, as in steady traffic.
pub(crate) struct LampPreview {
    blink: Duration,
    lit: bool,
    /// The next change; none waits while the settings are not on the screen.
    next: Option<Task<()>>,
}

impl LampPreview {
    pub(crate) fn new() -> Self {
        Self {
            blink: Duration::from_millis(20),
            lit: false,
            next: None,
        }
    }

    pub(crate) fn set_blink(&mut self, milliseconds: u32) {
        let blink = Duration::from_millis(milliseconds.into());
        if self.blink != blink {
            self.blink = blink;
            // A long time already waiting would hide the new one.
            self.next = None;
        }
    }
}

impl Render for LampPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.next.is_none() {
            let blink = self.blink;
            self.next = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(blink).await;
                let _ = this.update(cx, |preview, cx| {
                    preview.lit = !preview.lit;
                    preview.next = None;
                    cx.notify();
                });
            }));
        }
        let theme = ThemeTokens::current(window, cx);
        let lamp = |label: &'static str, lit: bool, color: u32| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(diode(lit, color).size(px(14.)))
                .child(label)
        };
        div()
            .flex()
            .items_center()
            .gap_4()
            .py_1()
            .text_size(theme.text_sm)
            .text_color(theme.foreground)
            .child(lamp("RX", self.lit, AMBER))
            .child(lamp("TX", !self.lit, GREEN))
    }
}

/// The name of a port or a phone with its lamps, when it has any.
pub(super) fn name_with_lamps(
    name: String,
    lamps: Option<(Lamps, Option<DataRate>)>,
    theme: ThemeTokens,
    window: &Window,
) -> impl IntoElement {
    let shows_rate = lamps.is_some_and(|(_, rate)| rate.is_some());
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
                .child(name),
        )
        .children(lamps.map(|(lamps, rate)| render_lamps(lamps, rate, theme, window)))
}

fn render_lamps(
    lamps: Lamps,
    rate: Option<DataRate>,
    theme: ThemeTokens,
    window: &Window,
) -> impl IntoElement {
    let below = letters_below_middle(window);
    let lamp = |id: &'static str, label: &'static str, rate: Option<f64>, lit: bool, color: u32| {
        div()
            .id(id)
            .min_w(px(0.))
            .flex()
            .items_center()
            .gap(px(3.))
            .child(
                diode(lit, color)
                    .size(px(7.))
                    .relative()
                    .top(below),
            )
            .child(div().flex_shrink_0().child(label))
            .children(rate.map(|rate| {
                // A fixed width keeps the rest in place while the number changes.
                div()
                    .w(px(37.))
                    .min_w(px(0.))
                    .truncate()
                    .text_color(theme.foreground)
                    .child(rate_text(rate))
            }))
    };
    let (rx, tx) = if rate.is_some() { ("RX:", "TX:") } else { ("RX", "TX") };
    // In a narrow list the numbers get shorter, not the name of the port.
    div()
        .when(rate.is_none(), |lamps| lamps.flex_shrink_0())
        .min_w(px(0.))
        .flex()
        .items_center()
        .gap(px(4.))
        .text_size(TEXT_SIZE)
        .text_color(theme.subtle)
        .child(lamp("serial-lamp-rx", rx, rate.map(|rate| rate.received), lamps.rx, AMBER))
        .child(div().flex_shrink_0().child("|"))
        .child(lamp("serial-lamp-tx", tx, rate.map(|rate| rate.sent), lamps.tx, GREEN))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_data_rate_is_counted_twice_a_second_and_falls_to_zero() {
        let mut rates = DataRates::default();
        let start = Instant::now();
        let mut at = |milliseconds, received, sent| {
            let now = start + Duration::from_millis(milliseconds);
            let open = [("COM16".to_owned(), SerialTraffic { received, sent })];
            let changed = rates.update(now, &open);
            let rate = rates.of("COM16").unwrap();
            (changed, rate_text(rate.received), rate_text(rate.sent))
        };
        let text = |changed, received: &str, sent: &str| (changed, received.into(), sent.into());
        // Bytes that came before the first look are not a rate.
        assert_eq!(at(0, 9_000, 7), text(true, "0B/s", "0B/s"));
        assert_eq!(at(20, 9_500, 7), text(false, "0B/s", "0B/s"));
        assert_eq!(at(500, 13_352, 57), text(true, "8.5KB/s", "100B/s"));
        assert_eq!(at(1_000, 13_352, 57), text(true, "0B/s", "0B/s"));
        // Opened again: the counters start from zero.
        assert_eq!(at(1_100, 40, 0), text(false, "0B/s", "0B/s"));
        assert!(rates.update(start, &[]));
        assert!(rates.of("COM16").is_none());
        assert_eq!(rate_text(11.3 * 1024.), "11KB/s");
        assert_eq!(rate_text(3. * 1024. * 1024.), "3.0MB/s");
    }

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
