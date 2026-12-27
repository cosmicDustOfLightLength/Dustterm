
use std::{
    fs,
    path::{Path, PathBuf},
};

use dustterm_application::preferences::ConfigurationValidationScope;
use dustterm_domain::preferences::ConfigurationMode;
use dustterm_infrastructure::configuration::ConfigurationStore;

struct TemporaryConfigRoot(PathBuf);

impl TemporaryConfigRoot {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "dustterm-config-bootstrap-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TemporaryConfigRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn fresh_initialization_does_not_manage_gitignore_and_passes_offline_validation() {
    let temp = TemporaryConfigRoot::new();
    ConfigurationStore::initialize(temp.path()).unwrap();

    assert!(
        !temp.path().join(".gitignore").exists(),
    );
    assert!(!temp.path().join("secrets/vault-key.toml").exists());
    assert!(!temp.path().join("secrets/vault.toml").exists());

    let report = ConfigurationStore::validate_root(temp.path(), ConfigurationValidationScope::All)
        .unwrap();
    assert!(
        report.valid,
    );
    assert_eq!(report.error_count, 0);
}

#[test]
fn corrupt_settings_enters_readonly_recovery_without_overwriting_source() {
    let temp = TemporaryConfigRoot::new();
    let corrupt = "themeMode = [broken";
    fs::write(temp.path().join("settings.toml"), corrupt).unwrap();

    let store = ConfigurationStore::initialize(temp.path()).unwrap();
    assert_eq!(
        store.recovery_state().mode,
        ConfigurationMode::ReadOnlyRecovery
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("settings.toml")).unwrap(),
        corrupt
    );
}
