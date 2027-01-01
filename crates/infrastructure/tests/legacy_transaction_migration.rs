
use std::{fs, path::Path};

use dustterm_application::data_migration::{DataMigrationReadiness, DataMigrationRepository};
use dustterm_infrastructure::data_migration::FileDataMigrationRepository;

const CHANGE_ID: &str = "profiles-legacy-fixture";

fn terminal_archive(root: &Path, rolled_back: bool) -> (String, String) {
    let status = if rolled_back { "repaired" } else { "applied" };
    let phase = if rolled_back {
        "rolled_back"
    } else {
        "committed"
    };
    let file = if rolled_back {
        "rolled-back.toml"
    } else {
        "committed.toml"
    };
    let manifest = format!(
        "schema_version = 1\n[[change_sets]]\nid = \"{CHANGE_ID}\"\nstatus = \"{status}\"\nstarted_at = \"123\"\ncompleted_at = \"124\"\ntouched_files = [\"settings.toml\"]\n"
    );
    let journal = format!(
        "schema_version = 1\nid = \"{CHANGE_ID}\"\nstarted_at = \"123\"\nphase = \"{phase}\"\n[[entries]]\nrelative_path = \"settings.toml\"\noriginal_exists = false\naction = \"write\"\nstaged_path = \".storage-transactions/{CHANGE_ID}/staged/settings.toml\"\nintended_sha256 = \"sha256:{}\"\n",
        "a".repeat(64)
    );
    let directory = root.join(".storage-transactions").join(CHANGE_ID);
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join(file), &journal).unwrap();
    fs::write(root.join("storage-manifest.toml"), &manifest).unwrap();
    fs::write(root.join("settings.toml"), "schema_version = 1\n").unwrap();
    (manifest, journal)
}

#[test]
fn completed_legacy_archives_migrate_without_replaying_or_deleting_them() {
    for rolled_back in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let (manifest, journal) = terminal_archive(root.path(), rolled_back);
        let staged = root
            .path()
            .join(".storage-transactions")
            .join(CHANGE_ID)
            .join("staged/profiles");
        fs::create_dir_all(&staged).unwrap();
        let repository = FileDataMigrationRepository::new(root.path());
        let inspection = repository.inspect().unwrap();
        assert_eq!(inspection.readiness, DataMigrationReadiness::Legacy);
        assert!(inspection.blockers.is_empty());
        assert!(!root.path().join(".storage.lock").exists());
        assert!(!root.path().join(".dustterm-migration").exists());
        repository.migrate().unwrap();
        assert_eq!(
            fs::read_to_string(root.path().join("storage-manifest.toml")).unwrap(),
            manifest
        );
        let file = if rolled_back {
            "rolled-back.toml"
        } else {
            "committed.toml"
        };
        assert_eq!(
            fs::read_to_string(
                root.path()
                    .join(".storage-transactions")
                    .join(CHANGE_ID)
                    .join(file)
            )
            .unwrap(),
            journal
        );
        assert_eq!(
            fs::read_to_string(root.path().join("settings.toml")).unwrap(),
            "schema_version = 1\n"
        );
        assert_eq!(
            repository.inspect().unwrap().readiness,
            DataMigrationReadiness::Current
        );
        assert_eq!(repository.migrate().unwrap().changed_file_count, 0);
        assert!(staged.is_dir());
    }
}

