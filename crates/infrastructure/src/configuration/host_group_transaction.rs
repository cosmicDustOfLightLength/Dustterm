//! Deletes hosts and moves them between groups in one transaction with a journal.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use dustterm_application::connections::management::HostDocumentRevision;
use dustterm_application::{AppError, AppResult, PublicErrorCode};
use dustterm_domain::preferences::{ConfigDocument, ConfigDocumentPath, ConfigRevision};
use serde::{Deserialize, Serialize};
use toml_edit::{DocumentMut, Item, Value};

use crate::storage::{
    AtomicCommitError, CommitMode, StorageCoordinator, remove_file_with_parent_sync,
};

use super::{
    ConfigurationStore, atomic_replace, final_path_is_symlink, read_configuration_file,
    relative_path, revision_for, safe_join, unix_millis_string, unreadable_issue,
};

const HOST_GROUP_JOURNAL: &str = ".storage-transactions/host-group.json";
const MAX_HOST_GROUP_JOURNAL_BYTES: u64 = 64 * 1024 * 1024;
const GROUP_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HostGroupTransactionResult {
    pub(crate) groups: ConfigDocument,
    pub(crate) reassigned_hosts: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DeletedHostDocument {
    pub(crate) host_id: String,
    pub(crate) revision: ConfigRevision,
    pub(crate) source: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HostGroupCascadeTransactionResult {
    pub(crate) groups: ConfigDocument,
    pub(crate) deleted_hosts: Vec<DeletedHostDocument>,
}

#[derive(Clone, Debug)]
struct HostDocumentSnapshot {
    supported: bool,
    source: String,
    revision: ConfigRevision,
    group_id: Option<String>,
}

impl ConfigurationStore {
    pub(crate) fn delete_host_document(
        &self,
        host_id: &dustterm_domain::identity::HostId,
        expected_revision: &ConfigRevision,
    ) -> AppResult<bool> {
        self.ensure_writable()?;
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        self.ensure_writable()?;
        self.ensure_configuration_transactions_absent()?;

        if !hosts_directory_exists(&self.inner.root)? {
            return Ok(false);
        }

        let document_path = ConfigDocumentPath::Host(host_id.as_str().to_owned());
        let relative = relative_path(&document_path)?;
        let absolute = safe_join(&self.inner.root, &relative)?;
        if final_path_is_symlink(&absolute).map_err(|source| {
            AppError::infrastructure_with_source("Checking the host configuration target failed", source)
        })? {
            return Err(AppError::conflict("A symbolic link host configuration cannot be deleted"));
        }
        let Some(source) = read_configuration_file(&absolute)
            .map_err(|source| AppError::infrastructure_with_source("Reading the host configuration failed", source))?
        else {
            return Ok(false);
        };
        super::validation::validate_document(
            &document_path,
            &source,
        )
        .map_err(|source| AppError::configuration_corrupt("Host configuration").with_source(source))?;
        if expected_revision != &revision_for(&source) {
            return Err(AppError::conflict(
                "The host configuration was changed by another action; reload it before deleting",
            ));
        }

        match remove_file_with_parent_sync(&absolute) {
            Ok(()) => Ok(true),
            Err(AtomicCommitError::NotCommitted(source))
                if source.kind() == io::ErrorKind::NotFound =>
            {
                Err(AppError::conflict("The host configuration changed during deletion; reload it"))
            }
            Err(AtomicCommitError::NotCommitted(source)) => Err(
                AppError::infrastructure_with_source("Deleting the host configuration failed", source),
            ),
            Err(AtomicCommitError::CommitUnknown(source)) => Err(
                AppError::outcome_unknown_with_source("The result of deleting the host is unknown; reload to confirm", source),
            ),
        }
    }

    pub(crate) fn delete_host_group_and_reassign(
        &self,
        group_id: String,
        destination_group_id: Option<String>,
        expected_group_revision: ConfigRevision,
        expected_hosts: Vec<HostDocumentRevision>,
    ) -> AppResult<HostGroupTransactionResult> {
        self.ensure_writable()?;
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        self.ensure_writable()?;
        self.ensure_configuration_transactions_absent()?;

        if !is_safe_group_id(&group_id)
            || destination_group_id
                .as_deref()
                .is_some_and(|destination| !is_safe_group_id(destination))
        {
            return Err(AppError::invalid("The host group identifier is invalid"));
        }
        if destination_group_id.as_deref() == Some(group_id.as_str()) {
            return Err(AppError::invalid("The target group cannot be the group being deleted"));
        }

        let groups_document = read_groups_document(&self.inner.root)?
            .ok_or_else(|| AppError::not_found("The host group does not exist"))?;
        if groups_document.revision != expected_group_revision {
            return Err(AppError::conflict("The host group changed; refresh and try again"));
        }
        let group_ids = parse_group_ids(&groups_document.source)?;
        if !group_ids.contains(&group_id) {
            return Err(AppError::not_found("The host group does not exist"));
        }
        if destination_group_id
            .as_ref()
            .is_some_and(|destination| !group_ids.contains(destination))
        {
            return Err(AppError::not_found("The target host group does not exist"));
        }

        let hosts = read_host_documents(&self.inner.root, &group_ids)?;
        validate_complete_host_revision_set(&hosts, &expected_hosts)?;
        let mut entries = Vec::new();
        let mut reassigned_hosts = 0usize;
        for (host_id, host) in &hosts {
            if host.group_id.as_deref() != Some(group_id.as_str()) {
                continue;
            }
            let path = ConfigDocumentPath::Host(host_id.clone());
            let relative = relative_path(&path)?;
            let after_source = rewrite_host_group(&host.source, destination_group_id.as_deref())?;
            super::validation::validate_document(
                &path,
                &after_source,
            )
            .map_err(|source| AppError::configuration_corrupt("Host configuration").with_source(source))?;
            entries.push(HostGroupJournalEntry {
                relative_path: portable_relative(&relative),
                before_revision: host.revision.as_str().to_owned(),
                after_source: Some(after_source),
            });
            reassigned_hosts += 1;
        }

        let after_groups = remove_group_from_source(&groups_document.source, &group_id)?;
        super::validation::validate_document(&ConfigDocumentPath::HostGroups, &after_groups)
            .map_err(|source| AppError::configuration_corrupt("Host group").with_source(source))?;
        entries.push(HostGroupJournalEntry {
            relative_path: portable_relative(&relative_path(&ConfigDocumentPath::HostGroups)?),
            before_revision: groups_document.revision.as_str().to_owned(),
            after_source: Some(after_groups.clone()),
        });

        let journal = HostGroupJournal {
            schema_version: 1,
            operation: HostGroupOperation {
                deleted_group_id: group_id,
                destination_group_id,
                delete_hosts: false,
            },
            entries,
        };
        if let Err(error) = write_host_group_journal(&self.inner.root, &journal) {
            if error.public_code() == PublicErrorCode::OutcomeUnknown {
                mark_recovery_required(self, HOST_GROUP_JOURNAL);
            }
            return Err(error);
        }

        match apply_host_group_journal_locked(&self.inner.root) {
            Ok(()) => {}
            Err(original) if original.public_code() == PublicErrorCode::OutcomeUnknown => {
                mark_recovery_required(self, HOST_GROUP_JOURNAL);
                return Err(original);
            }
            Err(original) => {
                if let Err(recovery) =
                    apply_host_group_journal_locked(&self.inner.root)
                {
                    mark_recovery_required(self, HOST_GROUP_JOURNAL);
                    return Err(AppError::outcome_unknown_with_source(
                        "The host group transaction recovery is unknown; keep the recovery files and reload",
                        HostGroupRecoveryFailure { original, recovery },
                    ));
                }
            }
        }

        if remove_host_group_journal(&self.inner.root).is_err() {
            mark_recovery_required(self, HOST_GROUP_JOURNAL);
        }
        Ok(HostGroupTransactionResult {
            groups: ConfigDocument {
                path: ConfigDocumentPath::HostGroups,
                revision: revision_for(&after_groups),
                source: after_groups,
            },
            reassigned_hosts,
        })
    }

    pub(crate) fn delete_host_group_and_hosts(
        &self,
        group_id: String,
        expected_group_revision: ConfigRevision,
        expected_hosts: Vec<HostDocumentRevision>,
    ) -> AppResult<HostGroupCascadeTransactionResult> {
        self.ensure_writable()?;
        let _lock =
            self.inner.storage.lock().map_err(|source| {
                AppError::infrastructure_with_source("Could not lock the configuration store", source)
            })?;
        self.ensure_writable()?;
        self.ensure_configuration_transactions_absent()?;

        if !is_safe_group_id(&group_id) {
            return Err(AppError::invalid("The host group identifier is invalid"));
        }

        let groups_document = read_groups_document(&self.inner.root)?
            .ok_or_else(|| AppError::not_found("The host group does not exist"))?;
        if groups_document.revision != expected_group_revision {
            return Err(AppError::conflict("The host group changed; refresh and try again"));
        }
        let group_ids = parse_group_ids(&groups_document.source)?;
        if !group_ids.contains(&group_id) {
            return Err(AppError::not_found("The host group does not exist"));
        }

        let hosts = read_host_documents(&self.inner.root, &group_ids)?;
        validate_complete_host_revision_set(&hosts, &expected_hosts)?;
        let mut entries = Vec::new();
        let mut deleted_hosts = Vec::new();
        for (host_id, host) in &hosts {
            if host.group_id.as_deref() != Some(group_id.as_str()) {
                continue;
            }
            let path = ConfigDocumentPath::Host(host_id.clone());
            let relative = relative_path(&path)?;
            entries.push(HostGroupJournalEntry {
                relative_path: portable_relative(&relative),
                before_revision: host.revision.as_str().to_owned(),
                after_source: None,
            });
            deleted_hosts.push(DeletedHostDocument {
                host_id: host_id.clone(),
                revision: host.revision.clone(),
                source: host.source.clone(),
            });
        }

        let after_groups = remove_group_from_source(&groups_document.source, &group_id)?;
        super::validation::validate_document(&ConfigDocumentPath::HostGroups, &after_groups)
            .map_err(|source| AppError::configuration_corrupt("Host group").with_source(source))?;
        entries.push(HostGroupJournalEntry {
            relative_path: portable_relative(&relative_path(&ConfigDocumentPath::HostGroups)?),
            before_revision: groups_document.revision.as_str().to_owned(),
            after_source: Some(after_groups.clone()),
        });

        let journal = HostGroupJournal {
            schema_version: 1,
            operation: HostGroupOperation {
                deleted_group_id: group_id,
                destination_group_id: None,
                delete_hosts: true,
            },
            entries,
        };
        if let Err(error) = write_host_group_journal(&self.inner.root, &journal) {
            if error.public_code() == PublicErrorCode::OutcomeUnknown {
                mark_recovery_required(self, HOST_GROUP_JOURNAL);
            }
            return Err(error);
        }

        match apply_host_group_journal_locked(&self.inner.root) {
            Ok(()) => {}
            Err(original) if original.public_code() == PublicErrorCode::OutcomeUnknown => {
                mark_recovery_required(self, HOST_GROUP_JOURNAL);
                return Err(original);
            }
            Err(original) => {
                if let Err(recovery) =
                    apply_host_group_journal_locked(&self.inner.root)
                {
                    mark_recovery_required(self, HOST_GROUP_JOURNAL);
                    return Err(AppError::outcome_unknown_with_source(
                        "The host group transaction recovery is unknown; keep the recovery files and reload",
                        HostGroupRecoveryFailure { original, recovery },
                    ));
                }
            }
        }

        if remove_host_group_journal(&self.inner.root).is_err() {
            mark_recovery_required(self, HOST_GROUP_JOURNAL);
        }
        Ok(HostGroupCascadeTransactionResult {
            groups: ConfigDocument {
                path: ConfigDocumentPath::HostGroups,
                revision: revision_for(&after_groups),
                source: after_groups,
            },
            deleted_hosts,
        })
    }
}

pub(super) fn recover_host_group_transaction(
    root: &Path,
    storage: &StorageCoordinator,
) -> AppResult<()> {
    let _lock = storage
        .lock()
        .map_err(|source| AppError::infrastructure_with_source("Could not lock the configuration store", source))?;
    if read_host_group_journal(root)?.is_none() {
        return Ok(());
    }
    apply_host_group_journal_locked(root)?;
    remove_host_group_journal(root)
}

pub(super) fn ensure_host_group_transaction_absent(root: &Path) -> AppResult<()> {
    let transaction_directory = root.join(".storage-transactions");
    match fs::symlink_metadata(&transaction_directory) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(AppError::configuration_corrupt("Host group transaction directory")
                .with_source(HostGroupJournalInvalid));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Checking the host group transaction directory failed",
                source,
            ));
        }
    }
    match fs::symlink_metadata(root.join(HOST_GROUP_JOURNAL)) {
        Ok(_) => Err(AppError::configuration_corrupt("A host group transaction needs recovery")
            .with_source(HostGroupTransactionPending)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(AppError::infrastructure_with_source(
            "Checking the host group transaction failed",
            source,
        )),
    }
}

