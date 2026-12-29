
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::{
        credentials::{
            CredentialService, CredentialVaultRepository, CredentialVaultSaveMetadata, SecretValue,
        },
        management::{
            CredentialCleanupStatus, HostAuthenticationMode, HostCredentialChange,
            HostCredentialSlot, HostDocumentRevision, HostDraft, HostGroup,
            HostGroupDeletionReceipt, HostGroupDraft, HostGroupSnapshot, HostManagementRepository,
            HostManagementService, HostSftpOptions, ManagedHost,
            RecoverableHostSaveOutcome,
        },
    },
};
use dustterm_domain::{
    connections::{
        CredentialRef, HostEndpoint, RemoteProtocol,
        SshAuthentication,
        credentials::{CredentialKind, CredentialMaterial, CredentialReference, CredentialScope},
    },
    identity::HostId,
    preferences::ConfigRevision,
};
use tokio::sync::{Barrier, Mutex};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

#[derive(Clone, Copy)]
enum SaveDisposition {
    Commit,
    KnownFailure,
    UnknownFailure,
    UnknownWithoutCommit,
    InitiallyReadOnly,
    ReadOnlyAfterPreflight,
}

struct HostState {
    hosts: HashMap<String, ManagedHost>,
    groups: Vec<HostGroup>,
    group_revision: Option<ConfigRevision>,
    disposition: SaveDisposition,
    next_revision: u64,
    read_only: bool,
    bump_host_before_group_delete: bool,
}

#[derive(Clone)]
struct MemoryHosts {
    state: Arc<Mutex<HostState>>,
    save_barrier: Option<Arc<Barrier>>,
}

impl MemoryHosts {
    fn new(host: ManagedHost, disposition: SaveDisposition) -> Self {
        Self {
            state: Arc::new(Mutex::new(HostState {
                hosts: HashMap::from([(host.id.as_str().to_owned(), host)]),
                groups: Vec::new(),
                group_revision: None,
                disposition,
                next_revision: 2,
                read_only: matches!(disposition, SaveDisposition::InitiallyReadOnly),
                bump_host_before_group_delete: false,
            })),
            save_barrier: None,
        }
    }

    fn with_directory(hosts: Vec<ManagedHost>, groups: Vec<HostGroup>) -> Self {
        let hosts = hosts
            .into_iter()
            .map(|host| (host.id.as_str().to_owned(), host))
            .collect();
        Self {
            state: Arc::new(Mutex::new(HostState {
                hosts,
                group_revision: (!groups.is_empty())
                    .then(|| ConfigRevision::from_sha256("groups-revision-1".to_owned())),
                groups,
                disposition: SaveDisposition::Commit,
                next_revision: 2,
                read_only: false,
                bump_host_before_group_delete: false,
            })),
            save_barrier: None,
        }
    }
}

#[async_trait]
impl HostManagementRepository for MemoryHosts {
    async fn ensure_host_writable(&self) -> AppResult<()> {
        if self.state.lock().await.read_only {
            return Err(AppError::configuration_corrupt("The host configuration must be recovered first"));
        }
        Ok(())
    }

    async fn list_hosts(&self) -> AppResult<Vec<ManagedHost>> {
        Ok(self.state.lock().await.hosts.values().cloned().collect())
    }

    async fn load_host(&self, host_id: &HostId) -> AppResult<Option<ManagedHost>> {
        Ok(self.state.lock().await.hosts.get(host_id.as_str()).cloned())
    }

    async fn save_host(
        &self,
        host_id: HostId,
        draft: HostDraft,
        expected_revision: Option<ConfigRevision>,
    ) -> AppResult<ManagedHost> {
        if let Some(barrier) = &self.save_barrier {
            barrier.wait().await;
        }
        let mut state = self.state.lock().await;
        if matches!(state.disposition, SaveDisposition::ReadOnlyAfterPreflight) {
            state.read_only = true;
        }
        if state.read_only {
            return Err(AppError::configuration_corrupt("The host configuration must be recovered first"));
        }
        if matches!(state.disposition, SaveDisposition::KnownFailure) {
            return Err(AppError::conflict("CAS"));
        }
        let existing = state.hosts.get(host_id.as_str());
        match (expected_revision.as_ref(), existing) {
            (Some(expected), Some(current)) if expected == &current.revision => {}
            (None, None) => {}
            _ => return Err(AppError::conflict("CAS 2")),
        }
        if matches!(state.disposition, SaveDisposition::UnknownWithoutCommit) {
            return Err(AppError::outcome_unknown("Test text"));
        }
        let revision = ConfigRevision::from_sha256(format!("revision-{}", state.next_revision));
        state.next_revision += 1;
        let host = host_from_draft(draft, host_id, revision);
        state
            .hosts
            .insert(host.id.as_str().to_owned(), host.clone());
        if matches!(state.disposition, SaveDisposition::UnknownFailure) {
            return Err(AppError::outcome_unknown("Test text 2"));
        }
        Ok(host)
    }

    async fn delete_host(
        &self,
        host_id: &HostId,
        expected_revision: &ConfigRevision,
    ) -> AppResult<ManagedHost> {
        let mut state = self.state.lock().await;
        if state.read_only {
            return Err(AppError::configuration_corrupt("The host configuration must be recovered first"));
        }
        let existing = state
            .hosts
            .get(host_id.as_str())
            .ok_or_else(|| AppError::not_found("The host does not exist"))?;
        if &existing.revision != expected_revision {
            return Err(AppError::conflict("Test text 3"));
        }
        if matches!(state.disposition, SaveDisposition::KnownFailure) {
            return Err(AppError::conflict("Test text 4"));
        }
        let deleted = state
            .hosts
            .remove(host_id.as_str())
            .ok_or_else(|| AppError::not_found("The host does not exist"))?;
        if matches!(state.disposition, SaveDisposition::UnknownFailure) {
            return Err(AppError::outcome_unknown("Test text 5"));
        }
        Ok(deleted)
    }

