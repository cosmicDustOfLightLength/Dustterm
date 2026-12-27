//! Turns keyboard, mouse, focus and paste events into terminal bytes. Specification:
//! <https://sw.kovidgoyal.net/kitty/keyboard-protocol/>. Based on Zed:
//! <https://github.com/zed-industries/zed/blob/80f1bb45fa5b8f278a98a6e38a016c2f89c7eb12/crates/terminal/src/mappings/keys.rs>,
//! <https://github.com/zed-industries/zed/blob/80f1bb45fa5b8f278a98a6e38a016c2f89c7eb12/crates/terminal/src/terminal.rs>
//! and Alacritty: <https://github.com/alacritty/alacritty/blob/master/alacritty/src/event.rs>.

use crate::snapshot::{MouseTrackingMode, TerminalModes};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InputModifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
    pub super_key: bool,
}

impl InputModifiers {
    const fn protocol_value(self) -> u8 {
        1 + self.shift as u8
            + (self.alt as u8) * 2
            + (self.control as u8) * 4
            + (self.super_key as u8) * 8
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalKey {
    Character(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    BackTab,
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    Insert,
    Delete,
    PageUp,
    PageDown,
    Function(u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyPhase {
    Press,
    Repeat,
    Release,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalKeyEvent {
    pub key: TerminalKey,
    pub phase: KeyPhase,
    pub modifiers: InputModifiers,
}

const MAX_WHEEL_STEPS_PER_AXIS: i32 = 32;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WheelDispatch {
    Scrollback { lines: i32 },
    Mouse { vertical: i32, horizontal: i32 },
    AlternateScroll { key: TerminalKey, count: u32 },
    Ignore,
}

pub fn route_wheel(
    vertical: i32,
    horizontal: i32,
    modes: TerminalModes,
    shift: bool,
) -> WheelDispatch {
    if shift {
        let lines = if vertical != 0 { vertical } else { horizontal };
        return if lines != 0 {
            WheelDispatch::Scrollback { lines }
        } else {
            WheelDispatch::Ignore
        };
    }
    if modes.mouse_tracking != MouseTrackingMode::None && (vertical != 0 || horizontal != 0) {
        return WheelDispatch::Mouse {
            vertical: vertical.clamp(-MAX_WHEEL_STEPS_PER_AXIS, MAX_WHEEL_STEPS_PER_AXIS),
            horizontal: horizontal.clamp(-MAX_WHEEL_STEPS_PER_AXIS, MAX_WHEEL_STEPS_PER_AXIS),
        };
    }
    if modes.alternate_screen
        && modes.alternate_scroll
        && modes.conpty_mouse_recovery
        && vertical != 0
    {
        return WheelDispatch::Mouse {
            vertical: vertical.clamp(-MAX_WHEEL_STEPS_PER_AXIS, MAX_WHEEL_STEPS_PER_AXIS),
            horizontal: 0,
        };
    }
    if modes.alternate_screen && modes.alternate_scroll && vertical != 0 {
        return WheelDispatch::AlternateScroll {
            key: if vertical > 0 {
                TerminalKey::Up
            } else {
                TerminalKey::Down
            },
            count: vertical.unsigned_abs().min(MAX_WHEEL_STEPS_PER_AXIS as u32),
        };
    }
    if !modes.alternate_screen && vertical != 0 {
        return WheelDispatch::Scrollback { lines: vertical };
    }
    WheelDispatch::Ignore
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalMouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalMouseAction {
    Press,
    Release,
    Move,
    Scroll,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalMouseEvent {
    pub button: TerminalMouseButton,
    pub action: TerminalMouseAction,
    pub button_down: bool,
    pub column: u16,
    pub row: u16,
    pub modifiers: InputModifiers,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TerminalKeyAlternates {
    pub shifted: Option<char>,
    pub base_layout: Option<char>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WheelInput {
    Mouse(TerminalMouseEvent),
    Alternate(TerminalKey),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalInputEvent {
    Key(TerminalKeyEvent),
    KeyWithText {
        event: TerminalKeyEvent,
        text: String,
        alternates: TerminalKeyAlternates,
    },
    Text(String),
    Paste(String),
    Mouse(TerminalMouseEvent),
    Wheel {
        event: WheelInput,
        modes: TerminalModes,
    },
    Focus(bool),
}

pub fn encode_input(event: &TerminalInputEvent, modes: TerminalModes) -> Option<Vec<u8>> {
    match event {
        TerminalInputEvent::Text(text) => encode_text(text, modes),
        TerminalInputEvent::Paste(text) => Some(encode_paste(text, modes.bracketed_paste)),
        TerminalInputEvent::Key(key) => encode_key(*key, modes),
        TerminalInputEvent::KeyWithText {
            event,
            text,
            alternates,
        } => encode_key_with_text(*event, text, *alternates, modes),
        TerminalInputEvent::Mouse(mouse) => encode_mouse(*mouse, modes),
        TerminalInputEvent::Wheel {
            event,
            modes: expected,
        } => {
            if modes.screen_epoch != expected.screen_epoch
                || modes.alternate_screen != expected.alternate_screen
                || modes.alternate_scroll != expected.alternate_scroll
                || modes.application_cursor != expected.application_cursor
                || modes.mouse_tracking != expected.mouse_tracking
                || modes.sgr_mouse != expected.sgr_mouse
                || modes.conpty_mouse_recovery != expected.conpty_mouse_recovery
                || modes.kitty_keyboard_flags != expected.kitty_keyboard_flags
            {
                return None;
            }
            match event {
                WheelInput::Alternate(key)
                    if matches!(key, TerminalKey::Up | TerminalKey::Down)
                        && matches!(
                            route_wheel(1, 0, modes, false),
                            WheelDispatch::AlternateScroll { .. }
                        ) =>
                {
                    encode_key(
                        TerminalKeyEvent {
                            key: *key,
                            phase: KeyPhase::Press,
                            modifiers: InputModifiers::default(),
                        },
                        modes,
                    )
                }
                WheelInput::Mouse(mouse)
                    if mouse.action == TerminalMouseAction::Scroll
                        && matches!(
                            mouse.button,
                            TerminalMouseButton::WheelUp
                                | TerminalMouseButton::WheelDown
                                | TerminalMouseButton::WheelLeft
                                | TerminalMouseButton::WheelRight
                        ) =>
                {
                    encode_mouse(*mouse, modes)
                }
                _ => None,
            }
        }
        TerminalInputEvent::Focus(focused) if modes.focus_reporting => Some(if *focused {
            b"\x1b[I".to_vec()
        } else {
            b"\x1b[O".to_vec()
        }),
        TerminalInputEvent::Focus(_) => None,
    }
}

fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() + 12);
    if bracketed {
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend(text.bytes().filter(|byte| *byte != 0x1b && *byte != 0x03));
        bytes.extend_from_slice(b"\x1b[201~");
        return bytes;
    }

    let mut input = text.bytes().peekable();
    while let Some(byte) = input.next() {
        match byte {
            b'\r' => {
                bytes.push(b'\r');
                if input.peek() == Some(&b'\n') {
                    input.next();
                }
            }
            b'\n' => bytes.push(b'\r'),
            other => bytes.push(other),
        }
    }
    bytes
}

fn encode_text(text: &str, modes: TerminalModes) -> Option<Vec<u8>> {
    const REPORT_ALL_KEYS_AS_ESC: u8 = 0b01000;
    const REPORT_ASSOCIATED_TEXT: u8 = 0b10000;
    let flags = modes.kitty_keyboard_flags;
    if flags & REPORT_ALL_KEYS_AS_ESC == 0 {
        return Some(text.as_bytes().to_vec());
    }

    if flags & REPORT_ASSOCIATED_TEXT == 0 {
        return None;
    }
    encode_text_only_kitty_event(text)
}

fn encode_text_only_kitty_event(text: &str) -> Option<Vec<u8>> {
    let text_codes = associated_text_codes(text)?;
    Some(format!("\x1b[0;;{text_codes}u").into_bytes())
}

fn encode_key(event: TerminalKeyEvent, modes: TerminalModes) -> Option<Vec<u8>> {
    let flags = modes.kitty_keyboard_flags;
    if let Some(encoded) = encode_kitty_key(event, flags, TerminalKeyAlternates::default(), None) {
        return Some(encoded);
    }
    encode_legacy_key(event, modes, None)
}

fn encode_key_with_text(
    event: TerminalKeyEvent,
    text: &str,
    alternates: TerminalKeyAlternates,
    modes: TerminalModes,
) -> Option<Vec<u8>> {
    let flags = modes.kitty_keyboard_flags;
    let report_all = flags & 0b01000 != 0;
    let associated_text =
        (report_all && flags & 0b10000 != 0 && event.phase != KeyPhase::Release).then_some(text);
    if let Some(encoded) = encode_kitty_key(event, flags, alternates, associated_text) {
        return Some(encoded);
    }
    encode_legacy_key(event, modes, Some(text))
}

fn encode_kitty_key(
    event: TerminalKeyEvent,
    flags: u8,
    alternates: TerminalKeyAlternates,
    associated_text: Option<&str>,
) -> Option<Vec<u8>> {
    const DISAMBIGUATE_ESCAPE_CODES: u8 = 0b0001;
    const REPORT_EVENT_TYPES: u8 = 0b0010;
    const REPORT_ALTERNATE_KEYS: u8 = 0b00100;
    const REPORT_ALL_KEYS_AS_ESC: u8 = 0b1000;
    const REPORT_ASSOCIATED_TEXT: u8 = 0b1_0000;
    if flags & 0b1_1111 == 0 {
        return None;
    }
    let report_all = flags & REPORT_ALL_KEYS_AS_ESC != 0;
    let report_types = flags & REPORT_EVENT_TYPES != 0;
    let modifiers = effective_modifiers(event);
    let modifier = modifiers.protocol_value();
    let disambiguate = flags & DISAMBIGUATE_ESCAPE_CODES != 0;

    if event.phase == KeyPhase::Release && !report_types {
        return None;
    }

    if report_all || disambiguate || report_types {
        let event_type =
            (report_types && event.phase != KeyPhase::Press).then(|| phase_code(event.phase));
        if let Some(sequence) = kitty_functional_sequence(event.key, modifier, event_type) {
            return Some(sequence);
        }
    }

    if !report_all {
        let encode = match event.key {
            TerminalKey::Escape => disambiguate || report_types,
            TerminalKey::Character(_) => {
                disambiguate && character_needs_disambiguation(event, modifiers)
            }
            TerminalKey::Tab | TerminalKey::BackTab => {
                event.phase != KeyPhase::Release && (modifiers.control || modifiers.super_key)
            }
            _ => false,
        };
        if !encode {
            return None;
        }
    }

    let key_code = kitty_key_code(event.key)?;
    let event_type = report_types.then(|| phase_code(event.phase));
    let include_text = report_all && flags & REPORT_ASSOCIATED_TEXT != 0;
    let text_codes = if include_text {
        associated_text.and_then(associated_text_codes)
    } else {
        None
    };
    let alternate_flag = flags & REPORT_ALTERNATE_KEYS != 0;
    let mut key_field = key_code.to_string();
    if alternate_flag && matches!(event.key, TerminalKey::Character(_)) {
        append_alternate_keys(&mut key_field, alternates, modifiers);
    }
    Some(kitty_csi_u(
        &key_field,
        modifier,
        event_type,
        text_codes.as_deref(),
    ))
}

fn encode_legacy_key(
    event: TerminalKeyEvent,
    modes: TerminalModes,
    associated_text: Option<&str>,
) -> Option<Vec<u8>> {
    if event.phase == KeyPhase::Release {
        return None;
    }

    let modifiers = effective_modifiers(event);
    let modifier = modifiers.protocol_value();
    let has_alt = modifiers.alt;
    let has_control = modifiers.control;
    let has_shift = modifiers.shift;
    match event.key {
        TerminalKey::Character(character) => {
            if has_control && (has_shift || modifiers.super_key) {
                return Some(kitty_csi_u(
                    &(character as u32).to_string(),
                    modifier,
                    None,
                    None,
                ));
            }
            if has_control {
                let control = control_character(character)?;
                return Some(if has_alt {
                    vec![0x1b, control]
                } else {
                    vec![control]
                });
            }
            if modifiers.super_key {
                return Some(kitty_csi_u(
                    &(character as u32).to_string(),
                    modifier,
                    None,
                    None,
                ));
            }
            if has_alt {
                let fallback = associated_text.map(str::to_owned).unwrap_or_else(|| {
                    if has_shift && character.is_ascii_lowercase() {
                        character.to_ascii_uppercase().to_string()
                    } else {
                        character.to_string()
                    }
                });
                let mut bytes = vec![0x1b];
                bytes.extend_from_slice(fallback.as_bytes());
                return Some(bytes);
            }
            associated_text.map(|text| text.as_bytes().to_vec())
        }
        TerminalKey::Enter => {
            let mut bytes = Vec::with_capacity(2);
            if has_alt {
                bytes.push(0x1b);
            }
            bytes.push(b'\r');
            Some(bytes)
        }
        TerminalKey::Tab | TerminalKey::BackTab => {
            if has_control || modifiers.super_key {
                return Some(kitty_csi_u("9", modifier, None, None));
            }
            if has_shift {
                let mut bytes = Vec::with_capacity(4);
                if has_alt {
                    bytes.push(0x1b);
                }
                bytes.extend_from_slice(b"\x1b[Z");
                return Some(bytes);
            }
            if has_alt {
                return Some(vec![0x1b, b'\t']);
            }
            Some(vec![b'\t'])
        }
        TerminalKey::Backspace => {
            let byte = if has_control { 0x08 } else { 0x7f };
            Some(if has_alt {
                vec![0x1b, byte]
            } else {
                vec![byte]
            })
        }
        TerminalKey::Escape => {
            if modifier == 1 {
                Some(vec![0x1b])
            } else if has_alt && !has_control && !modifiers.super_key {
                Some(vec![0x1b, 0x1b])
            } else {
                Some(kitty_csi_u("27", modifier, None, None))
            }
        }
        TerminalKey::Up => Some(cursor_sequence(b'A', modes.application_cursor, modifier)),
        TerminalKey::Down => Some(cursor_sequence(b'B', modes.application_cursor, modifier)),
        TerminalKey::Right => Some(cursor_sequence(b'C', modes.application_cursor, modifier)),
        TerminalKey::Left => Some(cursor_sequence(b'D', modes.application_cursor, modifier)),
        TerminalKey::Home => Some(cursor_sequence(b'H', modes.application_cursor, modifier)),
        TerminalKey::End => Some(cursor_sequence(b'F', modes.application_cursor, modifier)),
        TerminalKey::Insert => Some(tilde_sequence(2, modifier)),
        TerminalKey::Delete => Some(tilde_sequence(3, modifier)),
        TerminalKey::PageUp => Some(tilde_sequence(5, modifier)),
        TerminalKey::PageDown => Some(tilde_sequence(6, modifier)),
        TerminalKey::Function(number) => function_key_sequence(number, modifier),
    }
}

fn effective_modifiers(event: TerminalKeyEvent) -> InputModifiers {
    let mut modifiers = event.modifiers;
    if event.key == TerminalKey::BackTab {
        modifiers.shift = true;
    }
    modifiers
}

fn character_needs_disambiguation(event: TerminalKeyEvent, modifiers: InputModifiers) -> bool {
    modifiers.alt
        || modifiers.control
        || modifiers.super_key
        || matches!(
            event.key,
            TerminalKey::Escape | TerminalKey::Character('\u{1b}' | '\u{7f}')
        )
}

fn kitty_functional_sequence(
    key: TerminalKey,
    modifier: u8,
    event_type: Option<u8>,
) -> Option<Vec<u8>> {
    let (number, final_byte) = match key {
        TerminalKey::Up => (1, b'A'),
        TerminalKey::Down => (1, b'B'),
        TerminalKey::Right => (1, b'C'),
        TerminalKey::Left => (1, b'D'),
        TerminalKey::Home => (1, b'H'),
        TerminalKey::End => (1, b'F'),
        TerminalKey::Insert => (2, b'~'),
        TerminalKey::Delete => (3, b'~'),
        TerminalKey::PageUp => (5, b'~'),
        TerminalKey::PageDown => (6, b'~'),
        TerminalKey::Function(number @ (1 | 2 | 4)) => (1, b'P' + number - 1),
        TerminalKey::Function(3) => (13, b'~'),
        TerminalKey::Function(number @ 5..=12) => (
            u32::from(FUNCTION_TILDE_CODES[usize::from(number - 5)]),
            b'~',
        ),
        TerminalKey::Function(number @ 13..=35) => (57363 + u32::from(number), b'u'),
        _ => return None,
    };
    let final_char = char::from(final_byte);
    Some(match event_type {
        Some(phase) => format!("\x1b[{number};{modifier}:{phase}{final_char}").into_bytes(),
        None if modifier != 1 => format!("\x1b[{number};{modifier}{final_char}").into_bytes(),
        None if number == 1 => vec![0x1b, b'[', final_byte],
        None => format!("\x1b[{number}{final_char}").into_bytes(),
    })
}

fn kitty_csi_u(
    key_field: &str,
    modifier: u8,
    event_type: Option<u8>,
    text_codes: Option<&str>,
) -> Vec<u8> {
    let has_following_field = event_type.is_some() || text_codes.is_some();
    let mut sequence = if modifier == 1 && !has_following_field {
        format!("\x1b[{key_field}")
    } else {
        format!("\x1b[{key_field};{modifier}")
    };
    if let Some(event_type) = event_type {
        sequence.push_str(&format!(":{event_type}"));
    }
    if let Some(text_codes) = text_codes {
        sequence.push(';');
        sequence.push_str(text_codes);
    }
    sequence.push('u');
    sequence.into_bytes()
}

fn associated_text_codes(text: &str) -> Option<String> {
    let codes = text
        .chars()
        .filter(|character| !is_protocol_control(*character))
        .map(|character| (character as u32).to_string())
        .collect::<Vec<_>>();
    (!codes.is_empty()).then(|| codes.join(":"))
}

fn is_protocol_control(character: char) -> bool {
    matches!(character as u32, 0x00..=0x1f | 0x7f..=0x9f)
}

fn append_alternate_keys(
    key_field: &mut String,
    alternates: TerminalKeyAlternates,
    modifiers: InputModifiers,
) {
    let shifted = modifiers.shift.then_some(alternates.shifted).flatten();
    match (shifted, alternates.base_layout) {
        (None, None) => {}
        (Some(shifted), None) => key_field.push_str(&format!(":{}", shifted as u32)),
        (shifted, Some(base_layout)) => {
            key_field.push_str(&format!(
                ":{}:{}",
                shifted.map_or(String::new(), |key| (key as u32).to_string()),
                base_layout as u32
            ));
        }
    }
}

const fn phase_code(phase: KeyPhase) -> u8 {
    match phase {
        KeyPhase::Press => 1,
        KeyPhase::Repeat => 2,
        KeyPhase::Release => 3,
    }
}

fn kitty_key_code(key: TerminalKey) -> Option<u32> {
    Some(match key {
        TerminalKey::Character(character) => character as u32,
        TerminalKey::Enter => 13,
        TerminalKey::Tab | TerminalKey::BackTab => 9,
        TerminalKey::Backspace => 127,
        TerminalKey::Escape => 27,
        _ => return None,
    })
}

fn cursor_sequence(final_byte: u8, application_cursor: bool, modifier: u8) -> Vec<u8> {
    if modifier != 1 {
        return format!("\x1b[1;{modifier}{}", char::from(final_byte)).into_bytes();
    }
    if application_cursor {
        vec![0x1b, b'O', final_byte]
    } else {
        vec![0x1b, b'[', final_byte]
    }
}

fn tilde_sequence(number: u8, modifier: u8) -> Vec<u8> {
    if modifier == 1 {
        format!("\x1b[{number}~").into_bytes()
    } else {
        format!("\x1b[{number};{modifier}~").into_bytes()
    }
}

const FUNCTION_TILDE_CODES: [u8; 8] = [15, 17, 18, 19, 20, 21, 23, 24];

fn function_key_sequence(number: u8, modifier: u8) -> Option<Vec<u8>> {
    let bytes = match number {
        1 if modifier == 1 => b"\x1bOP".to_vec(),
        2 if modifier == 1 => b"\x1bOQ".to_vec(),
        3 if modifier == 1 => b"\x1bOR".to_vec(),
        4 if modifier == 1 => b"\x1bOS".to_vec(),
        1..=4 => format!("\x1b[1;{modifier}{}", char::from(b'P' + number - 1)).into_bytes(),
        5..=12 => tilde_sequence(FUNCTION_TILDE_CODES[usize::from(number - 5)], modifier),
        13..=20 => tilde_sequence(
            [25, 26, 28, 29, 31, 32, 33, 34][usize::from(number - 13)],
            modifier,
        ),
        21..=35 => kitty_csi_u(
            &(57363 + u32::from(number)).to_string(),
            modifier,
            None,
            None,
        ),
        _ => return None,
    };
    Some(bytes)
}

fn control_character(character: char) -> Option<u8> {
    let value = character.to_ascii_lowercase();
    Some(match value {
        'a'..='z' => value as u8 - b'a' + 1,
        ' ' | '@' | '2' => 0,
        '3' | '[' => 0x1b,
        '4' | '\\' => 0x1c,
        '5' | ']' => 0x1d,
        '6' | '^' | '~' => 0x1e,
        '7' | '/' | '_' => 0x1f,
        '8' | '?' => 0x7f,
        ascii if ascii.is_ascii() => ascii as u8,
        _ => return None,
    })
}

fn encode_mouse(event: TerminalMouseEvent, modes: TerminalModes) -> Option<Vec<u8>> {
    let hidden_recovery = modes.mouse_tracking == MouseTrackingMode::None
        && conpty_mouse_wheel_recovery(event, modes);
    if modes.mouse_tracking == MouseTrackingMode::None && !hidden_recovery {
        return None;
    }
    if event.action == TerminalMouseAction::Move && event.button_is_wheel() {
        return None;
    }
    if !hidden_recovery {
        if event.action == TerminalMouseAction::Move
            && modes.mouse_tracking == MouseTrackingMode::Click
        {
            return None;
        }
        if event.action == TerminalMouseAction::Move
            && modes.mouse_tracking == MouseTrackingMode::ButtonMotion
            && !event.button_down
        {
            return None;
        }
        if event.action == TerminalMouseAction::Move
            && modes.mouse_tracking == MouseTrackingMode::AnyMotion
            && !event.button_down
        {
            // DEC 1003 reports motion without a button as button code 3.
            let code = 3 + modifier_bits(event.modifiers);
            return encode_mouse_code(code, event.column, event.row, false, modes.sgr_mouse);
        }
    }
    let mut code = mouse_button_code(event.button) + modifier_bits(event.modifiers);
    match event.action {
        TerminalMouseAction::Move => code += 32,
        TerminalMouseAction::Scroll => {}
        TerminalMouseAction::Release if !modes.sgr_mouse && !hidden_recovery => {
            code = 3 + modifier_bits(event.modifiers)
        }
        TerminalMouseAction::Release => {}
        TerminalMouseAction::Press => {}
    }
    encode_mouse_code(
        code,
        event.column,
        event.row,
        event.action == TerminalMouseAction::Release,
        modes.sgr_mouse || hidden_recovery,
    )
}

fn conpty_mouse_wheel_recovery(event: TerminalMouseEvent, modes: TerminalModes) -> bool {
    modes.conpty_mouse_recovery
        && modes.alternate_screen
        && modes.alternate_scroll
        && event.action == TerminalMouseAction::Scroll
        && matches!(
            event.button,
            TerminalMouseButton::WheelUp | TerminalMouseButton::WheelDown
        )
}

const fn mouse_button_code(button: TerminalMouseButton) -> u32 {
    match button {
        TerminalMouseButton::Left => 0,
        TerminalMouseButton::Middle => 1,
        TerminalMouseButton::Right => 2,
        TerminalMouseButton::WheelUp => 64,
        TerminalMouseButton::WheelDown => 65,
        TerminalMouseButton::WheelLeft => 66,
        TerminalMouseButton::WheelRight => 67,
    }
}

const fn modifier_bits(modifiers: InputModifiers) -> u32 {
    (modifiers.shift as u32) * 4 + (modifiers.alt as u32) * 8 + (modifiers.control as u32) * 16
}

impl TerminalMouseEvent {
    const fn button_is_wheel(self) -> bool {
        matches!(
            self.button,
            TerminalMouseButton::WheelUp
                | TerminalMouseButton::WheelDown
                | TerminalMouseButton::WheelLeft
                | TerminalMouseButton::WheelRight
        )
    }
}

fn encode_mouse_code(
    code: u32,
    column: u16,
    row: u16,
    release: bool,
    sgr: bool,
) -> Option<Vec<u8>> {
    let column = u32::from(column) + 1;
    let row = u32::from(row) + 1;
    if sgr {
        let suffix = if release { 'm' } else { 'M' };
        Some(format!("\x1b[<{code};{column};{row}{suffix}").into_bytes())
    } else if column < 224 && row < 224 && code < 224 {
        Some(vec![
            0x1b,
            b'[',
            b'M',
            (code + 32) as u8,
            (column + 32) as u8,
            (row + 32) as u8,
        ])
    } else {
        None
    }
}
