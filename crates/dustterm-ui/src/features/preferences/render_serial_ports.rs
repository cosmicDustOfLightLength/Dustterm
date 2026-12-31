//! Settings of connected serial ports.

use dustterm_application::preferences::settings::SERIAL_SPEEDS;
use gpui_kit::{
    ClickEvent, Context, Entity, IntoElement, Window,
    component::{input::InputState, select::Select},
    div,
    prelude::*,
};

use crate::{
    features::connections::{host_icon_select::HostIconSelect, serial_lamps::LampPreview},
    theme::ThemeTokens,
};

use super::{
    layout::{
        SettingsChoiceTileSpec, settings_choice_tile,
        settings_block, settings_field, settings_group, settings_group_body, settings_page_header,
        settings_readable_width, settings_scroll_page,
    },
    panel::PreferencesPanel,
    render_sftp::sftp_number_setting,
    render_settings::{SettingsGridGap, settings_grid_rows, settings_input},
    render_terminal::{PolicySwitchSpec, policy_switch},
};

const SPEED_TILE_IDS: [&str; SERIAL_SPEEDS.len()] = [
    "serial-speed-1200",
    "serial-speed-2400",
    "serial-speed-4800",
    "serial-speed-9600",
    "serial-speed-19200",
    "serial-speed-38400",
    "serial-speed-57600",
    "serial-speed-74880",
    "serial-speed-115200",
    "serial-speed-230400",
    "serial-speed-250000",
    "serial-speed-460800",
    "serial-speed-500000",
    "serial-speed-921600",
    "serial-speed-1500000",
    "serial-speed-2000000",
    "serial-speed-3000000",
];

fn speed_tile_id(speed: u32) -> &'static str {
    SERIAL_SPEEDS
        .iter()
        .position(|usual| *usual == speed)
        .map_or("serial-speed-other", |index| SPEED_TILE_IDS[index])
}

/// Name and icon of a group that the program itself adds to the host list.
pub(super) fn program_group_fields(
    name: &Entity<InputState>,
    icon: &Entity<HostIconSelect>,
    locked: bool,
    theme: ThemeTokens,
) -> impl IntoElement {
    settings_group_body(theme)
        .border_t_1()
        .border_color(theme.border)
        .child(settings_field(
            crate::locale::text("Name of the group"),
            settings_input(name, theme).disabled(locked),
            Some(crate::locale::text("Leave it empty for the usual name.")),
            theme,
        ))
        .child(icon_field("Icon of the group", icon, None, locked, theme))
}

/// How long the lamps stay lit, with lamps that show it.
pub(super) fn lamp_blink_card(
    preview: &Entity<LampPreview>,
    input: &Entity<InputState>,
    locked: bool,
    theme: ThemeTokens,
) -> impl IntoElement {
    settings_group(theme).child(settings_group_body(theme).child(preview.clone()).child(
        sftp_number_setting(
            crate::locale::text("Blink of LED RX and LED TX"),
            input,
            Some("ms".into()),
            Some(crate::locale::text(
                "10–1000 ms, 20 by default. A lower value means more blinks in steady traffic. Most screens cannot show less than 16 ms.",
            )),
            locked,
            theme,
        ),
    ))
}

pub(super) fn icon_field(
    label: &'static str,
    icon: &Entity<HostIconSelect>,
    note: Option<&'static str>,
    locked: bool,
    theme: ThemeTokens,
) -> impl IntoElement {
    let label = crate::locale::text(label);
    settings_field(
        label.clone(),
        Select::new(icon)
            .w_full()
            .h(theme.metrics.control_height)
            .disabled(locked)
            .accessibility_label(label)
            .search_placeholder(crate::locale::text(
                "Search, for example router, ssh or phone",
            ))
            .placeholder(crate::locale::text("No icon")),
        note.map(crate::locale::text),
        theme,
    )
}

