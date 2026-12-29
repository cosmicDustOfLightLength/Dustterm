//! Host and group files, schema v3.

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{
        HostConnectionRepository,
        management::{
            DeletedHostGroupSnapshot, HostAuthenticationMode, HostCatalog,
            HostCredentialReferenceCoverage, HostDocumentRevision, HostDraft, HostGroup,
            HostGroupDeletionReceipt, HostGroupDraft, HostGroupSnapshot, HostManagementRepository,
            HostSftpOptions, HostTerminalOptions, ManagedHost,
            collect_managed_host_credential_references,
            host_note_is_valid, is_reserved_serial_host_tag, normalize_host_note,
        },
        reachability::{AliveCheck, AliveCheckMethod},
    },
    preferences::ConfigurationRepository,
};
use dustterm_domain::{
    connections::{
        CredentialRef, HostConnectionProfile, HostEndpoint, RemoteProtocol, RemoteShellDialect, SshAuthentication, SshHostKeyPolicy,
        credentials::{CredentialMaterial, CredentialReference},
        is_valid_private_key_path, is_valid_private_key_path_str,
    },
    identity::HostId,
    preferences::{ConfigDocument, ConfigDocumentPath, ConfigRevision, ConfigurationMode},
    sessions::{
        SerialDataBits, SerialFlowControl, SerialParity, SerialSessionTarget, SerialStopBits,
    },
};
use serde::Deserialize;
use tokio::task;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value};

use crate::configuration::ConfigurationStore;

mod credential_cleanup;
mod local_hosts;

pub use credential_cleanup::AtomicHostCredentialCleanup;

const HOST_SCHEMA_VERSION: u32 = 3;
const GROUP_SCHEMA_VERSION: u32 = 1;

#[derive(Clone)]
pub struct HostConfigurationRepository {
    configuration: Arc<dyn ConfigurationRepository>,
    store: ConfigurationStore,
    root: PathBuf,
}

#[derive(Debug, Deserialize)]
struct HostFile {
    schema_version: u32,
    protocol: String,
    id: String,
    group_id: Option<String>,
    icon: Option<String>,
    name: String,
    #[serde(default)]
    note: Option<String>,
    host: Option<String>,
    port: Option<u16>,
    username: Option<String>,
    serial: Option<SerialOptionsFile>,
    auth_type: String,
    credential_ref: Option<String>,
    secret_ref: Option<String>,
    key_passphrase_ref: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    ssh_options: SshOptionsFile,
    alive_check: Option<AliveCheckFile>,
    sort_order: i64,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Deserialize)]
struct AliveCheckFile {
    method: String,
    interval_seconds: u32,
}

#[derive(Debug, Deserialize)]
struct SerialOptionsFile {
    device: String,
    baud_rate: u32,
    data_bits: u8,
    stop_bits: u8,
    parity: String,
    flow_control: String,
}

#[derive(Debug, Default, Deserialize)]
struct SshOptionsFile {
    #[serde(default)]
    terminal: TerminalOptionsFile,
    #[serde(default)]
    sftp: SftpOptionsFile,
}

#[derive(Debug, Deserialize)]
struct TerminalOptionsFile {
    #[serde(default = "default_connect_timeout_seconds")]
    connect_timeout_seconds: u16,
    #[serde(default = "default_keepalive_seconds")]
    keepalive_seconds: u16,
    term: Option<String>,
    working_directory: Option<String>,
    #[serde(default)]
    forward_agent: bool,
    #[serde(default)]
    host_key_policy: SshHostKeyPolicy,
    #[serde(default = "default_shell_integration")]
    shell_integration: bool,
}

impl Default for TerminalOptionsFile {
    fn default() -> Self {
        Self {
            connect_timeout_seconds: default_connect_timeout_seconds(),
            keepalive_seconds: default_keepalive_seconds(),
            term: None,
            working_directory: None,
            forward_agent: false,
            host_key_policy: SshHostKeyPolicy::default(),
            shell_integration: default_shell_integration(),
        }
    }
}

fn default_shell_integration() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct SftpOptionsFile {
    #[serde(default = "default_sftp_enabled")]
    enabled: bool,
    local_start_directory: Option<String>,
    remote_start_directory: Option<String>,
    #[serde(default = "default_preserve_mtime")]
    preserve_mtime: bool,
    #[serde(default)]
    follow_source_symlinks: bool,
    concurrency: Option<u16>,
}

impl Default for SftpOptionsFile {
    fn default() -> Self {
        Self {
            enabled: default_sftp_enabled(),
            local_start_directory: None,
            remote_start_directory: None,
            preserve_mtime: default_preserve_mtime(),
            follow_source_symlinks: false,
            concurrency: None,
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
    #[serde(default)]
    icon: Option<String>,
    sort_order: i64,
    created_at: String,
    updated_at: String,
}

impl HostConfigurationRepository {
    pub fn new(store: ConfigurationStore) -> Self {
        let configuration: Arc<dyn ConfigurationRepository> = Arc::new(store.clone());
        let root = store.root().to_path_buf();
        Self {
            configuration,
            store,
            root,
        }
    }

    fn decode_host(document: ConfigDocument, requested_id: &HostId) -> AppResult<ManagedHost> {
        let file = parse_host_file(&document.source)?;
        if file.id != requested_id.as_str() {
            return Err(corrupt_host(HostDocumentError::PathMismatch));
        }
        let protocol = parse_protocol(&file.protocol)?;
        let host_id = HostId::parse(&file.id).map_err(corrupt_host)?;
        let (authentication_mode, authentication) = decode_authentication(
            protocol,
            &file.auth_type,
            file.credential_ref.as_deref(),
            file.secret_ref.as_deref(),
            file.key_passphrase_ref.as_deref(),
            CredentialReferenceContext {
                host_id: &host_id,
                kind: "ssh-host",
                scope: "target",
            },
        )?;
        if file.tags.iter().any(|tag| is_reserved_serial_host_tag(tag)) {
            return Err(corrupt_host(HostDocumentError::InvalidSerialSettings));
        }
        let (endpoint, serial) = decode_endpoint(protocol, &file)?;
        Ok(ManagedHost {
            icon: file.icon,
            id: host_id,
            group_id: file.group_id,
            name: file.name,
            note: normalize_host_note(file.note),
            protocol,
            endpoint,
            authentication,
            authentication_mode,
            serial,
            tags: file.tags,
            sort_order: file.sort_order,
            alive_check: file.alive_check.as_ref().and_then(decode_alive_check),
            connect_timeout_ms: u64::from(file.ssh_options.terminal.connect_timeout_seconds) * 1000,
            keepalive_interval_ms: (file.ssh_options.terminal.keepalive_seconds != 0)
                .then_some(u64::from(file.ssh_options.terminal.keepalive_seconds) * 1000),
            terminal_options: HostTerminalOptions {
                term: file.ssh_options.terminal.term.clone(),
                initial_working_directory: file.ssh_options.terminal.working_directory.clone(),
                forward_agent: file.ssh_options.terminal.forward_agent,
                host_key_policy: file.ssh_options.terminal.host_key_policy,
                plain_shell: !file.ssh_options.terminal.shell_integration,
            },
            sftp_options: HostSftpOptions {
                enabled: HostSftpOptions::enabled_for(protocol, file.ssh_options.sftp.enabled),
                local_start_directory: file
                    .ssh_options
                    .sftp
                    .local_start_directory
                    .as_deref()
                    .map(PathBuf::from),
                remote_start_directory: file.ssh_options.sftp.remote_start_directory.clone(),
                preserve_mtime: file.ssh_options.sftp.preserve_mtime,
                follow_source_symlinks: file.ssh_options.sftp.follow_source_symlinks,
                concurrency: file.ssh_options.sftp.concurrency,
            },
            created_at: file.created_at,
            updated_at: file.updated_at,
            revision: document.revision,
        })
    }

    async fn host_document_snapshot(&self) -> AppResult<Vec<(HostId, ConfigDocument)>> {
        let repository = self.clone();
        task::spawn_blocking(move || repository.host_document_snapshot_locked())
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The host directory scan task ended unexpectedly", source)
            })?
    }