    async fn load_groups(&self) -> AppResult<HostGroupSnapshot> {
        let state = self.state.lock().await;
        Ok(HostGroupSnapshot {
            groups: state.groups.clone(),
            revision: state.group_revision.clone(),
        })
    }

    async fn save_group(
        &self,
        _draft: HostGroupDraft,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<HostGroupSnapshot> {
        Err(AppError::unsupported("Test text 6"))
    }

    async fn delete_group_and_reassign(
        &self,
        group_id: String,
        destination_group_id: Option<String>,
        expected_group_revision: ConfigRevision,
        mut expected_hosts: Vec<HostDocumentRevision>,
    ) -> AppResult<HostGroupDeletionReceipt> {
        let mut state = self.state.lock().await;
        if state.read_only {
            return Err(AppError::configuration_corrupt("The host configuration must be recovered first"));
        }
        if state.group_revision.as_ref() != Some(&expected_group_revision) {
            return Err(AppError::conflict("The host group changed; refresh before deleting it"));
        }
        if !state.groups.iter().any(|group| group.id == group_id) {
            return Err(AppError::not_found("The host group does not exist"));
        }
        if destination_group_id
            .as_ref()
            .is_some_and(|destination| !state.groups.iter().any(|group| &group.id == destination))
        {
            return Err(AppError::not_found("Test text 7"));
        }
        expected_hosts.sort_by(|left, right| left.host_id.as_str().cmp(right.host_id.as_str()));
        if state.bump_host_before_group_delete
            && let Some(host) = state.hosts.values_mut().next()
        {
            host.revision = ConfigRevision::from_sha256("raced-host-revision".to_owned());
        }
        let mut actual_hosts = state
            .hosts
            .values()
            .map(|host| HostDocumentRevision {
                host_id: host.id.clone(),
                revision: host.revision.clone(),
            })
            .collect::<Vec<_>>();
        actual_hosts.sort_by(|left, right| left.host_id.as_str().cmp(right.host_id.as_str()));
        if expected_hosts != actual_hosts {
            return Err(AppError::conflict("Test text 8"));
        }
        let mut reassigned_hosts = 0;
        for host in state.hosts.values_mut() {
            if host.group_id.as_deref() == Some(group_id.as_str()) {
                host.group_id = destination_group_id.clone();
                reassigned_hosts += 1;
            }
        }
        state.groups.retain(|group| group.id != group_id);
        let revision_number = state.next_revision;
        state.next_revision += 1;
        let revision = ConfigRevision::from_sha256(format!("groups-revision-{revision_number}"));
        state.group_revision = Some(revision.clone());
        Ok(HostGroupDeletionReceipt {
            groups: HostGroupSnapshot {
                groups: state.groups.clone(),
                revision: Some(revision),
            },
            reassigned_hosts,
        })
    }
}

#[derive(Default)]
struct MemoryVault(
    Mutex<HashMap<String, Zeroizing<String>>>,
    AtomicUsize,
    AtomicUsize,
    AtomicUsize,
);

#[async_trait]
impl CredentialVaultRepository for MemoryVault {
    async fn save(
        &self,
        reference: CredentialReference,
        secret: Zeroizing<String>,
    ) -> AppResult<CredentialVaultSaveMetadata> {
        self.1.fetch_add(1, Ordering::SeqCst);
        let reference_text = reference.reference().as_str().to_owned();
        let kind = reference.kind().as_str().to_owned();
        self.0.lock().await.insert(reference_text.clone(), secret);
        let unknown_countdown = self.3.load(Ordering::SeqCst);
        if unknown_countdown > 0 && self.3.fetch_sub(1, Ordering::SeqCst) == 1 {
            return Err(AppError::outcome_unknown("Vault"));
        }
        Ok(CredentialVaultSaveMetadata {
            entry_id: reference_text,
            kind,
            key_id: "test-key".to_owned(),
            updated_at: "2026-10-16T00:00:00Z".to_owned(),
        })
    }

    async fn contains(&self, reference: &CredentialRef) -> AppResult<bool> {
        Ok(self.0.lock().await.contains_key(reference.as_str()))
    }

