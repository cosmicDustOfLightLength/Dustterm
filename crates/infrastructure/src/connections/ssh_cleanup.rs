//! Cleans up SSH resources; it can be repeated safely.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use dustterm_application::{AppError, AppResult};
use russh::client::Handle;
use tokio::{
    sync::{Mutex, Notify, OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use super::{HostEndpoint, RusshHandler, RusshPeerSession, make_peer_session, russh_error};

const CLEANUP_GRACE: Duration = Duration::from_millis(500);
const MAX_ROUTE_OWNERS: usize = 256;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RusshConnectionCleanupStatus {
    pub accepting_connections: bool,
    pub active_peer_owners: usize,
    pub reserved_route_owners: usize,
    pub route_generation: u64,
    pub pending_sessions: usize,
    pub pending_handshakes: usize,
}

pub(super) type ConnectTask = JoinHandle<Result<Handle<RusshHandler>, russh::Error>>;

struct PendingState {
    sessions: Vec<Arc<RusshPeerSession>>,
    session_ids: HashSet<usize>,
    session_reservations: HashMap<usize, Arc<RusshCleanupReservation>>,
    handshakes: HashMap<usize, Arc<PendingHandshakeCleanup>>,
}

pub(super) struct RusshCleanupReservation {
    state: StdMutex<ReservationState>,
}

struct ReservationState {
    route_active: bool,
    pending_cleanups: usize,
    permit: Option<OwnedSemaphorePermit>,
}

impl RusshCleanupReservation {
    fn add_pending_cleanup(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.pending_cleanups += 1;
    }

    fn complete_pending_cleanup(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.pending_cleanups = state.pending_cleanups.saturating_sub(1);
        Self::release_if_idle(&mut state);
    }

    pub(super) fn finish_route(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.route_active = false;
        Self::release_if_idle(&mut state);
    }

    fn release_if_idle(state: &mut ReservationState) {
        if !state.route_active && state.pending_cleanups == 0 {
            drop(state.permit.take());
        }
    }
}

pub(super) struct PendingRusshCleanup {
    state: StdMutex<PendingState>,
    admission: Arc<Semaphore>,
    active_peer_owners: AtomicUsize,
    route_generation: AtomicU64,
    owner_released: Notify,
}

impl PendingRusshCleanup {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: StdMutex::new(PendingState {
                sessions: Vec::new(),
                session_ids: HashSet::new(),
                session_reservations: HashMap::new(),
                handshakes: HashMap::new(),
            }),
            admission: Arc::new(Semaphore::new(MAX_ROUTE_OWNERS)),
            active_peer_owners: AtomicUsize::new(0),
            route_generation: AtomicU64::new(0),
            owner_released: Notify::new(),
        })
    }

    pub(super) fn status(&self, accepting_connections: bool) -> RusshConnectionCleanupStatus {
        self.prune_completed();
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        RusshConnectionCleanupStatus {
            accepting_connections,
            active_peer_owners: self.active_peer_owners.load(Ordering::Acquire),
            reserved_route_owners: MAX_ROUTE_OWNERS - self.admission.available_permits(),
            route_generation: self.route_generation.load(Ordering::Acquire),
            pending_sessions: state.sessions.len(),
            pending_handshakes: state.handshakes.len(),
        }
    }

    pub(super) fn reserve(self: &Arc<Self>) -> AppResult<Arc<RusshCleanupReservation>> {
        self.prune_completed();
        let permit = Arc::clone(&self.admission)
            .try_acquire_owned()
            .map_err(|_| AppError::conflict("SSH cleanup owner capacity is exhausted"))?;
        self.route_generation.fetch_add(1, Ordering::AcqRel);
        Ok(Arc::new(RusshCleanupReservation {
            state: StdMutex::new(ReservationState {
                route_active: true,
                pending_cleanups: 0,
                permit: Some(permit),
            }),
        }))
    }

    fn prune_completed(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let completed_session_ids: Vec<_> = state
            .sessions
            .iter()
            .filter(|session| session.disconnected.load(Ordering::Acquire))
            .map(|session| Arc::as_ptr(session) as usize)
            .collect();
        state
            .sessions
            .retain(|session| !session.disconnected.load(Ordering::Acquire));
        for id in completed_session_ids {
            state.session_ids.remove(&id);
            if let Some(reservation) = state.session_reservations.remove(&id) {
                reservation.complete_pending_cleanup();
            }
        }
        let completed_handshake_ids: Vec<_> = state
            .handshakes
            .iter()
            .filter(|(_, handshake)| handshake.is_complete())
            .map(|(id, _)| *id)
            .collect();
        for id in completed_handshake_ids {
            if let Some(handshake) = state.handshakes.remove(&id) {
                handshake._reservation.complete_pending_cleanup();
            }
        }
    }

    fn owner_created(&self) {
        self.active_peer_owners.fetch_add(1, Ordering::AcqRel);
    }

    fn owner_released(&self) {
        self.active_peer_owners.fetch_sub(1, Ordering::AcqRel);
        self.owner_released.notify_waiters();
    }

    pub(super) fn retain_sessions(
        &self,
        sessions: &[Arc<RusshPeerSession>],
        reservation: &Arc<RusshCleanupReservation>,
    ) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        for session in sessions {
            if session.disconnected.load(Ordering::Acquire) {
                continue;
            }
            session.transport_cancel.cancel();
            let id = Arc::as_ptr(session) as usize;
            if state.session_ids.insert(id) {
                reservation.add_pending_cleanup();
                state.sessions.push(Arc::clone(session));
            }
            state
                .session_reservations
                .entry(id)
                .or_insert_with(|| Arc::clone(reservation));
        }
    }

    fn retain_handshake(&self, handshake: Arc<PendingHandshakeCleanup>) {
        handshake.cancel();
        if handshake.is_complete() {
            return;
        }
        let id = Arc::as_ptr(&handshake) as usize;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let std::collections::hash_map::Entry::Vacant(entry) = state.handshakes.entry(id) {
            handshake._reservation.add_pending_cleanup();
            entry.insert(handshake);
        }
    }

    pub(super) fn has_pending(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        !state.sessions.is_empty() || !state.handshakes.is_empty()
    }

    pub(super) async fn reap_finished_now(&self) {
        self.prune_completed();
        let handshakes = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.handshakes.values().cloned().collect::<Vec<_>>()
        };
        let mut finished_late_sessions = Vec::new();
        for handshake in handshakes {
            if let Some(session) = handshake.try_reap_finished_now().await {
                finished_late_sessions.push((handshake, session));
            }
        }
        if !finished_late_sessions.is_empty() {
            let mut joins = tokio::task::JoinSet::new();
            let quick_deadline = tokio::time::Instant::now() + CLEANUP_GRACE;
            for (handshake, session) in finished_late_sessions {
                joins.spawn(async move {
                    let _ = super::disconnect_one_session_until(
                        &session,
                        "Dustterm SSH late cancelled handshake cleanup",
                        quick_deadline,
                        quick_deadline,
                    )
                    .await;
                    if session.disconnected.load(Ordering::Acquire) {
                        handshake.complete.store(true, Ordering::Release);
                    }
                });
            }
            while joins.join_next().await.is_some() {}
        }
        self.prune_completed();
    }

    pub(super) async fn reap_pending_until(&self, deadline: tokio::time::Instant) {
        self.reap_finished_now().await;
        let (sessions, handshakes) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            (
                state.sessions.clone(),
                state.handshakes.values().cloned().collect::<Vec<_>>(),
            )
        };
        let mut joins = tokio::task::JoinSet::new();
        for session in sessions {
            if session.disconnected.load(Ordering::Acquire) {
                continue;
            }
            joins.spawn(async move {
                let graceful_deadline = deadline.checked_sub(CLEANUP_GRACE).unwrap_or(deadline);
                let _ = super::disconnect_one_session_until(
                    &session,
                    "Dustterm SSH runtime cleanup",
                    graceful_deadline,
                    deadline,
                )
                .await;
            });
        }
        for handshake in handshakes {
            if handshake.is_complete() {
                continue;
            }
            joins.spawn(async move {
                let _ = handshake.close_until(deadline).await;
            });
        }
        while joins.join_next().await.is_some() {}
        self.prune_completed();
    }

    pub(super) async fn drain_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        while self.active_peer_owners.load(Ordering::Acquire) != 0 {
            let released = self.owner_released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            if self.active_peer_owners.load(Ordering::Acquire) == 0 {
                break;
            }
            tokio::time::timeout_at(deadline, released)
                .await
                .map_err(|_| AppError::timeout("SSH lease owners did not quiesce"))?;
        }

        let mut first_error = None;
        let sessions = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .sessions
            .clone();
        for session in sessions.iter().rev() {
            if session.disconnected.load(Ordering::Acquire) {
                continue;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(
                    first_error.unwrap_or_else(|| AppError::timeout("SSH cleanup deadline"))
                );
            }
            let graceful_deadline = deadline.checked_sub(CLEANUP_GRACE).unwrap_or(deadline);
            if let Err(error) = super::disconnect_one_session_until(
                session,
                "Dustterm SSH service shutdown",
                graceful_deadline,
                deadline,
            )
            .await
            {
                first_error.get_or_insert(error);
            }
        }

        let handshakes: Vec<_> = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .handshakes
            .values()
            .cloned()
            .collect();
        for handshake in handshakes {
            if handshake.is_complete() {
                continue;
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(
                    first_error.unwrap_or_else(|| AppError::timeout("SSH cleanup deadline"))
                );
            }
            if let Err(error) = handshake.close_until(deadline).await {
                first_error.get_or_insert(error);
            }
        }

        self.prune_completed();
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if !state.sessions.is_empty() || !state.handshakes.is_empty() {
            return Err(
                first_error.unwrap_or_else(|| AppError::timeout("SSH cleanup remains pending"))
            );
        }
        Ok(())
    }
}

