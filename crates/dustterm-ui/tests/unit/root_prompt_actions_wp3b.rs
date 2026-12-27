
use dustterm_terminal::snapshot::TerminalPromptMarker;

use super::adjacent_prompt_offset;

#[test]
fn prompt_navigation_uses_nearest_visible_history_boundary() {
    let markers = [
        TerminalPromptMarker {
            absolute_line: -24,
            exit_code: None,
        },
        TerminalPromptMarker {
            absolute_line: -10,
            exit_code: Some(0),
        },
        TerminalPromptMarker {
            absolute_line: 2,
            exit_code: Some(1),
        },
    ];
    assert_eq!(adjacent_prompt_offset(&markers, 0, true), Some(10));
    assert_eq!(adjacent_prompt_offset(&markers, 10, true), Some(24));
    assert_eq!(adjacent_prompt_offset(&markers, 24, false), Some(10));
    assert_eq!(adjacent_prompt_offset(&markers, 10, false), Some(0));
    assert_eq!(adjacent_prompt_offset(&markers, 0, false), None);
}
