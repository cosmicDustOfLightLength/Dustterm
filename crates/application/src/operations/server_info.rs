//! Server resource snapshots with a read-only cache, so parallel requests share one measurement.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use dustterm_domain::operations::{
    NetworkCounterSnapshot, NetworkRateSnapshot, ServerInfoSnapshot, ServerInfoTarget,
    server_info::derive_network_rate,
};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::{AppError, AppResult};

const MAX_CACHE_ENTRIES: usize = 24;
const MAX_NETWORK_RATE_BASELINES: usize = 24;
const MAX_NETWORK_RATE_SAMPLE_GAP: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ServerInfoTier {
    Fast,
    Slow,
    Static,
    Full,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ServerInfoQuery {
    pub target: ServerInfoTarget,
    pub tier: ServerInfoTier,
}

#[async_trait]
pub trait ServerInfoCollector: Send + Sync + 'static {
    async fn collect(
        &self,
        target: ServerInfoTarget,
        tier: ServerInfoTier,
        cancel: CancellationToken,
    ) -> AppResult<ServerInfoSnapshot>;

    async fn shutdown_until(&self, _deadline: tokio::time::Instant) -> AppResult<()> {
        Ok(())
    }

    async fn invalidate_target(&self, _target: &ServerInfoTarget) {}
}

#[derive(Clone)]
struct CachedSnapshot {
    snapshot: ServerInfoSnapshot,
    expires_at: Instant,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum NetworkBaselineSource {
    AggregateContainerStats,
    InterfaceCounters,
}

fn network_baseline_source(
    target: &ServerInfoTarget,
    counters: &[NetworkCounterSnapshot],
) -> NetworkBaselineSource {
    if matches!(target, ServerInfoTarget::Container { .. })
        && counters.len() == 1
        && counters[0].name == "container"
    {
        NetworkBaselineSource::AggregateContainerStats
    } else {
        NetworkBaselineSource::InterfaceCounters
    }
}

#[derive(Clone)]
struct NetworkCounterBaseline {
    sampled_at: Instant,
    fast_at_unix_ms: u64,
    counters: Vec<NetworkCounterSnapshot>,
}

#[derive(Clone)]
pub struct ServerInfoService {
    collector: Arc<dyn ServerInfoCollector>,
    cache: Arc<Mutex<HashMap<ServerInfoQuery, CachedSnapshot>>>,
    in_flight: Arc<Mutex<HashMap<ServerInfoQuery, Arc<Mutex<()>>>>>,
    network_baselines:
        Arc<Mutex<HashMap<(ServerInfoTarget, NetworkBaselineSource), NetworkCounterBaseline>>>,
}

impl ServerInfoService {
    pub fn new(collector: Arc<dyn ServerInfoCollector>) -> Self {
        Self {
            collector,
            cache: Arc::new(Mutex::new(HashMap::new())),
            in_flight: Arc::new(Mutex::new(HashMap::new())),
            network_baselines: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn snapshot(
        &self,
        query: ServerInfoQuery,
        cancel: CancellationToken,
    ) -> AppResult<ServerInfoSnapshot> {
        validate_query(&query)?;
        if let Some(snapshot) = self.cached(&query).await {
            return Ok(snapshot);
        }
        let gate = self.gate_for(&query).await;
        let guard = gate.lock().await;
        if let Some(snapshot) = self.cached(&query).await {
            drop(guard);
            self.release_gate(&query, &gate).await;
            return Ok(snapshot);
        }
        let result = self
            .collector
            .collect(query.target.clone(), query.tier, cancel)
            .await;
        let mut snapshot = match result {
            Ok(snapshot) => snapshot,
            Err(error) => {
                drop(guard);
                self.release_gate(&query, &gate).await;
                return Err(error);
            }
        };
        if snapshot.target != query.target {
            drop(guard);
            self.release_gate(&query, &gate).await;
            return Err(AppError::infrastructure("The resource sampling target does not match the request"));
        }
        self.derive_network_rates(&query.target, &mut snapshot, Instant::now())
            .await;
        self.insert_cache(query.clone(), snapshot.clone()).await;
        drop(guard);
        self.release_gate(&query, &gate).await;
        Ok(snapshot)
    }

    pub async fn invalidate(&self, target: &ServerInfoTarget) {
        self.cache
            .lock()
            .await
            .retain(|query, _| &query.target != target);
        self.collector.invalidate_target(target).await;
    }

    pub async fn shutdown_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.collector.shutdown_until(deadline).await
    }

    async fn derive_network_rates(
        &self,
        target: &ServerInfoTarget,
        snapshot: &mut ServerInfoSnapshot,
        sampled_at: Instant,
    ) {
        let Some(fast_at_unix_ms) = snapshot.sample_times.fast_at_unix_ms else {
            snapshot.network_rates.clear();
            return;
        };
        if snapshot.network_counters.is_empty() {
            snapshot.network_rates.clear();
            return;
        }
        let baseline_key = (
            target.clone(),
            network_baseline_source(target, &snapshot.network_counters),
        );
        let mut baselines = self.network_baselines.lock().await;
        let previous = baselines.get(&baseline_key);
        let is_older_than_previous =
            previous.is_some_and(|baseline| fast_at_unix_ms < baseline.fast_at_unix_ms);
        let has_usable_previous = !is_older_than_previous
            && previous.is_some_and(|baseline| {
                let elapsed = sampled_at.saturating_duration_since(baseline.sampled_at);
                !elapsed.is_zero() && elapsed <= MAX_NETWORK_RATE_SAMPLE_GAP
            });
        let collector_supplied_rates = snapshot.network_rates.len()
            == snapshot.network_counters.len()
            && snapshot.network_rates.iter().any(|rate| {
                rate.rx_bytes_per_second.is_some()
                    || rate.tx_bytes_per_second.is_some()
                    || rate.counter_reset
            });
        if has_usable_previous || (!is_older_than_previous && !collector_supplied_rates) {
            snapshot.network_rates =
                calculate_network_rates(previous, &snapshot.network_counters, sampled_at);
        } else if is_older_than_previous && !collector_supplied_rates {
            snapshot.network_rates =
                calculate_network_rates(None, &snapshot.network_counters, sampled_at);
        }
        if !is_older_than_previous {
            baselines.insert(
                baseline_key,
                NetworkCounterBaseline {
                    sampled_at,
                    fast_at_unix_ms,
                    counters: snapshot.network_counters.clone(),
                },
            );
        }
        while baselines.len() > MAX_NETWORK_RATE_BASELINES {
            let oldest = baselines
                .iter()
                .min_by_key(|(_, baseline)| baseline.sampled_at)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                baselines.remove(&oldest);
            } else {
                break;
            }
        }
    }

