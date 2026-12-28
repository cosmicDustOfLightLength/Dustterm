//! Many devices end a line with LF alone; without CR every next line starts further to the right.

/// Adds the missing CR. Full-screen programs move the cursor with a bare LF, so nothing changes
/// while they are open.
#[derive(Debug, Default)]
pub(super) struct LineFeeds {
    after_cr: bool,
    full_screen: bool,
    /// A sequence `ESC [ ? numbers h` that may still turn the full screen on or off.
    sequence: Vec<u8>,
}

const LONGEST_SEQUENCE: usize = 32;

impl LineFeeds {
    pub(super) fn complete(&mut self, bytes: &[u8]) -> Vec<u8> {
        let mut output = Vec::with_capacity(bytes.len() + bytes.len() / 16);
        for &byte in bytes {
            self.watch_full_screen(byte);
            if byte == b'\n' && !self.after_cr && !self.full_screen {
                output.push(b'\r');
            }
            output.push(byte);
            self.after_cr = byte == b'\r';
        }
        output
    }

    fn watch_full_screen(&mut self, byte: u8) {
        if byte == 0x1b {
            self.sequence = vec![byte];
            return;
        }
        if self.sequence.is_empty() {
            return;
        }
        let expected = match self.sequence.len() {
            1 => byte == b'[',
            2 => byte == b'?',
            _ => byte.is_ascii_digit() || byte == b';',
        };
        if expected && self.sequence.len() < LONGEST_SEQUENCE {
            self.sequence.push(byte);
            return;
        }
        if self.sequence.len() > 3 && matches!(byte, b'h' | b'l') {
            let switches_screen = self.sequence[3..]
                .split(|separator| *separator == b';')
                .any(|mode| matches!(mode, b"47" | b"1047" | b"1049"));
            if switches_screen {
                self.full_screen = byte == b'h';
            }
        }
        self.sequence.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::LineFeeds;

    /// The result must not depend on how the bytes were split into reads.
    fn complete(input: &[u8]) -> Vec<u8> {
        let whole = LineFeeds::default().complete(input);
        let mut feeds = LineFeeds::default();
        let split: Vec<u8> = input
            .iter()
            .flat_map(|byte| feeds.complete(&[*byte]))
            .collect();
        assert_eq!(split, whole);
        whole
    }

    #[test]
    fn a_bare_line_feed_starts_a_new_line() {
        assert_eq!(complete(b"one\ntwo\n\nthree"), b"one\r\ntwo\r\n\r\nthree");
        assert_eq!(complete(b"one\r\ntwo\rthree"), b"one\r\ntwo\rthree");
        assert_eq!(complete(b"\x1b[0;36m[C] log\x1b[0m\n"), b"\x1b[0;36m[C] log\x1b[0m\r\n");
    }

    #[test]
    fn full_screen_programs_keep_their_line_feeds() {
        assert_eq!(
            complete(b"a\n\x1b[?1049h\x1b[?25l b\n\x1b[?1;1049lc\n"),
            b"a\r\n\x1b[?1049h\x1b[?25l b\n\x1b[?1;1049lc\r\n"
        );
        assert_eq!(complete(b"\x1b[?2004h\n"), b"\x1b[?2004h\r\n");
    }
}
