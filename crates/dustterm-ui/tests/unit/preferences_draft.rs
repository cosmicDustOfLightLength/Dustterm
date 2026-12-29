
use super::draft::{CloseRequest, ConfigDraft, DraftSnapshot, DraftStatus, DraftTransitionError};
use super::panel::parse_environment;
use super::validation::{
    KeybindingDraft, KeyboardPlatform, ProfileIssueKind, SettingsDraft, SettingsIssueKind,
    missing_default_keybindings, validate_profile, validate_settings,
};
use super::{InterfaceLanguage, KeybindingScope, ProfileDraft, ThemeMode};

fn settings_draft() -> SettingsDraft {
    SettingsDraft {
        theme_mode: ThemeMode::System,
        interface_language: InterfaceLanguage::PlPl,
        ..SettingsDraft::default()
    }
}

fn keybinding(action: &str, scope: KeybindingScope, windows: &str, mac: &str) -> KeybindingDraft {
    KeybindingDraft {
        action: action.to_string(),
        label: action.to_string(),
        description: String::new(),
        binding: windows.to_string(),
        windows_binding: windows.to_string(),
        linux_binding: None,
        mac_binding: mac.to_string(),
        scope,
        editable: true,
    }
}

#[test]
fn dirty_close_cancel_preserves_draft_and_discard_resets_it() {
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: settings_draft(),
        revision: 4_u64,
    });
    let mut edited = draft.value().clone();
    edited.theme_mode = ThemeMode::Light;
    draft.replace_value(edited).unwrap();

    assert_eq!(draft.request_close(), CloseRequest::ConfirmDiscard);
    assert!(draft.close_confirmation_open());
    draft.cancel_close().unwrap();
    assert!(draft.is_dirty());
    assert_eq!(draft.value().theme_mode, ThemeMode::Light);

    assert_eq!(draft.request_close(), CloseRequest::ConfirmDiscard);
    draft.discard_and_close().unwrap();
    assert!(!draft.is_dirty());
    assert_eq!(draft.value().theme_mode, ThemeMode::System);
}

#[test]
fn save_conflict_keeps_draft_and_requires_reload_before_another_save() {
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: "initial".to_string(),
        revision: 1_u64,
    });
    draft.replace_value("local edit".to_string()).unwrap();
    draft.begin_save().unwrap();
    draft.save_conflicted().unwrap();

    assert_eq!(draft.status(), DraftStatus::ExternalConflict);
    assert_eq!(draft.value(), "local edit");
    assert_eq!(
        draft.begin_save(),
        Err(DraftTransitionError::ReloadRequired)
    );

    draft
        .reload(DraftSnapshot {
            value: "external edit".to_string(),
            revision: 2,
        })
        .unwrap();
    assert_eq!(draft.value(), "external edit");
    assert_eq!(*draft.revision(), 2);
    assert!(!draft.is_dirty());
}

#[test]
fn discarding_conflicted_draft_does_not_clear_reload_requirement() {
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: "initial".to_string(),
        revision: 1_u64,
    });
    draft.replace_value("local edit".to_string()).unwrap();
    draft.begin_save().unwrap();
    draft.save_conflicted().unwrap();
    draft.discard_changes().unwrap();

    assert!(!draft.is_dirty());
    assert_eq!(draft.status(), DraftStatus::ExternalConflict);
    assert_eq!(
        draft.replace_value("new edit".to_string()),
        Err(DraftTransitionError::ReloadRequired)
    );
}

#[test]
fn failed_save_keeps_editable_draft_and_only_success_updates_revision() {
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: 10_u8,
        revision: 3_u64,
    });
    draft.replace_value(12).unwrap();
    draft.begin_save().unwrap();
    draft.save_failed().unwrap();
    assert_eq!(draft.status(), DraftStatus::Failed);
    assert!(draft.is_dirty());
    draft.begin_save().unwrap();
    draft
        .save_succeeded(DraftSnapshot {
            value: 12,
            revision: 4,
        })
        .unwrap();
    assert_eq!(*draft.revision(), 4);
    assert!(!draft.is_dirty());
}

