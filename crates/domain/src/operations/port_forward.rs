//! Settings and life cycle of local and remote tunnels.

use serde::{Deserialize, Serialize};
use std::{fmt, net::IpAddr, num::NonZeroU16};

use crate::identity::HostId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ForwardKind {
    Local,
    Remote,
    Dynamic,
    RemoteDynamic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RemoteAccessScope {
    Loopback,
    PrivateNetwork,
    AllInterfaces,
    Custom,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProxyApplyScope {
    #[default]
    None,
    CurrentTerminal,
    FutureTerminals,
    UserProfile,
    ToolOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ProxyProtocol {
    Socks5,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForwardEndpoint {
    pub host: String,
    pub port: NonZeroU16,
}

impl ForwardEndpoint {
    pub fn new(host: impl Into<String>, port: u16) -> Result<Self, PortForwardTransitionError> {
        let host = host.into().trim().to_owned();
        let port = NonZeroU16::new(port).ok_or(PortForwardTransitionError::InvalidPort)?;
        if host.is_empty() || host.chars().any(char::is_control) {
            return Err(PortForwardTransitionError::InvalidHost);
        }
        let host = host
            .parse::<IpAddr>()
            .map_or(host.clone(), |ip| ip.to_string());
        Ok(Self { host, port })
    }
}

impl fmt::Display for ForwardEndpoint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') && !self.host.starts_with('[') {
            write!(formatter, "[{}]:{}", self.host, self.port)
        } else {
            write!(formatter, "{}:{}", self.host, self.port)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortForwardConfig {
    pub host_id: HostId,
    pub name: String,
    pub kind: ForwardKind,
    pub bind: ForwardEndpoint,
    pub destination: Option<ForwardEndpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_protocol: Option<ProxyProtocol>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_access_scope: Option<RemoteAccessScope>,
    #[serde(default)]
    pub proxy_apply_scope: ProxyApplyScope,
}

impl PortForwardConfig {
    pub fn validate(&self) -> Result<(), PortForwardTransitionError> {
        let dynamic = matches!(self.kind, ForwardKind::Dynamic | ForwardKind::RemoteDynamic);
        if dynamic == self.destination.is_some() {
            return Err(PortForwardTransitionError::DestinationMismatch);
        }
        if self.name.trim().is_empty() || self.name.chars().any(char::is_control) {
            return Err(PortForwardTransitionError::InvalidName);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ForwardState {
    Starting,
    Active,
    Closing,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortForward {
    pub id: String,
    pub config: PortForwardConfig,
    pub state: ForwardState,
}

impl PortForward {
    pub fn starting(id: impl Into<String>, config: PortForwardConfig) -> Self {
        Self {
            id: id.into(),
            config,
            state: ForwardState::Starting,
        }
    }

    pub fn activate(&mut self) -> Result<(), PortForwardTransitionError> {
        self.transition(ForwardState::Active, &[ForwardState::Starting])
    }

    pub fn begin_close(&mut self) -> Result<(), PortForwardTransitionError> {
        self.transition(
            ForwardState::Closing,
            &[
                ForwardState::Starting,
                ForwardState::Active,
                ForwardState::Failed,
            ],
        )
    }

    pub fn stop(&mut self) -> Result<(), PortForwardTransitionError> {
        if self.state == ForwardState::Stopped {
            return Ok(());
        }
        self.transition(ForwardState::Stopped, &[ForwardState::Closing])
    }

    pub fn fail(&mut self) -> Result<(), PortForwardTransitionError> {
        self.transition(
            ForwardState::Failed,
            &[
                ForwardState::Starting,
                ForwardState::Active,
                ForwardState::Closing,
            ],
        )
    }

    fn transition(
        &mut self,
        next: ForwardState,
        allowed: &[ForwardState],
    ) -> Result<(), PortForwardTransitionError> {
        if !allowed.contains(&self.state) {
            return Err(PortForwardTransitionError::InvalidTransition {
                from: self.state,
                to: next,
            });
        }
        self.state = next;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortForwardTransitionError {
    InvalidPort,
    InvalidHost,
    InvalidName,
    DestinationMismatch,
    InvalidTransition {
        from: ForwardState,
        to: ForwardState,
    },
}
