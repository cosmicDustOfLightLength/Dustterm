
use super::{custom_preview_colors, set_terminal_scheme};
use crate::features::preferences::{ConfigDraft, DraftSnapshot};
use dustterm_application::preferences::{
    SettingsSnapshot, TerminalColorScheme,
    settings::{CustomTerminalColorScheme, TerminalBellMode, TerminalKeywordTriggerAction},
};

#[test]
fn extended_terminal_settings_survive_draft_save_and_serialization() {
    let initial = SettingsSnapshot::default();
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: initial,
        revision: 1_u64,
    });
    let mut edited = draft.value().clone();
    edited.terminal.font_fallbacks = vec!["Cascadia Mono".into(), "\u{7b49}\u{5bbd}\u{5b57}\u{4f53}".into()];
    edited.terminal.font_ligatures = false;
    edited.terminal.minimum_contrast = 4.5;
    edited.terminal.bell_mode = TerminalBellMode::Notification;
    edited.terminal.background_command_notify_seconds = 25;
    edited.terminal.osc52_clipboard_write = false;
    edited.terminal.confirm_multiline_paste = false;
    edited.terminal.keyword_highlights.rules.push(
        dustterm_application::preferences::TerminalKeywordHighlightRule {
            id: "trigger-test".into(),
            pattern: "error".into(),
            trigger_action: TerminalKeywordTriggerAction::TabBadge,
            ..Default::default()
        },
    );
    let edited = edited.validated().expect("valid terminal settings");
    draft.replace_value(edited.clone()).expect("edit draft");
    draft.begin_save().expect("begin save");
    let encoded =
        serde_json::to_string(draft.pending_save_value().expect("snapshot")).expect("serialize");
    let read_back: SettingsSnapshot = serde_json::from_str(&encoded).expect("deserialize");
    assert_eq!(read_back, edited);
    draft
        .save_succeeded(DraftSnapshot {
            value: read_back,
            revision: 2,
        })
        .expect("acknowledge save");
    assert!(!draft.is_dirty());
    assert_eq!(*draft.revision(), 2);
}

#[test]
fn custom_palette_preview_and_builtin_selection_are_consistent() {
    let mut settings = SettingsSnapshot::default();
    settings
        .terminal
        .custom_color_schemes
        .push(CustomTerminalColorScheme {
            id: "custom-test".into(),
            name: "Test".into(),
            foreground: "#112233".into(),
            background: "#445566".into(),
            cursor: "#778899".into(),
            ansi: std::array::from_fn(|_| "#ABCDEF".into()),
        });
    settings.terminal.custom_color_scheme_id = Some("custom-test".into());
    let colors = custom_preview_colors(&settings.terminal).expect("custom preview");
    assert_eq!(colors.background, 0x445566);
    assert_eq!(colors.foreground, 0x112233);
    set_terminal_scheme(&mut settings, TerminalColorScheme::Nord);
    assert!(settings.terminal.custom_color_scheme_id.is_none());
    assert!(custom_preview_colors(&settings.terminal).is_none());
    assert_eq!(settings.terminal.color_scheme, TerminalColorScheme::Nord);
}
