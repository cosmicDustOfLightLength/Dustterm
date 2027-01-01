//! Vault key protected by a master password or by a security key (FIDO2), with a recovery code as
//! the second way in.
//!
//! The key file then holds the vault key only in encrypted form. Its secret is computed from the
//! password (Argon2id, slow and with a lot of memory on purpose) or by the security key from a
//! stored random value (extension hmac-secret) after a PIN and a touch. It never touches the disk.

use std::{
    fs, io, str,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use dustterm_application::connections::{
    credentials::{NewProtection, ProtectionMethod},
    master_password::{MasterPasswordPrompt, master_password_problem},
};
use dustterm_application::preferences::settings::VaultSettings;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::platform::locked_memory::LockedKey;

use super::{
    VaultStore,
    error::VaultError,
    format::{self, SecretString, VaultKeyFile},
    key_management::validate_key_against_vault,
    store::{parse_key_bytes, parse_vault_bytes},
    transaction::{self, KEY_RELATIVE_PATH, PairUpdate, VAULT_RELATIVE_PATH, read_pair},
};

const SECURITY_KEY_SCHEMA_VERSION: u32 = 2;
const PASSWORD_SCHEMA_VERSION: u32 = 3;
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 24;
const RECOVERY_BYTES: usize = 20;
const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// One guess costs this much memory (in KiB) and that many passes over it: about half a second.
const PASSWORD_COST: (u32, u32) = if cfg!(test) { (19 * 1024, 1) } else { (256 * 1024, 3) };
/// Limits for a file that somebody has changed.
const PASSWORD_MEMORY: std::ops::RangeInclusive<u32> = 19 * 1024..=2 * 1024 * 1024;
const PASSWORD_PASSES: std::ops::RangeInclusive<u32> = 1..=20;
/// How often an open vault looks whether it has to lock; the settings may change meanwhile.
const LOCK_CHECK: Duration = Duration::from_secs(30);

pub type KeySecret = Zeroizing<[u8; KEY_BYTES]>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SecurityKeyError {
    /// This system or this key cannot do it.
    Unsupported,
    /// The user cancelled, or nobody touched the key in time.
    Cancelled,
    /// Any other answer of the system.
    Failed(i32),
}

/// A FIDO2 key such as a YubiKey. Calls wait for the user and may take a minute.
pub trait SecurityKey: Send + Sync + 'static {
    /// Creates an entry for Dustterm on the key and returns its identifier, which is not secret.
    fn register(&self) -> Result<Vec<u8>, SecurityKeyError>;

    /// Computes the secret for `salt`. The same key, entry and salt always give the same secret.
    fn secret(
        &self,
        credential: &[u8],
        salt: &[u8; KEY_BYTES],
    ) -> Result<KeySecret, SecurityKeyError>;
}

#[derive(Clone, Serialize, Deserialize)]
struct ProtectedKeyFile {
    schema_version: u32,
    key_id: String,
    algorithm: String,
    created_at: String,
    /// Exactly one of these two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    security_key: Option<SecurityKeySlot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    password: Option<PasswordSlot>,
    recovery: WrappedKey,
}

#[derive(Clone, Serialize, Deserialize)]
struct PasswordSlot {
    salt: String,
    memory_kib: u32,
    passes: u32,
    key: WrappedKey,
}

#[derive(Clone, Serialize, Deserialize)]
struct SecurityKeySlot {
    credential_id: String,
    salt: String,
    key: WrappedKey,
}

#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
struct WrappedKey {
    nonce: String,
    ciphertext: String,
}

struct OpenKey {
    /// Ties the open key to the exact file it came from.
    file: WrappedKey,
    key: LockedKey,
    last_used: Instant,
}

#[derive(Default)]
pub(crate) struct VaultLock {
    device: Option<Arc<dyn SecurityKey>>,
    prompt: Option<Arc<MasterPasswordPrompt>>,
    open: Mutex<Option<OpenKey>>,
    settings: Mutex<VaultSettings>,
    changes: tokio::sync::watch::Sender<()>,
    /// Only one question at a time; holds the time of the last refusal.
    question: Mutex<Option<Instant>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProtectionState {
    Off,
    On {
        method: ProtectionMethod,
        unlocked: bool,
    },
}

impl VaultLock {
    pub(super) fn new(
        device: Option<Arc<dyn SecurityKey>>,
        prompt: Option<Arc<MasterPasswordPrompt>>,
    ) -> Self {
        Self {
            device,
            prompt,
            ..Self::default()
        }
    }

