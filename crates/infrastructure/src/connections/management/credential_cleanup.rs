//! Finds and removes credentials that no host uses.

use std::{ffi::OsStr, fs, io, path::Path};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::management::{
        CredentialCleanupStatus, HostCredentialCleanup, HostCredentialReferenceCoverage,
        ReferencedCredentialBehavior,
    },
};
use dustterm_domain::{connections::CredentialRef, identity::HostId, preferences::ConfigDocumentPath};
use tokio::task;

use crate::{configuration::ConfigurationStore, storage::StorageLock, vault::VaultStore};

use super::HostConfigurationRepository;

impl HostConfigurationRepository {
    pub(super) async fn scan_credential_reference_coverage(
        &self,
    ) -> AppResult<HostCredentialReferenceCoverage> {
        let repository = self.clone();
        task::spawn_blocking(move || {
            let storage = repository.store.storage_coordinator();
            let lock = storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the host credential directory", source)
            })?;
            repository.scan_credential_reference_coverage_locked(&lock)
        })
        .await
        .map_err(|source| AppError::infrastructure_with_source("Scanning the host credential references failed", source))?
    }

    fn scan_credential_reference_coverage_locked(
        &self,
        lock: &StorageLock<'_>,
    ) -> AppResult<HostCredentialReferenceCoverage> {
        self.store.ensure_host_documents_readable_locked(lock)?;
        let ids = enumerate_credential_host_ids(&self.root.join("hosts"))?;
        let mut revisions = Vec::with_capacity(ids.len());
        let mut remote_hosts = Vec::new();
        let mut additional_references = Vec::new();
        for id in &ids {
            let document = self
                .store
                .read_host_document_locked(lock, id.as_str())?
                .ok_or_else(|| AppError::conflict("The host directory changed while it was being read; refresh and try again"))?;
            self.store
                .validate_host_document(id.as_str(), &document.source)?;
            revisions.push(document.revision.clone());
            if Self::document_is_local(&document)? {
                additional_references
                    .extend(Self::decode_local_host(document, id)?.environment_ref);
            } else if !Self::document_is_supported(&document)? {
                return Ok(HostCredentialReferenceCoverage::Unproven);
            } else {
                remote_hosts.push(Self::decode_host(document, id)?);
            }
        }
        for (id, revision) in ids.iter().zip(revisions) {
            let current = self.store.read_host_document_locked(lock, id.as_str())?;
            if current.is_none_or(|document| document.revision != revision) {
                return Ok(HostCredentialReferenceCoverage::Unproven);
            }
        }
        if enumerate_credential_host_ids(&self.root.join("hosts"))? != ids {
            return Ok(HostCredentialReferenceCoverage::Unproven);
        }
        Ok(HostCredentialReferenceCoverage::Complete {
            remote_hosts,
            additional_references,
        })
    }
}

#[derive(Clone)]
pub struct AtomicHostCredentialCleanup {
    repository: HostConfigurationRepository,
    vault: VaultStore,
}

impl AtomicHostCredentialCleanup {
    pub fn new(store: ConfigurationStore) -> Self {
        Self {
            vault: VaultStore::open(store.storage_coordinator()),
            repository: HostConfigurationRepository::new(store),
        }
    }

    fn cleanup_locked(
        &self,
        candidates: &[CredentialRef],
        referenced: ReferencedCredentialBehavior,
    ) -> AppResult<CredentialCleanupStatus> {
        let storage = self.repository.store.storage_coordinator();
        let lock = storage.lock().map_err(|source| {
            AppError::infrastructure_with_source("Could not lock the host credential directory", source)
        })?;
        let coverage = self
            .repository
            .scan_credential_reference_coverage_locked(&lock)?;
        if matches!(coverage, HostCredentialReferenceCoverage::Unproven) {
            return Ok(CredentialCleanupStatus::Deferred {
                remaining: candidates.len(),
            });
        }
        let mut remaining = 0;
        for (index, reference) in candidates.iter().enumerate() {
            if coverage.contains_reference(reference) == Some(true) {
                if referenced == ReferencedCredentialBehavior::Defer {
                    remaining += 1;
                }
            } else if self
                .vault
                .remove_with_storage_lock(&lock, reference)
                .is_err()
            {
                remaining += candidates.len() - index;
                break;
            }
        }
        Ok(if remaining == 0 {
            CredentialCleanupStatus::Complete
        } else {
            CredentialCleanupStatus::Deferred { remaining }
        })
    }
}

#[async_trait]
impl HostCredentialCleanup for AtomicHostCredentialCleanup {
    async fn cleanup(
        &self,
        candidates: &[CredentialRef],
        referenced: ReferencedCredentialBehavior,
    ) -> AppResult<CredentialCleanupStatus> {
        if candidates.is_empty() {
            return Ok(CredentialCleanupStatus::Complete);
        }
        let count = candidates.len();
        let candidates = candidates.to_vec();
        let adapter = self.clone();
        Ok(
            match task::spawn_blocking(move || adapter.cleanup_locked(&candidates, referenced))
                .await
            {
                Ok(Ok(status)) => status,
                Ok(Err(_)) | Err(_) => CredentialCleanupStatus::Deferred { remaining: count },
            },
        )
    }
}

fn enumerate_credential_host_ids(directory: &Path) -> AppResult<Vec<HostId>> {
    match fs::symlink_metadata(directory) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => {}
        Ok(_) => return Err(AppError::configuration_corrupt("Host catalog")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Reading the host directory failed",
                source,
            ));
        }
    }
    let entries = fs::read_dir(directory)
        .map_err(|source| AppError::infrastructure_with_source("Reading the host directory failed", source))?;
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry
            .map_err(|source| AppError::infrastructure_with_source("Listing the host directory failed", source))?;
        let path = entry.path();
        if path.extension() != Some(OsStr::new("toml"))
            || entry.file_name() == OsStr::new("groups.toml")
        {
            continue;
        }
        let file_type = entry
            .file_type()
            .map_err(|source| AppError::infrastructure_with_source("Checking the host configuration failed", source))?;
        if !file_type.is_file() {
            return Err(AppError::configuration_corrupt("Host configuration"));
        }
        let id = path
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| AppError::configuration_corrupt("Host configuration identifier"))?;
        ConfigDocumentPath::Host(id.to_owned())
            .relative_path()
            .map_err(|_| AppError::configuration_corrupt("Host configuration identifier"))?;
        ids.push(HostId::parse(id).map_err(|_| AppError::configuration_corrupt("Host configuration identifier"))?);
    }
    ids.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    Ok(ids)
}
