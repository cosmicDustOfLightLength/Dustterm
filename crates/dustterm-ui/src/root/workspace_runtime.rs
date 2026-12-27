//! Maps saved panes to running sessions. Sessions, frames and targets stay in memory; only pane IDs
//! and targets are saved.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui_kit::SharedString;
use dustterm_application::platform::external_launch::ExternalTargetLease;
use dustterm_application::{
    sessions::UiSessionBinding,
    workspace::{WorkspaceSessionPane, WorkspaceSessionSnapshot, WorkspaceSessionTab},
};
use dustterm_domain::{
    identity::{PaneId, SessionId, TabId},
    sessions::{SessionOwner, SessionTarget, TerminalSize},
    workspace::TerminalLayoutNode,
};
use dustterm_terminal::snapshot::{RenderSnapshot, RenderSnapshotRequest};

use super::session_queue::{SnapshotRequestGate, SnapshotRequestToken};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RuntimePanePhase {
    RestorePending,
    Ready,
    RestoreFailed,
    Closing,
    CloseFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorkspaceRuntimeError {
    InvalidSnapshot,
    DuplicatePane,
    PaneMissing,
    PaneNotRestorable,
    DuplicateSession,
    SessionMismatch,
    PaneNotReady,
    OrphanCleanupMissing,
    OrphanCleanupInProgress,
    OrphanCleanupGenerationExhausted,
}

pub(super) struct RuntimeTerminalPane {
    pub tab_id: TabId,
    pub persisted: WorkspaceSessionPane,
    pub phase: RuntimePanePhase,
    pub session_id: Option<SessionId>,
    /// Only a naturally retired view can regain read-only history access after close cleanup fails.
    pub retired_history_binding: Option<UiSessionBinding>,
    pub target: Option<SessionTarget>,
    pub view_size: TerminalSize,
    pub size: TerminalSize,
    pub pending_resize: Option<TerminalSize>,
    pub pending_history_view_resize: Option<TerminalSize>,
    pub snapshot: Option<RenderSnapshot>,
    pub current_working_directory: Option<Arc<str>>,
    pub status: Option<SharedString>,
    pub last_snapshot_error: bool,
    pub external_lease: Option<ExternalTargetLease>,
    pub transient: bool,
    snapshot_gate: SnapshotRequestGate,
    snapshot_in_flight: Option<InFlightSnapshot>,
    snapshot_dirty: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct InFlightSnapshot {
    session_id: SessionId,
    token: SnapshotRequestToken,
}

pub(super) struct OrphanCleanupInput {
    pub(super) tab_id: TabId,
    pub(super) pane_id: PaneId,
    pub(super) session_id: SessionId,
    pub(super) target: SessionTarget,
    pub(super) size: TerminalSize,
    pub(super) snapshot: Option<RenderSnapshot>,
    pub(super) status: SharedString,
    pub(super) external_lease: Option<ExternalTargetLease>,
    pub(super) transient: bool,
}

pub(super) struct OrphanCleanupSession {
    pub tab_id: TabId,
    pub pane_id: PaneId,
    pub session_id: SessionId,
    pub target: SessionTarget,
    pub size: TerminalSize,
    pub snapshot: Option<RenderSnapshot>,
    pub status: SharedString,
    pub external_lease: Option<ExternalTargetLease>,
    pub transient: bool,
    pub cleanup_generation: u64,
    pub cleanup_in_flight: bool,
}

pub(super) struct DetachedRuntimeTab {
    pub(super) tab_id: TabId,
    pub(super) layout: TerminalLayoutNode,
    pub(super) panes: Vec<(PaneId, RuntimeTerminalPane)>,
}

pub(super) struct WorkspaceRuntime {
    panes: HashMap<PaneId, RuntimeTerminalPane>,
    pane_by_session: HashMap<SessionId, PaneId>,
    layouts_by_tab: HashMap<TabId, TerminalLayoutNode>,
    orphan_cleanup: HashMap<SessionId, OrphanCleanupSession>,
}

impl WorkspaceRuntime {
    pub fn detach_terminal_tab(
        &mut self,
        tab_id: &TabId,
    ) -> Result<DetachedRuntimeTab, WorkspaceRuntimeError> {
        let layout = self
            .layouts_by_tab
            .get(tab_id)
            .cloned()
            .ok_or(WorkspaceRuntimeError::InvalidSnapshot)?;
        let pane_ids = layout.pane_ids();
        if pane_ids.is_empty()
            || self
                .panes
                .iter()
                .any(|(id, pane)| &pane.tab_id == tab_id && !pane_ids.contains(id))
        {
            return Err(WorkspaceRuntimeError::InvalidSnapshot);
        }
        for pane_id in &pane_ids {
            let pane = self
                .panes
                .get(pane_id)
                .ok_or(WorkspaceRuntimeError::PaneMissing)?;
            if &pane.tab_id != tab_id
                || matches!(
                    pane.phase,
                    RuntimePanePhase::Closing | RuntimePanePhase::CloseFailed
                )
            {
                return Err(WorkspaceRuntimeError::PaneNotReady);
            }
            if let Some(session_id) = &pane.session_id
                && (self.pane_by_session.get(session_id) != Some(pane_id)
                    || pane.target.is_none()
                    || self.orphan_cleanup.contains_key(session_id))
            {
                return Err(WorkspaceRuntimeError::SessionMismatch);
            }
        }
        let mut panes = Vec::with_capacity(pane_ids.len());
        for pane_id in pane_ids {
            let Some(pane) = self.panes.remove(&pane_id) else {
                for (id, pane) in panes {
                    self.panes.insert(id, pane);
                }
                return Err(WorkspaceRuntimeError::PaneMissing);
            };
            panes.push((pane_id, pane));
        }
        for (_, pane) in &panes {
            if let Some(session_id) = &pane.session_id {
                self.pane_by_session.remove(session_id);
            }
        }
        self.layouts_by_tab.remove(tab_id);
        Ok(DetachedRuntimeTab {
            tab_id: tab_id.clone(),
            layout,
            panes,
        })
    }

    pub fn can_insert_detached_terminal_tab(&self, detached: &DetachedRuntimeTab) -> bool {
        let pane_ids = detached.layout.pane_ids();
        let mut sessions = HashSet::new();
        let mut seen_panes = HashSet::new();
        !(detached.layout.validate().is_err()
            || self.layouts_by_tab.contains_key(&detached.tab_id)
            || pane_ids.len() != detached.panes.len()
            || detached.panes.iter().any(|(id, pane)| {
                !pane_ids.contains(id)
                    || !seen_panes.insert(id.clone())
                    || &pane.persisted.id != id
                    || pane.tab_id != detached.tab_id
                    || matches!(
                        pane.phase,
                        RuntimePanePhase::Closing | RuntimePanePhase::CloseFailed
                    )
                    || (pane.session_id.is_some() && pane.target.is_none())
                    || self.panes.contains_key(id)
                    || pane.session_id.as_ref().is_some_and(|session_id| {
                        !sessions.insert(session_id.clone())
                            || self.pane_by_session.contains_key(session_id)
                            || self.orphan_cleanup.contains_key(session_id)
                    })
            }))
    }

    pub fn insert_detached_terminal_tab(
        &mut self,
        mut detached: DetachedRuntimeTab,
    ) -> Result<(), (WorkspaceRuntimeError, Box<DetachedRuntimeTab>)> {
        if !self.can_insert_detached_terminal_tab(&detached) {
            return Err((WorkspaceRuntimeError::InvalidSnapshot, Box::new(detached)));
        }
        self.layouts_by_tab.insert(detached.tab_id, detached.layout);
        for (pane_id, mut pane) in detached.panes.drain(..) {
            pane.snapshot_gate.invalidate();
            pane.snapshot_in_flight = None;
            pane.snapshot_dirty = true;
            if let Some(session_id) = &pane.session_id {
                self.pane_by_session
                    .insert(session_id.clone(), pane_id.clone());
            }
            self.panes.insert(pane_id, pane);
        }
        Ok(())
    }

    pub fn from_snapshot(
        snapshot: &WorkspaceSessionSnapshot,
    ) -> Result<Self, WorkspaceRuntimeError> {
        if snapshot.validate().is_err() {
            return Err(WorkspaceRuntimeError::InvalidSnapshot);
        }
        let persisted_panes = snapshot
            .terminal_panes
            .iter()
            .map(|pane| (pane.id.clone(), pane))
            .collect::<HashMap<_, _>>();
        let mut runtime = Self::default();
        for tab in &snapshot.terminal_tabs {
            let WorkspaceSessionTab::Terminal {
                id: tab_id, layout, ..
            } = tab
            else {
                continue;
            };
            runtime.register_tab_layout(tab_id.clone(), layout.clone());
            for pane_id in layout.pane_ids() {
                let pane = persisted_panes
                    .get(&pane_id)
                    .ok_or(WorkspaceRuntimeError::InvalidSnapshot)?;
                runtime.register_pending_pane(tab_id.clone(), (*pane).clone())?;
            }
        }
        Ok(runtime)
    }

    pub fn register_pending_pane(
        &mut self,
        tab_id: TabId,
        pane: WorkspaceSessionPane,
    ) -> Result<(), WorkspaceRuntimeError> {
        if self.panes.contains_key(&pane.id) {
            return Err(WorkspaceRuntimeError::DuplicatePane);
        }
        self.panes.insert(
            pane.id.clone(),
            RuntimeTerminalPane {
                tab_id,
                persisted: pane,
                phase: RuntimePanePhase::RestorePending,
                session_id: None,
                retired_history_binding: None,
                target: None,
                view_size: TerminalSize::default(),
                size: TerminalSize::default(),
                pending_resize: None,
                pending_history_view_resize: None,
                snapshot: None,
                current_working_directory: None,
                status: None,
                last_snapshot_error: false,
                external_lease: None,
                transient: false,
                snapshot_gate: SnapshotRequestGate::default(),
                snapshot_in_flight: None,
                snapshot_dirty: false,
            },
        );
        Ok(())
    }

    pub fn set_pending_size(
        &mut self,
        pane_id: &PaneId,
        size: TerminalSize,
    ) -> Result<(), WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.session_id.is_some()
            || !matches!(
                pane.phase,
                RuntimePanePhase::RestorePending | RuntimePanePhase::RestoreFailed
            )
        {
            return Err(WorkspaceRuntimeError::PaneNotRestorable);
        }
        pane.size = size;
        pane.view_size = size;
        Ok(())
    }

    pub fn register_tab_layout(&mut self, tab_id: TabId, layout: TerminalLayoutNode) {
        self.layouts_by_tab.insert(tab_id, layout);
    }

    pub fn tab_layout(&self, tab_id: &TabId) -> Option<&TerminalLayoutNode> {
        self.layouts_by_tab.get(tab_id)
    }

    pub fn snapshot_session_is_current(&self, pane_id: &PaneId, session_id: &SessionId) -> bool {
        self.panes.get(pane_id).is_some_and(|pane| {
            pane.phase == RuntimePanePhase::Ready && pane.session_id.as_ref() == Some(session_id)
        })
    }

    pub fn invalidate_session_snapshot(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.phase != RuntimePanePhase::Ready || pane.session_id.as_ref() != Some(session_id) {
            return Ok(false);
        }
        pane.snapshot_gate.reset_for_session_change();
        pane.current_working_directory = None;
        pane.snapshot_in_flight = None;
        pane.snapshot_dirty = true;
        Ok(true)
    }

    pub fn pane_directory_is_current(&self, pane_id: &PaneId) -> bool {
        self.panes.get(pane_id).is_some_and(|pane| {
            pane.phase == RuntimePanePhase::Ready && pane.snapshot_gate.has_accepted_snapshot()
        })
    }

    pub fn invalidate_snapshot_for_viewport_change(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if !runtime_pane_has_view_access(pane_id, pane)
            || pane.session_id.as_ref() != Some(session_id)
        {
            return Ok(false);
        }
        pane.snapshot_gate.invalidate();
        pane.snapshot_dirty = true;
        Ok(true)
    }

    pub fn snapshot_needs_refresh(&self, pane_id: &PaneId) -> bool {
        self.panes.get(pane_id).is_some_and(|pane| {
            runtime_pane_has_view_access(pane_id, pane)
                && pane.snapshot_in_flight.is_none()
                && (pane.snapshot.is_none() || pane.snapshot_dirty)
        })
    }

    pub fn remove_tab_layout(&mut self, tab_id: &TabId) {
        self.layouts_by_tab.remove(tab_id);
    }

    pub fn set_resource_owner(
        &mut self,
        pane_id: &PaneId,
        lease: Option<ExternalTargetLease>,
        transient: bool,
    ) -> Result<(), WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        pane.external_lease = lease;
        pane.transient = transient;
        Ok(())
    }

    pub fn set_status(
        &mut self,
        pane_id: &PaneId,
        status: Option<SharedString>,
    ) -> Result<(), WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        pane.status = status;
        Ok(())
    }

    pub fn retain_cleanup_session(
        &mut self,
        pane_id: &PaneId,
        session_id: SessionId,
        target: SessionTarget,
        size: TerminalSize,
        snapshot: Option<RenderSnapshot>,
        status: SharedString,
    ) -> Result<(), WorkspaceRuntimeError> {
        if self.pane_by_session.contains_key(&session_id) {
            return Err(WorkspaceRuntimeError::DuplicateSession);
        }
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.session_id.is_some() {
            return Err(WorkspaceRuntimeError::SessionMismatch);
        }
        pane.session_id = Some(session_id.clone());
        pane.retired_history_binding = None;
        pane.target = Some(target);
        pane.size = size;
        pane.view_size = size;
        pane.pending_history_view_resize = None;
        pane.snapshot = snapshot;
        pane.status = Some(status);
        pane.phase = RuntimePanePhase::CloseFailed;
        pane.snapshot_gate.invalidate();
        self.pane_by_session.insert(session_id, pane_id.clone());
        Ok(())
    }

    pub fn has_no_session_or_orphan(&self, pane_id: &PaneId) -> bool {
        self.session_for_pane(pane_id).is_none()
            && self.orphan_cleanup_for_pane(pane_id).next().is_none()
    }

    pub fn move_close_failed_pane_to_orphan_cleanup(
        &mut self,
        pane_id: &PaneId,
        status: SharedString,
    ) -> Result<SessionId, WorkspaceRuntimeError> {
        let input = {
            let pane = self
                .panes
                .get(pane_id)
                .ok_or(WorkspaceRuntimeError::PaneMissing)?;
            if pane.phase != RuntimePanePhase::CloseFailed {
                return Err(WorkspaceRuntimeError::PaneNotReady);
            }
            let session_id = pane
                .session_id
                .clone()
                .ok_or(WorkspaceRuntimeError::PaneNotReady)?;
            if self.pane_by_session.get(&session_id) != Some(pane_id)
                || self.orphan_cleanup.contains_key(&session_id)
            {
                return Err(WorkspaceRuntimeError::SessionMismatch);
            }
            OrphanCleanupInput {
                tab_id: pane.tab_id.clone(),
                pane_id: pane_id.clone(),
                session_id,
                target: pane
                    .target
                    .clone()
                    .ok_or(WorkspaceRuntimeError::SessionMismatch)?,
                size: pane.size,
                snapshot: pane.snapshot.clone(),
                status,
                external_lease: pane.external_lease.clone(),
                transient: pane.transient,
            }
        };
        let session_id = input.session_id.clone();
        self.panes.remove(pane_id);
        self.pane_by_session.remove(&session_id);
        self.retain_orphan_cleanup(input)?;
        Ok(session_id)
    }

    pub fn retain_orphan_cleanup(
        &mut self,
        input: OrphanCleanupInput,
    ) -> Result<(), WorkspaceRuntimeError> {
        let OrphanCleanupInput {
            tab_id,
            pane_id,
            session_id,
            target,
            size,
            snapshot,
            status,
            external_lease,
            transient,
        } = input;
        if self.pane_by_session.contains_key(&session_id)
            || self.orphan_cleanup.contains_key(&session_id)
        {
            return Err(WorkspaceRuntimeError::DuplicateSession);
        }
        let entry = OrphanCleanupSession {
            tab_id,
            pane_id,
            session_id: session_id.clone(),
            target,
            size,
            snapshot,
            status,
            external_lease,
            transient,
            cleanup_generation: 0,
            cleanup_in_flight: false,
        };
        self.orphan_cleanup.insert(session_id, entry);
        Ok(())
    }

    pub fn move_ready_pane_to_orphan_cleanup(
        &mut self,
        pane_id: &PaneId,
        status: SharedString,
    ) -> Result<SessionId, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.phase != RuntimePanePhase::Ready {
            return Err(WorkspaceRuntimeError::PaneNotReady);
        }
        let session_id = pane
            .session_id
            .clone()
            .ok_or(WorkspaceRuntimeError::PaneNotReady)?;
        let target = pane
            .target
            .clone()
            .ok_or(WorkspaceRuntimeError::SessionMismatch)?;
        if self.pane_by_session.get(&session_id) != Some(pane_id)
            || pane
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.session_id != session_id)
        {
            return Err(WorkspaceRuntimeError::SessionMismatch);
        }
        if self.orphan_cleanup.contains_key(&session_id) {
            return Err(WorkspaceRuntimeError::DuplicateSession);
        }
        let layout = self
            .layouts_by_tab
            .get(&pane.tab_id)
            .ok_or(WorkspaceRuntimeError::InvalidSnapshot)?;
        if !layout.contains_pane(pane_id) || layout.pane_ids().len() != 1 {
            return Err(WorkspaceRuntimeError::InvalidSnapshot);
        }

        let owner = self
            .panes
            .remove(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        self.pane_by_session.remove(&session_id);
        self.layouts_by_tab.remove(&owner.tab_id);
        self.orphan_cleanup.insert(
            session_id.clone(),
            OrphanCleanupSession {
                tab_id: owner.tab_id,
                pane_id: pane_id.clone(),
                session_id: session_id.clone(),
                target,
                size: owner.size,
                snapshot: owner.snapshot,
                status,
                external_lease: owner.external_lease,
                transient: owner.transient,
                cleanup_generation: 0,
                cleanup_in_flight: false,
            },
        );
        Ok(session_id)
    }

    pub fn begin_orphan_cleanup(
        &mut self,
        session_id: &SessionId,
        status: SharedString,
    ) -> Result<u64, WorkspaceRuntimeError> {
        let owner = self
            .orphan_cleanup
            .get_mut(session_id)
            .ok_or(WorkspaceRuntimeError::OrphanCleanupMissing)?;
        if owner.cleanup_in_flight {
            return Err(WorkspaceRuntimeError::OrphanCleanupInProgress);
        }
        let generation = owner
            .cleanup_generation
            .checked_add(1)
            .ok_or(WorkspaceRuntimeError::OrphanCleanupGenerationExhausted)?;
        owner.cleanup_generation = generation;
        owner.cleanup_in_flight = true;
        owner.status = status;
        Ok(generation)
    }

    pub fn finish_orphan_cleanup(
        &mut self,
        session_id: &SessionId,
        generation: u64,
    ) -> Option<OrphanCleanupSession> {
        let owner = self.orphan_cleanup.get(session_id)?;
        if !owner.cleanup_in_flight || owner.cleanup_generation != generation {
            return None;
        }
        self.orphan_cleanup.remove(session_id)
    }

    pub fn fail_orphan_cleanup(
        &mut self,
        session_id: &SessionId,
        generation: u64,
        status: SharedString,
    ) -> bool {
        let Some(owner) = self.orphan_cleanup.get_mut(session_id) else {
            return false;
        };
        if !owner.cleanup_in_flight || owner.cleanup_generation != generation {
            return false;
        }
        owner.cleanup_in_flight = false;
        owner.status = status;
        true
    }

    pub fn orphan_cleanup_sessions(
        &self,
    ) -> impl Iterator<Item = (&SessionId, &OrphanCleanupSession)> {
        self.orphan_cleanup.iter()
    }

    pub fn orphan_cleanup(&self, session_id: &SessionId) -> Option<&OrphanCleanupSession> {
        self.orphan_cleanup.get(session_id)
    }

    pub fn orphan_cleanup_for_tab(
        &self,
        tab_id: &TabId,
    ) -> impl Iterator<Item = (&SessionId, &OrphanCleanupSession)> {
        self.orphan_cleanup
            .iter()
            .filter(move |(_, owner)| &owner.tab_id == tab_id)
    }

    pub fn orphan_cleanup_for_pane(
        &self,
        pane_id: &PaneId,
    ) -> impl Iterator<Item = (&SessionId, &OrphanCleanupSession)> {
        self.orphan_cleanup
            .iter()
            .filter(move |(_, owner)| &owner.pane_id == pane_id)
    }

    pub fn transient_ids(
        &self,
    ) -> (
        std::collections::BTreeSet<TabId>,
        std::collections::BTreeSet<PaneId>,
    ) {
        let panes = self
            .panes
            .iter()
            .filter(|(_, pane)| pane.transient)
            .map(|(pane_id, _)| pane_id.clone())
            .collect::<std::collections::BTreeSet<_>>();
        let tabs = self
            .layouts_by_tab
            .iter()
            .filter(|(_, layout)| {
                let pane_ids = layout.pane_ids();
                !pane_ids.is_empty() && pane_ids.iter().all(|pane_id| panes.contains(pane_id))
            })
            .map(|(tab_id, _)| tab_id.clone())
            .collect();
        (tabs, panes)
    }

    pub fn install_session(
        &mut self,
        pane_id: &PaneId,
        session_id: SessionId,
        target: SessionTarget,
        size: TerminalSize,
    ) -> Result<(), WorkspaceRuntimeError> {
        if self.pane_by_session.contains_key(&session_id) {
            return Err(WorkspaceRuntimeError::DuplicateSession);
        }
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if !matches!(
            pane.phase,
            RuntimePanePhase::RestorePending | RuntimePanePhase::RestoreFailed
        ) {
            return Err(WorkspaceRuntimeError::PaneNotRestorable);
        }
        pane.session_id = Some(session_id.clone());
        pane.retired_history_binding = None;
        pane.target = Some(target);
        pane.size = size;
        pane.view_size = size;
        pane.pending_resize = None;
        pane.pending_history_view_resize = None;
        pane.snapshot = None;
        pane.current_working_directory = None;
        pane.status = None;
        pane.last_snapshot_error = false;
        pane.phase = RuntimePanePhase::Ready;
        pane.snapshot_gate.reset_for_session_change();
        pane.snapshot_in_flight = None;
        pane.snapshot_dirty = true;
        self.pane_by_session.insert(session_id, pane_id.clone());
        Ok(())
    }

    pub fn set_restore_target(
        &mut self,
        pane_id: &PaneId,
        target: SessionTarget,
    ) -> Result<(), WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if !matches!(
            pane.phase,
            RuntimePanePhase::RestorePending | RuntimePanePhase::RestoreFailed
        ) || pane.session_id.is_some()
        {
            return Err(WorkspaceRuntimeError::PaneNotRestorable);
        }
        pane.target = Some(target);
        Ok(())
    }

    pub fn accept_initial_snapshot(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
        snapshot: RenderSnapshot,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.phase != RuntimePanePhase::Ready
            || pane.session_id.as_ref() != Some(session_id)
            || snapshot.session_id != *session_id
            || snapshot.size != pane.view_size
        {
            return Ok(false);
        }
        let (token, _) = pane.snapshot_gate.begin();
        if !pane.snapshot_gate.accept(token, snapshot.revision) {
            return Ok(false);
        }
        pane.current_working_directory = snapshot.current_working_directory.clone();
        pane.snapshot = Some(snapshot);
        pane.last_snapshot_error = false;
        pane.snapshot_in_flight = None;
        pane.snapshot_dirty = false;
        Ok(true)
    }

    pub fn mark_restore_failed(&mut self, pane_id: &PaneId) -> Result<(), WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.session_id.is_some() {
            return Err(WorkspaceRuntimeError::PaneNotRestorable);
        }
        pane.phase = RuntimePanePhase::RestoreFailed;
        pane.snapshot = None;
        pane.snapshot_gate.invalidate();
        Ok(())
    }

    pub fn rearm_failed_split_for_measurement(
        &mut self,
        tab_id: &TabId,
        expected_pane: &WorkspaceSessionPane,
    ) -> Result<(), WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(&expected_pane.id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.tab_id != *tab_id
            || pane.persisted != *expected_pane
            || pane.phase != RuntimePanePhase::RestoreFailed
            || pane.session_id.is_some()
        {
            return Err(WorkspaceRuntimeError::PaneNotRestorable);
        }

        pane.phase = RuntimePanePhase::RestorePending;
        pane.status = None;
        Ok(())
    }

    pub fn resize_needs_enqueue(
        &self,
        pane_id: &PaneId,
        size: TerminalSize,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.phase != RuntimePanePhase::Ready || pane.session_id.is_none() {
            return Err(WorkspaceRuntimeError::PaneNotReady);
        }
        Ok(pane.size != size && pane.pending_resize != Some(size))
    }

    pub fn history_view_resize_needs_enqueue(
        &self,
        pane_id: &PaneId,
        size: TerminalSize,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if !runtime_pane_has_view_access(pane_id, pane) || pane.session_id.is_none() {
            return Err(WorkspaceRuntimeError::PaneNotReady);
        }
        Ok(pane.pending_history_view_resize != Some(size)
            && (pane.view_size != size || pane.pending_history_view_resize.is_some()))
    }

    pub fn mark_history_view_resize_pending(
        &mut self,
        pane_id: &PaneId,
        size: TerminalSize,
    ) -> Result<(), WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if !runtime_pane_has_view_access(pane_id, pane) || pane.session_id.is_none() {
            return Err(WorkspaceRuntimeError::PaneNotReady);
        }
        pane.pending_history_view_resize = Some(size);
        Ok(())
    }

    pub fn complete_history_view_resize(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
        size: TerminalSize,
        succeeded: bool,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if !runtime_pane_has_view_access(pane_id, pane)
            || pane.session_id.as_ref() != Some(session_id)
        {
            return Ok(false);
        }
        if succeeded && pane.view_size != size {
            pane.view_size = size;
            pane.snapshot = None;
            pane.snapshot_gate.invalidate();
            pane.snapshot_dirty = true;
        }
        if pane.pending_history_view_resize == Some(size) {
            pane.pending_history_view_resize = None;
        }
        Ok(true)
    }

    pub fn mark_resize_pending(
        &mut self,
        pane_id: &PaneId,
        size: TerminalSize,
    ) -> Result<(), WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.phase != RuntimePanePhase::Ready || pane.session_id.is_none() {
            return Err(WorkspaceRuntimeError::PaneNotReady);
        }
        pane.pending_resize = Some(size);
        Ok(())
    }

    pub fn clear_pending_transport_resize_after_exit(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.phase != RuntimePanePhase::Ready || pane.session_id.as_ref() != Some(session_id) {
            return Ok(false);
        }
        pane.pending_resize = None;
        Ok(true)
    }

    pub fn reset_pending_history_view_resize_after_queue_cancel(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
        in_flight_size: Option<TerminalSize>,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if !runtime_pane_has_view_access(pane_id, pane)
            || pane.session_id.as_ref() != Some(session_id)
        {
            return Ok(false);
        }
        pane.pending_history_view_resize = in_flight_size;
        Ok(true)
    }

    pub fn complete_resize(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
        size: TerminalSize,
        succeeded: bool,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.phase != RuntimePanePhase::Ready || pane.session_id.as_ref() != Some(session_id) {
            return Ok(false);
        }
        if succeeded {
            let view_grid_changed = pane.view_size != size;
            pane.size = size;
            pane.view_size = size;
            if view_grid_changed {
                pane.snapshot_gate.invalidate();
                pane.snapshot_dirty = true;
            }
        }
        if pane.pending_resize == Some(size) {
            pane.pending_resize = None;
        }
        Ok(true)
    }

    pub fn begin_snapshot(
        &mut self,
        pane_id: &PaneId,
    ) -> Result<
        Option<(SessionId, SnapshotRequestToken, RenderSnapshotRequest)>,
        WorkspaceRuntimeError,
    > {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if !runtime_pane_has_view_access(pane_id, pane) {
            return Err(WorkspaceRuntimeError::PaneNotReady);
        }
        let session_id = pane
            .session_id
            .clone()
            .ok_or(WorkspaceRuntimeError::PaneNotReady)?;

        if pane.snapshot_in_flight.is_some() {
            pane.snapshot_dirty = true;
            return Ok(None);
        }

        let (token, request) = pane.snapshot_gate.begin();
        pane.snapshot_dirty = false;
        pane.snapshot_in_flight = Some(InFlightSnapshot {
            session_id: session_id.clone(),
            token,
        });
        Ok(Some((session_id, token, request)))
    }

    pub fn prepare_bound_snapshot(
        &mut self,
        tab_id: &TabId,
        pane_id: &PaneId,
        binding: Option<&UiSessionBinding>,
    ) -> bool {
        let Some(pane) = self.panes.get_mut(pane_id) else {
            return false;
        };
        if &pane.tab_id != tab_id || !runtime_pane_has_view_access(pane_id, pane) {
            return false;
        }
        let Some(binding) = binding else {
            pane.snapshot_dirty = true;
            return false;
        };
        ui_binding_matches_runtime_pane(pane_id, pane, binding)
            && (pane.phase == RuntimePanePhase::Ready
                || pane.retired_history_binding.as_ref() == Some(binding))
    }

    pub fn defer_snapshot(&mut self, pane_id: &PaneId) -> Result<(), WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if !runtime_pane_has_view_access(pane_id, pane) {
            return Err(WorkspaceRuntimeError::PaneNotReady);
        }
        pane.snapshot_dirty = true;
        Ok(())
    }

    pub fn finish_snapshot_request(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
        token: SnapshotRequestToken,
        accepted: bool,
        allow_follow_up: bool,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        let matches_current = pane
            .snapshot_in_flight
            .as_ref()
            .is_some_and(|request| request.session_id == *session_id && request.token == token);
        if !matches_current {
            return Ok(false);
        }

        let had_pending_changes = pane.snapshot_dirty;
        pane.snapshot_in_flight = None;
        if !accepted {
            pane.snapshot_dirty = true;
        }
        if allow_follow_up
            && had_pending_changes
            && pane.snapshot_dirty
            && runtime_pane_has_view_access(pane_id, pane)
            && pane.session_id.as_ref() == Some(session_id)
        {
            Ok(true)
        } else {
            Ok(false)
        }
    }

    pub fn accept_snapshot(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
        token: SnapshotRequestToken,
        snapshot: RenderSnapshot,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.session_id.as_ref() != Some(session_id) || snapshot.session_id != *session_id {
            return Ok(false);
        }
        if !runtime_pane_has_view_access(pane_id, pane) || snapshot.size != pane.view_size {
            return Ok(false);
        }
        if !pane.snapshot_gate.accept(token, snapshot.revision) {
            return Ok(false);
        }
        pane.current_working_directory = snapshot.current_working_directory.clone();
        pane.snapshot = Some(snapshot);
        pane.last_snapshot_error = false;
        Ok(true)
    }

    pub fn mark_snapshot_failed(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
        token: SnapshotRequestToken,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.session_id.as_ref() != Some(session_id)
            || !runtime_pane_has_view_access(pane_id, pane)
            || !pane
                .snapshot_in_flight
                .as_ref()
                .is_some_and(|request| request.session_id == *session_id && request.token == token)
        {
            return Ok(false);
        }
        pane.last_snapshot_error = true;
        pane.snapshot_dirty = true;
        Ok(true)
    }

    pub fn begin_close(&mut self, pane_id: &PaneId) -> Result<SessionId, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if !matches!(
            pane.phase,
            RuntimePanePhase::Ready | RuntimePanePhase::CloseFailed
        ) {
            return Err(WorkspaceRuntimeError::PaneNotReady);
        }
        let session_id = pane
            .session_id
            .clone()
            .ok_or(WorkspaceRuntimeError::PaneNotReady)?;
        pane.phase = RuntimePanePhase::Closing;
        pane.pending_resize = None;
        pane.pending_history_view_resize = None;
        pane.snapshot_gate.invalidate();
        pane.snapshot_in_flight = None;
        pane.snapshot_dirty = false;
        Ok(session_id)
    }

    pub fn mark_close_failed(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.session_id.as_ref() != Some(session_id) || pane.phase != RuntimePanePhase::Closing {
            return Ok(false);
        }
        pane.phase = RuntimePanePhase::CloseFailed;
        Ok(true)
    }

    pub fn keep_close_failed_pane(&mut self, pane_id: &PaneId) -> bool {
        let Some(pane) = self.panes.get_mut(pane_id) else {
            return false;
        };
        if pane.phase != RuntimePanePhase::CloseFailed || pane.session_id.is_none() {
            return false;
        }
        pane.phase = RuntimePanePhase::Ready;
        pane.status = None;
        true
    }

    /// Records the exact UI binding only on natural retirement, so close failure cannot invent history access.
    pub fn retire_history_binding(&mut self, pane_id: &PaneId, binding: UiSessionBinding) -> bool {
        let Some(pane) = self.panes.get_mut(pane_id) else {
            return false;
        };
        if pane.phase != RuntimePanePhase::Ready
            || !ui_binding_matches_runtime_pane(pane_id, pane, &binding)
        {
            return false;
        }
        pane.retired_history_binding = Some(binding);
        true
    }

    /// Checks the frozen view identity without treating CloseFailed as input or transport ownership.
    pub fn retired_history_binding_matches(
        &self,
        pane_id: &PaneId,
        binding: &UiSessionBinding,
    ) -> bool {
        self.panes
            .get(pane_id)
            .is_some_and(|pane| retired_history_binding_matches(pane_id, pane, binding))
    }

    /// CloseFailed gains view access only when its retained ticket exactly matches this binding.
    pub fn close_failed_history_binding_matches(
        &self,
        pane_id: &PaneId,
        binding: &UiSessionBinding,
    ) -> bool {
        self.panes.get(pane_id).is_some_and(|pane| {
            pane.phase == RuntimePanePhase::CloseFailed
                && retired_history_binding_matches(pane_id, pane, binding)
        })
    }

    pub fn remove_closed_session(
        &mut self,
        pane_id: &PaneId,
        session_id: &SessionId,
    ) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get_mut(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.session_id.as_ref() != Some(session_id) || pane.phase != RuntimePanePhase::Closing {
            return Ok(false);
        }
        self.pane_by_session.remove(session_id);
        self.panes.remove(pane_id);
        Ok(true)
    }

    pub fn remove_empty_pane(&mut self, pane_id: &PaneId) -> Result<bool, WorkspaceRuntimeError> {
        let pane = self
            .panes
            .get(pane_id)
            .ok_or(WorkspaceRuntimeError::PaneMissing)?;
        if pane.session_id.is_some() || pane.phase == RuntimePanePhase::Closing {
            return Err(WorkspaceRuntimeError::PaneNotReady);
        }
        self.panes.remove(pane_id);
        Ok(true)
    }

    pub fn panes(&self) -> impl Iterator<Item = (&PaneId, &RuntimeTerminalPane)> {
        self.panes.iter()
    }

    pub fn pane(&self, pane_id: &PaneId) -> Option<&RuntimeTerminalPane> {
        self.panes.get(pane_id)
    }

    pub fn pane_for_session(&self, session_id: &SessionId) -> Option<&PaneId> {
        self.pane_by_session.get(session_id)
    }

    pub fn session_for_pane(&self, pane_id: &PaneId) -> Option<&SessionId> {
        self.panes.get(pane_id)?.session_id.as_ref()
    }
}