#[test]
fn successful_save_preserves_edits_made_after_submission() {
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: "initial".to_owned(),
        revision: 1_u64,
    });
    draft.replace_value("submitted".to_owned()).unwrap();
    draft.begin_save().unwrap();
    assert_eq!(
        draft.pending_save_value().map(String::as_str),
        Some("submitted")
    );
    draft
        .replace_value_during_save("later edit".to_owned())
        .unwrap();
    draft
        .save_succeeded(DraftSnapshot {
            value: "submitted".to_owned(),
            revision: 2,
        })
        .unwrap();

    assert_eq!(draft.status(), DraftStatus::Ready);
    assert_eq!(draft.value(), "later edit");
    assert_eq!(draft.baseline_value(), "submitted");
    assert_eq!(*draft.revision(), 2);
    assert!(draft.is_dirty());
}

#[test]
fn outcome_unknown_requires_explicit_readback_before_any_followup_action() {
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: "initial".to_string(),
        revision: 1_u64,
    });
    draft.replace_value("local edit".to_string()).unwrap();
    draft.begin_save().unwrap();
    draft.save_outcome_unknown().unwrap();

    assert_eq!(draft.status(), DraftStatus::OutcomeUnknown);
    assert_eq!(draft.value(), "local edit");
    assert_eq!(
        draft.begin_save(),
        Err(DraftTransitionError::ReadBackRequired)
    );
    assert_eq!(
        draft.replace_value("retry without readback".to_string()),
        Err(DraftTransitionError::ReadBackRequired)
    );
    assert_eq!(
        draft.discard_changes(),
        Err(DraftTransitionError::ReadBackRequired)
    );
    assert_eq!(draft.request_close(), CloseRequest::WaitForSave);

    draft
        .reload(DraftSnapshot {
            value: "committed or old value".to_string(),
            revision: 2,
        })
        .unwrap();
    assert_eq!(draft.status(), DraftStatus::Ready);
    assert_eq!(draft.value(), "committed or old value");
    assert_eq!(*draft.revision(), 2);
}

#[test]
fn settings_rebase_accepts_remote_revision_and_keeps_merged_value() {
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: ("dark", "font-a"),
        revision: 1_u64,
    });
    draft.replace_value(("dark", "font-b")).unwrap();
    draft
        .rebase(
            DraftSnapshot {
                value: ("light", "font-a"),
                revision: 2,
            },
            ("light", "font-b"),
        )
        .unwrap();

    assert_eq!(draft.status(), DraftStatus::Ready);
    assert_eq!(draft.value(), &("light", "font-b"));
    assert_eq!(draft.baseline_value(), &("light", "font-a"));
    assert_eq!(*draft.revision(), 2);
    assert!(draft.is_dirty());
}

#[test]
fn unknown_save_readback_confirms_only_the_submitted_value() {
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: 1_u8,
        revision: 1_u64,
    });
    draft.replace_value(2).unwrap();
    draft.begin_save().unwrap();
    assert_eq!(
        draft.replace_value(3),
        Err(DraftTransitionError::CannotEditWhileSaving)
    );
    draft.replace_value_during_save(3).unwrap();
    draft.save_outcome_unknown().unwrap();

    assert_eq!(draft.pending_save_value(), Some(&2));
    draft
        .confirm_outcome_unknown(DraftSnapshot {
            value: 2,
            revision: 2,
        })
        .unwrap();
    assert_eq!(draft.value(), &3);
    assert_eq!(draft.baseline_value(), &2);
    assert_eq!(*draft.revision(), 2);
    assert_eq!(draft.status(), DraftStatus::Ready);
    assert!(draft.is_dirty());
}

