//! Stores credentials and hands them to connections.

use std::str;

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{
        CredentialResolver, ResolvedCredential,
        credentials::{CredentialVaultRepository, CredentialVaultSaveMetadata},
    },
};
use dustterm_domain::connections::{
    CredentialRef,
    credentials::{CredentialMaterial, CredentialReference},
};
use tokio::task;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::storage::StorageLock;

use super::{
    error::{VaultError, to_app_error},
    format::{self, VaultFile, VaultKeyFile},
    transaction::{self, PairUpdate, read_pair},
};

const MAX_SECRET_BYTES: usize = 4 * 1024 * 1024;

impl super::VaultStore {
    pub(super) fn save_sync(
        &self,
        reference: &CredentialReference,
        secret: &Zeroizing<String>,
    ) -> Result<CredentialVaultSaveMetadata, VaultError> {
        if secret.is_empty() || secret.len() > MAX_SECRET_BYTES {
            return Err(VaultError::InvalidData);
        }
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (key_source, vault_source) = read_pair(&self.storage)?;
        let mut key = match key_source.as_ref() {
            Some(source) => Some(self.load_key(source.as_slice())?),
            None if vault_source.is_none() => None,
            None => return Err(VaultError::MissingKey),
        };
        let mut vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        if let Some(key) = key.as_ref() {
            super::key_management::validate_key_against_vault(key, &vault)?;
        }
        let created_key = key.is_none();
        if created_key {
            key = Some(format::new_key()?);
        }
        let key = key.as_ref().ok_or(VaultError::MissingKey)?;
        let reference_text = reference.reference().as_str();
        let mut next_entry = format::encrypt(
            key,
            reference_text,
            reference.kind().as_str(),
            reference_text.as_bytes(),
            secret.as_bytes(),
        )?;
        if let Some(previous) = vault
            .entries
            .iter()
            .find(|entry| entry.id == reference_text)
        {
            next_entry.created_at.clone_from(&previous.created_at);
            vault.entries.retain(|entry| entry.id != reference_text);
        }
        let metadata = CredentialVaultSaveMetadata {
            entry_id: next_entry.id.clone(),
            kind: next_entry.kind.clone(),
            key_id: next_entry.key_id.clone(),
            updated_at: next_entry.updated_at.clone(),
        };
        vault.entries.push(next_entry);
        vault.entries.sort_by(|left, right| left.id.cmp(&right.id));
        let vault_source = format::encode_vault(&vault)?;
        let key_source = if created_key {
            Some(format::encode_key(key)?)
        } else {
            None
        };
        transaction::commit_pair_updates(
            &self.storage,
            PairUpdate {
                key: key_source.as_ref().map(|source| source.as_bytes()),
                vault: Some(vault_source.as_bytes()),
            },
        )?;
        Ok(metadata)
    }

    /// A locked vault can still be listed and entries can be deleted; there is nothing to check.
    fn check_key(&self, source: &[u8], vault: &VaultFile) -> Result<(), VaultError> {
        match self.load_key(source) {
            Ok(key) => super::key_management::validate_key_against_vault(&key, vault),
            Err(VaultError::Locked) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn contains_sync(&self, reference: &CredentialRef) -> Result<bool, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (key_source, vault_source) = read_pair(&self.storage)?;
        let vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        if let Some(source) = key_source.as_ref() {
            self.check_key(source.as_slice(), &vault)?;
        }
        Ok(vault
            .entries
            .iter()
            .any(|entry| entry.id == reference.as_str()))
    }

    pub(super) fn remove_sync(&self, reference: &CredentialRef) -> Result<bool, VaultError> {
        let guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        self.remove_with_storage_lock(&guard, reference)
    }

    pub(crate) fn remove_with_storage_lock(
        &self,
        _guard: &StorageLock<'_>,
        reference: &CredentialRef,
    ) -> Result<bool, VaultError> {
        transaction::recover_pending(&self.storage)?;
        let (key_source, vault_source) = read_pair(&self.storage)?;
        let mut vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        if let Some(source) = key_source.as_ref() {
            self.check_key(source.as_slice(), &vault)?;
        } else if !vault.entries.is_empty() {
            return Err(VaultError::MissingKey);
        }
        let old_count = vault.entries.len();
        vault.entries.retain(|entry| entry.id != reference.as_str());
        if vault.entries.len() == old_count {
            return Ok(false);
        }
        let source = format::encode_vault(&vault)?;
        transaction::commit_pair_updates(
            &self.storage,
            PairUpdate {
                key: None,
                vault: Some(source.as_bytes()),
            },
        )?;
        Ok(true)
    }

    pub(super) fn resolve_sync(
        &self,
        reference: &CredentialRef,
    ) -> Result<ResolvedCredential, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (key_source, vault_source) = read_pair(&self.storage)?;
        let key = self.load_key(
            key_source
                .as_ref()
                .map(|source| source.as_slice())
                .ok_or(VaultError::MissingKey)?,
        )?;
        let vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        super::key_management::validate_key_against_vault(&key, &vault)?;
        let entry = vault
            .entries
            .iter()
            .find(|entry| entry.id == reference.as_str())
            .ok_or(VaultError::MissingEntry)?;
        let parsed_reference =
            CredentialReference::parse(reference.clone()).map_err(|_| VaultError::InvalidData)?;
        let plaintext = format::decrypt(&key, entry, reference.as_str().as_bytes())?;
        match parsed_reference.material() {
            CredentialMaterial::Password => Ok(ResolvedCredential::Password(
                secret_bytes_to_string(plaintext.as_slice())?,
            )),
            CredentialMaterial::PrivateKey => Ok(ResolvedCredential::PrivateKey(plaintext)),
            CredentialMaterial::KeyPassphrase => Ok(ResolvedCredential::KeyPassphrase(
                secret_bytes_to_string(plaintext.as_slice())?,
            )),
        }
    }
}

