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

const TICK: Duration = Duration::from_secs(2);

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
                due.push(target);
            }
        }
        due
    }

    /// Returns whether the dot changes.
    fn finish(&mut self, target: Target, alive: Option<bool>, now: Instant) -> bool {
        let pause = Duration::from_secs(u64::from(target.check.interval_seconds));
        let host = self.hosts.entry(target).or_default();
        let before = host.alive;
        host.running = false;
        host.next_check = Some(now + pause);
        if alive.is_some() {
            host.alive = alive;
        }
        before != host.alive
    }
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
            while this
                .update(cx, |navigation, cx| navigation.check_hosts(&service, cx))
                .is_ok()
            {
                cx.background_executor().timer(TICK).await;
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
}