    fn host_document_snapshot_locked(&self) -> AppResult<Vec<(HostId, ConfigDocument)>> {
        let storage = self.store.storage_coordinator();
        let lock = storage.lock().map_err(|source| {
            AppError::infrastructure_with_source("Could not lock the host configuration directory", source)
        })?;
        self.store.ensure_host_documents_readable_locked(&lock)?;
        let ids = enumerate_host_ids(&self.root.join("hosts"))?;
        let mut documents = Vec::with_capacity(ids.len());
        for id in ids {
            let document = self
                .store
                .read_host_document_in_snapshot_locked(&lock, id.as_str())?
                .ok_or_else(|| AppError::conflict("The host directory changed while it was being read; refresh and try again"))?;
            documents.push((id, document));
        }
        Ok(documents)
    }

    async fn editable_document(
        &self,
        id: &HostId,
        expected_revision: Option<&ConfigRevision>,
    ) -> AppResult<(DocumentMut, Option<ConfigDocument>)> {
        let path = ConfigDocumentPath::Host(id.as_str().to_owned());
        let existing = self.configuration.read(path).await?;
        match (expected_revision, existing.as_ref()) {
            (None, None) => Ok((DocumentMut::new(), None)),
            (Some(expected), Some(document)) if expected == &document.revision => {
                let parsed = document
                    .source
                    .parse::<DocumentMut>()
                    .map_err(corrupt_host)?;
                Ok((parsed, existing))
            }
            (None, Some(_)) | (Some(_), None) | (Some(_), Some(_)) => Err(AppError::conflict(
                "The host configuration was changed by another action; reload it before saving",
            )),
        }
    }
}

impl HostConfigurationRepository {
    fn document_is_supported(document: &ConfigDocument) -> AppResult<bool> {
        let value = toml::from_str::<toml::Value>(&document.source).map_err(corrupt_host)?;
        value
            .get("protocol")
            .and_then(toml::Value::as_str)
            .map(crate::configuration::is_builtin_host_type)
            .ok_or_else(|| AppError::configuration_corrupt("Host configuration"))
    }
}

#[async_trait]
impl HostManagementRepository for HostConfigurationRepository {
    async fn ensure_host_writable(&self) -> AppResult<()> {
        if self.configuration.recovery_state().mode == ConfigurationMode::ReadOnlyRecovery {
            return Err(AppError::configuration_corrupt("The host configuration must be recovered first"));
        }
        Ok(())
    }

    async fn list_hosts(&self) -> AppResult<Vec<ManagedHost>> {
        let snapshot = self.host_document_snapshot().await?;
        let mut hosts = Vec::with_capacity(snapshot.len());
        for (id, document) in snapshot {
            self.store
                .validate_host_document(id.as_str(), &document.source)?;
            if Self::document_is_local(&document)? {
                Self::decode_local_host(document, &id)?;
            } else if Self::document_is_supported(&document)? {
                hosts.push(Self::decode_host(document, &id)?);
            }
        }
        Ok(hosts)
    }

    async fn list_catalog(&self) -> AppResult<HostCatalog> {
        let snapshot = self.host_document_snapshot().await?;
        let mut catalog = HostCatalog::default();
        for (id, document) in snapshot {
            self.store
                .validate_host_document(id.as_str(), &document.source)?;
            if Self::document_is_local(&document)? {
                catalog
                    .local_hosts
                    .push(Self::decode_local_host(document, &id)?);
            } else if Self::document_is_supported(&document)? {
                catalog.hosts.push(Self::decode_host(document, &id)?);
            }
        }
        Ok(catalog)
    }

    async fn load_host(&self, host_id: &HostId) -> AppResult<Option<ManagedHost>> {
        let document = self
            .configuration
            .read(ConfigDocumentPath::Host(host_id.as_str().to_owned()))
            .await?;
        match document {
            Some(document) if Self::document_is_local(&document)? => {
                Self::decode_local_host(document, host_id)?;
                Ok(None)
            }
            Some(document) => {
                self.store
                    .validate_host_document(host_id.as_str(), &document.source)?;
                if Self::document_is_supported(&document)? {
                    Self::decode_host(document, host_id).map(Some)
                } else {
                    Ok(None)
                }
            }
            None => Ok(None),
        }
    }

    async fn credential_reference_coverage(&self) -> AppResult<HostCredentialReferenceCoverage> {
        self.scan_credential_reference_coverage().await
    }

    async fn list_local_hosts(
        &self,
    ) -> AppResult<Vec<dustterm_application::connections::management::ManagedLocalHost>> {
        self.list_local_host_records().await
    }

    async fn load_local_host(
        &self,
        host_id: &HostId,
    ) -> AppResult<Option<dustterm_application::connections::management::ManagedLocalHost>> {
        self.load_local_host_record(host_id).await
    }

