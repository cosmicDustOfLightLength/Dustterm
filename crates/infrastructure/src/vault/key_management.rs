//! Reads, imports, backs up and replaces the vault key.

use std::{time::Duration, fs, path::PathBuf, str};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    preferences::settings::VaultSettings,
    connections::credentials::{
        SecretValue, VaultKeyAvailability, VaultKeyDocument, VaultKeyExportMode,
        VaultKeyOperationReceipt, VaultKeyRepository, NewProtection, VaultProtection, VaultRecoveryReason,
    },
};
use tokio::task;
use zeroize::Zeroizing;

use super::{
    VaultStore,
    error::{VaultError, to_app_error},
    format::{self, VaultFile, VaultKeyFile},
    security_key::ProtectionState,
    store::{parse_key_bytes, parse_vault_bytes},
    transaction::{
        self, PairUpdate, create_legacy_backup, export_key_file, key_path, read_pair,
        read_pair_readonly, vault_path,
    },
};

const MAX_KEY_DOCUMENT_BYTES: u64 = 128 * 1024;
const MAX_VAULT_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;

impl VaultStore {
    async fn protection_call<T: Send + 'static>(
        &self,
        context: &'static str,
        work: impl FnOnce(&Self) -> Result<T, VaultError> + Send + 'static,
    ) -> AppResult<T> {
        let store = self.clone();
        task::spawn_blocking(move || work(&store))
            .await
            .map_err(|source| AppError::infrastructure_with_source(context, source))?
            .map_err(|source| to_app_error(context, source))
    }

    pub(super) fn availability_sync(&self) -> VaultKeyAvailability {
        let _guard = match self.storage.lock() {
            Ok(guard) => guard,
            Err(_) => {
                return VaultKeyAvailability::RecoveryRequired {
                    reason: VaultRecoveryReason::StorageUnavailable,
                };
            }
        };
        if let Err(error) = transaction::recover_pending(&self.storage) {
            return VaultKeyAvailability::RecoveryRequired {
                reason: recovery_reason(&error),
            };
        }
        let (key_source, vault_source) = match read_pair_readonly(&self.storage) {
            Ok(pair) => pair,
            Err(error) => {
                return VaultKeyAvailability::RecoveryRequired {
                    reason: recovery_reason(&error),
                };
            }
        };
        let key = match key_source.as_ref() {
            Some(source) => match self.load_key(source.as_slice()) {
                Ok(key) => Some(key),
                Err(VaultError::Locked) => return VaultKeyAvailability::Locked,
                Err(_) => {
                    return VaultKeyAvailability::RecoveryRequired {
                        reason: VaultRecoveryReason::InvalidKey,
                    };
                }
            },
            None if vault_source.is_some() => {
                if parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice())).is_err()
                {
                    return VaultKeyAvailability::RecoveryRequired {
                        reason: VaultRecoveryReason::InvalidVault,
                    };
                }
                return VaultKeyAvailability::MissingForExistingVault;
            }
            None => return VaultKeyAvailability::NotInitialized,
        };
        let vault = match parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice())) {
            Ok(vault) => vault,
            Err(_) => {
                return VaultKeyAvailability::RecoveryRequired {
                    reason: VaultRecoveryReason::InvalidVault,
                };
            }
        };
        let Some(key) = key else {
            return VaultKeyAvailability::NotInitialized;
        };
        if validate_key_against_vault(&key, &vault).is_err() {
            return VaultKeyAvailability::RecoveryRequired {
                reason: VaultRecoveryReason::KeyMismatch,
            };
        }
        VaultKeyAvailability::Ready { key_id: key.key_id }
    }

    pub(super) fn ensure_key_sync(&self) -> Result<VaultKeyAvailability, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        if let Err(error) = transaction::recover_pending(&self.storage) {
            return Ok(VaultKeyAvailability::RecoveryRequired {
                reason: recovery_reason(&error),
            });
        }
        let (key_source, vault_source) = match read_pair(&self.storage) {
            Ok(pair) => pair,
            Err(error) => {
                return Ok(VaultKeyAvailability::RecoveryRequired {
                    reason: recovery_reason(&error),
                });
            }
        };
        if let Some(source) = key_source.as_ref() {
            let key = match self.load_key(source.as_slice()) {
                Ok(key) => key,
                Err(VaultError::Locked) => return Ok(VaultKeyAvailability::Locked),
                Err(_) => {
                    return Ok(VaultKeyAvailability::RecoveryRequired {
                        reason: VaultRecoveryReason::InvalidKey,
                    });
                }
            };
            let vault =
                match parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice())) {
                    Ok(vault) => vault,
                    Err(_) => {
                        return Ok(VaultKeyAvailability::RecoveryRequired {
                            reason: VaultRecoveryReason::InvalidVault,
                        });
                    }
                };
            if validate_key_against_vault(&key, &vault).is_err() {
                return Ok(VaultKeyAvailability::RecoveryRequired {
                    reason: VaultRecoveryReason::KeyMismatch,
                });
            }
            return Ok(VaultKeyAvailability::Ready { key_id: key.key_id });
        }
        if vault_source.is_some() {
            if parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice())).is_err() {
                return Ok(VaultKeyAvailability::RecoveryRequired {
                    reason: VaultRecoveryReason::InvalidVault,
                });
            }
            return Ok(VaultKeyAvailability::MissingForExistingVault);
        }
        let key = format::new_key()?;
        let key_id = key.key_id.clone();
        let source = format::encode_key(&key)?;
        transaction::commit_pair_updates(
            &self.storage,
            PairUpdate {
                key: Some(source.as_bytes()),
                vault: None,
            },
        )?;
        Ok(VaultKeyAvailability::Created { key_id })
    }

    pub(super) fn create_key_sync(&self) -> Result<Option<VaultKeyOperationReceipt>, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (key_source, vault_source) = read_pair(&self.storage)?;
        if key_source.is_some() || vault_source.is_some() {
            return Ok(None);
        }
        let key = format::new_key()?;
        let key_id = key.key_id.clone();
        let source = format::encode_key(&key)?;
        transaction::commit_pair_updates(
            &self.storage,
            PairUpdate {
                key: Some(source.as_bytes()),
                vault: None,
            },
        )?;
        Ok(Some(VaultKeyOperationReceipt {
            key_id,
            dry_run: false,
            entry_count: 0,
            backup_created: false,
        }))
    }

    pub(super) fn read_key_sync(&self) -> Result<VaultKeyDocument, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (source, vault_source) = read_pair(&self.storage)?;
        let bytes = source.ok_or(VaultError::MissingKey)?;
        let text = str::from_utf8(bytes.as_slice()).map_err(|_| VaultError::InvalidData)?;
        let key = plain_key(bytes.as_slice())?;
        let vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        validate_key_against_vault(&key, &vault)?;
        Ok(VaultKeyDocument::from_zeroizing(Zeroizing::new(
            text.to_owned(),
        )))
    }

    pub(super) fn export_key_sync(&self) -> Result<VaultKeyDocument, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (source, vault_source) = read_pair(&self.storage)?;
        let bytes = source.ok_or(VaultError::MissingKey)?;
        let key = plain_key(bytes.as_slice())?;
        let vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        validate_key_against_vault(&key, &vault)?;
        Ok(VaultKeyDocument::from_zeroizing(format::encode_key(&key)?))
    }

    pub(super) fn export_key_to_path_sync(
        &self,
        path: PathBuf,
        mode: VaultKeyExportMode,
    ) -> Result<VaultKeyOperationReceipt, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (key_source, vault_source) = read_pair(&self.storage)?;
        let bytes = key_source.as_ref().ok_or(VaultError::MissingKey)?;
        let key = plain_key(bytes.as_slice())?;
        let vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        validate_key_against_vault(&key, &vault)?;
        let document = format::encode_key(&key)?;
        export_key_file(&path, document.as_bytes(), mode)?;
        Ok(VaultKeyOperationReceipt {
            key_id: key.key_id,
            dry_run: false,
            entry_count: vault.entries.len(),
            backup_created: false,
        })
    }

    pub(super) fn import_key_sync(
        &self,
        source: Zeroizing<String>,
        dry_run: bool,
    ) -> Result<VaultKeyOperationReceipt, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let next_key = format::parse_key(source.as_str())?;
        let (old_key_source, vault_source) = read_pair(&self.storage)?;
        let vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        if let Some(bytes) = old_key_source.as_ref()
            && VaultStore::is_protected(bytes.as_slice()).unwrap_or(false)
        {
            return Err(VaultError::Protected);
        }
        validate_key_against_vault(&next_key, &vault)?;
        let backup_created = !dry_run && old_key_source.is_some();
        if !dry_run {
            if let Some(bytes) = old_key_source.as_ref() {
                create_legacy_backup(&self.storage, &key_path(&self.storage), bytes.as_slice())?;
            }
            let normalized = format::encode_key(&next_key)?;
            transaction::commit_pair_updates(
                &self.storage,
                PairUpdate {
                    key: Some(normalized.as_bytes()),
                    vault: None,
                },
            )?;
        }
        Ok(VaultKeyOperationReceipt {
            key_id: next_key.key_id,
            dry_run,
            entry_count: vault.entries.len(),
            backup_created,
        })
    }

    pub(super) fn restore_pair_from_paths_sync(
        &self,
        key_path: PathBuf,
        vault_path: PathBuf,
        dry_run: bool,
    ) -> Result<VaultKeyOperationReceipt, VaultError> {
        let key_source = read_selected_file(&key_path, MAX_KEY_DOCUMENT_BYTES)?;
        let vault_source = read_selected_file(&vault_path, MAX_VAULT_DOCUMENT_BYTES)?;
        let key_text =
            str::from_utf8(key_source.as_slice()).map_err(|_| VaultError::InvalidData)?;
        let vault_text =
            str::from_utf8(vault_source.as_slice()).map_err(|_| VaultError::InvalidData)?;
        let key = format::parse_key(key_text)?;
        let vault = format::parse_vault(vault_text)?;
        validate_key_against_vault(&key, &vault)?;

        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (old_key, old_vault) = read_pair(&self.storage)?;
        let backup_created = !dry_run && (old_key.is_some() || old_vault.is_some());
        if !dry_run {
            if let Some(bytes) = old_key.as_ref() {
                create_legacy_backup(
                    &self.storage,
                    &super::transaction::key_path(&self.storage),
                    bytes.as_slice(),
                )?;
            }
            if let Some(bytes) = old_vault.as_ref() {
                create_legacy_backup(
                    &self.storage,
                    &super::transaction::vault_path(&self.storage),
                    bytes.as_slice(),
                )?;
            }
            transaction::commit_pair_updates(
                &self.storage,
                PairUpdate {
                    key: Some(key_source.as_slice()),
                    vault: Some(vault_source.as_slice()),
                },
            )?;
        }
        Ok(VaultKeyOperationReceipt {
            key_id: key.key_id,
            dry_run,
            entry_count: vault.entries.len(),
            backup_created,
        })
    }

    pub(super) fn rotate_key_sync(
        &self,
        dry_run: bool,
    ) -> Result<VaultKeyOperationReceipt, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (old_key_source, vault_source) = read_pair(&self.storage)?;
        let old_key = plain_key(
            old_key_source
                .as_ref()
                .map(|source| source.as_slice())
                .ok_or(VaultError::MissingKey)?,
        )?;
        let mut vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        let new_key = format::new_key()?;
        let next_entries = format::reencrypt(&old_key, &new_key, &vault)?;
        let entry_count = vault.entries.len();
        let key_id = new_key.key_id.clone();
        if !dry_run {
            if let Some(bytes) = old_key_source.as_ref() {
                create_legacy_backup(&self.storage, &key_path(&self.storage), bytes.as_slice())?;
            }
            if let Some(bytes) = vault_source.as_ref() {
                create_legacy_backup(&self.storage, &vault_path(&self.storage), bytes.as_slice())?;
            }
            vault.entries = next_entries;
            let key_text = format::encode_key(&new_key)?;
            let vault_text = format::encode_vault(&vault)?;
            transaction::commit_pair_updates(
                &self.storage,
                PairUpdate {
                    key: Some(key_text.as_bytes()),
                    vault: Some(vault_text.as_bytes()),
                },
            )?;
        }
        Ok(VaultKeyOperationReceipt {
            key_id,
            dry_run,
            entry_count,
            backup_created: !dry_run,
        })
    }
}

