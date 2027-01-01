//! Configuration files in `~/.dustterm` and recovery at startup.

use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use dustterm_application::configuration_changes::{
    ConfigurationChangeEvent, ConfigurationChangeRepository,
};
use dustterm_application::preferences::{
    CONFIG_GUIDE, CONFIG_GUIDE_REVISION, ConfigurationGuideStatus, ConfigurationRepository,
    ConfigurationValidationReport, ConfigurationValidationRepository, ConfigurationValidationScope,
    ProfileDraft, ProfileRepository, ProfileRevision, SettingsRepository, SettingsSnapshot,
    VersionedProfile, VersionedSettings,
};
use dustterm_application::{AppError, AppResult};
use dustterm_domain::preferences::{
    ConfigDocument, ConfigDocumentPath, ConfigRevision, ConfigurationIssue, ConfigurationIssueKind,
    ConfigurationMode, ConfigurationRecoveryState, TerminalProfile,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;
use tokio::task;

use crate::storage::{
    AtomicCommitError, CommitMode, StorageCoordinator, StorageLock, commit_staged_file,
};

mod host_group_transaction;
mod local_host_recovery;
mod profile_default_transaction;
mod settings;
mod validation;

pub(crate) use validation::is_builtin_host_type;

pub(crate) const CONFIG_GUIDE_MARKER_PREFIX: &str =
    "<!-- dustterm-generated-config-guide revision=";
/// The start of guides from versions up to 0.1.18.
const OLD_CONFIG_GUIDE_MARKER_PREFIX: &str = "<!-- kerminal-generated-config-guide revision=";

#[derive(Clone)]
pub struct ConfigurationStore {
    inner: Arc<ConfigurationStoreInner>,
}

struct ConfigurationStoreInner {
    root: PathBuf,
    recovery: RwLock<ConfigurationRecoveryState>,
    changes: broadcast::Sender<ConfigurationChangeEvent>,
    guide_status: ConfigurationGuideStatus,
    storage: StorageCoordinator,
}

#[derive(Debug)]
pub struct ConfigurationStoreInitError {
    source: io::Error,
}

impl ConfigurationStore {
    pub(crate) fn validate_host_source(id: &str, source: &str) -> AppResult<()> {
        validation::validate_document(&ConfigDocumentPath::Host(id.to_owned()), source)
            .map_err(|source| AppError::configuration_corrupt("Local host configuration").with_source(source))
    }

    pub(crate) fn validate_host_document(&self, id: &str, source: &str) -> AppResult<()> {
        validation::validate_document(
            &ConfigDocumentPath::Host(id.to_owned()),
            source,
        )
        .map_err(|source| AppError::configuration_corrupt("Host configuration").with_source(source))
    }

    pub fn initialize(root: impl AsRef<Path>) -> Result<Self, ConfigurationStoreInitError> {
        let root = root.as_ref().to_path_buf();
        let storage = StorageCoordinator::new(root.clone());
        Self::initialize_with_storage(root, storage)
    }

    pub fn initialize_with_storage(
        root: impl AsRef<Path>,
        storage: StorageCoordinator,
    ) -> Result<Self, ConfigurationStoreInitError> {
        let root = root.as_ref().to_path_buf();
        if storage.root() != root.as_path() {
            return Err(ConfigurationStoreInitError {
                source: io::Error::other("The root directories of the configuration store coordinator do not match"),
            });
        }
        fs::create_dir_all(&root).map_err(|source| ConfigurationStoreInitError { source })?;
        let guide_status = ensure_config_guide(&root, &storage);
        let profile_transaction_recovery =
            profile_default_transaction::recover_profile_default_transaction(&root, &storage);
        let host_group_transaction_recovery =
            host_group_transaction::recover_host_group_transaction(&root, &storage);
        let mut recovery =
            validation::inspect_startup_configuration(&root);
        if profile_transaction_recovery.is_err() {
            recovery.issues.push(unreadable_issue(
                ".storage-transactions/profile-default.json".to_owned(),
            ));
        }
        if host_group_transaction_recovery.is_err() {
            recovery.issues.push(unreadable_issue(
                ".storage-transactions/host-group.json".to_owned(),
            ));
        }
        if profile_transaction_recovery.is_err() || host_group_transaction_recovery.is_err() {
            recovery
                .issues
                .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
            recovery.mode = ConfigurationMode::ReadOnlyRecovery;
        }
        let (changes, _initial_receiver) = broadcast::channel(64);
        Ok(Self {
            inner: Arc::new(ConfigurationStoreInner {
                root,
                recovery: RwLock::new(recovery),
                changes,
                guide_status,
                storage,
            }),
        })
    }

    pub fn validate_root(
        root: impl AsRef<Path>,
        scope: ConfigurationValidationScope,
    ) -> AppResult<ConfigurationValidationReport> {
        let root = root.as_ref();
        if root.as_os_str().is_empty() {
            return Err(AppError::invalid("The configuration root directory cannot be empty"));
        }
        validate_configuration_root_read_only(root, scope)
    }

    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    pub fn recovery_state(&self) -> ConfigurationRecoveryState {
        match self.inner.recovery.read() {
            Ok(state) => state.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub fn refresh_external_changes(
        &self,
        changed_paths: Vec<String>,
        full_rescan_required: bool,
    ) -> AppResult<ConfigurationRecoveryState> {
        let lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        let mut recovery = validation::inspect_startup_configuration(
            &self.inner.root,
        );
        match fs::symlink_metadata(
            self.inner
                .root
                .join(profile_default_transaction::profile_default_journal_path()),
        ) {
            Ok(_) => {
                recovery.issues.push(unreadable_issue(
                    ".storage-transactions/profile-default.json".to_owned(),
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => recovery.issues.push(unreadable_issue(
                ".storage-transactions/profile-default.json".to_owned(),
            )),
        }
        match fs::symlink_metadata(
            self.inner
                .root
                .join(".storage-transactions/host-group.json"),
        ) {
            Ok(_) => recovery.issues.push(unreadable_issue(
                ".storage-transactions/host-group.json".to_owned(),
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => recovery.issues.push(unreadable_issue(
                ".storage-transactions/host-group.json".to_owned(),
            )),
        }
        recovery
            .issues
            .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
        if !recovery.issues.is_empty() {
            recovery.mode = ConfigurationMode::ReadOnlyRecovery;
        }
        let snapshot = recovery.clone();
        match self.inner.recovery.write() {
            Ok(mut current) => *current = recovery,
            Err(poisoned) => *poisoned.into_inner() = recovery,
        }
        drop(lock);

        let event = ConfigurationChangeEvent {
            relative_paths: changed_paths
                .iter()
                .map(|path| safe_relative_path(Path::new(path)))
                .filter(|path| !path.is_empty())
                .collect(),
            recovery_state: snapshot.clone(),
            full_rescan_required,
        };
        let _ = self.inner.changes.send(event);
        Ok(snapshot)
    }

    fn ensure_writable(&self) -> AppResult<()> {
        if self.recovery_state().mode == ConfigurationMode::ReadOnlyRecovery {
            return Err(AppError::configuration_corrupt("File-based configuration")
                .with_source(ConfigurationWriteBlocked));
        }
        Ok(())
    }

    fn ensure_configuration_transactions_absent(&self) -> AppResult<()> {
        ensure_configuration_transactions_absent_at_root(&self.inner.root)
    }

    pub fn configuration_guide_status(&self) -> ConfigurationGuideStatus {
        self.inner.guide_status
    }

    pub fn storage_coordinator(&self) -> StorageCoordinator {
        self.inner.storage.clone()
    }

    async fn read_blocking(&self, path: ConfigDocumentPath) -> AppResult<Option<ConfigDocument>> {
        let store = self.clone();
        task::spawn_blocking(move || store.read_document(path))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The configuration read task ended unexpectedly", source)
            })?
    }

    fn read_document(&self, path: ConfigDocumentPath) -> AppResult<Option<ConfigDocument>> {
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        self.ensure_configuration_transactions_absent()?;
        self.read_document_unlocked(path)
    }

    pub(crate) fn read_host_document_locked(
        &self,
        lock: &StorageLock<'_>,
        host_id: &str,
    ) -> AppResult<Option<ConfigDocument>> {
        self.ensure_host_documents_readable_locked(lock)?;
        self.read_document_unlocked(ConfigDocumentPath::Host(host_id.to_owned()))
    }

    pub(crate) fn read_host_document_in_snapshot_locked(
        &self,
        _lock: &StorageLock<'_>,
        host_id: &str,
    ) -> AppResult<Option<ConfigDocument>> {
        self.read_document_unlocked(ConfigDocumentPath::Host(host_id.to_owned()))
    }

    pub(crate) fn ensure_host_documents_readable_locked(
        &self,
        _lock: &StorageLock<'_>,
    ) -> AppResult<()> {
        self.ensure_configuration_transactions_absent()?;
        Ok(())
    }

    fn validate_configuration_document(
        &self,
        scope: ConfigurationValidationScope,
    ) -> AppResult<ConfigurationValidationReport> {
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        validate_configuration_root_read_only(&self.inner.root, scope)
    }

    fn read_document_unlocked(
        &self,
        path: ConfigDocumentPath,
    ) -> AppResult<Option<ConfigDocument>> {
        let relative_path = relative_path(&path)?;
        let absolute_path = safe_join(&self.inner.root, &relative_path)?;
        let Some(source) = read_configuration_file(&absolute_path)
            .map_err(|source| AppError::infrastructure_with_source("Reading the configuration document failed", source))?
        else {
            return Ok(None);
        };
        Ok(Some(ConfigDocument {
            path,
            revision: revision_for(&source),
            source,
        }))
    }

    fn list_profiles_document(&self) -> AppResult<Vec<TerminalProfile>> {
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        self.ensure_configuration_transactions_absent()?;
        self.list_profiles_document_unlocked()
    }

    fn list_profiles_document_unlocked(&self) -> AppResult<Vec<TerminalProfile>> {
        self.ensure_configuration_transactions_absent()?;
        let directory = self.inner.root.join("profiles");
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                return Err(AppError::infrastructure_with_source(
                    "Reading the terminal profile directory failed",
                    error,
                ));
            }
        };

        let mut profiles = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|source| {
                AppError::infrastructure_with_source("Reading the terminal profile file list failed", source)
            })?;
            let path = entry.path();
            if path.extension() != Some(OsStr::new("toml")) {
                continue;
            }
            let file_type = entry.file_type().map_err(|source| {
                AppError::infrastructure_with_source("Checking the terminal profile file failed", source)
            })?;
            if !file_type.is_file() {
                continue;
            }
            let Some(profile_id) = path.file_stem().and_then(OsStr::to_str) else {
                continue;
            };
            let relative = PathBuf::from("profiles").join(entry.file_name());
            if self.recovery_state().issues.iter().any(|issue| {
                issue.relative_path == safe_relative_path(&relative)
                    || issue.relative_path == "profiles"
            }) {
                continue;
            }
            let source = read_configuration_file(&path)
                .map_err(|source| {
                    AppError::infrastructure_with_source("Reading the terminal profile failed", source)
                })?
                .ok_or_else(|| AppError::not_found("The terminal profile does not exist"))?;
            validation::validate_document(
                &ConfigDocumentPath::Profile(profile_id.to_owned()),
                &source,
            )
            .map_err(|source| {
                AppError::configuration_corrupt("Terminal profile").with_source(source)
            })?;
            let document: ProfileTomlDocument = toml::from_str(&source).map_err(|source| {
                AppError::configuration_corrupt("Terminal profile").with_source(source)
            })?;
            if document.id != profile_id {
                return Err(AppError::configuration_corrupt("Terminal profile")
                    .with_source(ProfilePathMismatch));
            }
            profiles.push(document.into_profile());
        }
        profiles.sort_by(|left, right| {
            left.sort_order
                .cmp(&right.sort_order)
                .then_with(|| left.name.cmp(&right.name))
        });
        Ok(profiles)
    }

    fn list_versioned_profiles_document(&self) -> AppResult<Vec<VersionedProfile>> {
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        self.ensure_configuration_transactions_absent()?;
        self.list_versioned_profiles_document_unlocked()
    }

    fn list_versioned_profiles_document_unlocked(&self) -> AppResult<Vec<VersionedProfile>> {
        let profiles = self.list_profiles_document_unlocked()?;
        profiles
            .into_iter()
            .map(|profile| {
                let document = self
                    .read_document_unlocked(ConfigDocumentPath::Profile(profile.id.clone()))?
                    .ok_or_else(|| AppError::not_found("The terminal profile does not exist"))?;
                Ok(VersionedProfile {
                    profile,
                    revision: document.revision,
                })
            })
            .collect()
    }

    fn get_profile_document(&self, id: String) -> AppResult<Option<VersionedProfile>> {
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        self.ensure_configuration_transactions_absent()?;
        self.get_profile_document_unlocked(id)
    }

    fn get_profile_document_unlocked(&self, id: String) -> AppResult<Option<VersionedProfile>> {
        let Some(document) =
            self.read_document_unlocked(ConfigDocumentPath::Profile(id.clone()))?
        else {
            return Ok(None);
        };
        validation::validate_document(&document.path, &document.source).map_err(|source| {
            AppError::configuration_corrupt("Terminal profile").with_source(source)
        })?;
        let decoded: ProfileTomlDocument = toml::from_str(&document.source).map_err(|source| {
            AppError::configuration_corrupt("Terminal profile").with_source(source)
        })?;
        if decoded.id != id {
            return Err(
                AppError::configuration_corrupt("Terminal profile").with_source(ProfilePathMismatch)
            );
        }
        Ok(Some(VersionedProfile {
            profile: decoded.into_profile(),
            revision: document.revision,
        }))
    }

    fn save_profile_document(
        &self,
        draft: ProfileDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedProfile> {
        let id = draft
            .id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let path = ConfigDocumentPath::Profile(id.clone());
        let current = self.read_document(path.clone())?;
        let existing = match (expected_revision.as_ref(), current.as_ref()) {
            (None, None) => None,
            (Some(expected), Some(document)) if expected == &document.revision => {
                let decoded: ProfileTomlDocument =
                    toml::from_str(&document.source).map_err(|source| {
                        AppError::configuration_corrupt("Terminal profile").with_source(source)
                    })?;
                if decoded.id != id {
                    return Err(AppError::configuration_corrupt("Terminal profile")
                        .with_source(ProfilePathMismatch));
                }
                Some(decoded)
            }
            _ => {
                return Err(AppError::conflict(
                    "The profile was changed by another action; reload it before saving",
                ));
            }
        };
        let timestamp = unix_millis_string();
        let payload = ProfileTomlWrite {
            schema_version: 1,
            id: id.clone(),
            name: draft.name,
            shell: draft.shell,
            args: draft.args,
            cwd: draft.cwd,
            env: draft.env,
            is_default: existing.as_ref().is_some_and(|profile| profile.is_default),
            sidebar_group_id: None,
            sort_order: draft.sort_order,
            created_at: existing
                .as_ref()
                .map(|profile| profile.created_at.clone())
                .unwrap_or_else(|| timestamp.clone()),
            updated_at: timestamp,
        };
        let mut updated = match current {
            Some(document) => {
                document
                    .source
                    .parse::<toml_edit::DocumentMut>()
                    .map_err(|source| {
                        AppError::configuration_corrupt("Terminal profile").with_source(source)
                    })?
            }
            None => toml_edit::DocumentMut::new(),
        };
        let replacement = toml_edit::ser::to_document(&payload)
            .map_err(|source| AppError::invalid("A profile field cannot be encoded").with_source(source))?;
        for key in [
            "schema_version",
            "id",
            "name",
            "shell",
            "args",
            "cwd",
            "env",
            "is_default",
            "sidebar_group_id",
            "sort_order",
            "created_at",
            "updated_at",
        ] {
            if let Some(item) = replacement.get(key) {
                updated[key] = item.clone();
            } else {
                updated.remove(key);
            }
        }
        let source = updated.to_string();
        let revision = self.write_document(path, source, expected_revision)?;
        let profile = payload.into_profile();
        Ok(VersionedProfile { profile, revision })
    }

    fn delete_profile_document(&self, id: String, expected: ConfigRevision) -> AppResult<bool> {
        self.ensure_writable()?;
        let relative = relative_path(&ConfigDocumentPath::Profile(id))?;
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        self.ensure_writable()?;
        self.ensure_configuration_transactions_absent()?;
        let path = safe_join(&self.inner.root, &relative)?;
        if final_path_is_symlink(&path)
            .map_err(|source| AppError::infrastructure_with_source("Checking the configuration target failed", source))?
        {
            return Err(AppError::conflict("A symbolic link profile can be read but not deleted"));
        }
        let Some(source) = read_configuration_file(&path)
            .map_err(|source| AppError::infrastructure_with_source("Reading the profile failed", source))?
        else {
            return Ok(false);
        };
        if expected.as_str() != revision_for(&source).as_str() {
            return Err(AppError::conflict(
                "The profile was changed by another action; reload it before deleting",
            ));
        }
        fs::remove_file(path)
            .map_err(|source| AppError::infrastructure_with_source("Deleting the profile failed", source))?;
        Ok(true)
    }

    fn save_settings_document(
        &self,
        settings: SettingsSnapshot,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedSettings> {
        self.ensure_writable()?;
        let settings = settings.validated()?;
        let current = self.read_document(ConfigDocumentPath::Settings)?;
        match (expected_revision.as_ref(), current.as_ref()) {
            (None, None) => {}
            (Some(expected), Some(document)) if expected == &document.revision => {}
            _ => return Err(AppError::conflict("The settings were changed by another action; reload them before saving")),
        }
        let source = settings::patch_settings_document(
            current.as_ref().map(|document| document.source.as_str()),
            &settings,
        )?;
        let revision =
            self.write_document(ConfigDocumentPath::Settings, source, expected_revision)?;
        Ok(VersionedSettings {
            settings,
            revision: Some(revision),
        })
    }

    fn write_document(
        &self,
        path: ConfigDocumentPath,
        source: String,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ConfigRevision> {
        self.ensure_writable()?;
        validation::validate_document(&path, &source)
            .map_err(|error| AppError::configuration_corrupt("Configuration document").with_source(error))?;
        let relative_path = relative_path(&path)?;
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        self.ensure_writable()?;
        self.ensure_configuration_transactions_absent()?;
        if matches!(&path, ConfigDocumentPath::Host(_)) {
            let host = toml::from_str::<toml::Value>(&source)
                .map_err(|error| AppError::configuration_corrupt("Host configuration").with_source(error))?;
            if let Some(group_id) = host.get("group_id").and_then(toml::Value::as_str) {
                let groups = self
                    .read_document_unlocked(ConfigDocumentPath::HostGroups)?
                    .ok_or_else(|| AppError::conflict("The host group changed; refresh before saving"))?;
                validation::validate_document(&groups.path, &groups.source).map_err(|error| {
                    AppError::configuration_corrupt("Host group").with_source(error)
                })?;
                let groups = toml::from_str::<toml::Value>(&groups.source).map_err(|error| {
                    AppError::configuration_corrupt("Host group").with_source(error)
                })?;
                if !groups
                    .get("groups")
                    .and_then(toml::Value::as_array)
                    .is_some_and(|groups| {
                        groups.iter().any(|group| {
                            group.get("id").and_then(toml::Value::as_str) == Some(group_id)
                        })
                    })
                {
                    return Err(AppError::conflict("The host group changed; refresh before saving"));
                }
            }
        }
        let absolute_path = safe_join(&self.inner.root, &relative_path)?;

        if final_path_is_symlink(&absolute_path)
            .map_err(|source| AppError::infrastructure_with_source("Checking the configuration target failed", source))?
        {
            return Err(AppError::conflict(
                "A symbolic link configuration can be read but not overwritten in the editor",
            ));
        }
        let current_source = read_configuration_file(&absolute_path)
            .map_err(|source| AppError::infrastructure_with_source("Reading the configuration document failed", source))?;
        match (expected_revision.as_ref(), current_source.as_deref()) {
            (None, None) => {}
            (Some(expected), Some(current))
                if expected.as_str() == revision_for(current).as_str() => {}
            _ => return Err(AppError::conflict("The configuration was changed by another action; reload it before saving")),
        }

        atomic_replace(&self.inner.root, &relative_path, source.as_bytes(), || {
            if final_path_is_symlink(&absolute_path).map_err(|source| {
                AppError::infrastructure_with_source("Checking the configuration target failed", source)
            })? {
                return Err(AppError::conflict(
                    "A symbolic link configuration can be read but not overwritten in the editor",
                ));
            }
            let latest = read_configuration_file(&absolute_path).map_err(|source| {
                AppError::infrastructure_with_source("Reading the configuration document again failed", source)
            })?;
            match (expected_revision.as_ref(), latest.as_deref()) {
                (None, None) => Ok(CommitMode::CreateNew),
                (Some(expected), Some(current))
                    if expected.as_str() == revision_for(current).as_str() =>
                {
                    Ok(CommitMode::ReplaceExisting)
                }
                _ => Err(AppError::conflict("The configuration was changed by another action; reload it before saving")),
            }
        })?;
        Ok(revision_for(&source))
    }
}

impl ConfigurationChangeRepository for ConfigurationStore {
    fn subscribe_changes(&self) -> broadcast::Receiver<ConfigurationChangeEvent> {
        self.inner.changes.subscribe()
    }

    fn recovery_state(&self) -> ConfigurationRecoveryState {
        ConfigurationStore::recovery_state(self)
    }
}

#[async_trait::async_trait]
impl SettingsRepository for ConfigurationStore {
    async fn load_settings(&self) -> AppResult<VersionedSettings> {
        let store = self.clone();
        task::spawn_blocking(move || {
            let Some(document) = store.read_document(ConfigDocumentPath::Settings)? else {
                return Ok(VersionedSettings {
                    settings: SettingsSnapshot::default(),
                    revision: None,
                });
            };
            validation::validate_document(&document.path, &document.source)
                .map_err(|source| AppError::configuration_corrupt("Settings").with_source(source))?;
            let settings = settings::decode_settings(&document.source)
                .map_err(|source| AppError::configuration_corrupt("Settings").with_source(source))?;
            Ok(VersionedSettings {
                settings: settings.validated()?,
                revision: Some(document.revision),
            })
        })
        .await
        .map_err(|source| AppError::infrastructure_with_source("The settings read task ended unexpectedly", source))?
    }

    async fn save_settings(
        &self,
        settings: SettingsSnapshot,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedSettings> {
        let store = self.clone();
        task::spawn_blocking(move || store.save_settings_document(settings, expected_revision))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The settings save task ended unexpectedly", source)
            })?
    }
}

#[async_trait::async_trait]
impl ConfigurationRepository for ConfigurationStore {
    fn recovery_state(&self) -> ConfigurationRecoveryState {
        ConfigurationStore::recovery_state(self)
    }

    fn configuration_guide_status(&self) -> ConfigurationGuideStatus {
        ConfigurationStore::configuration_guide_status(self)
    }

    async fn read(&self, path: ConfigDocumentPath) -> AppResult<Option<ConfigDocument>> {
        self.read_blocking(path).await
    }

    async fn write(
        &self,
        path: ConfigDocumentPath,
        source: String,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ConfigRevision> {
        let store = self.clone();
        task::spawn_blocking(move || store.write_document(path, source, expected_revision))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The configuration save task ended unexpectedly", source)
            })?
    }
}

#[async_trait::async_trait]
impl ProfileRepository for ConfigurationStore {
    async fn list_profiles(&self) -> AppResult<Vec<TerminalProfile>> {
        let store = self.clone();
        task::spawn_blocking(move || store.list_profiles_document())
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The profile read task ended unexpectedly", source)
            })?
    }

    async fn list_versioned_profiles(&self) -> AppResult<Vec<VersionedProfile>> {
        let store = self.clone();
        task::spawn_blocking(move || store.list_versioned_profiles_document())
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The profile list read task ended unexpectedly", source)
            })?
    }

    async fn get_profile(&self, id: &str) -> AppResult<Option<VersionedProfile>> {
        let store = self.clone();
        let id = id.to_owned();
        task::spawn_blocking(move || store.get_profile_document(id))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The profile read task ended unexpectedly", source)
            })?
    }

    async fn save_profile(
        &self,
        draft: ProfileDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedProfile> {
        let store = self.clone();
        task::spawn_blocking(move || store.save_profile_document(draft, expected_revision))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The profile save task ended unexpectedly", source)
            })?
    }

    async fn delete_profile(&self, id: &str, expected_revision: ConfigRevision) -> AppResult<bool> {
        let store = self.clone();
        let id = id.to_owned();
        task::spawn_blocking(move || store.delete_profile_document(id, expected_revision))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The profile delete task ended unexpectedly", source)
            })?
    }

    async fn set_default_profile(
        &self,
        id: &str,
        expected_revisions: Vec<ProfileRevision>,
    ) -> AppResult<VersionedProfile> {
        let store = self.clone();
        let id = id.to_owned();
        task::spawn_blocking(move || store.set_default_profile_document(id, expected_revisions))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The default profile switch task ended unexpectedly", source)
            })?
    }
}

