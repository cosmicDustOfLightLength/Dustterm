//! Recovery journal for the environment of local hosts.

use std::{fs, fs::OpenOptions, io, path::Path};

use dustterm_application::{
    AppError, AppResult, connections::management::LocalHostSaveRecoveryToken,
};
use dustterm_domain::{connections::CredentialRef, identity::HostId, preferences::ConfigRevision};
use serde::{Deserialize, Serialize};

use crate::storage::{AtomicCommitError, CommitMode, remove_file_with_parent_sync};

use super::{ConfigurationStore, atomic_replace, final_path_is_symlink};

const RECOVERY_PATH: &str = ".storage-transactions/local-host-environment.json";
const OPERATION_LOCK_PATH: &str = ".storage-transactions/local-host-operation.lock";
const MAX_RECOVERY_BYTES: u64 = 16 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RecoveryDocument {
    schema_version: u32,
    operation_id: String,
    host_id: String,
    baseline_revision: Option<String>,
    old_reference: Option<String>,
    new_reference: Option<String>,
}

impl ConfigurationStore {
    pub(crate) fn acquire_local_host_operation(&self) -> AppResult<fs::File> {
        let _lock = self.inner.storage.lock().map_err(|source| {
            AppError::infrastructure_with_source("Could not lock the local host operation directory", source)
        })?;
        ensure_recovery_directory(&self.inner.root)?;
        let path = self.inner.root.join(OPERATION_LOCK_PATH);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
                return Err(AppError::configuration_corrupt("The local host operation lock is invalid"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Checking the local host operation lock failed",
                    source,
                ));
            }
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|source| {
                AppError::infrastructure_with_source("Opening the local host operation lock failed", source)
            })?;
        if !file
            .metadata()
            .map_err(|source| {
                AppError::infrastructure_with_source("Checking the local host operation lock failed", source)
            })?
            .is_file()
            || final_path_is_symlink(&path).map_err(|source| {
                AppError::infrastructure_with_source("Checking the local host operation lock failed", source)
            })?
        {
            return Err(AppError::configuration_corrupt("The local host operation lock is invalid"));
        }
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(fs::TryLockError::WouldBlock) => {
                Err(AppError::conflict("A local host action is in progress; try again later"))
            }
            Err(fs::TryLockError::Error(source)) => Err(AppError::infrastructure_with_source(
                "Obtaining the local host operation lock failed",
                source,
            )),
        }
    }

    pub(crate) fn begin_local_host_recovery(
        &self,
        token: &LocalHostSaveRecoveryToken,
    ) -> AppResult<()> {
        self.ensure_writable()?;
        let _lock = self.inner.storage.lock().map_err(|source| {
            AppError::infrastructure_with_source("Could not lock the local host recovery record", source)
        })?;
        self.ensure_writable()?;
        self.ensure_configuration_transactions_absent()?;
        ensure_recovery_directory(&self.inner.root)?;
        let document = RecoveryDocument {
            schema_version: 1,
            operation_id: token.operation_id().to_owned(),
            host_id: token.host_id().as_str().to_owned(),
            baseline_revision: token
                .baseline_revision()
                .map(|revision| revision.as_str().to_owned()),
            old_reference: token
                .old_reference()
                .map(|reference| reference.as_str().to_owned()),
            new_reference: token
                .new_reference()
                .map(|reference| reference.as_str().to_owned()),
        };
        let bytes = serde_json::to_vec(&document)
            .map_err(|_| AppError::infrastructure("Could not encode the local host recovery record"))?;
        if bytes.len() as u64 > MAX_RECOVERY_BYTES {
            return Err(AppError::invalid("The local host recovery record exceeds the limit"));
        }
        let path = self.inner.root.join(RECOVERY_PATH);
        atomic_replace(&self.inner.root, Path::new(RECOVERY_PATH), &bytes, || {
            match fs::symlink_metadata(&path) {
                Ok(_) => Err(AppError::conflict("The previous local host action must be recovered first")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(CommitMode::CreateNew),
                Err(source) => Err(AppError::infrastructure_with_source(
                    "Checking the local host recovery record failed",
                    source,
                )),
            }
        })
    }

    pub(crate) fn pending_local_host_recovery(
        &self,
    ) -> AppResult<Option<LocalHostSaveRecoveryToken>> {
        let _lock = self.inner.storage.lock().map_err(|source| {
            AppError::infrastructure_with_source("Could not lock the local host recovery record", source)
        })?;
        read_recovery_document(&self.inner.root)
    }

    pub(crate) fn finish_local_host_recovery(
        &self,
        token: &LocalHostSaveRecoveryToken,
    ) -> AppResult<()> {
        let _lock = self.inner.storage.lock().map_err(|source| {
            AppError::infrastructure_with_source("Could not lock the local host recovery record", source)
        })?;
        match read_recovery_document(&self.inner.root)? {
            None => return Ok(()),
            Some(current) if &current != token => {
                return Err(AppError::conflict("The local host recovery record changed"));
            }
            Some(_) => {}
        }
        let path = self.inner.root.join(RECOVERY_PATH);
        if final_path_is_symlink(&path).map_err(|source| {
            AppError::infrastructure_with_source("Checking the local host recovery record failed", source)
        })? {
            return Err(AppError::configuration_corrupt("The local host recovery record is invalid"));
        }
        match remove_file_with_parent_sync(&path) {
            Ok(()) => Ok(()),
            Err(AtomicCommitError::NotCommitted(source)) => Err(
                AppError::infrastructure_with_source("Cleaning up the local host recovery record failed", source),
            ),
            Err(AtomicCommitError::CommitUnknown(source)) => Err(
                AppError::outcome_unknown_with_source("The cleanup of the local host recovery record is unknown", source),
            ),
        }
    }
}

