
use std::{fs, sync::Arc};

use dustterm_application::connections::{
    credentials::{CredentialService, CredentialVaultRepository},
    management::{
        CredentialCleanupStatus, HostCredentialCleanup, HostCredentialReferenceCoverage,
        HostManagementRepository, HostManagementService, LocalHostDraft,
        RecoverableLocalHostSaveOutcome, ReferencedCredentialBehavior,
    },
};
use dustterm_domain::{connections::CredentialRef, identity::HostId};
use dustterm_infrastructure::{
    configuration::ConfigurationStore,
    connections::management::{AtomicHostCredentialCleanup, HostConfigurationRepository},
    vault::VaultStore,
};
use tokio_util::sync::CancellationToken;

const OLD_EXTENSION_HOST: &str = concat!(
    "schema_version = 3\n",
    "id = \"old-extension\"\n",
    "protocol = \"example-host\"\n",
    "provider_id = \"example.plugin\"\n",
    "name = \"Old extension\"\n",
    "sort_order = 0\n",
    "configuration_version = 1\n",
    "created_at = \"2026-01-01T00:00:00Z\"\n",
    "updated_at = \"2026-01-01T00:00:00Z\"\n",
    "\n[configuration]\naddress = \"192.0.2.1\"\n",
);

struct Fixture {
    root: tempfile::TempDir,
    vault: Arc<VaultStore>,
    repository: Arc<HostConfigurationRepository>,
    cleanup: AtomicHostCredentialCleanup,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().expect("config root");
        let store = ConfigurationStore::initialize(root.path()).expect("configuration");
        Self {
            vault: Arc::new(VaultStore::open(store.storage_coordinator())),
            repository: Arc::new(HostConfigurationRepository::new(store.clone())),
            cleanup: AtomicHostCredentialCleanup::new(store),
            root,
        }
    }

    async fn save_local(&self) -> (HostId, CredentialRef) {
        let hosts = HostManagementService::with_credentials(
            self.repository.clone(),
            CredentialService::new(self.vault.clone()),
        );
        let id = HostId::parse("coverage-local").expect("host id");
        let draft = LocalHostDraft {
            icon: None,
            id: Some(id.clone()),
            group_id: None,
            name: "Local".to_owned(),
            shell: "test-shell".to_owned(),
            args: Vec::new(),
            cwd: None,
            env: [("TEST_KEY".to_owned(), "test value".to_owned())]
                .into_iter()
                .collect(),
            sort_order: 0,
        };
        match hosts
            .save_local_host_recoverable(draft, None, CancellationToken::new())
            .await
            .expect("save local host")
        {
            RecoverableLocalHostSaveOutcome::Saved { host, .. } => {
                (id, host.environment_ref.expect("environment reference"))
            }
            RecoverableLocalHostSaveOutcome::OutcomeUnknown { .. } => panic!("save must commit"),
        }
    }

    async fn clean(&self, reference: &CredentialRef) -> CredentialCleanupStatus {
        self.cleanup
            .cleanup(
                std::slice::from_ref(reference),
                ReferencedCredentialBehavior::Defer,
            )
            .await
            .expect("cleanup status")
    }
}

#[tokio::test]
async fn local_environment_is_covered_and_removed_only_when_unreferenced() {
    let fixture = Fixture::new();
    let (id, reference) = fixture.save_local().await;
    match fixture
        .repository
        .credential_reference_coverage()
        .await
        .expect("scan references")
    {
        HostCredentialReferenceCoverage::Complete {
            additional_references,
            ..
        } => assert!(additional_references.contains(&reference)),
        HostCredentialReferenceCoverage::Unproven => panic!("known hosts prove coverage"),
    }
    assert_eq!(
        fixture.clean(&reference).await,
        CredentialCleanupStatus::Deferred { remaining: 1 }
    );
    assert!(fixture.vault.contains(&reference).await.expect("vault"));

    fs::remove_file(fixture.root.path().join(format!("hosts/{}.toml", id.as_str())))
        .expect("remove host");
    assert_eq!(
        fixture.clean(&reference).await,
        CredentialCleanupStatus::Complete
    );
    assert!(!fixture.vault.contains(&reference).await.expect("vault"));
}

#[tokio::test]
async fn hosts_left_by_the_original_extensions_are_skipped_and_kept() {
    let fixture = Fixture::new();
    let (id, reference) = fixture.save_local().await;
    let old_host = fixture.root.path().join("hosts/old-extension.toml");
    fs::write(&old_host, OLD_EXTENSION_HOST).expect("old host");
    let old_plugin = fixture.root.path().join("plugins/state.toml");
    fs::create_dir_all(old_plugin.parent().expect("parent")).expect("plugins");
    fs::write(&old_plugin, "old state").expect("old state");

    let catalog = fixture.repository.list_catalog().await.expect("host list");
    assert!(catalog.hosts.is_empty());
    assert_eq!(catalog.local_hosts.len(), 1);
    assert_eq!(catalog.local_hosts[0].id, id);

    fs::remove_file(fixture.root.path().join(format!("hosts/{}.toml", id.as_str())))
        .expect("remove host");
    assert_eq!(
        fixture.clean(&reference).await,
        CredentialCleanupStatus::Deferred { remaining: 1 }
    );
    assert!(fixture.vault.contains(&reference).await.expect("vault"));
    assert_eq!(
        fs::read_to_string(&old_host).expect("old host kept"),
        OLD_EXTENSION_HOST
    );
    assert_eq!(fs::read(&old_plugin).expect("old state kept"), b"old state");
}
