//! Connection targets and what each protocol can do; no credentials are held here.

pub mod credentials;

use std::{
    fmt,
    path::{Path, PathBuf},
};

use crate::identity::HostId;

pub fn is_valid_private_key_path_str(value: &str) -> bool {
    !value.trim().is_empty() && !value.chars().any(char::is_control)
}

pub fn is_valid_private_key_path(path: &Path) -> bool {
    path.to_str().is_some_and(is_valid_private_key_path_str)
}

pub const DEFAULT_SSH_KEEPALIVE_SECONDS: u16 = 30;

pub const DEFAULT_SSH_KEEPALIVE_MS: u64 = (DEFAULT_SSH_KEEPALIVE_SECONDS as u64) * 1000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteProtocol {
    Ssh,
    Sftp,
    Telnet,
    Serial,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConnectionCapabilities {
    pub terminal: bool,
    pub exec: bool,
    pub sftp: bool,
    pub tunnel: bool,
}

impl ConnectionCapabilities {
    pub const fn for_protocol(protocol: RemoteProtocol) -> Self {
        match protocol {
            RemoteProtocol::Ssh => Self {
                terminal: true,
                exec: true,
                sftp: true,
                tunnel: true,
            },
            RemoteProtocol::Sftp => Self {
                terminal: false,
                exec: false,
                sftp: true,
                tunnel: false,
            },
            RemoteProtocol::Telnet | RemoteProtocol::Serial => Self {
                terminal: true,
                exec: false,
                sftp: false,
                tunnel: false,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChannelLane {
    Interactive,
    Exec,
    Bulk,
    Tunnel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteShellDialect {
    Posix,
    Fish,
    PowerShell,
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostEndpoint {
    pub host: String,
    pub port: u16,
    pub username: String,
}

impl HostEndpoint {
    pub fn validate(&self) -> Result<(), String> {
        if self.host.trim().is_empty() || self.username.trim().is_empty() || self.port == 0 {
            return Err("host, username and nonzero port are required".to_owned());
        }
        if self
            .host
            .chars()
            .chain(self.username.chars())
            .any(char::is_control)
        {
            return Err("host and username cannot contain control characters".to_owned());
        }
        Ok(())
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct CredentialRef(String);

impl CredentialRef {
    pub fn new(value: impl Into<String>) -> Result<Self, String> {
        let value = value.into();
        if value.trim().is_empty() || value.chars().any(char::is_control) {
            return Err("credential reference is invalid".to_owned());
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CredentialRef {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("CredentialRef([redacted])")
    }
}

#[derive(Clone, Eq, PartialEq)]
pub enum SshAuthentication {
    Password {
        secret: CredentialRef,
    },
    PrivateKey {
        path: Option<PathBuf>,
        secret: Option<CredentialRef>,
        passphrase: Option<CredentialRef>,
    },
    Agent,
    NoAuth,
}

impl fmt::Debug for SshAuthentication {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Password { .. } => formatter.write_str("Password([redacted])"),
            Self::PrivateKey { .. } => formatter.write_str("PrivateKey([redacted])"),
            Self::Agent => formatter.write_str("Agent"),
            Self::NoAuth => formatter.write_str("NoAuth"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SshHostKeyPolicy {
    #[default]
    AutoTrust,
    Strict,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostConnectionProfile {
    pub host_id: HostId,
    pub protocol: RemoteProtocol,
    pub endpoint: HostEndpoint,
    pub authentication: Option<SshAuthentication>,
    pub shell_dialect: RemoteShellDialect,
    pub connect_timeout_ms: u64,
    pub keepalive_interval_ms: Option<u64>,
    pub forward_agent: bool,
    pub host_key_policy: SshHostKeyPolicy,
}

/// TCP endpoint for a local/remote tunnel; hostnames remain data, never shell text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TunnelEndpoint {
    pub host: String,
    pub port: u16,
}
