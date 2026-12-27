//! Keeps the dots of the saved hosts up to date: does the host answer or not.

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use dustterm_application::connections::reachability::{HostReachability, Reachability};
use dustterm_domain::connections::{HostEndpoint, RemoteProtocol};
use gpui_kit::Context;

use super::HostNavigation;

const TICK: Duration = Duration::from_secs(2);
const PAUSE: Duration = Duration::from_secs(30);
/// Checking the port leaves a line in the log of the server, so it is repeated rarely.
const PAUSE_AFTER_PORT: Duration = Duration::from_secs(5 * 60);

type Address = (String, u16);

#[derive(Default)]
pub(super) struct HostReachabilityState {
    hosts: HashMap<Address, HostState>,
}

#[derive(Clone, Copy, Default)]
struct HostState {
    alive: Option<bool>,
    running: bool,
    /// `None` means now.
    next_check: Option<Instant>,
}

impl HostReachabilityState {
    /// `None` until the first check is finished.
    pub(super) fn is_alive(&self, endpoint: &HostEndpoint) -> Option<bool> {
        self.hosts.get(&address(endpoint))?.alive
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
    fn start(&mut self, saved: Vec<Address>, now: Instant) -> Vec<Address> {
        self.hosts
            .retain(|address, host| host.running || saved.contains(address));
        let mut due = Vec::new();
        for address in saved {
            let host = self.hosts.entry(address.clone()).or_default();
            if !host.running && host.next_check.is_none_or(|next| next <= now) {
                host.running = true;
                due.push(address);
            }
        }
        due
    }

    /// Returns whether the dot changes.
    fn finish(&mut self, address: Address, result: Option<Reachability>, now: Instant) -> bool {
        let host = self.hosts.entry(address).or_default();
        let before = host.alive;
        host.running = false;
        host.next_check = Some(
            now + if result == Some(Reachability::Port) {
                PAUSE_AFTER_PORT
            } else {
                PAUSE
            },
        );
        if let Some(result) = result {
            host.alive = Some(result.is_alive());
        }
        before != host.alive
    }
}

fn address(endpoint: &HostEndpoint) -> Address {
    (endpoint.host.trim().to_owned(), endpoint.port)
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
        let saved = self
            .rows
            .iter()
            .filter(|host| host.protocol != RemoteProtocol::Serial)
            .map(|host| address(&host.endpoint))
            .filter(|(name, _)| !name.is_empty())
            .collect();
        for address in self.reachability.start(saved, Instant::now()) {
            let service = service.clone();
            let executor = self.executor.clone();
            cx.spawn(async move |this, cx| {
                let (name, port) = address.clone();
                let result = executor
                    .run(move |_| async move { Ok(service.check(&name, port).await) })
                    .await
                    .ok();
                let _ = this.update(cx, |navigation, cx| {
                    if navigation
                        .reachability
                        .finish(address, result, Instant::now())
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
    use super::*;

    #[test]
    fn each_host_is_checked_once_at_a_time_and_then_after_a_pause() {
        let mut state = HostReachabilityState::default();
        let host = ("server".to_owned(), 22);
        let saved = || vec![("server".to_owned(), 22), ("server".to_owned(), 22)];
        let now = Instant::now();
        assert_eq!(state.start(saved(), now), vec![host.clone()]);
        assert!(state.start(saved(), now).is_empty());

        assert!(state.finish(host.clone(), Some(Reachability::Ping), now));
        assert_eq!(state.hosts[&host].alive, Some(true));
        assert!(state.start(saved(), now + PAUSE / 2).is_empty());
        assert_eq!(state.start(saved(), now + PAUSE).len(), 1);

        // Hosts that block pings are asked rarely.
        assert!(!state.finish(host.clone(), Some(Reachability::Port), now));
        assert!(state.start(saved(), now + PAUSE).is_empty());
        assert_eq!(state.start(saved(), now + PAUSE_AFTER_PORT).len(), 1);

        assert!(state.finish(host.clone(), Some(Reachability::None), now));
        assert_eq!(state.hosts[&host].alive, Some(false));
        state.check_again();
        assert_eq!(state.start(saved(), now).len(), 1);
        state.finish(host, None, now);
        assert!(state.start(Vec::new(), now).is_empty());
        assert!(state.hosts.is_empty());
    }
}