fn validate_configuration_root_read_only(
    root: &Path,
    scope: ConfigurationValidationScope,
) -> AppResult<ConfigurationValidationReport> {
    ensure_configuration_transactions_absent_at_root(root)?;
    validation::validate_configuration_root(root, scope)
}

fn ensure_configuration_transactions_absent_at_root(root: &Path) -> AppResult<()> {
    profile_default_transaction::ensure_profile_default_transaction_absent(root)?;
    host_group_transaction::ensure_host_group_transaction_absent(root)
}

#[async_trait::async_trait]
impl ConfigurationValidationRepository for ConfigurationStore {
    async fn validate_configuration(
        &self,
        scope: ConfigurationValidationScope,
    ) -> AppResult<ConfigurationValidationReport> {
        let store = self.clone();
        task::spawn_blocking(move || store.validate_configuration_document(scope))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The configuration check task ended unexpectedly", source)
            })?
    }
}

impl std::fmt::Display for ConfigurationStoreInitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Could not initialize the user configuration directory")
    }
}

impl Error for ConfigurationStoreInitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

fn ensure_config_guide(root: &Path, storage: &StorageCoordinator) -> ConfigurationGuideStatus {
    let destination = root.join("dustterm-config.md");
    let Ok(_lock) = storage.lock() else {
        return ConfigurationGuideStatus::Unavailable;
    };
    let metadata = match fs::symlink_metadata(&destination) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return create_config_guide(root, &destination);
        }
        Err(_) => return ConfigurationGuideStatus::Unavailable,
    };
    if !metadata.is_file() && !metadata.file_type().is_symlink() {
        return ConfigurationGuideStatus::UserModified;
    }

    let existing = match fs::read(&destination) {
        Ok(contents) => contents,
        Err(_) => return ConfigurationGuideStatus::Unavailable,
    };
    let classification = classify_runtime_config_guide(&existing);
    match classification {
        ConfigGuideClassification::Current => ConfigurationGuideStatus::Current,
        ConfigGuideClassification::Future(revision) => {
            ConfigurationGuideStatus::FutureRevision { revision }
        }
        ConfigGuideClassification::Modified => ConfigurationGuideStatus::UserModified,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConfigGuideClassification {
    Current,
    Future(u32),
    Modified,
}

fn classify_runtime_config_guide(contents: &[u8]) -> ConfigGuideClassification {
    let Some((revision, digest)) = config_guide_marker(contents) else {
        return ConfigGuideClassification::Modified;
    };
    if revision > CONFIG_GUIDE_REVISION {
        return ConfigGuideClassification::Future(revision);
    }
    if revision == CONFIG_GUIDE_REVISION && digest == config_guide_digest(CONFIG_GUIDE) {
        ConfigGuideClassification::Current
    } else {
        ConfigGuideClassification::Modified
    }
}

pub(crate) fn config_guide_marker(contents: &[u8]) -> Option<(u32, String)> {
    let source = std::str::from_utf8(contents).ok()?;
    let (header, body) = source.split_once('\n')?;
    let header = header.strip_suffix('\r').unwrap_or(header);
    let metadata = header
        .strip_prefix(CONFIG_GUIDE_MARKER_PREFIX)
        .or_else(|| header.strip_prefix(OLD_CONFIG_GUIDE_MARKER_PREFIX))?;
    let metadata = metadata.strip_suffix(" -->")?;
    let (revision, expected_digest) = metadata.split_once(" sha256=")?;
    let revision = revision.parse::<u32>().ok()?;
    let digest = config_guide_digest(body);
    (digest == expected_digest).then_some((revision, digest))
}

pub(crate) fn managed_config_guide() -> Vec<u8> {
    let digest = config_guide_digest(CONFIG_GUIDE);
    format!(
        "{CONFIG_GUIDE_MARKER_PREFIX}{CONFIG_GUIDE_REVISION} sha256={digest} -->\n{CONFIG_GUIDE}"
    )
    .into_bytes()
}

pub(crate) fn config_guide_digest(source: &str) -> String {
    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    let digest = Sha256::digest(normalized.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn create_config_guide(root: &Path, destination: &Path) -> ConfigurationGuideStatus {
    let content = managed_config_guide();
    match commit_config_guide(root, destination, &content, CommitMode::CreateNew) {
        Ok(()) => ConfigurationGuideStatus::Created,
        Err(AtomicCommitError::NotCommitted(error))
            if error.kind() == io::ErrorKind::AlreadyExists =>
        {
            ConfigurationGuideStatus::UserModified
        }
        Err(AtomicCommitError::NotCommitted(_) | AtomicCommitError::CommitUnknown(_)) => {
            ConfigurationGuideStatus::Unavailable
        }
    }
}

fn commit_config_guide(
    root: &Path,
    destination: &Path,
    content: &[u8],
    mode: CommitMode,
) -> Result<(), AtomicCommitError> {
    let staging = root.join(format!(".dustterm-config-{}.tmp", uuid::Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)
            .map_err(AtomicCommitError::NotCommitted)?;
        file.write_all(content)
            .map_err(AtomicCommitError::NotCommitted)?;
        file.sync_all().map_err(AtomicCommitError::NotCommitted)?;
        drop(file);
        commit_staged_file(&staging, destination, mode)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staging);
    }
    result
}

fn relative_path(path: &ConfigDocumentPath) -> AppResult<PathBuf> {
    let relative = path
        .relative_path()
        .map_err(|_| AppError::invalid("The configuration document path is invalid"))?;
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(AppError::invalid("The configuration document path is invalid"));
    }
    Ok(relative)
}

fn safe_join(root: &Path, relative: &Path) -> AppResult<PathBuf> {
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err(AppError::invalid("The configuration document path is invalid"));
    }
    Ok(root.join(relative))
}

