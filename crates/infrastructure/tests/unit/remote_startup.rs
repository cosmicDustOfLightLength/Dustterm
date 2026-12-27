
use dustterm_application::connections::RemoteShellKind;
use dustterm_domain::connections::RemoteShellDialect;

use super::{
    POSIX_CLEANUP_FUNCTION, posix_exec_wrapper_body, posix_quote, powershell_quote,
    remote_interactive_startup, zsh_startup_scripts,
};

#[test]
fn unknown_shell_falls_back_only_without_cwd() {
    for kind in [RemoteShellKind::Unknown, RemoteShellKind::Other] {
        assert!(
            remote_interactive_startup(kind, RemoteShellDialect::Unknown, None)
                .expect("unknown shell without cwd is valid")
                .is_none()
        );
        assert!(
            remote_interactive_startup(kind, RemoteShellDialect::Unknown, Some("/srv/work"),)
                .is_err()
        );
    }
}

#[test]
fn bash_exec_startup_keeps_login_profiles_and_quotes_cwd() {
    let startup = remote_interactive_startup(
        RemoteShellKind::Bash,
        RemoteShellDialect::Unknown,
        Some("/srv/user's work"),
    )
    .expect("Bash startup is valid")
    .expect("Bash kind has a managed startup");
    assert!(startup.shell_integration_enabled);
    let command = startup.exec_command;
    assert!(command.starts_with("/bin/sh -c "));
    assert!(command.contains("mktemp -d"));
    assert!(posix_exec_wrapper_body("").contains("trap '__dustterm_cleanup' 0"));
    assert!(POSIX_CLEANUP_FUNCTION.contains("if ! rm -rf -- \"$__dustterm_dir\"; then"));
    assert!(POSIX_CLEANUP_FUNCTION.contains("__dustterm_status=125"));
    assert!(POSIX_CLEANUP_FUNCTION.contains("exit \"$__dustterm_status\""));
    assert!(command.contains("ENV=\"$__dustterm_dir/bash-env\" bash --posix --login -i"));
    assert!(command.contains("set +o posix"));
    assert!(command.contains("/etc/profile"));
    assert!(command.contains("$HOME/.bash_profile"));
    assert!(command.contains("/srv/user"));
    assert!(command.contains("s work"));
    assert_eq!(
        posix_quote("cd -- '/srv/final' || exit 125"),
        "'cd -- '\\''/srv/final'\\'' || exit 125'"
    );
    assert!(command.contains("exit 125"));
    assert!(command.contains("__dustterm_finish_prompt"));
    assert!(!command.contains("printf '%b'"));
}

#[test]
fn zsh_exec_startup_chains_user_zlogin_before_hook_and_cwd() {
    let startup = remote_interactive_startup(
        RemoteShellKind::Zsh,
        RemoteShellDialect::Posix,
        Some("/srv/final"),
    )
    .expect("Zsh startup is valid")
    .expect("Zsh kind has a managed startup");
    let command = startup.exec_command;
    let (zshenv, zprofile, zshrc, zlogin) = zsh_startup_scripts(Some("/srv/final"));

    assert!(command.contains("ZDOTDIR=\"$__dustterm_dir\" zsh -l -i"));
    assert!(
        zshenv.find("ZDOTDIR=$__dustterm_user_zdotdir").unwrap()
            < zshenv.find("source \"$ZDOTDIR/.zshenv\"").unwrap()
    );
    assert!(
        zprofile
            .find("ZDOTDIR=${__dustterm_user_zdotdir:-$HOME}")
            .unwrap()
            < zprofile.find("source \"$ZDOTDIR/.zprofile\"").unwrap()
    );
    let user_rc = zshrc.find("source \"$ZDOTDIR/.zshrc\"").unwrap();
    let hook_directory = zshrc.rfind("ZDOTDIR=$__dustterm_hook_zdotdir").unwrap();
    assert!(user_rc < hook_directory);

    let user_login = zlogin.find("source \"$ZDOTDIR/.zlogin\"").unwrap();
    let user_directory_update = zlogin
        .find("__dustterm_user_zdotdir=${ZDOTDIR:-$HOME}")
        .unwrap();
    let user_directory_restore = zlogin.find("ZDOTDIR=$__dustterm_user_zdotdir").unwrap();
    let cwd = zlogin.find("cd -- ").unwrap();
    let hook = zlogin.find("__dustterm_shell_integration_active").unwrap();
    assert!(user_login < user_directory_update);
    assert!(user_directory_update < user_directory_restore);
    assert!(user_directory_restore < cwd);
    assert!(cwd < hook);
}

#[test]
fn fish_exec_startup_runs_init_after_configuration() {
    let startup = remote_interactive_startup(
        RemoteShellKind::Fish,
        RemoteShellDialect::Fish,
        Some("/srv/a'b"),
    )
    .expect("Fish startup is valid")
    .expect("Fish kind has a managed startup");
    let command = startup.exec_command;

    assert!(command.contains("fish --login --interactive --init-command"));
    assert!(command.contains("DUSTTERM_HOOK_DIR"));
    assert!(command.contains("/srv/a"));
    assert!(command.contains("or exit 125"));
}

#[test]
fn powershell_exec_startup_preserves_login_profiles_and_cleanup() {
    let startup = remote_interactive_startup(
        RemoteShellKind::PowerShell,
        RemoteShellDialect::PowerShell,
        Some("C:\\work\\user's"),
    )
    .expect("PowerShell startup is valid")
    .expect("PowerShell kind has a managed startup");
    let command = startup.exec_command;

    assert!(command.contains("'-NoLogo', '-NoExit', '-Command'"));
    assert!(command.contains("'try { . ([scriptblock]::Create([IO.File]::ReadAllText('"));
    assert!(command.contains("@('-Login') + $__dustterm_args"));
    assert_eq!(powershell_quote("C:\\work\\user's"), "'C:\\work\\user''s'");
    assert!(command.contains("Set-Location -LiteralPath"));
    assert!(command.contains("-ErrorAction Stop"));
    assert!(command.contains("[IO.Directory]::CreateDirectory($__dustterm_candidate)"));
    assert!(command.contains("[System.StringComparison]::OrdinalIgnoreCase"));
    assert!(command.contains("[IO.Directory]::Delete($__dustterm_cleanup_path, $true)"));
    assert!(command.contains("Dustterm: private shell startup cleanup failed"));
    assert!(!command.contains("New-Item -ItemType Directory"));
    let cleanup = command
        .split("finally {")
        .nth(1)
        .expect("startup cleanup finally block is present")
        .split("};")
        .next()
        .expect("cleanup block closes before child status handling");
    assert!(!cleanup.contains("SilentlyContinue"));
    assert!(!command.contains("-NoProfile"));
}

#[test]
fn mismatched_known_shell_and_dialect_is_unsupported() {
    assert!(
        remote_interactive_startup(RemoteShellKind::Bash, RemoteShellDialect::PowerShell, None,)
            .is_err()
    );
}

#[test]
fn cwd_with_nul_is_rejected() {
    assert!(
        remote_interactive_startup(
            RemoteShellKind::Bash,
            RemoteShellDialect::Posix,
            Some("/tmp/bad\0path"),
        )
        .is_err()
    );
}