fn ensure_recovery_directory(root: &Path) -> AppResult<()> {
    let directory = root.join(".storage-transactions");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(AppError::configuration_corrupt("The configuration transaction directory is invalid"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(&directory).map_err(|source| {
                AppError::infrastructure_with_source("Creating the configuration transaction directory failed", source)
            })?;
        }
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Checking the configuration transaction directory failed",
                source,
            ));
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).map_err(|source| {
            AppError::infrastructure_with_source("Protecting the configuration transaction directory failed", source)
        })?;
    }
    Ok(())
}

fn read_recovery_document(root: &Path) -> AppResult<Option<LocalHostSaveRecoveryToken>> {
    let directory = root.join(".storage-transactions");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(AppError::configuration_corrupt("The configuration transaction directory is invalid"));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Checking the configuration transaction directory failed",
                source,
            ));
        }
    }
    let path = root.join(RECOVERY_PATH);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Checking the local host recovery record failed",
                source,
            ));
        }
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_RECOVERY_BYTES
    {
        return Err(AppError::configuration_corrupt("The local host recovery record is invalid"));
    }
    let bytes = fs::read(&path).map_err(|source| {
        AppError::infrastructure_with_source("Reading the local host recovery record failed", source)
    })?;
    if bytes.len() as u64 > MAX_RECOVERY_BYTES {
        return Err(AppError::configuration_corrupt("The local host recovery record is invalid"));
    }
    let document: RecoveryDocument = serde_json::from_slice(&bytes)
        .map_err(|_| AppError::configuration_corrupt("The local host recovery record is invalid"))?;
    if document.schema_version != 1 {
        return Err(AppError::configuration_corrupt("The local host recovery record version is invalid"));
    }
    let host_id = HostId::parse(&document.host_id)
        .map_err(|_| AppError::configuration_corrupt("The local host recovery target is invalid"))?;
    let old_reference = document
        .old_reference
        .map(CredentialRef::new)
        .transpose()
        .map_err(|_| AppError::configuration_corrupt("The local host recovery reference is invalid"))?;
    let new_reference = document
        .new_reference
        .map(CredentialRef::new)
        .transpose()
        .map_err(|_| AppError::configuration_corrupt("The local host recovery reference is invalid"))?;
    LocalHostSaveRecoveryToken::from_parts(
        document.operation_id,
        host_id,
        document.baseline_revision.map(ConfigRevision::from_sha256),
        old_reference,
        new_reference,
    )
    .map(Some)
    .map_err(|_| AppError::configuration_corrupt("The local host recovery record is invalid"))
}