impl PreferencesPanel {
    pub(super) fn render_serial_ports(
        &mut self,
        theme: ThemeTokens,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(settings) = self
            .settings
            .as_ref()
            .map(|draft| draft.value().serial_ports.clone())
        else {
            return self.render_settings_loading(theme).into_any_element();
        };
        self.lamp_preview
            .update(cx, |preview, _| preview.set_blink(settings.lamp_blink));
        let locked = self.settings_controls_locked();
        let rem = window.rem_size().as_f32().max(12.0);
        let wide = settings_readable_width(&self.content_scroll, window) >= rem * 30.0;
        let mut speeds = SERIAL_SPEEDS.to_vec();
        if !speeds.contains(&settings.default_speed) {
            speeds.push(settings.default_speed);
            speeds.sort_unstable();
        }
        let speeds = speeds
            .into_iter()
            .map(|speed| {
                settings_choice_tile(
                    SettingsChoiceTileSpec {
                        id: speed_tile_id(speed),
                        icon: None,
                        accessibility_label: crate::locale::text(format!("Port speed: {speed}")),
                        label: speed.to_string().into(),
                        description: None,
                        selected: settings.default_speed == speed,
                        disabled: locked,
                    },
                    theme,
                    cx.listener(move |panel, _: &ClickEvent, _, cx| {
                        panel.edit_settings(
                            |settings| settings.serial_ports.default_speed = speed,
                            cx,
                        );
                    }),
                    cx,
                )
                .into_any_element()
            })
            .collect::<Vec<_>>();

        settings_scroll_page("preferences-serial-ports", &self.content_scroll, theme)
            .child(
                settings_block()
                    .gap(theme.metrics.section_gap)
                    .child(settings_page_header(
                        crate::locale::text("Serial ports"),
                        Some(crate::locale::text(
                            "Connect to a device right after plugging it in, without adding a host.",
                        )),
                        None,
                        theme,
                    ))
                    .child(settings_group(theme).child(policy_switch(
                        PolicySwitchSpec {
                            id: "serial-show-group",
                            label: crate::locale::text("Show connected serial ports"),
                            description: Some(crate::locale::text(
                                "Adds the group Connected serial ports to the host list. Ports appear and disappear by themselves; double-click one to connect.",
                            )),
                            checked: settings.show_group,
                            disabled: locked,
                            divider: false,
                        },
                        theme,
                        cx.listener(|panel, enabled: &bool, _, cx| {
                            panel.edit_settings(
                                |settings| settings.serial_ports.show_group = *enabled,
                                cx,
                            );
                        }),
                    )).when(settings.show_group, |card| {
                        card.child(program_group_fields(
                            &self.settings_inputs.serial_group_name,
                            &self.settings_inputs.serial_group_icon,
                            locked,
                            theme,
                        ))
                    }).child(policy_switch(
                        PolicySwitchSpec {
                            id: "serial-auto-reconnect",
                            label: crate::locale::text("Reconnect automatically"),
                            description: Some(crate::locale::text(
                                "When a device restarts or is plugged in again, its open tab connects by itself. Works for saved serial hosts too.",
                            )),
                            checked: settings.auto_reconnect,
                            disabled: locked,
                            divider: true,
                        },
                        theme,
                        cx.listener(|panel, enabled: &bool, _, cx| {
                            panel.edit_settings(
                                |settings| settings.serial_ports.auto_reconnect = *enabled,
                                cx,
                            );
                        }),
                    )).child(policy_switch(
                        PolicySwitchSpec {
                            id: "serial-data-rate",
                            label: crate::locale::text("Show the data rate"),
                            description: Some(crate::locale::text(
                                "Shows how fast data passes right now next to the RX and TX lamps of an open port. Make the host list wider if the numbers do not fit.",
                            )),
                            checked: settings.show_data_rate,
                            disabled: locked,
                            divider: true,
                        },
                        theme,
                        cx.listener(|panel, enabled: &bool, _, cx| {
                            panel.edit_settings(
                                |settings| settings.serial_ports.show_data_rate = *enabled,
                                cx,
                            );
                        }),
                    )).child(policy_switch(
                        PolicySwitchSpec {
                            id: "serial-notify-changes",
                            label: crate::locale::text("Notify about connected and disconnected ports"),
                            description: Some(crate::locale::text(
                                "Shows a desktop notification when a serial port is plugged in or unplugged, also while you use Dustterm. Does not depend on the settings under Notifications.",
                            )),
                            checked: settings.notify_changes,
                            disabled: locked,
                            divider: true,
                        },
                        theme,
                        cx.listener(|panel, enabled: &bool, _, cx| {
                            panel.edit_settings(
                                |settings| settings.serial_ports.notify_changes = *enabled,
                                cx,
                            );
                        }),
                    )))
                    .child(
                        settings_group(theme).child(
                            settings_group_body(theme).child(settings_field(
                                crate::locale::text("Speed for new ports"),
                                div().w_full().child(settings_grid_rows(
                                    speeds,
                                    if wide { &[1.0; 4] } else { &[1.0; 3] },
                                    SettingsGridGap::Compact,
                                    false,
                                )),
                                Some(crate::locale::text(
                                    "Dustterm remembers the speed you choose for a port in the terminal or in its context menu.",
                                )),
                                theme,
                            )),
                        ),
                    )
                    .child(lamp_blink_card(
                        &self.lamp_preview,
                        &self.settings_inputs.serial_lamp_blink,
                        locked,
                        theme,
                    )),
            )
            .into_any_element()
    }
}