    async fn remove(&self, reference: &CredentialRef) -> AppResult<bool> {
        if self.2.load(Ordering::SeqCst) > 0 {
            self.2.fetch_sub(1, Ordering::SeqCst);
            return Err(AppError::infrastructure("Test text 9"));
        }
        Ok(self.0.lock().await.remove(reference.as_str()).is_some())
    }
}

fn password_host() -> ManagedHost {
    let id = HostId::new();
    ManagedHost {
        icon: None,
        id: id.clone(),
        group_id: None,
        name: "test host".to_owned(),
        note: None,
        protocol: RemoteProtocol::Ssh,
        endpoint: HostEndpoint {
            host: "127.0.0.1".to_owned(),
            port: 22,
            username: "tester".to_owned(),
        },
        authentication: Some(SshAuthentication::Password {
            secret: old_password_reference(&id),
        }),
        authentication_mode: HostAuthenticationMode::Password,
        serial: None,
        tags: Vec::new(),
        sort_order: 0,
        alive_check: None,
        connect_timeout_ms: 30_000,
        keepalive_interval_ms: Some(60_000),
        terminal_options: Default::default(),
        sftp_options: Default::default(),
        created_at: "1".to_owned(),
        updated_at: "1".to_owned(),
        revision: ConfigRevision::from_sha256("revision-1".to_owned()),
    }
}

fn host_group(id: &str, name: &str, sort_order: i64) -> HostGroup {
    HostGroup {
        icon: None,
        id: id.to_owned(),
        name: name.to_owned(),
        sort_order,
        created_at: "1".to_owned(),
        updated_at: "1".to_owned(),
    }
}

fn old_password_reference(host_id: &HostId) -> CredentialRef {
    let reference = CredentialReference::new(
        CredentialKind::parse("ssh-host").expect("valid kind"),
        host_id.clone(),
        CredentialScope::target(),
        CredentialMaterial::Password,
    )
    .expect("valid reference");
    reference.reference().clone()
}

/// Reference to a saved private key or its passphrase, as the program creates it.
fn old_key_reference(host_id: &HostId, material: CredentialMaterial) -> CredentialRef {
    CredentialReference::new(
        CredentialKind::parse("ssh-host").expect("valid kind"),
        host_id.clone(),
        CredentialScope::target(),
        material,
    )
    .expect("valid key reference")
    .reference()
    .clone()
}

fn host_from_draft(draft: HostDraft, id: HostId, revision: ConfigRevision) -> ManagedHost {
    ManagedHost {
        icon: None,
        id,
        group_id: draft.group_id,
        name: draft.name,
        note: draft.note,
        protocol: draft.protocol,
        endpoint: draft.endpoint,
        authentication: draft.authentication,
        authentication_mode: draft.authentication_mode,
        serial: draft.serial,
        tags: draft.tags,
        sort_order: draft.sort_order,
        alive_check: None,
        connect_timeout_ms: draft.connect_timeout_ms,
        keepalive_interval_ms: draft.keepalive_interval_ms,
        terminal_options: draft.terminal_options,
        sftp_options: draft.sftp_options,
        created_at: "1".to_owned(),
        updated_at: "2".to_owned(),
        revision,
    }
}

fn draft_for(host: &ManagedHost, name: &str) -> HostDraft {
    HostDraft {
        icon: None,
        id: Some(host.id.clone()),
        group_id: host.group_id.clone(),
        name: name.to_owned(),
        note: host.note.clone(),
        protocol: host.protocol,
        endpoint: host.endpoint.clone(),
        authentication: host.authentication.clone(),
        authentication_mode: host.authentication_mode,
        serial: host.serial.clone(),
        tags: host.tags.clone(),
        sort_order: host.sort_order,
        alive_check: None,
        connect_timeout_ms: host.connect_timeout_ms,
        keepalive_interval_ms: host.keepalive_interval_ms,
        terminal_options: host.terminal_options.clone(),
        sftp_options: host.sftp_options.clone(),
    }
}

async fn fixture(
    disposition: SaveDisposition,
    barrier: Option<Arc<Barrier>>,
) -> (HostManagementService, ManagedHost, Arc<MemoryVault>) {
    let host = password_host();
    let mut repository = MemoryHosts::new(host.clone(), disposition);
    repository.save_barrier = barrier;
    let vault = Arc::new(MemoryVault::default());
    let old_reference =
        CredentialReference::parse(old_password_reference(&host.id)).expect("valid ref");
    vault
        .save(old_reference, Zeroizing::new("old secret".to_owned()))
        .await
        .expect("seed legacy credential");
    vault.1.store(0, Ordering::SeqCst);
    let credentials = CredentialService::new(vault.clone());
    (
        HostManagementService::with_credentials(Arc::new(repository), credentials),
        host,
        vault,
    )
}

#[tokio::test]
async fn disabled_ssh_sftp_settings_do_not_block_save_and_normalize() {
    let host = password_host();
    let service = HostManagementService::new(Arc::new(MemoryHosts::new(
        host.clone(),
        SaveDisposition::Commit,
    )));
    let mut draft = draft_for(&host, "ssh without sftp");
    draft.sftp_options = HostSftpOptions {
        enabled: false,
        local_start_directory: Some(PathBuf::from("relative/path")),
        remote_start_directory: Some("relative/path".to_owned()),
        concurrency: Some(99),
        ..host.sftp_options.clone()
    };

    let saved = service
        .save_host(draft, Some(host.revision.clone()))
        .await
        .expect("disabled SFTP draft fields are not validated");

    assert!(!saved.sftp_options.enabled);
    assert!(saved.sftp_options.local_start_directory.is_none());
    assert!(saved.sftp_options.remote_start_directory.is_none());
    assert!(saved.sftp_options.concurrency.is_none());
}

#[tokio::test]
async fn sftp_only_host_is_enabled_after_explicit_save() {
    let host = password_host();
    let service = HostManagementService::new(Arc::new(MemoryHosts::new(
        host.clone(),
        SaveDisposition::Commit,
    )));
    let mut draft = draft_for(&host, "standalone sftp");
    draft.protocol = RemoteProtocol::Sftp;
    draft.endpoint.port = 22;
    draft.sftp_options.enabled = false;

    let saved = service
        .save_host(draft, Some(host.revision.clone()))
        .await
        .expect("SFTP-only host remains valid when normalizing legacy state");

    assert!(saved.sftp_options.enabled);
}

/// Host that logs in with a saved private key and a saved passphrase, two separate entries.
async fn private_key_fixture() -> (
    HostManagementService,
    ManagedHost,
    [CredentialRef; 2],
    Arc<MemoryVault>,
) {
    let mut host = password_host();
    let saved = [
        old_key_reference(&host.id, CredentialMaterial::PrivateKey),
        old_key_reference(&host.id, CredentialMaterial::KeyPassphrase),
    ];
    host.authentication_mode = HostAuthenticationMode::PrivateKey;
    host.authentication = Some(SshAuthentication::PrivateKey {
        path: None,
        secret: Some(saved[0].clone()),
        passphrase: Some(saved[1].clone()),
    });
    let vault = Arc::new(MemoryVault::default());
    for reference in &saved {
        vault
            .save(
                CredentialReference::parse(reference.clone()).expect("valid seeded reference"),
                Zeroizing::new("old secret".to_owned()),
            )
            .await
            .expect("seed existing credential");
    }
    vault.1.store(0, Ordering::SeqCst);
    let repository = MemoryHosts::new(host.clone(), SaveDisposition::Commit);
    let credentials = CredentialService::new(vault.clone());
    (
        HostManagementService::with_credentials(Arc::new(repository), credentials),
        host,
        saved,
        vault,
    )
}

#[tokio::test]
async fn successful_update_publishes_unique_reference_then_cleans_old_entry() {
    let (service, host, vault) = fixture(SaveDisposition::Commit, None).await;
    let old = old_password_reference(&host.id);
    let receipt = service
        .save_host_with_credentials(
            draft_for(&host, "updated host"),
            Some(host.revision.clone()),
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: SecretValue::new("new secret".to_owned()),
            }],
            CancellationToken::new(),
        )
        .await
        .expect("host CAS succeeds");
    let new = receipt.credentials[0].reference.clone();
    let parsed = CredentialReference::parse(new.clone()).expect("new ref parses");

    assert_ne!(new, old);
    assert!(parsed.scope().as_str().starts_with("target-"));
    assert_eq!(receipt.cleanup, CredentialCleanupStatus::Complete);
    assert!(!vault.contains(&old).await.expect("check old ref"));
    assert!(vault.contains(&new).await.expect("check new ref"));
}

