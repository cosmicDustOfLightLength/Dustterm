//! Collects OSC sequences with a size limit, before any parser sees them.

use crate::shell_integration::MAX_OSC_BYTES;

#[derive(Clone, Copy, Default)]
enum State {
    #[default]
    Ground,
    Escape,
    Osc,
    Discard,
    DiscardEscape,
}

#[derive(Default)]
pub(crate) struct OscInputFilter {
    state: State,
    payload: Vec<u8>,
}

impl OscInputFilter {
    pub(crate) fn advance(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut output = Vec::with_capacity(bytes.len().min(MAX_OSC_BYTES));
        for byte in bytes.iter().copied() {
            match self.state {
                State::Ground => {
                    output.push(byte);
                    if byte == 0x1b {
                        self.state = State::Escape;
                    }
                }
                State::Escape => match byte {
                    b']' => {
                        self.payload.clear();
                        self.state = State::Osc;
                    }
                    0x00..=0x17 | 0x19 | 0x1b | 0x1c..=0x1f | 0x7f..=0xff => {
                        output.push(byte);
                    }
                    _ => {
                        output.push(byte);
                        self.state = State::Ground;
                    }
                },
                State::Osc => match byte {
                    0x07 | 0x18 | 0x1a | 0x1b => {
                        output.push(b']');
                        output.extend_from_slice(&self.payload);
                        output.push(byte);
                        self.payload.clear();
                        self.state = if byte == 0x1b {
                            State::Escape
                        } else {
                            State::Ground
                        };
                    }
                    _ if self.payload.len() < MAX_OSC_BYTES => self.payload.push(byte),
                    _ => {
                        self.payload.clear();
                        output.push(0x18);
                        self.state = State::Discard;
                    }
                },
                State::Discard => match byte {
                    0x07 => self.state = State::Ground,
                    0x1b => self.state = State::DiscardEscape,
                    _ => {}
                },
                State::DiscardEscape => match byte {
                    b'\\' | 0x07 => self.state = State::Ground,
                    0x1b => {}
                    _ => self.state = State::Discard,
                },
            }
        }
        output
    }
}

#[cfg(test)]
#[path = "../tests/unit/osc_filter.rs"]
mod tests;
