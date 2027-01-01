//! One-time repair of vault schema 1.

use std::{collections::HashSet, fs, io, path::Path, str};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use dustterm_application::{
    AppError, AppResult,
    data_migration::{DataMigrationSubsystem, RecoveryImpact},
};
use dustterm_domain::connections::{
    CredentialRef,
    credentials::{CredentialKind, CredentialReference},
};
use serde::Deserialize;
use toml_edit::{DocumentMut, Item, Value};

use super::workspace::outcome::{PlannerCompletion, PlannerOutcome};
use super::{FileEdit, profile_hosts};
use crate::vault::profile_migration::{self, MigrationKeyHealth};

const VAULT_RELATIVE_PATH: &str = "secrets/vault.toml";
const VAULT_KEY_RELATIVE_PATH: &str = "secrets/vault-key.toml";
const CURRENT_ALGORITHM: &str = "xchacha20poly1305";
const NONCE_BYTES: usize = 24;
const AUTH_TAG_BYTES: usize = 16;

#[derive(Deserialize)]
struct VaultDocument {
    schema_version: u32,
    #[serde(default)]
    entries: Vec<VaultEntryDocument>,
}

#[derive(Deserialize)]
struct VaultEntryDocument {
    id: String,
    kind: String,
    algorithm: String,
    key_id: String,
    #[serde(default)]
    associated_data: Option<String>,
    nonce: String,
    ciphertext: String,
    created_at: String,
    updated_at: String,
}

struct AadUpdate {
    id: String,
    encoded: String,
}

pub(super) fn plan_vault_migration_outcome(root: &Path) -> AppResult<PlannerOutcome> {
    let mut outcome = PlannerOutcome::new();
    match inspect_vault_source(root)? {
        VaultSourceState::Missing => {
            if let Some(failure) = vault_key_pair_failure(root, false) {
                return Ok(failure);
            }
            return Ok(outcome);
        }
        VaultSourceState::Unsafe(detail) => {
            outcome.push_issue(
                "unsafe_vault_path",
                DataMigrationSubsystem::Vault,
                RecoveryImpact::FeatureUnavailable,
                Some(VAULT_RELATIVE_PATH.to_owned()),
                Some(detail.to_owned()),
            );
            outcome.require_completion(PlannerCompletion::Deferred);
            return Ok(outcome);
        }
        VaultSourceState::Regular(before) => match plan_vault_bytes(before) {
            Ok(edit) => {
                if let Some(failure) = vault_key_pair_failure(root, true) {
                    return Ok(failure);
                }
                if let Some(edit) = edit {
                    outcome.push_edit(edit);
                }
            }
            Err(_) => {
                outcome.push_quarantine(
                    DataMigrationSubsystem::Vault,
                    VAULT_RELATIVE_PATH,
                    "corrupt_vault",
                    RecoveryImpact::FeatureUnavailable,
                    Some("The vault cannot be parsed or does not match the current format; the original ciphertext was kept".to_owned()),
                    true,
                );
                if has_regular_key_file(root) {
                    outcome.push_quarantine(
                        DataMigrationSubsystem::Vault,
                        VAULT_KEY_RELATIVE_PATH,
                        "vault_key_preserved",
                        RecoveryImpact::FeatureUnavailable,
                        Some("The vault key was archived with the damaged vault".to_owned()),
                        false,
                    );
                }
            }
        },
    }
    Ok(outcome)
}

pub(super) fn inspect_current_vault_outcome(root: &Path) -> AppResult<PlannerOutcome> {
    let mut outcome = PlannerOutcome::new();
    match inspect_vault_source(root)? {
        VaultSourceState::Missing => {
            if let Some(failure) = vault_key_pair_failure(root, false) {
                return Ok(failure);
            }
        }
        VaultSourceState::Unsafe(detail) => {
            outcome.push_issue(
                "unsafe_vault_path",
                DataMigrationSubsystem::Vault,
                RecoveryImpact::FeatureUnavailable,
                Some(VAULT_RELATIVE_PATH.to_owned()),
                Some(detail.to_owned()),
            );
            outcome.require_completion(PlannerCompletion::Deferred);
        }
        VaultSourceState::Regular(before) => {
            if let Ok(before) = plan_vault_bytes(before) {
                let _ = before;
                if let Some(failure) = vault_key_pair_failure(root, true) {
                    return Ok(failure);
                }
            } else {
                outcome.push_quarantine(
                    DataMigrationSubsystem::Vault,
                    VAULT_RELATIVE_PATH,
                    "corrupt_vault",
                    RecoveryImpact::FeatureUnavailable,
                    Some("The vault cannot be parsed or does not match the current format; the original ciphertext was kept".to_owned()),
                    true,
                );
                if has_regular_key_file(root) {
                    outcome.push_quarantine(
                        DataMigrationSubsystem::Vault,
                        VAULT_KEY_RELATIVE_PATH,
                        "vault_key_preserved",
                        RecoveryImpact::FeatureUnavailable,
                        Some("The vault key was archived with the damaged vault".to_owned()),
                        false,
                    );
                }
            }
        }
    }
    Ok(outcome)
}

