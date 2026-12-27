
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use dustterm_domain::{connections::RemoteShellDialect, sessions::LocalSessionTarget};

use super::*;

fn fake_appdir() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(directory.path().join("usr/bin")).unwrap();
    std::fs::write(directory.path().join("AppRun"), b"stub").unwrap();
    directory
}

#[test]
fn appimage_appdir_detection_requires_apprun_marker() {
    use super::appimage_env::appdir_from_executable;

    let directory = tempfile::tempdir().unwrap();
    let binary = directory.path().join("usr/bin/dustterm");
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    assert_eq!(appdir_from_executable(&binary), None);

    std::fs::write(directory.path().join("AppRun"), b"stub").unwrap();
    assert_eq!(
        appdir_from_executable(&binary),
        Some(directory.path().to_path_buf())
    );

    assert_eq!(appdir_from_executable(Path::new("/usr/bin/dustterm")), None);
    assert_eq!(
        appdir_from_executable(&directory.path().join("usr/lib/dustterm")),
        None
    );
}

fn apprun_path(path: PathBuf) -> PathBuf {
    let mut value = path.into_os_string();
    value.push(std::path::MAIN_SEPARATOR.to_string());
    PathBuf::from(value)
}

#[test]
fn appimage_restore_recovers_host_paths_before_profile_environment() {
    let directory = fake_appdir();
    let appdir = directory.path();
    let host_path = std::env::join_paths([Path::new("/opt/host/bin"), Path::new("/usr/bin")])
        .unwrap();
    let injected_path = std::env::join_paths([
        apprun_path(appdir.join("usr/bin")),
        apprun_path(appdir.join("usr/sbin")),
        PathBuf::from("/opt/host/bin"),
        PathBuf::from("/usr/bin"),
    ])
    .unwrap();
    let host_ld_library_path =
        std::env::join_paths([Path::new("/opt/host/lib")]).unwrap();
    let injected_ld_library_path = std::env::join_paths([
        apprun_path(appdir.join("usr/lib")),
        PathBuf::from("/opt/host/lib"),
    ])
    .unwrap();
    let injected_python_path = std::env::join_paths([
        apprun_path(appdir.join("usr/share/pyshared")),
        PathBuf::from(""),
    ])
    .unwrap();
    let host_perl_lib = std::env::join_paths([Path::new("/opt/host/perl")]).unwrap();
    let injected_perl_lib = std::env::join_paths([
        apprun_path(appdir.join("usr/share/perl5")),
        PathBuf::from("/opt/host/perl"),
    ])
    .unwrap();

    let mut command = portable_pty::CommandBuilder::new("selected-shell");
    command.env("PATH", &injected_path);
    command.env("LD_LIBRARY_PATH", &injected_ld_library_path);
    command.env("PYTHONPATH", &injected_python_path);
    command.env("PYTHONHOME", apprun_path(appdir.join("usr")));
    command.env("PERLLIB", &injected_perl_lib);

    let mut profile_env = BTreeMap::new();
    profile_env.insert(
        OsString::from("PYTHONHOME"),
        OsString::from("/profile/python"),
    );
    let session_target = target(profile_env);
    super::apply_environment(
        &mut command,
        &session_target,
        &BTreeMap::new(),
        Some(appdir),
    );

    assert_eq!(command.get_env("PATH"), Some(host_path.as_os_str()));
    assert_eq!(
        command.get_env("LD_LIBRARY_PATH"),
        Some(host_ld_library_path.as_os_str())
    );
    assert_eq!(command.get_env("PERLLIB"), Some(host_perl_lib.as_os_str()));
    assert_eq!(command.get_env("PYTHONPATH"), None);
    assert_eq!(
        command.get_env("PYTHONHOME"),
        Some(OsStr::new("/profile/python"))
    );
}

#[test]
fn appimage_restore_leaves_unrelated_and_non_appimage_environment_untouched() {
    let directory = fake_appdir();
    let appdir = directory.path();
    let sibling = appdir.with_file_name(format!(
        "{}-sibling",
        appdir.file_name().unwrap().to_string_lossy()
    ));
    let sibling_path =
        std::env::join_paths([sibling.clone(), PathBuf::from("/usr/bin")]).unwrap();

    let mut command = portable_pty::CommandBuilder::new("selected-shell");
    command.env("PATH", &sibling_path);
    command.env("PYTHONHOME", "/opt/host/python");
    super::appimage_env::restore_host_environment(&mut command, appdir);
    assert_eq!(command.get_env("PATH"), Some(sibling_path.as_os_str()));
    assert_eq!(
        command.get_env("PYTHONHOME"),
        Some(OsStr::new("/opt/host/python"))
    );

    let mut untouched = portable_pty::CommandBuilder::new("selected-shell");
    untouched.env("PATH", appdir.join("usr/bin"));
    super::apply_environment(
        &mut untouched,
        &target(BTreeMap::new()),
        &BTreeMap::new(),
        None,
    );
    assert_eq!(
        untouched.get_env("PATH"),
        Some(appdir.join("usr/bin").as_os_str())
    );
}

fn target(environment: BTreeMap<OsString, OsString>) -> LocalSessionTarget {
    LocalSessionTarget {
        program: OsString::from("selected-shell"),
        args: Vec::new(),
        working_directory: None,
        environment,
    }
}

#[test]
fn pty_defaults_term_to_supported_xterm_profile() {
    let builder = command_builder(
        &target(BTreeMap::new()),
        &[],
        &BTreeMap::new(),
        RemoteShellDialect::Unknown,
    );

    assert_eq!(builder.get_env("TERM"), Some(OsStr::new("xterm-256color")));
}