#[tokio::test]
async fn read_only_recovery_blocks_before_vault_write() {
    let (service, host, vault) = fixture(SaveDisposition::InitiallyReadOnly, None).await;
    let old = old_password_reference(&host.id);
    let result = service
        .save_host_with_credentials(
            draft_for(&host, "blocked host"),
            Some(host.revision.clone()),
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: SecretValue::new("must not be saved".to_owned()),
            }],
            CancellationToken::new(),
        )
        .await;

    assert!(matches!(result, Err(AppError::ConfigurationCorrupt { .. })));
    assert_eq!(vault.1.load(Ordering::SeqCst), 0);
    assert_eq!(vault.0.lock().await.len(), 1);
    assert!(vault.contains(&old).await.expect("old entry remains"));
}

#[tokio::test]
async fn recovery_mode_change_after_preflight_cleans_only_new_credential() {
    let (service, host, vault) = fixture(SaveDisposition::ReadOnlyAfterPreflight, None).await;
    let old = old_password_reference(&host.id);
    let result = service
        .save_host_with_credentials(
            draft_for(&host, "raced read-only host"),
            Some(host.revision.clone()),
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: SecretValue::new("race secret".to_owned()),
            }],
            CancellationToken::new(),
        )
        .await;

    assert!(matches!(result, Err(AppError::ConfigurationCorrupt { .. })));
    assert_eq!(vault.1.load(Ordering::SeqCst), 1);
    assert_eq!(vault.0.lock().await.len(), 1);
    assert!(vault.contains(&old).await.expect("old entry remains"));
}

#[tokio::test]
async fn known_cas_failure_cleans_only_the_unpublished_replacement() {
    let (service, host, vault) = fixture(SaveDisposition::KnownFailure, None).await;
    let old = old_password_reference(&host.id);
    let result = service
        .save_host_with_credentials(
            draft_for(&host, "uncommitted host"),
            Some(host.revision.clone()),
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: SecretValue::new("uncommitted secret".to_owned()),
            }],
            CancellationToken::new(),
        )
        .await;

    assert!(matches!(result, Err(AppError::Conflict { .. })));
    assert!(vault.contains(&old).await.expect("old entry remains"));
    assert_eq!(vault.0.lock().await.len(), 1);
}

#[tokio::test]
async fn unknown_commit_retains_both_old_and_new_entries() {
    let (service, host, vault) = fixture(SaveDisposition::UnknownFailure, None).await;
    let old = old_password_reference(&host.id);
    let result = service
        .save_host_with_credentials(
            draft_for(&host, "uncertain host"),
            Some(host.revision.clone()),
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: SecretValue::new("uncertain secret".to_owned()),
            }],
            CancellationToken::new(),
        )
        .await;

    assert!(matches!(result, Err(AppError::OutcomeUnknown { .. })));
    assert!(vault.contains(&old).await.expect("old entry remains"));
    assert_eq!(vault.0.lock().await.len(), 2);
    let reloaded = service
        .load_host(&host.id)
        .await
        .expect("host can be reread after unknown commit")
        .expect("host still exists");
    let new = match reloaded.authentication {
        Some(SshAuthentication::Password { secret }) => secret,
        _ => panic!("unknown update rereads the committed password reference"),
    };
    assert_ne!(new, old);
    assert!(
        vault
            .contains(&new)
            .await
            .expect("reloaded new entry remains")
    );
}

#[tokio::test]
async fn recovery_after_unknown_commit_cleans_old_and_preserves_published_new_reference() {
    let (service, host, vault) = fixture(SaveDisposition::UnknownFailure, None).await;
    let old = old_password_reference(&host.id);
    let recovery = match service
        .save_host_with_credentials_recoverable(
            draft_for(&host, "unknown committed host"),
            Some(host.revision.clone()),
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: SecretValue::new("replacement secret".to_owned()),
            }],
            CancellationToken::new(),
        )
        .await
        .expect("recoverable save preserves the unknown result")
    {
        RecoverableHostSaveOutcome::OutcomeUnknown { error, recovery } => {
            assert_eq!(
                error.public_code(),
                dustterm_application::PublicErrorCode::OutcomeUnknown
            );
            recovery
        }
        RecoverableHostSaveOutcome::Saved(_) => panic!("fixture must return an unknown commit"),
    };

    assert_eq!(recovery.host_id(), &host.id);
    assert_eq!(recovery.baseline_revision(), Some(&host.revision));
    let reloaded = service
        .load_host(recovery.host_id())
        .await
        .expect("host readback succeeds")
        .expect("committed host exists");
    let new = match reloaded.authentication {
        Some(SshAuthentication::Password { secret }) => secret,
        _ => panic!("unknown commit publishes the replacement reference"),
    };
    assert!(!format!("{recovery:?}").contains(new.as_str()));

    let cleanup = service
        .recover_unknown_host_save(&recovery)
        .await
        .expect("explicit readback permits candidate cleanup");
    assert_eq!(cleanup, CredentialCleanupStatus::Complete);
    assert!(!vault.contains(&old).await.expect("check old reference"));
    assert!(
        vault
            .contains(&new)
            .await
            .expect("published ref is retained")
    );
    assert_eq!(vault.0.lock().await.len(), 1);
}