    fn open_key(&self) -> MutexGuard<'_, Option<OpenKey>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock(&self) {
        self.close(&mut self.open_key());
    }

    fn close(&self, open: &mut Option<OpenKey>) {
        if open.take().is_some() {
            self.changes.send_replace(());
        }
    }

    fn settings(&self) -> VaultSettings {
        *self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How long the key may still stay open; `None` when its time is over.
    fn time_left(&self, open: &OpenKey) -> Option<Duration> {
        let minutes = self.settings().lock_after_minutes;
        if minutes == 0 {
            return Some(Duration::MAX);
        }
        Duration::from_secs(u64::from(minutes) * 60)
            .checked_sub(open.last_used.elapsed())
            .filter(|left| !left.is_zero())
    }

    /// Returns how long the key may stay open, or closes it.
    fn close_when_idle(&self) -> Option<Duration> {
        let mut open = self.open_key();
        let left = self.time_left(open.as_ref()?);
        if left.is_none() {
            self.close(&mut open);
        }
        left
    }
}

impl ProtectedKeyFile {
    fn parse(source: &[u8]) -> Result<Option<Self>, VaultError> {
        #[derive(Deserialize)]
        struct Version {
            schema_version: u32,
        }
        let text = str::from_utf8(source).map_err(|_| VaultError::InvalidData)?;
        let version: Version = toml::from_str(text).map_err(|_| VaultError::InvalidData)?;
        if ![SECURITY_KEY_SCHEMA_VERSION, PASSWORD_SCHEMA_VERSION].contains(&version.schema_version)
        {
            return Ok(None);
        }
        let file: Self = toml::from_str(text).map_err(|_| VaultError::InvalidData)?;
        let valid = match (&file.security_key, &file.password) {
            (Some(slot), None) => {
                file.schema_version == SECURITY_KEY_SCHEMA_VERSION
                    && !decode(&slot.credential_id)?.is_empty()
                    && decode(&slot.salt)?.len() == KEY_BYTES
            }
            (None, Some(slot)) => {
                file.schema_version == PASSWORD_SCHEMA_VERSION
                    && decode(&slot.salt)?.len() == KEY_BYTES
                    && PASSWORD_MEMORY.contains(&slot.memory_kib)
                    && PASSWORD_PASSES.contains(&slot.passes)
            }
            _ => false,
        };
        if !valid || file.algorithm != format::VAULT_ALGORITHM || file.key_id.trim().is_empty() {
            return Err(VaultError::InvalidData);
        }
        Ok(Some(file))
    }

    fn method(&self) -> ProtectionMethod {
        if self.password.is_some() {
            ProtectionMethod::MasterPassword
        } else {
            ProtectionMethod::SecurityKey
        }
    }

    /// The vault key encrypted by the password or by the security key.
    fn main_key(&self) -> &WrappedKey {
        match (&self.security_key, &self.password) {
            (Some(slot), _) => &slot.key,
            (_, Some(slot)) => &slot.key,
            (None, None) => &self.recovery,
        }
    }

    fn binding(&self, slot: &str) -> Vec<u8> {
        let way = match (&self.security_key, &self.password) {
            (Some(slot), _) => format!("{}\n{}", slot.credential_id, slot.salt),
            (_, Some(slot)) => format!(
                "argon2id\n{}\n{}\n{}",
                slot.memory_kib, slot.passes, slot.salt
            ),
            (None, None) => String::new(),
        };
        format!(
            "dustterm-vault-key\n{slot}\n{}\n{}\n{way}",
            self.key_id, self.created_at
        )
        .into_bytes()
    }

