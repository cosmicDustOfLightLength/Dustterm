
use super::{
    CompiledKeybindings, KeybindingAction, KeybindingContext, KeybindingDiagnosticKind,
    KeybindingPlatform, effective_action_shortcut, effective_runtime_shortcuts,
    merge_runtime_default_keybindings,
};
use gpui_kit::{KeyContext, Keystroke};
use dustterm_application::preferences::{KeybindingPreference, KeybindingScope, SettingsSnapshot};

fn terminal_context_stack() -> Vec<KeyContext> {
    let os = KeybindingPlatform::current().operating_system();
    let mut app = KeyContext::new_with_defaults(os);
    app.add(KeybindingContext::App.as_gpui_identifier());
    let mut workspace = KeyContext::new_with_defaults(os);
    workspace.add(KeybindingContext::Workspace.as_gpui_identifier());
    let mut terminal = KeyContext::new_with_defaults(os);
    terminal.add(KeybindingContext::Terminal.as_gpui_identifier());
    vec![app, workspace, terminal]
}

fn legacy_18_keybindings() -> Vec<KeybindingPreference> {
    const LEGACY_ACTIONS: [&str; 17] = [
        "settings.open",
        "settings.keybindings",
        "terminal.focus",
        "terminal.newTab",
        "terminal.closeTab",
        "terminal.closePane",
        "terminal.splitHorizontal",
        "terminal.splitVertical",
        "terminal.previousTab",
        "terminal.nextTab",
        "tool.system",
        "tool.sftp",
        "tool.ports",
        "tool.snippets",
        "tool.logs",
        "application.quit",
        "terminal.paste",
    ];
    SettingsSnapshot::default()
        .keybindings
        .into_iter()
        .filter(|binding| LEGACY_ACTIONS.contains(&binding.action.as_str()))
        .collect()
}

#[test]
fn default_shortcuts_are_valid_and_do_not_shadow_terminal_input() {
    let settings = SettingsSnapshot::default();
    for platform in [
        KeybindingPlatform::Windows,
        KeybindingPlatform::Linux,
        KeybindingPlatform::Mac,
    ] {
        let compiled = CompiledKeybindings::compile(&settings.keybindings, platform);
        let errors = compiled
            .diagnostics()
            .iter()
            .filter(|diagnostic| {
                matches!(
                    diagnostic.kind,
                    KeybindingDiagnosticKind::InvalidBinding | KeybindingDiagnosticKind::Conflict
                )
            })
            .collect::<Vec<_>>();
        assert!(errors.is_empty(), "{platform:?}: {errors:?}");
        for key in ["ctrl-c", "tab"] {
            let stroke = Keystroke::parse(key).unwrap();
            assert_eq!(
                compiled
                    .resolve(&[stroke], &terminal_context_stack(), false, false, false)
                    .action,
                None,
                "{platform:?}: {key}"
            );
        }
    }
}

