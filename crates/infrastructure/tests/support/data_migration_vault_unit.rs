
use super::*;

use std::{fs, path::Path};

const HOST_ID: &str =
    "credential:kerminal:ssh-host:11111111-1111-4111-8111-111111111111:target:password:v1";
const SERVICE_ID: &str = "service:kerminal:mcp-token:v1";

fn plan_vault_migration(root: &Path) -> dustterm_application::AppResult<Vec<super::FileEdit>> {
    let outcome = super::plan_vault_migration_outcome(root)?;
    if !outcome.quarantine.is_empty() {
        return Err(super::invalid_vault());
    }
    Ok(outcome.edits)
}

fn write_vault(root: &Path, service_id: &str) -> std::path::PathBuf {
    let secrets = root.join("secrets");
    fs::create_dir_all(&secrets).unwrap();
    let source = format!(
        "schema_version = 1\n\n[[entries]]\nid = \"{HOST_ID}\"\nkind = \"ssh-password\"\nalgorithm = \"xchacha20poly1305\"\nkey_id = \"fixture-key\"\nnonce = \"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"\nciphertext = \"AAAAAAAAAAAAAAAAAAAAAA==\"\ncreated_at = \"2026-01-01T00:00:00Z\"\nupdated_at = \"2026-01-01T00:00:00Z\"\n\n[[entries]]\nid = \"{service_id}\"\nkind = \"mcp-token\"\nalgorithm = \"xchacha20poly1305\"\nkey_id = \"fixture-key\"\nnonce = \"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\"\nciphertext = \"AAAAAAAAAAAAAAAAAAAAAA==\"\ncreated_at = \"2026-01-01T00:00:00Z\"\nupdated_at = \"2026-01-01T00:00:00Z\"\n"
    );
    let path = secrets.join("vault.toml");
    fs::write(&path, source).unwrap();
    path
}

#[test]
fn service_reference_receives_aad_without_rewriting_identity() {
    let temporary = tempfile::tempdir().expect("isolated vault root");
    let path = write_vault(temporary.path(), SERVICE_ID);
    let before = fs::read(&path).unwrap();

    let edits = plan_vault_migration(temporary.path()).unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0].relative_path,
        std::path::Path::new(VAULT_RELATIVE_PATH)
    );
    assert_eq!(edits[0].before.as_deref(), Some(before.as_slice()));

    let after = std::str::from_utf8(&edits[0].after).unwrap();
    let document: toml::Value = toml::from_str(after).unwrap();
    let entries = document["entries"].as_array().unwrap();
    let expected_host = BASE64.encode(HOST_ID.as_bytes());
    let expected_service = BASE64.encode(SERVICE_ID.as_bytes());
    assert_eq!(entries[0]["id"].as_str(), Some(HOST_ID));
    assert_eq!(
        entries[0]["associated_data"].as_str(),
        Some(expected_host.as_str())
    );
    assert_eq!(entries[1]["id"].as_str(), Some(SERVICE_ID));
    assert_eq!(
        entries[1]["associated_data"].as_str(),
        Some(expected_service.as_str())
    );
}

#[test]
fn non_application_service_reference_still_blocks_migration() {
    let temporary = tempfile::tempdir().expect("isolated vault root");
    write_vault(temporary.path(), "service:other:mcp-token:v1");

    let error = plan_vault_migration(temporary.path()).unwrap_err();
    assert_eq!(error.public_code().as_str(), "invalid");
}
