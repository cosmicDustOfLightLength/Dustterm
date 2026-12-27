//! Turns settings into mouse, keyboard and display behaviour.

use dustterm_application::preferences::{SettingsSnapshot, TerminalRightClickBehavior};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TerminalInteractionPolicy {
    mac_option_is_meta: bool,
    right_click_behavior: TerminalRightClickBehavior,
    selection_copy: bool,
    show_command_block_rail: bool,
    show_tab_numbers: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TerminalRightClickAction {
    FocusOnly,
    Paste,
    Menu,
}

impl TerminalInteractionPolicy {
    pub(crate) fn from_snapshot(settings: &SettingsSnapshot) -> Self {
        Self {
            mac_option_is_meta: settings.terminal.mac_option_is_meta,
            right_click_behavior: settings.terminal.right_click_behavior,
            selection_copy: settings.terminal.selection_copy,
            show_command_block_rail: settings.terminal.show_command_block_rail,
            show_tab_numbers: settings.terminal.show_tab_numbers,
        }
    }

    #[cfg(any(target_os = "macos", test))]
    pub(crate) const fn mac_option_is_meta(self) -> bool {
        self.mac_option_is_meta
    }

    pub(crate) const fn copy_on_selection(self) -> bool {
        self.selection_copy
    }

    pub(crate) const fn command_block_rail_visible(self, shell_assist_enabled: bool) -> bool {
        self.show_command_block_rail && shell_assist_enabled
    }
}

#[cfg(test)]
#[path = "../tests/unit/terminal_interaction.rs"]
mod tests;
