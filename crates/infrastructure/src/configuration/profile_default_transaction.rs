//! Changes the default profile across files, with a journal.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::storage::{CommitMode, StorageCoordinator};
use dustterm_application::preferences::{ProfileRevision, VersionedProfile};
use dustterm_application::{AppError, AppResult};
use dustterm_domain::preferences::ConfigDocumentPath;
use serde::{Deserialize, Serialize};

use super::{
    ConfigurationStore, ProfileTomlDocument, atomic_replace, final_path_is_symlink,
    read_configuration_file, relative_path, revision_for, safe_join, unix_millis_string,
};

impl ConfigurationStore {
    pub(super) fn set_default_profile_document(
        &self,
        id: String,
        expected_revisions: Vec<ProfileRevision>,
    ) -> AppResult<VersionedProfile> {
        self.ensure_writable()?;
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        self.ensure_writable()?;
        let journal_relative = profile_default_journal_path();
        let journal_path = safe_join(&self.inner.root, &journal_relative)?;
        if journal_path.exists() {
            return Err(AppError::configuration_corrupt("The default profile transaction must be recovered"));
        }

        let profiles = self.list_versioned_profiles_document_unlocked()?;
        validate_profile_revision_set(&profiles, &expected_revisions)?;
        if !profiles.iter().any(|entry| entry.profile.id == id) {
            return Err(AppError::not_found("The terminal profile does not exist"));
        }
        let mut entries = Vec::new();
        let updated_at = unix_millis_string();
        for versioned in &profiles {
            let desired_default = versioned.profile.id == id;
            if versioned.profile.is_default == desired_default {
                continue;
            }
            let relative =
                relative_path(&ConfigDocumentPath::Profile(versioned.profile.id.clone()))?;
            let absolute = safe_join(&self.inner.root, &relative)?;
            let source = read_configuration_file(&absolute)
                .map_err(|source| {
                    AppError::infrastructure_with_source("Reading the profile failed", source)
                })?
                .ok_or_else(|| AppError::conflict("The profile was deleted during the default switch"))?;
            if revision_for(&source) != versioned.revision {
                return Err(AppError::conflict(
                    "The profile was changed by another action; reload it before switching the default",
                ));
            }
            let mut document = source.parse::<toml_edit::DocumentMut>().map_err(|source| {
                AppError::configuration_corrupt("Terminal profile").with_source(source)
            })?;
            document["is_default"] = toml_edit::value(desired_default);
            document["updated_at"] = toml_edit::value(updated_at.clone());
            entries.push(ProfileDefaultJournalEntry {
                relative_path: relative.to_string_lossy().replace('\\', "/"),
                before_revision: versioned.revision.as_str().to_owned(),
                after_source: document.to_string(),
            });
        }
        if !entries.is_empty() {
            let journal = ProfileDefaultJournal {
                schema_version: 1,
                entries,
            };
            write_profile_default_journal(&self.inner.root, &journal)?;
            if let Err(original) = apply_profile_default_journal_locked(&self.inner.root)
                && let Err(recovery) = apply_profile_default_journal_locked(&self.inner.root)
            {
                return Err(AppError::outcome_unknown_with_source(
                    "The result of switching the default profile is unknown; reload the configuration to confirm",
                    ProfileDefaultRecoveryFailure { original, recovery },
                ));
            }
        }
        self.get_profile_document_unlocked(id)?
            .ok_or_else(|| AppError::not_found("The terminal profile does not exist"))
    }
}

pub(super) fn profile_default_journal_path() -> PathBuf {
    PathBuf::from(".storage-transactions/profile-default.json")
}

pub(super) fn recover_profile_default_transaction(
    root: &Path,
    storage: &StorageCoordinator,
) -> AppResult<()> {
    let _lock = storage
        .lock()
        .map_err(|source| AppError::infrastructure_with_source("Could not lock the configuration store", source))?;
    apply_profile_default_journal_locked(root)
}

