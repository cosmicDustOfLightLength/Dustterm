
use std::fs;

use dustterm_application::connections::management::HostManagementRepository;
use dustterm_infrastructure::{
    configuration::ConfigurationStore, connections::management::HostConfigurationRepository,
};
use tempfile::tempdir;

fn ssh_host_source(id: &str) -> String {
    format!(
        "schema_version = 3\n\
         protocol = \"ssh\"\n\
         id = \"{id}\"\n\
         name = \"Remote {id}\"\n\
         host = \"198.51.100.1\"\n\
         port = 22\n\
         username = \"bench\"\n\
         auth_type = \"agent\"\n\
         sort_order = 1\n\
         created_at = \"1\"\n\
         updated_at = \"1\"\n"
    )
}

fn local_host_source(id: &str) -> String {
    format!(
        "schema_version = 3\n\
         protocol = \"local\"\n\
         id = \"{id}\"\n\
         name = \"Local {id}\"\n\
         sort_order = 2\n\
         created_at = \"1\"\n\
         updated_at = \"1\"\n\
         [local]\n\
         shell = \"pwsh\"\n\
         args = []\n"
    )
}

#[tokio::test]
async fn empty_host_directory_rejects_unfinished_group_transaction() {
    let root = tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let repository = HostConfigurationRepository::new(store);

    assert!(
        repository
            .list_hosts()
            .await
            .unwrap()
            .is_empty(),
    );
    assert!(
        repository
            .list_local_hosts()
            .await
            .unwrap()
            .is_empty(),
    );

    let transactions = root.path().join(".storage-transactions");
    fs::create_dir_all(&transactions).unwrap();
    let journal = transactions.join("host-group.json");
    fs::write(&journal, b"{}").unwrap();

    assert!(
        repository.list_hosts().await.is_err(),
    );
    assert!(
        repository.list_local_hosts().await.is_err(),
    );
    assert_eq!(
        fs::read(&journal).unwrap(),
        b"{}",
    );
}

#[tokio::test]
async fn batch_read_preserves_host_classification_and_corrupt_error() {
    let root = tempdir().unwrap();
    let hosts = root.path().join("hosts");
    fs::create_dir_all(&hosts).unwrap();
    for id in ["remote-a", "remote-b"] {
        fs::write(hosts.join(format!("{id}.toml")), ssh_host_source(id)).unwrap();
    }
    for id in ["local-a", "local-b"] {
        fs::write(hosts.join(format!("{id}.toml")), local_host_source(id)).unwrap();
    }
    let broken = hosts.join("broken.toml");
    fs::write(&broken, "schema_version = 3\nprotocol = \"ssh\"\n").unwrap();

    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let repository = HostConfigurationRepository::new(store);
    assert!(
        repository.list_hosts().await.is_err(),
    );
    assert!(
        repository.list_local_hosts().await.is_err(),
    );

    fs::remove_file(&broken).unwrap();
    let remote = repository.list_hosts().await.unwrap();
    assert_eq!(
        remote
            .iter()
            .map(|host| host.id.as_str())
            .collect::<Vec<_>>(),
        ["remote-a", "remote-b"]
    );
    let local = repository.list_local_hosts().await.unwrap();
    assert_eq!(
        local
            .iter()
            .map(|host| host.id.as_str())
            .collect::<Vec<_>>(),
        ["local-a", "local-b"]
    );

    let catalog = repository.list_catalog().await.unwrap();
    assert_eq!(catalog.hosts, remote);
    assert_eq!(catalog.local_hosts, local);
}
