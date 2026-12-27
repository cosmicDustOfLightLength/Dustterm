//! tmux quick reference; the shown text and the text sent are stored separately.

use super::TmuxQuickrefKind;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct TmuxQuickrefItem {
    pub(super) label_en: &'static str,
    pub(super) display: &'static str,
    pub(super) payload: &'static str,
    pub(super) kind: TmuxQuickrefKind,
    pub(super) template_only: bool,
}

const COMMANDS: [TmuxQuickrefItem; 10] = [
    TmuxQuickrefItem {
        label_en: "List sessions",
        display: "tmux ls",
        payload: "tmux ls",
        kind: TmuxQuickrefKind::Command,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "Create work session",
        display: "tmux new -s work",
        payload: "tmux new -s work",
        kind: TmuxQuickrefKind::Command,
        template_only: true,
    },
    TmuxQuickrefItem {
        label_en: "Attach to work",
        display: "tmux attach -t work",
        payload: "tmux attach -t work",
        kind: TmuxQuickrefKind::Command,
        template_only: true,
    },
    TmuxQuickrefItem {
        label_en: "Detach client",
        display: "tmux detach-client",
        payload: "tmux detach-client",
        kind: TmuxQuickrefKind::Command,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "Switch session",
        display: "tmux switch-client -t work",
        payload: "tmux switch-client -t work",
        kind: TmuxQuickrefKind::Command,
        template_only: true,
    },
    TmuxQuickrefItem {
        label_en: "Create logs window",
        display: "tmux new-window -n logs",
        payload: "tmux new-window -n logs",
        kind: TmuxQuickrefKind::Command,
        template_only: true,
    },
    TmuxQuickrefItem {
        label_en: "Split left/right",
        display: "tmux split-window -h",
        payload: "tmux split-window -h",
        kind: TmuxQuickrefKind::Command,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "Split top/bottom",
        display: "tmux split-window -v",
        payload: "tmux split-window -v",
        kind: TmuxQuickrefKind::Command,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "List work windows",
        display: "tmux list-windows -t work",
        payload: "tmux list-windows -t work",
        kind: TmuxQuickrefKind::Command,
        template_only: true,
    },
    TmuxQuickrefItem {
        label_en: "Reload tmux config",
        display: "tmux source-file ~/.tmux.conf",
        payload: "tmux source-file ~/.tmux.conf",
        kind: TmuxQuickrefKind::Command,
        template_only: false,
    },
];

const SHORTCUTS: [TmuxQuickrefItem; 10] = [
    TmuxQuickrefItem {
        label_en: "Detach client",
        display: "Ctrl-b d",
        payload: "\u{2}d",
        kind: TmuxQuickrefKind::Shortcut,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "New window",
        display: "Ctrl-b c",
        payload: "\u{2}c",
        kind: TmuxQuickrefKind::Shortcut,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "Next window",
        display: "Ctrl-b n",
        payload: "\u{2}n",
        kind: TmuxQuickrefKind::Shortcut,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "Previous window",
        display: "Ctrl-b p",
        payload: "\u{2}p",
        kind: TmuxQuickrefKind::Shortcut,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "Split left/right",
        display: "Ctrl-b %",
        payload: "\u{2}%",
        kind: TmuxQuickrefKind::Shortcut,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "Split top/bottom",
        display: "Ctrl-b \"",
        payload: "\u{2}\"",
        kind: TmuxQuickrefKind::Shortcut,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "Next pane",
        display: "Ctrl-b o",
        payload: "\u{2}o",
        kind: TmuxQuickrefKind::Shortcut,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "Close pane (prompts)",
        display: "Ctrl-b x",
        payload: "\u{2}x",
        kind: TmuxQuickrefKind::Shortcut,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "Copy mode",
        display: "Ctrl-b [",
        payload: "\u{2}[",
        kind: TmuxQuickrefKind::Shortcut,
        template_only: false,
    },
    TmuxQuickrefItem {
        label_en: "List key bindings",
        display: "Ctrl-b ?",
        payload: "\u{2}?",
        kind: TmuxQuickrefKind::Shortcut,
        template_only: false,
    },
];

pub(super) const fn commands() -> &'static [TmuxQuickrefItem] {
    &COMMANDS
}

pub(super) const fn shortcuts() -> &'static [TmuxQuickrefItem] {
    &SHORTCUTS
}

#[cfg(test)]
#[path = "../../../tests/unit/operations_quickref.rs"]
mod tests;