pub(crate) fn inspect_current_configuration(root: &Path) -> ConfigurationRecoveryState {
    validation::inspect_startup_configuration(root)
}

pub(crate) fn validate_current_configuration_document(
    path: &ConfigDocumentPath,
    source: &str,
) -> AppResult<()> {
    validation::validate_document(path, source)
        .map_err(|_| AppError::invalid("The configuration migration result does not match the current document format"))
}

fn read_configuration_file(path: &Path) -> io::Result<Option<String>> {
    let link_metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = if link_metadata.file_type().is_symlink() {
        fs::metadata(path)?
    } else {
        link_metadata
    };
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "configuration target must be a regular file",
        ));
    }
    let bytes = fs::read(path)?;
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))
}

fn revision_for(source: &str) -> ConfigRevision {
    let digest = Sha256::digest(source.as_bytes());
    let hex = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    ConfigRevision::from_sha256(hex)
}

fn unreadable_issue(relative_path: String) -> ConfigurationIssue {
    ConfigurationIssue {
        relative_path,
        kind: ConfigurationIssueKind::Unreadable,
        line: None,
        column: None,
    }
}

fn safe_file_name(name: &OsStr) -> String {
    name.to_string_lossy()
        .chars()
        .map(|character| {
            if character.is_control() {
                format!("\\u{{{:x}}}", character as u32)
            } else {
                character.to_string()
            }
        })
        .collect()
}

