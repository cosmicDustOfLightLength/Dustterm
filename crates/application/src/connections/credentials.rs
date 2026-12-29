//! Ports for saving credentials and managing the vault key.

use std::{time::Duration, path::PathBuf, sync::Arc};

use async_trait::async_trait;
use dustterm_domain::{
    connections::{
        CredentialRef,
        credentials::{CredentialKind, CredentialMaterial, CredentialReference, CredentialScope},
    },
    identity::HostId,
};
use zeroize::Zeroizing;

use crate::{AppError, AppResult};
use crate::preferences::settings::VaultSettings;

pub struct SaveCredentialRequest {
    pub kind: CredentialKind,
    pub host_id: HostId,
    pub scope: CredentialScope,
    pub material: CredentialMaterial,
    pub secret: SecretValue,
}

#[derive(Clone, Eq, PartialEq)]
pub struct CredentialSaveReceipt {
    pub reference: CredentialRef,
    pub entry_id: String,
    pub kind: String,
    pub key_id: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CredentialVaultSaveMetadata {
    pub entry_id: String,
    pub kind: String,
    pub key_id: String,
    pub updated_at: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CredentialPresence {
    Saved,
    Missing,
}

pub struct SecretValue(Zeroizing<String>);

pub struct VaultKeyDocument(Zeroizing<String>);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaultKeyOperationReceipt {
    pub key_id: String,
    pub dry_run: bool,
    pub entry_count: usize,
    pub backup_created: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultRecoveryReason {
    InvalidKey,
    InvalidVault,
    KeyMismatch,
    PairTransaction,
    UnsafePath,
    StorageUnavailable,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum VaultKeyAvailability {
    NotInitialized,
    Ready { key_id: String },
    Created { key_id: String },
    MissingForExistingVault,
    RecoveryRequired { reason: VaultRecoveryReason },
    /// Protected, and nobody has given the password or used the security key yet.
    Locked,
}

/// Extra protection of the vault key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultProtection {
    Off {
        /// Whether this system can use a security key.
        security_key: bool,
    },
    On {
        method: ProtectionMethod,
        unlocked: bool,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProtectionMethod {
    /// A FIDO2 key such as a YubiKey.
    SecurityKey,
    MasterPassword,
}

pub enum NewProtection {
    SecurityKey,
    MasterPassword(SecretValue),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultKeyExportMode {
    CreateNew,
    ReplaceExisting,
}

#[async_trait]
pub trait CredentialVaultRepository: Send + Sync + 'static {
    async fn save(
        &self,
        reference: CredentialReference,
        secret: Zeroizing<String>,
    ) -> AppResult<CredentialVaultSaveMetadata>;

    async fn contains(&self, reference: &CredentialRef) -> AppResult<bool>;

    async fn remove(&self, reference: &CredentialRef) -> AppResult<bool>;
}

#[async_trait]
pub trait VaultKeyRepository: Send + Sync + 'static {
    async fn availability(&self) -> AppResult<VaultKeyAvailability>;

    async fn ensure_key(&self) -> AppResult<VaultKeyAvailability>;

    async fn create_key(&self) -> AppResult<VaultKeyOperationReceipt>;

    async fn read_key(&self) -> AppResult<VaultKeyDocument>;

    async fn export_key(&self) -> AppResult<VaultKeyDocument>;

    async fn export_key_to_path(
        &self,
        path: PathBuf,
        mode: VaultKeyExportMode,
    ) -> AppResult<VaultKeyOperationReceipt>;

    async fn save_key(&self, document: VaultKeyDocument) -> AppResult<VaultKeyOperationReceipt>;

    async fn import_key(
        &self,
        document: VaultKeyDocument,
        dry_run: bool,
    ) -> AppResult<VaultKeyOperationReceipt>;

    async fn import_key_from_path(
        &self,
        path: PathBuf,
        dry_run: bool,
    ) -> AppResult<VaultKeyOperationReceipt>;

    async fn restore_pair_from_paths(
        &self,
        key_path: PathBuf,
        vault_path: PathBuf,
        dry_run: bool,
    ) -> AppResult<VaultKeyOperationReceipt>;

    async fn rotate_key(&self, dry_run: bool) -> AppResult<VaultKeyOperationReceipt>;

    async fn protection(&self) -> AppResult<VaultProtection>;

    /// When the open vault locks itself.
    fn set_lock_settings(&self, _settings: VaultSettings) {}

    /// Tells each time the vault may have been opened, locked, protected or left without protection.
    fn lock_changes(&self) -> Option<tokio::sync::watch::Receiver<()>> {
        None
    }

    /// How long the open vault stays open without use: `Duration::MAX` means until the program
    /// closes, `None` that it is locked.
    fn time_to_lock(&self) -> Option<Duration> {
        None
    }

    /// Encrypts everything with a new key and returns the recovery code, which is not stored
    /// anywhere. A new master password may replace the old one.
    async fn protect(&self, protection: NewProtection) -> AppResult<SecretValue>;

    /// Back to the plain key file. Asks for the password or the security key if the vault is locked.
    async fn unprotect(&self) -> AppResult<()>;

    async fn unlock(&self) -> AppResult<()>;

    async fn unlock_with_code(&self, code: SecretValue) -> AppResult<()>;

    async fn lock(&self) -> AppResult<()>;
}

#[derive(Clone)]
pub struct CredentialService {
    repository: Arc<dyn CredentialVaultRepository>,
}

#[derive(Clone)]
pub struct VaultKeyManagementService {
    repository: Arc<dyn VaultKeyRepository>,
}

impl SecretValue {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    pub fn from_zeroizing(value: Zeroizing<String>) -> Self {
        Self(value)
    }

    pub fn into_zeroizing(self) -> Zeroizing<String> {
        self.0
    }
}

impl VaultKeyDocument {
    pub fn new(source: String) -> Self {
        Self(Zeroizing::new(source))
    }

    pub fn from_zeroizing(source: Zeroizing<String>) -> Self {
        Self(source)
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    pub fn into_zeroizing(self) -> Zeroizing<String> {
        self.0
    }
}

impl std::fmt::Debug for SecretValue {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecretValue([redacted])")
    }
}

impl std::fmt::Debug for CredentialSaveReceipt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("CredentialSaveReceipt([redacted])")
    }
}

impl std::fmt::Debug for VaultKeyDocument {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("VaultKeyDocument([redacted])")
    }
}

impl CredentialService {
    pub fn new(repository: Arc<dyn CredentialVaultRepository>) -> Self {
        Self { repository }
    }

