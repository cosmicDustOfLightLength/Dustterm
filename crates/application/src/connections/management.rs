//! Host catalog; it exposes only typed connection data and references to the vault.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{Arc, RwLock},
};

use async_trait::async_trait;
use dustterm_domain::{
    connections::credentials::{
        CredentialKind, CredentialMaterial, CredentialReference, CredentialScope,
    },
    connections::{
        CredentialRef, HostEndpoint, RemoteProtocol, SshAuthentication,
        SshHostKeyPolicy,
    },
    identity::HostId,
    preferences::{ConfigDocumentPath, ConfigRevision},
    sessions::SerialSessionTarget,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

use crate::{
    AppError, AppResult,
    connections::{
        CredentialResolver, ResolvedCredential,
        credentials::{CredentialService, SaveCredentialRequest, SecretValue},
        android::AndroidDeviceService,
        reachability::AliveCheck,
        serial_port_hosts::serial_port_host,
    },
    preferences::settings::SerialPortSettings,
};

mod local_hosts;
pub use local_hosts::validate_local_environment_reference;

pub const HOST_NOTE_MAX_CHARS: usize = 4096;

pub fn normalize_host_note(note: Option<String>) -> Option<String> {
    note.filter(|value| !value.trim().is_empty())
}

pub fn host_note_is_valid(note: &str) -> bool {
    note.chars().count() <= HOST_NOTE_MAX_CHARS
        && note
            .chars()
            .all(|character| !character.is_control() || matches!(character, '\n' | '\r' | '\t'))
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostTerminalOptions {
    pub term: Option<String>,
    pub initial_working_directory: Option<String>,
    pub forward_agent: bool,
    pub host_key_policy: SshHostKeyPolicy,
    /// The server starts the shell itself, without the shell integration of Dustterm.
    pub plain_shell: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostSftpOptions {
    pub enabled: bool,
    pub local_start_directory: Option<PathBuf>,
    pub remote_start_directory: Option<String>,
    pub preserve_mtime: bool,
    pub follow_source_symlinks: bool,
    pub concurrency: Option<u16>,
}

impl Default for HostSftpOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            local_start_directory: None,
            remote_start_directory: None,
            preserve_mtime: true,
            follow_source_symlinks: false,
            concurrency: None,
        }
    }
}

