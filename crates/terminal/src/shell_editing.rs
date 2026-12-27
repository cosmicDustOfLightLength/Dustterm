//! Removes the private editing messages from the output before it is logged or shown.

pub const SHELL_EDITING_FRAME_PREFIX: &[u8] = b"\x1b]6977;Dustterm;";

pub const MAX_SHELL_EDITING_FRAME_BYTES: usize = 128 * 1024;
pub const MAX_SHELL_EDITING_INPUT_CHARACTERS: usize = 4_000;
const MAX_FRAMES_PER_CHUNK: usize = 32;

#[derive(Default)]
pub struct ShellEditingFrameFilter {
    prefix_len: usize,
    in_frame: bool,
    pending_escape: bool,
    overflowed: bool,
    payload: Vec<u8>,
}

pub struct FilteredShellEditingOutput {
    pub visible: Vec<u8>,
    pub frames: Vec<ShellEditingFrame>,
    pub overflowed: bool,
}

pub struct ShellEditingFrame {
    pub visible_offset: usize,
    pub payload: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EditingShell {
    Bash,
    Zsh,
    Fish,
    PowerShell,
}

pub enum EditingMessage {
    Hello {
        nonce: String,
        shell: EditingShell,
        version: String,
        installed: bool,
    },
    Snapshot {
        nonce: String,
        shell: EditingShell,
        version: String,
        cwd: Option<String>,
        input: String,
        cursor: usize,
        prediction_visible: Option<bool>,
    },
    InputTooLong {
        nonce: String,
        shell: EditingShell,
        version: String,
    },
}

pub fn parse_editing_message(payload: &[u8]) -> Option<EditingMessage> {
    let text = std::str::from_utf8(payload).ok()?;
    let mut fields = text.split(';');
    if fields.next()? != "1" {
        return None;
    }
    let kind = fields.next()?;
    let nonce = fields.next()?;
    if nonce.len() != 32 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let shell = match fields.next()? {
        "bash" => EditingShell::Bash,
        "zsh" => EditingShell::Zsh,
        "fish" => EditingShell::Fish,
        "powershell" => EditingShell::PowerShell,
        _ => return None,
    };
    match kind {
        "H" => {
            let installed = match fields.next()? {
                "1" => true,
                "0" => false,
                _ => return None,
            };
            let version = decode_field(fields.next()?, 256)?;
            if fields.next().is_some() || version.chars().any(char::is_control) {
                return None;
            }
            Some(EditingMessage::Hello {
                nonce: nonce.to_owned(),
                shell,
                version,
                installed,
            })
        }
        "R" => {
            if fields.next()? != "input_too_long" {
                return None;
            }
            let version = decode_field(fields.next()?, 256)?;
            if fields.next().is_some() || version.chars().any(char::is_control) {
                return None;
            }
            Some(EditingMessage::InputTooLong {
                nonce: nonce.to_owned(),
                shell,
                version,
            })
        }
        "S" => {
            let unit = fields.next()?;
            let position = fields.next()?.parse::<usize>().ok()?;
            let version = decode_field(fields.next()?, 256)?;
            let cwd_field = fields.next()?;
            let cwd = if cwd_field == "-" {
                None
            } else {
                let cwd = decode_field(cwd_field, 16 * 1024)?;
                if cwd.is_empty() || cwd.chars().any(char::is_control) {
                    return None;
                }
                Some(cwd)
            };
            let input = decode_field(fields.next()?, 32 * 1024)?;
            let prediction_visible = match fields.next()? {
                "?" => None,
                "0" => Some(false),
                "1" => Some(true),
                _ => return None,
            };
            if fields.next().is_some()
                || version.chars().any(char::is_control)
                || input.chars().count() > MAX_SHELL_EDITING_INPUT_CHARACTERS
            {
                return None;
            }
            let cursor = normalize_cursor(&input, unit, position)?;
            Some(EditingMessage::Snapshot {
                nonce: nonce.to_owned(),
                shell,
                version,
                cwd,
                input,
                cursor,
                prediction_visible,
            })
        }
        _ => None,
    }
}

fn decode_field(field: &str, max_bytes: usize) -> Option<String> {
    let mut decoded = Vec::with_capacity(field.len().min(max_bytes));
    let bytes = field.as_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        let byte = if bytes[offset] == b'%' {
            let high = (bytes.get(offset + 1)? as &u8).to_ascii_lowercase();
            let low = (bytes.get(offset + 2)? as &u8).to_ascii_lowercase();
            offset += 3;
            hex_digit(high)? * 16 + hex_digit(low)?
        } else {
            let byte = bytes[offset];
            if !byte.is_ascii_alphanumeric() && !b"-._~/".contains(&byte) {
                return None;
            }
            offset += 1;
            byte
        };
        if decoded.len() == max_bytes {
            return None;
        }
        decoded.push(byte);
    }
    String::from_utf8(decoded).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

fn normalize_cursor(input: &str, unit: &str, position: usize) -> Option<usize> {
    if !matches!(unit, "byte" | "utf16" | "scalar") {
        return None;
    }
    let mut consumed = 0;
    for (index, character) in input.chars().enumerate() {
        if consumed == position {
            return Some(index);
        }
        consumed += match unit {
            "byte" => character.len_utf8(),
            "utf16" => character.len_utf16(),
            "scalar" => 1,
            _ => return None,
        };
    }
    if consumed == position {
        Some(input.chars().count())
    } else {
        None
    }
}

impl ShellEditingFrameFilter {
    pub fn advance(&mut self, bytes: &[u8]) -> FilteredShellEditingOutput {
        let mut output = FilteredShellEditingOutput {
            visible: Vec::with_capacity(bytes.len()),
            frames: Vec::new(),
            overflowed: false,
        };
        self.advance_into(bytes, &mut output);
        output
    }

