//! Vault key protected by a security key (FIDO2), with a recovery code as the second way in.
//!
//! The key file then holds the vault key only in encrypted form. The security key computes the
//! secret for it from a stored random value (extension hmac-secret) after a PIN and a touch; that
//! secret never touches the disk.

use std::{
    fs, io, str,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit, Payload},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::{
    VaultStore,
    error::VaultError,
    format::{self, SecretString, VaultKeyFile},
    key_management::validate_key_against_vault,
    store::{parse_key_bytes, parse_vault_bytes},
    transaction::{self, KEY_RELATIVE_PATH, PairUpdate, VAULT_RELATIVE_PATH, read_pair},
};

const PROTECTED_SCHEMA_VERSION: u32 = 2;
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 24;
const RECOVERY_BYTES: usize = 20;
const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// The vault locks itself after this time without use.
const LOCK_AFTER: Duration = Duration::from_secs(15 * 60);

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
    security_key: SecurityKeySlot,
    recovery: WrappedKey,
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
    key: SecretString,
    last_used: Instant,
}

#[derive(Default)]
pub(crate) struct VaultLock {
    device: Option<Arc<dyn SecurityKey>>,
    open: Mutex<Option<OpenKey>>,
    /// Only one question at a time; holds the time of the last refusal.
    question: Mutex<Option<Instant>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ProtectionState {
    Off,
    Locked,
    Unlocked,
}

impl VaultLock {
    pub(super) fn with_device(device: Option<Arc<dyn SecurityKey>>) -> Self {
        Self {
            device,
            ..Self::default()
        }
    }

    fn open_key(&self) -> MutexGuard<'_, Option<OpenKey>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock(&self) {
        *self.open_key() = None;
    }

