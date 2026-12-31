//! Toolbar of serial terminals; Root checks the session and reports the device state.

use gpui_kit::{
    AppContext as _, ClickEvent, Context, Entity, EventEmitter, IntoElement, Render, Subscription,
    Window,
    assets::IconName,
    base::TestSupportExt as _,
    component::{
        Disableable, Selectable as _,
        button::Button,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu as _, PopupMenuItem},
    },
    div,
    prelude::*,
    rems,
};
use dustterm_application::preferences::settings::SERIAL_SPEEDS;
use dustterm_domain::sessions::{SerialDisplayOptions, SerialLineControl, SerialLineEnding};

use crate::theme::ThemeTokens;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SerialToolbarEvent {
    UpdateDisplayOptions(SerialDisplayOptions),
    SendHex(String),
    /// DTR, RTS or the speed.
    ToggleLineControl(SerialLineControl),
}

pub(crate) struct SerialDebugToolbar {
    options: SerialDisplayOptions,
    dtr: Option<bool>,
    rts: Option<bool>,
    speed: u32,
    disabled: bool,
    hex_input: Entity<InputState>,
    hex_error: bool,
    _input_subscription: Subscription,
}

impl EventEmitter<SerialToolbarEvent> for SerialDebugToolbar {}

impl SerialDebugToolbar {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("00 FF"));
        let subscription = cx.subscribe(&input, |toolbar, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && toolbar.hex_error {
                toolbar.hex_error = false;
                cx.notify();
            }
        });
        Self {
            options: SerialDisplayOptions::default(),
            dtr: None,
            rts: None,
            speed: 0,
            disabled: true,
            hex_input: input,
            hex_error: false,
            _input_subscription: subscription,
        }
    }

    pub(crate) fn set_snapshot(
        &mut self,
        options: SerialDisplayOptions,
        dtr: Option<bool>,
        rts: Option<bool>,
        speed: u32,
        disabled: bool,
        cx: &mut Context<Self>,
    ) {
        self.options = options;
        self.dtr = dtr;
        self.rts = rts;
        self.speed = speed;
        self.disabled = disabled;
        cx.notify();
    }

    fn send_hex(&mut self, cx: &mut Context<Self>) {
        if self.disabled {
            return;
        }
        let text = self.hex_input.read(cx).value().to_string();
        if !valid_hex_payload(&text) {
            self.hex_error = true;
            cx.notify();
            return;
        }
        if self.hex_error {
            self.hex_error = false;
            cx.notify();
        }
        cx.emit(SerialToolbarEvent::SendHex(text));
    }
}

fn valid_hex_payload(input: &str) -> bool {
    let mut any = false;
    for token in input
        .as_bytes()
        .split(|byte| matches!(*byte, b' ' | b'\t' | b'\r' | b'\n' | b','))
    {
        if token.is_empty() {
            continue;
        }
        let digits = token
            .strip_prefix(b"0x")
            .or_else(|| token.strip_prefix(b"0X"))
            .unwrap_or(token);
        if digits.is_empty()
            || !digits.len().is_multiple_of(2)
            || !digits.iter().all(u8::is_ascii_hexdigit)
        {
            return false;
        }
        any = true;
    }
    any
}

fn line_ending_label(value: SerialLineEnding) -> &'static str {
    match value {
        SerialLineEnding::Lf => "LF",
        SerialLineEnding::Cr => "CR",
        SerialLineEnding::CrLf => "CRLF",
    }
}

/// The usual speeds and the current one, in case it is unusual.
pub(crate) fn speed_choices(current: u32) -> Vec<u32> {
    let mut speeds = SERIAL_SPEEDS.to_vec();
    if current != 0 && !speeds.contains(&current) {
        speeds.push(current);
        speeds.sort_unstable();
    }
    speeds
}

fn line_control_request(is_dtr: bool, current: Option<bool>) -> SerialLineControl {
    let next = !current.unwrap_or(false);
    if is_dtr {
        SerialLineControl {
            dtr: Some(next),
            ..SerialLineControl::default()
        }
    } else {
        SerialLineControl {
            rts: Some(next),
            ..SerialLineControl::default()
        }
    }
}

