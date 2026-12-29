//! Tests of the vault protected by a security key, with a pretended key.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use dustterm_application::connections::{
    CredentialResolver, ResolvedCredential,
    credentials::{
        CredentialVaultRepository, SecretValue, VaultKeyAvailability, VaultKeyDocument,
        VaultKeyRepository, VaultProtection,
    },
};
use dustterm_domain::{
    connections::credentials::{
        CredentialKind, CredentialMaterial, CredentialReference, CredentialScope,
    },
    identity::HostId,
};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::storage::StorageCoordinator;

/// Computes the secret as a real key does: from its own secret, the entry and the stored value.
#[derive(Default)]
struct PretendedKey {
    seed: u8,
    touches: AtomicUsize,
    refuse: AtomicBool,
}

impl SecurityKey for PretendedKey {
    fn register(&self) -> Result<Vec<u8>, SecurityKeyError> {
        self.touches.fetch_add(1, Ordering::SeqCst);
        Ok(vec![self.seed; 48])
    }

    fn secret(&self, credential: &[u8], salt: &[u8; 32]) -> Result<KeySecret, SecurityKeyError> {
        self.touches.fetch_add(1, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        if self.refuse.load(Ordering::SeqCst) {
            return Err(SecurityKeyError::Cancelled);
        }
        let mut hash = Sha256::new();
        hash.update([self.seed]);
        hash.update(credential);
        hash.update(salt);
        Ok(Zeroizing::new(hash.finalize().into()))
    }
}

struct Fixture {
    root: tempfile::TempDir,
    device: Arc<PretendedKey>,
    store: VaultStore,
}

const LOCKED: VaultProtection = VaultProtection::On {
    method: ProtectionMethod::SecurityKey,
    unlocked: false,
};
const PASSWORD: &str = "correct horse";

fn open(root: &tempfile::TempDir, device: &Arc<PretendedKey>) -> VaultStore {
    VaultStore::with_security_key(
        StorageCoordinator::new(root.path().to_path_buf()),
        Some(device.clone()),
    )
}

fn reference() -> CredentialReference {
    CredentialReference::new(
        CredentialKind::parse("ssh").expect("kind"),
        HostId::parse("prod-1").expect("host"),
        CredentialScope::parse("target").expect("scope"),
        CredentialMaterial::Password,
    )
    .expect("reference")
}

async fn fixture() -> Fixture {
    let root = tempfile::tempdir().expect("folder");
    let device = Arc::new(PretendedKey {
        seed: 7,
        ..PretendedKey::default()
    });
    let store = open(&root, &device);
    store
        .save(reference(), Zeroizing::new(PASSWORD.to_owned()))
        .await
        .expect("password saved");
    Fixture {
        root,
        device,
        store,
    }
}

async fn password(store: &VaultStore) -> dustterm_application::AppResult<String> {
    match store
        .resolve(reference().reference(), &CancellationToken::new())
        .await?
    {
        ResolvedCredential::Password(value) => Ok(value.to_string()),
        _ => panic!("not a password"),
    }
}

fn key_file(root: &tempfile::TempDir) -> String {
    fs::read_to_string(root.path().join(KEY_RELATIVE_PATH)).expect("key file")
}

#[tokio::test]
async fn the_default_vault_never_asks_for_a_key() {
    let f = fixture().await;
    assert_eq!(f.store.protection().await.expect("state"), VaultProtection::Off { security_key: true });
    assert_eq!(password(&f.store).await.expect("password"), PASSWORD);
    f.store.unlock_sync().expect("nothing to unlock");
    assert_eq!(f.device.touches.load(Ordering::SeqCst), 0);
    let without = VaultStore::open(StorageCoordinator::new(f.root.path().to_path_buf()));
    assert_eq!(
        without.protection().await.expect("state"),
        VaultProtection::Off { security_key: false }
    );
    assert!(without.protect(NewProtection::SecurityKey).await.is_err());
}

#[tokio::test]
async fn protected_vault_opens_only_after_a_touch() {
    let f = fixture().await;
    let old_key = parse_key_bytes(key_file(&f.root).as_bytes()).expect("plain key");
    let folder = f.root.path().join("secrets");
    fs::write(folder.join("vault-key.toml.bak.1"), key_file(&f.root)).expect("old copy");
    f.store.protect(NewProtection::SecurityKey).await.expect("protected");

    // Nothing in the folder opens the vault: neither the old key nor the file.
    assert!(!key_file(&f.root).contains("master_key"));
    assert!(!key_file(&f.root).contains(old_key.master_key.as_str()));
    for item in walk(&folder) {
        let text = String::from_utf8_lossy(&fs::read(&item).expect("file")).into_owned();
        assert!(!text.contains("master_key"), "{}", item.display());
    }
    let vault = fs::read(folder.join("vault.toml")).expect("vault");
    let vault = parse_vault_bytes(Some(&vault)).expect("vault");
    assert!(validate_key_against_vault(&old_key, &vault).is_err());

    // After a restart one touch is enough for many passwords.
    let restarted = open(&f.root, &f.device);
    f.device.touches.store(0, Ordering::SeqCst);
    assert_eq!(
        restarted.availability().await.expect("state"),
        VaultKeyAvailability::Locked
    );
    assert!(restarted.contains(reference().reference()).await.expect("listed"));
    assert_eq!(f.device.touches.load(Ordering::SeqCst), 0);
    let (first, second) = tokio::join!(password(&restarted), password(&restarted));
    assert_eq!(first.expect("password"), PASSWORD);
    assert_eq!(second.expect("password"), PASSWORD);
    assert_eq!(f.device.touches.load(Ordering::SeqCst), 1);

    restarted.lock().await.expect("locked");
    assert_eq!(
        restarted.protection().await.expect("state"),
        LOCKED
    );
    restarted
        .save(reference(), Zeroizing::new("new".to_owned()))
        .await
        .expect("saving asks for the key too");
    assert_eq!(f.device.touches.load(Ordering::SeqCst), 2);
    assert_eq!(password(&restarted).await.expect("password"), "new");
}

fn walk(folder: &std::path::Path) -> Vec<std::path::PathBuf> {
    fs::read_dir(folder)
        .expect("folder")
        .map(|item| item.expect("item").path())
        .flat_map(|path| if path.is_dir() { walk(&path) } else { vec![path] })
        .collect()
}

#[tokio::test]
async fn another_key_or_a_refusal_does_not_open_it() {
    let f = fixture().await;
    f.store.protect(NewProtection::SecurityKey).await.expect("protected");
    let other = Arc::new(PretendedKey {
        seed: 8,
        ..PretendedKey::default()
    });
    assert!(password(&open(&f.root, &other)).await.is_err());

    // Several connections at once: the user refuses once, not once for each.
    f.device.refuse.store(true, Ordering::SeqCst);
    f.device.touches.store(0, Ordering::SeqCst);
    let locked = open(&f.root, &f.device);
    let (first, second, third) =
        tokio::join!(password(&locked), password(&locked), password(&locked));
    for result in [first, second, third] {
        assert_eq!(
            result.expect_err("refused").public_code(),
            dustterm_application::PublicErrorCode::Cancelled
        );
    }
    assert_eq!(f.device.touches.load(Ordering::SeqCst), 1);
    f.device.refuse.store(false, Ordering::SeqCst);
    assert_eq!(password(&locked).await.expect("asked again"), PASSWORD);
}

#[tokio::test]
async fn the_recovery_code_opens_the_vault_without_the_key() {
    let f = fixture().await;
    let code = f.store.protect(NewProtection::SecurityKey).await.expect("protected").into_zeroizing();
    assert_eq!(code.len(), 39);
    let lost = VaultStore::open(StorageCoordinator::new(f.root.path().to_path_buf()));
    assert!(password(&lost).await.is_err());
    let mut wrong = code.to_string();
    wrong.replace_range(0..1, if wrong.starts_with('A') { "B" } else { "A" });
    for wrong in [wrong.as_str(), "", "ABCD", "????"] {
        assert!(
            lost.unlock_with_code(SecretValue::new(wrong.to_owned()))
                .await
                .is_err()
        );
    }
    let typed = code.replace('-', " ").to_lowercase();
    lost.unlock_with_code(SecretValue::new(typed))
        .await
        .expect("unlocked");
    assert_eq!(password(&lost).await.expect("password"), PASSWORD);
    lost.unprotect().await.expect("turned off");
    assert_eq!(password(&lost).await.expect("password"), PASSWORD);
    assert!(key_file(&f.root).contains("master_key"));
}

#[tokio::test]
async fn turning_off_needs_the_key_and_protected_keys_are_not_handed_out() {
    let f = fixture().await;
    let plain = key_file(&f.root);
    f.store.protect(NewProtection::SecurityKey).await.expect("protected");
    assert!(f.store.protect(NewProtection::SecurityKey).await.is_err());
    assert!(f.store.read_key().await.is_err());
    assert!(f.store.export_key().await.is_err());
    assert!(f.store.rotate_key(false).await.is_err());
    assert!(f.store.save_key(VaultKeyDocument::new(plain)).await.is_err());

    let restarted = open(&f.root, &f.device);
    f.device.refuse.store(true, Ordering::SeqCst);
    assert!(restarted.unprotect().await.is_err());
    f.device.refuse.store(false, Ordering::SeqCst);
    restarted.unprotect().await.expect("turned off");
    assert_eq!(restarted.protection().await.expect("state"), VaultProtection::Off { security_key: true });
    assert_eq!(password(&restarted).await.expect("password"), PASSWORD);
}

#[tokio::test]
async fn an_unused_vault_locks_itself() {
    let f = fixture().await;
    f.store.protect(NewProtection::SecurityKey).await.expect("protected");
    let unused_for = |hours: u64| {
        f.store.lock.open_key().as_mut().expect("open").last_used = Instant::now()
            .checked_sub(Duration::from_secs(hours * 60 * 60))
            .expect("time");
    };
    let set = |lock_after_minutes, lock_with_screen| {
        f.store.set_lock_settings_sync(VaultSettings {
            lock_after_minutes,
            lock_with_screen,
        });
    };
    let is_open = || f.store.lock.open_key().is_some();
    set(0, false);
    unused_for(3);
    assert!(f.store.lock.close_when_idle().is_some(), "open until the end");
    set(4 * 60, false);
    assert!(is_open());
    f.store.screen_locked();
    assert!(is_open(), "the screen does not matter");
    set(4 * 60, true);
    f.store.screen_locked();
    assert!(!is_open());

    VaultKeyRepository::unlock(&f.store).await.expect("opened again");
    set(0, false);
    unused_for(1);
    f.store.lock.settings.lock().expect("settings").lock_after_minutes = 60;
    assert_eq!(f.store.protection().await.expect("state"), LOCKED);
    assert!(f.store.lock.close_when_idle().is_none());
    assert!(!is_open());

    // A shorter time closes it at once.
    VaultKeyRepository::unlock(&f.store).await.expect("opened again");
    set(0, false);
    unused_for(1);
    set(15, false);
    assert!(!is_open());
}

#[tokio::test]
async fn opening_and_locking_the_vault_is_announced() {
    let f = fixture().await;
    let mut changes = f.store.lock_changes().expect("changes");
    let mut changed = || {
        let changed = changes.has_changed().expect("open");
        changes.mark_unchanged();
        changed
    };
    assert_eq!(f.store.time_to_lock(), None);
    f.store.protect(NewProtection::SecurityKey).await.expect("protected");
    assert!(changed());
    let left = f.store.time_to_lock().expect("open");
    assert!(left > Duration::from_secs(59 * 60) && left <= Duration::from_secs(60 * 60));
    f.store.set_lock_settings(VaultSettings { lock_after_minutes: 0, lock_with_screen: false });
    assert_eq!(f.store.time_to_lock(), Some(Duration::MAX));

    VaultKeyRepository::lock(&f.store).await.expect("locked");
    assert!(changed());
    assert_eq!(f.store.time_to_lock(), None);
    // Asking for the state or for a password of the locked vault changes nothing.
    f.store.protection().await.expect("state");
    VaultKeyRepository::lock(&f.store).await.expect("locked");
    assert!(!changed());

    VaultKeyRepository::unlock(&f.store).await.expect("opened");
    assert!(changed());
    f.store.unprotect().await.expect("turned off");
    assert!(changed());
}

#[tokio::test]
async fn an_empty_vault_can_be_protected_and_a_changed_file_is_refused() {
    let root = tempfile::tempdir().expect("folder");
    let device = Arc::new(PretendedKey::default());
    let store = open(&root, &device);
    store.protect(NewProtection::SecurityKey).await.expect("protected");
    store
        .save(reference(), Zeroizing::new(PASSWORD.to_owned()))
        .await
        .expect("saved");
    assert_eq!(password(&store).await.expect("password"), PASSWORD);
    assert!(is_valid_key_file(key_file(&root).as_bytes()));

    let changed = key_file(&root).replace("workspace-default", "workspace-changed");
    fs::write(root.path().join(KEY_RELATIVE_PATH), changed).expect("written");
    assert!(password(&open(&root, &device)).await.is_err());
}

const MASTER: &str = "koń bateria zszywka";

/// Answers the questions in turn; `None` closes the window.
fn window(prompt: &MasterPasswordPrompt, answers: Vec<Option<&'static str>>) -> Arc<AtomicUsize> {
    let mut questions = prompt.listen();
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    std::thread::spawn(move || {
        for answer in answers {
            let Some(question) = questions.blocking_recv() else {
                return;
            };
            count.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(50));
            if let Some(answer) = answer {
                question.answer(Zeroizing::new(answer.to_owned()));
            }
        }
    });
    asked
}

