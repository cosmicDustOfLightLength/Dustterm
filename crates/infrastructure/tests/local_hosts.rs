
use std::{collections::BTreeMap, fs, process::Command, sync::Arc, time::Duration};

use async_trait::async_trait;
use dustterm_application::connections::{
    CredentialResolver,
    credentials::{
        CredentialService, CredentialVaultRepository, CredentialVaultSaveMetadata,
        SaveCredentialRequest, SecretValue,
    },
    management::{
        CredentialCleanupStatus, HostGroupDraft, HostManagementRepository, HostManagementService,
        LocalHostDraft, LocalHostSaveRecoveryToken, ManagedLocalHost,
        RecoverableLocalHostSaveOutcome,
    },
};
use dustterm_domain::{
    connections::{
        CredentialRef,
        credentials::{CredentialKind, CredentialMaterial, CredentialReference, CredentialScope},
    },
    identity::HostId,
};
use dustterm_infrastructure::{
    configuration::ConfigurationStore, connections::management::HostConfigurationRepository,
    vault::VaultStore,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

fn fixture() -> (TempDir, HostManagementService, HostManagementService) {
    let root = tempfile::tempdir().unwrap();
    let configuration = ConfigurationStore::initialize(root.path()).unwrap();
    let vault = Arc::new(VaultStore::open(configuration.storage_coordinator()));
    let credentials = CredentialService::new(vault.clone() as Arc<dyn CredentialVaultRepository>);
    let repository: Arc<dyn HostManagementRepository> =
        Arc::new(HostConfigurationRepository::new(configuration));
    let without_resolver = HostManagementService::new(repository.clone());
    let service = HostManagementService::with_credentials(repository, credentials)
        .with_local_environment_resolver(vault as Arc<dyn CredentialResolver>);
    (root, service, without_resolver)
}

fn draft(id: &str, group_id: Option<&str>) -> LocalHostDraft {
    LocalHostDraft {
        icon: None,
        id: Some(HostId::parse(id).unwrap()),
        group_id: group_id.map(str::to_owned),
        name: "Local test".to_owned(),
        shell: "shell-test".to_owned(),
        args: vec!["--login".to_owned()],
        cwd: Some("test-directory".to_owned()),
        env: BTreeMap::new(),
        sort_order: 10,
    }
}

fn saved(outcome: RecoverableLocalHostSaveOutcome) -> ManagedLocalHost {
    match outcome {
        RecoverableLocalHostSaveOutcome::Saved {
            host,
            credential_cleanup: CredentialCleanupStatus::Complete,
        } => host,
        _ => panic!("Test text"),
    }
}

#[tokio::test]
async fn local_host_environment_is_encrypted_and_saved_with_revision() {
    let (root, service, without_resolver) = fixture();
    let mut input = draft("local-encrypted", None);
    input.icon = Some("house".to_owned());
    input
        .env
        .insert("PASSWORD".into(), "secret-local-value".into());
    input.env.insert("PROJECT".into(), "demo-project".into());
    let original_env = input.env.clone();
    let host = saved(
        service
            .save_local_host_recoverable(input.clone(), None, CancellationToken::new())
            .await
            .unwrap(),
    );
    assert!(host.environment_ref.is_some());
    let loaded = service.load_local_host(&host.id).await.unwrap().unwrap();
    assert_eq!(loaded.icon.as_deref(), Some("house"));
    let raw =
        fs::read_to_string(root.path().join("hosts/local-encrypted.toml")).unwrap();
    assert!(!raw.contains("secret-local-value"));
    assert!(!raw.contains("PASSWORD"));
    assert!(!raw.contains("demo-project"));
    assert!(raw.contains("environment_ref"));
    let vault = fs::read_to_string(root.path().join("secrets/vault.toml")).unwrap();
    assert!(!vault.contains("secret-local-value"));
    assert_eq!(
        service
            .read_local_environment(&host, &CancellationToken::new())
            .await
            .unwrap(),
        original_env
    );
    let target = service
        .local_session_target(&host.id, &CancellationToken::new())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        target
            .environment
            .get(std::ffi::OsStr::new("PASSWORD"))
            .map(|value| value.as_os_str()),
        Some(std::ffi::OsStr::new("secret-local-value"))
    );
    assert_eq!(
        without_resolver
            .list_local_hosts()
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        without_resolver
            .read_local_environment(&host, &CancellationToken::new())
            .await
            .is_err()
    );
    assert!(
        service
            .load_host(&host.id)
            .await
            .unwrap()
            .is_none()
    );
    let unchanged_vault = fs::read(root.path().join("secrets/vault.toml")).unwrap();
    let conflict = service
        .save_local_host_recoverable(input, None, CancellationToken::new())
        .await;
    assert!(conflict.is_err());
    assert_eq!(
        fs::read(root.path().join("secrets/vault.toml")).unwrap(),
        unchanged_vault
    );
}