fn safe_relative_path(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(part) => Some(safe_file_name(part)),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn unix_millis_string() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .to_string()
}

fn atomic_replace(
    root: &Path,
    relative: &Path,
    contents: &[u8],
    before_commit: impl FnOnce() -> AppResult<CommitMode>,
) -> AppResult<()> {
    let path = root.join(relative);
    let parent = path
        .parent()
        .ok_or_else(|| AppError::invalid("The configuration document path is invalid"))?;
    fs::create_dir_all(parent)
        .map_err(|source| AppError::infrastructure_with_source("Creating the configuration directory failed", source))?;

    let mut temp_name = path
        .file_name()
        .ok_or_else(|| AppError::invalid("The configuration document path is invalid"))?
        .to_os_string();
    temp_name.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let temp_path = parent.join(temp_name);
    let write_result = (|| -> AppResult<()> {
        #[cfg(unix)]
        let mut temp_file = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp_path)
        }
        .map_err(|source| AppError::infrastructure_with_source("Creating the configuration staging file failed", source))?;
        #[cfg(not(unix))]
        let mut temp_file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|source| {
                AppError::infrastructure_with_source("Creating the configuration staging file failed", source)
            })?;

        use std::io::Write;
        temp_file.write_all(contents).map_err(|source| {
            AppError::infrastructure_with_source("Writing the configuration staging file failed", source)
        })?;
        temp_file.sync_all().map_err(|source| {
            AppError::infrastructure_with_source("Syncing the configuration staging file failed", source)
        })?;
        drop(temp_file);
        let mode = before_commit()?;
        commit_staged_file(&temp_path, &path, mode).map_err(|error| match error {
            AtomicCommitError::NotCommitted(source) => {
                if final_path_is_symlink(&path).unwrap_or(false) {
                    AppError::conflict("A symbolic link configuration can be read but not overwritten in the editor")
                        .with_source(source)
                } else if matches!(
                    source.kind(),
                    io::ErrorKind::AlreadyExists | io::ErrorKind::NotFound
                ) {
                    AppError::conflict("The configuration file changed; reload it before saving").with_source(source)
                } else {
                    AppError::infrastructure_with_source("Saving the configuration document atomically failed", source)
                }
            }
            AtomicCommitError::CommitUnknown(source) => {
                AppError::outcome_unknown_with_source("The configuration save result is unknown; reload to confirm", source)
            }
        })?;
        Ok(())
    })();
    if write_result.as_ref().is_err_and(|error| {
        error.public_code() != dustterm_application::PublicErrorCode::OutcomeUnknown
    }) {
        let _ = fs::remove_file(&temp_path);
    }
    write_result
}

