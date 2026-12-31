//! Starts the default shell over SSH with integration, so that only user input goes through stdin.

use dustterm_application::{AppError, AppResult, connections::RemoteShellKind};
use dustterm_domain::connections::RemoteShellDialect;

use super::{BASH_HOOK, FISH_HOOK, POWERSHELL_HOOK, ZSH_ENV, ZSH_HOOK, ZSH_PROFILE, ZSH_RC};

const MAX_REMOTE_STARTUP_COMMAND_BYTES: usize = 64 * 1024;
const MAX_LOGIN_MESSAGE_BYTES: usize = 12 * 1024;
const POSIX_CLEANUP_FUNCTION: &str = "__dustterm_cleanup() {\n\
    __dustterm_status=$?\n\
    trap - 0\n\
    if ! rm -rf -- \"$__dustterm_dir\"; then\n\
      printf '%s\\n' 'Dustterm: private shell startup cleanup failed' >&2\n\
      if [ \"$__dustterm_status\" -eq 0 ]; then __dustterm_status=125; fi\n\
    fi\n\
    exit \"$__dustterm_status\"\n\
  }";

/// An SSH server shows the message of the day and the last login only when it starts the shell
/// itself, and the message only to the first session of a connection, which the shell probe uses up.
const POSIX_PRINT_MOTD: &str = r#"__dustterm_print_motd() {
  for __dustterm_motd in /run/motd.dynamic /etc/motd /etc/motd.d/*; do
    [ -f "$__dustterm_motd" ] && [ -r "$__dustterm_motd" ] || continue
    if [ "$__dustterm_motd" = /etc/motd ] && [ /etc/motd -ef /run/motd.dynamic ] 2>/dev/null; then
      continue
    fi
    cat "$__dustterm_motd" 2>/dev/null
  done
  return 0
}"#;

/// Reads the last login the way OpenSSH does. A record has 292 bytes, or 296 with a 64-bit time.
const POSIX_PRINT_LAST_LOGIN: &str = r#"__dustterm_print_last_login() {
  [ -r /var/log/lastlog ] || return 0
  __dustterm_uid=$(id -u) || return 0
  for __dustterm_size in 292 296; do
    __dustterm_record() {
      dd if=/var/log/lastlog bs="$__dustterm_size" skip="$__dustterm_uid" count=1 2>/dev/null
    }
    __dustterm_line=$(__dustterm_record | tail -c 288 | tr '\000' '\n' | head -n 1)
    case "$__dustterm_line" in ssh*|pts/*|tty*) ;; *) continue ;; esac
    __dustterm_time=$(__dustterm_record | od -An -tu4 -N4 | tr -d ' ')
    case "$__dustterm_time" in ''|0|*[!0-9]*) continue ;; esac
    __dustterm_time=$(LC_ALL=C date -d "@$__dustterm_time" '+%a %b %e %H:%M:%S %Y' 2>/dev/null) || return 0
    __dustterm_from=$(__dustterm_record | tail -c 256 | tr '\000' '\n' | head -n 1 | tr -cd 'A-Za-z0-9.:%_-')
    printf 'Last login: %s%s\n' "$__dustterm_time" "${__dustterm_from:+ from $__dustterm_from}"
    return 0
  done
  return 0
}"#;

/// What the server would show at a login and will not show now. It has to run before the terminal
/// is opened, because opening it is already a new login.
pub(crate) fn login_message_command(kind: RemoteShellKind, plain_shell: bool) -> Option<String> {
    let integrated = !plain_shell && kind != RemoteShellKind::Other;
    let quote = match kind {
        RemoteShellKind::Bash | RemoteShellKind::Zsh | RemoteShellKind::Other => posix_quote,
        RemoteShellKind::Fish => fish_quote,
        RemoteShellKind::PowerShell | RemoteShellKind::Unknown => return None,
    };
    let message = if integrated {
        format!(
            "{POSIX_PRINT_MOTD}\n{POSIX_PRINT_LAST_LOGIN}\n\
             {{ __dustterm_print_motd\n\
             grep -Eiqs '^[[:space:]]*PrintLastLog[[:space:]]+no' /etc/ssh/sshd_config || \
             __dustterm_print_last_login; }}"
        )
    } else {
        // The server itself shows the last login, and the message too when it does not use PAM.
        format!(
            "grep -Eqs '^[[:space:]]*session.*pam_motd' /etc/pam.d/sshd || exit 0\n\
             ! grep -Eiqs '^[[:space:]]*UsePAM[[:space:]]+no' /etc/ssh/sshd_config || exit 0\n\
             {POSIX_PRINT_MOTD}\n__dustterm_print_motd"
        )
    };
    let script = format!(
        "[ ! -e \"${{HOME:-}}/.hushlogin\" ] || exit 0\n{message} | head -c {MAX_LOGIN_MESSAGE_BYTES}"
    );
    Some(format!("/bin/sh -c {}", quote(&script)))
}

#[cfg(test)]
#[path = "../../tests/unit/remote_startup.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "../../tests/unit/remote_startup_pty.rs"]
mod pty_tests;

#[cfg(all(test, windows))]
#[path = "../../tests/unit/remote_startup_wsl.rs"]
mod wsl_tests;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemoteInteractiveStartup {
    pub(crate) exec_command: String,
    pub(crate) shell_integration_enabled: bool,
    pub(crate) editing_nonce: Option<String>,
}

pub(crate) fn remote_interactive_startup(
    kind: RemoteShellKind,
    dialect: RemoteShellDialect,
    working_directory: Option<&str>,
) -> AppResult<Option<RemoteInteractiveStartup>> {
    if working_directory.is_some_and(|directory| directory.contains('\0')) {
        return Err(AppError::invalid(
            "SSH terminal cwd contains an invalid character",
        ));
    }

    let Some(expected_dialect) = shell_kind_dialect(kind) else {
        if working_directory.is_some() {
            return Err(AppError::unsupported(
                "SSH shell identity is unknown; a working directory cannot be applied safely",
            ));
        }
        return Ok(None);
    };
    if dialect != RemoteShellDialect::Unknown && dialect != expected_dialect {
        return Err(AppError::unsupported(
            "SSH shell identity and trusted shell dialect do not match",
        ));
    }

    let editing_nonce = uuid::Uuid::new_v4().simple().to_string();
    let exec_command = match kind {
        RemoteShellKind::Bash => bash_startup_command(working_directory),
        RemoteShellKind::Zsh => zsh_startup_command(working_directory),
        RemoteShellKind::Fish => fish_startup_command(working_directory),
        RemoteShellKind::PowerShell => powershell_startup_command(working_directory),
        RemoteShellKind::Other | RemoteShellKind::Unknown => unreachable!("unknown handled above"),
    }
    .replace("__DUSTTERM_EDIT_NONCE__", &editing_nonce);
    if exec_command.len() > MAX_REMOTE_STARTUP_COMMAND_BYTES {
        return Err(AppError::invalid(
            "SSH shell startup command exceeds the supported size",
        ));
    }

    Ok(Some(RemoteInteractiveStartup {
        exec_command,
        shell_integration_enabled: true,
        editing_nonce: Some(editing_nonce),
    }))
}

fn shell_kind_dialect(kind: RemoteShellKind) -> Option<RemoteShellDialect> {
    match kind {
        RemoteShellKind::Bash | RemoteShellKind::Zsh => Some(RemoteShellDialect::Posix),
        RemoteShellKind::Fish => Some(RemoteShellDialect::Fish),
        RemoteShellKind::PowerShell => Some(RemoteShellDialect::PowerShell),
        RemoteShellKind::Other | RemoteShellKind::Unknown => None,
    }
}

fn bash_startup_command(working_directory: Option<&str>) -> String {
    let cwd = working_directory.map_or_else(String::new, |directory| {
        format!("\ncd -- {} || exit 125\n", posix_quote(directory))
    });
    let env_script = format!(
        "set +o posix\nshopt -u inherit_errexit 2>/dev/null || :\nunset ENV\n\
         if shopt -q login_shell; then\n\
           if [ -r /etc/profile ]; then . /etc/profile; fi\n\
           for __dustterm_profile in \"$HOME/.bash_profile\" \"$HOME/.bash_login\" \"$HOME/.profile\"; do\n\
             if [ -r \"$__dustterm_profile\" ]; then . \"$__dustterm_profile\"; break; fi\n\
           done\n\
         fi\n\
         unset __dustterm_profile{cwd}\n{BASH_HOOK}"
    );
    posix_exec_wrapper(&format!(
        "__dustterm_write_script \"$__dustterm_dir/bash-env\" {} || exit 125\n\
         ENV=\"$__dustterm_dir/bash-env\" bash --posix --login -i\n\
         __dustterm_status=$?\nexit \"$__dustterm_status\"",
        posix_quote(&env_script)
    ))
}

fn zsh_startup_command(working_directory: Option<&str>) -> String {
    let (zshenv, zprofile, zshrc, zlogin) = zsh_startup_scripts(working_directory);
    posix_exec_wrapper(&format!(
        "__dustterm_original_zdotdir=${{ZDOTDIR:-${{HOME:-}}}}\n\
         __dustterm_write_script \"$__dustterm_dir/.zshenv\" {} || exit 125\n\
         __dustterm_write_script \"$__dustterm_dir/.zprofile\" {} || exit 125\n\
         __dustterm_write_script \"$__dustterm_dir/.zshrc\" {} || exit 125\n\
         __dustterm_write_script \"$__dustterm_dir/.zlogin\" {} || exit 125\n\
         DUSTTERM_ORIGINAL_ZDOTDIR=\"$__dustterm_original_zdotdir\" \\
         ZDOTDIR=\"$__dustterm_dir\" zsh -l -i\n\
         __dustterm_status=$?\nexit \"$__dustterm_status\"",
        posix_quote(&zshenv),
        posix_quote(&zprofile),
        posix_quote(&zshrc),
        posix_quote(&zlogin),
    ))
}

fn zsh_startup_scripts(working_directory: Option<&str>) -> (String, String, String, String) {
    let zshenv = format!(
        "__dustterm_hook_zdotdir=$ZDOTDIR\n\
         __dustterm_user_zdotdir=${{DUSTTERM_ORIGINAL_ZDOTDIR:-$HOME}}\n\
         unset DUSTTERM_ORIGINAL_ZDOTDIR\n\
         ZDOTDIR=$__dustterm_user_zdotdir\n{ZSH_ENV}"
    );
    let zprofile = format!("ZDOTDIR=${{__dustterm_user_zdotdir:-$HOME}}\n{ZSH_PROFILE}");
    let zshrc = format!(
        "ZDOTDIR=${{__dustterm_user_zdotdir:-$HOME}}\n{ZSH_RC}\nZDOTDIR=$__dustterm_hook_zdotdir\n"
    );
    let cwd = working_directory.map_or_else(String::new, |directory| {
        format!("cd -- {} || exit 125\n", posix_quote(directory))
    });
    let zlogin = format!(
        "ZDOTDIR=${{__dustterm_user_zdotdir:-$HOME}}\n\
         if [[ -r \"$ZDOTDIR/.zlogin\" ]]; then source \"$ZDOTDIR/.zlogin\"; fi\n\
         __dustterm_user_zdotdir=${{ZDOTDIR:-$HOME}}\n\
         ZDOTDIR=$__dustterm_user_zdotdir\n{cwd}{ZSH_HOOK}"
    );
    (zshenv, zprofile, zshrc, zlogin)
}

fn fish_startup_command(working_directory: Option<&str>) -> String {
    let cwd = working_directory.map_or_else(String::new, |directory| {
        format!("cd -- {}; or exit 125; ", fish_quote(directory))
    });
    let init_command = format!("{cwd}source \"$DUSTTERM_HOOK_DIR/fish.fish\"");
    let wrapper = format!(
        "__dustterm_write_script \"$__dustterm_dir/fish.fish\" {} || exit 125\n\
         DUSTTERM_HOOK_DIR=\"$__dustterm_dir\" fish --login --interactive --init-command {}\n\
         __dustterm_status=$?\nexit \"$__dustterm_status\"",
        posix_quote(FISH_HOOK),
        posix_quote(&init_command),
    );
    fish_exec_wrapper(&wrapper)
}

fn powershell_startup_command(working_directory: Option<&str>) -> String {
    let cwd = working_directory.map_or_else(String::new, |directory| {
        format!(
            "Set-Location -LiteralPath {} -ErrorAction Stop",
            powershell_quote(directory)
        )
    });
    let child_steps = if cwd.is_empty() {
        String::new()
    } else {
        format!("; {cwd}")
    };
    let child_prefix = powershell_quote("try { . ([scriptblock]::Create([IO.File]::ReadAllText(");
    let child_suffix = powershell_quote(&format!(
        "))){child_steps}; }} catch {{ [Console]::Error.WriteLine($_.Exception.Message); exit 125 }}"
    ));
    let write_hook = powershell_quote(POWERSHELL_HOOK);
    format!(
        "$ErrorActionPreference = 'Stop'; \
         $__dustterm_temp_root = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()); \
         $__dustterm_separator = [string][IO.Path]::DirectorySeparatorChar; \
         if (-not $__dustterm_temp_root.EndsWith($__dustterm_separator, [System.StringComparison]::Ordinal)) {{ $__dustterm_temp_root += $__dustterm_separator }}; \
         $__dustterm_path_comparison = [System.StringComparison]::Ordinal; \
         if ([Environment]::OSVersion.Platform -eq [PlatformID]::Win32NT) {{ $__dustterm_path_comparison = [System.StringComparison]::OrdinalIgnoreCase }}; \
         $__dustterm_candidate = [IO.Path]::GetFullPath([IO.Path]::Combine($__dustterm_temp_root, ('dustterm-' + [guid]::NewGuid().ToString('N')))); \
         if (-not $__dustterm_candidate.StartsWith($__dustterm_temp_root, $__dustterm_path_comparison)) {{ throw 'private directory path escaped the temporary root' }}; \
         if ([IO.Directory]::Exists($__dustterm_candidate) -or [IO.File]::Exists($__dustterm_candidate)) {{ throw 'private directory name is already occupied' }}; \
         $__dustterm_dir = $null; $__dustterm_directory_created = $false; $__dustterm_cleanup_failed = $false; $__dustterm_status = $null; \
         try {{ \
           $__dustterm_directory_info = [IO.Directory]::CreateDirectory($__dustterm_candidate); \
           $__dustterm_dir = [IO.Path]::GetFullPath($__dustterm_directory_info.FullName); $__dustterm_directory_created = $true; \
           if (-not [string]::Equals($__dustterm_dir, $__dustterm_candidate, $__dustterm_path_comparison) -or -not $__dustterm_dir.StartsWith($__dustterm_temp_root, $__dustterm_path_comparison)) {{ throw 'private directory path validation failed' }}; \
           $__dustterm_directory_attributes = [IO.File]::GetAttributes($__dustterm_dir); \
           if (($__dustterm_directory_attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {{ throw 'private directory must not be a reparse point' }}; \
           if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {{ & chmod 700 -- $__dustterm_dir; if ($LASTEXITCODE -ne 0) {{ throw 'temporary directory permissions failed' }} }}; \
           [IO.File]::WriteAllText((Join-Path $__dustterm_dir 'powershell.ps1'), {write_hook}, [Text.UTF8Encoding]::new($false)); \
           $__dustterm_hook_literal = \"'\" + (Join-Path $__dustterm_dir 'powershell.ps1').Replace(\"'\", \"''\") + \"'\"; \
           $__dustterm_child_command = {child_prefix} + $__dustterm_hook_literal + {child_suffix}; \
           $__dustterm_executable = (Get-Process -Id $PID -ErrorAction Stop).Path; \
           if (-not $__dustterm_executable) {{ throw 'current shell executable path is unavailable' }}; \
           $__dustterm_args = @('-NoLogo', '-NoExit', '-Command', $__dustterm_child_command); \
           if ($PSVersionTable.PSVersion.Major -ge 6 -and [Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {{ $__dustterm_args = @('-Login') + $__dustterm_args }}; \
           $__dustterm_status = 0; \
           & $__dustterm_executable @__dustterm_args; \
           if ($null -ne $LASTEXITCODE) {{ $__dustterm_status = $LASTEXITCODE }}; \
         }} finally {{ \
           if ($__dustterm_directory_created) {{ \
             try {{ \
               $__dustterm_cleanup_path = [IO.Path]::GetFullPath($__dustterm_dir); \
               if (-not [string]::Equals($__dustterm_cleanup_path, $__dustterm_candidate, $__dustterm_path_comparison) -or -not $__dustterm_cleanup_path.StartsWith($__dustterm_temp_root, $__dustterm_path_comparison)) {{ throw 'private directory cleanup path validation failed' }}; \
               $__dustterm_cleanup_attributes = [IO.File]::GetAttributes($__dustterm_cleanup_path); \
               if (($__dustterm_cleanup_attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {{ throw 'private directory cleanup rejected a reparse point' }}; \
               [IO.Directory]::Delete($__dustterm_cleanup_path, $true); \
               if ([IO.Directory]::Exists($__dustterm_cleanup_path)) {{ throw 'private directory still exists after cleanup' }}; \
             }} catch {{ [Console]::Error.WriteLine('Dustterm: private shell startup cleanup failed'); $__dustterm_cleanup_failed = $true }} \
           }} \
         }}; \
         if ($__dustterm_cleanup_failed -and ($null -eq $__dustterm_status -or $__dustterm_status -eq 0)) {{ exit 125 }}; \
         if ($null -ne $__dustterm_status) {{ exit $__dustterm_status }}"
    )
}

fn posix_exec_wrapper(child_script: &str) -> String {
    format!(
        "/bin/sh -c {}",
        posix_quote(&posix_exec_wrapper_body(child_script))
    )
}

fn posix_exec_wrapper_body(child_script: &str) -> String {
    let wrapper = format!(
        "umask 077\n\
         __dustterm_dir=$(mktemp -d \"${{TMPDIR:-/tmp}}/dustterm.XXXXXXXXXX\") || exit 125\n\
         {POSIX_CLEANUP_FUNCTION}\n\
         __dustterm_write_script() {{ printf '%s' \"$2\" > \"$1\"; }}\n\
         trap '__dustterm_cleanup' 0\n\
         trap 'exit 129' HUP\ntrap 'exit 130' INT\ntrap 'exit 143' TERM\n\
         {child_script}"
    );
    wrapper
}

fn fish_exec_wrapper(child_script: &str) -> String {
    let wrapper = posix_exec_wrapper_body(child_script);
    format!("'/bin/sh' -c {}", fish_quote(&wrapper))
}

fn posix_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn fish_quote(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn powershell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}