fn mark_recovery_required(store: &ConfigurationStore, relative_path: &str) {
    let mut recovery = match store.inner.recovery.write() {
        Ok(recovery) => recovery,
        Err(poisoned) => poisoned.into_inner(),
    };
    if !recovery
        .issues
        .iter()
        .any(|issue| issue.relative_path == relative_path)
    {
        recovery
            .issues
            .push(unreadable_issue(relative_path.to_owned()));
        recovery
            .issues
            .sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    }
    recovery.mode = dustterm_domain::preferences::ConfigurationMode::ReadOnlyRecovery;
}

fn read_groups_document(root: &Path) -> AppResult<Option<ConfigDocument>> {
    if !hosts_directory_exists(root)? {
        return Ok(None);
    }
    let path = ConfigDocumentPath::HostGroups;
    let relative = relative_path(&path)?;
    let absolute = safe_join(root, &relative)?;
    if super::final_path_is_symlink(&absolute)
        .map_err(|source| AppError::infrastructure_with_source("Checking the host group failed", source))?
    {
        return Err(
            AppError::configuration_corrupt("Host group").with_source(HostGroupDocumentInvalid)
        );
    }
    let Some(source) = read_configuration_file(&absolute)
        .map_err(|source| AppError::infrastructure_with_source("Reading the host groups failed", source))?
    else {
        return Ok(None);
    };
    super::validation::validate_document(&path, &source)
        .map_err(|source| AppError::configuration_corrupt("Host group").with_source(source))?;
    Ok(Some(ConfigDocument {
        path,
        revision: revision_for(&source),
        source,
    }))
}

