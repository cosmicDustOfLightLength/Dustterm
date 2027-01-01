//! What the panel with information about the current terminal shows.

use std::fmt;

use dustterm_application::sessions::{CommandBlockSnapshot, CommandBlockState, CommandBlockText};

use crate::terminal_canvas::{
    TerminalLinkCandidateId, TerminalLinkSnapshot, TerminalLinkSnapshotIdentity, TerminalLinkSource,
};
use dustterm_domain::identity::{HostId, PaneId, SessionId, TabId};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextProjectionStatus {
    NoWorkspace,
    Restoring,
    Ready,
    Partial,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextConnectionKind {
    Terminal,
    Local,
    Ssh,
    Telnet,
    Serial,
    Container,
    FileWorkspace,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextConnectionStatus {
    Ready,
    Starting,
    Restoring,
    Closing,
    Failed,
    Offline,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextTabSummary {
    pub tab_id: TabId,
    pub title: String,
    pub kind: ContextConnectionKind,
    pub machine_id: Option<String>,
    pub active: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextTargetSummary {
    pub kind: ContextConnectionKind,
    pub label: String,
    pub host_id: Option<HostId>,
    pub container_id: Option<String>,
    pub reference: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextLocationSource {
    LiveShellIntegration,
    PersistedCurrentDirectory,
    ConfiguredStartDirectory,
    WorkspaceFile,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextLocationConfidence {
    High,
    Medium,
    Low,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextLocationSummary {
    pub path: Option<String>,
    pub source: ContextLocationSource,
    pub confidence: ContextLocationConfidence,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextPaneSummary {
    pub pane_id: PaneId,
    pub tab_id: TabId,
    pub session_id: Option<SessionId>,
    pub title: String,
    pub kind: ContextConnectionKind,
    pub host_id: Option<HostId>,
    pub target_ref: Option<String>,
    pub status: ContextConnectionStatus,
    pub cwd: Option<String>,
    pub shell: Option<String>,
    pub columns: u16,
    pub rows: u16,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ContextRuntimeSummary {
    pub tab_count: usize,
    pub pane_count: usize,
    pub ready_pane_count: usize,
    pub pending_pane_count: usize,
    pub failed_pane_count: usize,
    pub latency_ms: Option<u64>,
    pub tmux_attached: Option<bool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextSourceStatus {
    Available,
    Loading,
    Stale,
    Unavailable,
    Error,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextSourceSummary {
    pub source: String,
    pub status: ContextSourceStatus,
    pub updated_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextDiagnosticSeverity {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextDiagnosticSummary {
    pub id: String,
    pub code: String,
    pub summary: String,
    pub severity: ContextDiagnosticSeverity,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextArtifactIndexState {
    Available,
    Partial,
    Loading,
    Stale,
    NotConnected,
    Unavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextArtifactSummary {
    pub category: ContextArtifactCategory,
    pub title: String,
    pub observed_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContextArtifactCategory {
    Link,
    Command,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContextArtifactIndex {
    pub state: ContextArtifactIndexState,
    pub entries: Vec<ContextArtifactSummary>,
}

impl ContextArtifactIndex {
    pub fn not_connected() -> Self {
        Self {
            state: ContextArtifactIndexState::NotConnected,
            entries: Vec::new(),
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct ContextTerminalLinkSummary {
    pub(crate) id: TerminalLinkCandidateId,
    pub(crate) source: TerminalLinkSource,
    pub(crate) label: std::sync::Arc<str>,
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct ContextTerminalLinkIndex {
    pub(crate) state: ContextArtifactIndexState,
    pub(crate) identity: Option<TerminalLinkSnapshotIdentity>,
    pub(crate) entries: Vec<ContextTerminalLinkSummary>,
}

impl fmt::Debug for ContextTerminalLinkIndex {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ContextTerminalLinkIndex")
            .field("state", &self.state)
            .field("has_identity", &self.identity.is_some())
            .field("entry_count", &self.entries.len())
            .finish()
    }
}

impl ContextTerminalLinkIndex {
    pub(crate) fn not_connected() -> Self {
        Self {
            state: ContextArtifactIndexState::NotConnected,
            identity: None,
            entries: Vec::new(),
        }
    }

    pub(crate) fn loading() -> Self {
        Self {
            state: ContextArtifactIndexState::Loading,
            identity: None,
            entries: Vec::new(),
        }
    }

    pub(crate) fn unavailable() -> Self {
        Self {
            state: ContextArtifactIndexState::Unavailable,
            identity: None,
            entries: Vec::new(),
        }
    }

    pub(crate) fn from_snapshot(snapshot: &TerminalLinkSnapshot, is_current: bool) -> Self {
        Self {
            state: terminal_link_state(is_current, snapshot.partial),
            identity: Some(snapshot.identity.clone()),
            entries: snapshot
                .candidates
                .iter()
                .map(|candidate| ContextTerminalLinkSummary {
                    id: candidate.id(),
                    source: candidate.source(),
                    label: std::sync::Arc::from(candidate.label()),
                })
                .collect(),
        }
    }
}

pub(super) fn terminal_link_state(is_current: bool, is_partial: bool) -> ContextArtifactIndexState {
    if !is_current {
        ContextArtifactIndexState::Stale
    } else if is_partial {
        ContextArtifactIndexState::Partial
    } else {
        ContextArtifactIndexState::Available
    }
}

pub(crate) fn terminal_link_identity_matches(
    identity: &TerminalLinkSnapshotIdentity,
    current_binding: &dustterm_application::sessions::UiSessionBinding,
    current_session_id: &SessionId,
    current_revision: u64,
    current_scrollback_offset: usize,
    current_size: dustterm_domain::sessions::TerminalSize,
) -> bool {
    &identity.binding == current_binding
        && identity.binding.session_id.as_str() == current_session_id.as_str()
        && identity.revision == current_revision
        && identity.scrollback_offset == current_scrollback_offset
        && identity.size == current_size
}

pub(super) fn command_block_artifact_index(
    snapshot: &CommandBlockSnapshot,
) -> ContextArtifactIndex {
    let entries = snapshot
        .blocks
        .iter()
        .enumerate()
        .map(|(index, block)| {
            let text_status = match &block.command {
                CommandBlockText::Known(_) => "Text filtered",
                CommandBlockText::Unknown(_) => "Text unavailable",
            };
            let state_status = match block.state {
                CommandBlockState::Running => "Running".to_owned(),
                CommandBlockState::Finished {
                    exit_code: Some(code),
                } => format!("Exit code {code}"),
                CommandBlockState::Finished { exit_code: None } => "Ended".to_owned(),
                CommandBlockState::Unknown(_) => "Unknown result".to_owned(),
            };
            ContextArtifactSummary {
                category: ContextArtifactCategory::Command,
                title: format!("Command block {} · {text_status} · {state_status}", index + 1),
                observed_at: None,
            }
        })
        .collect();
    ContextArtifactIndex {
        state: ContextArtifactIndexState::Partial,
        entries,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ContextWorkspaceProjection {
    pub(crate) status: ContextProjectionStatus,
    pub(crate) subject_title: String,
    pub(crate) machine_id: Option<String>,
    pub(crate) selected_host_id: Option<HostId>,
    pub(crate) tabs: Vec<ContextTabSummary>,
    pub(crate) active_tab_id: Option<TabId>,
    pub(crate) active_target: Option<ContextTargetSummary>,
    pub(crate) location: ContextLocationSummary,
    pub(crate) active_pane: Option<ContextPaneSummary>,
    pub(crate) runtime: ContextRuntimeSummary,
    pub(crate) sources: Vec<ContextSourceSummary>,
    pub(crate) diagnostics: Vec<ContextDiagnosticSummary>,
    pub(crate) terminal_links: ContextTerminalLinkIndex,
}

impl ContextWorkspaceProjection {
    pub(crate) fn unavailable() -> Self {
        Self {
            status: ContextProjectionStatus::NoWorkspace,
            subject_title: "Current workspace".to_owned(),
            machine_id: None,
            selected_host_id: None,
            tabs: Vec::new(),
            active_tab_id: None,
            active_target: None,
            location: ContextLocationSummary {
                path: None,
                source: ContextLocationSource::Unavailable,
                confidence: ContextLocationConfidence::Unknown,
            },
            active_pane: None,
            runtime: ContextRuntimeSummary::default(),
            sources: vec![ContextSourceSummary {
                source: "Workspace".to_owned(),
                status: ContextSourceStatus::Unavailable,
                updated_at: None,
            }],
            diagnostics: Vec::new(),
            terminal_links: ContextTerminalLinkIndex::not_connected(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ContextNavigationTarget {
    Host(HostId),
    Tab(TabId),
    Pane(PaneId),
}
