//! Commands in command.sqlite can be read only with the key from the vault.

use std::{fs, path::Path};

use dustterm_application::{
    commands::{CommandHistoryDraft, CommandHistoryRepository},
    connections::{
        CredentialResolver,
        credentials::{
            CredentialVaultRepository, NewProtection, SecretValue, VaultKeyRepository,
        },
    },
};
use dustterm_domain::{
    commands::{CommandHistoryListRequest, CommandHistorySource, CommandHistoryTarget},
    connections::credentials::{
        CredentialKind, CredentialMaterial, CredentialReference, CredentialScope,
    },
    identity::HostId,
};
use dustterm_infrastructure::{
    command_history::SqliteCommandHistoryRepository, storage::StorageCoordinator, vault::VaultStore,
};
use rusqlite::Connection;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

fn draft(command: &str) -> CommandHistoryDraft {
    CommandHistoryDraft {
        command: command.to_owned(),
        source: CommandHistorySource::User,
        target: CommandHistoryTarget::Local,
        session_id: None,
        pane_id: None,
        tab_id: None,
        profile_id: None,
        remote_host_id: None,
        cwd: Some("/srv/hidden-folder".to_owned()),
        shell: None,
    }
}

/// One run of the program: its own vault, locked when it is protected.
fn start(root: &Path) -> (VaultStore, SqliteCommandHistoryRepository) {
    let storage = StorageCoordinator::new(root.to_path_buf());
    let vault = VaultStore::open(storage.clone());
    let history = SqliteCommandHistoryRepository::open_with_vault(storage, vault.clone())
        .expect("open history");
    (vault, history)
}

async fn commands(history: &SqliteCommandHistoryRepository) -> Vec<String> {
    history
        .list(CommandHistoryListRequest::default())
        .await
        .expect("list history")
        .into_iter()
        .map(|entry| entry.command)
        .collect()
}

/// The history key shares the file with the passwords, and must never cost one of them.
#[tokio::test]
async fn saved_passwords_survive_the_history_key() {
    let root = tempfile::tempdir().expect("data folder");
    let storage = StorageCoordinator::new(root.path().to_path_buf());
    let vault = VaultStore::open(storage);
    let references: Vec<_> = (0..5)
        .map(|number| {
            CredentialReference::new(
                CredentialKind::parse("ssh-host").expect("kind"),
                HostId::parse(&format!("host-{number}")).expect("host id"),
                CredentialScope::target(),
                CredentialMaterial::Password,
            )
            .expect("reference")
        })
        .collect();
    for reference in &references {
        vault
            .save(reference.clone(), Zeroizing::new("old password".to_owned()))
            .await
            .expect("save a password");
    }
    let code = vault
        .protect(NewProtection::MasterPassword(SecretValue::new(
            "correct horse".to_owned(),
        )))
        .await
        .expect("protect the vault");
    drop(vault);

    // As after the update: the vault is locked and has no history key yet.
    let (vault, history) = start(root.path());
    assert!(commands(&history).await.is_empty());
    vault.unlock_with_code(code).await.expect("unlock");
    let cancel = CancellationToken::new();
    let (_, _, first) = tokio::join!(
        history.append(draft("at the same time")),
        commands(&history),
        vault.resolve(references[0].reference(), &cancel),
    );
    first.expect("a password during the first use of the key");
    for reference in &references {
        vault
            .resolve(reference.reference(), &cancel)
            .await
            .expect("every password is still there");
    }
}

/// Looks for the text in every file of the data folder.
fn found_on_disk(folder: &Path, text: &str) -> bool {
    fs::read_dir(folder).expect("read folder").any(|item| {
        let path = item.expect("folder entry").path();
        if path.is_dir() {
            return found_on_disk(&path, text);
        }
        fs::read(&path)
            .expect("read file")
            .windows(text.len())
            .any(|part| part == text.as_bytes())
    })
}

#[tokio::test]
async fn commands_are_not_readable_in_the_files() {
    let root = tempfile::tempdir().expect("data folder");
    let (_, history) = start(root.path());
    history.append(draft("uname --kernel")).await.expect("append");

    assert!(!found_on_disk(root.path(), "uname --kernel"));
    assert!(!found_on_disk(root.path(), "hidden-folder"));
    drop(history);

    let (_, history) = start(root.path());
    let found = history
        .list(CommandHistoryListRequest {
            query: Some("KERNEL".to_owned()),
            ..CommandHistoryListRequest::default()
        })
        .await
        .expect("search");
    assert_eq!(found[0].command, "uname --kernel");
    assert_eq!(found[0].cwd.as_deref(), Some("/srv/hidden-folder"));
    let prefix = history
        .list_prefix(CommandHistoryListRequest::default(), "uname".to_owned())
        .await
        .expect("prefix");
    assert_eq!(prefix.len(), 1);
}

#[tokio::test]
async fn the_history_from_before_is_encrypted_and_leaves_no_trace() {
    let root = tempfile::tempdir().expect("data folder");
    drop(start(root.path()));
    let database = root.path().join("data/command.sqlite");
    let connection = Connection::open(&database).expect("open database");
    for number in 0..200 {
        connection
            .execute(
                "INSERT INTO command_history (id, command, cwd) VALUES (?1, ?2, '/old-place')",
                (number.to_string(), format!("old-command {number}")),
            )
            .expect("write as before");
    }
    drop(connection);
    assert!(found_on_disk(root.path(), "old-command"));

    let (_, history) = start(root.path());
    assert_eq!(commands(&history).await.len(), 100);
    assert!(!found_on_disk(root.path(), "old-command"));
    assert!(!found_on_disk(root.path(), "old-place"));
}

#[tokio::test]
async fn a_locked_vault_hides_earlier_commands_and_still_saves_new_ones() {
    let root = tempfile::tempdir().expect("data folder");
    let (vault, history) = start(root.path());
    history.append(draft("first run")).await.expect("append");
    let code = vault
        .protect(NewProtection::MasterPassword(SecretValue::new(
            "correct horse".to_owned(),
        )))
        .await
        .expect("protect the vault");
    drop(history);

    let (vault, history) = start(root.path());
    assert!(commands(&history).await.is_empty());
    assert!(history.older_commands_locked());
    history.append(draft("second run")).await.expect("append while locked");
    assert_eq!(commands(&history).await, ["second run"]);
    assert!(!found_on_disk(root.path(), "second run"));

    vault.unlock_with_code(code).await.expect("unlock");
    assert_eq!(commands(&history).await, ["second run", "first run"]);
    assert!(!history.older_commands_locked());

    vault.lock().await.expect("lock");
    assert_eq!(commands(&history).await, ["second run"]);
}
