
use dustterm_application::preferences::SettingsSnapshot;

use super::TerminalInteractionPolicy;

#[test]
fn projects_interaction_preferences_without_reinterpretation() {
    let mut settings = SettingsSnapshot::default();
    settings.terminal.mac_option_is_meta = true;
    settings.terminal.selection_copy = true;
    settings.terminal.show_command_block_rail = false;

    let policy = TerminalInteractionPolicy::from_snapshot(&settings);

    assert!(policy.mac_option_is_meta());
    assert!(policy.copy_on_selection());
    assert!(!policy.command_block_rail_visible(true));
    assert!(!policy.command_block_rail_visible(false));
}

#[test]
fn command_block_rail_requires_preference_and_shell_assist() {
    let mut settings = SettingsSnapshot::default();
    let mut policy = TerminalInteractionPolicy::from_snapshot(&settings);
    assert!(policy.command_block_rail_visible(true));
    assert!(!policy.command_block_rail_visible(false));

    settings.terminal.show_command_block_rail = false;
    policy = TerminalInteractionPolicy::from_snapshot(&settings);
    assert!(!policy.command_block_rail_visible(true));
}