#[test]
fn merge_runtime_defaults_fills_missing_builtin_shortcuts_for_legacy_settings() {
    let legacy = legacy_18_keybindings();
    assert_eq!(legacy.len(), 17);
    assert!(
        legacy
            .iter()
            .all(|binding| binding.action != "workspace.commandPalette"
                && binding.action != "terminal.toggleSessionLog"
                && binding.action != "terminal.clearScrollback")
    );

    let contexts = terminal_context_stack();
    for (platform, palette_key, log_key, clear_key) in [
        (
            KeybindingPlatform::Windows,
            "ctrl-shift-p",
            "ctrl-shift-r",
            "ctrl-shift-x",
        ),
        (
            KeybindingPlatform::Linux,
            "ctrl-shift-p",
            "ctrl-shift-r",
            "ctrl-shift-x",
        ),
        (
            KeybindingPlatform::Mac,
            "cmd-shift-p",
            "cmd-shift-r",
            "cmd-k",
        ),
    ] {
        let merged = merge_runtime_default_keybindings(&legacy, platform);
        let compiled = CompiledKeybindings::compile(&merged, platform);
        assert!(
            compiled.diagnostics().is_empty(),
            "{platform:?}: {:?}",
            compiled.diagnostics()
        );
        assert_eq!(
            compiled
                .resolve(
                    &[Keystroke::parse(palette_key).expect("parse command palette")],
                    &contexts,
                    false,
                    false,
                    false,
                )
                .action,
            Some(KeybindingAction::WorkspaceCommandPalette),
            "{platform:?}: command palette"
        );
        assert_eq!(
            compiled
                .resolve(
                    &[Keystroke::parse(log_key).expect("parse toggle session log")],
                    &contexts,
                    false,
                    false,
                    false,
                )
                .action,
            Some(KeybindingAction::TerminalToggleSessionLog),
            "{platform:?}: toggle session log"
        );
        assert_eq!(
            compiled
                .resolve(
                    &[Keystroke::parse(clear_key).expect("parse clear scrollback")],
                    &contexts,
                    false,
                    false,
                    false,
                )
                .action,
            Some(KeybindingAction::TerminalClearScrollback),
            "{platform:?}: clear scrollback"
        );
    }
}

#[test]
fn merge_runtime_defaults_never_revives_explicitly_disabled_action() {
    let mut configured = legacy_18_keybindings();
    configured.push(KeybindingPreference {
        action: "workspace.commandPalette".to_owned(),
        label: "Command Palette".to_owned(),
        description: String::new(),
        binding: String::new(),
        windows_binding: String::new(),
        mac_binding: String::new(),
        linux_binding: Some(String::new()),
        scope: KeybindingScope::Workspace,
        editable: true,
    });

    let contexts = terminal_context_stack();
    for (platform, key) in [
        (KeybindingPlatform::Windows, "ctrl-shift-p"),
        (KeybindingPlatform::Linux, "ctrl-shift-p"),
        (KeybindingPlatform::Mac, "cmd-shift-p"),
    ] {
        let merged = merge_runtime_default_keybindings(&configured, platform);
        assert_eq!(
            merged
                .iter()
                .filter(|binding| binding.action == "workspace.commandPalette")
                .count(),
            1,
        );
        let compiled = CompiledKeybindings::compile(&merged, platform);
        assert!(
            compiled.diagnostics().is_empty(),
            "{platform:?}: {:?}",
            compiled.diagnostics()
        );
        assert_eq!(
            compiled
                .resolve(
                    &[Keystroke::parse(key).expect("parse disabled key")],
                    &contexts,
                    false,
                    false,
                    false,
                )
                .action,
            None,
            "{platform:?}: disabled action must stay unbound"
        );
    }
}

