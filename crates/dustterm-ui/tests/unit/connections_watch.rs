
use super::host_configuration_changed;

#[test]
fn host_documents_and_full_rescan_refresh_the_catalog() {
    assert!(host_configuration_changed(
        &["hosts/groups.toml".to_owned()],
        false
    ));
    assert!(host_configuration_changed(
        &["hosts/workstation.toml".to_owned()],
        false
    ));
    assert!(host_configuration_changed(&[], true));
}

#[test]
fn unrelated_documents_are_ignored_and_windows_paths_are_normalized() {
    assert!(!host_configuration_changed(
        &[
            "settings.toml".to_owned(),
            "profiles/default.toml".to_owned(),
        ],
        false
    ));
    assert!(host_configuration_changed(
        &[r"hosts\workstation.toml".to_owned()],
        false
    ));
}