/// The key of an unprotected vault. A protected key is never shown, exported or replaced.
fn plain_key(source: &[u8]) -> Result<VaultKeyFile, VaultError> {
    if VaultStore::is_protected(source)? {
        return Err(VaultError::Protected);
    }
    parse_key_bytes(source)
}

#[async_trait]
impl VaultKeyRepository for VaultStore {
    async fn protection(&self) -> AppResult<VaultProtection> {
        self.protection_call("Checking the vault state failed", |store| {
            Ok(match store.protection_sync()? {
                ProtectionState::Off => VaultProtection::Off {
                    security_key: store.has_security_key(),
                },
                ProtectionState::On { method, unlocked } => {
                    VaultProtection::On { method, unlocked }
                }
            })
        })
        .await
    }

    fn set_lock_settings(&self, settings: VaultSettings) {
        self.set_lock_settings_sync(settings);
    }

    fn lock_changes(&self) -> Option<tokio::sync::watch::Receiver<()>> {
        Some(self.lock_changes_sync())
    }

    fn time_to_lock(&self) -> Option<Duration> {
        self.time_to_lock_sync()
    }

    async fn protect(&self, protection: NewProtection) -> AppResult<SecretValue> {
        self.protection_call("Protecting the vault failed", move |store| {
            let code = store.protect_sync(protection)?;
            store.protection_changed();
            Ok(SecretValue::from_zeroizing(code))
        })
        .await
    }

