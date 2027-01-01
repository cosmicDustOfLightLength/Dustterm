use std::collections::BTreeMap;

use dustterm_application::data_migration::{DataMigrationReadiness, DataMigrationRepository as _};

use super::*;
use crate::data_migration::{FileDataMigrationRepository, recovery::execute_quarantine};

const NAMES: [(&str, &str); 3] = [
    (OLD_MIGRATION, journal::MIGRATION_DIRECTORY),
    (OLD_RECOVERY, recovery::RECOVERY_DIRECTORY),
    (OLD_MARKER, marker::MARKER_FILE_NAME),
];

/// A folder after a migration and after one file was set aside.
fn used_folder() -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    fs::write(folder.path().join("settings.toml"), "").unwrap();
    fs::create_dir(folder.path().join("snippets")).unwrap();
    fs::write(folder.path().join("snippets/bad.toml"), "broken").unwrap();
    let repository = FileDataMigrationRepository::new(folder.path());
    repository.migrate().unwrap();
    if !folder.path().join(recovery::RECOVERY_DIRECTORY).exists() {
        execute_quarantine(
            folder.path(),
            &[recovery::QuarantineItemPlan {
                subsystem: dustterm_application::data_migration::DataMigrationSubsystem::Configuration,
                relative_path: "snippets/bad.toml".into(),
                reason_code: "test".into(),
                impact: dustterm_application::data_migration::RecoveryImpact::Notice,
                detail: None,
                remove_after_backup: true,
            }],
        )
        .unwrap();
    }
    folder
}

fn contents(folder: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    fn add(root: &Path, folder: &Path, found: &mut BTreeMap<String, Option<Vec<u8>>>) {
        for path in children(folder).unwrap() {
            let name = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if name.ends_with(".lock") {
                continue;
            }
            if path.is_dir() {
                found.insert(name, None);
                add(root, &path, found);
            } else {
                found.insert(name, Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut found = BTreeMap::new();
    add(folder, folder, &mut found);
    found
}

/// The same folder as an older version would have left it.
fn give_old_names(folder: &Path) {
    for path in children(folder).unwrap() {
        if path.is_dir() {
            give_old_names(&path);
        } else if path.extension().is_some_and(|extension| extension == "json") {
            let mut text = fs::read_to_string(&path).unwrap();
            for (old, new) in NAMES {
                text = text.replace(new, old);
            }
            fs::write(&path, text).unwrap();
        }
        let name = path.file_name().unwrap().to_str().unwrap();
        if let Some((old, _)) = NAMES.iter().find(|(_, new)| *new == name) {
            fs::rename(&path, path.with_file_name(old)).unwrap();
        }
    }
}

fn is_current(folder: &Path) -> bool {
    let inspection = FileDataMigrationRepository::new(folder).inspect().unwrap();
    inspection.readiness == DataMigrationReadiness::Current && !inspection.recovery_pending
}

#[test]
fn an_old_folder_becomes_the_same_as_a_new_one() {
    let folder = used_folder();
    let expected = contents(folder.path());
    assert!(expected.keys().any(|name| name.ends_with("committed.json") || name.ends_with("active.json")));
    assert!(expected.keys().any(|name| name.ends_with("manifest.json")));
    assert!(is_current(folder.path()));

    give_old_names(folder.path());
    assert!(!is_current(folder.path()));
    adopt_present_names(folder.path()).unwrap();
    assert_eq!(contents(folder.path()), expected);
    assert!(is_current(folder.path()));

    adopt_present_names(folder.path()).unwrap();
    assert_eq!(contents(folder.path()), expected);
}

#[test]
fn an_interrupted_start_continues() {
    let folder = used_folder();
    let expected = contents(folder.path());
    give_old_names(folder.path());
    let old = folder.path().join(OLD_MIGRATION);
    fs::write(old.join("active.json.renaming"), "half").unwrap();
    rewrite_migration_records(folder.path(), &old).unwrap();
    move_entry(&old, &folder.path().join(journal::MIGRATION_DIRECTORY)).unwrap();

    adopt_present_names(folder.path()).unwrap();
    assert_eq!(contents(folder.path()), expected);
}

#[test]
fn nothing_is_lost_after_an_older_version_used_the_folder_again() {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path();
    for (name, text) in [
        (".dustterm-recovery/new/manifest.json", "new"),
        (".dustterm-recovery/both.json", "kept"),
        (".kerminal-recovery/old/manifest.json", "old"),
        (".kerminal-recovery/both.json", "other"),
        (".dustterm-format.toml", "present"),
        (".kerminal-format.toml", "old"),
    ] {
        fs::create_dir_all(root.join(name).parent().unwrap()).unwrap();
        fs::write(root.join(name), text).unwrap();
    }
    adopt_present_names(root).unwrap();
    let read = |name: &str| fs::read_to_string(root.join(name)).unwrap();
    assert_eq!(read(".dustterm-recovery/new/manifest.json"), "new");
    assert_eq!(read(".dustterm-recovery/old/manifest.json"), "old");
    assert_eq!(read(".dustterm-recovery/both.json"), "kept");
    assert_eq!(read(".kerminal-recovery/both.json"), "other");
    assert_eq!(read(".dustterm-format.toml"), "present");
    assert!(!root.join(OLD_MARKER).exists());
}

#[test]
fn the_record_of_an_older_version_follows_the_present_one() {
    let folder = used_folder();
    let root = folder.path();
    // The same folder as the older version leaves it: a migration of its own under the old names.
    let other = used_folder();
    give_old_names(other.path());
    for name in [OLD_MIGRATION, OLD_MARKER] {
        fs::rename(other.path().join(name), root.join(name)).unwrap();
    }
    adopt_present_names(root).unwrap();
    assert!(!root.join(OLD_MIGRATION).exists());
    assert!(!root.join(OLD_MARKER).exists());
    assert!(is_current(root));
    let migrations = children(&root.join(journal::MIGRATION_DIRECTORY)).unwrap();
    assert_eq!(migrations.iter().filter(|path| path.is_dir()).count(), 2);
}