fn final_path_is_symlink(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(metadata.file_type().is_symlink()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[derive(Debug)]
struct ConfigurationWriteBlocked;

impl std::fmt::Display for ConfigurationWriteBlocked {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("configuration writes are disabled during recovery")
    }
}

impl Error for ConfigurationWriteBlocked {}

#[derive(Deserialize)]
struct ProfileTomlDocument {
    id: String,
    name: String,
    shell: String,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    is_default: bool,
    #[serde(default)]
    sidebar_group_id: Option<String>,
    sort_order: i64,
    created_at: String,
    updated_at: String,
}

#[derive(Serialize)]
struct ProfileTomlWrite {
    schema_version: i64,
    id: String,
    name: String,
    shell: String,
    args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    env: BTreeMap<String, String>,
    is_default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    sidebar_group_id: Option<String>,
    sort_order: i64,
    created_at: String,
    updated_at: String,
}

impl ProfileTomlWrite {
    fn into_profile(self) -> TerminalProfile {
        TerminalProfile {
            icon: None,
            id: self.id,
            name: self.name,
            shell: self.shell,
            args: self.args,
            cwd: self.cwd,
            env: self.env,
            is_default: self.is_default,
            sidebar_group_id: self.sidebar_group_id,
            sort_order: self.sort_order,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

impl ProfileTomlDocument {
    fn into_profile(self) -> TerminalProfile {
        TerminalProfile {
            icon: None,
            id: self.id,
            name: self.name,
            shell: self.shell,
            args: self.args,
            cwd: self.cwd,
            env: self.env,
            is_default: self.is_default,
            sidebar_group_id: self.sidebar_group_id,
            sort_order: self.sort_order,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug)]
struct ProfilePathMismatch;

impl std::fmt::Display for ProfilePathMismatch {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("profile id does not match its file name")
    }
}

impl Error for ProfilePathMismatch {}
