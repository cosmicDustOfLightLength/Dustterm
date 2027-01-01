//! Encryption of the commands and folders in command.sqlite.
//!
//! Writing needs only the public half of the history key, so new commands are saved even while the
//! vault is locked. Reading older ones needs the secret half, which lies in the vault.
//!
//! An encrypted value is a BLOB: version, public key of the run of the program, nonce, ciphertext.
//! Text in the same column is a command from before the encryption.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use curve25519_dalek::montgomery::MontgomeryPoint;
use rusqlite::{
    Connection, OptionalExtension,
    functions::FunctionFlags,
    types::{Value, ValueRef},
};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use zeroize::Zeroizing;

use crate::{
    platform::locked_memory::LockedKey,
    vault::{VaultError, VaultStore},
};

const VERSION: u8 = 1;
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 24;
const CONTENT_START: usize = 1 + KEY_BYTES + NONCE_BYTES;
const PURPOSE: &[u8] = b"dustterm command history v1\n";

/// Columns with text that the user typed or with names from a server.
const SEALED_COLUMNS: [(&str, &str); 7] = [
    ("command_history", "command"),
    ("command_history", "cwd"),
    ("command_suggestion_feedback", "replacement_text"),
    ("command_suggestion_feedback", "input"),
    ("command_suggestion_feedback", "cwd"),
    ("command_suggestion_audit_events", "cwd"),
    ("command_suggestion_audit_events", "path"),
];

type PublicKey = [u8; KEY_BYTES];
type SharedKey = Zeroizing<[u8; KEY_BYTES]>;

/// What one run of the program encrypts with. It stays after the vault locks: these commands are
/// still on the screen anyway.
struct Run {
    public: PublicKey,
    key: SharedKey,
}

#[derive(Default)]
struct Keys {
    /// The public half of the history key.
    public: Option<PublicKey>,
    secret: Option<LockedKey>,
    run: Option<Run>,
    /// Keys of earlier runs, worked out once. They go away together with `secret`.
    earlier: HashMap<PublicKey, SharedKey>,
    vault_locked: bool,
}

pub(crate) struct HistoryCipher {
    vault: VaultStore,
    vault_changes: Mutex<watch::Receiver<()>>,
    keys: Arc<Mutex<Keys>>,
}

fn lock(keys: &Mutex<Keys>) -> MutexGuard<'_, Keys> {
    keys.lock().unwrap_or_else(PoisonError::into_inner)
}

impl HistoryCipher {
    pub(super) fn new(vault: VaultStore) -> Self {
        let mut changes = vault.lock_changes_sync();
        // The first look at the vault counts as a change.
        changes.mark_changed();
        let keys = Arc::new(Mutex::new(Keys::default()));
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            // Locking the vault takes the secret out of memory at once, not at the next command.
            let mut changes = vault.lock_changes_sync();
            let keys = Arc::downgrade(&keys);
            runtime.spawn(async move {
                while changes.changed().await.is_ok() {
                    let Some(keys) = keys.upgrade() else { return };
                    lock(&keys).forget_secret();
                }
            });
        }
        Self {
            vault,
            vault_changes: Mutex::new(changes),
            keys,
        }
    }

    /// Looks at the vault again if it was locked, unlocked or changed. Returns the public key when
    /// it may differ from the one in the database. Takes the storage lock.
    pub(super) fn follow_vault(&self) -> Option<PublicKey> {
        {
            let mut changes = self
                .vault_changes
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !changes.has_changed().unwrap_or(false) {
                return None;
            }
            changes.borrow_and_update();
        }
        let secret = self.vault.history_key();
        let mut keys = lock(&self.keys);
        keys.forget_secret();
        keys.vault_locked = matches!(secret, Err(VaultError::Locked));
        match secret {
            Ok(secret) => {
                let public = MontgomeryPoint::mul_base_clamped(*secret.as_bytes()).to_bytes();
                keys.use_public(public);
                keys.secret = Some(secret);
                Some(public)
            }
            Err(VaultError::Locked) => None,
            Err(error) => {
                tracing::warn!(event = "COMMAND_HISTORY_KEY_UNAVAILABLE", %error);
                None
            }
        }
    }

    /// Earlier commands exist only encrypted, and their key cannot be read now.
    pub(super) fn earlier_locked(&self) -> bool {
        let keys = lock(&self.keys);
        keys.vault_locked && keys.public.is_some()
    }

    /// Takes the public key from the database, adds the function `opened(value)` to its queries.
    pub(super) fn attach(&self, connection: &Connection) -> Result<(), rusqlite::Error> {
        connection.execute_batch(
            "CREATE TABLE IF NOT EXISTS history_key (
                id INTEGER PRIMARY KEY CHECK (id = 1), public BLOB NOT NULL
             )",
        )?;
        let public: Option<Vec<u8>> = connection
            .query_row("SELECT public FROM history_key", [], |row| row.get(0))
            .optional()?;
        if let Some(public) = public.and_then(|public| public.try_into().ok()) {
            lock(&self.keys).use_public(public);
        }
        let keys = self.keys.clone();
        connection.create_scalar_function(
            "opened",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DIRECTONLY,
            move |context| match context.get_raw(0) {
                ValueRef::Blob(sealed) => Ok(lock(&keys).open(sealed)),
                ValueRef::Text(text) => Ok(Some(String::from_utf8_lossy(text).into_owned())),
                _ => Ok(None),
            },
        )
    }

    /// Remembers the public key and encrypts what was written before there was one.
    pub(super) fn encrypt_old_entries(
        &self,
        connection: &mut Connection,
        public: PublicKey,
    ) -> Result<(), rusqlite::Error> {
        connection.execute(
            "INSERT INTO history_key (id, public) VALUES (1, ?1)
             ON CONFLICT (id) DO UPDATE SET public = excluded.public WHERE public <> excluded.public",
            [public.as_slice()],
        )?;
        let transaction = connection.transaction()?;
        let mut changed = 0;
        for (table, column) in SEALED_COLUMNS {
            let old = transaction
                .prepare(&format!(
                    "SELECT rowid, {column} FROM {table} WHERE typeof({column}) = 'text'"
                ))?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<Vec<(i64, String)>, _>>()?;
            let mut update =
                transaction.prepare(&format!("UPDATE {table} SET {column} = ?2 WHERE rowid = ?1"))?;
            for (row, text) in old {
                changed += update.execute((row, self.sealed(&text)))?;
            }
        }
        // Filled by the program that Dustterm comes from and not read any more.
        changed += transaction.execute("DELETE FROM command_suggestion_provider_cache", [])?;
        transaction.commit()?;
        if changed > 0 {
            // The old text is still in free pages and in the log file of the database.
            connection.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
        }
        Ok(())
    }

    /// The value to store. Without any key yet (the vault has been locked since before the
    /// encryption existed) it is plain text, and `encrypt_old_entries` takes care of it later.
    pub(super) fn sealed(&self, text: &str) -> Value {
        lock(&self.keys)
            .seal(text)
            .map_or_else(|| Value::Text(text.to_owned()), Value::Blob)
    }

    pub(super) fn sealed_option(&self, text: Option<&str>) -> Value {
        text.map_or(Value::Null, |text| self.sealed(text))
    }
}