impl Render for SerialDebugToolbar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        let disabled = self.disabled;
        let owner = cx.entity();
        let speed_owner = owner.clone();
        let speed = self.speed;
        let line_ending = self.options.line_ending;
        let toggles = [
            (
                "serial-hex-view",
                IconName::Binary,
                crate::locale::text("Hex receive"),
                self.options.hex_view,
                0,
            ),
            (
                "serial-timestamps",
                IconName::Clock,
                crate::locale::text("Timestamps"),
                self.options.show_timestamps,
                1,
            ),
            (
                "serial-local-echo",
                IconName::Repeat,
                crate::locale::text("Local echo"),
                self.options.local_echo,
                2,
            ),
            (
                "serial-line-feeds",
                IconName::CornerDownLeft,
                crate::locale::text("LF = new line"),
                !self.options.raw_line_feeds,
                3,
            ),
        ];
        let row = |id: &'static str| {
            div()
                .id(id)
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .flex()
                .items_center()
                .gap(theme.metrics.gap)
        };
        let receiving = row("serial-receive-controls")
            .child(
                Button::new("serial-speed")
                    .compact()
                    .outline()
                    .dropdown_caret(true)
                    .label(format!("speed: {speed}"))
                    .disabled(disabled)
                    .accessibility_label(crate::locale::text("Port speed"))
                    .dropdown_menu(move |mut menu, _, _| {
                        for choice in speed_choices(speed) {
                            let owner = speed_owner.clone();
                            menu = menu.item(
                                PopupMenuItem::new(choice.to_string())
                                    .checked(choice == speed)
                                    .on_click(move |_, _, app| {
                                        owner.update(app, |toolbar, cx| {
                                            if !toolbar.disabled && choice != toolbar.speed {
                                                cx.emit(SerialToolbarEvent::ToggleLineControl(
                                                    SerialLineControl {
                                                        baud_rate: Some(choice),
                                                        ..SerialLineControl::default()
                                                    },
                                                ));
                                            }
                                        })
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .children(toggles.into_iter().map(|(id, icon, label, selected, field)| {
                Button::new(id)
                    .compact()
                    .outline()
                    .icon(icon)
                    .label(label)
                    .selected(selected)
                    .toggled(selected)
                    .disabled(disabled)
                    .on_click(cx.listener(move |toolbar, _: &ClickEvent, _, cx| {
                        if toolbar.disabled {
                            return;
                        }
                        let mut next = toolbar.options.clone();
                        match field {
                            0 => next.hex_view = !next.hex_view,
                            1 => next.show_timestamps = !next.show_timestamps,
                            2 => next.local_echo = !next.local_echo,
                            _ => next.raw_line_feeds = !next.raw_line_feeds,
                        }
                        cx.emit(SerialToolbarEvent::UpdateDisplayOptions(next));
                    }))
            }));
        let sending = row("serial-send-controls")
            .child(
                div()
                    .id("serial-hex-input-group")
                    .flex_shrink_0()
                    .role(gpui_kit::Role::Group)
                    .aria_label(crate::locale::text("Hex data to send"))
                    .child(
                        Input::new(&self.hex_input)
                            .w(rems(9.))
                            .disabled(disabled)
                            .accessibility_id("serial-hex-input")
                            .border_color(if self.hex_error {
                                theme.error
                            } else {
                                theme.strong_border()
                            }),
                    ),
            )
            .child(
                Button::new("serial-send-hex")
                    .compact()
                    .outline()
                    .icon(IconName::Send)
                    .label(crate::locale::text("Send"))
                    .disabled(disabled)
                    .on_click(cx.listener(|toolbar, _: &ClickEvent, _, cx| toolbar.send_hex(cx))),
            )
            .child(
                Button::new("serial-line-ending")
                    .compact()
                    .outline()
                    .dropdown_caret(true)
                    .label(line_ending_label(line_ending))
                    .disabled(disabled)
                    .accessibility_label(crate::locale::text("Send line ending"))
                    .dropdown_menu(move |mut menu, _, _| {
                        for ending in [
                            SerialLineEnding::Lf,
                            SerialLineEnding::Cr,
                            SerialLineEnding::CrLf,
                        ] {
                            let owner = owner.clone();
                            menu = menu.item(
                                PopupMenuItem::new(line_ending_label(ending))
                                    .checked(ending == line_ending)
                                    .on_click(move |_, _, app| {
                                        owner.update(app, |toolbar, cx| {
                                            if !toolbar.disabled {
                                                let mut next = toolbar.options.clone();
                                                next.line_ending = ending;
                                                cx.emit(SerialToolbarEvent::UpdateDisplayOptions(
                                                    next,
                                                ));
                                            }
                                        })
                                    }),
                            );
                        }
                        menu
                    }),
            )
            .children(
                [
                    (true, IconName::Plug, "DTR", self.dtr),
                    (false, IconName::ArrowUpFromLine, "RTS", self.rts),
                ]
                    .into_iter()
                    .map(|(is_dtr, icon, label, state)| {
                        Button::new(if is_dtr { "serial-dtr" } else { "serial-rts" })
                            .compact()
                            .outline()
                            .icon(icon)
                            .label(label)
                            .selected(state == Some(true))
                            .toggled(state == Some(true))
                            .disabled(disabled)
                            .on_click(cx.listener(move |toolbar, _: &ClickEvent, _, cx| {
                                if toolbar.disabled {
                                    return;
                                }
                                let current = if is_dtr { toolbar.dtr } else { toolbar.rts };
                                let control = line_control_request(is_dtr, current);
                                cx.emit(SerialToolbarEvent::ToggleLineControl(control));
                            }))
                    }),
            )
            .when(self.hex_error, |row| {
                row.child(
                    div()
                        .id("serial-hex-error")
                        .role(gpui_kit::Role::Status)
                        .test_support()
                        .flex_shrink_0()
                        .whitespace_nowrap()
                        .text_size(theme.text_xs)
                        .text_color(theme.error)
                        .child(crate::locale::text("Invalid hex")),
                )
            });
        div()
            .id("serial-debug-toolbar")
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(theme.metrics.gap)
            .child(receiving)
            .child(sending)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/serial_toolbar.rs"]
mod tests;
