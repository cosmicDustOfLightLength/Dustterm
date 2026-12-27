
use std::{fs, path::Path};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use dustterm_application::{
    connections::{CredentialResolver, ResolvedCredential},
    data_migration::{
        DataMigrationOutcome, DataMigrationReadiness, DataMigrationRepository,
        DataMigrationSubsystem,
    },
};
use dustterm_domain::connections::CredentialRef;
use dustterm_infrastructure::{
    data_migration::FileDataMigrationRepository, storage::StorageCoordinator, vault::VaultStore,
};
use tokio_util::sync::CancellationToken;

const FIXTURE_KEY: &[u8] = include_bytes!("../../../tests/fixtures/vault/vault-key-v1.toml");
const FIXTURE_VAULT: &[u8] = include_bytes!("../../../tests/fixtures/vault/vault-v1.toml");
const FIXTURE_REFERENCE: &str = "credential:kerminal:ssh-host:fixture-host:target:password:v1";
const FIXTURE_SECRET: &str = "fixture-only synthetic password";

fn install_vault(root: &Path, vault: &str) {
    let secrets = root.join("secrets");
    fs::create_dir_all(&secrets).unwrap();
    fs::write(secrets.join("vault.toml"), vault).unwrap();
}

fn fixture_with_empty_aad_and_user_data() -> String {
    let source = std::str::from_utf8(FIXTURE_VAULT)
        .unwrap()
        .replace("\r\n", "\n");
    let aad = BASE64.encode(FIXTURE_REFERENCE.as_bytes());
    let source = source
        .replace("[[entries]]\n", "# user note\n[[entries]]\n")
        .replace(
            &format!("associated_data = \"{aad}\"\n"),
            "associated_data = \"\" # AAD user note\n",
        )
        .replace(
            "updated_at = \"1700000000\"\n",
            "updated_at = \"1700000000\"\ncustom_note = \"user note\"\n",
        );
    assert!(source.contains("associated_data = \"\" # AAD user note"));
    assert!(source.contains("custom_note = \"user note\""));
    source
}

fn large_synthetic_vault() -> (String, String) {
    let source = std::str::from_utf8(FIXTURE_VAULT)
        .unwrap()
        .replace("\r\n", "\n");
    let entry = source
        .split_once("[[entries]]\n")
        .map(|(_, entry)| entry)
        .unwrap();
    let fixture_aad = BASE64.encode(FIXTURE_REFERENCE.as_bytes());
    let fixture_ciphertext = "+Kt3C+Wg6INcKkq36yHRhj8vTdGUtT2bHmlMwVLfkQapkVTJIhvcaJnQsG5mn/A=";
    let encoded_ciphertext = BASE64.encode(vec![0_u8; 4 * 1024 * 1024 + 16]);
    let entries = ["target", "jump-0", "jump-1"]
        .map(|scope| {
            let reference =
                format!("credential:kerminal:ssh-host:fixture-host:{scope}:password:v1");
            format!(
                "[[entries]]\n{}",
                entry
                    .replace(FIXTURE_REFERENCE, &reference)
                    .replace(
                        &format!("associated_data = \"{fixture_aad}\""),
                        "associated_data = \"\"",
                    )
                    .replace(
                        &format!("ciphertext = \"{fixture_ciphertext}\""),
                        &format!("ciphertext = \"{encoded_ciphertext}\""),
                    )
            )
        })
        .join("\n");
    (
        format!("schema_version = 1\n\n{entries}"),
        encoded_ciphertext,
    )
}