    async fn unprotect(&self) -> AppResult<()> {
        self.protection_call("Turning off the vault protection failed", |store| {
            store.with_unlocked(Self::unprotect_sync)?;
            store.protection_changed();
            Ok(())
        })
        .await
    }

    async fn unlock(&self) -> AppResult<()> {
        self.protection_call("Unlocking the key vault failed", Self::unlock_sync)
            .await
    }

    async fn unlock_with_code(&self, code: SecretValue) -> AppResult<()> {
        self.protection_call("Unlocking the key vault failed", move |store| {
            store.unlock_with_code_sync(&code.into_zeroizing())
        })
        .await
    }

    async fn lock(&self) -> AppResult<()> {
        self.lock_sync();
        Ok(())
    }

    async fn availability(&self) -> AppResult<VaultKeyAvailability> {
        let store = self.clone();
        task::spawn_blocking(move || store.availability_sync())
            .await
            .map_err(|source| AppError::infrastructure_with_source("Checking the vault state failed", source))
    }

    async fn ensure_key(&self) -> AppResult<VaultKeyAvailability> {
        let store = self.clone();
        task::spawn_blocking(move || store.ensure_key_sync())
            .await
            .map_err(|source| AppError::infrastructure_with_source("Initializing the vault failed", source))?
            .map_err(|source| to_app_error("Initializing the vault failed", source))
    }