    async fn cached(&self, query: &ServerInfoQuery) -> Option<ServerInfoSnapshot> {
        let mut cache = self.cache.lock().await;
        match cache.get(query) {
            Some(entry) if entry.expires_at > Instant::now() => Some(entry.snapshot.clone()),
            Some(_) => {
                cache.remove(query);
                None
            }
            None => None,
        }
    }

    async fn gate_for(&self, query: &ServerInfoQuery) -> Arc<Mutex<()>> {
        let mut gates = self.in_flight.lock().await;
        gates
            .entry(query.clone())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    async fn insert_cache(&self, query: ServerInfoQuery, snapshot: ServerInfoSnapshot) {
        let mut cache = self.cache.lock().await;
        let expires_at = Instant::now() + cache_ttl(query.tier);
        cache.insert(
            query,
            CachedSnapshot {
                snapshot,
                expires_at,
            },
        );
        while cache.len() > MAX_CACHE_ENTRIES {
            let oldest = cache
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                cache.remove(&oldest);
            } else {
                break;
            }
        }
    }

    async fn release_gate(&self, query: &ServerInfoQuery, gate: &Arc<Mutex<()>>) {
        let mut gates = self.in_flight.lock().await;
        let can_remove = gates
            .get(query)
            .is_some_and(|current| Arc::ptr_eq(current, gate) && Arc::strong_count(gate) == 2);
        if can_remove {
            gates.remove(query);
        }
    }
}

fn calculate_network_rates(
    previous: Option<&NetworkCounterBaseline>,
    current: &[NetworkCounterSnapshot],
    sampled_at: Instant,
) -> Vec<NetworkRateSnapshot> {
    let previous = previous.filter(|baseline| {
        let elapsed = sampled_at.saturating_duration_since(baseline.sampled_at);
        !elapsed.is_zero() && elapsed <= MAX_NETWORK_RATE_SAMPLE_GAP
    });
    current
        .iter()
        .map(|counter| {
            previous
                .and_then(|baseline| {
                    baseline
                        .counters
                        .iter()
                        .find(|candidate| candidate.name == counter.name)
                        .map(|previous_counter| {
                            let elapsed = sampled_at
                                .saturating_duration_since(baseline.sampled_at)
                                .as_secs_f64();
                            derive_network_rate(previous_counter, counter, elapsed)
                        })
                })
                .unwrap_or_else(|| unknown_network_rate(counter))
        })
        .collect()
}

fn unknown_network_rate(counter: &NetworkCounterSnapshot) -> NetworkRateSnapshot {
    NetworkRateSnapshot {
        name: counter.name.clone(),
        rx_bytes_per_second: None,
        tx_bytes_per_second: None,
        counter_reset: false,
    }
}

fn validate_query(query: &ServerInfoQuery) -> AppResult<()> {
    if let ServerInfoTarget::Container { container_id, .. } = &query.target {
        let valid = !container_id.is_empty()
            && container_id.len() <= 128
            && container_id.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
            });
        if !valid {
            return Err(AppError::invalid("The container identifier for resource sampling is invalid"));
        }
    }
    Ok(())
}

fn cache_ttl(tier: ServerInfoTier) -> Duration {
    match tier {
        ServerInfoTier::Fast => Duration::from_millis(750),
        ServerInfoTier::Slow | ServerInfoTier::Full => Duration::from_secs(15),
        ServerInfoTier::Static => Duration::from_secs(300),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/server_info.rs"]
mod tests;
