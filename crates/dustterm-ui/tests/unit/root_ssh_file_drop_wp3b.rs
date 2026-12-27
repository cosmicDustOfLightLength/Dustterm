
use super::{SshDropChoice, drop_choice, quote_dropped_paths};

#[test]
fn drop_route_requires_directory_and_services_only_for_upload() {
    assert_eq!(drop_choice(false, false, false), SshDropChoice::Insert);
    assert_eq!(drop_choice(true, false, true), SshDropChoice::Unavailable);
    assert_eq!(drop_choice(true, true, false), SshDropChoice::Unavailable);
    assert_eq!(drop_choice(true, true, true), SshDropChoice::Upload);
}

#[test]
fn dropped_paths_use_remote_shell_quoting_and_reject_unsafe_input() {
    use gpui_kit::ExternalPaths;
    use dustterm_domain::connections::RemoteShellDialect;
    let mut paths = ExternalPaths(Default::default());
    paths.0.push("folder/a'b.txt".into());
    assert_eq!(
        quote_dropped_paths(&paths, RemoteShellDialect::Posix).unwrap(),
        "'folder/a'\\''b.txt'"
    );
    assert!(quote_dropped_paths(&paths, RemoteShellDialect::Unknown).is_err());
    paths.0.push("bad\nname".into());
    assert!(quote_dropped_paths(&paths, RemoteShellDialect::Posix).is_err());
}