fn parse_group_ids(source: &str) -> AppResult<BTreeSet<String>> {
    super::validation::validate_document(&ConfigDocumentPath::HostGroups, source)
        .map_err(|source| AppError::configuration_corrupt("Host group").with_source(source))?;
    let document: GroupsFile = toml::from_str(source)
        .map_err(|source| AppError::configuration_corrupt("Host group").with_source(source))?;
    if document.schema_version != GROUP_SCHEMA_VERSION {
        return Err(
            AppError::configuration_corrupt("Host group").with_source(HostGroupDocumentInvalid)
        );
    }
    let mut ids = BTreeSet::new();
    for group in document.groups {
        let _preserved_fields = (
            group.name,
            group.sort_order,
            group.created_at,
            group.updated_at,
        );
        if !is_safe_group_id(&group.id) || !ids.insert(group.id) {
            return Err(
                AppError::configuration_corrupt("Host group").with_source(HostGroupDocumentInvalid)
            );
        }
    }
    Ok(ids)
}

fn read_host_documents(
    root: &Path,
    group_ids: &BTreeSet<String>,
) -> AppResult<BTreeMap<String, HostDocumentSnapshot>> {
    if !hosts_directory_exists(root)? {
        return Ok(BTreeMap::new());
    }
    let directory = root.join("hosts");

    let mut hosts = BTreeMap::new();
    let entries = fs::read_dir(&directory)
        .map_err(|source| AppError::infrastructure_with_source("Reading the host directory failed", source))?;
    for entry in entries {
        let entry = entry
            .map_err(|source| AppError::infrastructure_with_source("Listing the host configurations failed", source))?;
        let path = entry.path();
        if path.extension() != Some(std::ffi::OsStr::new("toml"))
            || entry.file_name() == std::ffi::OsStr::new("groups.toml")
        {
            continue;
        }
        let file_type = entry.file_type().map_err(|source| {
            AppError::infrastructure_with_source("Checking the host configuration type failed", source)
        })?;
        if !file_type.is_file() {
            return Err(
                AppError::configuration_corrupt("Host configuration").with_source(HostGroupDocumentInvalid)
            );
        }
        if final_path_is_symlink(&path).map_err(|source| {
            AppError::infrastructure_with_source("Checking the host configuration type failed", source)
        })? {
            return Err(
                AppError::configuration_corrupt("Host configuration").with_source(HostGroupDocumentInvalid)
            );
        }
        let host_id = path
            .file_stem()
            .and_then(std::ffi::OsStr::to_str)
            .ok_or_else(|| {
                AppError::configuration_corrupt("Host configuration").with_source(HostGroupDocumentInvalid)
            })?
            .to_owned();
        let document_path = ConfigDocumentPath::Host(host_id.clone());
        let relative = relative_path(&document_path).map_err(|_| {
            AppError::configuration_corrupt("Host configuration").with_source(HostGroupDocumentInvalid)
        })?;
        if portable_relative(&relative) != format!("hosts/{host_id}.toml") {
            return Err(
                AppError::configuration_corrupt("Host configuration").with_source(HostGroupDocumentInvalid)
            );
        }
        let Some(source) = read_configuration_file(&path)
            .map_err(|source| AppError::infrastructure_with_source("Reading the host configuration failed", source))?
        else {
            return Err(AppError::conflict("The host configuration changed during the transaction snapshot"));
        };
        super::validation::validate_document(&document_path, &source)
            .map_err(|source| AppError::configuration_corrupt("Host configuration").with_source(source))?;
        let value: toml::Value = toml::from_str(&source)
            .map_err(|source| AppError::configuration_corrupt("Host configuration").with_source(source))?;
        let group_id = value
            .get("group_id")
            .and_then(toml::Value::as_str)
            .map(str::to_owned);
        if group_id
            .as_ref()
            .is_some_and(|group_id| !group_ids.contains(group_id))
        {
            return Err(
                AppError::configuration_corrupt("Host configuration").with_source(HostGroupDocumentInvalid)
            );
        }
        let supported = value
            .get("protocol")
            .and_then(toml::Value::as_str)
            .is_some_and(super::validation::is_builtin_host_type);
        let snapshot = HostDocumentSnapshot {
            supported,
            revision: revision_for(&source),
            source,
            group_id,
        };
        if hosts.insert(host_id, snapshot).is_some() {
            return Err(
                AppError::configuration_corrupt("Host configuration").with_source(HostGroupDocumentInvalid)
            );
        }
    }
    Ok(hosts)
}

