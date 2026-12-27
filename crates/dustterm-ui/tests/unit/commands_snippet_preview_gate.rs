
use super::{terminal_fill_command_is_multiline, terminal_fill_command_is_valid};

#[test]
fn terminal_fill_gate_matches_trimmed_single_line_rules() {
    assert!(terminal_fill_command_is_valid("  echo\tready  \r\n"));
    assert!(!terminal_fill_command_is_valid(" \t "));
    assert!(!terminal_fill_command_is_valid("echo first\necho second"));
    assert!(!terminal_fill_command_is_valid("echo first\r\necho second"));
}

#[test]
fn multiline_hint_tracks_only_trimmed_command_body() {
    assert!(terminal_fill_command_is_multiline(
        "echo first\necho second"
    ));
    assert!(!terminal_fill_command_is_multiline("\r\n echo ready \n"));
    assert!(!terminal_fill_command_is_multiline("echo\tready"));
}