pub(super) fn ensure_profile_default_transaction_absent(root: &Path) -> AppResult<()> {
    let path = root.join(profile_default_journal_path());
    match fs::symlink_metadata(path) {
        Ok(_) => Err(AppError::configuration_corrupt("The default profile transaction must be recovered")
            .with_source(ProfileDefaultTransactionPending)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(AppError::infrastructure_with_source(
            "Checking the default profile transaction failed",
            source,
        )),
    }
}

fn write_profile_default_journal(root: &Path, journal: &ProfileDefaultJournal) -> AppResult<()> {
    let bytes = serde_json::to_vec(journal).map_err(|source| {
        AppError::infrastructure_with_source("Encoding the default profile transaction failed", source)
    })?;
    let journal_path = root.join(profile_default_journal_path());
    let parent = journal_path
        .parent()
        .ok_or_else(|| AppError::invalid("The profile transaction path is invalid"))?;
    fs::create_dir_all(parent).map_err(|source| {
        AppError::infrastructure_with_source("Creating the profile transaction directory failed", source)
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|source| {
            AppError::infrastructure_with_source("Protecting the profile transaction directory failed", source)
        })?;
    }
    atomic_replace(root, &profile_default_journal_path(), &bytes, || {
        Ok(CommitMode::CreateNew)
    })
}

fn read_profile_default_journal(root: &Path) -> AppResult<Option<ProfileDefaultJournal>> {
    let path = root.join(profile_default_journal_path());
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Reading the default profile transaction state failed",
                source,
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(AppError::configuration_corrupt("The default profile transaction file is invalid")
            .with_source(ProfileDefaultJournalInvalid));
    }
    let bytes = fs::read(&path).map_err(|source| {
        AppError::infrastructure_with_source("Reading the default profile transaction failed", source)
    })?;
    let journal: ProfileDefaultJournal = serde_json::from_slice(&bytes).map_err(|source| {
        AppError::configuration_corrupt("The default profile transaction file is invalid").with_source(source)
    })?;
    if journal.schema_version != 1 || journal.entries.is_empty() {
        return Err(AppError::configuration_corrupt("The default profile transaction file is invalid")
            .with_source(ProfileDefaultJournalInvalid));
    }

    let mut seen = std::collections::BTreeSet::new();
    for entry in &journal.entries {
        let (relative, document_path) = profile_journal_entry_path(&entry.relative_path)?;
        if !seen.insert(entry.relative_path.as_str()) || !is_sha256_hex(&entry.before_revision) {
            return Err(AppError::configuration_corrupt("The default profile transaction file is invalid")
                .with_source(ProfileDefaultJournalInvalid));
        }
        super::validation::validate_document(&document_path, &entry.after_source).map_err(
            |source| {
                AppError::configuration_corrupt("The default profile transaction file is invalid").with_source(source)
            },
        )?;
        let profile: ProfileTomlDocument =
            toml::from_str(&entry.after_source).map_err(|source| {
                AppError::configuration_corrupt("The default profile transaction file is invalid").with_source(source)
            })?;
        if super::validation::document_id(&document_path) != Some(profile.id.as_str())
            || relative_path(&document_path).ok().as_deref() != Some(relative.as_path())
        {
            return Err(AppError::configuration_corrupt("The default profile transaction file is invalid")
                .with_source(ProfileDefaultJournalInvalid));
        }
    }
    Ok(Some(journal))
}

fn profile_journal_entry_path(relative: &str) -> AppResult<(PathBuf, ConfigDocumentPath)> {
    let id = relative
        .strip_prefix("profiles/")
        .and_then(|value| value.strip_suffix(".toml"))
        .filter(|id| !id.is_empty() && !id.contains('/') && !id.contains('\\'))
        .ok_or_else(|| {
            AppError::configuration_corrupt("The default profile transaction path is invalid")
                .with_source(ProfileDefaultJournalInvalid)
        })?;
    let document_path = ConfigDocumentPath::Profile(id.to_owned());
    let safe_path = relative_path(&document_path).map_err(|_| {
        AppError::configuration_corrupt("The default profile transaction path is invalid")
            .with_source(ProfileDefaultJournalInvalid)
    })?;
    if safe_path.to_string_lossy().replace('\\', "/") != relative {
        return Err(AppError::configuration_corrupt("The default profile transaction path is invalid")
            .with_source(ProfileDefaultJournalInvalid));
    }
    Ok((safe_path, document_path))
}