fn validate_complete_host_revision_set(
    actual: &BTreeMap<String, HostDocumentSnapshot>,
    expected_hosts: &[HostDocumentRevision],
) -> AppResult<()> {
    let mut expected = BTreeMap::new();
    for host in expected_hosts {
        if expected
            .insert(host.host_id.as_str(), host.revision.as_str())
            .is_some()
        {
            return Err(AppError::invalid("The host revision list contains a duplicate ID"));
        }
    }
    let known = actual
        .iter()
        .filter(|(_, host)| host.supported)
        .collect::<Vec<_>>();
    if known.len() != expected.len()
        || known.iter().any(|(host_id, host)| {
            expected.get(host_id.as_str()).copied() != Some(host.revision.as_str())
        })
    {
        return Err(AppError::conflict("The host list changed; refresh the groups and try again"));
    }
    Ok(())
}

fn rewrite_host_group(source: &str, destination_group_id: Option<&str>) -> AppResult<String> {
    let mut document = source
        .parse::<DocumentMut>()
        .map_err(|source| AppError::configuration_corrupt("Host configuration").with_source(source))?;
    let table = document.as_table_mut();
    match destination_group_id {
        Some(group_id) => table["group_id"] = toml_edit::value(group_id),
        None => {
            table.remove("group_id");
        }
    }
    table["updated_at"] = toml_edit::value(unix_millis_string());
    Ok(document.to_string())
}