#[test]
fn external_change_marks_editable_dirty_drafts_as_conflicted() {
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: String::from("baseline"),
        revision: 7_u64,
    });
    draft.replace_value(String::from("local edit")).unwrap();

    assert!(draft.mark_external_change());
    assert_eq!(draft.status(), DraftStatus::ExternalConflict);
    assert_eq!(draft.value(), "local edit");
    assert_eq!(draft.revision(), &7);
    assert!(!draft.mark_external_change());
}

#[test]
fn settings_validation_reports_font_limits_and_shortcut_collisions() {
    let mut settings = settings_draft();
    settings.terminal.font_size = 25;
    settings.keybindings = vec![
        keybinding(
            "settings.open",
            KeybindingScope::Global,
            "Ctrl+Shift+P",
            "Cmd+P",
        ),
        keybinding(
            "terminal.closeTab",
            KeybindingScope::Terminal,
            "Shift+Control+P",
            "Cmd+Q",
        ),
    ];

    let issues = validate_settings(&settings, KeyboardPlatform::Windows);
    assert!(
        issues
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::InvalidFontSize)
    );
    let collision = issues
        .iter()
        .find(|issue| issue.kind == SettingsIssueKind::KeybindingCollision)
        .expect("global shortcut must conflict with a terminal shortcut");
    assert_eq!(collision.actions, ["terminal.closeTab", "settings.open"]);
}

#[test]
fn window_opacity_validation_accepts_supported_bounds_and_rejects_outside() {
    let mut settings = settings_draft();

    for value in [35, 100] {
        settings.window_opacity = value;
        assert!(
            !validate_settings(&settings, KeyboardPlatform::Windows)
                .iter()
                .any(|issue| issue.kind == SettingsIssueKind::InvalidWindowOpacity)
        );
    }

    for value in [34, 101] {
        settings.window_opacity = value;
        assert!(
            validate_settings(&settings, KeyboardPlatform::Windows)
                .iter()
                .any(|issue| issue.kind == SettingsIssueKind::InvalidWindowOpacity)
        );
    }
}

#[test]
fn nested_scopes_report_shadowing_and_mac_uses_its_own_binding() {
    let mut settings = settings_draft();
    settings.keybindings = vec![
        keybinding(
            "terminal.closeTab",
            KeybindingScope::Terminal,
            "Ctrl+P",
            "Cmd+P",
        ),
        keybinding(
            "terminal.newTab",
            KeybindingScope::Workspace,
            "Ctrl+P",
            "Cmd+Q",
        ),
    ];

    let windows = validate_settings(&settings, KeyboardPlatform::Windows);
    assert!(
        windows
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::KeybindingCollision)
    );
    let mac = validate_settings(&settings, KeyboardPlatform::Mac);
    assert!(
        !mac.iter()
            .any(|issue| issue.kind == SettingsIssueKind::KeybindingCollision)
    );
}

#[test]
fn keybinding_validation_uses_gpui_chords_and_parser_errors() {
    let mut settings = settings_draft();
    settings.keybindings = vec![keybinding(
        "settings.open",
        KeybindingScope::Global,
        "Ctrl+K Ctrl+C",
        "Cmd+K Cmd+C",
    )];
    assert!(
        !validate_settings(&settings, KeyboardPlatform::Windows)
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::InvalidKeybinding)
    );

    settings.keybindings[0].windows_binding = "Ctrl+Alt+S+T".to_owned();
    let issues = validate_settings(&settings, KeyboardPlatform::Windows);
    assert!(
        issues
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::InvalidKeybinding)
    );
}

