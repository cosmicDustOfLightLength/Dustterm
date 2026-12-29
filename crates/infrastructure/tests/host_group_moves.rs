
use std::{collections::BTreeMap, fs, sync::Arc};

use dustterm_application::{
    connections::{
        CredentialResolver,
        credentials::{CredentialService, CredentialVaultRepository, SecretValue},
        management::{
            CredentialCleanupStatus, HostAuthenticationMode, HostCredentialChange,
            HostCredentialSlot, HostDraft, HostGroupDraft, HostManagementRepository,
            HostManagementService, LocalHostDraft, RecoverableLocalHostSaveOutcome,
        },
    },
    error::{AppError, PublicErrorCode},
};
use dustterm_domain::{
    connections::{HostEndpoint, RemoteProtocol},
    identity::HostId,
    preferences::ConfigRevision,
};
use dustterm_infrastructure::{
    configuration::ConfigurationStore, connections::management::HostConfigurationRepository,
    vault::VaultStore,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

fn fixture() -> (TempDir, HostConfigurationRepository, HostManagementService) {
    let root = tempfile::tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let repository = HostConfigurationRepository::new(store);
    let service = HostManagementService::new(Arc::new(repository.clone()));
    (root, repository, service)
}

async fn create_group(
    service: &HostManagementService,
    id: &str,
    expected_revision: Option<ConfigRevision>,
) -> ConfigRevision {
    service
        .save_group(
            HostGroupDraft {
                icon: None,
                id: Some(id.to_owned()),
                name: id.to_owned(),
                sort_order: 0,
            },
            expected_revision,
        )
        .await
        .unwrap()
        .revision
        .unwrap()
}

fn remote_draft(id: HostId, group_id: &str) -> HostDraft {
    HostDraft {
        icon: None,
        id: Some(id),
        group_id: Some(group_id.to_owned()),
        name: "Build node".to_owned(),
        note: None,
        protocol: RemoteProtocol::Ssh,
        endpoint: HostEndpoint {
            host: "example.invalid".to_owned(),
            port: 2222,
            username: "deploy".to_owned(),
        },
        authentication: None,
        authentication_mode: HostAuthenticationMode::Agent,
        serial: None,
        tags: vec!["release".to_owned()],
        sort_order: 17,
        alive_check: None,
        connect_timeout_ms: 45_000,
        keepalive_interval_ms: Some(60_000),
        terminal_options: Default::default(),
        sftp_options: Default::default(),
    }
}

fn assert_conflict(result: Result<(), AppError>, path: &std::path::Path, before: &[u8]) {
    assert_eq!(
        result.unwrap_err().public_code(),
        PublicErrorCode::Conflict
    );
    if path.exists() {
        assert_eq!(fs::read(path).unwrap(), before);
    }
}

#[tokio::test]
async fn remote_move_preserves_complete_document_except_group_and_timestamp() {
    let (root, repository, service) = fixture();
    let groups = create_group(&service, "source", None).await;
    create_group(&service, "target", Some(groups)).await;
    let host_id = HostId::parse("remote-move").unwrap();
    let path = root.path().join("hosts/remote-move.toml");
    service
        .save_host(remote_draft(host_id.clone(), "source"), None)
        .await
        .unwrap();
    let source = fs::read_to_string(&path)
        .unwrap()
        .replace("group_id = \"source\"", "group_id = \"source\" # group note")
        + "\ncustom_extension = { enabled = true, values = [\"a\", \"b\"] }\n\n[third_party]\nowner = \"plugin\"\n";
    let source = source
        .lines()
        .map(|line| {
            if line.starts_with("updated_at = ") {
                format!("{line} # time note")
            } else {
                line.to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&path, &source).unwrap();
    let before = repository
        .load_host(&host_id)
        .await
        .unwrap()
        .unwrap();
    service
        .move_host_to_group(
            host_id.clone(),
            Some("target".to_owned()),
            before.revision.clone(),
        )
        .await
        .unwrap();
    let after = repository
        .load_host(&host_id)
        .await
        .unwrap()
        .unwrap();
    let mut expected = before.clone();
    expected.group_id = Some("target".to_owned());
    expected.updated_at = after.updated_at.clone();
    expected.revision = after.revision.clone();
    assert_eq!(after, expected);
    assert_ne!(after.revision, before.revision);

    let moved = fs::read_to_string(&path).unwrap();
    assert!(moved.contains("group_id = \"target\" # group note"));
    assert!(moved.contains("# time note"));
    let expected_moved = source.replace("group_id = \"source\"", "group_id = \"target\"");
    let expected_source = expected_moved
        .lines()
        .filter(|line| !line.starts_with("updated_at = "))
        .collect::<Vec<_>>();
    let actual_source = moved
        .lines()
        .filter(|line| !line.starts_with("updated_at = "))
        .collect::<Vec<_>>();
    assert_eq!(actual_source, expected_source);
}

#[tokio::test]
async fn local_move_preserves_encrypted_environment_across_group_and_ungrouped() {
    let root = tempfile::tempdir().unwrap();
    let configuration = ConfigurationStore::initialize(root.path()).unwrap();
    let vault = Arc::new(VaultStore::open(configuration.storage_coordinator()));
    let credentials = CredentialService::new(vault.clone() as Arc<dyn CredentialVaultRepository>);
    let repository: Arc<dyn HostManagementRepository> =
        Arc::new(HostConfigurationRepository::new(configuration));
    let service = HostManagementService::with_credentials(repository, credentials)
        .with_local_environment_resolver(vault as Arc<dyn CredentialResolver>);
    let groups = create_group(&service, "local-source", None).await;
    create_group(&service, "local-target", Some(groups)).await;
    let id = HostId::parse("local-move").unwrap();
    let mut environment = BTreeMap::new();
    environment.insert("PASSWORD".to_owned(), "never-write-this-secret".to_owned());
    environment.insert("PROJECT".to_owned(), "unchanged-project".to_owned());
    let outcome = service
        .save_local_host_recoverable(
            LocalHostDraft {
                icon: None,
                id: Some(id.clone()),
                group_id: Some("local-source".to_owned()),
                name: "Local build".to_owned(),
                shell: "shell-test".to_owned(),
                args: vec!["--login".to_owned()],
                cwd: Some("test-directory".to_owned()),
                env: environment.clone(),
                sort_order: 12,
            },
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let before = match outcome {
        RecoverableLocalHostSaveOutcome::Saved {
            host,
            credential_cleanup: CredentialCleanupStatus::Complete,
        } => host,
        _ => panic!("Test text"),
    };
    let path = root.path().join("hosts/local-move.toml");
    let vault_before = fs::read(root.path().join("secrets/vault.toml")).unwrap();

    service
        .move_host_to_group(
            id.clone(),
            Some("local-target".to_owned()),
            before.revision.clone(),
        )
        .await
        .unwrap();
    let grouped = service
        .load_local_host(&id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grouped.group_id.as_deref(), Some("local-target"));
    assert_eq!(grouped.environment_ref, before.environment_ref);
    assert_eq!(
        service
            .read_local_environment(&grouped, &CancellationToken::new())
            .await
            .unwrap(),
        environment
    );

    service
        .move_host_to_group(id.clone(), None, grouped.revision.clone())
        .await
        .unwrap();
    let ungrouped = service
        .load_local_host(&id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ungrouped.group_id, None);
    assert_eq!(ungrouped.environment_ref, before.environment_ref);
    assert_eq!(
        service
            .read_local_environment(&ungrouped, &CancellationToken::new())
            .await
            .unwrap(),
        environment
    );
    assert_eq!(
        fs::read(root.path().join("secrets/vault.toml")).unwrap(),
        vault_before
    );
    let raw = fs::read_to_string(path).unwrap();
    assert!(!raw.contains("never-write-this-secret"));
    assert!(!raw.contains("PASSWORD"));
    assert!(!raw.contains("unchanged-project"));
}

#[tokio::test]
async fn stale_missing_and_deleted_destination_never_write_host_documents() {
    let (root, repository, service) = fixture();
    let groups = create_group(&service, "source", None).await;
    create_group(&service, "target", Some(groups)).await;
    let id = HostId::parse("conflict-move").unwrap();
    let path = root.path().join("hosts/conflict-move.toml");
    service
        .save_host(remote_draft(id.clone(), "source"), None)
        .await
        .unwrap();
    let host = repository
        .load_host(&id)
        .await
        .unwrap()
        .unwrap();
    let original = fs::read(&path).unwrap();
    let stale = ConfigRevision::from_sha256("stale-revision".to_owned());
    assert_conflict(
        service
            .move_host_to_group(id.clone(), Some("target".to_owned()), stale)
            .await,
        &path,
        &original,
    );

    let missing_id = HostId::parse("missing-move").unwrap();
    let missing_path = root.path().join("hosts/missing-move.toml");
    assert_conflict(
        service
            .move_host_to_group(missing_id, Some("target".to_owned()), host.revision.clone())
            .await,
        &missing_path,
        &original,
    );
    assert!(!missing_path.exists());

    let groups_path = root.path().join("hosts/groups.toml");
    let groups_source = fs::read_to_string(&groups_path).unwrap();
    let target_start = groups_source
        .find("[[groups]]\nid = \"target\"")
        .unwrap();
    fs::write(&groups_path, &groups_source[..target_start]).unwrap();
    assert_conflict(
        service
            .move_host_to_group(id, Some("target".to_owned()), host.revision)
            .await,
        &path,
        &original,
    );
}

#[tokio::test]
async fn delete_group_and_hosts_removes_members_and_cleans_unreferenced_vault_credentials() {
    let root = tempfile::tempdir().unwrap();
    let configuration = ConfigurationStore::initialize(root.path()).unwrap();
    let vault = Arc::new(VaultStore::open(configuration.storage_coordinator()));
    let credentials = CredentialService::new(vault.clone() as Arc<dyn CredentialVaultRepository>);
    let repository: Arc<dyn HostManagementRepository> =
        Arc::new(HostConfigurationRepository::new(configuration));
    let service = HostManagementService::with_credentials(repository, credentials)
        .with_local_environment_resolver(vault.clone() as Arc<dyn CredentialResolver>);

    let rev = create_group(&service, "disposable", None).await;
    let rev = create_group(&service, "keep", Some(rev)).await;

    let mut doomed_remote = remote_draft(
        HostId::parse("doomed-remote").unwrap(),
        "disposable",
    );
    doomed_remote.authentication_mode = HostAuthenticationMode::Password;
    let saved_doomed_remote = service
        .save_host_with_credentials(
            doomed_remote,
            None,
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: SecretValue::new("doomed-secret-password".to_owned()),
            }],
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let doomed_remote_ref = match &saved_doomed_remote.host.authentication {
        Some(dustterm_domain::connections::SshAuthentication::Password { secret }) => {
            secret.clone()
        }
        other => panic!("Test text {other:?}"),
    };

    let mut doomed_env = BTreeMap::new();
    doomed_env.insert("API_TOKEN".to_owned(), "doomed-local-token".to_owned());
    let doomed_local_id = HostId::parse("doomed-local").unwrap();
    let doomed_local_outcome = service
        .save_local_host_recoverable(
            LocalHostDraft {
                icon: None,
                id: Some(doomed_local_id.clone()),
                group_id: Some("disposable".to_owned()),
                name: "Test text 2".to_owned(),
                shell: "shell-test".to_owned(),
                args: Vec::new(),
                cwd: None,
                env: doomed_env,
                sort_order: 0,
            },
            None,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let doomed_local_ref = match doomed_local_outcome {
        RecoverableLocalHostSaveOutcome::Saved { host, .. } => {
            host.environment_ref.unwrap()
        }
        _ => panic!("Test text 3"),
    };

    let mut kept_remote = remote_draft(HostId::parse("kept-remote").unwrap(), "keep");
    kept_remote.authentication_mode = HostAuthenticationMode::Password;
    let saved_kept_remote = service
        .save_host_with_credentials(
            kept_remote,
            None,
            vec![HostCredentialChange::Replace {
                slot: HostCredentialSlot::TargetPassword,
                secret: SecretValue::new("kept-secret-password".to_owned()),
            }],
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let kept_remote_ref = match &saved_kept_remote.host.authentication {
        Some(dustterm_domain::connections::SshAuthentication::Password { secret }) => {
            secret.clone()
        }
        other => panic!("Test text {other:?} 2"),
    };

    let receipt = service
        .delete_group_and_hosts("disposable".to_owned(), rev)
        .await
        .unwrap();

    assert_eq!(receipt.deleted_hosts, 2);
    assert_eq!(
        receipt.credential_cleanup,
        CredentialCleanupStatus::Complete
    );
    assert_eq!(receipt.groups.groups.len(), 1);
    assert_eq!(receipt.groups.groups[0].id, "keep");
    assert!(!root.path().join("hosts/doomed-remote.toml").exists());
    assert!(!root.path().join("hosts/doomed-local.toml").exists());
    assert!(root.path().join("hosts/kept-remote.toml").exists());

    let catalog = service.list_catalog().await.unwrap();
    assert_eq!(catalog.hosts.len(), 1);
    assert_eq!(catalog.hosts[0].id.as_str(), "kept-remote");
    assert!(catalog.local_hosts.is_empty());

    assert!(
        vault
            .resolve(&doomed_remote_ref, &CancellationToken::new())
            .await
            .is_err(),
    );
    assert!(
        vault
            .resolve(&doomed_local_ref, &CancellationToken::new())
            .await
            .is_err(),
    );
    assert!(
        vault
            .resolve(&kept_remote_ref, &CancellationToken::new())
            .await
            .is_ok(),
    );
}

#[tokio::test]
async fn the_icon_of_a_group_is_saved_changed_and_removed() {
    let (_root, _repository, service) = fixture();
    let mut revision = None;
    for icon in [Some("house"), Some("server-cog"), None] {
        let draft = HostGroupDraft {
            icon: icon.map(str::to_owned),
            id: Some("home".to_owned()),
            name: "Home".to_owned(),
            sort_order: 0,
        };
        let saved = service.save_group(draft, revision).await.expect("saved");
        assert_eq!(saved.groups[0].icon.as_deref(), icon);
        assert_eq!(service.load_groups().await.expect("read").groups[0].icon.as_deref(), icon);
        revision = saved.revision;
    }
    let wrong = HostGroupDraft {
        icon: Some("../House".to_owned()),
        id: Some("home".to_owned()),
        name: "Home".to_owned(),
        sort_order: 0,
    };
    assert!(service.save_group(wrong, revision).await.is_err());
}