#[tokio::test]
async fn group_delete_reassigns_local_hosts_under_the_same_revision_gate() {
    let (_root, service, _) = fixture();
    let group = service
        .save_group(
            HostGroupDraft {
                icon: None,
                id: Some("group-a".into()),
                name: "A".into(),
                sort_order: 0,
            },
            None,
        )
        .await
        .unwrap();
    let host = saved(
        service
            .save_local_host_recoverable(
                draft("local-group", Some("group-a")),
                None,
                CancellationToken::new(),
            )
            .await
            .unwrap(),
    );
    let receipt = service
        .delete_group(
            "group-a".into(),
            None,
            group.revision.unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(receipt.reassigned_hosts, 1);
    let updated = service
        .load_local_host(&host.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.group_id, None);
    assert_ne!(updated.revision, host.revision);
}

#[tokio::test]
async fn interrupted_environment_save_recovers_from_persisted_journal() {
    for committed in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let configuration = ConfigurationStore::initialize(root.path()).unwrap();
        let vault = Arc::new(VaultStore::open(configuration.storage_coordinator()));
        let credentials =
            CredentialService::new(vault.clone() as Arc<dyn CredentialVaultRepository>);
        let repository: Arc<dyn HostManagementRepository> =
            Arc::new(HostConfigurationRepository::new(configuration));
        let host_id = HostId::parse("local-recovery").unwrap();
        let kind = CredentialKind::parse("local-host").unwrap();
        let scope = CredentialScope::parse("environment-00000000000000000000000000000001")
            .unwrap();
        let reference = CredentialReference::new(
            kind.clone(),
            host_id.clone(),
            scope.clone(),
            CredentialMaterial::Password,
        )
        .unwrap()
        .reference()
        .clone();
        let token = LocalHostSaveRecoveryToken::from_parts(
            "00000000-0000-4000-8000-000000000001".into(),
            host_id.clone(),
            None,
            None,
            Some(reference.clone()),
        )
        .unwrap();
        repository
            .begin_local_host_recovery(&token)
            .await
            .unwrap();
        credentials
            .save(SaveCredentialRequest {
                kind,
                host_id: host_id.clone(),
                scope,
                material: CredentialMaterial::Password,
                secret: SecretValue::new("{\"PASSWORD\":\"recovery-secret\"}".into()),
            })
            .await
            .unwrap();
        let journal = fs::read_to_string(
            root.path()
                .join(".storage-transactions/local-host-environment.json"),
        )
        .unwrap();
        assert!(!journal.contains("recovery-secret"));
        assert!(!journal.contains("PASSWORD"));
        if committed {
            repository
                .save_local_host(
                    host_id.clone(),
                    draft("local-recovery", None),
                    Some(reference.clone()),
                    None,
                )
                .await
                .unwrap();
        }
        drop(repository);
        drop(credentials);
        drop(vault);

        let reopened = ConfigurationStore::initialize(root.path()).unwrap();
        let vault = Arc::new(VaultStore::open(reopened.storage_coordinator()));
        let credentials =
            CredentialService::new(vault.clone() as Arc<dyn CredentialVaultRepository>);
        let repository: Arc<dyn HostManagementRepository> =
            Arc::new(HostConfigurationRepository::new(reopened));
        let service = HostManagementService::with_credentials(repository, credentials.clone())
            .with_local_environment_resolver(vault as Arc<dyn CredentialResolver>);
        assert_eq!(
            service
                .recover_pending_local_host_save()
                .await
                .unwrap(),
            CredentialCleanupStatus::Complete
        );
        assert_eq!(
            service
                .recover_pending_local_host_save()
                .await
                .unwrap(),
            CredentialCleanupStatus::Complete
        );
        assert_eq!(
            credentials.inspect(&reference).await.unwrap(),
            if committed {
                dustterm_application::connections::credentials::CredentialPresence::Saved
            } else {
                dustterm_application::connections::credentials::CredentialPresence::Missing
            }
        );
        if committed {
            let host = service
                .load_local_host(&host_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                service
                    .read_local_environment(&host, &CancellationToken::new())
                    .await
                    .unwrap()
                    .get("PASSWORD")
                    .map(String::as_str),
                Some("recovery-secret")
            );
        }
        assert!(
            !root
                .path()
                .join(".storage-transactions/local-host-environment.json")
                .exists()
        );
    }
}