    async fn save_local_host(
        &self,
        host_id: HostId,
        draft: dustterm_application::connections::management::LocalHostDraft,
        environment_ref: Option<CredentialRef>,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<dustterm_application::connections::management::ManagedLocalHost> {
        self.save_local_host_record(host_id, draft, environment_ref, expected_revision)
            .await
    }

    async fn delete_local_host(
        &self,
        host_id: &HostId,
        expected_revision: &ConfigRevision,
    ) -> AppResult<dustterm_application::connections::management::ManagedLocalHost> {
        self.delete_local_host_record(host_id, expected_revision)
            .await
    }

    async fn acquire_local_host_operation(&self) -> AppResult<Box<dyn Send>> {
        let store = self.store.clone();
        let file = task::spawn_blocking(move || store.acquire_local_host_operation())
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("Obtaining the local host operation lock failed", source)
            })??;
        Ok(Box::new(file))
    }

    async fn begin_local_host_recovery(
        &self,
        token: &dustterm_application::connections::management::LocalHostSaveRecoveryToken,
    ) -> AppResult<()> {
        let store = self.store.clone();
        let token = token.clone();
        task::spawn_blocking(move || store.begin_local_host_recovery(&token))
            .await
            .map_err(|source| {
                AppError::outcome_unknown_with_source("The result of registering the local host recovery record is unknown", source)
            })?
    }

    async fn pending_local_host_recovery(
        &self,
    ) -> AppResult<Option<dustterm_application::connections::management::LocalHostSaveRecoveryToken>>
    {
        let store = self.store.clone();
        task::spawn_blocking(move || store.pending_local_host_recovery())
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("Reading the local host recovery record failed", source)
            })?
    }

    async fn finish_local_host_recovery(
        &self,
        token: &dustterm_application::connections::management::LocalHostSaveRecoveryToken,
    ) -> AppResult<()> {
        let store = self.store.clone();
        let token = token.clone();
        task::spawn_blocking(move || store.finish_local_host_recovery(&token))
            .await
            .map_err(|source| {
                AppError::outcome_unknown_with_source("The cleanup of the local host recovery record is unknown", source)
            })?
    }

    async fn save_host(
        &self,
        host_id: HostId,
        draft: HostDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ManagedHost> {
        let (mut document, existing) = self
            .editable_document(&host_id, expected_revision.as_ref())
            .await?;
        if let Some(current) = existing.as_ref()
            && (Self::document_is_local(current)? || !Self::document_is_supported(current)?)
        {
            return Err(AppError::conflict("The host identifier is used by a local host"));
        }
        let now = timestamp_now();
        if existing.is_none() {
            set_integer(
                document.as_table_mut(),
                "schema_version",
                i64::from(HOST_SCHEMA_VERSION),
            );
            set_string(document.as_table_mut(), "created_at", &now);
            let ssh_options = ensure_table(document.as_table_mut(), "ssh_options")?;
            let terminal = ensure_table(ssh_options, "terminal")?;
            set_value(terminal, "connect_timeout_seconds", Value::from(30));
            set_value(
                terminal,
                "keepalive_seconds",
                Value::from(i64::from(
                    dustterm_domain::connections::DEFAULT_SSH_KEEPALIVE_SECONDS,
                )),
            );
        }
        apply_host_draft(&mut document, &host_id, draft, &now)?;

        let path = ConfigDocumentPath::Host(host_id.as_str().to_owned());
        let revision = self
            .configuration
            .write(path.clone(), document.to_string(), expected_revision)
            .await?;
        let saved = self
            .configuration
            .read(path)
            .await?
            .ok_or_else(|| AppError::infrastructure("The saved host configuration could not be reloaded"))?;
        if saved.revision != revision {
            return Err(AppError::conflict("The host configuration changed again after saving; reload it"));
        }
        Self::decode_host(saved, &host_id)
    }

    async fn move_host_to_group(
        &self,
        host_id: HostId,
        group_id: Option<String>,
        expected_revision: ConfigRevision,
    ) -> AppResult<()> {
        let (mut document, _) = self
            .editable_document(&host_id, Some(&expected_revision))
            .await?;
        let root = document.as_table_mut();
        set_optional_string(root, "group_id", group_id.as_deref());
        set_string(root, "updated_at", &timestamp_now());
        self.configuration
            .write(
                ConfigDocumentPath::Host(host_id.as_str().to_owned()),
                document.to_string(),
                Some(expected_revision),
            )
            .await?;
        Ok(())
    }

    async fn delete_host(
        &self,
        host_id: &HostId,
        expected_revision: &ConfigRevision,
    ) -> AppResult<ManagedHost> {
        self.ensure_host_writable().await?;
        let host = self
            .load_host(host_id)
            .await?
            .ok_or_else(|| AppError::not_found("The connection host does not exist"))?;
        if &host.revision != expected_revision {
            return Err(AppError::conflict("The host configuration was changed by another action; refresh before deleting"));
        }

        let store = self.store.clone();
        let id = host_id.clone();
        let revision = expected_revision.clone();
        let removed = task::spawn_blocking(move || store.delete_host_document(&id, &revision))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The host delete transaction task ended unexpectedly", source)
            })??;
        if !removed {
            return Err(AppError::not_found("The connection host was deleted by another action"));
        }
        Ok(host)
    }

    async fn load_groups(&self) -> AppResult<HostGroupSnapshot> {
        let Some(document) = self
            .configuration
            .read(ConfigDocumentPath::HostGroups)
            .await?
        else {
            return Ok(HostGroupSnapshot::default());
        };
        let groups = parse_groups(&document.source)?;
        Ok(HostGroupSnapshot {
            groups,
            revision: Some(document.revision),
        })
    }

    async fn save_group(
        &self,
        draft: HostGroupDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<HostGroupSnapshot> {
        let existing = self
            .configuration
            .read(ConfigDocumentPath::HostGroups)
            .await?;
        let mut document = match (expected_revision.as_ref(), existing.as_ref()) {
            (None, None) => DocumentMut::new(),
            (Some(expected), Some(current)) if expected == &current.revision => current
                .source
                .parse::<DocumentMut>()
                .map_err(corrupt_groups)?,
            _ => return Err(AppError::conflict("The host group was changed by another action; refresh before saving")),
        };
        let id = draft
            .id
            .ok_or_else(|| AppError::invalid("The host group identifier is missing"))?;
        let name = draft.name.trim();
        if name.is_empty() || name.chars().any(char::is_control) || name.chars().count() > 64 {
            return Err(AppError::invalid("The group name must be 1 to 64 visible characters"));
        }
        if existing.is_none() {
            set_integer(
                document.as_table_mut(),
                "schema_version",
                i64::from(GROUP_SCHEMA_VERSION),
            );
        }
        let groups_item = document
            .as_table_mut()
            .entry("groups")
            .or_insert(Item::ArrayOfTables(ArrayOfTables::new()));
        if groups_item.as_array_of_tables().is_none() {
            return Err(corrupt_groups(HostDocumentError::InvalidGroups));
        }
        let groups = groups_item
            .as_array_of_tables_mut()
            .ok_or_else(|| corrupt_groups(HostDocumentError::InvalidGroups))?;
        let duplicate_name = groups.iter().any(|group| {
            group.get("id").and_then(Item::as_str) != Some(id.as_str())
                && group
                    .get("name")
                    .and_then(Item::as_str)
                    .is_some_and(|candidate| candidate.eq_ignore_ascii_case(name))
        });
        if duplicate_name {
            return Err(AppError::conflict("A host group with this name already exists"));
        }
        let index = groups
            .iter()
            .position(|group| group.get("id").and_then(Item::as_str) == Some(id.as_str()));
        let is_new = index.is_none();
        if is_new {
            groups.push(Table::new());
        }
        let index = index.unwrap_or(groups.len() - 1);
        let group = groups
            .get_mut(index)
            .ok_or_else(|| corrupt_groups(HostDocumentError::InvalidGroups))?;
        let created_at = group
            .get("created_at")
            .and_then(Item::as_str)
            .map(str::to_owned)
            .unwrap_or_else(timestamp_now);
        set_string(group, "id", &id);
        set_string(group, "name", name);
        set_optional_string(group, "icon", draft.icon.as_deref());
        set_integer(group, "sort_order", draft.sort_order);
        set_string(group, "created_at", &created_at);
        set_string(group, "updated_at", &timestamp_now());
        let revision = self
            .configuration
            .write(
                ConfigDocumentPath::HostGroups,
                document.to_string(),
                expected_revision,
            )
            .await?;
        self.load_groups().await.map(|mut snapshot| {
            snapshot.revision = Some(revision);
            snapshot
        })
    }

    async fn delete_group_and_reassign(
        &self,
        group_id: String,
        destination_group_id: Option<String>,
        expected_group_revision: ConfigRevision,
        expected_hosts: Vec<HostDocumentRevision>,
    ) -> AppResult<HostGroupDeletionReceipt> {
        self.ensure_host_writable().await?;
        let store = self.store.clone();
        let result = task::spawn_blocking(move || {
            store.delete_host_group_and_reassign(
                group_id,
                destination_group_id,
                expected_group_revision,
                expected_hosts,
            )
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The group move transaction task ended unexpectedly", source)
        })??;
        let snapshot = HostGroupSnapshot {
            groups: parse_groups(&result.groups.source)?,
            revision: Some(result.groups.revision),
        };
        Ok(HostGroupDeletionReceipt {
            groups: snapshot,
            reassigned_hosts: result.reassigned_hosts,
        })
    }

    async fn delete_group_and_hosts(
        &self,
        group_id: String,
        expected_group_revision: ConfigRevision,
        expected_hosts: Vec<HostDocumentRevision>,
    ) -> AppResult<DeletedHostGroupSnapshot> {
        self.ensure_host_writable().await?;
        let store = self.store.clone();
        let result = task::spawn_blocking(move || {
            store.delete_host_group_and_hosts(group_id, expected_group_revision, expected_hosts)
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The cascading group delete transaction task ended unexpectedly", source)
        })??;
        let snapshot = HostGroupSnapshot {
            groups: parse_groups(&result.groups.source)?,
            revision: Some(result.groups.revision),
        };
        let deleted_hosts = result.deleted_hosts.len();
        let mut deleted_credential_references = Vec::new();
        let mut has_unproven_credentials = false;
        for deleted in result.deleted_hosts {
            let Ok(host_id) = HostId::parse(&deleted.host_id) else {
                has_unproven_credentials = true;
                continue;
            };
            let document = ConfigDocument {
                path: ConfigDocumentPath::Host(deleted.host_id),
                revision: deleted.revision,
                source: deleted.source,
            };
            match Self::document_is_local(&document) {
                Ok(true) => match Self::decode_local_host(document, &host_id) {
                    Ok(local) => deleted_credential_references.extend(local.environment_ref),
                    Err(_) => has_unproven_credentials = true,
                },
                Ok(false) => match Self::decode_host(document, &host_id) {
                    Ok(managed) => deleted_credential_references
                        .extend(collect_managed_host_credential_references(&managed)),
                    Err(_) => has_unproven_credentials = true,
                },
                Err(_) => has_unproven_credentials = true,
            }
        }
        Ok(DeletedHostGroupSnapshot {
            groups: snapshot,
            deleted_hosts,
            deleted_credential_references,
            has_unproven_credentials,
        })
    }
}

