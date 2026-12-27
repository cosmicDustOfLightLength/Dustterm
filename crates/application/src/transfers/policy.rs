//! SFTP limits at the time of queueing and the shared gate; a change affects new tasks only.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use dustterm_domain::identity::HostId;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::{AppError, AppResult, preferences::SftpPerformanceSettings};

const MIN_GLOBAL_TRANSFERS: usize = 1;
const MAX_GLOBAL_TRANSFERS: usize = 16;
const MIN_HOST_TRANSFERS: usize = 1;
const MAX_HOST_TRANSFERS: usize = 8;
const MIN_PIPELINE_DEPTH: usize = 1;
const MAX_PIPELINE_DEPTH: usize = 256;
const MIN_PACKET_BYTES: u32 = 32 * 1024;
const MAX_PACKET_BYTES: u32 = 256 * 1024;
const MIN_IDLE_TIMEOUT_SECONDS: u16 = 30;
const MAX_IDLE_TIMEOUT_SECONDS: u16 = 3_600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SftpTransferPolicySnapshot {
    global_transfers: usize,
    host_transfers: usize,
    pipeline_depth: usize,
    packet_bytes: u32,
    idle_timeout_seconds: u16,
}

impl SftpTransferPolicySnapshot {
    pub fn from_settings(settings: SftpPerformanceSettings) -> AppResult<Self> {
        if !(MIN_GLOBAL_TRANSFERS..=MAX_GLOBAL_TRANSFERS).contains(&settings.global_transfers)
            || !(MIN_HOST_TRANSFERS..=MAX_HOST_TRANSFERS).contains(&settings.host_transfers)
            || settings.host_transfers > settings.global_transfers
            || !(MIN_PIPELINE_DEPTH..=MAX_PIPELINE_DEPTH).contains(&settings.pipeline_depth)
            || !(MIN_PACKET_BYTES..=MAX_PACKET_BYTES).contains(&settings.packet_bytes)
            || !(MIN_IDLE_TIMEOUT_SECONDS..=MAX_IDLE_TIMEOUT_SECONDS)
                .contains(&settings.idle_timeout_seconds)
        {
            return Err(AppError::invalid("The SFTP transfer policy is outside the supported range"));
        }

        Ok(Self {
            global_transfers: settings.global_transfers,
            host_transfers: settings.host_transfers,
            pipeline_depth: settings.pipeline_depth,
            packet_bytes: settings.packet_bytes,
            idle_timeout_seconds: settings.idle_timeout_seconds,
        })
    }

    pub const fn global_transfers(self) -> usize {
        self.global_transfers
    }

    pub const fn host_transfers(self) -> usize {
        self.host_transfers
    }

    pub const fn pipeline_depth(self) -> usize {
        self.pipeline_depth
    }

    pub const fn packet_bytes(self) -> u32 {
        self.packet_bytes
    }

    pub const fn idle_timeout(self) -> Duration {
        Duration::from_secs(self.idle_timeout_seconds as u64)
    }

    pub const fn pipeline_window_bytes(self) -> u64 {
        self.pipeline_depth as u64 * self.packet_bytes as u64
    }
}

#[derive(Clone)]
pub struct SftpTransferPolicyStore {
    inner: Arc<PolicyStoreInner>,
}

struct PolicyStoreInner {
    state: Mutex<PolicyStoreState>,
    changed: Notify,
}

struct PolicyStoreState {
    snapshot: SftpTransferPolicySnapshot,
    active_transfers: usize,
    active_by_host: HashMap<HostId, usize>,
    closed: bool,
}

pub struct SftpTransferPermit {
    inner: Arc<PolicyStoreInner>,
    hosts: Vec<HostId>,
}

impl SftpTransferPolicyStore {
    pub fn new(settings: SftpPerformanceSettings) -> AppResult<Self> {
        let snapshot = SftpTransferPolicySnapshot::from_settings(settings)?;
        Ok(Self {
            inner: Arc::new(PolicyStoreInner {
                state: Mutex::new(PolicyStoreState {
                    snapshot,
                    active_transfers: 0,
                    active_by_host: HashMap::new(),
                    closed: false,
                }),
                changed: Notify::new(),
            }),
        })
    }

    pub fn snapshot(&self) -> SftpTransferPolicySnapshot {
        lock_state(&self.inner).snapshot
    }

    pub fn update(
        &self,
        settings: SftpPerformanceSettings,
    ) -> AppResult<SftpTransferPolicySnapshot> {
        let snapshot = SftpTransferPolicySnapshot::from_settings(settings)?;
        {
            let mut state = lock_state(&self.inner);
            if state.closed {
                return Err(AppError::cancelled("The SFTP transfer policy service is closed"));
            }
            state.snapshot = snapshot;
        }
        self.inner.changed.notify_waiters();
        Ok(snapshot)
    }

