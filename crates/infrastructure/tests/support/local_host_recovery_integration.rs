
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use dustterm_application::connections::credentials::CredentialPresence;
use dustterm_application::{AppError, AppResult, PublicErrorCode};

struct FaultVault {
    inner: Arc<VaultStore>,
    unknown_after_save: AtomicBool,
    generic_after_save: AtomicBool,
    fail_remove: AtomicBool,
}

#[async_trait]
impl CredentialVaultRepository for FaultVault {
    async fn save(
        &self,
        reference: CredentialReference,
        secret: Zeroizing<String>,
    ) -> AppResult<CredentialVaultSaveMetadata> {
        let result = self.inner.save(reference, secret).await?;
        if self.unknown_after_save.swap(false, Ordering::SeqCst) {
            if self.generic_after_save.load(Ordering::SeqCst) {
                Err(AppError::infrastructure("Test text"))
            } else {
                Err(AppError::outcome_unknown("Test text 2"))
            }
        } else {
            Ok(result)
        }
    }

    async fn contains(&self, reference: &CredentialRef) -> AppResult<bool> {
        self.inner.contains(reference).await
    }

    async fn remove(&self, reference: &CredentialRef) -> AppResult<bool> {
        if self.fail_remove.load(Ordering::SeqCst) {
            return Err(AppError::infrastructure("Test text 3"));
        }
        self.inner.remove(reference).await
    }
}

fn fault_fixture() -> (
    TempDir,
    HostManagementService,
    Arc<FaultVault>,
    CredentialService,
) {
    let root = tempfile::tempdir().unwrap();
    let configuration = ConfigurationStore::initialize(root.path()).unwrap();
    let vault = Arc::new(VaultStore::open(configuration.storage_coordinator()));
    let fault = Arc::new(FaultVault {
        inner: vault.clone(),
        unknown_after_save: AtomicBool::new(false),
        generic_after_save: AtomicBool::new(false),
        fail_remove: AtomicBool::new(false),
    });
    let credentials = CredentialService::new(fault.clone() as Arc<dyn CredentialVaultRepository>);
    let repository: Arc<dyn HostManagementRepository> =
        Arc::new(HostConfigurationRepository::new(configuration));
    let service = HostManagementService::with_credentials(repository, credentials.clone())
        .with_local_environment_resolver(vault as Arc<dyn CredentialResolver>);
    (root, service, fault, credentials)
}

#[tokio::test]
async fn unknown_vault_save_blocks_retry_until_recovered() {
    for generic_error in [false, true] {
        let (root, service, fault, credentials) = fault_fixture();
        let mut input = draft("local-unknown", None);
        input.env.insert("PASSWORD".into(), "unknown-secret".into());
        fault.unknown_after_save.store(true, Ordering::SeqCst);
        fault
            .generic_after_save
            .store(generic_error, Ordering::SeqCst);
        let recovery = match service
            .save_local_host_recoverable(input.clone(), None, CancellationToken::new())
            .await
            .unwrap()
        {
            RecoverableLocalHostSaveOutcome::OutcomeUnknown { error, recovery } => {
                assert_eq!(error.public_code(), PublicErrorCode::OutcomeUnknown);
                recovery
            }
            _ => panic!("Test text 4"),
        };
        let reference = recovery.new_reference().unwrap().clone();
        assert_eq!(
            credentials.inspect(&reference).await.unwrap(),
            CredentialPresence::Saved
        );
        assert!(
            root.path()
                .join(".storage-transactions/local-host-environment.json")
                .is_file()
        );
        match service
            .save_local_host_recoverable(input.clone(), None, CancellationToken::new())
            .await
        {
            Err(error) => assert_eq!(error.public_code(), PublicErrorCode::Conflict),
            _ => panic!("Test text 5"),
        }
        assert_eq!(
            service
                .recover_unknown_local_host_save(&recovery)
                .await
                .unwrap(),
            CredentialCleanupStatus::Complete
        );
        assert_eq!(
            credentials.inspect(&reference).await.unwrap(),
            CredentialPresence::Missing
        );
        assert!(
            !root
                .path()
                .join(".storage-transactions/local-host-environment.json")
                .exists()
        );
        saved(
            service
                .save_local_host_recoverable(input, None, CancellationToken::new())
                .await
                .unwrap(),
        );
    }
}