#[tokio::test]
async fn recovery_after_unknown_vault_save_removes_only_new_unreferenced_candidates() {
    let (service, host, [old_key, old_passphrase], vault) = private_key_fixture().await;
    vault.3.store(2, Ordering::SeqCst);

    let recovery = match service
        .save_host_with_credentials_recoverable(
            draft_for(&host, "unknown vault save"),
            Some(host.revision.clone()),
            vec![
                HostCredentialChange::Replace {
                    slot: HostCredentialSlot::TargetPrivateKey,
                    secret: SecretValue::new("key replacement".to_owned()),
                },
                HostCredentialChange::Replace {
                    slot: HostCredentialSlot::TargetKeyPassphrase,
                    secret: SecretValue::new("passphrase replacement".to_owned()),
                },
            ],
            CancellationToken::new(),
        )
        .await
        .expect("Vault unknown result is represented by a recovery token")
    {
        RecoverableHostSaveOutcome::OutcomeUnknown { error, recovery } => {
            assert_eq!(
                error.public_code(),
                dustterm_application::PublicErrorCode::OutcomeUnknown
            );
            recovery
        }
        RecoverableHostSaveOutcome::Saved(_) => panic!("fixture injects an unknown Vault result"),
    };

    let reloaded = service
        .load_host(recovery.host_id())
        .await
        .expect("host readback succeeds")
        .expect("baseline host remains because host CAS was not reached");
    assert_eq!(reloaded.revision, host.revision);
    let new_references = vault
        .0
        .lock()
        .await
        .keys()
        .filter(|reference| {
            reference.as_str() != old_key.as_str() && reference.as_str() != old_passphrase.as_str()
        })
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(new_references.len(), 2);
    let debug = format!("{recovery:?}");
    assert!(
        new_references
            .iter()
            .all(|reference| !debug.contains(reference))
    );

    let cleanup = service
        .recover_unknown_host_save(&recovery)
        .await
        .expect("explicit readback permits idempotent Vault cleanup");
    assert_eq!(cleanup, CredentialCleanupStatus::Complete);
    assert!(
        vault
            .contains(&old_key)
            .await
            .expect("old key remains referenced")
    );
    assert!(
        vault
            .contains(&old_passphrase)
            .await
            .expect("old passphrase remains referenced")
    );
    for reference in new_references {
        let reference = CredentialRef::new(reference).expect("candidate ref is valid");
        assert!(
            !vault
                .contains(&reference)
                .await
                .expect("check removed candidate")
        );
    }
    assert_eq!(vault.0.lock().await.len(), 2);
}

#[tokio::test]
async fn recovery_after_unknown_uncommitted_save_is_deferred_and_retryable() {
    let (service, host, vault) = fixture(SaveDisposition::UnknownWithoutCommit, None).await;
    let old = old_password_reference(&host.id);
    let recovery = match service
        .save_host_with_credentials_recoverable(
            draft_for(&host, "unknown uncommitted host"),
            Some(host.revision.clone()),
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: SecretValue::new("unpublished secret".to_owned()),
            }],
            CancellationToken::new(),
        )
        .await
        .expect("recoverable save preserves the unknown result")
    {
        RecoverableHostSaveOutcome::OutcomeUnknown { error, recovery } => {
            assert_eq!(
                error.public_code(),
                dustterm_application::PublicErrorCode::OutcomeUnknown
            );
            recovery
        }
        RecoverableHostSaveOutcome::Saved(_) => panic!("fixture must return an unknown result"),
    };

    let reloaded = service
        .load_host(recovery.host_id())
        .await
        .expect("host readback succeeds")
        .expect("baseline host remains");
    assert_eq!(reloaded.revision, host.revision);
    let new = vault
        .0
        .lock()
        .await
        .keys()
        .find(|reference| reference.as_str() != old.as_str())
        .cloned()
        .expect("new unique reference was retained until readback");
    let new = CredentialRef::new(new).expect("new reference is valid");
    vault.2.store(1, Ordering::SeqCst);

    let deferred = service
        .recover_unknown_host_save(&recovery)
        .await
        .expect("cleanup failure is reported as retryable state");
    assert_eq!(deferred, CredentialCleanupStatus::Deferred { remaining: 1 });
    assert!(
        vault
            .contains(&old)
            .await
            .expect("baseline reference is retained")
    );
    assert!(vault.contains(&new).await.expect("deferred entry remains"));
    assert_eq!(vault.0.lock().await.len(), 2);

    let retried = service
        .recover_unknown_host_save(&recovery)
        .await
        .expect("same token can safely retry cleanup after explicit readback");
    assert_eq!(retried, CredentialCleanupStatus::Complete);
    assert!(
        vault
            .contains(&old)
            .await
            .expect("baseline reference is still used")
    );
    assert!(
        !vault
            .contains(&new)
            .await
            .expect("check removed unpublished entry")
    );
    assert_eq!(vault.0.lock().await.len(), 1);
}

#[tokio::test]
async fn concurrent_updates_never_remove_the_winning_credential() {
    let barrier = Arc::new(Barrier::new(2));
    let (service, host, vault) = fixture(SaveDisposition::Commit, Some(barrier)).await;
    let request = |name: &'static str, secret: &'static str| {
        service.save_host_with_credentials(
            draft_for(&host, name),
            Some(host.revision.clone()),
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: SecretValue::new(secret.to_owned()),
            }],
            CancellationToken::new(),
        )
    };
    let (left, right) = tokio::join!(
        request("left update", "left secret"),
        request("right update", "right secret"),
    );
    let winner = match (left, right) {
        (Ok(receipt), Err(AppError::Conflict { .. }))
        | (Err(AppError::Conflict { .. }), Ok(receipt)) => receipt,
        _ => panic!("CAS 3"),
    };
    let winner_ref = winner.credentials[0].reference.clone();

    assert!(
        vault
            .contains(&winner_ref)
            .await
            .expect("winning entry remains")
    );
    assert_eq!(vault.0.lock().await.len(), 1);
}

