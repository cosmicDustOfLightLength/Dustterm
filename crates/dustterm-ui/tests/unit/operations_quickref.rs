
use super::{commands, shortcuts};
use crate::features::operations::TmuxQuickrefKind;

#[test]
fn quickref_commands_are_fixed_and_readable() {
    let items = commands();

    assert_eq!(items.len(), 10);
    assert_eq!(items.len() + shortcuts().len(), 20);
    assert!(
        items
            .iter()
            .all(|item| item.kind == TmuxQuickrefKind::Command)
    );
    assert!(items.iter().all(|item| !item.payload.is_empty()));
    assert!(
        items
            .iter()
            .all(|item| !item.payload.chars().any(char::is_control))
    );
}

#[test]
fn quickref_shortcuts_preserve_tmux_prefix_bytes() {
    let items = shortcuts();

    assert_eq!(items.len(), 10);
    assert!(
        items
            .iter()
            .all(|item| item.kind == TmuxQuickrefKind::Shortcut)
    );
    assert!(items.iter().all(|item| item.payload.starts_with('\u{2}')));
    assert!(
        items
            .iter()
            .all(|item| !item.display.chars().any(char::is_control))
    );
}

#[test]
fn quickref_labels_match_main_tool_panel_order() {
    assert_eq!(
        commands()
            .iter()
            .map(|item| item.label_en)
            .collect::<Vec<_>>(),
        vec![
            "List sessions",
            "Create work session",
            "Attach to work",
            "Detach client",
            "Switch session",
            "Create logs window",
            "Split left/right",
            "Split top/bottom",
            "List work windows",
            "Reload tmux config",
        ]
    );
    assert_eq!(
        shortcuts()
            .iter()
            .map(|item| item.label_en)
            .collect::<Vec<_>>(),
        vec![
            "Detach client",
            "New window",
            "Next window",
            "Previous window",
            "Split left/right",
            "Split top/bottom",
            "Next pane",
            "Close pane (prompts)",
            "Copy mode",
            "List key bindings",
        ]
    );
}

#[test]
fn quickref_placeholder_commands_are_marked_template_only() {
    let template_displays = commands()
        .iter()
        .filter(|item| item.template_only)
        .map(|item| item.display)
        .collect::<Vec<_>>();
    assert_eq!(
        template_displays,
        vec![
            "tmux new -s work",
            "tmux attach -t work",
            "tmux switch-client -t work",
            "tmux new-window -n logs",
            "tmux list-windows -t work",
        ]
    );
    assert!(
        commands()
            .iter()
            .filter(|item| !item.template_only)
            .all(|item| !item.display.contains("work") && !item.display.contains("logs"))
    );
    assert!(shortcuts().iter().all(|item| !item.template_only));
}