    async fn create_key(&self) -> AppResult<VaultKeyOperationReceipt> {
        let store = self.clone();
        let receipt = task::spawn_blocking(move || store.create_key_sync())
            .await
            .map_err(|source| AppError::infrastructure_with_source("Creating the vault key file failed", source))?
            .map_err(|source| to_app_error("Creating the vault key file failed", source))?;
        receipt.ok_or_else(|| AppError::conflict("The vault key or ciphertext already exists"))
    }

    async fn read_key(&self) -> AppResult<VaultKeyDocument> {
        let store = self.clone();
        task::spawn_blocking(move || store.read_key_sync())
            .await
            .map_err(|source| AppError::infrastructure_with_source("Reading the vault key file failed", source))?
            .map_err(|source| to_app_error("Reading the vault key file failed", source))
    }

    async fn export_key(&self) -> AppResult<VaultKeyDocument> {
        let store = self.clone();
        task::spawn_blocking(move || store.export_key_sync())
            .await
            .map_err(|source| AppError::infrastructure_with_source("Exporting the vault key failed", source))?
            .map_err(|source| to_app_error("Exporting the vault key failed", source))
    }

    async fn export_key_to_path(
        &self,
        path: PathBuf,
        mode: VaultKeyExportMode,
    ) -> AppResult<VaultKeyOperationReceipt> {
        let store = self.clone();
        task::spawn_blocking(move || store.export_key_to_path_sync(path, mode))
            .await
            .map_err(|source| AppError::infrastructure_with_source("Exporting the vault key failed", source))?
            .map_err(|source| to_app_error("Exporting the vault key failed", source))
    }