#[tokio::test]
async fn copy_draft_preserves_connection_settings_without_credential_references() {
    use std::path::PathBuf;

    let mut host = password_host();
    host.note = Some("Test text \n.".to_owned());
    let target_key = CredentialReference::new(
        CredentialKind::parse("ssh-host").expect("valid kind"),
        host.id.clone(),
        CredentialScope::target(),
        CredentialMaterial::PrivateKey,
    )
    .expect("valid key reference")
    .reference()
    .clone();
    let target_passphrase = CredentialReference::new(
        CredentialKind::parse("ssh-host").expect("valid kind"),
        host.id.clone(),
        CredentialScope::target(),
        CredentialMaterial::KeyPassphrase,
    )
    .expect("valid passphrase reference")
    .reference()
    .clone();
    host.group_id = Some("development".to_owned());
    host.authentication_mode = HostAuthenticationMode::PrivateKey;
    host.authentication = Some(SshAuthentication::PrivateKey {
        path: Some(PathBuf::from("C:/keys/id_ed25519")),
        secret: Some(target_key),
        passphrase: Some(target_passphrase),
    });
    let repository = MemoryHosts::new(host.clone(), SaveDisposition::Commit);
    let service = HostManagementService::new(Arc::new(repository.clone()));

    let draft = service
        .draft_for_copy(&host.id, "copy".to_owned())
        .await
        .expect("source host is available");

    assert!(draft.id.is_none());
    assert_eq!(draft.group_id.as_deref(), Some("development"));
    assert_eq!(draft.name, "copy");
    assert_eq!(
        draft.note.as_deref(),
        Some("Test text \n.")
    );
    assert_eq!(
        draft.authentication_mode,
        HostAuthenticationMode::PrivateKey
    );
    assert_eq!(
        draft.authentication,
        Some(SshAuthentication::PrivateKey {
            path: Some(PathBuf::from("C:/keys/id_ed25519")),
            secret: None,
            passphrase: None,
        })
    );
    assert!(
        repository
            .load_host(&host.id)
            .await
            .expect("source remains readable")
            .is_some_and(|source| source == host)
    );
}

#[tokio::test]
async fn no_auth_draft_validation_distinguishes_missing_credentials() {
    let original = password_host();
    let repository = MemoryHosts::new(original.clone(), SaveDisposition::Commit);
    let service = HostManagementService::new(Arc::new(repository.clone()));

    let mut unconfigured = draft_for(&original, "no-auth-unconfigured");
    unconfigured.authentication_mode = HostAuthenticationMode::NoAuth;
    unconfigured.authentication = None;
    let saved_unconfigured = service
        .save_host(unconfigured, Some(original.revision.clone()))
        .await
        .expect("NoAuth with None is a valid unconfigured credential state");
    assert_eq!(
        saved_unconfigured.authentication_mode,
        HostAuthenticationMode::NoAuth
    );
    assert_eq!(saved_unconfigured.authentication, None);

    let mut explicit = draft_for(&saved_unconfigured, "no-auth-explicit");
    explicit.authentication_mode = HostAuthenticationMode::NoAuth;
    explicit.authentication = Some(SshAuthentication::NoAuth);
    let saved_explicit = service
        .save_host(explicit, Some(saved_unconfigured.revision.clone()))
        .await
        .expect("NoAuth with Some(NoAuth) is explicit no-authentication");
    assert_eq!(
        saved_explicit.authentication_mode,
        HostAuthenticationMode::NoAuth
    );
    assert_eq!(
        saved_explicit.authentication,
        Some(SshAuthentication::NoAuth)
    );

    let password_ref = CredentialRef::new("credential:kerminal:ssh:test:target:password:v1")
        .expect("valid credential reference");
    let private_key = Some(SshAuthentication::PrivateKey {
        path: Some(PathBuf::from("C:/keys/id_ed25519")),
        secret: None,
        passphrase: None,
    });
    for (mode, authentication) in [
        (
            HostAuthenticationMode::NoAuth,
            Some(SshAuthentication::Password {
                secret: password_ref.clone(),
            }),
        ),
        (HostAuthenticationMode::NoAuth, private_key.clone()),
        (
            HostAuthenticationMode::Password,
            Some(SshAuthentication::NoAuth),
        ),
        (
            HostAuthenticationMode::Agent,
            Some(SshAuthentication::NoAuth),
        ),
    ] {
        let mut invalid = draft_for(&saved_explicit, "invalid");
        invalid.authentication_mode = mode;
        invalid.authentication = authentication;
        assert!(
            service
                .save_host(invalid, Some(saved_explicit.revision.clone()))
                .await
                .is_err(),
            "mode {mode:?} must reject mismatched NoAuth credentials"
        );
    }
}

#[tokio::test]
async fn no_auth_draft_rejects_non_ssh_protocols_without_authentication_material() {
    for protocol in [
        RemoteProtocol::Telnet,
        RemoteProtocol::Serial,
    ] {
        let original = password_host();
        let repository = MemoryHosts::new(original.clone(), SaveDisposition::Commit);
        let service = HostManagementService::new(Arc::new(repository.clone()));
        let mut draft = draft_for(&original, "invalid no-auth protocol");
        draft.protocol = protocol;
        draft.authentication = None;
        draft.authentication_mode = HostAuthenticationMode::NoAuth;
        match protocol {
            RemoteProtocol::Telnet => {
                draft.endpoint.port = 23;
            }
            RemoteProtocol::Serial => {
                draft.endpoint = HostEndpoint {
                    host: "/dev/ttyUSB0".to_owned(),
                    port: 0,
                    username: String::new(),
                };
                draft.serial = Some(dustterm_domain::sessions::SerialSessionTarget::new(
                    PathBuf::from("/dev/ttyUSB0"),
                ));
            }
            _ => unreachable!("test only constructs non-SSH/SFTP protocols"),
        }
        let error = service
            .save_host(draft, Some(original.revision.clone()))
            .await
            .expect_err("NoAuth must be rejected for non-SSH/SFTP protocols");
        assert_eq!(error.public_message(), "Only SSH and SFTP support sign-in without authentication");
        assert_eq!(
            repository
                .load_host(&original.id)
                .await
                .expect("original host remains readable")
                .expect("original host remains")
                .protocol,
            RemoteProtocol::Ssh
        );
    }
}