#[async_trait]
impl HostConnectionRepository for HostConfigurationRepository {
    async fn load(&self, host_id: &HostId) -> AppResult<HostConnectionProfile> {
        let managed = self
            .load_host(host_id)
            .await?
            .ok_or_else(|| AppError::not_found("The connection host does not exist"))?;
        Ok(HostConnectionProfile {
            host_id: managed.id,
            protocol: managed.protocol,
            endpoint: managed.endpoint,
            authentication: managed.authentication,
            shell_dialect: RemoteShellDialect::Unknown,
            connect_timeout_ms: managed.connect_timeout_ms,
            keepalive_interval_ms: managed.keepalive_interval_ms,
            forward_agent: managed.terminal_options.forward_agent,
            host_key_policy: managed.terminal_options.host_key_policy,
        })
    }
}

fn enumerate_host_ids(directory: &Path) -> AppResult<Vec<HostId>> {
    let metadata = match fs::symlink_metadata(directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Reading the host directory failed",
                source,
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(AppError::conflict("The host directory is not a safe regular directory"));
    }
    let entries = fs::read_dir(directory)
        .map_err(|source| AppError::infrastructure_with_source("Reading the host file list failed", source))?;
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|source| {
            AppError::infrastructure_with_source("Reading the host file list failed", source)
        })?;
        let file_type = entry
            .file_type()
            .map_err(|source| AppError::infrastructure_with_source("Checking the host file failed", source))?;
        if !file_type.is_file() || entry.path().extension() != Some(OsStr::new("toml")) {
            continue;
        }
        let path = entry.path();
        let Some(id) = path.file_stem().and_then(OsStr::to_str) else {
            continue;
        };
        if ConfigDocumentPath::Host(id.to_owned())
            .relative_path()
            .is_err()
        {
            continue;
        }
        ids.push(HostId::parse(id).map_err(corrupt_host)?);
    }
    ids.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    Ok(ids)
}

fn parse_host_file(source: &str) -> AppResult<HostFile> {
    let value = toml::from_str::<toml::Value>(source).map_err(corrupt_host)?;
    if contains_inline_secret(&value) {
        return Err(corrupt_host(HostDocumentError::InlineSecret));
    }
    let file = toml::from_str::<HostFile>(source).map_err(corrupt_host)?;
    if file.schema_version != HOST_SCHEMA_VERSION {
        return Err(corrupt_host(HostDocumentError::UnsupportedSchema));
    }
    if file.protocol.trim().is_empty() {
        return Err(corrupt_host(HostDocumentError::MissingProtocol));
    }
    Ok(file)
}

fn parse_groups(source: &str) -> AppResult<Vec<HostGroup>> {
    let file = toml::from_str::<GroupsFile>(source).map_err(corrupt_groups)?;
    if file.schema_version != GROUP_SCHEMA_VERSION {
        return Err(corrupt_groups(HostDocumentError::UnsupportedSchema));
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut groups = Vec::with_capacity(file.groups.len());
    for group in file.groups {
        if group.id.is_empty() || !is_safe_group_id(&group.id) || !ids.insert(group.id.clone()) {
            return Err(corrupt_groups(HostDocumentError::InvalidGroups));
        }
        groups.push(HostGroup {
            id: group.id,
            name: group.name,
            icon: group.icon,
            sort_order: group.sort_order,
            created_at: group.created_at,
            updated_at: group.updated_at,
        });
    }
    groups.sort_by(|left, right| {
        left.sort_order
            .cmp(&right.sort_order)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
    });
    Ok(groups)
}

struct CredentialReferenceContext<'a> {
    host_id: &'a HostId,
    kind: &'a str,
    scope: &'a str,
}