    async fn save_key(&self, document: VaultKeyDocument) -> AppResult<VaultKeyOperationReceipt> {
        self.import_key(document, false).await
    }

    async fn import_key(
        &self,
        document: VaultKeyDocument,
        dry_run: bool,
    ) -> AppResult<VaultKeyOperationReceipt> {
        let store = self.clone();
        task::spawn_blocking(move || store.import_key_sync(document.into_zeroizing(), dry_run))
            .await
            .map_err(|source| AppError::infrastructure_with_source("Importing the vault key failed", source))?
            .map_err(|source| to_app_error("Importing the vault key failed", source))
    }

    async fn import_key_from_path(
        &self,
        path: PathBuf,
        dry_run: bool,
    ) -> AppResult<VaultKeyOperationReceipt> {
        let document = task::spawn_blocking(move || read_key_document(&path))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("Reading the vault key to import failed", source)
            })?
            .map_err(|source| to_app_error("Reading the vault key to import failed", source))?;
        self.import_key(document, dry_run).await
    }

    async fn restore_pair_from_paths(
        &self,
        key_path: PathBuf,
        vault_path: PathBuf,
        dry_run: bool,
    ) -> AppResult<VaultKeyOperationReceipt> {
        let store = self.clone();
        task::spawn_blocking(move || {
            store.restore_pair_from_paths_sync(key_path, vault_path, dry_run)
        })
        .await
        .map_err(|source| AppError::infrastructure_with_source("Recovering the vault file failed", source))?
        .map_err(|source| to_app_error("Recovering the vault file failed", source))
    }

    async fn rotate_key(&self, dry_run: bool) -> AppResult<VaultKeyOperationReceipt> {
        let store = self.clone();
        task::spawn_blocking(move || store.rotate_key_sync(dry_run))
            .await
            .map_err(|source| AppError::infrastructure_with_source("Rotating the vault key failed", source))?
            .map_err(|source| to_app_error("Rotating the vault key failed", source))
    }
}

pub(super) fn validate_key_against_vault(
    key: &VaultKeyFile,
    vault: &VaultFile,
) -> Result<(), VaultError> {
    for entry in &vault.entries {
        let aad = format::associated_data(entry)?;
        format::decrypt(key, entry, &aad)?;
    }
    Ok(())
}

fn read_key_document(path: &std::path::Path) -> Result<VaultKeyDocument, VaultError> {
    let source = read_selected_file(path, MAX_KEY_DOCUMENT_BYTES)?;
    let text = str::from_utf8(source.as_slice()).map_err(|_| VaultError::InvalidData)?;
    format::parse_key(text)?;
    Ok(VaultKeyDocument::from_zeroizing(Zeroizing::new(
        text.to_owned(),
    )))
}

fn read_selected_file(
    path: &std::path::Path,
    max_bytes: u64,
) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > max_bytes {
        return Err(
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                VaultError::UnsafePath
            } else {
                VaultError::InvalidData
            },
        );
    }
    let source = Zeroizing::new(fs::read(path)?);
    if source.len() as u64 > max_bytes {
        return Err(VaultError::InvalidData);
    }
    Ok(source)
}

fn recovery_reason(error: &VaultError) -> VaultRecoveryReason {
    match error {
        VaultError::InvalidData => VaultRecoveryReason::PairTransaction,
        VaultError::RecoveryRequired
        | VaultError::CommitNotCommitted(_)
        | VaultError::CommitOutcomeUnknown(_) => VaultRecoveryReason::PairTransaction,
        VaultError::UnsafePath => VaultRecoveryReason::UnsafePath,
        VaultError::KeyMismatch => VaultRecoveryReason::KeyMismatch,
        VaultError::MissingKey => VaultRecoveryReason::StorageUnavailable,
        VaultError::Io(_) | VaultError::LockUnavailable => VaultRecoveryReason::StorageUnavailable,
        VaultError::MissingEntry
        | VaultError::ExportTargetExists
        | VaultError::ExportTargetMissing
        | VaultError::Locked
        | VaultError::WrongUnlockSecret
        | VaultError::Protected
        | VaultError::PasswordNotGiven
        | VaultError::WeakPassword(_)
        | VaultError::SecurityKey(_) => VaultRecoveryReason::StorageUnavailable,
    }
}
