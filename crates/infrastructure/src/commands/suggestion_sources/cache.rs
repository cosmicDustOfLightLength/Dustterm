//! Short-lived cache of remote suggestions.

use std::{
    collections::HashMap,
    hash::Hash,
    sync::{Arc, Mutex as StdMutex, Weak},
    time::{Duration, Instant},
};

use tokio::sync::{Mutex, OwnedMutexGuard};

struct CacheEntry<V> {
    expires_at: Instant,
    last_access: Instant,
    value: Arc<V>,
}

pub(super) struct BoundedAsyncCache<K, V> {
    capacity: usize,
    ttl: Duration,
    entries: Mutex<HashMap<K, CacheEntry<V>>>,
    failures: Mutex<HashMap<K, Instant>>,
    gates: StdMutex<HashMap<K, Weak<Mutex<()>>>>,
    overflow_gate: Arc<Mutex<()>>,
}

impl<K, V> BoundedAsyncCache<K, V>
where
    K: Clone + Eq + Hash,
{
    pub(super) fn new(capacity: usize, ttl: Duration) -> Self {
        Self {
            capacity: capacity.max(1),
            ttl,
            entries: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
            gates: StdMutex::new(HashMap::new()),
            overflow_gate: Arc::new(Mutex::new(())),
        }
    }

    pub(super) async fn get(&self, key: &K) -> Option<Arc<V>> {
        let now = Instant::now();
        let mut entries = self.entries.lock().await;
        entries.retain(|_, entry| entry.expires_at > now);
        entries.get_mut(key).map(|entry| {
            entry.last_access = now;
            Arc::clone(&entry.value)
        })
    }

    pub(super) fn gate(&self, key: &K) -> Arc<Mutex<()>> {
        let mut gates = lock_recover(&self.gates);
        gates.retain(|_, gate| gate.strong_count() > 0);
        if let Some(gate) = gates.get(key).and_then(Weak::upgrade) {
            return gate;
        }
        if gates.len() >= self.capacity {
            return Arc::clone(&self.overflow_gate);
        }
        let gate = Arc::new(Mutex::new(()));
        gates.insert(key.clone(), Arc::downgrade(&gate));
        gate
    }

    pub(super) async fn insert(&self, key: K, value: V) {
        let now = Instant::now();
        let mut entries = self.entries.lock().await;
        entries.retain(|_, entry| entry.expires_at > now);
        entries.insert(
            key.clone(),
            CacheEntry {
                expires_at: now + self.ttl,
                last_access: now,
                value: Arc::new(value),
            },
        );
        while entries.len() > self.capacity {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_access)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            } else {
                break;
            }
        }
        drop(entries);
        self.failures.lock().await.remove(&key);
    }

    pub(super) async fn mark_failure(&self, key: K, backoff: Duration) {
        let now = Instant::now();
        let mut failures = self.failures.lock().await;
        failures.retain(|_, expires_at| *expires_at > now);
        failures.insert(key, now + backoff);
        while failures.len() > self.capacity {
            let oldest = failures
                .iter()
                .min_by_key(|(_, expires_at)| **expires_at)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                failures.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub(super) async fn is_backing_off(&self, key: &K) -> bool {
        let now = Instant::now();
        let mut failures = self.failures.lock().await;
        failures.retain(|_, expires_at| *expires_at > now);
        failures.contains_key(key)
    }
}

struct HostFailureEntry {
    consecutive_failures: u32,
    blocked_until: Instant,
    retain_until: Instant,
}

pub(super) struct HostFailureBackoff {
    capacity: usize,
    initial_backoff: Duration,
    max_backoff: Duration,
    auth_backoff: Duration,
    entries: Mutex<HashMap<String, HostFailureEntry>>,
}

impl HostFailureBackoff {
    pub(super) fn new(
        capacity: usize,
        initial_backoff: Duration,
        max_backoff: Duration,
        auth_backoff: Duration,
    ) -> Self {
        Self {
            capacity: capacity.max(1),
            initial_backoff,
            max_backoff,
            auth_backoff,
            entries: Mutex::new(HashMap::new()),
        }
    }

    pub(super) async fn is_backing_off(&self, host_id: &str) -> bool {
        let now = Instant::now();
        let mut entries = self.entries.lock().await;
        entries.retain(|_, entry| entry.retain_until > now);
        entries
            .get(host_id)
            .is_some_and(|entry| entry.blocked_until > now)
    }

    pub(super) async fn mark_failure(&self, host_id: &str, authentication_failed: bool) {
        let now = Instant::now();
        let mut entries = self.entries.lock().await;
        entries.retain(|_, entry| entry.retain_until > now);
        let next_failures = entries
            .get(host_id)
            .map_or(1, |entry| entry.consecutive_failures.saturating_add(1));
        let delay = if authentication_failed {
            self.auth_backoff
        } else {
            let shift = next_failures.saturating_sub(1).min(4);
            self.initial_backoff
                .saturating_mul(1_u32 << shift)
                .min(self.max_backoff)
        };
        let retention_grace = self.max_backoff.max(self.auth_backoff);
        entries.insert(
            host_id.to_owned(),
            HostFailureEntry {
                consecutive_failures: next_failures,
                blocked_until: now + delay,
                retain_until: now + delay + retention_grace,
            },
        );
        while entries.len() > self.capacity {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.blocked_until)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub(super) async fn clear(&self, host_id: &str) {
        self.entries.lock().await.remove(host_id);
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/host_failure_backoff.rs"]
mod host_failure_backoff_tests;

fn lock_recover<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(super) async fn lock_gate(
    gate: Arc<Mutex<()>>,
    cancellation: &tokio_util::sync::CancellationToken,
) -> Option<OwnedMutexGuard<()>> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => None,
        guard = gate.lock_owned() => Some(guard),
    }
}