fn remove_group_from_source(source: &str, group_id: &str) -> AppResult<String> {
    let mut document = source
        .parse::<DocumentMut>()
        .map_err(|source| AppError::configuration_corrupt("Host group").with_source(source))?;
    let groups_item = document.as_table_mut().get_mut("groups").ok_or_else(|| {
        AppError::configuration_corrupt("Host group").with_source(HostGroupDocumentInvalid)
    })?;
    if let Some(groups) = groups_item.as_array_of_tables_mut() {
        let index = groups
            .iter()
            .position(|group| group.get("id").and_then(Item::as_str) == Some(group_id))
            .ok_or_else(|| AppError::not_found("The host group does not exist"))?;
        groups.remove(index);
    } else if let Some(groups) = groups_item.as_value_mut().and_then(Value::as_array_mut) {
        let index = groups
            .iter()
            .position(|group| {
                group
                    .as_inline_table()
                    .and_then(|group| group.get("id"))
                    .and_then(Value::as_str)
                    == Some(group_id)
            })
            .ok_or_else(|| AppError::not_found("The host group does not exist"))?;
        groups.remove(index);
    } else {
        return Err(
            AppError::configuration_corrupt("Host group").with_source(HostGroupDocumentInvalid)
        );
    }
    Ok(document.to_string())
}

fn hosts_directory_exists(root: &Path) -> AppResult<bool> {
    let directory = root.join("hosts");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_dir() => Ok(true),
        Ok(_) => {
            Err(AppError::configuration_corrupt("Host catalog").with_source(HostGroupDocumentInvalid))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(AppError::infrastructure_with_source(
            "Reading the host directory failed",
            source,
        )),
    }
}