    pub fn advance_into(&mut self, bytes: &[u8], output: &mut FilteredShellEditingOutput) {
        for &byte in bytes {
            if self.in_frame {
                let was_overflowed = self.overflowed;
                self.consume_frame_byte(byte, output.visible.len(), &mut output.frames);
                output.overflowed |= !was_overflowed && self.overflowed;
            } else {
                self.consume_visible_byte(byte, &mut output.visible);
            }
        }
    }

    fn consume_visible_byte(&mut self, byte: u8, visible: &mut Vec<u8>) {
        if byte == SHELL_EDITING_FRAME_PREFIX[self.prefix_len] {
            self.prefix_len += 1;
            if self.prefix_len == SHELL_EDITING_FRAME_PREFIX.len() {
                self.prefix_len = 0;
                self.in_frame = true;
                self.pending_escape = false;
                self.overflowed = false;
                self.payload.clear();
            }
            return;
        }
        visible.extend_from_slice(&SHELL_EDITING_FRAME_PREFIX[..self.prefix_len]);
        if byte == SHELL_EDITING_FRAME_PREFIX[0] {
            self.prefix_len = 1;
        } else {
            self.prefix_len = 0;
            visible.push(byte);
        }
    }

    fn consume_frame_byte(
        &mut self,
        byte: u8,
        visible_offset: usize,
        frames: &mut Vec<ShellEditingFrame>,
    ) {
        if self.pending_escape {
            self.pending_escape = false;
            if byte == b'\\' {
                self.finish_frame(visible_offset, frames);
                return;
            }
            self.push_payload(0x1b);
        }
        match byte {
            0x07 => self.finish_frame(visible_offset, frames),
            0x1b => self.pending_escape = true,
            byte => self.push_payload(byte),
        }
    }

    fn push_payload(&mut self, byte: u8) {
        if self.overflowed {
            return;
        }
        if self.payload.len() == MAX_SHELL_EDITING_FRAME_BYTES {
            self.overflowed = true;
            self.payload.clear();
            return;
        }
        self.payload.push(byte);
    }

    fn finish_frame(&mut self, visible_offset: usize, frames: &mut Vec<ShellEditingFrame>) {
        if !self.overflowed && frames.len() < MAX_FRAMES_PER_CHUNK {
            frames.push(ShellEditingFrame {
                visible_offset,
                payload: std::mem::take(&mut self.payload),
            });
        } else {
            self.payload.clear();
        }
        self.in_frame = false;
        self.pending_escape = false;
        self.overflowed = false;
    }

    pub fn finish(&mut self) -> Vec<u8> {
        let visible = if self.in_frame {
            Vec::new()
        } else {
            SHELL_EDITING_FRAME_PREFIX[..self.prefix_len].to_vec()
        };
        *self = Self::default();
        visible
    }
}
