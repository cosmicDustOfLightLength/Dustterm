//! Tests the connection of a host that is not saved yet.

use std::{collections::HashSet, fmt, sync::Arc, time::Duration};

use async_trait::async_trait;
use dustterm_domain::{
    connections::{
        CredentialRef, HostConnectionProfile, HostEndpoint, RemoteProtocol, RemoteShellDialect,
        SshAuthentication,
    },
    files::RemotePath,
    sessions::SerialSessionTarget,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    management::{
        HostAuthenticationMode, HostCredentialChange, HostCredentialSlot, HostDraft,
        HostSftpOptions,
    },
};
use crate::{AppError, AppResult};

pub const MIN_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
pub const MAX_PROBE_TIMEOUT: Duration = Duration::from_secs(120);

#[async_trait]
pub trait ConnectionProbeBackend: Send + Sync {
    async fn probe(
        &self,
        target: ConnectionProbeTarget,
        cancellation: CancellationToken,
    ) -> AppResult<ConnectionProbeOutcome>;
}

pub struct ConnectionProbeRequest {
    pub draft: HostDraft,
    pub credential_changes: Vec<HostCredentialChange>,
    pub timeout: Duration,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ConnectionProbeOutcome {
    Verified(ProbeVerificationLevel),
    SshAuthenticated {
        sftp: SftpProbeStatus,
    },
    InvalidInput {
        field: ProbeField,
        message: &'static str,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProbeField {
    SerialDevice,
    SerialBaud,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SftpProbeStatus {
    Available,
    Failed {
        code: crate::PublicErrorCode,
        message: &'static str,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProbeVerificationLevel {
    SshAuthenticated,
    SftpSubsystemReady,
    SftpDirectoryAccessible,
    TelnetTransportConnected,
    SerialDeviceOpened,
}

pub struct ConnectionProbeTarget {
    pub profile: HostConnectionProfile,
    pub sftp_remote_start_directory: Option<RemotePath>,
    pub check_optional_sftp: bool,
    pub serial: Option<SerialSessionTarget>,
    pub timeout: Duration,
    pub transient_credentials: Vec<ProbeCredential>,
}

pub struct ProbeCredential {
    pub reference: CredentialRef,
    pub material: ProbeCredentialMaterial,
}

pub enum ProbeCredentialMaterial {
    Password(Zeroizing<String>),
    PrivateKey(Zeroizing<Vec<u8>>),
    KeyPassphrase(Zeroizing<String>),
}

impl fmt::Debug for ProbeCredential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let material = match &self.material {
            ProbeCredentialMaterial::Password(_) => "Password([redacted])",
            ProbeCredentialMaterial::PrivateKey(_) => "PrivateKey([redacted])",
            ProbeCredentialMaterial::KeyPassphrase(_) => "KeyPassphrase([redacted])",
        };
        formatter
            .debug_struct("ProbeCredential")
            .field("reference", &self.reference)
            .field("material", &material)
            .finish()
    }
}

pub struct ConnectionProbeService {
    backend: Arc<dyn ConnectionProbeBackend>,
}

impl ConnectionProbeService {
    pub fn new(backend: Arc<dyn ConnectionProbeBackend>) -> Self {
        Self { backend }
    }

    pub async fn probe(
        &self,
        request: ConnectionProbeRequest,
        cancellation: CancellationToken,
    ) -> AppResult<ConnectionProbeOutcome> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The connection test was cancelled"));
        }
        if let Some((field, message)) = serial_probe_input_issue(&request.draft) {
            return Ok(ConnectionProbeOutcome::InvalidInput { field, message });
        }
        let target = build_probe_target(request)?;
        self.backend.probe(target, cancellation).await
    }
}