#[test]
fn platform_shortcut_fields_keep_legacy_fallback_and_explicit_disable() {
    let mut settings = settings_draft();
    let mut paste = keybinding(
        "terminal.paste",
        KeybindingScope::Terminal,
        "Ctrl+Shift+V",
        "Cmd+V",
    );
    paste.binding = "Ctrl+V".to_owned();
    paste.linux_binding = Some("Ctrl+V".to_owned());
    let mut close_tab = keybinding(
        "terminal.closeTab",
        KeybindingScope::Workspace,
        "Ctrl+Shift+V",
        "Cmd+W",
    );
    close_tab.linux_binding = Some("Ctrl+V".to_owned());
    settings.keybindings = vec![paste.clone(), close_tab];

    assert!(
        validate_settings(&settings, KeyboardPlatform::Windows)
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::KeybindingCollision)
    );
    assert!(
        validate_settings(&settings, KeyboardPlatform::Linux)
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::KeybindingCollision)
    );
    assert!(
        !validate_settings(&settings, KeyboardPlatform::Mac)
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::KeybindingCollision)
    );

    settings.keybindings[0].linux_binding = Some(String::new());
    assert!(
        !validate_settings(&settings, KeyboardPlatform::Linux)
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::KeybindingCollision)
    );
    assert!(
        validate_settings(&settings, KeyboardPlatform::Windows)
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::KeybindingCollision)
    );

    settings.keybindings[0].linux_binding = None;
    settings.keybindings[0].windows_binding.clear();
    settings.keybindings[1].linux_binding = Some("Ctrl+V".to_owned());
    assert!(
        validate_settings(&settings, KeyboardPlatform::Linux)
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::KeybindingCollision)
    );
}

#[test]
fn optional_platform_shortcut_bindings_obey_length_limit() {
    let mut settings = settings_draft();
    let mut paste = keybinding(
        "terminal.paste",
        KeybindingScope::Terminal,
        "Ctrl+V",
        "Cmd+V",
    );
    paste.linux_binding = Some("x".repeat(129));
    settings.keybindings = vec![paste];

    assert!(
        validate_settings(&settings, KeyboardPlatform::Linux)
            .iter()
            .any(|issue| issue.kind == SettingsIssueKind::InvalidKeybinding)
    );
}

#[test]
fn shortcut_option_states_survive_unrelated_settings_draft_edit() {
    let mut settings = settings_draft();
    let mut paste = keybinding(
        "terminal.paste",
        KeybindingScope::Terminal,
        "Ctrl+V",
        "Cmd+V",
    );
    paste.linux_binding = Some(String::new());
    let legacy = keybinding(
        "terminal.closeTab",
        KeybindingScope::Workspace,
        "Ctrl+F4",
        "Cmd+W",
    );
    settings.keybindings = vec![paste, legacy];
    let mut draft = ConfigDraft::new(DraftSnapshot {
        value: settings,
        revision: 1_u64,
    });

    let mut updated = draft.value().clone();
    updated.theme_mode = ThemeMode::Light;
    draft.replace_value(updated).unwrap();

    let paste = &draft.value().keybindings[0];
    assert_eq!(paste.linux_binding.as_deref(), Some(""));
    let legacy = &draft.value().keybindings[1];
    assert_eq!(legacy.linux_binding, None);
}

#[test]
fn unknown_keybinding_action_is_visible_but_non_blocking() {
    let mut settings = settings_draft();
    settings.keybindings = vec![keybinding(
        "future.action",
        KeybindingScope::Global,
        "Ctrl+Alt+S",
        "Cmd+Alt+S",
    )];

    let issues = validate_settings(&settings, KeyboardPlatform::Windows);
    let diagnostic = issues
        .iter()
        .find(|issue| issue.kind == SettingsIssueKind::UnknownKeybindingAction)
        .expect("unknown action should be diagnosed");
    assert!(diagnostic.message.contains("future.action"));
    assert!(!diagnostic.blocks_save());
}