    fn wrap(&self, slot: &str, secret: &[u8], key: &[u8]) -> Result<WrappedKey, VaultError> {
        let mut nonce = [0_u8; NONCE_BYTES];
        getrandom::fill(&mut nonce).map_err(|_| VaultError::InvalidData)?;
        let ciphertext = cipher(slot, secret)?
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: key,
                    aad: &self.binding(slot),
                },
            )
            .map_err(|_| VaultError::InvalidData)?;
        Ok(WrappedKey {
            nonce: BASE64.encode(nonce),
            ciphertext: BASE64.encode(ciphertext),
        })
    }

    fn unwrap(&self, slot: &str, secret: &[u8]) -> Result<LockedKey, VaultError> {
        let wrapped = if slot == SLOT_RECOVERY {
            &self.recovery
        } else {
            self.main_key()
        };
        let nonce: [u8; NONCE_BYTES] = decode(&wrapped.nonce)?
            .try_into()
            .map_err(|_| VaultError::InvalidData)?;
        let key = Zeroizing::new(
            cipher(slot, secret)?
                .decrypt(
                    &XNonce::from(nonce),
                    Payload {
                        msg: &decode(&wrapped.ciphertext)?,
                        aad: &self.binding(slot),
                    },
                )
                .map_err(|_| VaultError::WrongUnlockSecret)?,
        );
        let key = key
            .as_slice()
            .try_into()
            .map_err(|_| VaultError::InvalidData)?;
        Ok(LockedKey::new(key)?)
    }

    fn with_key(&self, key: &LockedKey) -> VaultKeyFile {
        VaultKeyFile {
            schema_version: format::KEY_SCHEMA_VERSION,
            key_id: self.key_id.clone(),
            algorithm: self.algorithm.clone(),
            created_at: self.created_at.clone(),
            master_key: SecretString::new(BASE64.encode(key.as_bytes())),
        }
    }
}

const SLOT_SECURITY_KEY: &str = "security-key";
const SLOT_PASSWORD: &str = "master-password";
const SLOT_RECOVERY: &str = "recovery-code";

fn cipher(slot: &str, secret: &[u8]) -> Result<XChaCha20Poly1305, VaultError> {
    let mut hash = Sha256::new();
    hash.update(b"dustterm vault key wrap v1\n");
    hash.update(slot.as_bytes());
    hash.update(b"\n");
    hash.update(secret);
    let key = Zeroizing::new(<[u8; KEY_BYTES]>::from(hash.finalize()));
    XChaCha20Poly1305::new_from_slice(key.as_slice()).map_err(|_| VaultError::InvalidData)
}

/// The secret of a password. Slow on purpose, so that guessing takes years.
fn password_secret(slot: &PasswordSlot, password: &str) -> Result<KeySecret, VaultError> {
    let params = Params::new(slot.memory_kib, slot.passes, 1, Some(KEY_BYTES))
        .map_err(|_| VaultError::InvalidData)?;
    let mut secret = Zeroizing::new([0_u8; KEY_BYTES]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &decode(&slot.salt)?, secret.as_mut_slice())
        .map_err(|_| VaultError::InvalidData)?;
    Ok(secret)
}

fn random() -> Result<[u8; KEY_BYTES], VaultError> {
    let mut bytes = [0_u8; KEY_BYTES];
    getrandom::fill(&mut bytes).map_err(|_| VaultError::InvalidData)?;
    Ok(bytes)
}

fn decode(text: &str) -> Result<Vec<u8>, VaultError> {
    BASE64.decode(text).map_err(|_| VaultError::InvalidData)
}

/// 32 characters in groups of four, without letters and digits that look alike.
fn new_recovery_code() -> Result<(Zeroizing<String>, Zeroizing<Vec<u8>>), VaultError> {
    let mut bytes = Zeroizing::new(vec![0_u8; RECOVERY_BYTES]);
    getrandom::fill(bytes.as_mut_slice()).map_err(|_| VaultError::InvalidData)?;
    let mut code = Zeroizing::new(String::with_capacity(40));
    let (mut value, mut bits, mut count) = (0_u32, 0, 0);
    for byte in bytes.iter() {
        value = (value << 8) | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            if count > 0 && count % 4 == 0 {
                code.push('-');
            }
            code.push(char::from(CODE_ALPHABET[(value >> bits) as usize & 31]));
            count += 1;
        }
    }
    Ok((code, bytes))
}

fn read_recovery_code(code: &str) -> Result<Zeroizing<Vec<u8>>, VaultError> {
    let mut bytes = Zeroizing::new(Vec::with_capacity(RECOVERY_BYTES));
    let (mut value, mut bits) = (0_u32, 0);
    for letter in code.chars().filter(|letter| !letter.is_whitespace() && *letter != '-') {
        let position = CODE_ALPHABET
            .iter()
            .position(|known| char::from(*known) == letter.to_ascii_uppercase())
            .ok_or(VaultError::WrongUnlockSecret)?;
        value = (value << 5) | position as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            bytes.push((value >> bits) as u8);
        }
    }
    if bytes.len() != RECOVERY_BYTES || bits != 0 {
        return Err(VaultError::WrongUnlockSecret);
    }
    Ok(bytes)
}