fn build_probe_target(mut request: ConnectionProbeRequest) -> AppResult<ConnectionProbeTarget> {
    validate_probe_input(&request.draft, request.timeout)?;
    let host_id = request.draft.id.take().unwrap_or_default();
    let transient_credentials =
        apply_transient_credentials(&mut request.draft, request.credential_changes)?;

    let protocol = request.draft.protocol;
    let check_optional_sftp = protocol == RemoteProtocol::Ssh && request.draft.sftp_options.enabled;
    let authentication = if matches!(protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp) {
        Some(resolve_authentication(
            request.draft.authentication.take(),
            request.draft.authentication_mode,
        )?)
    } else {
        None
    };
    let serial = if protocol == RemoteProtocol::Serial {
        request.draft.serial
    } else {
        None
    };
    let sftp_remote_start_directory = if protocol == RemoteProtocol::Sftp || check_optional_sftp {
        let directory = request
            .draft
            .sftp_options
            .remote_start_directory
            .as_deref()
            .unwrap_or("/");
        Some(RemotePath::parse(directory).map_err(|_| AppError::invalid("The SFTP start directory is invalid"))?)
    } else {
        None
    };
    let profile = HostConnectionProfile {
        host_id,
        protocol,
        endpoint: request.draft.endpoint,
        authentication,
        shell_dialect: RemoteShellDialect::Unknown,
        connect_timeout_ms: request.timeout.as_millis().min(u64::MAX as u128) as u64,
        keepalive_interval_ms: None,
        forward_agent: request.draft.terminal_options.forward_agent,
        host_key_policy: request.draft.terminal_options.host_key_policy,
    };
    Ok(ConnectionProbeTarget {
        profile,
        sftp_remote_start_directory,
        check_optional_sftp,
        serial,
        timeout: request.timeout,
        transient_credentials,
    })
}

fn serial_probe_input_issue(draft: &HostDraft) -> Option<(ProbeField, &'static str)> {
    if draft.protocol != RemoteProtocol::Serial {
        return None;
    }
    let serial = draft.serial.as_ref()?;
    if serial.device.as_os_str().is_empty() {
        Some((ProbeField::SerialDevice, "The serial device path cannot be empty"))
    } else if serial.baud_rate == 0 {
        Some((ProbeField::SerialBaud, "The serial baud rate must be greater than zero"))
    } else {
        None
    }
}

fn validate_probe_input(draft: &HostDraft, timeout: Duration) -> AppResult<()> {
    if !(MIN_PROBE_TIMEOUT..=MAX_PROBE_TIMEOUT).contains(&timeout) {
        return Err(AppError::invalid("The connection test timeout must be between 1 and 120 seconds"));
    }
    match draft.protocol {
        RemoteProtocol::Ssh | RemoteProtocol::Sftp => {
            draft
                .endpoint
                .validate()
                .map_err(|_| AppError::invalid("The SSH/SFTP address, port or username is invalid"))?;
            if draft.serial.is_some() {
                return Err(AppError::invalid("A network host cannot have a serial target"));
            }
        }
        RemoteProtocol::Telnet => {
            validate_network_endpoint(&draft.endpoint, true)?;
            if draft.serial.is_some()
                || draft.authentication.is_some()
            {
                return Err(AppError::invalid("The Telnet draft contains an unsupported connection configuration"));
            }
        }
        RemoteProtocol::Serial => {
            let serial = draft
                .serial
                .as_ref()
                .ok_or_else(|| AppError::invalid("The serial connection parameters are incomplete"))?;
            if serial.device.as_os_str().is_empty() || serial.baud_rate == 0 {
                return Err(AppError::invalid("The serial device or baud rate is invalid"));
            }
            if draft.authentication.is_some()
            {
                return Err(AppError::invalid("The serial draft contains an unsupported authentication or routing configuration"));
            }
        }
    }
    if HostSftpOptions::enabled_for(draft.protocol, draft.sftp_options.enabled)
        && draft
            .sftp_options
            .remote_start_directory
            .as_deref()
            .is_some_and(|path| !super::management::valid_remote_start_directory(path))
    {
        return Err(AppError::invalid("The SFTP start directory is invalid"));
    }
    Ok(())
}

fn validate_network_endpoint(endpoint: &HostEndpoint, require_port: bool) -> AppResult<()> {
    if endpoint.host.trim().is_empty()
        || endpoint.host.chars().any(|ch| ch.is_control())
        || (require_port && endpoint.port == 0)
    {
        return Err(AppError::invalid("The network address or port is invalid"));
    }
    Ok(())
}

fn apply_transient_credentials(
    draft: &mut HostDraft,
    changes: Vec<HostCredentialChange>,
) -> AppResult<Vec<ProbeCredential>> {
    let mut seen = HashSet::new();
    let mut credentials = Vec::new();
    for change in changes {
        let (slot, replacement) = match change {
            HostCredentialChange::Replace { slot, secret } => (slot, Some(secret)),
            HostCredentialChange::Clear { slot } => (slot, None),
        };
        if !seen.insert(slot) {
            return Err(AppError::invalid("The same credential field cannot be submitted twice"));
        }
        validate_credential_slot(draft, slot)?;
        let reference = match replacement {
            Some(secret) => {
                let secret = secret.into_zeroizing();
                if secret.trim().is_empty() {
                    return Err(AppError::invalid("The credential cannot be empty"));
                }
                let reference = CredentialRef::new(format!("probe-{}", Uuid::new_v4().simple()))
                    .map_err(|_| AppError::invalid("A temporary credential reference could not be generated"))?;
                let material = transient_material(slot, secret);
                credentials.push(ProbeCredential {
                    reference: reference.clone(),
                    material,
                });
                Some(reference)
            }
            None => None,
        };
        set_credential_reference(draft, slot, reference)?;
    }
    Ok(credentials)
}

