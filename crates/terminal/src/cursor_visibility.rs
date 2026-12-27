//! Tracks whether the cursor is visible (`?25h/l` and RIS). ConPTY hides it, redraws and shows it
//! again within a few milliseconds; only a new hidden period is worth waiting for.

use vte::{Params, Perform};

use crate::osc_filter::OscInputFilter;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CursorVisibilityChange {
    pub after_visible: bool,
    pub newly_hidden: bool,
}

pub struct CursorVisibilityTracker {
    osc_filter: OscInputFilter,
    parser: vte::Parser,
    visible: bool,
}

impl Default for CursorVisibilityTracker {
    fn default() -> Self {
        Self {
            osc_filter: OscInputFilter::default(),
            parser: vte::Parser::new(),
            visible: true,
        }
    }
}

impl CursorVisibilityTracker {
    pub fn advance(&mut self, bytes: &[u8]) -> CursorVisibilityChange {
        let filtered = self.osc_filter.advance(bytes);
        let Self {
            parser, visible, ..
        } = self;
        let mut performer = VisibilityPerformer {
            visible,
            hid: false,
        };
        parser.advance(&mut performer, &filtered);
        CursorVisibilityChange {
            after_visible: *performer.visible,
            newly_hidden: performer.hid && !*performer.visible,
        }
    }
}

struct VisibilityPerformer<'a> {
    visible: &'a mut bool,
    hid: bool,
}

impl Perform for VisibilityPerformer<'_> {
    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], ignore: bool, action: char) {
        if ignore
            || intermediates.len() != 1
            || intermediates[0] != b'?'
            || !matches!(action, 'h' | 'l')
            || !params.iter().any(|param| param.first() == Some(&25))
        {
            return;
        }
        self.set_visible(action == 'h');
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if !ignore && intermediates.is_empty() && byte == b'c' {
            self.set_visible(true);
        }
    }
}

impl VisibilityPerformer<'_> {
    fn set_visible(&mut self, visible: bool) {
        if *self.visible == visible {
            return;
        }
        if !visible {
            self.hid = true;
        }
        *self.visible = visible;
    }
}
