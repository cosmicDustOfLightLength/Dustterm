//! Asks whether a saved host is alive, without opening a session.

use std::ops::RangeInclusive;

use async_trait::async_trait;

/// What counts as a sign of life.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AliveCheckMethod {
    /// The host answers a ping.
    Ping,
    /// The port of the host accepts a connection.
    Port,
    /// The host answers a ping or, if it does not, anything answers at its port.
    PingOrPort,
}

/// Chosen by the user for one host. Without it the host is not checked.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct AliveCheck {
    pub method: AliveCheckMethod,
    pub interval_seconds: u32,
}

impl AliveCheck {
    pub const INTERVAL_SECONDS: RangeInclusive<u32> = 5..=86_400;
    pub const DEFAULT_INTERVAL_SECONDS: u32 = 60;

    pub fn new(method: AliveCheckMethod) -> Self {
        Self {
            method,
            interval_seconds: Self::DEFAULT_INTERVAL_SECONDS,
        }
    }
}

#[async_trait]
pub trait HostReachability: Send + Sync {
    async fn is_alive(&self, host: &str, port: u16, method: AliveCheckMethod) -> bool;
}