fn decode_authentication(
    protocol: RemoteProtocol,
    auth_type: &str,
    key_path: Option<&str>,
    secret_ref: Option<&str>,
    passphrase_ref: Option<&str>,
    reference_context: CredentialReferenceContext<'_>,
) -> AppResult<(HostAuthenticationMode, Option<SshAuthentication>)> {
    let CredentialReferenceContext {
        host_id,
        kind: credential_kind,
        scope,
    } = reference_context;
    if key_path.is_some_and(|path| !is_valid_private_key_path_str(path)) {
        return Err(corrupt_host(HostDocumentError::InvalidAuthentication));
    }
    let fields = AuthenticationFieldPresence::new(
        secret_ref.is_some(),
        key_path.is_some(),
        passphrase_ref.is_some(),
    );
    let mode = validate_authentication_fields(protocol, auth_type, fields)
        .map_err(|_| corrupt_host(HostDocumentError::InvalidAuthentication))?;
    if !matches!(protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp) {
        return Ok((mode, None));
    }
    let authentication = match mode {
        HostAuthenticationMode::Agent => Some(SshAuthentication::Agent),
        HostAuthenticationMode::NoAuth => Some(SshAuthentication::NoAuth),
        HostAuthenticationMode::Password => secret_ref
            .map(|reference| {
                decode_credential(
                    reference,
                    host_id,
                    credential_kind,
                    scope,
                    CredentialMaterial::Password,
                )
            })
            .transpose()?
            .map(|secret| SshAuthentication::Password { secret }),
        HostAuthenticationMode::PrivateKey => {
            if key_path.is_some_and(|path| path.starts_with("credential:")) {
                return Err(corrupt_host(HostDocumentError::InvalidCredentialReference));
            }
            let secret = secret_ref
                .map(|reference| {
                    decode_credential(
                        reference,
                        host_id,
                        credential_kind,
                        scope,
                        CredentialMaterial::PrivateKey,
                    )
                })
                .transpose()?;
            let passphrase = passphrase_ref
                .map(|reference| {
                    decode_credential(
                        reference,
                        host_id,
                        credential_kind,
                        scope,
                        CredentialMaterial::KeyPassphrase,
                    )
                })
                .transpose()?;
            Some(SshAuthentication::PrivateKey {
                path: key_path.map(PathBuf::from),
                secret,
                passphrase,
            })
        }
    };
    Ok((mode, authentication))
}

fn decode_credential(
    value: &str,
    host_id: &HostId,
    kind: &str,
    scope: &str,
    material: CredentialMaterial,
) -> AppResult<CredentialRef> {
    let reference = CredentialRef::new(value)
        .map_err(|_| corrupt_host(HostDocumentError::InvalidCredentialReference))?;
    let parsed = CredentialReference::parse(reference.clone()).map_err(corrupt_host)?;
    if parsed.host_id() != host_id
        || parsed.kind().as_str() != kind
        || !scope_matches(scope, parsed.scope().as_str())
        || parsed.material() != material
    {
        return Err(corrupt_host(HostDocumentError::InvalidCredentialReference));
    }
    Ok(reference)
}

fn decode_endpoint(
    protocol: RemoteProtocol,
    file: &HostFile,
) -> AppResult<(HostEndpoint, Option<SerialSessionTarget>)> {
    if protocol == RemoteProtocol::Serial {
        if file.host.is_some() || file.port.is_some() || file.username.is_some() {
            return Err(corrupt_host(HostDocumentError::InvalidSerialSettings));
        }
        let serial = file
            .serial
            .as_ref()
            .ok_or_else(|| corrupt_host(HostDocumentError::InvalidSerialSettings))?;
        let target = decode_serial(serial)?;
        let host = target
            .device
            .to_str()
            .ok_or_else(|| corrupt_host(HostDocumentError::InvalidSerialSettings))?
            .to_owned();
        return Ok((
            HostEndpoint {
                host,
                port: 0,
                username: String::new(),
            },
            Some(target),
        ));
    }

    if file.serial.is_some() {
        return Err(corrupt_host(HostDocumentError::InvalidSerialSettings));
    }
    let endpoint = HostEndpoint {
        host: file
            .host
            .clone()
            .ok_or_else(|| corrupt_host(HostDocumentError::InvalidEndpoint))?,
        port: file
            .port
            .ok_or_else(|| corrupt_host(HostDocumentError::InvalidEndpoint))?,
        username: file
            .username
            .clone()
            .ok_or_else(|| corrupt_host(HostDocumentError::InvalidEndpoint))?,
    };
    Ok((endpoint, None))
}

fn decode_serial(file: &SerialOptionsFile) -> AppResult<SerialSessionTarget> {
    let device = file.device.trim();
    if device.is_empty()
        || device != file.device
        || device.chars().any(char::is_control)
        || !(300..=4_000_000).contains(&file.baud_rate)
    {
        return Err(corrupt_host(HostDocumentError::InvalidSerialSettings));
    }
    let data_bits = match file.data_bits {
        5 => SerialDataBits::Five,
        6 => SerialDataBits::Six,
        7 => SerialDataBits::Seven,
        8 => SerialDataBits::Eight,
        _ => return Err(corrupt_host(HostDocumentError::InvalidSerialSettings)),
    };
    let stop_bits = match file.stop_bits {
        1 => SerialStopBits::One,
        2 => SerialStopBits::Two,
        _ => return Err(corrupt_host(HostDocumentError::InvalidSerialSettings)),
    };
    let parity = match file.parity.as_str() {
        "none" => SerialParity::None,
        "odd" => SerialParity::Odd,
        "even" => SerialParity::Even,
        _ => return Err(corrupt_host(HostDocumentError::InvalidSerialSettings)),
    };
    let flow_control = match file.flow_control.as_str() {
        "none" => SerialFlowControl::None,
        "xonxoff" => SerialFlowControl::Software,
        "rtscts" => SerialFlowControl::Hardware,
        _ => return Err(corrupt_host(HostDocumentError::InvalidSerialSettings)),
    };
    Ok(SerialSessionTarget {
        device: PathBuf::from(device),
        baud_rate: file.baud_rate,
        data_bits,
        stop_bits,
        parity,
        flow_control,
    })
}

/// A check that cannot be read is left out: the host itself still works.
fn decode_alive_check(file: &AliveCheckFile) -> Option<AliveCheck> {
    let method = match file.method.as_str() {
        "ping" => AliveCheckMethod::Ping,
        "port" => AliveCheckMethod::Port,
        "ping-or-port" => AliveCheckMethod::PingOrPort,
        _ => return None,
    };
    AliveCheck::INTERVAL_SECONDS
        .contains(&file.interval_seconds)
        .then_some(AliveCheck {
            method,
            interval_seconds: file.interval_seconds,
        })
}

fn write_alive_check(root: &mut Table, check: Option<AliveCheck>) -> AppResult<()> {
    let Some(check) = check else {
        root.remove("alive_check");
        return Ok(());
    };
    let table = ensure_table(root, "alive_check")?;
    set_string(
        table,
        "method",
        match check.method {
            AliveCheckMethod::Ping => "ping",
            AliveCheckMethod::Port => "port",
            AliveCheckMethod::PingOrPort => "ping-or-port",
        },
    );
    set_integer(table, "interval_seconds", i64::from(check.interval_seconds));
    Ok(())
}