fn portable_relative(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn write_host_group_journal(root: &Path, journal: &HostGroupJournal) -> AppResult<()> {
    let bytes = serde_json::to_vec(journal)
        .map_err(|source| AppError::infrastructure_with_source("Encoding the host group transaction failed", source))?;
    if bytes.len() as u64 > MAX_HOST_GROUP_JOURNAL_BYTES {
        return Err(AppError::invalid("The host group transaction exceeds the safety limit"));
    }
    let path = root.join(HOST_GROUP_JOURNAL);
    let parent = path
        .parent()
        .ok_or_else(|| AppError::invalid("The host group transaction path is invalid"))?;
    fs::create_dir_all(parent).map_err(|source| {
        AppError::infrastructure_with_source("Creating the host group transaction directory failed", source)
    })?;
    let metadata = fs::symlink_metadata(parent).map_err(|source| {
        AppError::infrastructure_with_source("Checking the host group transaction directory failed", source)
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(AppError::configuration_corrupt("Host group transaction directory")
            .with_source(HostGroupJournalInvalid));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|source| {
            AppError::infrastructure_with_source("Protecting the host group transaction directory failed", source)
        })?;
    }
    atomic_replace(
        root,
        Path::new(HOST_GROUP_JOURNAL),
        &bytes,
        || match fs::symlink_metadata(&path) {
            Ok(_) => Err(AppError::configuration_corrupt("A host group transaction needs recovery")
                .with_source(HostGroupTransactionPending)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(CommitMode::CreateNew),
            Err(source) => Err(AppError::infrastructure_with_source(
                "Checking the host group transaction file failed",
                source,
            )),
        },
    )
}

fn read_host_group_journal(
    root: &Path,
) -> AppResult<Option<HostGroupJournal>> {
    let transaction_directory = root.join(".storage-transactions");
    match fs::symlink_metadata(&transaction_directory) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            return Err(AppError::configuration_corrupt("Host group transaction directory")
                .with_source(HostGroupJournalInvalid));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Checking the host group transaction directory failed",
                source,
            ));
        }
    }
    let path = root.join(HOST_GROUP_JOURNAL);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Reading the host group transaction state failed",
                source,
            ));
        }
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_file()
        || metadata.len() > MAX_HOST_GROUP_JOURNAL_BYTES
    {
        return Err(AppError::configuration_corrupt("A host group transaction file is invalid")
            .with_source(HostGroupJournalInvalid));
    }
    let mut file = fs::File::open(&path)
        .map_err(|source| AppError::infrastructure_with_source("Reading the host group transaction failed", source))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.by_ref()
        .take(MAX_HOST_GROUP_JOURNAL_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| AppError::infrastructure_with_source("Reading the host group transaction failed", source))?;
    if bytes.len() as u64 > MAX_HOST_GROUP_JOURNAL_BYTES {
        return Err(AppError::configuration_corrupt("A host group transaction file is invalid")
            .with_source(HostGroupJournalInvalid));
    }
    let journal: HostGroupJournal = serde_json::from_slice(&bytes).map_err(|source| {
        AppError::configuration_corrupt("A host group transaction file is invalid").with_source(source)
    })?;
    validate_host_group_journal(&journal)?;
    Ok(Some(journal))
}

fn validate_host_group_journal(
    journal: &HostGroupJournal,
) -> AppResult<()> {
    if journal.schema_version != 1
        || !is_safe_group_id(&journal.operation.deleted_group_id)
        || (journal.operation.delete_hosts && journal.operation.destination_group_id.is_some())
        || journal
            .operation
            .destination_group_id
            .as_deref()
            .is_some_and(|id| {
                !is_safe_group_id(id) || id == journal.operation.deleted_group_id.as_str()
            })
        || journal.entries.is_empty()
    {
        return Err(invalid_journal());
    }
    let mut paths = BTreeSet::new();
    let mut group_after = None;
    for (index, entry) in journal.entries.iter().enumerate() {
        if !is_sha256_hex(&entry.before_revision) || !paths.insert(entry.relative_path.as_str()) {
            return Err(invalid_journal());
        }
        let (relative, document_path) = journal_entry_path(&entry.relative_path)?;
        match &document_path {
            ConfigDocumentPath::Host(id) => {
                if index + 1 == journal.entries.len()
                    || id.is_empty()
                    || portable_relative(&relative) != entry.relative_path
                {
                    return Err(invalid_journal());
                }
                if journal.operation.delete_hosts {
                    if entry.after_source.is_some() {
                        return Err(invalid_journal());
                    }
                } else {
                    let Some(after_source) = entry.after_source.as_deref() else {
                        return Err(invalid_journal());
                    };
                    super::validation::validate_document(
                        &document_path,
                        after_source,
                    )
                    .map_err(|source| {
                        AppError::configuration_corrupt("A host group transaction file is invalid").with_source(source)
                    })?;
                    let host: toml::Value = toml::from_str(after_source).map_err(|source| {
                        AppError::configuration_corrupt("A host group transaction file is invalid").with_source(source)
                    })?;
                    let after_group = host.get("group_id").and_then(toml::Value::as_str);
                    if after_group != journal.operation.destination_group_id.as_deref() {
                        return Err(invalid_journal());
                    }
                }
            }
            ConfigDocumentPath::HostGroups => {
                let Some(after_source) = entry.after_source.as_deref() else {
                    return Err(invalid_journal());
                };
                if index + 1 != journal.entries.len() || group_after.is_some() {
                    return Err(invalid_journal());
                }
                super::validation::validate_document(
                    &document_path,
                    after_source,
                )
                .map_err(|source| {
                    AppError::configuration_corrupt("A host group transaction file is invalid").with_source(source)
                })?;
                let groups = parse_group_ids(after_source)?;
                if groups.contains(&journal.operation.deleted_group_id)
                    || journal
                        .operation
                        .destination_group_id
                        .as_ref()
                        .is_some_and(|destination| !groups.contains(destination))
                {
                    return Err(invalid_journal());
                }
                group_after = Some(after_source);
            }
            _ => return Err(invalid_journal()),
        }
    }
    if group_after.is_none() {
        return Err(invalid_journal());
    }
    Ok(())
}