#[test]
fn explicit_term_environment_overrides_default_and_startup_wins() {
    let mut profile_env = BTreeMap::new();
    profile_env.insert(OsString::from("TERM"), OsString::from("profile-term"));
    let mut startup_env = BTreeMap::new();
    startup_env.insert(OsString::from("TERM"), OsString::from("startup-term"));

    let profile_only = command_builder(
        &target(profile_env.clone()),
        &[],
        &BTreeMap::new(),
        RemoteShellDialect::Unknown,
    );
    let merged = command_builder(
        &target(profile_env),
        &[],
        &startup_env,
        RemoteShellDialect::Unknown,
    );

    assert_eq!(
        profile_only.get_env("TERM"),
        Some(OsStr::new("profile-term"))
    );
    assert_eq!(merged.get_env("TERM"), Some(OsStr::new("startup-term")));
}

#[cfg(unix)]
#[test]
fn unix_shell_environment_matches_program_unless_profile_overrides_it() {
    let mut shell_target = target(BTreeMap::new());
    shell_target.program = OsString::from("/opt/dustterm-shell");
    let inferred = command_builder(
        &shell_target,
        &[],
        &BTreeMap::new(),
        RemoteShellDialect::Posix,
    );

    let mut explicit_env = BTreeMap::new();
    explicit_env.insert(
        OsString::from("SHELL"),
        OsString::from("/custom/user-shell"),
    );
    let explicit = command_builder(
        &target(explicit_env),
        &[],
        &BTreeMap::new(),
        RemoteShellDialect::Posix,
    );

    assert_eq!(
        inferred.get_env("SHELL"),
        Some(shell_target.program.as_os_str())
    );
    assert_eq!(
        explicit.get_env("SHELL"),
        Some(OsStr::new("/custom/user-shell"))
    );
}

#[test]
fn environment_key_matching_follows_platform_rules() {
    #[cfg(unix)]
    assert!(!environment_key_matches(OsStr::new("term"), "TERM"));
    #[cfg(windows)]
    assert!(environment_key_matches(OsStr::new("term"), "TERM"));
}

#[cfg(windows)]
#[test]
fn windows_launcher_search_environment_is_explicit_and_overridable() {
    let mut command = portable_pty::CommandBuilder::new("selected-shell");
    super::windows_launcher::set_command_search_environment(
        &mut command,
        Some(OsString::from(r"C:\selected\first;C:\selected\second")),
        Some(OsString::from(".CMD;.EXE")),
    );

    assert_eq!(
        command.get_env("PATH"),
        Some(OsStr::new(r"C:\selected\first;C:\selected\second"))
    );
    assert_eq!(command.get_env("PATHEXT"), Some(OsStr::new(".CMD;.EXE")));

    command.env("PATH", r"C:\target\override");
    command.env("PATHEXT", ".EXE;.CMD");
    assert_eq!(
        command.get_env("PATH"),
        Some(OsStr::new(r"C:\target\override"))
    );
    assert_eq!(command.get_env("PATHEXT"), Some(OsStr::new(".EXE;.CMD")));

    let mut absent = portable_pty::CommandBuilder::new("selected-shell");
    super::windows_launcher::set_command_search_environment(&mut absent, None, None);
    assert_eq!(absent.get_env("PATH"), None);
    assert_eq!(absent.get_env("PATHEXT"), None);
}

#[derive(Debug)]
struct OuterIo(std::io::Error);

impl std::fmt::Display for OuterIo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("outer io")
    }
}

impl std::error::Error for OuterIo {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

#[test]
fn spawn_probe_extracts_nested_io_and_classifies_fixed_stage() {
    let outer = std::io::Error::other(OuterIo(std::io::Error::from_raw_os_error(5)));
    let error = anyhow::Error::new(outer).context("CreateProcessW failed");
    assert!(
        error.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.raw_os_error() == Some(5))
        }),
        "standard Error::source chain must include the inner io"
    );
    let (stage, raw_os_error) = classify_spawn_error(&error);
    assert_eq!(stage, SpawnProbeStage::CreateProcess);
    assert_eq!(raw_os_error, Some(5));
    let line = format_spawn_probe_line(stage, raw_os_error);
    assert_eq!(
        line,
        "DUSTTERM_ACCEPTANCE_PTY_PROBE stage=create_process raw_os_error=5"
    );
}

#[test]
fn spawn_probe_matches_real_vendor_contexts_and_never_leaks_text() {
    for (text, expected) in [
        (
            r"UpdateProcThreadAttribute for Job List failed: Access is denied. (os error 5) C:\secret\cmd.exe --token abc",
            SpawnProbeStage::Attribute,
        ),
        ("AssignProcessToJobObject failed", SpawnProbeStage::Job),
        ("CreateProcessW failed", SpawnProbeStage::CreateProcess),
        (
            r"unclassified vendor failure C:\secret\cmd.exe --token abc",
            SpawnProbeStage::Unknown,
        ),
    ] {
        let error = anyhow::anyhow!(text);
        let (stage, raw_os_error) = classify_spawn_error(&error);
        assert_eq!(stage, expected);
        assert_eq!(raw_os_error, None);
        let line = format_spawn_probe_line(stage, raw_os_error);
        assert!(line.contains("raw_os_error=unknown"));
        assert!(
            !line.contains("secret") && !line.contains("token") && !line.contains("cmd.exe"),
            "probe line must not leak source text: {line}"
        );
    }
}