impl Drop for PendingRusshCleanup {
    fn drop(&mut self) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(|poison| poison.into_inner());
        for session in &state.sessions {
            session.transport_cancel.cancel();
        }
        for handshake in state.handshakes.values() {
            handshake.cancel();
        }
    }
}

pub(super) struct RusshPeerLifetimeOwner {
    cleanup: Arc<PendingRusshCleanup>,
    reservation: Arc<RusshCleanupReservation>,
    sessions: Vec<Arc<RusshPeerSession>>,
    closed: Arc<AtomicBool>,
    released: AtomicBool,
}

impl RusshPeerLifetimeOwner {
    pub(super) fn new(
        cleanup: Arc<PendingRusshCleanup>,
        reservation: Arc<RusshCleanupReservation>,
        sessions: Vec<Arc<RusshPeerSession>>,
        closed: Arc<AtomicBool>,
    ) -> Arc<Self> {
        cleanup.owner_created();
        Arc::new(Self {
            cleanup,
            reservation,
            sessions,
            closed,
            released: AtomicBool::new(false),
        })
    }

    pub(super) fn mark_closed(&self) {
        if self
            .sessions
            .iter()
            .all(|session| session.disconnected.load(Ordering::Acquire))
        {
            self.closed.store(true, Ordering::Release);
            self.reservation.finish_route();
            self.release_once();
        }
    }