#[tokio::test]
async fn no_auth_save_cleans_old_references_only_after_commit() {
    let (service, host, vault) = fixture(SaveDisposition::Commit, None).await;
    let old = old_password_reference(&host.id);
    let mut draft = draft_for(&host, "no-auth");
    draft.authentication_mode = HostAuthenticationMode::NoAuth;
    draft.authentication = Some(SshAuthentication::NoAuth);
    let receipt = service
        .save_host_with_credentials(
            draft,
            Some(host.revision.clone()),
            Vec::new(),
            CancellationToken::new(),
        )
        .await
        .expect("switching to no-auth succeeds");
    assert_eq!(
        receipt.host.authentication_mode,
        HostAuthenticationMode::NoAuth
    );
    assert_eq!(receipt.host.authentication, Some(SshAuthentication::NoAuth));
    assert_eq!(receipt.cleanup, CredentialCleanupStatus::Complete);
    assert!(!vault.contains(&old).await.expect("vault lookup"));

    let (service, host, vault) = fixture(SaveDisposition::KnownFailure, None).await;
    let old = old_password_reference(&host.id);
    let mut draft = draft_for(&host, "no-auth");
    draft.authentication_mode = HostAuthenticationMode::NoAuth;
    draft.authentication = Some(SshAuthentication::NoAuth);
    assert!(
        service
            .save_host_with_credentials(
                draft,
                Some(host.revision.clone()),
                Vec::new(),
                CancellationToken::new(),
            )
            .await
            .is_err()
    );
    assert!(vault.contains(&old).await.expect("vault lookup"));
}

#[tokio::test]
async fn no_auth_rejects_credential_slots_and_copy_preserves_mode() {
    let (service, host, vault) = fixture(SaveDisposition::Commit, None).await;
    let old = old_password_reference(&host.id);
    let mut draft = draft_for(&host, "no-auth");
    draft.authentication_mode = HostAuthenticationMode::NoAuth;
    draft.authentication = Some(SshAuthentication::NoAuth);
    let result = service
        .save_host_with_credentials(
            draft,
            Some(host.revision.clone()),
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: dustterm_application::connections::credentials::SecretValue::new(
                    "should-not-save".to_owned(),
                ),
            }],
            CancellationToken::new(),
        )
        .await;
    assert!(result.is_err());
    assert_eq!(vault.0.lock().await.len(), 1);
    assert!(vault.contains(&old).await.expect("old credential kept"));

    let mut no_auth_host = host.clone();
    no_auth_host.authentication_mode = HostAuthenticationMode::NoAuth;
    no_auth_host.authentication = Some(SshAuthentication::NoAuth);
    let repository = MemoryHosts::new(no_auth_host.clone(), SaveDisposition::Commit);
    let copy_service = HostManagementService::new(Arc::new(repository));
    let copy = copy_service
        .draft_for_copy(&no_auth_host.id, "copy".to_owned())
        .await
        .expect("copy source exists");
    assert_eq!(copy.authentication_mode, HostAuthenticationMode::NoAuth);
    assert_eq!(copy.authentication, Some(SshAuthentication::NoAuth));
}

#[tokio::test]
async fn host_notes_preserve_multiline_text_and_normalize_empty_values() {
    let original = password_host();
    let repository = MemoryHosts::new(original.clone(), SaveDisposition::Commit);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let mut draft = draft_for(&original, "updated host");
    let expected_note = "Test text \n \t:";
    draft.note = Some(expected_note.to_owned());

    let saved = service
        .save_host(draft, Some(original.revision.clone()))
        .await
        .unwrap();
    assert_eq!(saved.note.as_deref(), Some(expected_note));

    let mut blank = draft_for(&saved, "updated host");
    blank.note = Some(" \n\t ".to_owned());
    let saved_without_note = service
        .save_host(blank, Some(saved.revision.clone()))
        .await
        .unwrap();
    assert_eq!(saved_without_note.note, None);

    for invalid_note in [
        Some("Medium".repeat(dustterm_application::connections::management::HOST_NOTE_MAX_CHARS + 1)),
        Some("Test text \0".to_owned()),
    ] {
        let mut invalid = draft_for(&saved_without_note, "updated host");
        invalid.note = invalid_note;
        assert!(
            service
                .save_host(invalid, Some(saved_without_note.revision.clone()))
                .await
                .is_err()
        );
    }
    assert_eq!(
        repository
            .load_host(&original.id)
            .await
            .unwrap()
            .unwrap()
            .note,
        None
    );
}

#[tokio::test]
async fn delete_host_cleans_credentials_only_after_confirmed_commit() {
    let (service, host, vault) = fixture(SaveDisposition::Commit, None).await;
    let old = old_password_reference(&host.id);
    let receipt = service
        .delete_host(&host.id, &host.revision)
        .await
        .expect("host deletion is confirmed");
    assert_eq!(
        receipt.credential_cleanup,
        CredentialCleanupStatus::Complete
    );
    assert!(!vault.contains(&old).await.expect("old reference removed"));
    assert!(
        service
            .load_host(&host.id)
            .await
            .expect("deleted host lookup succeeds")
            .is_none()
    );

    let (uncertain, host, vault) = fixture(SaveDisposition::UnknownFailure, None).await;
    let old = old_password_reference(&host.id);
    let result = uncertain.delete_host(&host.id, &host.revision).await;
    assert!(matches!(result, Err(AppError::OutcomeUnknown { .. })));
    assert!(
        vault
            .contains(&old)
            .await
            .expect("unknown result keeps vault ref")
    );
}

