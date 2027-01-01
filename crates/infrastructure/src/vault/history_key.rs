//! The key that opens the encrypted command history. It lies in the vault like a password.

use zeroize::Zeroizing;

use crate::platform::locked_memory::LockedKey;

use super::{
    VaultStore,
    error::VaultError,
    format,
    key_management::validate_key_against_vault,
    store::{parse_key_bytes, parse_vault_bytes},
    transaction::{self, PairUpdate, read_pair},
};

const ENTRY_ID: &str = "command-history-key";
const ENTRY_KIND: &str = "command-history";
const KEY_BYTES: usize = 32;

impl VaultStore {
    /// Returns the key and makes it on the first call. It never asks for a password: a locked
    /// vault gives `Locked`. It also does not count as a use of the vault, because suggestions
    /// read the history all the time and the vault would never lock by itself.
    pub(crate) fn history_key(&self) -> Result<LockedKey, VaultError> {
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (key_source, vault_source) = read_pair(&self.storage)?;
        let mut vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;
        let (key, is_new) = match key_source.as_ref() {
            Some(source) => (self.key_without_use(source.as_slice())?, false),
            None if vault_source.is_none() => (format::new_key()?, true),
            None => return Err(VaultError::MissingKey),
        };
        validate_key_against_vault(&key, &vault)?;

        if let Some(entry) = vault.entries.iter().find(|entry| entry.id == ENTRY_ID) {
            let bytes = format::decrypt(&key, entry, ENTRY_ID.as_bytes())?;
            let bytes: &[u8; KEY_BYTES] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| VaultError::InvalidData)?;
            return Ok(LockedKey::new(bytes)?);
        }

        let mut bytes = Zeroizing::new([0_u8; KEY_BYTES]);
        getrandom::fill(bytes.as_mut_slice()).map_err(|_| VaultError::InvalidData)?;
        vault.entries.push(format::encrypt(
            &key,
            ENTRY_ID,
            ENTRY_KIND,
            ENTRY_ID.as_bytes(),
            bytes.as_slice(),
        )?);
        vault.entries.sort_by(|left, right| left.id.cmp(&right.id));
        let vault_text = format::encode_vault(&vault)?;
        let key_text = is_new.then(|| format::encode_key(&key)).transpose()?;
        transaction::commit_pair_updates(
            &self.storage,
            PairUpdate {
                key: key_text.as_ref().map(|text| text.as_bytes()),
                vault: Some(vault_text.as_bytes()),
            },
        )?;
        Ok(LockedKey::new(&bytes)?)
    }

    fn key_without_use(&self, source: &[u8]) -> Result<format::VaultKeyFile, VaultError> {
        if Self::is_protected(source)? {
            self.open_key_of(source, false)
        } else {
            parse_key_bytes(source)
        }
    }
}