    fn release_once(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            self.cleanup.owner_released();
        }
    }
}

impl Drop for RusshPeerLifetimeOwner {
    fn drop(&mut self) {
        if !self
            .sessions
            .iter()
            .all(|session| session.disconnected.load(Ordering::Acquire))
        {
            self.cleanup
                .retain_sessions(&self.sessions, &self.reservation);
        } else {
            self.closed.store(true, Ordering::Release);
        }
        self.reservation.finish_route();
        self.release_once();
    }
}

pub(super) struct SessionSetGuard {
    cleanup: Arc<PendingRusshCleanup>,
    reservation: Arc<RusshCleanupReservation>,
    sessions: Vec<Arc<RusshPeerSession>>,
    armed: bool,
}

impl SessionSetGuard {
    pub(super) fn new(
        cleanup: Arc<PendingRusshCleanup>,
        reservation: Arc<RusshCleanupReservation>,
    ) -> Self {
        Self {
            cleanup,
            reservation,
            sessions: Vec::new(),
            armed: true,
        }
    }

    pub(super) fn push(&mut self, session: Arc<RusshPeerSession>) {
        self.sessions.push(session);
    }

    pub(super) fn sessions(&self) -> &[Arc<RusshPeerSession>] {
        &self.sessions
    }

    pub(super) fn into_sessions(mut self) -> Vec<Arc<RusshPeerSession>> {
        self.armed = false;
        std::mem::take(&mut self.sessions)
    }
}