fn apply_host_draft(
    document: &mut DocumentMut,
    host_id: &HostId,
    draft: HostDraft,
    now: &str,
) -> AppResult<()> {
    if draft
        .note
        .as_deref()
        .is_some_and(|note| !host_note_is_valid(note))
    {
        return Err(AppError::invalid(
            "Host notes cannot exceed 4096 characters or contain unsupported control characters",
        ));
    }
    let root = document.as_table_mut();
    set_string(root, "protocol", protocol_name(draft.protocol));
    set_string(root, "id", host_id.as_str());
    set_optional_string(root, "group_id", draft.group_id.as_deref());
    set_string(root, "name", draft.name.trim());
    set_optional_string(root, "icon", draft.icon.as_deref());
    set_optional_string(
        root,
        "note",
        draft.note.as_deref().filter(|note| !note.trim().is_empty()),
    );
    if draft.protocol == RemoteProtocol::Serial {
        let serial = draft
            .serial
            .as_ref()
            .ok_or_else(|| AppError::invalid("The serial connection has no serial parameters"))?;
        validate_serial_target(serial)?;
        root.remove("host");
        root.remove("port");
        root.remove("username");
        write_serial_options(root, serial)?;
    } else {
        if draft.serial.is_some() {
            return Err(AppError::invalid("A non-serial connection cannot contain serial parameters"));
        }
        root.remove("serial");
        set_string(root, "host", draft.endpoint.host.trim());
        set_integer(root, "port", i64::from(draft.endpoint.port));
        set_string(root, "username", draft.endpoint.username.trim());
    }
    set_integer(root, "sort_order", draft.sort_order);
    set_string(root, "updated_at", now);
    if !root.contains_key("created_at") {
        set_string(root, "created_at", now);
    }
    write_host_options(root, &draft)?;
    write_alive_check(root, draft.alive_check)?;
    if draft
        .tags
        .iter()
        .any(|tag| is_reserved_serial_host_tag(tag))
    {
        return Err(AppError::invalid(
            "Serial parameters must be saved in the serial table, not in tags",
        ));
    }
    set_string_array(root, "tags", &draft.tags);
    apply_authentication(
        root,
        host_id,
        draft.protocol,
        draft.authentication_mode,
        &draft.authentication,
    )?;
    remove_old_route(document)?;
    Ok(())
}

fn write_host_options(root: &mut Table, draft: &HostDraft) -> AppResult<()> {
    if !draft.connect_timeout_ms.is_multiple_of(1000)
        || draft
            .keepalive_interval_ms
            .is_some_and(|value| !value.is_multiple_of(1000))
    {
        return Err(AppError::invalid("The host connection timeout and keepalive must be whole seconds"));
    }
    if draft
        .sftp_options
        .local_start_directory
        .as_ref()
        .is_some_and(|value| value.to_str().is_none())
    {
        return Err(AppError::invalid("The local SFTP start directory must be encodable as UTF-8"));
    }
    let ssh = ensure_table(root, "ssh_options")?;
    let terminal = ensure_table(ssh, "terminal")?;
    set_integer(
        terminal,
        "connect_timeout_seconds",
        (draft.connect_timeout_ms / 1000) as i64,
    );
    set_integer(
        terminal,
        "keepalive_seconds",
        (draft.keepalive_interval_ms.unwrap_or(0) / 1000) as i64,
    );
    set_value(
        terminal,
        "forward_agent",
        Value::from(draft.terminal_options.forward_agent),
    );
    set_string(
        terminal,
        "host_key_policy",
        match draft.terminal_options.host_key_policy {
            SshHostKeyPolicy::AutoTrust => "autoTrust",
            SshHostKeyPolicy::Strict => "strict",
        },
    );
    set_value(
        terminal,
        "shell_integration",
        Value::from(!draft.terminal_options.plain_shell),
    );
    set_optional_string(terminal, "term", draft.terminal_options.term.as_deref());
    set_optional_string(
        terminal,
        "working_directory",
        draft.terminal_options.initial_working_directory.as_deref(),
    );
    let sftp = ensure_table(ssh, "sftp")?;
    set_value(sftp, "enabled", Value::from(draft.sftp_options.enabled));
    set_optional_string(
        sftp,
        "local_start_directory",
        draft
            .sftp_options
            .local_start_directory
            .as_ref()
            .and_then(|value| value.to_str()),
    );
    set_optional_string(
        sftp,
        "remote_start_directory",
        draft.sftp_options.remote_start_directory.as_deref(),
    );
    set_value(
        sftp,
        "preserve_mtime",
        Value::from(draft.sftp_options.preserve_mtime),
    );
    set_value(
        sftp,
        "follow_source_symlinks",
        Value::from(draft.sftp_options.follow_source_symlinks),
    );
    if let Some(concurrency) = draft.sftp_options.concurrency {
        set_integer(sftp, "concurrency", i64::from(concurrency));
    } else {
        sftp.remove("concurrency");
    }
    // Written by versions that supported remote desktops.
    root.remove("rdp_options");
    Ok(())
}

fn write_serial_options(root: &mut Table, serial: &SerialSessionTarget) -> AppResult<()> {
    let device = serial
        .device
        .to_str()
        .ok_or_else(|| AppError::invalid("The serial device path must be valid UTF-8"))?;
    let table = ensure_table(root, "serial")?;
    set_string(table, "device", device);
    set_integer(table, "baud_rate", i64::from(serial.baud_rate));
    set_integer(
        table,
        "data_bits",
        i64::from(serial_data_bits(serial.data_bits)),
    );
    set_integer(
        table,
        "stop_bits",
        i64::from(serial_stop_bits(serial.stop_bits)),
    );
    set_string(table, "parity", serial_parity(serial.parity));
    set_string(
        table,
        "flow_control",
        serial_flow_control(serial.flow_control),
    );
    Ok(())
}

fn validate_serial_target(serial: &SerialSessionTarget) -> AppResult<()> {
    let device = serial
        .device
        .to_str()
        .ok_or_else(|| AppError::invalid("The serial device path must be valid UTF-8"))?;
    if device.trim().is_empty()
        || device.trim() != device
        || device.chars().any(char::is_control)
        || !(300..=4_000_000).contains(&serial.baud_rate)
    {
        return Err(AppError::invalid("The serial device path or baud rate is invalid"));
    }
    Ok(())
}

fn serial_data_bits(value: SerialDataBits) -> u8 {
    match value {
        SerialDataBits::Five => 5,
        SerialDataBits::Six => 6,
        SerialDataBits::Seven => 7,
        SerialDataBits::Eight => 8,
    }
}

fn serial_stop_bits(value: SerialStopBits) -> u8 {
    match value {
        SerialStopBits::One => 1,
        SerialStopBits::Two => 2,
    }
}