#[tokio::test]
async fn missing_aad_migrates_without_key_and_preserves_ciphertext_bytes() {
    let root = tempfile::tempdir().unwrap();
    let source = fixture_with_empty_aad_and_user_data();
    install_vault(root.path(), &source);
    let vault_path = root.path().join("secrets/vault.toml");
    let repository = FileDataMigrationRepository::new(root.path());
    let original_bytes = fs::read(&vault_path).unwrap();

    let dry_run = repository.inspect().unwrap();
    assert_eq!(dry_run.readiness, DataMigrationReadiness::Legacy);
    assert_eq!(
        fs::read(&vault_path).unwrap(),
        original_bytes
    );
    assert!(!root.path().join(".kerminal-format.toml").exists());
    assert!(!root.path().join(".kerminal-migration").exists());

    let report = repository.migrate().unwrap();
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
    assert!(report.changed_file_count >= 1);
    let operation = report
        .backup_relative_path
        .as_deref()
        .unwrap();
    let backup = root
        .path()
        .join(operation)
        .join("before/managed/secrets/vault.toml");
    assert_eq!(
        fs::read(backup).unwrap(),
        original_bytes
    );

    let migrated = fs::read_to_string(&vault_path).unwrap();
    let aad = BASE64.encode(FIXTURE_REFERENCE.as_bytes());
    assert_eq!(
        migrated,
        source.replace(
            "associated_data = \"\" # AAD user note",
            &format!("associated_data = \"{aad}\" # AAD user note"),
        ),
    );
    assert!(migrated.contains("# user note"));
    assert!(migrated.contains("custom_note = \"user note\""));
    assert!(!root.path().join("secrets/vault-key.toml").exists());

    let key_path = root.path().join("secrets/vault-key.toml");
    fs::write(&key_path, FIXTURE_KEY).unwrap();
    assert_eq!(
        fs::read(&key_path).unwrap(),
        FIXTURE_KEY
    );
    let store = VaultStore::open(StorageCoordinator::new(root.path().to_path_buf()));
    let reference = CredentialRef::new(FIXTURE_REFERENCE.to_owned()).unwrap();
    let resolved = store
        .resolve(&reference, &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(
        resolved,
        ResolvedCredential::Password(value) if value.as_str() == FIXTURE_SECRET
    ));

    let before_idempotent_readback = fs::read(&vault_path).unwrap();
    let second = repository.migrate().unwrap();
    assert_eq!(second.outcome, DataMigrationOutcome::AlreadyCurrent);
    assert_eq!(
        fs::read(&vault_path).unwrap(),
        before_idempotent_readback
    );
}

#[test]
fn aggregate_vault_above_sixteen_mib_migrates_without_changing_ciphertext() {
    let root = tempfile::tempdir().unwrap();
    let (source, ciphertext) = large_synthetic_vault();
    let limit = 16 * 1024 * 1024;
    assert!(source.len() > limit);
    install_vault(root.path(), &source);
    let vault_path = root.path().join("secrets/vault.toml");
    let original_bytes = fs::read(&vault_path).unwrap();
    assert!(original_bytes.len() > limit);

    let repository = FileDataMigrationRepository::new(root.path());
    assert_eq!(
        repository
            .inspect()
            .unwrap()
            .readiness,
        DataMigrationReadiness::Legacy
    );
    assert_eq!(
        fs::read(&vault_path).unwrap(),
        original_bytes
    );
    assert!(!root.path().join(".kerminal-migration").exists());

    let report = repository.migrate().unwrap();
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
    let backup = root
        .path()
        .join(
            report
                .backup_relative_path
                .as_deref()
                .unwrap(),
        )
        .join("before/managed/secrets/vault.toml");
    assert_eq!(
        fs::read(backup).unwrap(),
        original_bytes
    );

    let migrated = fs::read_to_string(&vault_path).unwrap();
    assert!(migrated.len() > limit);
    assert_eq!(migrated.matches(&ciphertext).count(), 3);
    let normalized = ["target", "jump-0", "jump-1"]
        .into_iter()
        .fold(migrated, |source, scope| {
            let reference =
                format!("credential:kerminal:ssh-host:fixture-host:{scope}:password:v1");
            let aad = BASE64.encode(reference.as_bytes());
            source.replace(
                &format!("associated_data = \"{aad}\"\n"),
                "associated_data = \"\"\n",
            )
        });
    assert_eq!(normalized, source);
    assert!(!root.path().join("secrets/vault-key.toml").exists());
}

#[test]
fn absent_aad_field_is_added_without_reserializing_other_fields() {
    let root = tempfile::tempdir().unwrap();
    let source = fixture_with_empty_aad_and_user_data();
    let source = source.replace("associated_data = \"\" # AAD user note\n", "");
    install_vault(root.path(), &source);

    FileDataMigrationRepository::new(root.path())
        .migrate()
        .unwrap();
    let migrated =
        fs::read_to_string(root.path().join("secrets/vault.toml")).unwrap();
    let aad = BASE64.encode(FIXTURE_REFERENCE.as_bytes());
    let without_new_aad = migrated.replace(&format!("associated_data = \"{aad}\"\n"), "");
    assert_eq!(without_new_aad, source);
}

