//! Keeps the dots of the saved hosts up to date: does the host answer or not.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use dustterm_application::connections::{
    management::ManagedHost,
    reachability::{AliveCheck, HostReachability},
};
use dustterm_domain::connections::RemoteProtocol;
use gpui_kit::Context;

use super::HostNavigation;

/// New hosts and changed settings are noticed after this time at the latest.
const LONGEST_WAIT: Duration = Duration::from_secs(2);
const SHORTEST_WAIT: Duration = Duration::from_millis(10);

/// Hosts with the same address and the same settings share one check.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct Target {
    host: String,
    port: u16,
    check: AliveCheck,
}

/// What the dot of a host tells.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HostAlive {
    /// The user did not turn on the check.
    NotChecked,
    Checking,
    Yes,
    No,
}

#[derive(Default)]
pub(super) struct HostReachabilityState {
    hosts: HashMap<Target, HostState>,
}

#[derive(Clone, Copy, Default)]
struct HostState {
    alive: Option<bool>,
    running: bool,
    /// `None` means now.
    next_check: Option<Instant>,
}

impl HostReachabilityState {
    pub(super) fn of(&self, host: &ManagedHost) -> HostAlive {
        let Some(target) = target(host) else {
            return HostAlive::NotChecked;
        };
        match self.hosts.get(&target).and_then(|host| host.alive) {
            None => HostAlive::Checking,
            Some(true) => HostAlive::Yes,
            Some(false) => HostAlive::No,
        }
    }

    /// A session was opened or lost, so the answers may have changed.
    pub(super) fn check_again(&mut self) {
        for host in self.hosts.values_mut() {
            if host.alive == Some(false) {
                host.next_check = None;
            }
        }
    }

    /// Marks the hosts whose time has come as running and returns them. Forgets removed hosts.
    fn start(&mut self, saved: Vec<Target>, now: Instant) -> Vec<Target> {
        self.hosts
            .retain(|target, host| host.running || saved.contains(target));
        let mut due = Vec::new();
        for target in saved {
            let host = self.hosts.entry(target.clone()).or_default();
            if !host.running && host.next_check.is_none_or(|next| next <= now) {
                host.running = true;
                // Counted from the time that was planned, so neither a slow answer nor a late
                // wake-up moves the next checks.
                let planned = host.next_check.unwrap_or(now);
                host.next_check = Some(next_turn(planned, interval(&target), now));
                due.push(target);
            }
        }
        due
    }

    /// Returns whether the dot changes.
    fn finish(&mut self, target: Target, alive: Option<bool>, now: Instant) -> bool {
        let interval = interval(&target);
        let host = self.hosts.entry(target).or_default();
        let before = host.alive;
        host.running = false;
        // A check longer than the interval leaves out the turns that it missed.
        if let Some(next) = host.next_check.filter(|next| *next <= now) {
            host.next_check = Some(next_turn(next, interval, now));
        }
        if alive.is_some() {
            host.alive = alive;
        }
        before != host.alive
    }

    /// Time to the next check.
    fn wait(&self, now: Instant) -> Duration {
        self.hosts
            .values()
            .filter(|host| !host.running)
            .map(|host| host.next_check.map_or(Duration::ZERO, |next| next - now))
            .min()
            .unwrap_or(LONGEST_WAIT)
            .clamp(SHORTEST_WAIT, LONGEST_WAIT)
    }
}

fn interval(target: &Target) -> Duration {
    Duration::from_secs(u64::from(target.check.interval_seconds.max(1)))
}

/// The first turn after `now` in the rhythm that `planned` belongs to.
fn next_turn(planned: Instant, interval: Duration, now: Instant) -> Instant {
    let missed = (now - planned).as_nanos() / interval.as_nanos();
    planned + interval * (u32::try_from(missed).unwrap_or(u32::MAX - 1) + 1)
}