fn serial_parity(value: SerialParity) -> &'static str {
    match value {
        SerialParity::None => "none",
        SerialParity::Even => "even",
        SerialParity::Odd => "odd",
    }
}

fn serial_flow_control(value: SerialFlowControl) -> &'static str {
    match value {
        SerialFlowControl::None => "none",
        SerialFlowControl::Software => "xonxoff",
        SerialFlowControl::Hardware => "rtscts",
    }
}

/// Drops sections written by versions that could connect through a proxy or jump hosts.
fn remove_old_route(document: &mut DocumentMut) -> AppResult<()> {
    let ssh_options = ensure_table(document.as_table_mut(), "ssh_options")?;
    ssh_options.remove("proxy");
    ssh_options.remove("jump_hosts");
    Ok(())
}

fn apply_authentication(
    root: &mut Table,
    host_id: &HostId,
    protocol: RemoteProtocol,
    authentication_mode: HostAuthenticationMode,
    authentication: &Option<SshAuthentication>,
) -> AppResult<()> {
    if !matches!(protocol, RemoteProtocol::Ssh | RemoteProtocol::Sftp) {
        set_string(root, "auth_type", "agent");
        for field in ["credential_ref", "secret_ref", "key_passphrase_ref"] {
            root.remove(field);
        }
        return Ok(());
    }
    if let Some(authentication) = authentication.as_ref() {
        validate_auth_reference(authentication, host_id, "ssh-host", "target")?;
        if !authentication_matches_mode(authentication_mode, authentication) {
            return Err(AppError::invalid("The SSH authentication mode does not match the credential fields"));
        }
    }
    write_auth_fields(root, authentication_mode, authentication.as_ref())?;
    Ok(())
}

fn write_auth_fields(
    table: &mut Table,
    mode: HostAuthenticationMode,
    authentication: Option<&SshAuthentication>,
) -> AppResult<()> {
    match (mode, authentication) {
        (HostAuthenticationMode::Agent, None | Some(SshAuthentication::Agent)) => {
            set_string(table, "auth_type", "agent");
            for field in ["credential_ref", "secret_ref", "key_passphrase_ref"] {
                table.remove(field);
            }
        }
        (HostAuthenticationMode::NoAuth, None | Some(SshAuthentication::NoAuth)) => {
            set_string(table, "auth_type", "none");
            for field in ["credential_ref", "secret_ref", "key_passphrase_ref"] {
                table.remove(field);
            }
        }
        (HostAuthenticationMode::Password, None) => {
            set_string(table, "auth_type", "password");
            table.remove("credential_ref");
            table.remove("secret_ref");
            table.remove("key_passphrase_ref");
        }
        (HostAuthenticationMode::Password, Some(SshAuthentication::Password { secret })) => {
            set_string(table, "auth_type", "password");
            table.remove("credential_ref");
            set_string(table, "secret_ref", secret.as_str());
            table.remove("key_passphrase_ref");
        }
        (HostAuthenticationMode::PrivateKey, None) => {
            set_string(table, "auth_type", "key");
            for field in ["credential_ref", "secret_ref", "key_passphrase_ref"] {
                table.remove(field);
            }
        }
        (
            HostAuthenticationMode::PrivateKey,
            Some(SshAuthentication::PrivateKey {
                path,
                secret,
                passphrase,
            }),
        ) => {
            set_string(table, "auth_type", "key");
            let path = path
                .as_deref()
                .map(|path| {
                    if !is_valid_private_key_path(path) {
                        return Err(AppError::invalid(
                            "The private key path must not be empty, blank or contain control characters",
                        ));
                    }
                    path.to_str()
                        .ok_or_else(|| AppError::invalid("The private key path must be storable as UTF-8"))
                })
                .transpose()?;
            set_optional_string(table, "credential_ref", path);
            set_optional_string(
                table,
                "secret_ref",
                secret.as_ref().map(CredentialRef::as_str),
            );
            set_optional_string(
                table,
                "key_passphrase_ref",
                passphrase.as_ref().map(CredentialRef::as_str),
            );
        }
        _ => return Err(AppError::invalid("The authentication mode does not match the credential fields")),
    }
    Ok(())
}

fn validate_auth_reference(
    authentication: &SshAuthentication,
    host_id: &HostId,
    kind: &str,
    scope: &str,
) -> AppResult<()> {
    match authentication {
        SshAuthentication::Agent | SshAuthentication::NoAuth => Ok(()),
        SshAuthentication::Password { secret } => validate_credential_reference(
            secret,
            host_id,
            kind,
            scope,
            CredentialMaterial::Password,
        ),
        SshAuthentication::PrivateKey {
            secret, passphrase, ..
        } => {
            if let Some(secret) = secret {
                validate_credential_reference(
                    secret,
                    host_id,
                    kind,
                    scope,
                    CredentialMaterial::PrivateKey,
                )?;
            }
            if let Some(passphrase) = passphrase {
                validate_credential_reference(
                    passphrase,
                    host_id,
                    kind,
                    scope,
                    CredentialMaterial::KeyPassphrase,
                )?;
            }
            Ok(())
        }
    }
}

fn validate_credential_reference(
    reference: &CredentialRef,
    host_id: &HostId,
    kind: &str,
    scope: &str,
    material: CredentialMaterial,
) -> AppResult<()> {
    let parsed = CredentialReference::parse(reference.clone()).map_err(corrupt_host)?;
    if parsed.host_id() != host_id
        || parsed.kind().as_str() != kind
        || !scope_matches(scope, parsed.scope().as_str())
        || parsed.material() != material
    {
        return Err(corrupt_host(HostDocumentError::InvalidCredentialReference));
    }
    Ok(())
}

fn scope_matches(expected: &str, actual: &str) -> bool {
    actual == expected
        || actual
            .strip_prefix(expected)
            .is_some_and(|suffix| suffix.starts_with('-') && suffix.len() > 1)
}

fn authentication_matches_mode(
    mode: HostAuthenticationMode,
    authentication: &SshAuthentication,
) -> bool {
    matches!(
        (mode, authentication),
        (HostAuthenticationMode::Agent, SshAuthentication::Agent)
            | (HostAuthenticationMode::NoAuth, SshAuthentication::NoAuth)
            | (
                HostAuthenticationMode::Password,
                SshAuthentication::Password { .. }
            )
            | (
                HostAuthenticationMode::PrivateKey,
                SshAuthentication::PrivateKey { .. }
            )
    )
}