    pub async fn save(&self, request: SaveCredentialRequest) -> AppResult<CredentialRef> {
        self.save_with_metadata(request)
            .await
            .map(|receipt| receipt.reference)
    }

    pub async fn save_with_metadata(
        &self,
        request: SaveCredentialRequest,
    ) -> AppResult<CredentialSaveReceipt> {
        let reference = CredentialReference::new(
            request.kind,
            request.host_id,
            request.scope,
            request.material,
        )
        .map_err(|_| AppError::invalid("The credential reference arguments are invalid"))?;
        let metadata = self
            .repository
            .save(reference.clone(), request.secret.into_zeroizing())
            .await?;
        Ok(CredentialSaveReceipt {
            reference: reference.reference().clone(),
            entry_id: metadata.entry_id,
            kind: metadata.kind,
            key_id: metadata.key_id,
            updated_at: metadata.updated_at,
        })
    }

    pub async fn inspect(&self, reference: &CredentialRef) -> AppResult<CredentialPresence> {
        CredentialReference::parse(reference.clone())
            .map_err(|_| AppError::invalid("The credential reference format is invalid"))?;
        if self.repository.contains(reference).await? {
            Ok(CredentialPresence::Saved)
        } else {
            Ok(CredentialPresence::Missing)
        }
    }

    pub async fn remove(&self, reference: &CredentialRef) -> AppResult<bool> {
        CredentialReference::parse(reference.clone())
            .map_err(|_| AppError::invalid("The credential reference format is invalid"))?;
        self.repository.remove(reference).await
    }
}

impl VaultKeyManagementService {
    pub fn new(repository: Arc<dyn VaultKeyRepository>) -> Self {
        Self { repository }
    }

    pub async fn availability(&self) -> AppResult<VaultKeyAvailability> {
        self.repository.availability().await
    }

    pub async fn read(&self) -> AppResult<VaultKeyDocument> {
        self.repository.read_key().await
    }

    pub async fn ensure(&self) -> AppResult<VaultKeyAvailability> {
        self.repository.ensure_key().await
    }

    pub async fn create(&self) -> AppResult<VaultKeyOperationReceipt> {
        self.repository.create_key().await
    }

    pub async fn export(&self) -> AppResult<VaultKeyDocument> {
        self.repository.export_key().await
    }

    pub async fn export_to_path(
        &self,
        path: PathBuf,
        mode: VaultKeyExportMode,
    ) -> AppResult<VaultKeyOperationReceipt> {
        self.repository.export_key_to_path(path, mode).await
    }

    pub async fn save(&self, document: VaultKeyDocument) -> AppResult<VaultKeyOperationReceipt> {
        self.repository.save_key(document).await
    }

    pub async fn import(
        &self,
        document: VaultKeyDocument,
        dry_run: bool,
    ) -> AppResult<VaultKeyOperationReceipt> {
        self.repository.import_key(document, dry_run).await
    }

    pub async fn import_from_path(
        &self,
        path: PathBuf,
        dry_run: bool,
    ) -> AppResult<VaultKeyOperationReceipt> {
        self.repository.import_key_from_path(path, dry_run).await
    }

    pub async fn restore_pair_from_paths(
        &self,
        key_path: PathBuf,
        vault_path: PathBuf,
        dry_run: bool,
    ) -> AppResult<VaultKeyOperationReceipt> {
        self.repository
            .restore_pair_from_paths(key_path, vault_path, dry_run)
            .await
    }

    pub async fn rotate(&self, dry_run: bool) -> AppResult<VaultKeyOperationReceipt> {
        self.repository.rotate_key(dry_run).await
    }

    pub fn set_lock_settings(&self, settings: VaultSettings) {
        self.repository.set_lock_settings(settings);
    }

    pub fn lock_changes(&self) -> Option<tokio::sync::watch::Receiver<()>> {
        self.repository.lock_changes()
    }

    pub fn time_to_lock(&self) -> Option<Duration> {
        self.repository.time_to_lock()
    }

    pub async fn protection(&self) -> AppResult<VaultProtection> {
        self.repository.protection().await
    }

    pub async fn protect(&self, protection: NewProtection) -> AppResult<SecretValue> {
        self.repository.protect(protection).await
    }

    pub async fn unprotect(&self) -> AppResult<()> {
        self.repository.unprotect().await
    }

    pub async fn unlock(&self) -> AppResult<()> {
        self.repository.unlock().await
    }

    pub async fn unlock_with_code(&self, code: SecretValue) -> AppResult<()> {
        self.repository.unlock_with_code(code).await
    }

    pub async fn lock(&self) -> AppResult<()> {
        self.repository.lock().await
    }
}
