//! Targets of Quick Open and the searchable workspace.

use std::collections::BTreeMap;

use dustterm_application::{
    sessions::{TerminalCommandContext, UiSessionBinding},
    workspace::{FileWorkspaceItem, WorkspaceSessionSnapshot, WorkspaceSessionTab},
};
use dustterm_domain::identity::{HostId, PaneId, TabId};

use crate::keybindings::KeybindingAction;

pub(super) const MAX_QUICK_OPEN_ENTRIES: usize = 200;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QuickOpenMode {
    QuickOpen,
    CommandPalette,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuickOpenOpenContext {
    pub workspace: Option<WorkspaceSessionSnapshot>,
    pub terminal: Option<QuickOpenTerminalTarget>,
    pub terminal_binding: Option<UiSessionBinding>,
    pub action_shortcuts: BTreeMap<KeybindingAction, String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuickOpenTerminalTarget {
    pub binding: UiSessionBinding,
    pub context: TerminalCommandContext,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QuickOpenSelection {
    Action(KeybindingAction),
    Host(HostId),
    Tab(TabId),
    Pane {
        tab_id: TabId,
        pane_id: PaneId,
    },
    WorkspaceFile(TabId),
    CurrentDirectory {
        tab_id: TabId,
        pane_id: PaneId,
        path: String,
    },
    HistoryCommand(String),
    Snippet(String),
    Workflow(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum QuickOpenEvent {
    Dismissed {
        origin_binding: Option<UiSessionBinding>,
    },
    Selected {
        selection: QuickOpenSelection,
        origin: Option<Box<QuickOpenTerminalTarget>>,
        terminal_binding: Option<UiSessionBinding>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuickOpenEntry {
    pub(super) label: String,
    pub(super) detail: String,
    pub(super) shortcut: Option<String>,
    pub(super) keywords: Vec<String>,
    pub(super) selection: Option<QuickOpenSelection>,
    pub(super) disabled: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum QuickOpenSourceStatus {
    Info(String),
    Error(String),
}

impl QuickOpenEntry {
    pub(super) fn history_command_is_insertable(command: &str) -> bool {
        !command.trim().is_empty()
            && command.chars().count() <= 8_000
            && command.len() <= 32_000
            && !command.chars().any(char::is_control)
    }

    pub(super) fn matches_query(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        query.is_empty()
            || self.label.to_lowercase().contains(&query)
            || self.detail.to_lowercase().contains(&query)
            || self
                .keywords
                .iter()
                .any(|keyword| keyword.to_lowercase().contains(&query))
    }
}

pub(super) fn workspace_entries(
    snapshot: &WorkspaceSessionSnapshot,
    query: &str,
) -> Vec<QuickOpenEntry> {
    let mut entries = Vec::new();
    for tab in &snapshot.terminal_tabs {
        match tab {
            WorkspaceSessionTab::Terminal {
                id,
                title,
                machine_id,
                layout,
                ..
            } => {
                push_matching(
                    &mut entries,
                    QuickOpenEntry {
                        label: title.clone(),
                        detail: text("Terminal tab"),
                        shortcut: None,
                        keywords: vec![id.to_string(), machine_id.clone()],
                        selection: Some(QuickOpenSelection::Tab(id.clone())),
                        disabled: false,
                    },
                    query,
                );
                for pane_id in layout.pane_ids() {
                    let Some(pane) = snapshot
                        .terminal_panes
                        .iter()
                        .find(|pane| pane.id == pane_id)
                    else {
                        continue;
                    };
                    let cwd = pane
                        .current_cwd
                        .as_deref()
                        .filter(|cwd| !cwd.trim().is_empty())
                        .or_else(|| pane.cwd.as_deref().filter(|cwd| !cwd.trim().is_empty()));
                    let detail = cwd.map_or_else(
                        || text("Terminal pane"),
                        |cwd| format!("{} · {cwd}", text("Terminal pane")),
                    );
                    push_matching(
                        &mut entries,
                        QuickOpenEntry {
                            label: pane.title.clone(),
                            detail,
                            shortcut: None,
                            keywords: vec![pane.id.to_string(), pane.machine_id.clone()],
                            selection: Some(QuickOpenSelection::Pane {
                                tab_id: id.clone(),
                                pane_id: pane.id.clone(),
                            }),
                            disabled: false,
                        },
                        query,
                    );
                    if let Some(path) = cwd {
                        push_matching(
                            &mut entries,
                            QuickOpenEntry {
                                label: path.to_owned(),
                                detail: text("Current terminal directory"),
                                shortcut: None,
                                keywords: vec![pane.title.clone(), pane.id.to_string()],
                                selection: Some(QuickOpenSelection::CurrentDirectory {
                                    tab_id: id.clone(),
                                    pane_id: pane.id.clone(),
                                    path: path.to_owned(),
                                }),
                                disabled: false,
                            },
                            query,
                        );
                    }
                }
            }
            WorkspaceSessionTab::SftpTransfer {
                id,
                title,
                machine_id,
                ..
            } => push_matching(
                &mut entries,
                QuickOpenEntry {
                    label: title.clone(),
                    detail: text("SFTP tab"),
                    shortcut: None,
                    keywords: vec![id.to_string(), machine_id.clone()],
                    selection: Some(QuickOpenSelection::Tab(id.clone())),
                    disabled: false,
                },
                query,
            ),
            WorkspaceSessionTab::FileWorkspace {
                id,
                title,
                machine_id,
                state,
                ..
            } => {
                let path = state.active_path().or_else(|| {
                    state.items.iter().find_map(|item| match item {
                        FileWorkspaceItem::Directory { path, .. } => Some(path.as_str()),
                        FileWorkspaceItem::Document { .. } => None,
                    })
                });
                let mut keywords = vec![id.to_string(), machine_id.clone()];
                for item in &state.items {
                    keywords.push(item.path().to_owned());
                    if let FileWorkspaceItem::Document { title, .. } = item {
                        keywords.push(title.clone());
                    }
                }
                push_matching(
                    &mut entries,
                    QuickOpenEntry {
                        label: title.clone(),
                        detail: path
                            .map(str::to_owned)
                            .unwrap_or_else(|| text("File workspace")),
                        shortcut: None,
                        keywords,
                        selection: Some(QuickOpenSelection::WorkspaceFile(id.clone())),
                        disabled: false,
                    },
                    query,
                );
            }
            WorkspaceSessionTab::WorkspaceFile {
                id, title, path, ..
            } => push_matching(
                &mut entries,
                QuickOpenEntry {
                    label: title.clone(),
                    detail: path.clone(),
                    shortcut: None,
                    keywords: vec![id.to_string(), path.clone()],
                    selection: Some(QuickOpenSelection::WorkspaceFile(id.clone())),
                    disabled: false,
                },
                query,
            ),
            WorkspaceSessionTab::Extension {
                id,
                title,
                content_id,
                ..
            } => push_matching(
                &mut entries,
                QuickOpenEntry {
                    label: title.clone(),
                    detail: text("Tab"),
                    shortcut: None,
                    keywords: vec![id.to_string(), content_id.clone()],
                    selection: Some(QuickOpenSelection::Tab(id.clone())),
                    disabled: false,
                },
                query,
            ),
            WorkspaceSessionTab::Unsupported { .. } => {}
        }
        if entries.len() >= MAX_QUICK_OPEN_ENTRIES {
            break;
        }
    }
    entries
}

pub(super) fn push_matching(entries: &mut Vec<QuickOpenEntry>, entry: QuickOpenEntry, query: &str) {
    if entries.len() < MAX_QUICK_OPEN_ENTRIES && entry.matches_query(query) {
        entries.push(entry);
    }
}

pub(super) fn text(english: &'static str) -> String {
    crate::locale::text(english).to_string()
}