fn vault_key_pair_failure(root: &Path, vault_present: bool) -> Option<PlannerOutcome> {
    let health = profile_migration::inspect_migration_key_health(root);
    match health {
        MigrationKeyHealth::Missing | MigrationKeyHealth::Valid => None,
        MigrationKeyHealth::Corrupt
            if !vault_present && !profile_hosts::profiles_require_credentials(root) =>
        {
            None
        }
        MigrationKeyHealth::Corrupt => {
            let mut outcome = PlannerOutcome::new();
            outcome.push_quarantine(
                DataMigrationSubsystem::Vault,
                VAULT_KEY_RELATIVE_PATH,
                "corrupt_vault_key",
                RecoveryImpact::FeatureUnavailable,
                Some("The credential key structure is damaged; the original was kept".to_owned()),
                true,
            );
            if vault_present {
                outcome.push_quarantine(
                    DataMigrationSubsystem::Vault,
                    VAULT_RELATIVE_PATH,
                    "vault_pair_invalidated",
                    RecoveryImpact::FeatureUnavailable,
                    Some("The damaged key makes its paired ciphertext unsafe to extend; both were kept".to_owned()),
                    true,
                );
            }
            Some(outcome)
        }
        MigrationKeyHealth::Unsafe | MigrationKeyHealth::Unreadable => {
            let mut outcome = PlannerOutcome::new();
            outcome.push_issue(
                if health == MigrationKeyHealth::Unsafe {
                    "unsafe_vault_key_path"
                } else {
                    "vault_key_check_deferred"
                },
                DataMigrationSubsystem::Vault,
                RecoveryImpact::FeatureUnavailable,
                Some(VAULT_KEY_RELATIVE_PATH.to_owned()),
                Some("The credential key cannot be read safely; the original file was kept".to_owned()),
            );
            outcome.require_completion(PlannerCompletion::Deferred);
            Some(outcome)
        }
    }
}

enum VaultSourceState {
    Missing,
    Unsafe(&'static str),
    Regular(Vec<u8>),
}

fn inspect_vault_source(root: &Path) -> AppResult<VaultSourceState> {
    let root_metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(VaultSourceState::Missing);
        }
        Err(error) => return Err(storage_error("Reading the vault root directory failed", error)),
    };
    if root_metadata.file_type().is_symlink() || !root_metadata.is_dir() {
        return Ok(VaultSourceState::Unsafe("The credential data root is not a safe directory"));
    }
    let secrets_path = root.join("secrets");
    let secrets_metadata = match fs::symlink_metadata(&secrets_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(VaultSourceState::Missing);
        }
        Err(error) => return Err(storage_error("Reading the credential directory failed", error)),
    };
    if secrets_metadata.file_type().is_symlink() || !secrets_metadata.is_dir() {
        return Ok(VaultSourceState::Unsafe("The credential directory is not a safe directory"));
    }
    let vault_path = root.join(VAULT_RELATIVE_PATH);
    let vault_metadata = match fs::symlink_metadata(&vault_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(VaultSourceState::Missing);
        }
        Err(error) => return Err(storage_error("Reading the vault file state failed", error)),
    };
    if vault_metadata.file_type().is_symlink() || !vault_metadata.is_file() {
        return Ok(VaultSourceState::Unsafe(
            "The vault path is not a regular file that can be read safely",
        ));
    }
    let source = match fs::read(&vault_path) {
        Ok(source) => source,
        Err(_) => return Ok(VaultSourceState::Unsafe("The vault file cannot be read")),
    };
    Ok(VaultSourceState::Regular(source))
}

fn has_regular_key_file(root: &Path) -> bool {
    fs::symlink_metadata(root.join(VAULT_KEY_RELATIVE_PATH))
        .is_ok_and(|metadata| !metadata.file_type().is_symlink() && metadata.is_file())
}

fn plan_vault_bytes(before: Vec<u8>) -> AppResult<Option<FileEdit>> {
    let source = str::from_utf8(&before).map_err(|_| invalid_vault())?;
    let parsed: VaultDocument = toml::from_str(source).map_err(|_| invalid_vault())?;
    if parsed.schema_version != 1 {
        return Err(invalid_vault());
    }

    let mut ids = HashSet::with_capacity(parsed.entries.len());
    let mut updates = Vec::new();
    for entry in &parsed.entries {
        if !ids.insert(entry.id.as_str()) {
            return Err(invalid_vault());
        }
        if let Some(encoded) = validate_entry(entry)? {
            updates.push(AadUpdate {
                id: entry.id.clone(),
                encoded,
            });
        }
    }
    if updates.is_empty() {
        return Ok(None);
    }

    let mut document = source.parse::<DocumentMut>().map_err(|_| invalid_vault())?;
    apply_aad_updates(&mut document, &parsed.entries, &updates)?;
    let after = document.to_string().into_bytes();
    if after == before {
        return Err(invalid_vault());
    }
    Ok(Some(FileEdit {
        relative_path: VAULT_RELATIVE_PATH.into(),
        before: Some(before),
        after,
    }))
}

