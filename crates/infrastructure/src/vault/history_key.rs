//! The key that opens the encrypted command history. It lies in the vault like a password.

use std::{fs, path::PathBuf};

use zeroize::Zeroizing;

use crate::platform::locked_memory::LockedKey;

use super::{
    VaultStore,
    error::VaultError,
    format,
    key_management::validate_key_against_vault,
    store::{parse_key_bytes, parse_vault_bytes},
    transaction::{self, KEY_RELATIVE_PATH, PairUpdate, VAULT_RELATIVE_PATH, read_optional, read_pair},
};

/// The check of the data folder at start sets the whole vault aside when it meets an entry with an
/// unknown kind of name, also in versions before the encrypted history. They all know this one.
const ENTRY_ID: &str = "service:kerminal:command-history:v1";
/// The name in version 0.1.16, which that check did not know.
pub(crate) const FIRST_ENTRY_ID: &str = "command-history-key";
/// Where the check puts what it takes for damaged.
const SET_ASIDE: &str = ".dustterm-recovery";
const RETURNED_MARK: &str = "vault-returned";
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
        if let Some(first) = vault.entries.iter().position(|entry| entry.id == FIRST_ENTRY_ID) {
            let first = vault.entries.remove(first);
            let old = format::decrypt(&key, &first, FIRST_ENTRY_ID.as_bytes())?;
            if old.len() != KEY_BYTES {
                return Err(VaultError::InvalidData);
            }
            bytes.copy_from_slice(&old);
        } else {
            getrandom::fill(bytes.as_mut_slice()).map_err(|_| VaultError::InvalidData)?;
        }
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

    /// Version 0.1.16 took its own vault for damaged at the second start and set it aside, with all
    /// passwords. This brings them back once. Passwords saved since then stay as they are.
    pub fn return_set_aside_entries(&self) -> Result<usize, VaultError> {
        let folder = self.storage.root().join(SET_ASIDE);
        if !folder.is_dir() {
            return Ok(0);
        }
        let _guard = self
            .storage
            .lock()
            .map_err(|_| VaultError::LockUnavailable)?;
        transaction::recover_pending(&self.storage)?;
        let (Some(key_source), vault_source) = read_pair(&self.storage)? else {
            return Ok(0);
        };
        let mut vault = parse_vault_bytes(vault_source.as_ref().map(|source| source.as_slice()))?;

        let mut copies: Vec<PathBuf> = fs::read_dir(&folder)?
            .map(|item| item.map(|item| item.path()))
            .collect::<Result<_, _>>()?;
        // The names begin with the time. The newest copy of a password is the right one.
        copies.sort();
        let (mut used, mut returned) = (Vec::new(), 0);
        for copy in copies.iter().rev() {
            if !copy.is_dir() || copy.join(RETURNED_MARK).exists() {
                continue;
            }
            let originals = copy.join("originals");
            let Some(source) = read_optional(&originals.join(VAULT_RELATIVE_PATH))? else {
                continue;
            };
            // Anything else in this folder was set aside for a good reason.
            let Ok(old) = parse_vault_bytes(Some(source.as_slice())) else {
                continue;
            };
            if !old.entries.iter().any(|entry| entry.id == FIRST_ENTRY_ID) {
                continue;
            }
            // One entry of another key would make the whole vault unreadable.
            let old_key = read_optional(&originals.join(KEY_RELATIVE_PATH))?;
            if old_key.is_none_or(|old| old.as_slice() != key_source.as_slice()) {
                tracing::warn!(event = "VAULT_COPY_HAS_ANOTHER_KEY");
                continue;
            }
            for entry in old.entries {
                if entry.id == FIRST_ENTRY_ID {
                    // The oldest history key opens the most commands.
                    vault
                        .entries
                        .retain(|known| known.id != FIRST_ENTRY_ID && known.id != ENTRY_ID);
                    vault.entries.push(entry);
                } else if !vault.entries.iter().any(|known| known.id == entry.id) {
                    vault.entries.push(entry);
                    returned += 1;
                }
            }
            used.push(copy);
        }
        if used.is_empty() {
            return Ok(0);
        }
        vault.entries.sort_by(|left, right| left.id.cmp(&right.id));
        let vault_text = format::encode_vault(&vault)?;
        transaction::commit_pair_updates(
            &self.storage,
            PairUpdate {
                key: None,
                vault: Some(vault_text.as_bytes()),
            },
        )?;
        // Without the mark a password that is deleted later would come back at the next start.
        for copy in used {
            fs::write(copy.join(RETURNED_MARK), b"")?;
        }
        Ok(returned)
    }

    fn key_without_use(&self, source: &[u8]) -> Result<format::VaultKeyFile, VaultError> {
        if Self::is_protected(source)? {
            self.open_key_of(source, false)
        } else {
            parse_key_bytes(source)
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/vault_history_key.rs"]
mod tests;