fn journal_entry_path(relative: &str) -> AppResult<(PathBuf, ConfigDocumentPath)> {
    if relative == "hosts/groups.toml" {
        return Ok((
            PathBuf::from("hosts/groups.toml"),
            ConfigDocumentPath::HostGroups,
        ));
    }
    let id = relative
        .strip_prefix("hosts/")
        .and_then(|value| value.strip_suffix(".toml"))
        .filter(|value| !value.is_empty() && !value.contains('/') && !value.contains('\\'))
        .ok_or_else(invalid_journal)?;
    let document_path = ConfigDocumentPath::Host(id.to_owned());
    let path = relative_path(&document_path).map_err(|_| invalid_journal())?;
    if portable_relative(&path) != relative {
        return Err(invalid_journal());
    }
    Ok((path, document_path))
}

fn apply_host_group_journal_locked(
    root: &Path,
) -> AppResult<()> {
    let Some(journal) = read_host_group_journal(root)? else {
        return Ok(());
    };
    if !hosts_directory_exists(root)? {
        return Err(AppError::configuration_corrupt("The host group transaction target is invalid")
            .with_source(HostGroupJournalInvalid));
    }
    for entry in &journal.entries {
        let (relative, document_path) = journal_entry_path(&entry.relative_path)?;
        let path = safe_join(root, &relative)?;
        if final_path_is_symlink(&path).map_err(|source| {
            AppError::infrastructure_with_source("Checking the host group transaction target failed", source)
        })? {
            return Err(AppError::configuration_corrupt("The host group transaction target is invalid")
                .with_source(HostGroupJournalInvalid));
        }
        let current = read_configuration_file(&path).map_err(|source| {
            AppError::infrastructure_with_source("Reading the host group transaction target failed", source)
        })?;
        let Some(after_source) = entry.after_source.as_deref() else {
            let Some(current) = current else {
                continue;
            };
            let current_revision = revision_for(&current);
            if current_revision.as_str() != entry.before_revision {
                return Err(AppError::conflict("The host configuration was changed externally during the group transaction"));
            }
            super::validation::validate_document(
                &document_path,
                &current,
            )
            .map_err(|source| {
                AppError::configuration_corrupt("The host group transaction target is invalid").with_source(source)
            })?;
            validate_journal_before_source(&journal.operation, &document_path, &current)?;
            match remove_file_with_parent_sync(&path) {
                Ok(()) => {}
                Err(AtomicCommitError::NotCommitted(source))
                    if source.kind() == io::ErrorKind::NotFound =>
                {
                    return Err(AppError::conflict("The host configuration was deleted during the group transaction"));
                }
                Err(AtomicCommitError::NotCommitted(source)) => {
                    return Err(AppError::infrastructure_with_source(
                        "Deleting the configuration of a host in the group failed",
                        source,
                    ));
                }
                Err(AtomicCommitError::CommitUnknown(source)) => {
                    return Err(AppError::outcome_unknown_with_source(
                        "The result of deleting the hosts in the group is unknown; keep the recovery files and reload",
                        source,
                    ));
                }
            }
            continue;
        };
        let Some(current) = current else {
            return Err(AppError::conflict("The host configuration was deleted during the group transaction"));
        };
        let current_revision = revision_for(&current);
        let after_revision = revision_for(after_source);
        if current_revision == after_revision {
            continue;
        }
        if current_revision.as_str() != entry.before_revision {
            return Err(AppError::conflict("The host configuration was changed externally during the group transaction"));
        }
        super::validation::validate_document(&document_path, &current)
            .map_err(|source| {
                AppError::configuration_corrupt("The host group transaction target is invalid").with_source(source)
            })?;
        validate_journal_before_source(&journal.operation, &document_path, &current)?;
        super::validation::validate_document(
            &document_path,
            after_source,
        )
        .map_err(|source| {
            AppError::configuration_corrupt("A host group transaction file is invalid").with_source(source)
        })?;
        atomic_replace(root, &relative, after_source.as_bytes(), || {
            if final_path_is_symlink(&path).map_err(|source| {
                AppError::infrastructure_with_source("Checking the host group transaction target failed", source)
            })? {
                return Err(AppError::conflict("A symbolic link configuration cannot be overwritten by a group transaction"));
            }
            let latest = read_configuration_file(&path).map_err(|source| {
                AppError::infrastructure_with_source("Reading the group transaction target again failed", source)
            })?;
            match latest.as_deref() {
                Some(source) if revision_for(source).as_str() == entry.before_revision => {
                    Ok(CommitMode::ReplaceExisting)
                }
                Some(source) if revision_for(source) == after_revision => {
                    Ok(CommitMode::ReplaceExisting)
                }
                _ => Err(AppError::conflict("The host configuration was changed externally during the group transaction")),
            }
        })?;
    }
    Ok(())
}