impl HostSftpOptions {
    pub const fn enabled_for(protocol: RemoteProtocol, configured: bool) -> bool {
        match protocol {
            RemoteProtocol::Sftp => true,
            RemoteProtocol::Ssh => configured,
            RemoteProtocol::Telnet | RemoteProtocol::Serial => false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManagedHost {
    /// Name of a Lucide icon chosen by the user, such as `router`.
    pub icon: Option<String>,
    pub id: HostId,
    pub group_id: Option<String>,
    pub name: String,
    pub note: Option<String>,
    pub protocol: RemoteProtocol,
    pub endpoint: HostEndpoint,
    pub authentication: Option<SshAuthentication>,
    pub authentication_mode: HostAuthenticationMode,
    pub serial: Option<SerialSessionTarget>,
    pub tags: Vec<String>,
    pub sort_order: i64,
    /// `None` means that the host is not checked.
    pub alive_check: Option<AliveCheck>,
    pub connect_timeout_ms: u64,
    pub keepalive_interval_ms: Option<u64>,
    pub terminal_options: HostTerminalOptions,
    pub sftp_options: HostSftpOptions,
    pub created_at: String,
    pub updated_at: String,
    pub revision: ConfigRevision,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManagedLocalHost {
    /// Name of a Lucide icon chosen by the user, such as `router`.
    pub icon: Option<String>,
    pub id: HostId,
    pub group_id: Option<String>,
    pub name: String,
    pub shell: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub environment_ref: Option<CredentialRef>,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
    pub revision: ConfigRevision,
    pub migration_origin: Option<String>,
}

#[derive(Clone, Default)]
pub struct HostCatalog {
    pub hosts: Vec<ManagedHost>,
    pub local_hosts: Vec<ManagedLocalHost>,
}

#[derive(Clone, Eq, PartialEq)]
pub struct LocalHostDraft {
    /// Name of a Lucide icon chosen by the user, such as `router`.
    pub icon: Option<String>,
    pub id: Option<HostId>,
    pub group_id: Option<String>,
    pub name: String,
    pub shell: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub sort_order: i64,
}

impl std::fmt::Debug for LocalHostDraft {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalHostDraft")
            .field("icon", &self.icon)
            .field("id", &self.id)
            .field("group_id", &self.group_id)
            .field("name", &self.name)
            .field("shell", &self.shell)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env", &"[redacted]")
            .field("sort_order", &self.sort_order)
            .finish()
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct LocalHostSaveRecoveryToken {
    operation_id: String,
    host_id: HostId,
    baseline_revision: Option<ConfigRevision>,
    old_reference: Option<CredentialRef>,
    new_reference: Option<CredentialRef>,
}

impl LocalHostSaveRecoveryToken {
    pub fn from_parts(
        operation_id: String,
        host_id: HostId,
        baseline_revision: Option<ConfigRevision>,
        old_reference: Option<CredentialRef>,
        new_reference: Option<CredentialRef>,
    ) -> AppResult<Self> {
        Uuid::parse_str(&operation_id).map_err(|_| AppError::invalid("The local host recovery identifier is invalid"))?;
        ConfigDocumentPath::Host(host_id.as_str().to_owned())
            .relative_path()
            .map_err(|_| AppError::invalid("The local host recovery target is invalid"))?;
        if baseline_revision.as_ref().is_some_and(|revision| {
            revision.as_str().len() != 64
                || !revision
                    .as_str()
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }) {
            return Err(AppError::invalid("The local host recovery revision is invalid"));
        }
        for reference in old_reference.iter().chain(new_reference.iter()) {
            validate_local_environment_reference(&host_id, reference)?;
        }
        Ok(Self {
            operation_id,
            host_id,
            baseline_revision,
            old_reference,
            new_reference,
        })
    }

    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    pub fn host_id(&self) -> &HostId {
        &self.host_id
    }

    pub fn baseline_revision(&self) -> Option<&ConfigRevision> {
        self.baseline_revision.as_ref()
    }

    pub fn old_reference(&self) -> Option<&CredentialRef> {
        self.old_reference.as_ref()
    }

    pub fn new_reference(&self) -> Option<&CredentialRef> {
        self.new_reference.as_ref()
    }
}

impl std::fmt::Debug for LocalHostSaveRecoveryToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("LocalHostSaveRecoveryToken([redacted])")
    }
}

pub enum RecoverableLocalHostSaveOutcome {
    Saved {
        host: ManagedLocalHost,
        credential_cleanup: CredentialCleanupStatus,
    },
    OutcomeUnknown {
        error: AppError,
        recovery: LocalHostSaveRecoveryToken,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostDraft {
    /// Name of a Lucide icon chosen by the user, such as `router`.
    pub icon: Option<String>,
    pub id: Option<HostId>,
    pub group_id: Option<String>,
    pub name: String,
    pub note: Option<String>,
    pub protocol: RemoteProtocol,
    pub endpoint: HostEndpoint,
    pub authentication: Option<SshAuthentication>,
    pub authentication_mode: HostAuthenticationMode,
    pub serial: Option<SerialSessionTarget>,
    pub tags: Vec<String>,
    pub sort_order: i64,
    /// `None` means that the host is not checked.
    pub alive_check: Option<AliveCheck>,
    pub connect_timeout_ms: u64,
    pub keepalive_interval_ms: Option<u64>,
    pub terminal_options: HostTerminalOptions,
    pub sftp_options: HostSftpOptions,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HostAuthenticationMode {
    #[default]
    Agent,
    Password,
    PrivateKey,
    NoAuth,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum HostCredentialSlot {
    TargetPassword,
    TargetPrivateKey,
    TargetKeyPassphrase,
}

pub enum HostCredentialChange {
    Replace {
        slot: HostCredentialSlot,
        secret: SecretValue,
    },
    Clear {
        slot: HostCredentialSlot,
    },
}

#[derive(Default, Eq, PartialEq)]
pub struct EditableHostCredentials {
    pub target_password: Option<Zeroizing<String>>,
    pub target_private_key: Option<Zeroizing<String>>,
    pub target_passphrase: Option<Zeroizing<String>>,
}

impl std::fmt::Debug for EditableHostCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EditableHostCredentials")
            .field("target_password", &self.target_password.is_some())
            .field("target_private_key", &self.target_private_key.is_some())
            .field("target_passphrase", &self.target_passphrase.is_some())
            .finish()
    }
}

pub struct HostSaveReceipt {
    pub host: ManagedHost,
    pub credentials: Vec<HostCredentialReceipt>,
    pub cleanup: CredentialCleanupStatus,
}

#[derive(Clone, Eq, PartialEq)]
pub struct HostSaveRecoveryToken {
    host_id: HostId,
    baseline_revision: Option<ConfigRevision>,
    created: Vec<HostCredentialReceipt>,
    old_references: Vec<CredentialRef>,
}

impl std::fmt::Debug for HostSaveRecoveryToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HostSaveRecoveryToken")
            .field("host_id", &self.host_id)
            .field("baseline_revision", &self.baseline_revision)
            .field("created_count", &self.created.len())
            .field("old_reference_count", &self.old_references.len())
            .finish()
    }
}

impl HostSaveRecoveryToken {
    pub fn host_id(&self) -> &HostId {
        &self.host_id
    }

    pub fn baseline_revision(&self) -> Option<&ConfigRevision> {
        self.baseline_revision.as_ref()
    }
}

#[must_use = "When a host write result is unknown, the caller must keep the recovery token and read the result back"]
pub enum RecoverableHostSaveOutcome {
    Saved(Box<HostSaveReceipt>),
    OutcomeUnknown {
        error: AppError,
        recovery: HostSaveRecoveryToken,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostCredentialReceipt {
    pub slot: HostCredentialSlot,
    pub reference: CredentialRef,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialCleanupStatus {
    Complete,
    Deferred { remaining: usize },
}

fn add_deferred(status: CredentialCleanupStatus, additional: usize) -> CredentialCleanupStatus {
    let remaining = match status {
        CredentialCleanupStatus::Complete => additional,
        CredentialCleanupStatus::Deferred { remaining } => remaining.saturating_add(additional),
    };
    if remaining == 0 {
        CredentialCleanupStatus::Complete
    } else {
        CredentialCleanupStatus::Deferred { remaining }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReferencedCredentialBehavior {
    Preserve,
    Defer,
}

#[async_trait]
pub trait HostCredentialCleanup: Send + Sync + 'static {
    async fn cleanup(
        &self,
        candidates: &[CredentialRef],
        referenced: ReferencedCredentialBehavior,
    ) -> AppResult<CredentialCleanupStatus>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostGroup {
    pub id: String,
    pub name: String,
    /// Name of a Lucide icon chosen by the user, such as `router`.
    pub icon: Option<String>,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostGroupSnapshot {
    pub groups: Vec<HostGroup>,
    pub revision: Option<ConfigRevision>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostGroupDraft {
    pub id: Option<String>,
    pub name: String,
    /// Name of a Lucide icon chosen by the user, such as `router`.
    pub icon: Option<String>,
    pub sort_order: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostDocumentRevision {
    pub host_id: HostId,
    pub revision: ConfigRevision,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostGroupDeletionReceipt {
    pub groups: HostGroupSnapshot,
    pub reassigned_hosts: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeletedHostGroupSnapshot {
    pub groups: HostGroupSnapshot,
    pub deleted_hosts: usize,
    pub deleted_credential_references: Vec<CredentialRef>,
    pub has_unproven_credentials: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostGroupCascadeDeletionReceipt {
    pub groups: HostGroupSnapshot,
    pub deleted_hosts: usize,
    pub credential_cleanup: CredentialCleanupStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostDeletionReceipt {
    pub credential_cleanup: CredentialCleanupStatus,
}

pub enum HostCredentialReferenceCoverage {
    Complete {
        remote_hosts: Vec<ManagedHost>,
        additional_references: Vec<CredentialRef>,
    },
    Unproven,
}

impl HostCredentialReferenceCoverage {
    pub fn contains_reference(&self, reference: &CredentialRef) -> Option<bool> {
        match self {
            Self::Complete {
                remote_hosts,
                additional_references,
            } => Some(
                additional_references.contains(reference)
                    || remote_hosts
                        .iter()
                        .any(|host| collect_host_references(host).contains(reference.as_str())),
            ),
            Self::Unproven => None,
        }
    }

    fn into_reference_set(self) -> Option<std::collections::HashSet<String>> {
        match self {
            Self::Complete {
                remote_hosts,
                additional_references,
            } => {
                let mut references = remote_hosts
                    .iter()
                    .flat_map(collect_host_references)
                    .collect::<std::collections::HashSet<_>>();
                references.extend(
                    additional_references
                        .into_iter()
                        .map(|reference| reference.as_str().to_owned()),
                );
                Some(references)
            }
            Self::Unproven => None,
        }
    }
}

#[async_trait]
pub trait HostManagementRepository: Send + Sync + 'static {
    async fn ensure_host_writable(&self) -> AppResult<()>;

    async fn list_hosts(&self) -> AppResult<Vec<ManagedHost>>;

    async fn load_host(&self, host_id: &HostId) -> AppResult<Option<ManagedHost>>;

    async fn credential_reference_coverage(&self) -> AppResult<HostCredentialReferenceCoverage> {
        let remote_hosts = self.list_hosts().await?;
        let additional_references = self
            .list_local_hosts()
            .await?
            .into_iter()
            .filter_map(|host| host.environment_ref)
            .collect();
        Ok(HostCredentialReferenceCoverage::Complete {
            remote_hosts,
            additional_references,
        })
    }

    async fn list_local_hosts(&self) -> AppResult<Vec<ManagedLocalHost>> {
        Ok(Vec::new())
    }

    async fn list_catalog(&self) -> AppResult<HostCatalog> {
        Ok(HostCatalog {
            hosts: self.list_hosts().await?,
            local_hosts: self.list_local_hosts().await?,
        })
    }

    async fn load_local_host(&self, _host_id: &HostId) -> AppResult<Option<ManagedLocalHost>> {
        Ok(None)
    }

    async fn save_local_host(
        &self,
        _host_id: HostId,
        _draft: LocalHostDraft,
        _environment_ref: Option<CredentialRef>,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ManagedLocalHost> {
        Err(AppError::unsupported("Saving the local host is unavailable"))
    }

    async fn delete_local_host(
        &self,
        _host_id: &HostId,
        _expected_revision: &ConfigRevision,
    ) -> AppResult<ManagedLocalHost> {
        Err(AppError::unsupported("Deleting the local host is unavailable"))
    }

    async fn acquire_local_host_operation(&self) -> AppResult<Box<dyn Send>> {
        Ok(Box::new(()))
    }

    async fn begin_local_host_recovery(
        &self,
        _token: &LocalHostSaveRecoveryToken,
    ) -> AppResult<()> {
        Ok(())
    }

    async fn pending_local_host_recovery(&self) -> AppResult<Option<LocalHostSaveRecoveryToken>> {
        Ok(None)
    }

    async fn finish_local_host_recovery(
        &self,
        _token: &LocalHostSaveRecoveryToken,
    ) -> AppResult<()> {
        Ok(())
    }

    async fn save_host(
        &self,
        host_id: HostId,
        draft: HostDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ManagedHost>;

    async fn move_host_to_group(
        &self,
        _host_id: HostId,
        _group_id: Option<String>,
        _expected_revision: ConfigRevision,
    ) -> AppResult<()> {
        Err(AppError::unsupported("Moving host groups is unavailable"))
    }

    async fn delete_host(
        &self,
        host_id: &HostId,
        expected_revision: &ConfigRevision,
    ) -> AppResult<ManagedHost>;

    async fn load_groups(&self) -> AppResult<HostGroupSnapshot>;

    async fn save_group(
        &self,
        draft: HostGroupDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<HostGroupSnapshot>;

    async fn delete_group_and_reassign(
        &self,
        group_id: String,
        destination_group_id: Option<String>,
        expected_group_revision: ConfigRevision,
        expected_hosts: Vec<HostDocumentRevision>,
    ) -> AppResult<HostGroupDeletionReceipt>;

    async fn delete_group_and_hosts(
        &self,
        _group_id: String,
        _expected_group_revision: ConfigRevision,
        _expected_hosts: Vec<HostDocumentRevision>,
    ) -> AppResult<DeletedHostGroupSnapshot> {
        Err(AppError::unsupported("Deleting the hosts in the group along with it is unavailable"))
    }
}

#[derive(Clone)]
pub struct HostManagementService {
    repository: Arc<dyn HostManagementRepository>,
    credentials: Option<CredentialService>,
    credential_cleanup: Option<Arc<dyn HostCredentialCleanup>>,
    local_environment_resolver: Option<Arc<dyn CredentialResolver>>,
    local_host_gate: Arc<tokio::sync::Mutex<()>>,
    serial_ports: Arc<RwLock<SerialPortSettings>>,
    android: Option<Arc<AndroidDeviceService>>,
}

fn sort_managed_hosts(hosts: &mut [ManagedHost]) {
    hosts.sort_by(|left, right| {
        left.sort_order
            .cmp(&right.sort_order)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.id.as_str().cmp(right.id.as_str()))
    });
}

fn sort_local_hosts(hosts: &mut [ManagedLocalHost]) {
    hosts.sort_by(|left, right| {
        left.sort_order
            .cmp(&right.sort_order)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.id.as_str().cmp(right.id.as_str()))
    });
}

impl HostManagementService {
    pub fn new(repository: Arc<dyn HostManagementRepository>) -> Self {
        Self {
            repository,
            credentials: None,
            credential_cleanup: None,
            local_environment_resolver: None,
            local_host_gate: Arc::new(tokio::sync::Mutex::new(())),
            serial_ports: Arc::default(),
            android: None,
        }
    }

    pub fn with_credentials(
        repository: Arc<dyn HostManagementRepository>,
        credentials: CredentialService,
    ) -> Self {
        Self {
            repository,
            credentials: Some(credentials),
            credential_cleanup: None,
            local_environment_resolver: None,
            local_host_gate: Arc::new(tokio::sync::Mutex::new(())),
            serial_ports: Arc::default(),
            android: None,
        }
    }

    pub fn with_credential_cleanup(mut self, cleanup: Arc<dyn HostCredentialCleanup>) -> Self {
        self.credential_cleanup = Some(cleanup);
        self
    }

    pub fn with_local_environment_resolver(
        mut self,
        resolver: Arc<dyn CredentialResolver>,
    ) -> Self {
        self.local_environment_resolver = Some(resolver);
        self
    }

    pub fn with_android_devices(mut self, service: Arc<AndroidDeviceService>) -> Self {
        self.android = Some(service);
        self
    }

    pub fn android_devices(&self) -> Option<&Arc<AndroidDeviceService>> {
        self.android.as_ref()
    }

    /// Speeds used by connected serial ports that are not saved as hosts.
    pub fn set_serial_port_settings(&self, settings: SerialPortSettings) {
        *self
            .serial_ports
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = settings;
    }

    /// The host of a connected serial port, or `None` when the identifier is of a saved host.
    pub fn serial_port_host(&self, host_id: &HostId) -> Option<ManagedHost> {
        let settings = self
            .serial_ports
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        serial_port_host(host_id, &settings)
    }

    pub fn can_resolve_credentials(&self) -> bool {
        self.local_environment_resolver.is_some()
    }

    pub async fn load_editable_credentials(
        &self,
        host: &ManagedHost,
        cancel: &CancellationToken,
    ) -> AppResult<EditableHostCredentials> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Reading the credential was cancelled"));
        }
        let target_password_ref = match host.authentication.as_ref() {
            Some(SshAuthentication::Password { secret }) => Some(secret),
            _ => None,
        };
        let (target_private_key_ref, target_passphrase_ref) = match host.authentication.as_ref() {
            Some(SshAuthentication::PrivateKey {
                secret, passphrase, ..
            }) => (secret.as_ref(), passphrase.as_ref()),
            _ => (None, None),
        };

        if target_password_ref.is_none()
            && target_private_key_ref.is_none()
            && target_passphrase_ref.is_none()
        {
            return Ok(EditableHostCredentials::default());
        }

        let resolver = self
            .local_environment_resolver
            .as_ref()
            .ok_or_else(|| AppError::unsupported("Decrypting credentials is unavailable"))?;
        let mut credentials = EditableHostCredentials::default();

        if let Some(reference) = target_password_ref {
            credentials.target_password =
                Some(resolve_password_secret(resolver.as_ref(), reference, cancel).await?);
        }
        if let Some(reference) = target_private_key_ref {
            credentials.target_private_key =
                Some(resolve_private_key_secret(resolver.as_ref(), reference, cancel).await?);
        }
        if let Some(reference) = target_passphrase_ref {
            credentials.target_passphrase =
                Some(resolve_passphrase_secret(resolver.as_ref(), reference, cancel).await?);
        }

        Ok(credentials)
    }

    pub async fn list_hosts(&self) -> AppResult<Vec<ManagedHost>> {
        let mut hosts = self.repository.list_hosts().await?;
        sort_managed_hosts(&mut hosts);
        Ok(hosts)
    }

    pub async fn list_catalog(&self) -> AppResult<HostCatalog> {
        let mut catalog = self.repository.list_catalog().await?;
        sort_managed_hosts(&mut catalog.hosts);
        sort_local_hosts(&mut catalog.local_hosts);
        Ok(catalog)
    }

    pub async fn load_host(&self, host_id: &HostId) -> AppResult<Option<ManagedHost>> {
        if let Some(host) = self.serial_port_host(host_id) {
            return Ok(Some(host));
        }
        self.repository.load_host(host_id).await
    }

    pub async fn draft_for_copy(&self, source_id: &HostId, name: String) -> AppResult<HostDraft> {
        let source = self
            .repository
            .load_host(source_id)
            .await?
            .ok_or_else(|| AppError::not_found("The host to copy does not exist"))?;
        Ok(HostDraft {
            icon: source.icon,
            id: None,
            group_id: source.group_id,
            name,
            note: source.note,
            protocol: source.protocol,
            endpoint: source.endpoint,
            authentication: authentication_without_credentials(source.authentication),
            authentication_mode: source.authentication_mode,
            serial: source.serial,
            tags: source.tags,
            sort_order: source.sort_order,
            alive_check: source.alive_check,
            connect_timeout_ms: source.connect_timeout_ms,
            keepalive_interval_ms: source.keepalive_interval_ms,
            terminal_options: source.terminal_options,
            sftp_options: source.sftp_options,
        })
    }

    pub async fn delete_host(
        &self,
        host_id: &HostId,
        expected_revision: &ConfigRevision,
    ) -> AppResult<HostDeletionReceipt> {
        self.repository.ensure_host_writable().await?;
        let deleted = self
            .repository
            .delete_host(host_id, expected_revision)
            .await?;
        let references = collect_host_references(&deleted);
        let cleanup = if references.is_empty() {
            CredentialCleanupStatus::Complete
        } else if let Some(credentials) = self.credentials.as_ref() {
            self.cleanup_old(credentials, &references, &std::collections::HashSet::new())
                .await
        } else {
            CredentialCleanupStatus::Deferred {
                remaining: references.len(),
            }
        };
        Ok(HostDeletionReceipt {
            credential_cleanup: cleanup,
        })
    }

    pub async fn save_host(
        &self,
        mut draft: HostDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ManagedHost> {
        draft.note = normalize_host_note(draft.note);
        normalize_protocol_host_options(&mut draft);
        validate_host_draft(&draft)?;
        let host_id = draft.id.take().unwrap_or_default();
        if dustterm_domain::preferences::ConfigDocumentPath::Host(host_id.as_str().to_owned())
            .relative_path()
            .is_err()
        {
            return Err(AppError::invalid("The host identifier cannot be used as a configuration file name"));
        }

        if let Some(group_id) = draft.group_id.as_deref() {
            let groups = self.repository.load_groups().await?;
            if !groups.groups.iter().any(|group| group.id == group_id) {
                return Err(AppError::not_found("The host's group does not exist"));
            }
        }

        self.repository
            .save_host(host_id, draft, expected_revision)
            .await
    }

    pub async fn move_host_to_group(
        &self,
        host_id: HostId,
        group_id: Option<String>,
        expected_revision: ConfigRevision,
    ) -> AppResult<()> {
        self.repository
            .move_host_to_group(host_id, group_id, expected_revision)
            .await
    }

    pub async fn save_host_with_credentials(
        &self,
        draft: HostDraft,
        expected_revision: Option<ConfigRevision>,
        changes: Vec<HostCredentialChange>,
        cancel: CancellationToken,
    ) -> AppResult<HostSaveReceipt> {
        match self
            .save_host_with_credentials_recoverable(draft, expected_revision, changes, cancel)
            .await?
        {
            RecoverableHostSaveOutcome::Saved(receipt) => Ok(*receipt),
            RecoverableHostSaveOutcome::OutcomeUnknown { error, .. } => Err(error),
        }
    }

    pub async fn save_host_with_credentials_recoverable(
        &self,
        draft: HostDraft,
        expected_revision: Option<ConfigRevision>,
        changes: Vec<HostCredentialChange>,
        cancel: CancellationToken,
    ) -> AppResult<RecoverableHostSaveOutcome> {
        let credentials = self
            .credentials
            .as_ref()
            .ok_or_else(|| AppError::unsupported("Saving the connection credential is unavailable"))?;
        let mut draft = draft;
        let host_id = draft.id.clone().unwrap_or_default();
        draft.id = Some(host_id.clone());
        draft.note = normalize_host_note(draft.note);
        normalize_protocol_host_options(&mut draft);
        validate_host_draft(&draft)?;
        if dustterm_domain::preferences::ConfigDocumentPath::Host(host_id.as_str().to_owned())
            .relative_path()
            .is_err()
        {
            return Err(AppError::invalid("The host identifier cannot be used as a configuration file name"));
        }
        if let Some(group_id) = draft.group_id.as_deref() {
            let groups = self.repository.load_groups().await?;
            if !groups.groups.iter().any(|group| group.id == group_id) {
                return Err(AppError::not_found("The host's group does not exist"));
            }
        }
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Saving the host was cancelled"));
        }

        let existing = self.repository.load_host(&host_id).await?;
        match (expected_revision.as_ref(), existing.as_ref()) {
            (None, None) => {}
            (Some(expected), Some(current)) if expected == &current.revision => {}
            _ => return Err(AppError::conflict("The host changed; reload it before saving")),
        }
        let old_references = existing
            .as_ref()
            .map(collect_host_references)
            .unwrap_or_default();
        let old_reference_candidates = old_references
            .iter()
            .cloned()
            .map(CredentialRef::new)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| AppError::invalid("The host's existing credential reference is invalid"))?;
        let mut seen = std::collections::HashSet::new();
        if changes.iter().any(|change| !seen.insert(change.slot())) {
            return Err(AppError::invalid("The same credential field cannot be changed twice in one save"));
        }
        let plans = changes
            .iter()
            .map(|change| credential_components(&draft, change.slot()))
            .collect::<AppResult<Vec<_>>>()?;

        self.repository.ensure_host_writable().await?;

        let baseline_revision = expected_revision.clone();
        let mut created = Vec::new();
        for (change, (kind, material, scope)) in changes.into_iter().zip(plans) {
            if cancel.is_cancelled() {
                self.remove_unpublished(credentials, &host_id, &created)
                    .await;
                return Err(AppError::cancelled("Saving the host was cancelled"));
            }
            let slot = change.slot();
            match change {
                HostCredentialChange::Replace { secret, .. } => {
                    let scope = unique_scope(&scope)?;
                    let attempted_reference = match CredentialReference::new(
                        kind.clone(),
                        host_id.clone(),
                        scope.clone(),
                        material,
                    ) {
                        Ok(reference) => reference.reference().clone(),
                        Err(_) => {
                            self.remove_unpublished(credentials, &host_id, &created)
                                .await;
                            return Err(AppError::invalid("The credential reference arguments are invalid"));
                        }
                    };
                    let reference = match credentials
                        .save(SaveCredentialRequest {
                            kind,
                            host_id: host_id.clone(),
                            scope,
                            material,
                            secret,
                        })
                        .await
                    {
                        Ok(reference) => reference,
                        Err(error) => {
                            if error.public_code() == crate::error::PublicErrorCode::OutcomeUnknown
                            {
                                created.push(HostCredentialReceipt {
                                    slot,
                                    reference: attempted_reference,
                                });
                                return Ok(RecoverableHostSaveOutcome::OutcomeUnknown {
                                    error,
                                    recovery: HostSaveRecoveryToken {
                                        host_id,
                                        baseline_revision,
                                        created,
                                        old_references: old_reference_candidates,
                                    },
                                });
                            }
                            self.remove_unpublished(credentials, &host_id, &created)
                                .await;
                            return Err(error);
                        }
                    };
                    if let Err(error) =
                        apply_credential_reference(&mut draft, slot, Some(reference.clone()))
                    {
                        self.remove_unpublished(credentials, &host_id, &created)
                            .await;
                        let current = [HostCredentialReceipt { slot, reference }];
                        self.remove_unpublished(credentials, &host_id, &current)
                            .await;
                        return Err(error);
                    }
                    created.push(HostCredentialReceipt { slot, reference });
                }
                HostCredentialChange::Clear { .. } => {
                    if let Err(error) = apply_credential_reference(&mut draft, slot, None) {
                        self.remove_unpublished(credentials, &host_id, &created)
                            .await;
                        return Err(error);
                    }
                }
            }
        }

        if cancel.is_cancelled() {
            self.remove_unpublished(credentials, &host_id, &created)
                .await;
            return Err(AppError::cancelled("Saving the host was cancelled"));
        }
        let saved = match self
            .repository
            .save_host(host_id.clone(), draft, expected_revision)
            .await
        {
            Ok(saved) => saved,
            Err(error) => {
                if error.public_code() == crate::error::PublicErrorCode::OutcomeUnknown {
                    return Ok(RecoverableHostSaveOutcome::OutcomeUnknown {
                        error,
                        recovery: HostSaveRecoveryToken {
                            host_id,
                            baseline_revision,
                            created,
                            old_references: old_reference_candidates,
                        },
                    });
                }
                self.remove_unpublished(credentials, &host_id, &created)
                    .await;
                return Err(error);
            }
        };
        let references = collect_host_references(&saved);
        let cleanup = self
            .cleanup_old(credentials, &old_references, &references)
            .await;
        Ok(RecoverableHostSaveOutcome::Saved(Box::new(
            HostSaveReceipt {
                host: saved,
                credentials: created,
                cleanup,
            },
        )))
    }

    pub async fn recover_unknown_host_save(
        &self,
        recovery: &HostSaveRecoveryToken,
    ) -> AppResult<CredentialCleanupStatus> {
        let credentials = self
            .credentials
            .as_ref()
            .ok_or_else(|| AppError::unsupported("Saving the connection credential is unavailable"))?;
        let _readback = self.repository.load_host(&recovery.host_id).await?;

        let mut candidates = recovery.old_references.clone();
        candidates.extend(
            recovery
                .created
                .iter()
                .map(|credential| credential.reference.clone()),
        );
        Ok(self
            .cleanup_unreferenced_references(credentials, &recovery.host_id, &candidates)
            .await)
    }

    async fn remove_unpublished(
        &self,
        credentials: &CredentialService,
        host_id: &HostId,
        created: &[HostCredentialReceipt],
    ) -> CredentialCleanupStatus {
        if created.is_empty() {
            return CredentialCleanupStatus::Complete;
        }
        let references = created
            .iter()
            .map(|credential| credential.reference.clone())
            .collect::<Vec<_>>();
        self.cleanup_unreferenced_references(credentials, host_id, &references)
            .await
    }

    async fn cleanup_unreferenced_references(
        &self,
        credentials: &CredentialService,
        host_id: &HostId,
        candidates: &[CredentialRef],
    ) -> CredentialCleanupStatus {
        let mut unique = std::collections::HashSet::new();
        let candidates = candidates
            .iter()
            .filter(|reference| unique.insert(reference.as_str().to_owned()))
            .cloned()
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return CredentialCleanupStatus::Complete;
        }
        let mut remaining = 0;
        let mut valid = Vec::new();
        for reference in candidates {
            let belongs_to_host = CredentialReference::parse(reference.clone())
                .is_ok_and(|parsed| parsed.host_id() == host_id);
            if !belongs_to_host {
                remaining += 1;
            } else {
                valid.push(reference);
            }
        }
        let cleanup = self
            .cleanup_credential_candidates(
                credentials,
                &valid,
                ReferencedCredentialBehavior::Preserve,
            )
            .await;
        add_deferred(cleanup, remaining)
    }

    async fn cleanup_old(
        &self,
        credentials: &CredentialService,
        old: &std::collections::HashSet<String>,
        current: &std::collections::HashSet<String>,
    ) -> CredentialCleanupStatus {
        let obsolete = old.difference(current).cloned().collect::<Vec<_>>();
        if obsolete.is_empty() {
            return CredentialCleanupStatus::Complete;
        }
        let mut remaining = 0;
        let mut valid = Vec::new();
        for reference in obsolete {
            let Ok(reference) = CredentialRef::new(reference) else {
                remaining += 1;
                continue;
            };
            if CredentialReference::parse(reference.clone()).is_err() {
                remaining += 1;
            } else {
                valid.push(reference);
            }
        }
        let cleanup = self
            .cleanup_credential_candidates(credentials, &valid, ReferencedCredentialBehavior::Defer)
            .await;
        add_deferred(cleanup, remaining)
    }

    async fn cleanup_credential_candidates(
        &self,
        credentials: &CredentialService,
        candidates: &[CredentialRef],
        behavior: ReferencedCredentialBehavior,
    ) -> CredentialCleanupStatus {
        if candidates.is_empty() {
            return CredentialCleanupStatus::Complete;
        }
        if let Some(cleanup) = self.credential_cleanup.as_ref() {
            return cleanup.cleanup(candidates, behavior).await.unwrap_or(
                CredentialCleanupStatus::Deferred {
                    remaining: candidates.len(),
                },
            );
        }
        let referenced = match self.repository.credential_reference_coverage().await {
            Ok(coverage) => coverage.into_reference_set(),
            Err(_) => None,
        };
        let Some(referenced) = referenced else {
            return CredentialCleanupStatus::Deferred {
                remaining: candidates.len(),
            };
        };
        let mut remaining = 0;
        for reference in candidates {
            if referenced.contains(reference.as_str()) {
                if behavior == ReferencedCredentialBehavior::Defer {
                    remaining += 1;
                }
            } else if credentials.remove(reference).await.is_err() {
                remaining += 1;
            }
        }
        add_deferred(CredentialCleanupStatus::Complete, remaining)
    }

    pub async fn load_groups(&self) -> AppResult<HostGroupSnapshot> {
        self.repository.load_groups().await
    }

    pub async fn save_group(
        &self,
        mut draft: HostGroupDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<HostGroupSnapshot> {
        let name = draft.name.trim();
        if name.is_empty() || name.chars().any(char::is_control) || name.chars().count() > 64 {
            return Err(AppError::invalid("The group name must be 1 to 64 visible characters"));
        }
        draft.name = name.to_owned();
        if draft.icon.as_deref().is_some_and(|icon| !valid_icon_name(icon)) {
            return Err(AppError::invalid("The group icon is invalid"));
        }
        if let Some(id) = draft.id.as_deref() {
            if !is_safe_group_id(id) {
                return Err(AppError::invalid("The group identifier is invalid"));
            }
        } else {
            draft.id = Some(Uuid::new_v4().to_string());
        }
        self.repository.ensure_host_writable().await?;
        self.repository.save_group(draft, expected_revision).await
    }

    pub async fn delete_group(
        &self,
        group_id: String,
        destination_group_id: Option<String>,
        expected_group_revision: ConfigRevision,
    ) -> AppResult<HostGroupDeletionReceipt> {
        if !is_safe_group_id(&group_id) {
            return Err(AppError::invalid("The group identifier is invalid"));
        }
        if destination_group_id
            .as_deref()
            .is_some_and(|destination| !is_safe_group_id(destination))
        {
            return Err(AppError::invalid("The target group identifier is invalid"));
        }
        if destination_group_id.as_deref() == Some(group_id.as_str()) {
            return Err(AppError::invalid("Hosts cannot be moved to the group that is being deleted"));
        }

        self.repository.ensure_host_writable().await?;
        let groups = self.repository.load_groups().await?;
        if groups.revision.as_ref() != Some(&expected_group_revision) {
            return Err(AppError::conflict("The host group changed; refresh before deleting it"));
        }
        if !groups.groups.iter().any(|group| group.id == group_id) {
            return Err(AppError::not_found("The host group does not exist"));
        }
        if destination_group_id
            .as_ref()
            .is_some_and(|destination| !groups.groups.iter().any(|group| &group.id == destination))
        {
            return Err(AppError::not_found("The target group for moving the host does not exist"));
        }

        let mut expected_hosts = self
            .repository
            .list_hosts()
            .await?
            .into_iter()
            .map(|host| HostDocumentRevision {
                host_id: host.id,
                revision: host.revision,
            })
            .collect::<Vec<_>>();
        expected_hosts.extend(
            self.repository
                .list_local_hosts()
                .await?
                .into_iter()
                .map(|host| HostDocumentRevision {
                    host_id: host.id,
                    revision: host.revision,
                }),
        );
        self.repository
            .delete_group_and_reassign(
                group_id,
                destination_group_id,
                expected_group_revision,
                expected_hosts,
            )
            .await
    }

    pub async fn delete_group_and_hosts(
        &self,
        group_id: String,
        expected_group_revision: ConfigRevision,
    ) -> AppResult<HostGroupCascadeDeletionReceipt> {
        if !is_safe_group_id(&group_id) {
            return Err(AppError::invalid("The group identifier is invalid"));
        }

        let _gate = self.local_host_gate.lock().await;
        self.repository.ensure_host_writable().await?;
        let groups = self.repository.load_groups().await?;
        if groups.revision.as_ref() != Some(&expected_group_revision) {
            return Err(AppError::conflict("The host group changed; refresh before deleting it"));
        }
        if !groups.groups.iter().any(|group| group.id == group_id) {
            return Err(AppError::not_found("The host group does not exist"));
        }

        let catalog = self.repository.list_catalog().await?;
        let mut expected_hosts = catalog
            .hosts
            .into_iter()
            .map(|host| HostDocumentRevision {
                host_id: host.id,
                revision: host.revision,
            })
            .collect::<Vec<_>>();
        expected_hosts.extend(
            catalog
                .local_hosts
                .into_iter()
                .map(|host| HostDocumentRevision {
                    host_id: host.id,
                    revision: host.revision,
                }),
        );

        let snapshot = self
            .repository
            .delete_group_and_hosts(group_id, expected_group_revision, expected_hosts)
            .await?;

        let deleted_refs = snapshot
            .deleted_credential_references
            .into_iter()
            .map(|reference| reference.as_str().to_owned())
            .collect::<std::collections::HashSet<_>>();
        let mut credential_cleanup = if deleted_refs.is_empty() {
            CredentialCleanupStatus::Complete
        } else if let Some(credentials) = self.credentials.as_ref() {
            self.cleanup_old(
                credentials,
                &deleted_refs,
                &std::collections::HashSet::new(),
            )
            .await
        } else {
            CredentialCleanupStatus::Deferred {
                remaining: deleted_refs.len(),
            }
        };
        if snapshot.has_unproven_credentials {
            credential_cleanup = add_deferred(credential_cleanup, 1);
        }

        Ok(HostGroupCascadeDeletionReceipt {
            groups: snapshot.groups,
            deleted_hosts: snapshot.deleted_hosts,
            credential_cleanup,
        })
    }
}

async fn resolve_password_secret(
    resolver: &dyn CredentialResolver,
    reference: &CredentialRef,
    cancel: &CancellationToken,
) -> AppResult<Zeroizing<String>> {
    match resolver.resolve(reference, cancel).await? {
        ResolvedCredential::Password(secret) => Ok(secret),
        _ => Err(AppError::configuration_corrupt("The password credential type is invalid")),
    }
}

async fn resolve_passphrase_secret(
    resolver: &dyn CredentialResolver,
    reference: &CredentialRef,
    cancel: &CancellationToken,
) -> AppResult<Zeroizing<String>> {
    match resolver.resolve(reference, cancel).await? {
        ResolvedCredential::KeyPassphrase(secret) => Ok(secret),
        _ => Err(AppError::configuration_corrupt("The private key passphrase type is invalid")),
    }
}

async fn resolve_private_key_secret(
    resolver: &dyn CredentialResolver,
    reference: &CredentialRef,
    cancel: &CancellationToken,
) -> AppResult<Zeroizing<String>> {
    match resolver.resolve(reference, cancel).await? {
        ResolvedCredential::PrivateKey(bytes) => {
            let text = std::str::from_utf8(bytes.as_slice())
                .map(str::to_owned)
                .map_err(|_| AppError::configuration_corrupt("The private key credential is not valid text"));
            let mut raw = bytes;
            raw.zeroize();
            text.map(Zeroizing::new)
        }
        _ => Err(AppError::configuration_corrupt("The private key credential type is invalid")),
    }
}

fn authentication_without_credentials(
    authentication: Option<SshAuthentication>,
) -> Option<SshAuthentication> {
    match authentication {
        Some(SshAuthentication::Password { .. }) => None,
        Some(SshAuthentication::PrivateKey { path, .. }) => Some(SshAuthentication::PrivateKey {
            path,
            secret: None,
            passphrase: None,
        }),
        Some(SshAuthentication::Agent) => Some(SshAuthentication::Agent),
        Some(SshAuthentication::NoAuth) => Some(SshAuthentication::NoAuth),
        None => None,
    }
}

fn normalize_protocol_host_options(draft: &mut HostDraft) {
    if draft.protocol == RemoteProtocol::Sftp {
        draft.sftp_options.enabled = true;
    } else if draft.protocol == RemoteProtocol::Ssh
        && !draft.sftp_options.enabled
        && !sftp_options_are_valid(&draft.sftp_options)
    {
        draft.sftp_options = HostSftpOptions {
            enabled: false,
            ..HostSftpOptions::default()
        };
    }
    if draft.protocol != RemoteProtocol::Ssh && !terminal_options_are_valid(&draft.terminal_options)
    {
        draft.terminal_options = HostTerminalOptions::default();
    }
}

fn sftp_options_are_valid(options: &HostSftpOptions) -> bool {
    options.local_start_directory.as_ref().is_none_or(|path| {
        path.to_str().is_some_and(|value| {
            !value.trim().is_empty() && !value.chars().any(char::is_control) && path.is_absolute()
        })
    }) && options
        .remote_start_directory
        .as_deref()
        .is_none_or(valid_remote_start_directory)
        && options
            .concurrency
            .is_none_or(|concurrency| (1..=8).contains(&concurrency))
}

fn terminal_options_are_valid(options: &HostTerminalOptions) -> bool {
    options.term.as_ref().is_none_or(|term| {
        !term.trim().is_empty()
            && term.trim() == term
            && term.len() <= 128
            && !term
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
    }) && options
        .initial_working_directory
        .as_ref()
        .is_none_or(|directory| {
            !directory.trim().is_empty() && !directory.chars().any(char::is_control)
        })
}

fn validate_host_draft(draft: &HostDraft) -> AppResult<()> {
    if draft.name.trim().is_empty()
        || draft.name.chars().any(char::is_control)
        || draft.name.chars().count() > 128
    {
        return Err(AppError::invalid("The host name must be 1 to 128 visible characters"));
    }
    if draft
        .note
        .as_deref()
        .is_some_and(|note| !host_note_is_valid(note))
    {
        return Err(AppError::invalid(
            "Host notes cannot exceed 4096 characters or contain unsupported control characters",
        ));
    }
    if draft.endpoint.host.trim().is_empty()
        || draft.endpoint.host.chars().any(char::is_control)
        || (draft.endpoint.port == 0 && draft.protocol != RemoteProtocol::Serial)
    {
        return Err(AppError::invalid("The host address is required, and network protocols need a non-zero port"));
    }
    if draft.authentication_mode == HostAuthenticationMode::NoAuth
        && !matches!(draft.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp)
    {
        return Err(AppError::invalid("Only SSH and SFTP support sign-in without authentication"));
    }
    match draft.protocol {
        RemoteProtocol::Ssh | RemoteProtocol::Sftp
            if draft.endpoint.username.trim().is_empty()
                || draft.endpoint.username.chars().any(char::is_control) =>
        {
            return Err(AppError::invalid("This protocol needs a valid username"));
        }
        RemoteProtocol::Serial if draft.serial.is_none() => {
            return Err(AppError::invalid("A serial connection needs complete serial parameters"));
        }
        RemoteProtocol::Serial
            if draft.serial.as_ref().is_some_and(|serial| {
                serial.device.to_str().is_none_or(|device| {
                    device.trim() != device || device != draft.endpoint.host.as_str()
                }) || draft.endpoint.port != 0
                    || !draft.endpoint.username.is_empty()
            }) =>
        {
            return Err(AppError::invalid(
                "The serial endpoint must come from the device path and contain no network port or username",
            ));
        }
        RemoteProtocol::Serial
            if draft
                .serial
                .as_ref()
                .is_some_and(|serial| serial.baud_rate == 0) =>
        {
            return Err(AppError::invalid("The serial baud rate must be greater than zero"));
        }
        RemoteProtocol::Ssh | RemoteProtocol::Sftp => {
            match (draft.authentication_mode, draft.authentication.as_ref()) {
                (HostAuthenticationMode::Agent, None | Some(SshAuthentication::Agent))
                | (
                    HostAuthenticationMode::Password,
                    None | Some(SshAuthentication::Password { .. }),
                )
                | (
                    HostAuthenticationMode::PrivateKey,
                    None | Some(SshAuthentication::PrivateKey { .. }),
                )
                | (HostAuthenticationMode::NoAuth, None | Some(SshAuthentication::NoAuth)) => {}
                _ => return Err(AppError::invalid("The host authentication mode does not match the credential fields")),
            }
        }
        RemoteProtocol::Telnet | RemoteProtocol::Serial
            if draft.authentication.is_some() =>
        {
            return Err(AppError::invalid("This protocol does not accept saved connection credentials"));
        }
        _ => {}
    }
    if !(1_000..=600_000).contains(&draft.connect_timeout_ms)
        || !draft.connect_timeout_ms.is_multiple_of(1000)
        || draft.keepalive_interval_ms.is_some_and(|interval| {
            !(1_000..=600_000).contains(&interval) || !interval.is_multiple_of(1000)
        })
    {
        return Err(AppError::invalid(
            "SSH timeout and keepalive must be between 1 and 600 seconds",
        ));
    }
    if draft.alive_check.is_some_and(|check| {
        draft.protocol == RemoteProtocol::Serial
            || !AliveCheck::INTERVAL_SECONDS.contains(&check.interval_seconds)
    }) {
        return Err(AppError::invalid("The alive check of the host is invalid"));
    }
    if draft.protocol == RemoteProtocol::Ssh && !terminal_options_are_valid(&draft.terminal_options)
    {
        return Err(AppError::invalid("The SSH terminal type or default directory is invalid"));
    }
    if HostSftpOptions::enabled_for(draft.protocol, draft.sftp_options.enabled)
        && !sftp_options_are_valid(&draft.sftp_options)
    {
        return Err(AppError::invalid("The SFTP start directory or host concurrency is invalid"));
    }
    if draft.icon.as_deref().is_some_and(|icon| !valid_icon_name(icon)) {
        return Err(AppError::invalid("The host icon is invalid"));
    }
    if draft
        .tags
        .iter()
        .any(|tag| tag.chars().any(char::is_control))
    {
        return Err(AppError::invalid("Host tags cannot contain control characters"));
    }
    if draft
        .tags
        .iter()
        .any(|tag| is_reserved_serial_host_tag(tag))
    {
        return Err(AppError::invalid(
            "Serial parameters belong in the serial settings, not in the host tags",
        ));
    }
    Ok(())
}

/// Lucide names have lowercase letters, digits and dashes only.
fn valid_icon_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub(super) fn valid_remote_start_directory(path: &str) -> bool {
    path.starts_with('/')
        && !path.contains('\\')
        && !path.chars().any(char::is_control)
        && path.split('/').all(|segment| segment != "..")
}

pub fn is_reserved_serial_host_tag(tag: &str) -> bool {
    let key = tag.split_once(':').map_or(tag, |(key, _)| key).trim();
    [
        "serial",
        "serial-port",
        "serial-baud",
        "serial-data-bits",
        "serial-stop-bits",
        "serial-parity",
        "serial-flow",
    ]
    .iter()
    .any(|reserved| key.eq_ignore_ascii_case(reserved))
}

fn is_safe_group_id(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

impl HostCredentialChange {
    fn slot(&self) -> HostCredentialSlot {
        match self {
            Self::Replace { slot, .. } | Self::Clear { slot } => *slot,
        }
    }
}

fn credential_components(
    draft: &HostDraft,
    slot: HostCredentialSlot,
) -> AppResult<(CredentialKind, CredentialMaterial, String)> {
    let (kind, material, base_scope, mode) = match slot {
        HostCredentialSlot::TargetPassword => (
            "ssh-host",
            CredentialMaterial::Password,
            "target".to_owned(),
            draft.authentication_mode,
        ),
        HostCredentialSlot::TargetPrivateKey => (
            "ssh-host",
            CredentialMaterial::PrivateKey,
            "target".to_owned(),
            draft.authentication_mode,
        ),
        HostCredentialSlot::TargetKeyPassphrase => (
            "ssh-host",
            CredentialMaterial::KeyPassphrase,
            "target".to_owned(),
            draft.authentication_mode,
        ),
    };
    let valid_target = match slot {
        _ => matches!(draft.protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp),
    };
    if !valid_target {
        return Err(AppError::invalid("The credential fields do not match the connection protocol"));
    }
    let mode_matches = match material {
        CredentialMaterial::Password => mode == HostAuthenticationMode::Password,
        CredentialMaterial::PrivateKey | CredentialMaterial::KeyPassphrase => {
            mode == HostAuthenticationMode::PrivateKey
        }
    };
    if !mode_matches {
        return Err(AppError::invalid("The credential fields do not match the authentication mode"));
    }
    let kind = CredentialKind::parse(kind).map_err(|_| AppError::invalid("The credential type is invalid"))?;
    Ok((kind, material, base_scope))
}

fn unique_scope(base_scope: &str) -> AppResult<CredentialScope> {
    CredentialScope::parse(&format!("{base_scope}-{}", Uuid::new_v4().simple()))
        .map_err(|_| AppError::invalid("A credential reference scope could not be generated"))
}

fn apply_credential_reference(
    draft: &mut HostDraft,
    slot: HostCredentialSlot,
    reference: Option<CredentialRef>,
) -> AppResult<()> {
    match slot {
        HostCredentialSlot::TargetPassword => {
            if draft.authentication_mode != HostAuthenticationMode::Password {
                return Err(AppError::invalid("The credential fields do not match the authentication mode"));
            }
            draft.authentication = reference.map(|secret| SshAuthentication::Password { secret });
        }
        HostCredentialSlot::TargetPrivateKey | HostCredentialSlot::TargetKeyPassphrase => {
            if draft.authentication_mode != HostAuthenticationMode::PrivateKey {
                return Err(AppError::invalid("The credential fields do not match the authentication mode"));
            }
            let auth = draft.authentication.take();
            let (path, secret, passphrase) = match auth {
                Some(SshAuthentication::PrivateKey {
                    path,
                    secret,
                    passphrase,
                }) => (path, secret, passphrase),
                None => (None, None, None),
                _ => return Err(AppError::invalid("The private key credential fields do not match the authentication mode")),
            };
            let (secret, passphrase) = match slot {
                HostCredentialSlot::TargetPrivateKey => (reference, passphrase),
                HostCredentialSlot::TargetKeyPassphrase => (secret, reference),
                _ => (secret, passphrase),
            };
            draft.authentication = Some(SshAuthentication::PrivateKey {
                path,
                secret,
                passphrase,
            });
        }
    }
    Ok(())
}

pub fn collect_managed_host_credential_references(host: &ManagedHost) -> Vec<CredentialRef> {
    collect_host_references(host)
        .into_iter()
        .filter_map(|reference| CredentialRef::new(reference).ok())
        .collect()
}

fn collect_host_references(host: &ManagedHost) -> std::collections::HashSet<String> {
    let mut references = std::collections::HashSet::new();
    add_authentication_references(&mut references, &host.authentication);
    references
}

fn add_authentication_references(
    references: &mut std::collections::HashSet<String>,
    authentication: &Option<SshAuthentication>,
) {
    match authentication {
        Some(SshAuthentication::Password { secret }) => {
            references.insert(secret.as_str().to_owned());
        }
        Some(SshAuthentication::PrivateKey {
            secret, passphrase, ..
        }) => {
            references.extend(secret.iter().map(|reference| reference.as_str().to_owned()));
            references.extend(
                passphrase
                    .iter()
                    .map(|reference| reference.as_str().to_owned()),
            );
        }
        Some(SshAuthentication::Agent) | Some(SshAuthentication::NoAuth) | None => {}
    }
}
