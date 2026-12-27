//! Tracks the cursor shape and mouse modes that ConPTY loses.

const MAX_CSI_PARAMETERS: usize = 64;
const MAX_CSI_INTERMEDIATES: usize = 8;
const MAX_OSC_QUERY_BYTES: usize = 16;

#[derive(Default)]
struct ConPtyMouseCapability {
    alt_screen: bool,
    bracketed_paste: bool,
    kitty_keyboard_push_7: bool,
    kitty_keyboard_query: bool,
    osc4_palette_query: bool,
    explicit_alternate_scroll: bool,
    explicit_mouse_disable: bool,
}

impl ConPtyMouseCapability {
    fn enter_alt_screen(&mut self) {
        *self = Self {
            alt_screen: true,
            explicit_alternate_scroll: self.explicit_alternate_scroll,
            explicit_mouse_disable: self.explicit_mouse_disable,
            ..Self::default()
        };
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn recovery_eligible(&self) -> bool {
        self.alt_screen
            && self.bracketed_paste
            && self.kitty_keyboard_push_7
            && self.kitty_keyboard_query
            && self.osc4_palette_query
            && !self.explicit_alternate_scroll
            && !self.explicit_mouse_disable
    }

    fn observe_osc(&mut self, payload: &[u8]) {
        if self.alt_screen && is_osc4_palette_query(payload) {
            self.osc4_palette_query = true;
        }
    }
}

fn is_osc4_palette_query(payload: &[u8]) -> bool {
    let Some(middle) = payload
        .strip_prefix(b"4;")
        .and_then(|rest| rest.strip_suffix(b";?"))
    else {
        return false;
    };
    !middle.is_empty() && middle.len() <= 3 && middle.iter().all(u8::is_ascii_digit)
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum ScanState {
    #[default]
    Ground,
    Escape,
    Csi,
    CsiIntermediate,
    Osc,
    OscEscape,
    ControlString,
    ControlStringEscape,
}

#[derive(Default)]
pub(crate) struct CursorStyleTracker {
    state: ScanState,
    parameters: Vec<u8>,
    intermediates: Vec<u8>,
    overflowed: bool,
    terminal_styled: bool,
    terminal_blink_styled: bool,
    osc_query: Vec<u8>,
    osc_query_overflow: bool,
    conpty_mouse: ConPtyMouseCapability,
    screen_epoch: u64,
    screen_alt: bool,
}

impl CursorStyleTracker {
    pub(crate) fn advance(&mut self, bytes: &[u8]) {
        for byte in bytes.iter().copied() {
            match self.state {
                ScanState::Ground => {
                    if byte == 0x1b {
                        self.state = ScanState::Escape;
                    }
                }
                ScanState::Escape => match byte {
                    b'[' => self.begin_csi(),
                    b']' => self.begin_osc(),
                    b'P' | b'X' | b'^' | b'_' => self.state = ScanState::ControlString,
                    b'c' => {
                        self.screen_epoch = self.screen_epoch.wrapping_add(1);
                        self.screen_alt = false;
                        self.terminal_styled = false;
                        self.terminal_blink_styled = false;
                        self.conpty_mouse.clear();
                        self.state = ScanState::Ground;
                    }
                    0x1b => self.state = ScanState::Escape,
                    _ => self.state = ScanState::Ground,
                },
                ScanState::Csi => self.advance_csi(byte, false),
                ScanState::CsiIntermediate => self.advance_csi(byte, true),
                ScanState::Osc => match byte {
                    0x07 => {
                        self.finish_osc();
                        self.state = ScanState::Ground;
                    }
                    0x1b => self.state = ScanState::OscEscape,
                    _ => {
                        if !self.osc_query_overflow && self.osc_query.len() < MAX_OSC_QUERY_BYTES {
                            self.osc_query.push(byte);
                        } else {
                            self.osc_query_overflow = true;
                        }
                    }
                },
                ScanState::OscEscape => match byte {
                    b'\\' => {
                        self.finish_osc();
                        self.state = ScanState::Ground;
                    }
                    0x1b => self.state = ScanState::OscEscape,
                    _ => self.state = ScanState::Osc,
                },
                ScanState::ControlString => {
                    if byte == 0x1b {
                        self.state = ScanState::ControlStringEscape;
                    }
                }
                ScanState::ControlStringEscape => match byte {
                    b'\\' => self.state = ScanState::Ground,
                    0x1b => self.state = ScanState::ControlStringEscape,
                    _ => self.state = ScanState::ControlString,
                },
            }
        }
    }

    pub(crate) const fn is_terminal_styled(&self) -> bool {
        self.terminal_styled
    }

    pub(crate) const fn is_terminal_blink_styled(&self) -> bool {
        self.terminal_blink_styled
    }

    pub(crate) fn conpty_mouse_recovery(&self) -> bool {
        self.conpty_mouse.recovery_eligible()
    }

    pub(crate) fn screen_epoch(&self) -> u64 {
        self.screen_epoch
    }

    pub(crate) fn restore_screen_epoch_after_reconnect(&mut self, next_epoch: u64) {
        self.screen_epoch = next_epoch;
        self.screen_alt = false;
    }

    fn begin_csi(&mut self) {
        self.parameters.clear();
        self.intermediates.clear();
        self.overflowed = false;
        self.state = ScanState::Csi;
    }

    fn begin_osc(&mut self) {
        self.osc_query.clear();
        self.osc_query_overflow = false;
        self.state = ScanState::Osc;
    }

    fn finish_osc(&mut self) {
        if !self.osc_query_overflow {
            self.conpty_mouse.observe_osc(&self.osc_query);
        }
        self.osc_query.clear();
        self.osc_query_overflow = false;
    }

    fn advance_csi(&mut self, byte: u8, in_intermediate: bool) {
        match byte {
            0x18 | 0x1a => self.state = ScanState::Ground,
            0x1b => self.state = ScanState::Escape,
            0x20..=0x2f if in_intermediate => {
                if self.intermediates.len() >= MAX_CSI_INTERMEDIATES {
                    self.overflowed = true;
                } else {
                    self.intermediates.push(byte);
                }
            }
            0x20..=0x2f => {
                if self.intermediates.len() >= MAX_CSI_INTERMEDIATES {
                    self.overflowed = true;
                } else {
                    self.intermediates.push(byte);
                }
                self.state = ScanState::CsiIntermediate;
            }
            0x30..=0x3f if !in_intermediate => {
                if self.parameters.len() >= MAX_CSI_PARAMETERS {
                    self.overflowed = true;
                } else {
                    self.parameters.push(byte);
                }
            }
            0x40..=0x7e => {
                self.finish_csi(byte);
                self.state = ScanState::Ground;
            }
            _ => self.state = ScanState::Ground,
        }
    }

    fn finish_csi(&mut self, final_byte: u8) {
        if self.overflowed {
            return;
        }

        self.observe_input_capability(final_byte);
        if final_byte == b'q'
            && self.intermediates.as_slice() == b" "
            && (self.parameters.is_empty()
                || (self.parameters.len() == 1 && (b'0'..=b'6').contains(&self.parameters[0])))
        {
            let uses_terminal_style = !self.parameters.is_empty() && self.parameters != b"0";
            self.terminal_styled = uses_terminal_style;
            self.terminal_blink_styled = uses_terminal_style;
        } else if matches!(final_byte, b'h' | b'l')
            && self.intermediates.is_empty()
            && self.parameters.first() == Some(&b'?')
            && self.parameters[1..]
                .iter()
                .all(|byte| byte.is_ascii_digit() || *byte == b';')
            && self.parameters[1..]
                .split(|byte| *byte == b';')
                .any(|value| {
                    std::str::from_utf8(value)
                        .ok()
                        .and_then(|value| value.parse::<u16>().ok())
                        == Some(12)
                })
        {
            self.terminal_blink_styled = true;
        } else if final_byte == b'p'
            && self.intermediates.as_slice() == b"!"
            && self.parameters.is_empty()
        {
            self.terminal_styled = false;
            self.terminal_blink_styled = false;
        }
    }

    fn observe_input_capability(&mut self, final_byte: u8) {
        if !self.intermediates.is_empty() {
            return;
        }
        if final_byte == b'u' {
            match self.parameters.as_slice() {
                b">7" => self.conpty_mouse.kitty_keyboard_push_7 = true,
                b"?" => self.conpty_mouse.kitty_keyboard_query = true,
                _ => {}
            }
            return;
        }
        if !matches!(final_byte, b'h' | b'l')
            || self.parameters.first() != Some(&b'?')
            || !self.parameters[1..]
                .iter()
                .all(|byte| byte.is_ascii_digit() || *byte == b';')
        {
            return;
        }
        for value in self.parameters[1..].split(|byte| *byte == b';') {
            let Some(mode) = std::str::from_utf8(value)
                .ok()
                .and_then(|value| value.parse::<u16>().ok())
            else {
                continue;
            };
            match (mode, final_byte) {
                (1049, b'h') => {
                    if !self.screen_alt {
                        self.screen_epoch = self.screen_epoch.wrapping_add(1);
                        self.screen_alt = true;
                    }
                    self.conpty_mouse.enter_alt_screen();
                }
                (1049, b'l') => {
                    if self.screen_alt {
                        self.screen_epoch = self.screen_epoch.wrapping_add(1);
                        self.screen_alt = false;
                    }
                    self.conpty_mouse.clear();
                }
                (2004, b'h') => self.conpty_mouse.bracketed_paste = true,
                (2004, b'l') => self.conpty_mouse.bracketed_paste = false,
                (1007, _) => self.conpty_mouse.explicit_alternate_scroll = true,
                (1000 | 1002 | 1003 | 1006, b'l') => {
                    self.conpty_mouse.explicit_mouse_disable = true;
                }
                _ => {}
            }
        }
    }
}
