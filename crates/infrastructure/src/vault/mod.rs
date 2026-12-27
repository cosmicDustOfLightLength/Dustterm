//! Encrypted storage of credentials and its key.

mod error;
mod format;
mod key_management;
pub(crate) mod profile_migration;
mod security_key;
mod store;
mod transaction;

pub use error::VaultError;
pub use security_key::{KeySecret, SecurityKey, SecurityKeyError};

use std::sync::Arc;

use crate::storage::StorageCoordinator;

#[derive(Clone)]
pub struct VaultStore {
    pub(super) storage: StorageCoordinator,
    pub(super) lock: Arc<security_key::VaultLock>,
}

/// Files with keys or passwords must be readable only by their owner.
pub(crate) fn restrict_to_owner(path: &std::path::Path) -> dustterm_application::AppResult<()> {
    transaction::set_private_file_permissions(path)
        .map_err(|error| error::to_app_error("Protecting the copied password file failed", error))
}

impl VaultStore {
    pub fn open(storage: StorageCoordinator) -> Self {
        Self::with_security_key(storage, None)
    }

    /// `device` is asked when the vault key is protected by a security key.
    pub fn with_security_key(
        storage: StorageCoordinator,
        device: Option<Arc<dyn SecurityKey>>,
    ) -> Self {
        Self {
            storage,
            lock: Arc::new(security_key::VaultLock::with_device(device)),
        }
    }

    pub fn root(&self) -> &std::path::Path {
        self.storage.root()
    }
}