#[test]
fn merge_runtime_defaults_skips_conflicting_defaults_in_favor_of_user_bindings() {
    let mut configured = legacy_18_keybindings();
    let settings_open = configured
        .iter_mut()
        .find(|binding| binding.action == "settings.open")
        .expect("settings.open exists in legacy list");
    settings_open.binding = "Ctrl+Shift+P".to_owned();
    settings_open.windows_binding = "Ctrl+Shift+P".to_owned();
    settings_open.mac_binding = "Cmd+Shift+P".to_owned();

    let new_tab = configured
        .iter_mut()
        .find(|binding| binding.action == "terminal.newTab")
        .expect("terminal.newTab exists in legacy list");
    new_tab.binding = "Ctrl+Shift+R Ctrl+T".to_owned();
    new_tab.windows_binding = "Ctrl+Shift+R Ctrl+T".to_owned();
    new_tab.mac_binding = "Cmd+Shift+R Cmd+T".to_owned();

    let contexts = terminal_context_stack();
    for (platform, palette_key, prefix_key) in [
        (KeybindingPlatform::Windows, "ctrl-shift-p", "ctrl-shift-r"),
        (KeybindingPlatform::Linux, "ctrl-shift-p", "ctrl-shift-r"),
        (KeybindingPlatform::Mac, "cmd-shift-p", "cmd-shift-r"),
    ] {
        let merged = merge_runtime_default_keybindings(&configured, platform);
        assert!(
            merged
                .iter()
                .all(|binding| binding.action != "workspace.commandPalette"
                    && binding.action != "terminal.toggleSessionLog"),
            "{platform:?}: conflicting defaults must be skipped"
        );
        let compiled = CompiledKeybindings::compile(&merged, platform);
        assert!(
            compiled.diagnostics().is_empty(),
            "{platform:?}: {:?}",
            compiled.diagnostics()
        );
        assert_eq!(
            compiled
                .resolve(
                    &[Keystroke::parse(palette_key).expect("parse user rebound key")],
                    &contexts,
                    false,
                    false,
                    false,
                )
                .action,
            Some(KeybindingAction::SettingsOpen),
            "{platform:?}: user custom binding must win"
        );
        let prefix = compiled.resolve(
            &[Keystroke::parse(prefix_key).expect("parse user chord prefix")],
            &contexts,
            false,
            false,
            false,
        );
        assert_eq!(prefix.action, None);
        assert!(
            prefix.pending,
            "{platform:?}: user chord prefix must remain pending"
        );
    }
}

#[test]
fn merge_runtime_defaults_respects_linux_explicit_empty_override() {
    let mut configured = legacy_18_keybindings();
    configured.push(KeybindingPreference {
        action: "terminal.clearScrollback".to_owned(),
        label: "Clear terminal and scrollback".to_owned(),
        description: String::new(),
        binding: "Ctrl+Shift+K".to_owned(),
        windows_binding: "Ctrl+Shift+K".to_owned(),
        mac_binding: "Cmd+K".to_owned(),
        linux_binding: Some(String::new()),
        scope: KeybindingScope::Terminal,
        editable: true,
    });

    let merged = merge_runtime_default_keybindings(&configured, KeybindingPlatform::Linux);
    let compiled = CompiledKeybindings::compile(&merged, KeybindingPlatform::Linux);
    assert!(compiled.diagnostics().is_empty());
    assert_eq!(
        compiled
            .resolve(
                &[Keystroke::parse("ctrl-shift-k").expect("parse Ctrl+Shift+K")],
                &terminal_context_stack(),
                false,
                false,
                false,
            )
            .action,
        None,
    );
    assert_eq!(
        effective_action_shortcut(
            &configured,
            KeybindingAction::TerminalClearScrollback,
            KeybindingPlatform::Linux,
        ),
        None
    );
    assert_eq!(
        effective_action_shortcut(
            &configured,
            KeybindingAction::TerminalClearScrollback,
            KeybindingPlatform::Windows,
        )
        .as_deref(),
        Some("Ctrl+Shift+K")
    );
}

#[test]
fn merge_runtime_defaults_linux_none_inherits_rebound_windows_binding_and_suppresses_conflict() {
    let mut configured = legacy_18_keybindings();
    let settings_open = configured
        .iter_mut()
        .find(|binding| binding.action == "settings.open")
        .expect("settings.open exists in legacy list");
    settings_open.binding = "Ctrl+Alt+S".to_owned();
    settings_open.windows_binding = "Ctrl+Shift+P".to_owned();
    settings_open.linux_binding = None;

    let merged = merge_runtime_default_keybindings(&configured, KeybindingPlatform::Linux);
    assert!(
        merged
            .iter()
            .all(|binding| binding.action != "workspace.commandPalette"),
    );
    let compiled = CompiledKeybindings::compile(&merged, KeybindingPlatform::Linux);
    assert!(compiled.diagnostics().is_empty());
    assert_eq!(
        compiled
            .resolve(
                &[Keystroke::parse("ctrl-shift-p").expect("parse Ctrl+Shift+P")],
                &terminal_context_stack(),
                false,
                false,
                false,
            )
            .action,
        Some(KeybindingAction::SettingsOpen)
    );
    assert_eq!(
        effective_action_shortcut(
            &configured,
            KeybindingAction::SettingsOpen,
            KeybindingPlatform::Linux,
        )
        .as_deref(),
        Some("Ctrl+Shift+P")
    );
    assert_eq!(
        effective_action_shortcut(
            &configured,
            KeybindingAction::WorkspaceCommandPalette,
            KeybindingPlatform::Linux,
        ),
        None
    );
}