pub(super) fn is_valid_key_file(source: &[u8]) -> bool {
    match ProtectedKeyFile::parse(source) {
        Ok(Some(_)) => true,
        Ok(None) => parse_key_bytes(source).is_ok(),
        Err(_) => false,
    }
}

impl VaultStore {
    /// The vault key of this file; `Locked` when it has to be opened first.
    pub(super) fn load_key(&self, source: &[u8]) -> Result<VaultKeyFile, VaultError> {
        self.open_key_of(source, true)
    }

    /// `is_use`: starts the time until the vault locks by itself again.
    pub(super) fn open_key_of(
        &self,
        source: &[u8],
        is_use: bool,
    ) -> Result<VaultKeyFile, VaultError> {
        let Some(file) = ProtectedKeyFile::parse(source)? else {
            return parse_key_bytes(source);
        };
        let mut open = self.lock.open_key();
        match open.as_mut() {
            Some(open) if open.file == *file.main_key() && self.lock.time_left(open).is_some() => {
                if is_use {
                    open.last_used = Instant::now();
                }
                Ok(file.with_key(&open.key))
            }
            _ => {
                self.lock.close(&mut open);
                Err(VaultError::Locked)
            }
        }
    }

    pub(super) fn is_protected(source: &[u8]) -> Result<bool, VaultError> {
        ProtectedKeyFile::parse(source).map(|file| file.is_some())
    }

    pub(super) fn has_security_key(&self) -> bool {
        self.lock.device.is_some()
    }