impl Drop for SessionSetGuard {
    fn drop(&mut self) {
        if self.armed {
            self.cleanup
                .retain_sessions(&self.sessions, &self.reservation);
            self.reservation.finish_route();
        }
    }
}

pub(super) struct PendingHandshakeCleanup {
    _reservation: Arc<RusshCleanupReservation>,
    endpoint: HostEndpoint,
    decision_error: Arc<StdMutex<Option<AppError>>>,
    transport_cancel: CancellationToken,
    state: Mutex<HandshakeState>,
    complete: AtomicBool,
}

enum HandshakeState {
    Running(ConnectTask),
    Connected(Arc<RusshPeerSession>),
    Complete,
}

impl PendingHandshakeCleanup {
    pub(super) fn new(
        reservation: Arc<RusshCleanupReservation>,
        endpoint: HostEndpoint,
        decision_error: Arc<StdMutex<Option<AppError>>>,
        transport_cancel: CancellationToken,
        task: ConnectTask,
    ) -> Arc<Self> {
        Arc::new(Self {
            _reservation: reservation,
            endpoint,
            decision_error,
            transport_cancel,
            state: Mutex::new(HandshakeState::Running(task)),
            complete: AtomicBool::new(false),
        })
    }

    pub(super) async fn session_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> AppResult<Option<Arc<RusshPeerSession>>> {
        let mut state = tokio::time::timeout_at(deadline, self.state.lock())
            .await
            .map_err(|_| AppError::timeout("SSH handshake cleanup state lock"))?;
        match &mut *state {
            HandshakeState::Connected(session) => return Ok(Some(Arc::clone(session))),
            HandshakeState::Complete => return Ok(None),
            HandshakeState::Running(_) => {}
        }
        let joined = {
            let HandshakeState::Running(task) = &mut *state else {
                unreachable!("handshake state changed while mutex was held")
            };
            match tokio::time::timeout_at(deadline, &mut *task).await {
                Ok(joined) => joined,
                Err(_) => return Err(AppError::timeout("SSH handshake task")),
            }
        };
        match joined {
            Ok(Ok(handle)) => {
                let session =
                    make_peer_session(handle, &self.endpoint, self.transport_cancel.clone());
                *state = HandshakeState::Connected(Arc::clone(&session));
                Ok(Some(session))
            }
            Ok(Err(error)) => {
                *state = HandshakeState::Complete;
                self.complete.store(true, Ordering::Release);
                Err(self.map_connect_error(error))
            }
            Err(error) => {
                *state = HandshakeState::Complete;
                self.complete.store(true, Ordering::Release);
                Err(AppError::infrastructure_with_source(
                    "SSH handshake task could not be joined",
                    error,
                ))
            }
        }
    }