#[tokio::test]
async fn delete_group_reassigns_hosts_or_ungroups_atomically() {
    let first = host_group("dev", "Development", 0);
    let second = host_group("ops", "Operations", 1);
    let mut dev_host = password_host();
    dev_host.group_id = Some(first.id.clone());
    let mut second_host = password_host();
    second_host.group_id = Some(first.id.clone());
    let repository = MemoryHosts::with_directory(
        vec![dev_host.clone(), second_host.clone()],
        vec![first.clone(), second.clone()],
    );
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let groups = service.load_groups().await.expect("groups load");

    let receipt = service
        .delete_group(
            first.id.clone(),
            Some(second.id.clone()),
            groups.revision.clone().expect("group revision"),
        )
        .await
        .expect("group and memberships commit together");

    assert_eq!(receipt.reassigned_hosts, 2);
    assert_eq!(receipt.groups.groups, vec![second.clone()]);
    assert!(
        repository
            .list_hosts()
            .await
            .expect("host list after transaction")
            .iter()
            .all(|host| host.group_id.as_deref() == Some("ops"))
    );

    let mut ungrouped_host = password_host();
    ungrouped_host.group_id = Some(second.id.clone());
    let repository = MemoryHosts::with_directory(vec![ungrouped_host], vec![second.clone()]);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let groups = service.load_groups().await.expect("groups load");
    let receipt = service
        .delete_group(
            second.id.clone(),
            None,
            groups.revision.clone().expect("group revision"),
        )
        .await
        .expect("ungrouped is explicit valid destination");
    assert_eq!(receipt.reassigned_hosts, 1);
    assert!(receipt.groups.groups.is_empty());
    assert!(
        repository
            .list_hosts()
            .await
            .expect("host list after ungroup")
            .iter()
            .all(|host| host.group_id.is_none())
    );
}

#[tokio::test]
async fn delete_group_rejects_invalid_target_and_host_revision_race() {
    let source = host_group("dev", "Development", 0);
    let destination = host_group("ops", "Operations", 1);
    let mut host = password_host();
    host.group_id = Some(source.id.clone());
    let repository = MemoryHosts::with_directory(
        vec![host.clone()],
        vec![source.clone(), destination.clone()],
    );
    let service = HostManagementService::new(Arc::new(repository.clone()));
    let revision = service
        .load_groups()
        .await
        .expect("group read")
        .revision
        .expect("group revision");
    assert!(matches!(
        service
            .delete_group(source.id.clone(), Some(source.id.clone()), revision.clone())
            .await,
        Err(AppError::Invalid { .. })
    ));
    assert!(matches!(
        service
            .delete_group(
                source.id.clone(),
                Some("missing".to_owned()),
                revision.clone()
            )
            .await,
        Err(AppError::NotFound { .. })
    ));

    repository.state.lock().await.bump_host_before_group_delete = true;
    let result = service
        .delete_group(source.id.clone(), Some(destination.id.clone()), revision)
        .await;
    assert!(matches!(result, Err(AppError::Conflict { .. })));
    assert_eq!(
        repository
            .load_host(&host.id)
            .await
            .expect("host remains")
            .expect("host is not deleted")
            .group_id,
        Some(source.id.clone())
    );
    assert_eq!(
        service
            .load_groups()
            .await
            .expect("groups remain readable")
            .groups,
        vec![source, destination]
    );
}

#[tokio::test]
async fn default_catalog_falls_back_to_existing_lists() {
    let service = HostManagementService::new(Arc::new(MemoryHosts::new(
        password_host(),
        SaveDisposition::Commit,
    )));

    let catalog = service.list_catalog().await.unwrap();
    assert_eq!(
        catalog.hosts,
        service.list_hosts().await.unwrap(),
    );
    assert!(catalog.local_hosts.is_empty());
}

#[tokio::test]
async fn load_editable_credentials_resolves_all_host_secrets_and_redacts_debug() {
    use dustterm_application::connections::{
        CredentialResolver, ResolvedCredential,
    };
    use zeroize::Zeroizing;

    struct StaticResolver(HashMap<String, ResolvedCredential>);

    #[async_trait]
    impl CredentialResolver for StaticResolver {
        async fn resolve(
            &self,
            reference: &CredentialRef,
            _cancel: &CancellationToken,
        ) -> AppResult<ResolvedCredential> {
            match self.0.get(reference.as_str()) {
                Some(ResolvedCredential::Password(value)) => {
                    Ok(ResolvedCredential::Password(value.clone()))
                }
                Some(ResolvedCredential::KeyPassphrase(value)) => {
                    Ok(ResolvedCredential::KeyPassphrase(value.clone()))
                }
                Some(ResolvedCredential::PrivateKey(value)) => {
                    Ok(ResolvedCredential::PrivateKey(value.clone()))
                }
                None => Err(AppError::not_found("Test text 10")),
            }
        }
    }

    let key_ref = CredentialRef::new("credential:kerminal:ssh:h2:target:private-key:v1").unwrap();
    let phrase_ref =
        CredentialRef::new("credential:kerminal:ssh:h2:target:key-passphrase:v1").unwrap();

    let resolver = Arc::new(StaticResolver(HashMap::from([
        (
            key_ref.as_str().to_owned(),
            ResolvedCredential::PrivateKey(Zeroizing::new(b"PEM-BODY".to_vec())),
        ),
        (
            phrase_ref.as_str().to_owned(),
            ResolvedCredential::KeyPassphrase(Zeroizing::new("key-phrase".to_owned())),
        ),
    ])));

    let service = HostManagementService::new(Arc::new(MemoryHosts::new(
        password_host(),
        SaveDisposition::Commit,
    )))
    .with_local_environment_resolver(resolver);
    assert!(service.can_resolve_credentials());

    let mut ssh_host = password_host();
    ssh_host.authentication_mode = HostAuthenticationMode::PrivateKey;
    ssh_host.authentication = Some(SshAuthentication::PrivateKey {
        path: None,
        secret: Some(key_ref),
        passphrase: Some(phrase_ref),
    });
    let ssh_loaded = service
        .load_editable_credentials(&ssh_host, &CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(
        ssh_loaded.target_private_key.as_deref().map(String::as_str),
        Some("PEM-BODY")
    );
    assert_eq!(
        ssh_loaded.target_passphrase.as_deref().map(String::as_str),
        Some("key-phrase")
    );
    let debug = format!("{ssh_loaded:?}");
    for secret in ["PEM-BODY", "key-phrase"] {
        assert!(!debug.contains(secret));
    }
}
