//! Asks whether a saved host is alive, without opening a session.

use async_trait::async_trait;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reachability {
    /// The host answered a ping.
    Ping,
    /// No answer to a ping, but the port of the host answered.
    Port,
    /// No answer at all.
    None,
}

impl Reachability {
    pub fn is_alive(self) -> bool {
        self != Self::None
    }
}

#[async_trait]
pub trait HostReachability: Send + Sync {
    async fn check(&self, host: &str, port: u16) -> Reachability;
}