/// Verifies the frozen binding's pane, tab, and session identity before it is stored or reused.
fn ui_binding_matches_runtime_pane(
    pane_id: &PaneId,
    pane: &RuntimeTerminalPane,
    binding: &UiSessionBinding,
) -> bool {
    pane.session_id.as_ref() == Some(&binding.session_id)
        && binding.owner
            == (SessionOwner::Ui {
                tab_id: pane.tab_id.clone(),
                pane_id: pane_id.clone(),
            })
}

/// Checks that a pane still owns its naturally retired exact history binding.
fn retired_history_binding_matches(
    pane_id: &PaneId,
    pane: &RuntimeTerminalPane,
    binding: &UiSessionBinding,
) -> bool {
    pane.retired_history_binding.as_ref() == Some(binding)
        && ui_binding_matches_runtime_pane(pane_id, pane, binding)
}

/// Read-only pane history remains available after close failure only with the exact naturally retired ticket.
fn runtime_pane_has_view_access(pane_id: &PaneId, pane: &RuntimeTerminalPane) -> bool {
    pane.phase == RuntimePanePhase::Ready
        || (pane.phase == RuntimePanePhase::CloseFailed
            && pane
                .retired_history_binding
                .as_ref()
                .is_some_and(|binding| ui_binding_matches_runtime_pane(pane_id, pane, binding)))
}

impl Default for WorkspaceRuntime {
    fn default() -> Self {
        Self {
            panes: HashMap::new(),
            pane_by_session: HashMap::new(),
            layouts_by_tab: HashMap::new(),
            orphan_cleanup: HashMap::new(),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_workspace_runtime.rs"]
mod tests;