    pub async fn acquire(
        &self,
        hosts: impl IntoIterator<Item = HostId>,
        cancellation: &CancellationToken,
    ) -> AppResult<SftpTransferPermit> {
        self.acquire_with_host_limits(hosts.into_iter().map(|host| (host, None)), cancellation)
            .await
    }

    pub async fn acquire_with_host_limits(
        &self,
        hosts: impl IntoIterator<Item = (HostId, Option<usize>)>,
        cancellation: &CancellationToken,
    ) -> AppResult<SftpTransferPermit> {
        self.acquire_with_host_limits_inner(hosts, None, cancellation)
            .await
    }

    pub(crate) async fn acquire_with_host_limits_at_snapshot(
        &self,
        hosts: impl IntoIterator<Item = (HostId, Option<usize>)>,
        snapshot: SftpTransferPolicySnapshot,
        cancellation: &CancellationToken,
    ) -> AppResult<SftpTransferPermit> {
        self.acquire_with_host_limits_inner(hosts, Some(snapshot), cancellation)
            .await
    }

    async fn acquire_with_host_limits_inner(
        &self,
        hosts: impl IntoIterator<Item = (HostId, Option<usize>)>,
        admission_snapshot: Option<SftpTransferPolicySnapshot>,
        cancellation: &CancellationToken,
    ) -> AppResult<SftpTransferPermit> {
        let mut limits = std::collections::BTreeMap::new();
        for (host, limit) in hosts {
            if limit.is_some_and(|value| !(1..=8).contains(&value)) {
                return Err(AppError::invalid("The host's SFTP concurrency override must be between 1 and 8"));
            }
            limits
                .entry(host)
                .and_modify(|existing: &mut Option<usize>| {
                    *existing = match (*existing, limit) {
                        (Some(left), Some(right)) => Some(left.min(right)),
                        (Some(value), None) | (None, Some(value)) => Some(value),
                        (None, None) => None,
                    };
                })
                .or_insert(limit);
        }

        loop {
            let notified = self.inner.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            {
                let mut state = lock_state(&self.inner);
                if cancellation.is_cancelled() {
                    return Err(AppError::cancelled("Cancelled while waiting for the SFTP transfer budget"));
                }
                if state.closed {
                    return Err(AppError::cancelled("The SFTP transfer policy service is closed"));
                }
                let snapshot = admission_snapshot.unwrap_or(state.snapshot);
                if state.active_transfers < snapshot.global_transfers
                    && limits.iter().all(|(host, limit)| {
                        state.active_by_host.get(host).copied().unwrap_or_default()
                            < limit
                                .unwrap_or(snapshot.host_transfers)
                                .min(snapshot.global_transfers)
                    })
                {
                    state.active_transfers += 1;
                    for host in limits.keys() {
                        *state.active_by_host.entry(host.clone()).or_default() += 1;
                    }
                    return Ok(SftpTransferPermit {
                        inner: self.inner.clone(),
                        hosts: limits.into_keys().collect(),
                    });
                }
            }

            tokio::select! {
                biased;
                _ = cancellation.cancelled() => {
                    return Err(AppError::cancelled("Cancelled while waiting for the SFTP transfer budget"));
                }
                _ = notified => {}
            }
        }
    }

    pub fn close(&self) {
        lock_state(&self.inner).closed = true;
        self.inner.changed.notify_waiters();
    }
}

impl SftpTransferPermit {
    pub fn hosts(&self) -> &[HostId] {
        &self.hosts
    }
}

impl Drop for SftpTransferPermit {
    fn drop(&mut self) {
        let mut state = lock_state(&self.inner);
        state.active_transfers = state.active_transfers.saturating_sub(1);
        for host in &self.hosts {
            let remove_host = if let Some(active) = state.active_by_host.get_mut(host) {
                *active = active.saturating_sub(1);
                *active == 0
            } else {
                false
            };
            if remove_host {
                state.active_by_host.remove(host);
            }
        }
        drop(state);
        self.inner.changed.notify_waiters();
    }
}

fn lock_state(inner: &PolicyStoreInner) -> MutexGuard<'_, PolicyStoreState> {
    match inner.state.lock() {
        Ok(state) => state,
        Err(poisoned) => {
            let mut state = PoisonError::into_inner(poisoned);
            state.closed = true;
            inner.changed.notify_waiters();
            state
        }
    }
}
