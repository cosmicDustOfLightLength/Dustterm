//! Decides whether and when to reconnect; SessionManager does it.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};

use dustterm_application::AppError;
use dustterm_domain::{
    identity::HostId,
    sessions::{SessionExitStatus, SessionOwner, SessionTarget},
};
use tokio::sync::{Mutex as AsyncMutex, Notify, OwnedMutexGuard};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

const MAX_ATTEMPTS: u8 = 8;
const INITIAL_DELAY: Duration = Duration::from_secs(1);
const MAX_DELAY: Duration = Duration::from_secs(30);
const HOST_RECONNECT_MIN_GAP: Duration = Duration::from_secs(2);
const HOST_FAILURE_INITIAL_COOLDOWN: Duration = Duration::from_secs(3);
const HOST_FAILURE_MAX_COOLDOWN: Duration = Duration::from_secs(30);
const MAX_TRACKED_HOST_RECONNECTS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AutoReconnectPolicy {
    max_attempts: u8,
    initial_delay: Duration,
    maximum_delay: Duration,
}

impl Default for AutoReconnectPolicy {
    fn default() -> Self {
        Self {
            max_attempts: MAX_ATTEMPTS,
            initial_delay: INITIAL_DELAY,
            maximum_delay: MAX_DELAY,
        }
    }
}