    pub(super) fn cancel(&self) {
        self.transport_cancel.cancel();
    }

    pub(super) fn is_complete(&self) -> bool {
        self.complete.load(Ordering::Acquire)
    }

    async fn try_reap_finished_now(&self) -> Option<Arc<RusshPeerSession>> {
        if self.is_complete() {
            return None;
        }
        let Ok(mut state) = self.state.try_lock() else {
            return None;
        };
        match &mut *state {
            HandshakeState::Complete => {
                self.complete.store(true, Ordering::Release);
                None
            }
            HandshakeState::Connected(session) => {
                if session.disconnected.load(Ordering::Acquire) {
                    *state = HandshakeState::Complete;
                    self.complete.store(true, Ordering::Release);
                    None
                } else {
                    Some(Arc::clone(session))
                }
            }
            HandshakeState::Running(task) => {
                if !task.is_finished() {
                    return None;
                }
                match task.await {
                    Ok(Ok(handle)) => {
                        let session = make_peer_session(
                            handle,
                            &self.endpoint,
                            self.transport_cancel.clone(),
                        );
                        *state = HandshakeState::Connected(Arc::clone(&session));
                        Some(session)
                    }
                    Ok(Err(_)) | Err(_) => {
                        *state = HandshakeState::Complete;
                        self.complete.store(true, Ordering::Release);
                        None
                    }
                }
            }
        }
    }

    pub(super) async fn close_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        let session = match self.session_until(deadline).await {
            Ok(session) => session,
            Err(error) => {
                if self.is_complete() {
                    if self.transport_cancel.is_cancelled() {
                        tracing::debug!(
                            code = error.public_code().as_str(),
                            "cancelled SSH handshake task finished after join; no session remains"
                        );
                    } else {
                        tracing::warn!(
                            code = error.public_code().as_str(),
                            "SSH handshake task ended with an error after join; no session remains"
                        );
                    }
                    return Ok(());
                }
                return Err(error);
            }
        };
        let Some(session) = session else {
            return Ok(());
        };
        if session.disconnected.load(Ordering::Acquire) {
            self.complete.store(true, Ordering::Release);
            return Ok(());
        }
        let graceful_deadline = deadline.checked_sub(CLEANUP_GRACE).unwrap_or(deadline);
        let result = super::disconnect_one_session_until(
            &session,
            "Dustterm abandoned SSH handshake",
            graceful_deadline,
            deadline,
        )
        .await;
        if session.disconnected.load(Ordering::Acquire) {
            self.complete.store(true, Ordering::Release);
        }
        result
    }

    fn map_connect_error(&self, error: russh::Error) -> AppError {
        if let Some(error) = self
            .decision_error
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            return error;
        }
        match &error {
            russh::Error::NoCommonAlgo { .. } => {
                russh_error("The server knows only unsafe SSH methods and has to be updated", error)
            }
            _ => russh_error("SSH key exchange failed", error),
        }
    }
}

pub(super) struct HandshakeRegistrationGuard {
    cleanup: Arc<PendingRusshCleanup>,
    handshake: Arc<PendingHandshakeCleanup>,
    armed: bool,
}

impl HandshakeRegistrationGuard {
    pub(super) fn new(
        cleanup: Arc<PendingRusshCleanup>,
        handshake: Arc<PendingHandshakeCleanup>,
    ) -> Self {
        Self {
            cleanup,
            handshake,
            armed: true,
        }
    }

    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }

    pub(super) fn retain(&mut self) {
        if self.armed {
            self.cleanup.retain_handshake(Arc::clone(&self.handshake));
            self.armed = false;
        }
    }
}

impl Drop for HandshakeRegistrationGuard {
    fn drop(&mut self) {
        if self.armed {
            self.cleanup.retain_handshake(Arc::clone(&self.handshake));
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/ssh_cleanup.rs"]
mod tests;