#[test]
fn invalid_nonempty_aad_is_quarantined_without_overwrite() {
    let original = std::str::from_utf8(FIXTURE_VAULT).unwrap();
    let expected_aad = BASE64.encode(FIXTURE_REFERENCE.as_bytes());
    let wrong_aad = BASE64.encode(b"credential:kerminal:ssh-host:other-host:target:password:v1");
    for invalid_aad in [wrong_aad, "%%%".to_owned()] {
        let root = tempfile::tempdir().unwrap();
        let source = original.replace(&expected_aad, &invalid_aad);
        assert_ne!(source, original);
        install_vault(root.path(), &source);
        let vault_path = root.path().join("secrets/vault.toml");
        let original_bytes = fs::read(&vault_path).unwrap();
        let repository = FileDataMigrationRepository::new(root.path());

        let inspection = repository.inspect().unwrap();
        assert_eq!(inspection.readiness, DataMigrationReadiness::Legacy);
        assert!(inspection.blockers.is_empty());
        assert!(inspection.issues.iter().any(|issue| {
            issue.subsystem == DataMigrationSubsystem::Vault && issue.code == "corrupt_vault"
        }));
        let report = repository.migrate().unwrap();
        let originals = report
            .recovery_summary
            .as_ref()
            .and_then(|summary| summary.recovery_dir_relative_path.as_deref())
            .map(|dir| root.path().join(dir).join("originals"))
            .unwrap();
        assert_eq!(
            fs::read(originals.join("secrets/vault.toml")).unwrap(),
            original_bytes
        );
        assert!(!vault_path.exists());
        assert!(root.path().join(".kerminal-format.toml").exists());
    }
}

#[test]
fn corrupt_key_is_structurally_quarantined_before_profile_environment_sealing() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join(".kerminal-format.toml"),
        b"data_format = 4\nmigration_contract = 2\n",
    )
    .unwrap();
    let profile = concat!(
        "schema_version = 1\nid = \"legacy-shell\"\nname = \"Legacy Shell\"\n",
        "shell = \"powershell.exe\"\nargs = [\"-NoLogo\"]\ncwd = \"C:/work\"\n",
        "env = { PASSWORD = \"test-secret-value\" }\n",
        "is_default = true\nsort_order = 2\ncreated_at = \"1\"\nupdated_at = \"2\"\n",
    );
    fs::create_dir_all(root.path().join("profiles")).unwrap();
    fs::write(root.path().join("profiles/legacy-shell.toml"), profile).unwrap();
    let corrupt_key = b"schema_version = [broken key";
    fs::create_dir_all(root.path().join("secrets")).unwrap();
    fs::write(root.path().join("secrets/vault-key.toml"), corrupt_key).unwrap();

    let repository = FileDataMigrationRepository::new(root.path());
    let inspection = repository.inspect().expect(" corrupt key preflight");
    assert!(
        !inspection
            .issues
            .iter()
            .any(|issue| issue.code == "configuration_not_migratable")
    );
    let report = repository
        .migrate()
        .expect("corrupt key must not turn profile migration into a global conflict");
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
    let summary = report
        .recovery_summary
        .as_ref()
        .expect("key recovery summary");
    let key_item = summary
        .items
        .iter()
        .find(|item| item.original_relative_path == "secrets/vault-key.toml")
        .expect("corrupt key evidence");
    assert_eq!(
        fs::read(root.path().join(&key_item.backup_relative_path)).unwrap(),
        corrupt_key
    );
    assert!(root.path().join("secrets/vault-key.toml").is_file());
    assert!(root.path().join("secrets/vault.toml").is_file());
    let hosts = fs::read_dir(root.path().join("hosts"))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(hosts.len(), 1);
    let host = fs::read_to_string(hosts[0].path()).unwrap();
    assert!(host.contains("environment_ref"));
    assert_eq!(
        fs::read_to_string(root.path().join("profiles/legacy-shell.toml")).unwrap(),
        profile
    );
}

#[test]
fn future_vault_schema_is_quarantined_without_overwrite() {
    let root = tempfile::tempdir().unwrap();
    let original = std::str::from_utf8(FIXTURE_VAULT).unwrap();
    let source = original.replacen("schema_version = 1", "schema_version = 2", 1);
    install_vault(root.path(), &source);
    let vault_path = root.path().join("secrets/vault.toml");
    let original_bytes = fs::read(&vault_path).unwrap();
    let repository = FileDataMigrationRepository::new(root.path());

    let inspection = repository.inspect().unwrap();
    assert_eq!(inspection.readiness, DataMigrationReadiness::Legacy);
    assert!(inspection.blockers.is_empty());
    assert!(inspection.issues.iter().any(|issue| {
        issue.subsystem == DataMigrationSubsystem::Vault && issue.code == "corrupt_vault"
    }));
    let report = repository.migrate().unwrap();
    let originals = report
        .recovery_summary
        .as_ref()
        .and_then(|summary| summary.recovery_dir_relative_path.as_deref())
        .map(|dir| root.path().join(dir).join("originals"))
        .unwrap();
    assert_eq!(
        fs::read(originals.join("secrets/vault.toml")).unwrap(),
        original_bytes
    );
    assert!(!vault_path.exists());
    assert!(root.path().join(".kerminal-format.toml").exists());
}