#[async_trait]
impl CredentialVaultRepository for super::VaultStore {
    async fn save(
        &self,
        reference: CredentialReference,
        secret: Zeroizing<String>,
    ) -> AppResult<CredentialVaultSaveMetadata> {
        let store = self.clone();
        task::spawn_blocking(move || store.with_unlocked(|store| store.save_sync(&reference, &secret)))
            .await
            .map_err(|source| AppError::infrastructure_with_source("Saving the credential failed", source))?
            .map_err(|source| to_app_error("Saving the credential failed", source))
    }

    async fn contains(&self, reference: &CredentialRef) -> AppResult<bool> {
        let store = self.clone();
        let reference = reference.clone();
        task::spawn_blocking(move || store.contains_sync(&reference))
            .await
            .map_err(|source| AppError::infrastructure_with_source("Checking the credential state failed", source))?
            .map_err(|source| to_app_error("Checking the credential state failed", source))
    }

    async fn remove(&self, reference: &CredentialRef) -> AppResult<bool> {
        let store = self.clone();
        let reference = reference.clone();
        task::spawn_blocking(move || store.remove_sync(&reference))
            .await
            .map_err(|source| AppError::infrastructure_with_source("Deleting the credential failed", source))?
            .map_err(|source| to_app_error("Deleting the credential failed", source))
    }
}

#[async_trait]
impl CredentialResolver for super::VaultStore {
    async fn unlock(&self, cancel: &CancellationToken) -> AppResult<()> {
        let store = self.clone();
        let unlock = task::spawn_blocking(move || store.unlock_sync());
        tokio::select! {
            result = unlock => result
                .map_err(|source| AppError::infrastructure_with_source("Unlocking the password vault failed", source))?
                .map_err(|source| to_app_error("Unlocking the password vault failed", source)),
            () = cancel.cancelled() => Err(AppError::cancelled("Resolving the credential was cancelled")),
        }
    }

    async fn resolve(
        &self,
        reference: &CredentialRef,
        cancel: &CancellationToken,
    ) -> AppResult<ResolvedCredential> {
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Resolving the credential was cancelled"));
        }
        let store = self.clone();
        let reference = reference.clone();
        let resolved = task::spawn_blocking(move || store.with_unlocked(|store| store.resolve_sync(&reference)))
            .await
            .map_err(|source| AppError::infrastructure_with_source("Resolving the credential failed", source))?
            .map_err(|source| to_app_error("Resolving the credential failed", source))?;
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Resolving the credential was cancelled"));
        }
        Ok(resolved)
    }
}

pub(super) fn parse_key_bytes(source: &[u8]) -> Result<VaultKeyFile, VaultError> {
    let source = str::from_utf8(source).map_err(|_| VaultError::InvalidData)?;
    format::parse_key(source)
}

pub(super) fn parse_vault_bytes(source: Option<&[u8]>) -> Result<VaultFile, VaultError> {
    match source {
        Some(source) => {
            let source = str::from_utf8(source).map_err(|_| VaultError::InvalidData)?;
            format::parse_vault(source)
        }
        None => Ok(VaultFile {
            schema_version: format::VAULT_SCHEMA_VERSION,
            entries: Vec::new(),
        }),
    }
}

fn secret_bytes_to_string(bytes: &[u8]) -> Result<Zeroizing<String>, VaultError> {
    let text = str::from_utf8(bytes).map_err(|_| VaultError::InvalidData)?;
    Ok(Zeroizing::new(text.to_owned()))
}