    /// Returns how long the key may stay open, or closes it.
    fn close_when_idle(&self) -> Option<Duration> {
        let mut open = self.open_key();
        let left = LOCK_AFTER.checked_sub(open.as_ref()?.last_used.elapsed());
        if left.is_none_or(|left| left.is_zero()) {
            *open = None;
            return None;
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
        if version.schema_version != PROTECTED_SCHEMA_VERSION {
            return Ok(None);
        }
        let file: Self = toml::from_str(text).map_err(|_| VaultError::InvalidData)?;
        if file.algorithm != format::VAULT_ALGORITHM
            || file.key_id.trim().is_empty()
            || decode(&file.security_key.credential_id)?.is_empty()
            || decode(&file.security_key.salt)?.len() != KEY_BYTES
        {
            return Err(VaultError::InvalidData);
        }
        Ok(Some(file))
    }

    fn binding(&self, slot: &str) -> Vec<u8> {
        format!(
            "dustterm-vault-key\n{slot}\n{}\n{}\n{}\n{}",
            self.key_id, self.created_at, self.security_key.credential_id, self.security_key.salt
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

    fn unwrap(&self, slot: &str, secret: &[u8]) -> Result<SecretString, VaultError> {
        let wrapped = if slot == SLOT_RECOVERY {
            &self.recovery
        } else {
            &self.security_key.key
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
        if key.len() != KEY_BYTES {
            return Err(VaultError::InvalidData);
        }
        Ok(SecretString::new(BASE64.encode(key.as_slice())))
    }

    fn with_key(&self, key: &str) -> VaultKeyFile {
        VaultKeyFile {
            schema_version: format::KEY_SCHEMA_VERSION,
            key_id: self.key_id.clone(),
            algorithm: self.algorithm.clone(),
            created_at: self.created_at.clone(),
            master_key: SecretString::new(key.to_owned()),
        }
    }
}

const SLOT_SECURITY_KEY: &str = "security-key";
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
    /// The vault key of this file; `Locked` when the security key has to be used first.
    pub(super) fn load_key(&self, source: &[u8]) -> Result<VaultKeyFile, VaultError> {
        let Some(file) = ProtectedKeyFile::parse(source)? else {
            return parse_key_bytes(source);
        };
        let mut open = self.lock.open_key();
        match open.as_mut() {
            Some(open) if open.file == file.security_key.key && open.last_used.elapsed() < LOCK_AFTER => {
                open.last_used = Instant::now();
                Ok(file.with_key(open.key.as_str()))
            }
            _ => {
                *open = None;
                Err(VaultError::Locked)
            }
        }
    }

    pub(super) fn is_protected(source: &[u8]) -> Result<bool, VaultError> {
        ProtectedKeyFile::parse(source).map(|file| file.is_some())
    }

    pub(super) fn can_be_protected(&self) -> bool {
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
            open.file == file.security_key.key && open.last_used.elapsed() < LOCK_AFTER
        });
        Ok(if unlocked {
            ProtectionState::Unlocked
        } else {
            ProtectionState::Locked
        })
    }

    pub(super) fn lock_sync(&self) {
        self.lock.lock();
    }

    /// Asks for the security key if the vault is locked. The storage lock is not held meanwhile.
    pub(super) fn unlock_sync(&self) -> Result<(), VaultError> {
        let asked = Instant::now();
        let mut refused = self
            .lock
            .question
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.protection_sync()? != ProtectionState::Locked {
            return Ok(());
        }
        // Several connections started together: one refusal answers all of them.
        if refused.is_some_and(|refused| refused >= asked) {
            return Err(VaultError::SecurityKey(SecurityKeyError::Cancelled));
        }
        let Some(file) = self.protected_file()? else {
            return Ok(());
        };
        let device = self
            .lock
            .device
            .as_ref()
            .ok_or(VaultError::SecurityKey(SecurityKeyError::Unsupported))?;
        let salt = decode(&file.security_key.salt)?
            .try_into()
            .map_err(|_| VaultError::InvalidData)?;
        let secret = device
            .secret(&decode(&file.security_key.credential_id)?, &salt)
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
            file: file.security_key.key.clone(),
            key,
            last_used: Instant::now(),
        });
        self.close_later();
        Ok(())
    }

    /// Turns the protection on and returns the recovery code. Every password is encrypted again with
    /// a new key, so an old copy of the plain key file does not open the vault any more.
    pub(super) fn protect_sync(&self) -> Result<Zeroizing<String>, VaultError> {
        if self.protected_file()?.is_some() {
            return Err(VaultError::Protected);
        }
        let device = self
            .lock
            .device
            .as_ref()
            .ok_or(VaultError::SecurityKey(SecurityKeyError::Unsupported))?;
        let credential = device.register().map_err(VaultError::SecurityKey)?;
        let mut salt = [0_u8; KEY_BYTES];
        getrandom::fill(&mut salt).map_err(|_| VaultError::InvalidData)?;
        let secret = device
            .secret(&credential, &salt)
            .map_err(VaultError::SecurityKey)?;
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
            if Self::is_protected(source.as_slice())? {
                return Err(VaultError::Protected);
            }
            let old_key = parse_key_bytes(source.as_slice())?;
            vault.entries = format::reencrypt(&old_key, &new_key, &vault)?;
        } else if !vault.entries.is_empty() {
            return Err(VaultError::MissingKey);
        }

        let key_bytes = format::decode_key(&new_key)?;
        let empty = WrappedKey {
            nonce: String::new(),
            ciphertext: String::new(),
        };
        let mut file = ProtectedKeyFile {
            schema_version: PROTECTED_SCHEMA_VERSION,
            key_id: new_key.key_id.clone(),
            algorithm: new_key.algorithm.clone(),
            created_at: new_key.created_at.clone(),
            security_key: SecurityKeySlot {
                credential_id: BASE64.encode(&credential),
                salt: BASE64.encode(salt),
                key: empty.clone(),
            },
            recovery: empty,
        };
        file.security_key.key = file.wrap(SLOT_SECURITY_KEY, secret.as_slice(), &key_bytes)?;
        file.recovery = file.wrap(SLOT_RECOVERY, &code_bytes, &key_bytes)?;

        // Both ways in are checked on the finished text before anything is written.
        let key_text = toml::to_string_pretty(&file).map_err(|_| VaultError::InvalidData)?;
        let vault_text = format::encode_vault(&vault)?;
        let written = ProtectedKeyFile::parse(key_text.as_bytes())?.ok_or(VaultError::InvalidData)?;
        let written_vault = format::parse_vault(&vault_text)?;
        for (slot, secret) in [
            (SLOT_SECURITY_KEY, secret.as_slice()),
            (SLOT_RECOVERY, read_recovery_code(&code)?.as_slice()),
        ] {
            let key = written.with_key(written.unwrap(slot, secret)?.as_str());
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
        self.open_with(&file, SLOT_SECURITY_KEY, secret.as_slice())?;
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

    /// Runs `work`; if the vault turns out to be locked, asks for the security key and runs it again.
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
                tokio::time::sleep(left + Duration::from_millis(100)).await;
            }
        });
    }
}

#[cfg(test)]
#[path = "../../tests/unit/vault_security_key.rs"]
mod tests;