#[tokio::test]
async fn failed_delete_cleanup_keeps_journal_until_retry_succeeds() {
    let (root, service, fault, credentials) = fault_fixture();
    let mut input = draft("local-delete", None);
    input.env.insert("PASSWORD".into(), "delete-secret".into());
    let host = saved(
        service
            .save_local_host_recoverable(input, None, CancellationToken::new())
            .await
            .unwrap(),
    );
    let reference = host.environment_ref.clone().unwrap();
    fault.fail_remove.store(true, Ordering::SeqCst);
    let receipt = service
        .delete_local_host(&host.id, &host.revision)
        .await
        .unwrap();
    assert_eq!(
        receipt.credential_cleanup,
        CredentialCleanupStatus::Deferred { remaining: 1 }
    );
    assert!(
        service
            .load_local_host(&host.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        credentials.inspect(&reference).await.unwrap(),
        CredentialPresence::Saved
    );
    assert!(
        root.path()
            .join(".storage-transactions/local-host-environment.json")
            .is_file()
    );
    match service
        .save_local_host_recoverable(draft("next-local", None), None, CancellationToken::new())
        .await
    {
        Err(error) => assert_eq!(error.public_code(), PublicErrorCode::Conflict),
        _ => panic!("Test text 6"),
    }
    assert_eq!(
        service
            .recover_pending_local_host_save()
            .await
            .unwrap(),
        CredentialCleanupStatus::Deferred { remaining: 1 }
    );
    fault.fail_remove.store(false, Ordering::SeqCst);
    assert_eq!(
        service
            .recover_pending_local_host_save()
            .await
            .unwrap(),
        CredentialCleanupStatus::Complete
    );
    assert_eq!(
        credentials.inspect(&reference).await.unwrap(),
        CredentialPresence::Missing
    );
    assert!(
        !root
            .path()
            .join(".storage-transactions/local-host-environment.json")
            .exists()
    );
    saved(
        service
            .save_local_host_recoverable(draft("next-local", None), None, CancellationToken::new())
            .await
            .unwrap(),
    );
}

#[tokio::test]
async fn group_deleted_while_local_host_save_is_inflight_rejects_host() {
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
    let service = HostManagementService::with_credentials(repository.clone(), credentials.clone());
    let group = service
        .save_group(
            HostGroupDraft {
                icon: None,
                id: Some("removed-group".into()),
                name: "Removed".into(),
                sort_order: 0,
            },
            None,
        )
        .await
        .expect("Create group");
    let mut input = draft("local-group-race", Some("removed-group"));
    input
        .env
        .insert("PASSWORD".into(), "group-race-secret".into());
    let saving_service = service.clone();
    let saving = tokio::spawn(async move {
        saving_service
            .save_local_host_recoverable(input, None, CancellationToken::new())
            .await
    });
    entered.notified().await;
    let candidate = repository
        .pending_local_host_recovery()
        .await
        .unwrap()
        .unwrap()
        .new_reference()
        .unwrap()
        .clone();
    service
        .delete_group(
            "removed-group".into(),
            None,
            group.revision.unwrap(),
        )
        .await
        .unwrap();
    release.notify_one();
    match saving.await.unwrap() {
        Err(error) => assert_eq!(error.public_code(), PublicErrorCode::Conflict),
        _ => panic!("Test text 7"),
    }
    assert!(
        service
            .load_local_host(&HostId::parse("local-group-race").unwrap())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        credentials.inspect(&candidate).await.unwrap(),
        CredentialPresence::Missing
    );
    assert!(
        !root
            .path()
            .join(".storage-transactions/local-host-environment.json")
            .exists()
    );
}

#[test]
fn cross_process_recovery_probe() {
    let Some(root) = std::env::var_os("DUSTTERM_TEST_LOCAL_HOST_RECOVERY_ROOT") else {
        return;
    };
    let configuration = ConfigurationStore::initialize(&root).unwrap();
    let vault = Arc::new(VaultStore::open(configuration.storage_coordinator()));
    let credentials = CredentialService::new(vault as Arc<dyn CredentialVaultRepository>);
    let repository: Arc<dyn HostManagementRepository> =
        Arc::new(HostConfigurationRepository::new(configuration));
    let service = HostManagementService::with_credentials(repository, credentials);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let error = runtime
        .block_on(service.recover_pending_local_host_save())
        .unwrap_err();
    assert_eq!(error.public_code(), PublicErrorCode::Conflict);
    fs::write(
        std::path::Path::new(&root).join("recovery-probe-complete"),
        b"ok",
    )
    .unwrap();
}