#[test]
fn effective_runtime_shortcuts_matches_merged_defaults_disables_and_rebinds() {
    let mut configured = legacy_18_keybindings();
    let settings_open = configured
        .iter_mut()
        .find(|binding| binding.action == "settings.open")
        .expect("settings.open exists");
    settings_open.binding = "Ctrl+Alt+O".to_owned();
    settings_open.windows_binding = "Ctrl+Alt+O".to_owned();
    settings_open.mac_binding = "Cmd+Alt+O".to_owned();
    configured.push(KeybindingPreference {
        action: "terminal.toggleSessionLog".to_owned(),
        label: "Toggle terminal recording".to_owned(),
        description: String::new(),
        binding: String::new(),
        windows_binding: String::new(),
        mac_binding: String::new(),
        linux_binding: Some(String::new()),
        scope: KeybindingScope::Terminal,
        editable: true,
    });

    let win = effective_runtime_shortcuts(&configured, KeybindingPlatform::Windows);
    assert_eq!(
        win.get(&KeybindingAction::SettingsOpen).map(String::as_str),
        Some("Ctrl+Alt+O")
    );
    assert_eq!(
        win.get(&KeybindingAction::WorkspaceCommandPalette)
            .map(String::as_str),
        Some("Ctrl+Shift+P")
    );
    assert_eq!(
        win.get(&KeybindingAction::TerminalClearScrollback)
            .map(String::as_str),
        Some("Ctrl+Shift+X")
    );
    assert_eq!(win.get(&KeybindingAction::TerminalToggleSessionLog), None);
    assert_eq!(
        effective_action_shortcut(
            &configured,
            KeybindingAction::TerminalToggleSessionLog,
            KeybindingPlatform::Windows,
        ),
        None
    );

    let mac = effective_runtime_shortcuts(&configured, KeybindingPlatform::Mac);
    assert_eq!(
        mac.get(&KeybindingAction::SettingsOpen).map(String::as_str),
        Some("Cmd+Alt+O")
    );
    assert_eq!(
        mac.get(&KeybindingAction::TerminalClearScrollback)
            .map(String::as_str),
        Some("Cmd+K")
    );
    assert_eq!(mac.get(&KeybindingAction::TerminalToggleSessionLog), None);
}

#[test]
fn requires_terminal_binding_covers_terminal_bound_actions_and_excludes_global_ones() {
    for action in [
        KeybindingAction::TerminalSearch,
        KeybindingAction::TerminalClearScrollback,
        KeybindingAction::TerminalPaste,
        KeybindingAction::TerminalQuickSelect,
        KeybindingAction::TerminalToggleCopyMode,
        KeybindingAction::TerminalToggleSessionLog,
        KeybindingAction::TerminalCopyLastCommandOutput,
        KeybindingAction::TerminalTogglePaneZoom,
    ] {
        assert!(
            action.requires_terminal_binding(),
            "{action:?} must require a captured terminal binding"
        );
    }
    for action in [
        KeybindingAction::SettingsOpen,
        KeybindingAction::WorkspaceCommandPalette,
        KeybindingAction::TerminalNewTab,
        KeybindingAction::ToolLogs,
        KeybindingAction::ApplicationQuit,
    ] {
        assert!(
            !action.requires_terminal_binding(),
            "{action:?} must remain available without a terminal binding"
        );
    }
}