pub(crate) struct AutoReconnectContext<'a> {
    pub owner: &'a SessionOwner,
    pub target: &'a SessionTarget,
    pub failure: &'a AppError,
    pub manually_closed: bool,
    pub exit_status: Option<&'a SessionExitStatus>,
    pub attempts_started: u8,
    pub session_generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AutoReconnectSuppression {
    Disabled,
    Cancelled,
    GenerationChanged,
    NotUiOwned,
    NotSsh,
    InitialCommand,
    ManualClose,
    HasExitStatus,
    NotRetryableDisconnect,
    AttemptsExhausted,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AutoReconnectPlan {
    pub attempt: u8,
    pub delay: Duration,
    pub session_generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AutoReconnectDecision {
    Retry(AutoReconnectPlan),
    Suppressed(AutoReconnectSuppression),
}

impl AutoReconnectPolicy {
    pub(crate) fn decide(
        self,
        setting_enabled: bool,
        context: AutoReconnectContext<'_>,
    ) -> AutoReconnectDecision {
        if !setting_enabled {
            return AutoReconnectDecision::Suppressed(AutoReconnectSuppression::Disabled);
        }
        if !matches!(context.owner, SessionOwner::Ui { .. }) {
            return AutoReconnectDecision::Suppressed(AutoReconnectSuppression::NotUiOwned);
        }
        match context.target {
            SessionTarget::Ssh(target) if target.command.is_none() => {}
            SessionTarget::Ssh(_) => {
                return AutoReconnectDecision::Suppressed(AutoReconnectSuppression::InitialCommand);
            }
            _ => {
                return AutoReconnectDecision::Suppressed(AutoReconnectSuppression::NotSsh);
            }
        }
        if context.manually_closed {
            return AutoReconnectDecision::Suppressed(AutoReconnectSuppression::ManualClose);
        }
        if context.exit_status.is_some() {
            return AutoReconnectDecision::Suppressed(AutoReconnectSuppression::HasExitStatus);
        }
        let transport_failure_inside_retry_cycle = context.attempts_started > 0
            && matches!(
                context.failure.public_code(),
                dustterm_application::PublicErrorCode::Timeout
                    | dustterm_application::PublicErrorCode::Infrastructure
            );
        if !context.failure.is_retryable_remote_disconnect()
            && !transport_failure_inside_retry_cycle
        {
            return AutoReconnectDecision::Suppressed(
                AutoReconnectSuppression::NotRetryableDisconnect,
            );
        }
        if context.attempts_started >= self.max_attempts {
            return AutoReconnectDecision::Suppressed(AutoReconnectSuppression::AttemptsExhausted);
        }

        let attempt = context.attempts_started + 1;
        AutoReconnectDecision::Retry(AutoReconnectPlan {
            attempt,
            delay: self.delay_for_attempt(attempt),
            session_generation: context.session_generation,
        })
    }

    pub(crate) fn validate_plan(
        self,
        plan: AutoReconnectPlan,
        setting_enabled: bool,
        cancelled: bool,
        current_generation: u64,
    ) -> Result<(), AutoReconnectSuppression> {
        if !setting_enabled {
            return Err(AutoReconnectSuppression::Disabled);
        }
        if cancelled {
            return Err(AutoReconnectSuppression::Cancelled);
        }
        if plan.session_generation != current_generation {
            return Err(AutoReconnectSuppression::GenerationChanged);
        }
        Ok(())
    }

    pub(crate) fn max_attempts(self) -> u8 {
        self.max_attempts
    }

    fn delay_for_attempt(self, attempt: u8) -> Duration {
        let mut delay = self.initial_delay;
        for _ in 1..attempt {
            delay = delay.saturating_mul(2).min(self.maximum_delay);
        }
        delay
    }
}

struct HostReconnectSlot {
    gate: Arc<AsyncMutex<()>>,
    wake: Arc<Notify>,
    consecutive_failures: u32,
    next_allowed_at: Option<Instant>,
    last_touched: Instant,
}

pub(crate) struct HostReconnectPermit {
    _guard: OwnedMutexGuard<()>,
}

#[derive(Clone)]
pub(crate) struct HostReconnectCoordinator {
    slots: Arc<StdMutex<HashMap<HostId, HostReconnectSlot>>>,
    min_gap: Duration,
    initial_failure_cooldown: Duration,
    max_failure_cooldown: Duration,
}

impl Default for HostReconnectCoordinator {
    fn default() -> Self {
        Self::new(
            HOST_RECONNECT_MIN_GAP,
            HOST_FAILURE_INITIAL_COOLDOWN,
            HOST_FAILURE_MAX_COOLDOWN,
        )
    }
}

impl HostReconnectCoordinator {
    pub(crate) fn new(
        min_gap: Duration,
        initial_failure_cooldown: Duration,
        max_failure_cooldown: Duration,
    ) -> Self {
        Self {
            slots: Arc::new(StdMutex::new(HashMap::new())),
            min_gap,
            initial_failure_cooldown,
            max_failure_cooldown,
        }
    }

    pub(crate) async fn acquire(
        &self,
        host_id: &HostId,
        cancellation: &CancellationToken,
    ) -> Option<HostReconnectPermit> {
        let (gate, wake) = self.host_gate(host_id);
        let guard = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return None,
            guard = gate.lock_owned() => guard,
        };
        loop {
            let notified = wake.notified();
            let wait_until = self.next_allowed_at(host_id);
            let Some(deadline) = wait_until else {
                break;
            };
            let now = Instant::now();
            if deadline <= now {
                break;
            }
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return None,
                _ = notified => continue,
                _ = tokio::time::sleep_until(deadline) => break,
            }
        }
        if cancellation.is_cancelled() {
            return None;
        }
        Some(HostReconnectPermit { _guard: guard })
    }

    pub(crate) fn record_auto_success(&self, host_id: &HostId) {
        let now = Instant::now();
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = slots.get_mut(host_id) {
            slot.consecutive_failures = 0;
            slot.next_allowed_at = (!self.min_gap.is_zero()).then_some(now + self.min_gap);
            slot.last_touched = now;
        }
    }

    pub(crate) fn record_auto_failure(&self, host_id: &HostId) {
        let now = Instant::now();
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot = slots
            .entry(host_id.clone())
            .or_insert_with(|| HostReconnectSlot {
                gate: Arc::new(AsyncMutex::new(())),
                wake: Arc::new(Notify::new()),
                consecutive_failures: 0,
                next_allowed_at: None,
                last_touched: now,
            });
        slot.consecutive_failures = slot.consecutive_failures.saturating_add(1);
        let shift = slot.consecutive_failures.saturating_sub(1).min(4);
        let cooldown = self
            .initial_failure_cooldown
            .saturating_mul(1_u32 << shift)
            .min(self.max_failure_cooldown)
            .max(self.min_gap);
        slot.next_allowed_at = Some(now + cooldown);
        slot.last_touched = now;
    }

    pub(crate) fn clear_cooldown(&self, host_id: &HostId) {
        let now = Instant::now();
        let wake = {
            let mut slots = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            slots.get_mut(host_id).map(|slot| {
                slot.consecutive_failures = 0;
                slot.next_allowed_at = None;
                slot.last_touched = now;
                Arc::clone(&slot.wake)
            })
        };
        if let Some(wake) = wake {
            wake.notify_waiters();
        }
    }

    fn host_gate(&self, host_id: &HostId) -> (Arc<AsyncMutex<()>>, Arc<Notify>) {
        let now = Instant::now();
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(slot) = slots.get_mut(host_id) {
            slot.last_touched = now;
            return (Arc::clone(&slot.gate), Arc::clone(&slot.wake));
        }
        while slots.len() >= MAX_TRACKED_HOST_RECONNECTS {
            let victim = slots
                .iter()
                .filter(|(_, slot)| {
                    Arc::strong_count(&slot.gate) == 1
                        && slot.next_allowed_at.is_none_or(|deadline| deadline <= now)
                })
                .min_by_key(|(_, slot)| slot.last_touched)
                .map(|(id, _)| id.clone());
            let Some(victim) = victim else {
                break;
            };
            slots.remove(&victim);
        }
        let gate = Arc::new(AsyncMutex::new(()));
        let wake = Arc::new(Notify::new());
        slots.insert(
            host_id.clone(),
            HostReconnectSlot {
                gate: Arc::clone(&gate),
                wake: Arc::clone(&wake),
                consecutive_failures: 0,
                next_allowed_at: None,
                last_touched: now,
            },
        );
        (gate, wake)
    }

    fn next_allowed_at(&self, host_id: &HostId) -> Option<Instant> {
        let slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slots.get(host_id).and_then(|slot| slot.next_allowed_at)
    }
}
