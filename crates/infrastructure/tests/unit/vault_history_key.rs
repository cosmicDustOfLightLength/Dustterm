use std::path::Path;

use dustterm_application::{
    connections::{
        CredentialResolver,
        credentials::{CredentialVaultRepository, NewProtection, SecretValue, VaultKeyRepository},
    },
    data_migration::DataMigrationRepository,
};
use dustterm_domain::{
    connections::credentials::{
        CredentialKind, CredentialMaterial, CredentialReference, CredentialScope,
    },
    identity::HostId,
};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::{data_migration::FileDataMigrationRepository, storage::StorageCoordinator};

fn reference(host: &str) -> CredentialReference {
    CredentialReference::new(
        CredentialKind::parse("ssh-host").expect("kind"),
        HostId::parse(host).expect("host"),
        CredentialScope::target(),
        CredentialMaterial::Password,
    )
    .expect("reference")
}

fn vault(root: &Path) -> VaultStore {
    VaultStore::open(StorageCoordinator::new(root.to_path_buf()))
}

async fn save(vault: &VaultStore, host: &str, password: &str) {
    vault
        .save(reference(host), Zeroizing::new(password.to_owned()))
        .await
        .expect("save a password");
}

async fn password(vault: &VaultStore, host: &str) -> Option<String> {
    use dustterm_application::connections::ResolvedCredential;
    match vault
        .resolve(reference(host).reference(), &CancellationToken::new())
        .await
    {
        Ok(ResolvedCredential::Password(text)) => Some(text.as_str().to_owned()),
        _ => None,
    }
}

/// What happens to the data folder at every start of the program.
fn start_of_program(root: &Path) {
    FileDataMigrationRepository::new(root)
        .migrate()
        .expect("check the data folder");
}

/// The history key under the name of version 0.1.16.
fn rename_to_first_id(root: &Path, vault: &VaultStore) {
    let (key, source) = read_pair(&vault.storage).expect("read");
    let key = vault.key_without_use(&key.expect("key")).expect("open key");
    let mut file = parse_vault_bytes(source.as_ref().map(|source| source.as_slice())).expect("vault");
    for entry in &mut file.entries {
        if entry.id == ENTRY_ID {
            let bytes = format::decrypt(&key, entry, ENTRY_ID.as_bytes()).expect("decrypt");
            *entry = format::encrypt(
                &key,
                FIRST_ENTRY_ID,
                ENTRY_KIND,
                FIRST_ENTRY_ID.as_bytes(),
                &bytes,
            )
            .expect("encrypt");
        }
    }
    fs::write(
        root.join(VAULT_RELATIVE_PATH),
        format::encode_vault(&file).expect("encode"),
    )
    .expect("write");
}

/// The copy that version 0.1.16 made: the vault is moved, the key stays and is copied.
fn set_aside(root: &Path, name: &str) {
    let copy = root.join(SET_ASIDE).join(name).join("originals");
    fs::create_dir_all(copy.join("secrets")).expect("folder");
    fs::rename(root.join(VAULT_RELATIVE_PATH), copy.join(VAULT_RELATIVE_PATH)).expect("move");
    fs::copy(root.join(KEY_RELATIVE_PATH), copy.join(KEY_RELATIVE_PATH)).expect("copy");
}

#[tokio::test]
async fn the_check_at_start_accepts_both_names_of_the_history_key() {
    let root = tempfile::tempdir().expect("data folder");
    start_of_program(root.path());
    let vault = vault(root.path());
    save(&vault, "host-a", "secret a").await;
    vault.history_key().expect("history key");

    for first_name in [false, true] {
        if first_name {
            rename_to_first_id(root.path(), &vault);
        }
        start_of_program(root.path());
        start_of_program(root.path());
        assert!(!root.path().join(SET_ASIDE).exists());
        assert_eq!(password(&vault, "host-a").await.as_deref(), Some("secret a"));
    }
}

#[tokio::test]
async fn a_vault_set_aside_by_0_1_16_comes_back_once() {
    let root = tempfile::tempdir().expect("data folder");
    let root = root.path();
    start_of_program(root);
    let before = vault(root);
    for host in ["host-a", "host-b", "host-c"] {
        save(&before, host, "old").await;
    }
    let code = before
        .protect(NewProtection::MasterPassword(SecretValue::new(
            "correct horse".to_owned(),
        )))
        .await
        .expect("protect");
    let history_key = *before.history_key().expect("history key").as_bytes();
    rename_to_first_id(root, &before);
    set_aside(root, "20270101T151930Z-first");
    // Meanwhile the program made a new vault, and the user typed one password again.
    save(&before, "host-b", "new").await;
    before.history_key().expect("another history key");
    rename_to_first_id(root, &before);
    set_aside(root, "20270101T160000Z-second");
    drop(before);

    // The vault is locked at start; bringing the entries back needs no password.
    start_of_program(root);
    let after = vault(root);
    assert_eq!(after.return_set_aside_entries().expect("return"), 3);
    after
        .unlock_with_code(SecretValue::from_zeroizing(code.into_zeroizing()))
        .await
        .expect("unlock");
    assert_eq!(password(&after, "host-a").await.as_deref(), Some("old"));
    assert_eq!(password(&after, "host-b").await.as_deref(), Some("new"));
    assert_eq!(password(&after, "host-c").await.as_deref(), Some("old"));
    assert_eq!(after.history_key().expect("history key").as_bytes(), &history_key);
    start_of_program(root);
    assert_eq!(password(&after, "host-a").await.as_deref(), Some("old"));

    after.remove(reference("host-a").reference()).await.expect("delete");
    assert_eq!(after.return_set_aside_entries().expect("nothing left"), 0);
    assert_eq!(password(&after, "host-a").await, None);
}

#[tokio::test]
async fn a_copy_with_another_key_is_left_alone() {
    let root = tempfile::tempdir().expect("data folder");
    let root = root.path();
    let vault = vault(root);
    save(&vault, "host-a", "old").await;
    vault.history_key().expect("history key");
    rename_to_first_id(root, &vault);
    set_aside(root, "20270101T151930Z-first");
    fs::remove_file(root.join(KEY_RELATIVE_PATH)).expect("remove key");
    save(&vault, "host-b", "new").await;

    assert_eq!(vault.return_set_aside_entries().expect("return"), 0);
    assert_eq!(password(&vault, "host-b").await.as_deref(), Some("new"));
}