fn target(host: &ManagedHost) -> Option<Target> {
    let check = host
        .alive_check
        .filter(|_| host.protocol != RemoteProtocol::Serial)?;
    let name = host.endpoint.host.trim();
    (!name.is_empty()).then(|| Target {
        host: name.to_owned(),
        port: host.endpoint.port,
        check,
    })
}

impl HostNavigation {
    pub(crate) fn watch_reachability(
        &mut self,
        service: Arc<dyn HostReachability>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Ok(wait) = this.update(cx, |navigation, cx| {
                navigation.check_hosts(&service, cx);
                navigation.reachability.wait(Instant::now())
            }) {
                cx.background_executor().timer(wait).await;
            }
        })
        .detach();
    }

    fn check_hosts(&mut self, service: &Arc<dyn HostReachability>, cx: &mut Context<Self>) {
        let saved = self.rows.iter().filter_map(target).collect();
        for target in self.reachability.start(saved, Instant::now()) {
            let service = service.clone();
            let executor = self.executor.clone();
            cx.spawn(async move |this, cx| {
                let asked = target.clone();
                let alive = executor
                    .run(move |_| async move {
                        Ok(service
                            .is_alive(&asked.host, asked.port, asked.check.method)
                            .await)
                    })
                    .await
                    .ok();
                let _ = this.update(cx, |navigation, cx| {
                    if navigation
                        .reachability
                        .finish(target, alive, Instant::now())
                    {
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use dustterm_application::connections::reachability::AliveCheckMethod;

    use super::*;

    #[test]
    fn each_host_is_checked_once_at_a_time_and_then_at_its_interval() {
        let mut state = HostReachabilityState::default();
        let host = Target {
            host: "server".to_owned(),
            port: 22,
            check: AliveCheck {
                method: AliveCheckMethod::Ping,
                interval_seconds: 300,
            },
        };
        let pause = Duration::from_secs(300);
        let saved = || vec![host.clone(), host.clone()];
        let now = Instant::now();
        assert_eq!(state.start(saved(), now), vec![host.clone()]);
        assert!(state.start(saved(), now).is_empty());

        assert!(state.finish(host.clone(), Some(true), now));
        assert_eq!(state.hosts[&host].alive, Some(true));
        assert!(state.start(saved(), now + pause / 2).is_empty());
        assert_eq!(state.start(saved(), now + pause).len(), 1);

        assert!(state.finish(host.clone(), Some(false), now));
        state.check_again();
        assert_eq!(state.start(saved(), now).len(), 1);
        // A check that could not run tells nothing new.
        assert!(!state.finish(host.clone(), None, now));
        assert_eq!(state.hosts[&host].alive, Some(false));
        assert!(state.start(Vec::new(), now).is_empty());
        assert!(state.hosts.is_empty());
    }

    #[test]
    fn a_slow_answer_does_not_move_the_next_checks() {
        let mut state = HostReachabilityState::default();
        let host = Target {
            host: "dead".to_owned(),
            port: 22,
            check: AliveCheck { method: AliveCheckMethod::Port, interval_seconds: 10 },
        };
        let begin = Instant::now();
        let at = |milliseconds| begin + Duration::from_millis(milliseconds);
        let due = |state: &mut HostReachabilityState, time| {
            !state.start(vec![host.clone()], at(time)).is_empty()
        };

        assert!(due(&mut state, 0));
        state.finish(host.clone(), Some(false), at(3_000));
        assert_eq!(state.wait(at(3_000)), LONGEST_WAIT);
        assert_eq!(state.wait(at(9_500)), Duration::from_millis(500));
        assert!(!due(&mut state, 9_999));
        // The wake-up was a little late; the next check is still at 20 s.
        assert!(due(&mut state, 10_040));
        state.finish(host.clone(), Some(false), at(13_040));
        assert!(!due(&mut state, 19_999));
        assert!(due(&mut state, 20_000));
        // A check longer than the interval: the turn at 30 s is left out.
        state.finish(host.clone(), Some(false), at(31_000));
        assert!(!due(&mut state, 31_000));
        assert!(due(&mut state, 40_000));
    }
}