impl Keys {
    fn forget_secret(&mut self) {
        self.secret = None;
        self.earlier.clear();
    }

    fn use_public(&mut self, public: PublicKey) {
        if self.public != Some(public) {
            self.public = Some(public);
            self.run = None;
        }
    }

    fn seal(&mut self, text: &str) -> Option<Vec<u8>> {
        let public = self.public?;
        if self.run.is_none() {
            let mut secret = Zeroizing::new([0_u8; KEY_BYTES]);
            getrandom::fill(secret.as_mut_slice()).ok()?;
            let run = MontgomeryPoint::mul_base_clamped(*secret).to_bytes();
            self.run = Some(Run {
                public: run,
                key: shared_key(&run, &public, MontgomeryPoint(public).mul_clamped(*secret)),
            });
        }
        let run = self.run.as_ref()?;
        let mut nonce = [0_u8; NONCE_BYTES];
        getrandom::fill(&mut nonce).ok()?;
        let content = cipher(&run.key)
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: text.as_bytes(),
                    aad: PURPOSE,
                },
            )
            .ok()?;
        let mut sealed = Vec::with_capacity(CONTENT_START + content.len());
        sealed.push(VERSION);
        sealed.extend_from_slice(&run.public);
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(&content);
        Some(sealed)
    }

    /// `None` while the vault is locked, and for values that belong to another vault.
    fn open(&mut self, sealed: &[u8]) -> Option<String> {
        if sealed.len() < CONTENT_START || sealed[0] != VERSION {
            return None;
        }
        let run: PublicKey = sealed[1..=KEY_BYTES].try_into().ok()?;
        let nonce: [u8; NONCE_BYTES] = sealed[1 + KEY_BYTES..CONTENT_START].try_into().ok()?;
        let key = match self.run.as_ref() {
            Some(current) if current.public == run => &current.key,
            _ => {
                let (secret, public) = (self.secret.as_ref()?, self.public?);
                self.earlier.entry(run).or_insert_with(|| {
                    shared_key(&run, &public, MontgomeryPoint(run).mul_clamped(*secret.as_bytes()))
                })
            }
        };
        let text = cipher(key)
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &sealed[CONTENT_START..],
                    aad: PURPOSE,
                },
            )
            .ok()?;
        String::from_utf8(text).ok()
    }
}

fn shared_key(run: &PublicKey, public: &PublicKey, secret: MontgomeryPoint) -> SharedKey {
    let mut hash = Sha256::new();
    hash.update(PURPOSE);
    hash.update(run);
    hash.update(public);
    hash.update(secret.as_bytes());
    Zeroizing::new(hash.finalize().into())
}

fn cipher(key: &SharedKey) -> XChaCha20Poly1305 {
    XChaCha20Poly1305::new(&(**key).into())
}