fn validate_journal_before_source(
    operation: &HostGroupOperation,
    path: &ConfigDocumentPath,
    source: &str,
) -> AppResult<()> {
    match path {
        ConfigDocumentPath::Host(_) => {
            let host: toml::Value = toml::from_str(source).map_err(|source| {
                AppError::configuration_corrupt("The host group transaction target is invalid").with_source(source)
            })?;
            if host.get("group_id").and_then(toml::Value::as_str)
                != Some(operation.deleted_group_id.as_str())
            {
                return Err(AppError::conflict("The host configuration does not match the original group transaction state"));
            }
        }
        ConfigDocumentPath::HostGroups => {
            let group_ids = parse_group_ids(source)?;
            if !group_ids.contains(&operation.deleted_group_id)
                || operation
                    .destination_group_id
                    .as_ref()
                    .is_some_and(|destination| !group_ids.contains(destination))
            {
                return Err(AppError::conflict("The host groups do not match the original transaction state"));
            }
        }
        _ => return Err(invalid_journal()),
    }
    Ok(())
}

fn remove_host_group_journal(root: &Path) -> AppResult<()> {
    let path = root.join(HOST_GROUP_JOURNAL);
    match remove_file_with_parent_sync(&path) {
        Ok(()) => Ok(()),
        Err(AtomicCommitError::NotCommitted(source)) => Err(AppError::infrastructure_with_source(
            "Cleaning up the host group transaction file failed",
            source,
        )),
        Err(AtomicCommitError::CommitUnknown(source)) => {
            Err(AppError::outcome_unknown_with_source(
                "The host group transaction cleanup is unknown; reload the recovery state",
                source,
            ))
        }
    }
}

#[derive(Debug, Deserialize)]
struct GroupsFile {
    schema_version: u32,
    #[serde(default)]
    groups: Vec<GroupFile>,
}

#[derive(Debug, Deserialize)]
struct GroupFile {
    id: String,
    name: String,
    sort_order: i64,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HostGroupJournal {
    schema_version: u32,
    operation: HostGroupOperation,
    entries: Vec<HostGroupJournalEntry>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HostGroupOperation {
    deleted_group_id: String,
    destination_group_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    delete_hosts: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct HostGroupJournalEntry {
    relative_path: String,
    before_revision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after_source: Option<String>,
}

fn invalid_journal() -> AppError {
    AppError::configuration_corrupt("A host group transaction file is invalid").with_source(HostGroupJournalInvalid)
}

fn is_safe_group_id(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

#[derive(Debug)]
struct HostGroupRecoveryFailure {
    original: AppError,
    recovery: AppError,
}

impl std::fmt::Display for HostGroupRecoveryFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "First apply error code of the group transaction {:?}, recovery error code {:?}",
            self.original.public_code(),
            self.recovery.public_code()
        )
    }
}

impl Error for HostGroupRecoveryFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.recovery)
    }
}

#[derive(Debug)]
struct HostGroupDocumentInvalid;

impl std::fmt::Display for HostGroupDocumentInvalid {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("The host group document structure is invalid")
    }
}

impl Error for HostGroupDocumentInvalid {}

#[derive(Debug)]
struct HostGroupTransactionPending;

impl std::fmt::Display for HostGroupTransactionPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("A host group transaction is waiting for recovery")
    }
}

impl Error for HostGroupTransactionPending {}

#[derive(Debug)]
struct HostGroupJournalInvalid;

impl std::fmt::Display for HostGroupJournalInvalid {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("The host group transaction journal is invalid")
    }
}

impl Error for HostGroupJournalInvalid {}

#[cfg(test)]
#[path = "../../tests/support/host_group_transaction_unit.rs"]
mod tests;
