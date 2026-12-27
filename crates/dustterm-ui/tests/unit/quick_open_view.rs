
use std::collections::BTreeMap;

use crate::features::quick_open::{QuickOpenMode, QuickOpenOpenContext, QuickOpenSelection};
use crate::keybindings::KeybindingAction;
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::{
    commands::SnippetRisk,
    connections::RemoteProtocol,
    identity::{PaneId, SessionId, TabId},
    sessions::SessionOwner,
};
use tokio_util::sync::CancellationToken;

use super::{
    action_category, action_label, append_command_catalogs, 
    local_search_entries, remote_protocol_label, snippet_risk_label,
};

fn ui_binding() -> UiSessionBinding {
    UiSessionBinding {
        session_id: SessionId::new(),
        owner: SessionOwner::Ui {
            tab_id: TabId::new(),
            pane_id: PaneId::new(),
        },
        session_generation: 3,
    }
}

#[test]
fn terminal_search_remains_enabled_without_a_clean_prompt_context() {
    let binding = ui_binding();
    let context = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: Some(binding.clone()),
        action_shortcuts: BTreeMap::new(),
    };

    let entries = local_search_entries(&context, QuickOpenMode::CommandPalette, "terminal.search");
    let search = entries
        .iter()
        .find(|entry| {
            entry.selection == Some(QuickOpenSelection::Action(KeybindingAction::TerminalSearch))
        })
        .expect("terminal search action is listed");

    assert!(!search.disabled);
}

#[test]
fn terminal_clear_scrollback_requires_a_captured_binding() {
    let without_terminal = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: None,
        action_shortcuts: BTreeMap::new(),
    };
    let unavailable = local_search_entries(
        &without_terminal,
        QuickOpenMode::CommandPalette,
        "terminal.clearScrollback",
    )
    .into_iter()
    .find(|entry| {
        entry.selection
            == Some(QuickOpenSelection::Action(
                KeybindingAction::TerminalClearScrollback,
            ))
    })
    .expect("terminal clear scrollback action remains discoverable");
    assert!(unavailable.disabled);
    assert!(!unavailable.label.is_empty());

    let with_terminal = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: Some(ui_binding()),
        action_shortcuts: BTreeMap::new(),
    };
    let available = local_search_entries(
        &with_terminal,
        QuickOpenMode::CommandPalette,
        "terminal.clearScrollback",
    )
    .into_iter()
    .find(|entry| {
        entry.selection
            == Some(QuickOpenSelection::Action(
                KeybindingAction::TerminalClearScrollback,
            ))
    })
    .expect("terminal clear scrollback action is listed");
    assert!(!available.disabled);
}

#[test]
fn terminal_search_is_disabled_when_no_binding_was_captured() {
    let context = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: None,
        action_shortcuts: BTreeMap::new(),
    };

    let entries = local_search_entries(&context, QuickOpenMode::CommandPalette, "terminal.search");
    let search = entries
        .iter()
        .find(|entry| {
            entry.selection == Some(QuickOpenSelection::Action(KeybindingAction::TerminalSearch))
        })
        .expect("terminal search action remains discoverable");

    assert!(search.disabled);
    assert!(!search.detail.is_empty());
}

#[test]
fn terminal_paste_requires_a_captured_binding() {
    let without_terminal = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: None,
        action_shortcuts: BTreeMap::new(),
    };
    let unavailable = local_search_entries(
        &without_terminal,
        QuickOpenMode::CommandPalette,
        "terminal.paste",
    )
    .into_iter()
    .find(|entry| {
        entry.selection == Some(QuickOpenSelection::Action(KeybindingAction::TerminalPaste))
    })
    .expect("terminal paste action remains discoverable");
    assert!(unavailable.disabled);
    assert!(!unavailable.label.is_empty());

    let with_terminal = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: Some(ui_binding()),
        action_shortcuts: BTreeMap::new(),
    };
    let available = local_search_entries(
        &with_terminal,
        QuickOpenMode::CommandPalette,
        "terminal.paste",
    )
    .into_iter()
    .find(|entry| {
        entry.selection == Some(QuickOpenSelection::Action(KeybindingAction::TerminalPaste))
    })
    .expect("terminal paste action appears for captured target");
    assert!(!available.disabled);
}

#[test]
fn command_palette_empty_query_keeps_quit_after_existing_actions() {
    let context = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: None,
        action_shortcuts: BTreeMap::new(),
    };

    let entries = local_search_entries(&context, QuickOpenMode::CommandPalette, "");
    let first = entries.first().expect("default action list is not empty");
    let last = entries.last().expect("default action list is not empty");

    assert_eq!(
        first.selection,
        Some(QuickOpenSelection::Action(KeybindingAction::SettingsOpen))
    );
    assert_eq!(
        last.selection,
        Some(QuickOpenSelection::Action(
            KeybindingAction::ApplicationQuit
        ))
    );
}

