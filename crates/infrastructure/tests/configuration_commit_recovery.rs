
#![cfg(windows)]

use std::{fs, os::windows::fs::OpenOptionsExt};

use dustterm_application::{
    PublicErrorCode,
    preferences::{AppColorScheme, SettingsRepository, SettingsSnapshot},
};
use dustterm_infrastructure::configuration::ConfigurationStore;

#[tokio::test]
async fn unknown_settings_replace_preserves_stage_and_previous_document() {
    let root = tempfile::tempdir().unwrap();
    let store = ConfigurationStore::initialize(root.path()).unwrap();
    let original = store
        .save_settings(SettingsSnapshot::default(), None)
        .await
        .unwrap();
    let path = root.path().join("settings.toml");
    let original_bytes = fs::read(&path).unwrap();
    let blocker = fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(&path)
        .unwrap();
    let mut pending = original.settings.clone();
    pending.app_color_scheme = AppColorScheme::VsCode;
    let error = store
        .save_settings(pending, original.revision)
        .await
        .unwrap_err();
    drop(blocker);

    assert_eq!(error.public_code(), PublicErrorCode::OutcomeUnknown);
    assert_eq!(fs::read(&path).unwrap(), original_bytes);
    let stages = fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("settings.toml.") && name.ends_with(".tmp"))
        })
        .collect::<Vec<_>>();
    assert_eq!(stages.len(), 1);
    let staged = fs::read_to_string(&stages[0]).unwrap();
    assert!(staged.contains("colorScheme = \"vscode\""));
    assert_eq!(
        store.load_settings().await.unwrap().settings,
        original.settings
    );
}