fn validate_entry(entry: &VaultEntryDocument) -> AppResult<Option<String>> {
    let reference = CredentialRef::new(entry.id.clone()).map_err(|_| invalid_vault())?;
    CredentialKind::parse(&entry.kind).map_err(|_| invalid_vault())?;
    let host_reference = CredentialReference::parse(reference).ok();
    let service_reference = is_service_reference(entry.id.as_str())
        || entry.id == crate::vault::history_key::FIRST_ENTRY_ID;
    if host_reference.is_none() && !service_reference
        || entry.algorithm != CURRENT_ALGORITHM
        || entry.key_id.trim().is_empty()
        || entry.created_at.trim().is_empty()
        || entry.updated_at.trim().is_empty()
    {
        return Err(invalid_vault());
    }
    if let Some(parsed_reference) = host_reference
        && parsed_reference.reference().as_str() != entry.id
    {
        return Err(invalid_vault());
    }

    let nonce = BASE64.decode(&entry.nonce).map_err(|_| invalid_vault())?;
    let ciphertext = BASE64
        .decode(&entry.ciphertext)
        .map_err(|_| invalid_vault())?;
    if nonce.len() != NONCE_BYTES || ciphertext.len() < AUTH_TAG_BYTES {
        return Err(invalid_vault());
    }

    match entry.associated_data.as_deref() {
        Some(value) if !value.is_empty() => {
            let decoded = BASE64.decode(value).map_err(|_| invalid_vault())?;
            if decoded != entry.id.as_bytes() {
                return Err(invalid_vault());
            }
            Ok(None)
        }
        _ => Ok(Some(BASE64.encode(entry.id.as_bytes()))),
    }
}

fn is_service_reference(value: &str) -> bool {
    let mut parts = value.split(':');
    let (Some("service"), Some("kerminal"), Some(service), Some("v1"), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    !service.is_empty()
        && service
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn apply_aad_updates(
    document: &mut DocumentMut,
    entries: &[VaultEntryDocument],
    updates: &[AadUpdate],
) -> AppResult<()> {
    let update_by_id = updates
        .iter()
        .map(|update| (update.id.as_str(), update.encoded.as_str()))
        .collect::<std::collections::HashMap<_, _>>();
    let Some(item) = document.get_mut("entries") else {
        return Err(invalid_vault());
    };

    match item {
        Item::ArrayOfTables(tables) => {
            if tables.len() != entries.len() {
                return Err(invalid_vault());
            }
            for (table, parsed) in tables.iter_mut().zip(entries) {
                let id = table
                    .get("id")
                    .and_then(Item::as_str)
                    .ok_or_else(invalid_vault)?;
                if id != parsed.id {
                    return Err(invalid_vault());
                }
                if let Some(encoded) = update_by_id.get(id) {
                    set_table_string(table, "associated_data", encoded)?;
                }
            }
        }
        Item::Value(Value::Array(array)) => {
            if array.len() != entries.len() {
                return Err(invalid_vault());
            }
            for (value, parsed) in array.iter_mut().zip(entries) {
                let table = value.as_inline_table_mut().ok_or_else(invalid_vault)?;
                let id = table
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid_vault)?;
                if id != parsed.id {
                    return Err(invalid_vault());
                }
                if let Some(encoded) = update_by_id.get(id) {
                    set_inline_string(table, "associated_data", encoded);
                }
            }
        }
        _ => return Err(invalid_vault()),
    }
    Ok(())
}

fn set_table_string(table: &mut toml_edit::Table, key: &str, replacement: &str) -> AppResult<()> {
    if let Some(item) = table.get_mut(key) {
        let value = item.as_value_mut().ok_or_else(invalid_vault)?;
        let decor = value.decor().clone();
        *value = Value::from(replacement);
        value.decor_mut().clone_from(&decor);
    } else {
        table.insert(key, toml_edit::value(replacement));
    }
    Ok(())
}

fn set_inline_string(table: &mut toml_edit::InlineTable, key: &str, replacement: &str) {
    if let Some(value) = table.get_mut(key) {
        let decor = value.decor().clone();
        *value = Value::from(replacement);
        value.decor_mut().clone_from(&decor);
    } else {
        table.insert(key, Value::from(replacement));
    }
}

fn invalid_vault() -> AppError {
    AppError::invalid("The credential vault does not match the current schema 1 format")
}

fn storage_error(context: &'static str, source: io::Error) -> AppError {
    AppError::infrastructure_with_source(context, source)
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_vault_unit.rs"]
mod tests;