fn contains_inline_secret(value: &toml::Value) -> bool {
    match value {
        toml::Value::Table(table) => table.iter().any(|(key, value)| {
            let normalized = key
                .chars()
                .filter(|character| character.is_ascii_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>();
            matches!(
                normalized.as_str(),
                "password"
                    | "credentialsecret"
                    | "inlineprivatekey"
                    | "keypassphrase"
                    | "keypassphrasesecret"
            ) || contains_inline_secret(value)
        }),
        toml::Value::Array(values) => values.iter().any(contains_inline_secret),
        _ => false,
    }
}

fn set_value(table: &mut Table, key: &str, mut replacement: Value) {
    if let Some(existing) = table.get_mut(key).and_then(Item::as_value_mut) {
        *replacement.decor_mut() = existing.decor().clone();
        *existing = replacement;
    } else {
        table.insert(key, Item::Value(replacement));
    }
}

fn set_string(table: &mut Table, key: &str, value: &str) {
    set_value(table, key, Value::from(value));
}

fn set_integer(table: &mut Table, key: &str, value: i64) {
    set_value(table, key, Value::from(value));
}

fn set_optional_string(table: &mut Table, key: &str, value: Option<&str>) {
    if let Some(value) = value {
        set_string(table, key, value);
    } else {
        table.remove(key);
    }
}

fn set_string_array(table: &mut Table, key: &str, values: &[String]) {
    let mut array = toml_edit::Array::new();
    for item in values {
        array.push(item.as_str());
    }
    set_value(table, key, Value::Array(array));
}

fn ensure_table<'a>(table: &'a mut Table, key: &str) -> AppResult<&'a mut Table> {
    let item = table
        .entry(key)
        .or_insert_with(|| Item::Table(Table::new()));
    item.as_table_mut()
        .ok_or_else(|| corrupt_host(HostDocumentError::InvalidNestedTable))
}

fn protocol_from_token(value: &str) -> Option<RemoteProtocol> {
    match value {
        "ssh" => Some(RemoteProtocol::Ssh),
        "sftp" => Some(RemoteProtocol::Sftp),
        "telnet" => Some(RemoteProtocol::Telnet),
        "serial" => Some(RemoteProtocol::Serial),
        _ => None,
    }
}

fn parse_protocol(value: &str) -> AppResult<RemoteProtocol> {
    protocol_from_token(value).ok_or_else(|| corrupt_host(HostDocumentError::InvalidProtocol))
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AuthenticationFieldPresence {
    has_secret_ref: bool,
    has_private_key_path: bool,
    has_key_passphrase_ref: bool,
}

impl AuthenticationFieldPresence {
    pub(crate) const fn new(
        has_secret_ref: bool,
        has_private_key_path: bool,
        has_key_passphrase_ref: bool,
    ) -> Self {
        Self {
            has_secret_ref,
            has_private_key_path,
            has_key_passphrase_ref,
        }
    }

    const fn any(self) -> bool {
        self.has_secret_ref || self.has_private_key_path || self.has_key_passphrase_ref
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AuthenticationFieldError {
    UnsupportedMode,
    InvalidFieldCombination,
}

fn parse_auth_type(value: &str) -> Option<HostAuthenticationMode> {
    match value {
        "agent" => Some(HostAuthenticationMode::Agent),
        "password" => Some(HostAuthenticationMode::Password),
        "key" => Some(HostAuthenticationMode::PrivateKey),
        "none" => Some(HostAuthenticationMode::NoAuth),
        _ => None,
    }
}

fn authentication_mode_supported(protocol: RemoteProtocol, mode: HostAuthenticationMode) -> bool {
    match protocol {
        RemoteProtocol::Ssh | RemoteProtocol::Sftp => true,
        RemoteProtocol::Telnet | RemoteProtocol::Serial => {
            matches!(mode, HostAuthenticationMode::Agent)
        }
    }
}

pub(crate) fn validate_authentication_fields(
    protocol: RemoteProtocol,
    auth_type: &str,
    fields: AuthenticationFieldPresence,
) -> Result<HostAuthenticationMode, AuthenticationFieldError> {
    let mode = parse_auth_type(auth_type).ok_or(AuthenticationFieldError::UnsupportedMode)?;
    if !authentication_mode_supported(protocol, mode) {
        return Err(AuthenticationFieldError::UnsupportedMode);
    }
    let valid = match (protocol, mode) {
        (
            RemoteProtocol::Ssh | RemoteProtocol::Sftp,
            HostAuthenticationMode::Agent | HostAuthenticationMode::NoAuth,
        ) => !fields.any(),
        (RemoteProtocol::Ssh | RemoteProtocol::Sftp, HostAuthenticationMode::Password) => {
            !fields.has_private_key_path && !fields.has_key_passphrase_ref
        }
        (RemoteProtocol::Ssh | RemoteProtocol::Sftp, HostAuthenticationMode::PrivateKey) => true,
        (RemoteProtocol::Telnet | RemoteProtocol::Serial, HostAuthenticationMode::Agent) => {
            !fields.any()
        }
        _ => false,
    };
    if valid {
        Ok(mode)
    } else {
        Err(AuthenticationFieldError::InvalidFieldCombination)
    }
}

pub(crate) fn validate_authentication_fields_for_protocol_name(
    protocol: &str,
    auth_type: &str,
    fields: AuthenticationFieldPresence,
) -> Result<HostAuthenticationMode, AuthenticationFieldError> {
    let protocol =
        protocol_from_token(protocol).ok_or(AuthenticationFieldError::UnsupportedMode)?;
    validate_authentication_fields(protocol, auth_type, fields)
}

fn protocol_name(protocol: RemoteProtocol) -> &'static str {
    match protocol {
        RemoteProtocol::Ssh => "ssh",
        RemoteProtocol::Sftp => "sftp",
        RemoteProtocol::Telnet => "telnet",
        RemoteProtocol::Serial => "serial",
    }
}

fn timestamp_now() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis())
        .to_string()
}

fn is_safe_group_id(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
}

fn default_connect_timeout_seconds() -> u16 {
    30
}

fn default_keepalive_seconds() -> u16 {
    dustterm_domain::connections::DEFAULT_SSH_KEEPALIVE_SECONDS
}

fn default_sftp_enabled() -> bool {
    HostSftpOptions::default().enabled
}

fn default_preserve_mtime() -> bool {
    HostSftpOptions::default().preserve_mtime
}

#[derive(Debug, thiserror::Error)]
enum HostDocumentError {
    #[error("host document ID does not match its file name")]
    PathMismatch,
    #[error("unsupported host or group schema version")]
    UnsupportedSchema,
    #[error("host schema requires an explicit protocol")]
    MissingProtocol,
    #[error("host protocol is not supported")]
    InvalidProtocol,
    #[error("host authentication metadata is invalid")]
    InvalidAuthentication,
    #[error("vault credential reference is invalid or belongs to another host")]
    InvalidCredentialReference,
    #[error("inline credentials are forbidden in host configuration")]
    InlineSecret,
    #[error("serial settings are invalid")]
    InvalidSerialSettings,
    #[error("network endpoint fields are incomplete")]
    InvalidEndpoint,
    #[error("host TOML nested table has an invalid shape")]
    InvalidNestedTable,
    #[error("host group document has invalid entries")]
    InvalidGroups,
}

fn corrupt_host<E>(source: E) -> AppError
where
    E: std::error::Error + Send + Sync + 'static,
{
    AppError::configuration_corrupt("Host configuration").with_source(source)
}

fn corrupt_groups<E>(source: E) -> AppError
where
    E: std::error::Error + Send + Sync + 'static,
{
    AppError::configuration_corrupt("Host group").with_source(source)
}