fn validate_credential_slot(draft: &HostDraft, slot: HostCredentialSlot) -> AppResult<()> {
    let ssh = matches!(draft.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp);
    let valid =
        match slot {
            HostCredentialSlot::TargetPassword => {
                ssh && draft.authentication_mode == HostAuthenticationMode::Password
            }
            HostCredentialSlot::TargetPrivateKey | HostCredentialSlot::TargetKeyPassphrase => {
                ssh && draft.authentication_mode == HostAuthenticationMode::PrivateKey
            }
        };
    if valid {
        Ok(())
    } else {
        Err(AppError::invalid("The credential fields do not match this connection draft"))
    }
}

fn transient_material(
    slot: HostCredentialSlot,
    secret: Zeroizing<String>,
) -> ProbeCredentialMaterial {
    match slot {
        HostCredentialSlot::TargetPrivateKey => {
            ProbeCredentialMaterial::PrivateKey(Zeroizing::new(secret.as_bytes().to_vec()))
        }
        HostCredentialSlot::TargetKeyPassphrase => {
            ProbeCredentialMaterial::KeyPassphrase(secret)
        }
        _ => ProbeCredentialMaterial::Password(secret),
    }
}

fn set_credential_reference(
    draft: &mut HostDraft,
    slot: HostCredentialSlot,
    reference: Option<CredentialRef>,
) -> AppResult<()> {
    match slot {
        HostCredentialSlot::TargetPassword => {
            draft.authentication = reference.map(|secret| SshAuthentication::Password { secret });
        }
        HostCredentialSlot::TargetPrivateKey | HostCredentialSlot::TargetKeyPassphrase => {
            let (path, mut secret, mut passphrase) = take_private_key(draft.authentication.take())?;
            if slot == HostCredentialSlot::TargetPrivateKey {
                secret = reference;
            } else {
                passphrase = reference;
            }
            draft.authentication = Some(SshAuthentication::PrivateKey {
                path,
                secret,
                passphrase,
            });
        }
    }
    Ok(())
}

fn take_private_key(
    authentication: Option<SshAuthentication>,
) -> AppResult<(
    Option<std::path::PathBuf>,
    Option<CredentialRef>,
    Option<CredentialRef>,
)> {
    match authentication {
        Some(SshAuthentication::PrivateKey {
            path,
            secret,
            passphrase,
        }) => Ok((path, secret, passphrase)),
        None => Ok((None, None, None)),
        _ => Err(AppError::invalid("The private key credential fields do not match the authentication mode")),
    }
}

fn resolve_authentication(
    authentication: Option<SshAuthentication>,
    mode: HostAuthenticationMode,
) -> AppResult<SshAuthentication> {
    match (mode, authentication) {
        (HostAuthenticationMode::Agent, None | Some(SshAuthentication::Agent)) => {
            Ok(SshAuthentication::Agent)
        }
        (
            HostAuthenticationMode::Password,
            Some(authentication @ SshAuthentication::Password { .. }),
        ) => Ok(authentication),
        (HostAuthenticationMode::NoAuth, None | Some(SshAuthentication::NoAuth)) => {
            Ok(SshAuthentication::NoAuth)
        }
        (
            HostAuthenticationMode::PrivateKey,
            Some(authentication @ SshAuthentication::PrivateKey { .. }),
        ) => {
            let SshAuthentication::PrivateKey { path, secret, .. } = &authentication else {
                return Err(AppError::invalid("SSH private key authentication does not match the draft credentials"));
            };
            if path.is_none() && secret.is_none() {
                return Err(AppError::invalid("SSH private key authentication has no key file or key content yet"));
            }
            Ok(authentication)
        }
        _ => Err(AppError::invalid("The SSH authentication mode does not match the draft credentials")),
    }
}

#[cfg(test)]
#[path = "../../tests/support/connections_probe.rs"]
mod tests;