#[test]
fn command_palette_uses_human_details_while_preserving_action_search_ids() {
    let context = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: Some(ui_binding()),
        action_shortcuts: BTreeMap::new(),
    };

    let entries = local_search_entries(&context, QuickOpenMode::CommandPalette, "");
    let action_entries: Vec<_> = entries
        .iter()
        .filter_map(|entry| match entry.selection.as_ref() {
            Some(QuickOpenSelection::Action(action)) => Some((entry, *action)),
            _ => None,
        })
        .collect();

    assert!(!action_entries.is_empty());
    for (entry, action) in action_entries {
        let action_id = action.id();
        assert!(!entry.label.contains(action_id));
        assert!(!entry.detail.contains(action_id));
        assert!(!entry.detail.starts_with("Action ·"));
        assert!(entry.keywords.iter().any(|keyword| keyword == action_id));
    }
}

#[test]
fn command_history_action_matches_tool_rail_name_and_id() {
    let label = action_label(KeybindingAction::ToolLogs);
    assert!(label == "Open command history" || label == "Open command history");
    let context = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: None,
        action_shortcuts: BTreeMap::new(),
    };
    let entries = local_search_entries(&context, QuickOpenMode::CommandPalette, &label);
    assert!(entries.iter().any(|entry| {
        entry.selection == Some(QuickOpenSelection::Action(KeybindingAction::ToolLogs))
            && entry
                .keywords
                .iter()
                .any(|keyword| keyword == KeybindingAction::ToolLogs.id())
    }));
}

#[test]
fn quick_open_metadata_uses_readable_protocol_and_risk_labels() {
    assert_ne!(remote_protocol_label(RemoteProtocol::Ssh), "Host · Ssh");
    assert_ne!(snippet_risk_label(SnippetRisk::Inspect), "Inspect");
    assert_ne!(action_category(KeybindingAction::SettingsOpen), "Action");
}

#[test]
fn missing_command_service_keeps_a_visible_status() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let context = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: None,
        action_shortcuts: BTreeMap::new(),
    };
    let mut entries = Vec::new();
    let mut statuses = Vec::new();

    runtime.block_on(append_command_catalogs(
        None,
        &context,
        "",
        &CancellationToken::new(),
        &mut entries,
        &mut statuses,
    ));

    assert!(entries.is_empty());
    assert_eq!(statuses.len(), 1);
}

#[test]
fn command_palette_attaches_runtime_shortcuts_and_gates_terminal_actions_consistently() {
    let shortcuts = BTreeMap::from([
        (
            KeybindingAction::TerminalClearScrollback,
            "Ctrl+Shift+K".to_owned(),
        ),
        (
            KeybindingAction::TerminalToggleSessionLog,
            "Ctrl+Shift+R".to_owned(),
        ),
    ]);
    let without_terminal = QuickOpenOpenContext {
        workspace: None,
        terminal: None,
        terminal_binding: None,
        action_shortcuts: shortcuts.clone(),
    };

    let matched_by_shortcut = local_search_entries(
        &without_terminal,
        QuickOpenMode::CommandPalette,
        "ctrl+shift+k",
    );
    let clear = matched_by_shortcut
        .iter()
        .find(|entry| {
            entry.selection
                == Some(QuickOpenSelection::Action(
                    KeybindingAction::TerminalClearScrollback,
                ))
        })
        .expect("shortcut text must be searchable in command palette");
    assert_eq!(clear.shortcut.as_deref(), Some("Ctrl+Shift+K"));
    assert!(clear.disabled);

    let all_without_terminal =
        local_search_entries(&without_terminal, QuickOpenMode::CommandPalette, "");
    for entry in &all_without_terminal {
        if let Some(QuickOpenSelection::Action(action)) = entry.selection {
            assert_eq!(
                entry.disabled,
                action.requires_terminal_binding(),
                "{action:?} disabled state must match requires_terminal_binding()"
            );
        }
    }

    let with_terminal = QuickOpenOpenContext {
        terminal_binding: Some(ui_binding()),
        ..without_terminal
    };
    let all_with_terminal = local_search_entries(&with_terminal, QuickOpenMode::CommandPalette, "");
    let record = all_with_terminal
        .iter()
        .find(|entry| {
            entry.selection
                == Some(QuickOpenSelection::Action(
                    KeybindingAction::TerminalToggleSessionLog,
                ))
        })
        .expect("toggle session log action is listed");
    assert_eq!(record.shortcut.as_deref(), Some("Ctrl+Shift+R"));
    assert!(!record.disabled);
}