fn apply_profile_default_journal_locked(root: &Path) -> AppResult<()> {
    let Some(journal) = read_profile_default_journal(root)? else {
        return Ok(());
    };
    for entry in &journal.entries {
        let (relative, _) = profile_journal_entry_path(&entry.relative_path)?;
        let path = safe_join(root, &relative)?;
        let current = read_configuration_file(&path)
            .map_err(|source| {
                AppError::infrastructure_with_source("Recovering the profile transaction failed", source)
            })?
            .ok_or_else(|| AppError::conflict("The profile was deleted during the default switch transaction"))?;
        let current_revision = revision_for(&current);
        let expected_after = revision_for(&entry.after_source);
        if current_revision == expected_after {
            continue;
        }
        if current_revision.as_str() != entry.before_revision {
            return Err(AppError::conflict("The profile was changed externally during the default switch transaction"));
        }
        atomic_replace(root, &relative, entry.after_source.as_bytes(), || {
            if final_path_is_symlink(&path).map_err(|source| {
                AppError::infrastructure_with_source("Checking the profile transaction target failed", source)
            })? {
                return Err(AppError::conflict("A symbolic link profile cannot be overwritten by the default transaction"));
            }
            let latest = read_configuration_file(&path).map_err(|source| {
                AppError::infrastructure_with_source("Reading the profile transaction target again failed", source)
            })?;
            match latest.as_deref() {
                Some(source) if revision_for(source).as_str() == entry.before_revision => {
                    Ok(CommitMode::ReplaceExisting)
                }
                Some(source) if revision_for(source) == expected_after => {
                    Ok(CommitMode::ReplaceExisting)
                }
                _ => Err(AppError::conflict("The profile was changed externally during the default switch transaction")),
            }
        })?;
    }

    let journal_path = root.join(profile_default_journal_path());
    if read_profile_default_journal(root)?.as_ref() != Some(&journal) {
        return Err(AppError::conflict("The default profile transaction state changed; restart to recover"));
    }
    if final_path_is_symlink(&journal_path).map_err(|source| {
        AppError::infrastructure_with_source("Checking the profile transaction file failed", source)
    })? {
        return Err(AppError::configuration_corrupt("The default profile transaction file is invalid")
            .with_source(ProfileDefaultJournalInvalid));
    }
    fs::remove_file(&journal_path).map_err(|source| {
        AppError::infrastructure_with_source("Cleaning up the default profile transaction failed", source)
    })?;
    sync_parent_directory(&journal_path).map_err(|source| {
        AppError::infrastructure_with_source("Syncing the default profile transaction directory failed", source)
    })?;
    Ok(())
}

fn validate_profile_revision_set(
    profiles: &[VersionedProfile],
    expected_revisions: &[ProfileRevision],
) -> AppResult<()> {
    if profiles.len() != expected_revisions.len() {
        return Err(AppError::conflict(
            "The profile list changed; reload it before switching the default",
        ));
    }
    let mut expected = BTreeMap::new();
    for item in expected_revisions {
        if expected
            .insert(item.profile_id.as_str(), item.revision.as_str())
            .is_some()
        {
            return Err(AppError::invalid("The profile revision list contains a duplicate ID"));
        }
    }
    if profiles
        .iter()
        .all(|item| expected.get(item.profile.id.as_str()).copied() == Some(item.revision.as_str()))
    {
        Ok(())
    } else {
        Err(AppError::conflict(
            "The profile list changed; reload it before switching the default",
        ))
    }
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn sync_parent_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "journal has no parent directory",
            )
        })?;
        fs::File::open(parent)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct ProfileDefaultJournal {
    schema_version: u32,
    entries: Vec<ProfileDefaultJournalEntry>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct ProfileDefaultJournalEntry {
    relative_path: String,
    before_revision: String,
    after_source: String,
}

#[derive(Debug)]
struct ProfileDefaultRecoveryFailure {
    original: AppError,
    recovery: AppError,
}

impl std::fmt::Display for ProfileDefaultRecoveryFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let _ = (&self.original, &self.recovery);
        formatter.write_str("profile default transaction could not be recovered")
    }
}

impl Error for ProfileDefaultRecoveryFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.recovery)
    }
}

#[derive(Debug)]
struct ProfileDefaultTransactionPending;

impl std::fmt::Display for ProfileDefaultTransactionPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("profile default transaction is pending recovery")
    }
}

impl Error for ProfileDefaultTransactionPending {}

#[derive(Debug)]
struct ProfileDefaultJournalInvalid;

impl std::fmt::Display for ProfileDefaultJournalInvalid {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("profile default transaction journal is invalid")
    }
}

impl Error for ProfileDefaultJournalInvalid {}