    fn protected_file(&self) -> Result<Option<ProtectedKeyFile>, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        match read_pair(&self.storage)?.0 {
            Some(source) => ProtectedKeyFile::parse(source.as_slice()),
            None => Ok(None),
        }
    }

    pub(super) fn protection_sync(&self) -> Result<ProtectionState, VaultError> {
        let Some(file) = self.protected_file()? else {
            return Ok(ProtectionState::Off);
        };
        let unlocked = self.lock.open_key().as_ref().is_some_and(|open| {
            open.file == *file.main_key() && self.lock.time_left(open).is_some()
        });
        Ok(ProtectionState::On {
            method: file.method(),
            unlocked,
        })
    }

    pub(super) fn lock_sync(&self) {
        self.lock.lock();
    }

    pub(super) fn set_lock_settings_sync(&self, settings: VaultSettings) {
        *self
            .lock
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = settings;
        // A shorter time may be over already.
        self.lock.close_when_idle();
    }

    pub(super) fn protection_changed(&self) {
        self.lock.changes.send_replace(());
    }

    pub(crate) fn lock_changes_sync(&self) -> tokio::sync::watch::Receiver<()> {
        self.lock.changes.subscribe()
    }

    pub(super) fn time_to_lock_sync(&self) -> Option<Duration> {
        self.lock.time_left(self.lock.open_key().as_ref()?)
    }

    /// Windows locked its screen or goes to sleep.
    pub fn screen_locked(&self) {
        if self.lock.settings().lock_with_screen {
            self.lock.lock();
        }
    }

    /// Asks for the password or the security key if the vault is locked. The storage lock is not held meanwhile.
    pub(super) fn unlock_sync(&self) -> Result<(), VaultError> {
        let asked = Instant::now();
        let mut refused = self
            .lock
            .question
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !matches!(self.protection_sync()?, ProtectionState::On { unlocked: false, .. }) {
            return Ok(());
        }
        let Some(file) = self.protected_file()? else {
            return Ok(());
        };
        // Several connections started together: one refusal answers all of them.
        if refused.is_some_and(|refused| refused >= asked) {
            return Err(match file.method() {
                ProtectionMethod::SecurityKey => {
                    VaultError::SecurityKey(SecurityKeyError::Cancelled)
                }
                ProtectionMethod::MasterPassword => VaultError::PasswordNotGiven,
            });
        }
        if let Some(slot) = file.password.as_ref() {
            let mut wrong = false;
            loop {
                let password = self
                    .lock
                    .prompt
                    .as_ref()
                    .and_then(|prompt| prompt.ask_blocking(wrong));
                let Some(password) = password else {
                    *refused = Some(Instant::now());
                    return Err(VaultError::PasswordNotGiven);
                };
                let secret = password_secret(slot, &password)?;
                match self.open_with(&file, SLOT_PASSWORD, secret.as_slice()) {
                    Err(VaultError::WrongUnlockSecret) => wrong = true,
                    result => return result,
                }
            }
        }
        let Some(slot) = file.security_key.as_ref() else {
            return Err(VaultError::InvalidData);
        };
        let device = self
            .lock
            .device
            .as_ref()
            .ok_or(VaultError::SecurityKey(SecurityKeyError::Unsupported))?;
        let salt = decode(&slot.salt)?
            .try_into()
            .map_err(|_| VaultError::InvalidData)?;
        let secret = device
            .secret(&decode(&slot.credential_id)?, &salt)
            .map_err(|error| {
                *refused = Some(Instant::now());
                VaultError::SecurityKey(error)
            })?;
        self.open_with(&file, SLOT_SECURITY_KEY, secret.as_slice())
    }

    pub(super) fn unlock_with_code_sync(&self, code: &str) -> Result<(), VaultError> {
        let secret = read_recovery_code(code)?;
        let Some(file) = self.protected_file()? else {
            return Ok(());
        };
        self.open_with(&file, SLOT_RECOVERY, secret.as_slice())
    }

    fn open_with(
        &self,
        file: &ProtectedKeyFile,
        slot: &str,
        secret: &[u8],
    ) -> Result<(), VaultError> {
        let key = file.unwrap(slot, secret)?;
        *self.lock.open_key() = Some(OpenKey {
            file: file.main_key().clone(),
            key,
            last_used: Instant::now(),
        });
        self.lock.changes.send_replace(());
        self.close_later();
        Ok(())
    }

    /// Turns the protection on and returns the recovery code. Every password is encrypted again with
    /// a new key, so an old copy of the plain key file does not open the vault any more. A new
    /// master password replaces the old one in the same way.
    pub(super) fn protect_sync(
        &self,
        protection: NewProtection,
    ) -> Result<Zeroizing<String>, VaultError> {
        let current = self.protected_file()?.map(|file| file.method());
        let changes_password = current == Some(ProtectionMethod::MasterPassword)
            && matches!(protection, NewProtection::MasterPassword(_));
        if current.is_some() && !changes_password {
            return Err(VaultError::Protected);
        }
        if changes_password {
            self.unlock_sync()?;
        }
        let empty = WrappedKey {
            nonce: String::new(),
            ciphertext: String::new(),
        };
        let (mut security_key, mut password) = (None, None);
        let (slot, secret) = match protection {
            NewProtection::SecurityKey => {
                let device = self
                    .lock
                    .device
                    .as_ref()
                    .ok_or(VaultError::SecurityKey(SecurityKeyError::Unsupported))?;
                let credential = device.register().map_err(VaultError::SecurityKey)?;
                let salt = random()?;
                let secret = device
                    .secret(&credential, &salt)
                    .map_err(VaultError::SecurityKey)?;
                security_key = Some(SecurityKeySlot {
                    credential_id: BASE64.encode(&credential),
                    salt: BASE64.encode(salt),
                    key: empty.clone(),
                });
                (SLOT_SECURITY_KEY, secret)
            }
            NewProtection::MasterPassword(text) => {
                let text = text.into_zeroizing();
                if let Some(problem) = master_password_problem(&text) {
                    return Err(VaultError::WeakPassword(problem));
                }
                let slot = PasswordSlot {
                    salt: BASE64.encode(random()?),
                    memory_kib: PASSWORD_COST.0,
                    passes: PASSWORD_COST.1,
                    key: empty.clone(),
                };
                let secret = password_secret(&slot, &text)?;
                password = Some(slot);
                (SLOT_PASSWORD, secret)
            }
        };
        let (code, code_bytes) = new_recovery_code()?;

        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (old_source, vault_source) = read_pair(&self.storage)?;
        let mut vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        let new_key = format::new_key()?;
        if let Some(source) = old_source.as_ref() {
            if Self::is_protected(source.as_slice())? && !changes_password {
                return Err(VaultError::Protected);
            }
            let old_key = self.load_key(source.as_slice())?;
            vault.entries = format::reencrypt(&old_key, &new_key, &vault)?;
        } else if !vault.entries.is_empty() {
            return Err(VaultError::MissingKey);
        }

        let key_bytes = format::decode_key(&new_key)?;
        let mut file = ProtectedKeyFile {
            schema_version: if password.is_some() {
                PASSWORD_SCHEMA_VERSION
            } else {
                SECURITY_KEY_SCHEMA_VERSION
            },
            key_id: new_key.key_id.clone(),
            algorithm: new_key.algorithm.clone(),
            created_at: new_key.created_at.clone(),
            security_key,
            password,
            recovery: empty,
        };
        let main_key = file.wrap(slot, secret.as_slice(), &key_bytes)?;
        if let Some(way) = file.security_key.as_mut() {
            way.key = main_key.clone();
        }
        if let Some(way) = file.password.as_mut() {
            way.key = main_key;
        }
        file.recovery = file.wrap(SLOT_RECOVERY, &code_bytes, &key_bytes)?;

        // Both ways in are checked on the finished text before anything is written.
        let key_text = toml::to_string_pretty(&file).map_err(|_| VaultError::InvalidData)?;
        let vault_text = format::encode_vault(&vault)?;
        let written = ProtectedKeyFile::parse(key_text.as_bytes())?.ok_or(VaultError::InvalidData)?;
        let written_vault = format::parse_vault(&vault_text)?;
        for (slot, secret) in [
            (slot, secret.as_slice()),
            (SLOT_RECOVERY, read_recovery_code(&code)?.as_slice()),
        ] {
            let key = written.with_key(&written.unwrap(slot, secret)?);
            validate_key_against_vault(&key, &written_vault)?;
        }
        transaction::commit_pair_updates(
            &self.storage,
            PairUpdate {
                key: Some(key_text.as_bytes()),
                vault: Some(vault_text.as_bytes()),
            },
        )?;
        if let Err(error) = self.remove_plain_backups() {
            tracing::warn!(%error, "old copies of the vault key could not be deleted");
        }
        self.open_with(&file, slot, secret.as_slice())?;
        Ok(code)
    }

    /// Writes the plain key file back. The vault has to be unlocked.
    pub(super) fn unprotect_sync(&self) -> Result<(), VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (source, vault_source) = read_pair(&self.storage)?;
        let source = source.ok_or(VaultError::MissingKey)?;
        if !Self::is_protected(source.as_slice())? {
            return Ok(());
        }
        let key = self.load_key(source.as_slice())?;
        let vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        validate_key_against_vault(&key, &vault)?;
        let text = format::encode_key(&key)?;
        transaction::commit_pair_updates(
            &self.storage,
            PairUpdate {
                key: Some(text.as_bytes()),
                vault: None,
            },
        )?;
        self.lock.lock();
        Ok(())
    }

    /// Earlier versions of both files, kept by key changes: the old key would open the old vault.
    fn remove_plain_backups(&self) -> io::Result<()> {
        let folder = self.storage.root().join("secrets");
        let names = [KEY_RELATIVE_PATH, VAULT_RELATIVE_PATH]
            .map(|path| path.rsplit('/').next().unwrap_or(path).to_owned());
        for item in fs::read_dir(folder)? {
            let item = item?;
            let name = item.file_name().to_string_lossy().into_owned();
            let is_copy = names.iter().any(|file| {
                name.starts_with(&format!("{file}.bak.")) || name.starts_with(&format!(".{file}.pending-"))
            });
            if is_copy && item.file_type()?.is_file() {
                fs::remove_file(item.path())?;
            }
        }
        Ok(())
    }

    /// Runs `work`; if the vault turns out to be locked, asks for the password or the security key and runs it again.
    pub(super) fn with_unlocked<T>(
        &self,
        work: impl Fn(&Self) -> Result<T, VaultError>,
    ) -> Result<T, VaultError> {
        match work(self) {
            Err(VaultError::Locked) => {
                self.unlock_sync()?;
                work(self)
            }
            result => result,
        }
    }

    /// Drops the open key from memory once it has not been used for a while.
    fn close_later(&self) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let lock: Weak<VaultLock> = Arc::downgrade(&self.lock);
        runtime.spawn(async move {
            while let Some(left) = lock.upgrade().and_then(|lock| lock.close_when_idle()) {
                let pause = left.min(LOCK_CHECK) + Duration::from_millis(100);
                tokio::time::sleep(pause).await;
            }
        });
    }
}

#[cfg(test)]
#[path = "../../tests/unit/vault_security_key.rs"]
mod tests;