#[test]
fn pending_or_unknown_material_beside_terminal_receipt_is_quarantined_and_migrates() {
    for name in ["pending.toml", "unknown.txt", "staged"] {
        let root = tempfile::tempdir().unwrap();
        let (manifest, journal) = terminal_archive(root.path(), false);
        let extra = root
            .path()
            .join(".storage-transactions")
            .join(CHANGE_ID)
            .join(name);
        if name == "staged" {
            fs::create_dir(&extra).unwrap();
            fs::write(extra.join("pending-data"), "preserve recovery evidence").unwrap();
        } else {
            fs::write(&extra, "preserve recovery evidence").unwrap();
        }
        let repository = FileDataMigrationRepository::new(root.path());
        let inspection = repository.inspect().unwrap();
        assert_eq!(inspection.readiness, DataMigrationReadiness::Legacy);
        assert!(inspection.blockers.is_empty(), "{name}");
        assert!(!inspection.requires_recovery(), "{name}");
        assert!(!inspection.issues.is_empty(), "{name}");

        let report = repository
            .migrate()
            .unwrap_or_else(|error| panic!("Test text {name}: {error}"));
        let summary = report
            .recovery_summary
            .as_ref()
            .unwrap_or_else(|| panic!("Test text {name}"));
        let relative = if name == "staged" {
            format!(".storage-transactions/{CHANGE_ID}/staged")
        } else {
            format!(".storage-transactions/{CHANGE_ID}/{name}")
        };
        let item = summary
            .items
            .iter()
            .find(|item| item.original_relative_path == relative)
            .unwrap_or_else(|| panic!("Test text {relative}: {:?}", summary.items));
        let backup = root.path().join(&item.backup_relative_path);
        if name == "staged" {
            assert_eq!(
                fs::read(backup.join("pending-data")).unwrap(),
                b"preserve recovery evidence"
            );
        } else {
            assert_eq!(fs::read(backup).unwrap(), b"preserve recovery evidence");
        }
        assert!(!extra.exists(), "{name}");
        assert_eq!(
            fs::read_to_string(root.path().join("storage-manifest.toml")).unwrap(),
            manifest,
            "{name}"
        );
        assert_eq!(
            fs::read_to_string(
                root.path()
                    .join(".storage-transactions")
                    .join(CHANGE_ID)
                    .join("committed.toml")
            )
            .unwrap(),
            journal,
            "{name}"
        );
        assert_eq!(
            repository.inspect().unwrap().readiness,
            DataMigrationReadiness::Current,
            "{name}"
        );
    }
}

#[test]
fn unverified_terminal_receipts_are_quarantined_and_migration_completes() {
    for defect in [
        "phase",
        "id",
        "schema",
        "manifest",
        "paths",
        "missing_manifest",
        "corrupt",
    ] {
        let root = tempfile::tempdir().unwrap();
        let (mut manifest, mut journal) = terminal_archive(root.path(), false);
        match defect {
            "phase" => journal = journal.replace("phase = \"committed\"", "phase = \"applying\""),
            "id" => {
                journal = journal.replace(&format!("id = \"{CHANGE_ID}\""), "id = \"another-id\"")
            }
            "schema" => journal = journal.replace("schema_version = 1", "schema_version = 99"),
            "manifest" => {
                manifest = manifest.replace("status = \"applied\"", "status = \"repaired\"")
            }
            "paths" => {
                manifest = manifest.replace(
                    "touched_files = [\"settings.toml\"]",
                    "touched_files = [\"hosts/another.toml\"]",
                )
            }
            "corrupt" => journal = "invalid [toml".to_owned(),
            "missing_manifest" => {}
            _ => unreachable!(),
        }
        let manifest_path = root.path().join("storage-manifest.toml");
        fs::write(&manifest_path, &manifest).unwrap();
        if defect == "missing_manifest" {
            fs::remove_file(&manifest_path).unwrap();
        }
        let receipt = root
            .path()
            .join(".storage-transactions")
            .join(CHANGE_ID)
            .join("committed.toml");
        fs::write(&receipt, &journal).unwrap();
        let repository = FileDataMigrationRepository::new(root.path());
        let inspection = repository.inspect().unwrap();
        assert!(inspection.blockers.is_empty(), "{defect}");
        assert!(!inspection.requires_recovery(), "{defect}");
        assert!(!inspection.issues.is_empty(), "{defect}");

        let report = repository
            .migrate()
            .unwrap_or_else(|error| panic!("Test text {defect}: {error}"));
        let summary = report
            .recovery_summary
            .as_ref()
            .unwrap_or_else(|| panic!("Test text {defect}"));
        let relative = format!(".storage-transactions/{CHANGE_ID}");
        let item = summary
            .items
            .iter()
            .find(|item| item.original_relative_path == relative)
            .unwrap_or_else(|| panic!("Test text {relative}: {:?}", summary.items));
        let backup = root
            .path()
            .join(&item.backup_relative_path)
            .join("committed.toml");
        assert_eq!(fs::read(backup).unwrap(), journal.as_bytes(), "{defect}");
        assert!(!receipt.exists(), "{defect}");
        if defect == "missing_manifest" {
            assert!(!manifest_path.exists(), "{defect}");
        } else {
            assert_eq!(
                fs::read_to_string(manifest_path).unwrap(),
                manifest,
                "{defect}"
            );
        }
        assert_eq!(
            repository.inspect().unwrap().readiness,
            DataMigrationReadiness::Current,
            "{defect}"
        );
    }
}