fn open_with_prompt(root: &tempfile::TempDir) -> (VaultStore, Arc<MasterPasswordPrompt>) {
    let prompt = Arc::new(MasterPasswordPrompt::default());
    let storage = StorageCoordinator::new(root.path().to_path_buf());
    (
        VaultStore::with_protection(storage, None, Some(prompt.clone())),
        prompt,
    )
}

fn master(password: &str) -> NewProtection {
    NewProtection::MasterPassword(SecretValue::new(password.to_owned()))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_master_password_opens_the_vault_and_nothing_on_the_disk_does() {
    let f = fixture().await;
    let old_key = parse_key_bytes(key_file(&f.root).as_bytes()).expect("plain key");
    let (store, _) = open_with_prompt(&f.root);
    for weak in ["krótkie", "aaaaaaaaaaaa"] {
        assert!(store.protect(master(weak)).await.is_err());
    }
    assert!(key_file(&f.root).contains("master_key"), "unchanged");
    store.protect(master(MASTER)).await.expect("protected");
    let file = key_file(&f.root);
    assert!(!file.contains(MASTER) && !file.contains("master_key"));
    assert!(file.contains("schema_version = 3"));
    assert!(is_valid_key_file(file.as_bytes()));
    let vault = fs::read(f.root.path().join("secrets/vault.toml")).expect("vault");
    let vault = parse_vault_bytes(Some(&vault)).expect("vault");
    assert!(validate_key_against_vault(&old_key, &vault).is_err());

    // After a restart: a wrong password is asked again, and one answer serves all connections.
    let (store, prompt) = open_with_prompt(&f.root);
    assert_eq!(
        store.protection().await.expect("state"),
        VaultProtection::On {
            method: ProtectionMethod::MasterPassword,
            unlocked: false
        }
    );
    let asked = window(&prompt, vec![Some("kon bateria zszywka"), Some(MASTER)]);
    let (first, second) = tokio::join!(password(&store), password(&store));
    assert_eq!(first.expect("password"), PASSWORD);
    assert_eq!(second.expect("password"), PASSWORD);
    assert_eq!(asked.load(Ordering::SeqCst), 2);

    // Closing the question refuses all waiting connections.
    let (store, prompt) = open_with_prompt(&f.root);
    let asked = window(&prompt, vec![None]);
    let (first, second) = tokio::join!(password(&store), password(&store));
    for result in [first, second] {
        assert_eq!(
            result.expect_err("refused").public_code(),
            dustterm_application::PublicErrorCode::Cancelled
        );
    }
    assert_eq!(asked.load(Ordering::SeqCst), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_master_password_can_be_changed_and_turned_off() {
    let f = fixture().await;
    let (store, prompt) = open_with_prompt(&f.root);
    let old_code = store
        .protect(master(MASTER))
        .await
        .expect("protected")
        .into_zeroizing();
    let old_file = key_file(&f.root);
    store.lock().await.expect("locked");
    // Changing asks for the old password first.
    window(&prompt, vec![None, Some(MASTER)]);
    assert!(store.protect(master("nowe hasło główne 7")).await.is_err());
    assert_eq!(key_file(&f.root), old_file);
    let code = store
        .protect(master("nowe hasło główne 7"))
        .await
        .expect("changed")
        .into_zeroizing();
    assert_eq!(password(&store).await.expect("password"), PASSWORD);

    let (store, prompt) = open_with_prompt(&f.root);
    assert!(
        store
            .unlock_with_code(SecretValue::new(old_code.to_string()))
            .await
            .is_err()
    );
    store
        .unlock_with_code(SecretValue::new(code.to_string()))
        .await
        .expect("the new code");
    store.lock().await.expect("locked");
    window(&prompt, vec![Some(MASTER), Some("nowe hasło główne 7")]);
    store.unprotect().await.expect("turned off");
    assert_eq!(password(&store).await.expect("password"), PASSWORD);
    assert!(key_file(&f.root).contains("master_key"));

    // The old key file with the old password is useless too.
    fs::write(f.root.path().join(KEY_RELATIVE_PATH), old_file).expect("written");
    let (store, prompt) = open_with_prompt(&f.root);
    window(&prompt, vec![Some(MASTER)]);
    assert!(password(&store).await.is_err());
}

#[test]
fn a_changed_cost_of_the_password_is_refused() {
    let file = |memory: u32, passes: u32| {
        let empty = "nonce = \"\"\nciphertext = \"\"\n";
        format!(
            "schema_version = 3\nkey_id = \"k\"\nalgorithm = \"{}\"\ncreated_at = \"\"\n\
             [password]\nsalt = \"{}\"\nmemory_kib = {memory}\npasses = {passes}\n\
             [password.key]\n{empty}[recovery]\n{empty}",
            format::VAULT_ALGORITHM,
            BASE64.encode([1; 32]),
        )
    };
    let valid = |text: String| ProtectedKeyFile::parse(text.as_bytes()).is_ok();
    assert!(valid(file(256 * 1024, 3)));
    assert!(!valid(file(8, 3)));
    assert!(!valid(file(u32::MAX, 3)));
    assert!(!valid(file(256 * 1024, 0)));
    assert!(!valid(file(256 * 1024, 5_000)));
}