#[test]
fn reserved_terminal_bindings_are_diagnosed_from_effective_platform_values() {
    let mut settings = settings_draft();
    settings.keybindings = vec![
        keybinding(
            "terminal.paste",
            KeybindingScope::Terminal,
            "Ctrl+Shift+C",
            "Cmd+V",
        ),
        keybinding("tool.system", KeybindingScope::Global, "Ctrl+C", "Cmd+3"),
    ];

    let windows = validate_settings(&settings, KeyboardPlatform::Windows);
    let paste = windows
        .iter()
        .find(|issue| {
            issue.kind == SettingsIssueKind::InvalidKeybinding
                && issue
                    .actions
                    .iter()
                    .any(|action| action == "terminal.paste")
        })
        .expect("terminal-scoped Ctrl+Shift+C can never dispatch");
    assert!(paste.blocks_save());

    let global = windows
        .iter()
        .find(|issue| {
            issue.kind == SettingsIssueKind::TerminalReservedKeybinding
                && issue.actions.iter().any(|action| action == "tool.system")
        })
        .expect("global Ctrl+C still works outside the terminal");
    assert!(!global.blocks_save());

    let mac = validate_settings(&settings, KeyboardPlatform::Mac);
    assert!(!mac.iter().any(|issue| {
        issue.kind == SettingsIssueKind::InvalidKeybinding
            && issue
                .actions
                .iter()
                .any(|action| action == "terminal.paste")
    }));
}

#[test]
fn configured_ctrl_insert_remains_saveable_on_windows_and_linux() {
    let mut settings = settings_draft();
    settings.keybindings = vec![keybinding(
        "terminal.paste",
        KeybindingScope::Terminal,
        "Ctrl+Insert",
        "Cmd+V",
    )];

    for platform in [KeyboardPlatform::Windows, KeyboardPlatform::Linux] {
        let issues = validate_settings(&settings, platform);
        assert!(
            !issues.iter().any(|issue| matches!(
                issue.kind,
                SettingsIssueKind::InvalidKeybinding
                    | SettingsIssueKind::TerminalReservedKeybinding
            ) && issue
                .actions
                .iter()
                .any(|action| action == "terminal.paste")),
            "Ctrl+Insert must stay saveable on {platform:?}"
        );
    }
}

#[test]
fn missing_default_keybindings_keep_existing_and_unknown_rows() {
    let existing = vec![
        keybinding("terminal.paste", KeybindingScope::Terminal, "", ""),
        keybinding(
            "future.action",
            KeybindingScope::Global,
            "Ctrl+Alt+F",
            "Cmd+Alt+F",
        ),
    ];

    let missing = missing_default_keybindings(&existing);
    assert!(
        missing
            .iter()
            .any(|binding| binding.action == "settings.open")
    );
    assert!(
        !missing
            .iter()
            .any(|binding| binding.action == "terminal.paste"),
        "an explicitly disabled row must stay in place"
    );
    assert!(
        !missing
            .iter()
            .any(|binding| binding.action == "future.action"),
        "unknown rows must not be duplicated"
    );
}

#[test]
fn profile_validation_checks_launch_fields_without_reparsing_arguments() {
    let mut profile = ProfileDraft {
        icon: None,
        id: None,
        name: "Development Shell".to_string(),
        shell: "pwsh".to_string(),
        args: vec!["-NoLogo -NoExit".to_string()],
        cwd: Some("C:\\work space".to_string()),
        env: Default::default(),
        sidebar_group_id: None,
        sort_order: 0,
    };
    assert!(validate_profile(&profile).is_empty());

    profile.shell.clear();
    profile
        .env
        .insert("BAD=NAME".to_string(), "value".to_string());
    let issues = validate_profile(&profile);
    assert!(
        issues
            .iter()
            .any(|issue| issue.kind == ProfileIssueKind::InvalidShell)
    );
    assert!(
        issues
            .iter()
            .any(|issue| issue.kind == ProfileIssueKind::InvalidProcessValue)
    );
}

#[test]
fn profile_environment_parser_preserves_equals_and_rejects_duplicates() {
    let parsed = parse_environment("TOKEN=a=b\r\nEMPTY=\r\n\r\n").unwrap();
    assert_eq!(parsed.get("TOKEN").map(String::as_str), Some("a=b"));
    assert_eq!(parsed.get("EMPTY").map(String::as_str), Some(""));

    assert!(parse_environment("A=first\nA=second").is_err());
    assert!(parse_environment("MISSING_SEPARATOR").is_err());
    assert!(parse_environment("=EMPTY_KEY").is_err());
    assert!(parse_environment("A=contains\0nul").is_err());
}