struct PausedVault {
    inner: Arc<VaultStore>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl CredentialVaultRepository for PausedVault {
    async fn save(
        &self,
        reference: CredentialReference,
        secret: Zeroizing<String>,
    ) -> dustterm_application::AppResult<CredentialVaultSaveMetadata> {
        self.entered.notify_one();
        self.release.notified().await;
        self.inner.save(reference, secret).await
    }

    async fn contains(&self, reference: &CredentialRef) -> dustterm_application::AppResult<bool> {
        self.inner.contains(reference).await
    }

    async fn remove(&self, reference: &CredentialRef) -> dustterm_application::AppResult<bool> {
        self.inner.remove(reference).await
    }
}

#[tokio::test]
async fn recovery_waits_for_inflight_local_host_save() {
    let root = tempfile::tempdir().unwrap();
    let configuration = ConfigurationStore::initialize(root.path()).unwrap();
    let vault = Arc::new(VaultStore::open(configuration.storage_coordinator()));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let paused = Arc::new(PausedVault {
        inner: vault.clone(),
        entered: entered.clone(),
        release: release.clone(),
    });
    let credentials = CredentialService::new(paused as Arc<dyn CredentialVaultRepository>);
    let repository: Arc<dyn HostManagementRepository> =
        Arc::new(HostConfigurationRepository::new(configuration));
    let other_service =
        HostManagementService::with_credentials(repository.clone(), credentials.clone());
    let service = HostManagementService::with_credentials(repository, credentials)
        .with_local_environment_resolver(vault as Arc<dyn CredentialResolver>);
    let mut input = draft("local-concurrent", None);
    input
        .env
        .insert("PASSWORD".into(), "concurrent-secret".into());
    let saving_service = service.clone();
    let saving = tokio::spawn(async move {
        saving_service
            .save_local_host_recoverable(input, None, CancellationToken::new())
            .await
    });
    entered.notified().await;
    let error = other_service
        .recover_pending_local_host_save()
        .await
        .unwrap_err();
    assert_eq!(
        error.public_code(),
        dustterm_application::PublicErrorCode::Conflict
    );
    let probe = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "local_host_recovery::cross_process_recovery_probe",
            "--nocapture",
        ])
        .env("DUSTTERM_TEST_LOCAL_HOST_RECOVERY_ROOT", root.path())
        .status()
        .unwrap();
    assert!(probe.success());
    assert!(root.path().join("recovery-probe-complete").is_file());
    let recovering_service = service.clone();
    let mut recovering =
        tokio::spawn(async move { recovering_service.recover_pending_local_host_save().await });
    assert!(
        tokio::time::timeout(Duration::from_millis(30), &mut recovering)
            .await
            .is_err(),
    );
    release.notify_one();
    let host = saved(saving.await.unwrap().unwrap());
    assert_eq!(
        recovering.await.unwrap().unwrap(),
        CredentialCleanupStatus::Complete
    );
    assert_eq!(
        service
            .read_local_environment(&host, &CancellationToken::new())
            .await
            .unwrap()
            .get("PASSWORD")
            .map(String::as_str),
        Some("concurrent-secret")
    );
}

#[path = "support/local_host_recovery_integration.rs"]
mod local_host_recovery;
