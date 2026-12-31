//! Shell integration (OSC 133) for local and SSH shells; the user's files are not changed.

use std::{
    collections::BTreeMap,
    env,
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use dustterm_application::{AppError, AppResult};
use dustterm_domain::{connections::RemoteShellDialect, sessions::LocalSessionTarget};
use uuid::Uuid;

mod remote_startup;
pub(crate) use remote_startup::{login_message_command, remote_interactive_startup};

const BASH_HOOK: &str = include_str!("shell_integration/scripts/bash.sh");
const ZSH_ENV: &str = include_str!("shell_integration/scripts/zshenv.sh");
const ZSH_PROFILE: &str = include_str!("shell_integration/scripts/zprofile.sh");
const ZSH_RC: &str = include_str!("shell_integration/scripts/zshrc.sh");
const ZSH_HOOK: &str = include_str!("shell_integration/scripts/zsh_hook.sh");
const FISH_HOOK: &str = include_str!("shell_integration/scripts/fish.fish");
const POWERSHELL_HOOK: &str = include_str!("shell_integration/scripts/powershell.ps1");

pub struct LocalShellStartupPlan {
    pub args: Vec<OsString>,
    pub env: BTreeMap<OsString, OsString>,
    pub dialect: RemoteShellDialect,
    pub lifetime_guard: Option<Box<dyn Send + Sync + 'static>>,
    pub bootstrap_status: ShellIntegrationBootstrapStatus,
    pub unavailable_reason: Option<ShellIntegrationUnavailableReason>,
    pub editing_nonce: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellIntegrationBootstrapStatus {
    Prepared,
    Unsupported,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShellIntegrationUnavailableReason {
    UnsupportedShell,
    IncompatibleStartupArguments,
    MissingUserConfigDirectory,
    TemporaryFilesUnavailable,
}

pub fn prepare_local_shell(target: &LocalSessionTarget) -> AppResult<LocalShellStartupPlan> {
    let Some(kind) = LocalShellKind::from_program(&target.program) else {
        return Ok(LocalShellStartupPlan::passthrough(
            target,
            ShellIntegrationUnavailableReason::UnsupportedShell,
        ));
    };
    if !kind.accepts_arguments(&target.args) {
        return Ok(LocalShellStartupPlan::passthrough(
            target,
            ShellIntegrationUnavailableReason::IncompatibleStartupArguments,
        ));
    }

    let original_zdotdir = if matches!(kind, LocalShellKind::Zsh) {
        match original_zdotdir(target) {
            Ok(path) => Some(path),
            Err(_) => {
                return Ok(LocalShellStartupPlan::passthrough(
                    target,
                    ShellIntegrationUnavailableReason::MissingUserConfigDirectory,
                ));
            }
        }
    } else {
        None
    };
    let temporary = match TemporaryShellFiles::create() {
        Ok(temporary) => temporary,
        Err(error) => {
            tracing::warn!(error_code = ?error.public_code(), "The shell hook temporary directory is unavailable; the original shell start arguments were kept");
            return Ok(LocalShellStartupPlan::passthrough(
                target,
                ShellIntegrationUnavailableReason::TemporaryFilesUnavailable,
            ));
        }
    };
    let mut env_overrides = BTreeMap::new();
    let mut args = target.args.clone();
    let dialect = kind.dialect();
    let editing_nonce = uuid::Uuid::new_v4().simple().to_string();

    let write_result = (|| -> AppResult<()> {
        match kind {
            LocalShellKind::Bash => {
                let rc_path = temporary.directory.join("bashrc");
                let user_rc = "if [ -n \"${HOME-}\" ] && [ -r \"$HOME/.bashrc\" ]; then\n  . \"$HOME/.bashrc\"\nfi\n";
                temporary.write_script(
                    &rc_path,
                    &format!("{user_rc}{BASH_HOOK}")
                        .replace("__DUSTTERM_EDIT_NONCE__", &editing_nonce),
                )?;
                args.splice(0..0, [OsString::from("--rcfile"), rc_path.into_os_string()]);
            }
            LocalShellKind::Zsh => {
                let user_zdotdir = original_zdotdir.as_deref().unwrap_or_default();
                temporary.write_script(
                    &temporary.directory.join(".zshenv"),
                    &format!(
                        "{}{}",
                        zsh_wrapper_prelude(user_zdotdir, &temporary.directory, true),
                        ZSH_ENV
                    ),
                )?;
                temporary.write_script(
                    &temporary.directory.join(".zprofile"),
                    &format!(
                        "{}{}",
                        zsh_wrapper_prelude(user_zdotdir, &temporary.directory, false),
                        ZSH_PROFILE
                    ),
                )?;
                temporary.write_script(
                    &temporary.directory.join(".zshrc"),
                    &format!(
                        "{}{}{}",
                        zsh_wrapper_prelude(user_zdotdir, &temporary.directory, false),
                        ZSH_RC,
                        ZSH_HOOK.replace("__DUSTTERM_EDIT_NONCE__", &editing_nonce)
                    ),
                )?;
                env_overrides.insert(
                    OsString::from("ZDOTDIR"),
                    temporary.directory.as_os_str().to_owned(),
                );
            }
            LocalShellKind::Fish => {
                let hook_path = temporary.directory.join("fish.fish");
                temporary.write_script(
                    &hook_path,
                    &FISH_HOOK.replace("__DUSTTERM_EDIT_NONCE__", &editing_nonce),
                )?;
                args.extend([
                    OsString::from("--init-command"),
                    OsString::from(format!("source {}", fish_quote(&hook_path)?)),
                ]);
            }
            LocalShellKind::PowerShell => {
                let hook_path = temporary.directory.join("powershell.ps1");
                temporary.write_script(
                    &hook_path,
                    &POWERSHELL_HOOK.replace("__DUSTTERM_EDIT_NONCE__", &editing_nonce),
                )?;
                args.extend([
                    OsString::from("-NoExit"),
                    OsString::from("-Command"),
                    // The default Windows execution policy blocks `.ps1` files, so the text is
                    // loaded as a script block instead of running the file.
                    OsString::from(format!(
                        ". ([scriptblock]::Create([IO.File]::ReadAllText({})))",
                        powershell_quote(&hook_path)?
                    )),
                ]);
            }
        }
        Ok(())
    })();
    if let Err(error) = write_result {
        tracing::warn!(error_code = ?error.public_code(), "The shell hook file is unavailable; the original shell start arguments were kept");
        return Ok(LocalShellStartupPlan::passthrough(
            target,
            ShellIntegrationUnavailableReason::TemporaryFilesUnavailable,
        ));
    }

    Ok(LocalShellStartupPlan {
        args,
        env: env_overrides,
        dialect,
        lifetime_guard: Some(Box::new(temporary)),
        bootstrap_status: ShellIntegrationBootstrapStatus::Prepared,
        unavailable_reason: None,
        editing_nonce: Some(editing_nonce),
    })
}

fn local_shell_kind(program: &OsStr) -> Option<LocalShellKind> {
    let name = Path::new(program)
        .file_stem()?
        .to_str()?
        .to_ascii_lowercase();
    match name.as_str() {
        "bash" => Some(LocalShellKind::Bash),
        "zsh" => Some(LocalShellKind::Zsh),
        "fish" => Some(LocalShellKind::Fish),
        "pwsh" | "powershell" => Some(LocalShellKind::PowerShell),
        _ => None,
    }
}

fn accepts_shell_arguments(kind: LocalShellKind, args: &[OsString]) -> bool {
    for argument in args {
        let Some(argument) = argument.to_str() else {
            return false;
        };
        let option = argument.to_ascii_lowercase();
        if kind == LocalShellKind::PowerShell && option == "-noprofile" {
            continue;
        }
        if !option.starts_with('-') {
            return false;
        }
        let forbidden = match kind {
            LocalShellKind::Bash => {
                option == "--"
                    || option.starts_with("--command")
                    || option.starts_with("--rcfile")
                    || option.starts_with("--init-file")
                    || option.starts_with("--norc")
                    || option.starts_with("--noprofile")
                    || option.starts_with("--login")
                    || option.starts_with("-c")
                    || (option.starts_with('-') && option[1..].contains('c'))
                    || (option.starts_with('-') && option[1..].contains('l'))
            }
            LocalShellKind::Zsh => {
                option == "--"
                    || option.starts_with("--command")
                    || option.starts_with("--no-rcs")
                    || option.starts_with("--no-global-rcs")
                    || (option.starts_with('-')
                        && option[1..]
                            .chars()
                            .any(|option| matches!(option, 'c' | 'f')))
            }
            LocalShellKind::Fish => {
                option == "--"
                    || option.starts_with("--command")
                    || option.starts_with("--init-command")
                    || option.starts_with("--no-config")
                    || option.starts_with("-c")
                    || option.starts_with("-n")
            }
            LocalShellKind::PowerShell => [
                "-command",
                "-c",
                "-file",
                "-f",
                "-encodedcommand",
                "-e",
                "-noninteractive",
                "-noprofile",
                "-configurationfile",
                "-settingsfile",
                "-inputformat",
            ]
            .iter()
            .any(|prefix| {
                option == *prefix
                    || option.starts_with(&format!("{prefix}:"))
                    || option.starts_with(&format!("{prefix}="))
            }),
        };
        if forbidden {
            return false;
        }
    }
    true
}

fn original_zdotdir(target: &LocalSessionTarget) -> AppResult<String> {
    let target_value = target.environment.get(OsStr::new("ZDOTDIR"));
    let inherited_value = env::var_os("ZDOTDIR");
    let home_value = target
        .environment
        .get(OsStr::new("HOME"))
        .cloned()
        .or_else(|| env::var_os("HOME"));
    target_value
        .or(inherited_value.as_ref())
        .or(home_value.as_ref())
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            AppError::unsupported("The Zsh user configuration directory could not be determined safely; shell integration stayed off")
        })
}

fn zsh_wrapper_prelude(
    original_zdotdir: &str,
    temporary_directory: &Path,
    initialize: bool,
) -> String {
    let original = shell_single_quote(original_zdotdir);
    let temporary = shell_single_quote(&temporary_directory.to_string_lossy());
    if initialize {
        format!(
            "# Load the user's own startup file first, then return to the temporary directory for the next wrapper.\n__dustterm_hook_zdotdir={temporary}\n__dustterm_user_zdotdir={original}\nZDOTDIR=$__dustterm_user_zdotdir\n"
        )
    } else {
        "# The next wrapper inherits ZDOTDIR as updated by the previous user startup file.\nZDOTDIR=${__dustterm_user_zdotdir:-$HOME}\n".to_owned()
    }
}

fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn fish_quote(path: &Path) -> AppResult<String> {
    let path = path
        .to_str()
        .filter(|value| !value.chars().any(char::is_control))
        .ok_or_else(|| AppError::unsupported("The Fish hook path is not a safe UTF-8 path"))?;
    Ok(format!(
        "'{}'",
        path.replace('\\', "\\\\").replace('\'', "\\'")
    ))
}

fn powershell_quote(path: &Path) -> AppResult<String> {
    let path = path
        .to_str()
        .filter(|value| !value.chars().any(char::is_control))
        .ok_or_else(|| AppError::unsupported("The PowerShell hook path is not a safe UTF-8 path"))?;
    Ok(format!("'{}'", path.replace('\'', "''")))
}

struct TemporaryShellFiles {
    directory: PathBuf,
}

impl TemporaryShellFiles {
    fn create() -> AppResult<Self> {
        let base = env::temp_dir();
        for _ in 0..8 {
            let directory = base.join(format!("dustterm-shell-{}", Uuid::new_v4()));
            match fs::create_dir(&directory) {
                Ok(()) => {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if let Err(source) =
                            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
                        {
                            let _ = fs::remove_dir_all(&directory);
                            return Err(shell_file_error("Setting the shell hook directory permissions failed", source));
                        }
                    }
                    return Ok(Self { directory });
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(source) => {
                    return Err(shell_file_error("Creating the shell hook temporary directory failed", source));
                }
            }
        }
        Err(AppError::conflict("A separate shell hook temporary directory could not be allocated"))
    }

    fn write_script(&self, path: &Path, contents: &str) -> AppResult<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(path)
            .map_err(|source| shell_file_error("Creating the shell hook file failed", source))?;
        file.write_all(contents.as_bytes())
            .map_err(|source| shell_file_error("Writing the shell hook file failed", source))?;
        file.sync_all()
            .map_err(|source| shell_file_error("Syncing the shell hook file failed", source))
    }
}

impl Drop for TemporaryShellFiles {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn shell_file_error(context: &'static str, source: io::Error) -> AppError {
    AppError::infrastructure_with_source(context, source)
}

impl LocalShellStartupPlan {
    fn passthrough(target: &LocalSessionTarget, reason: ShellIntegrationUnavailableReason) -> Self {
        Self {
            args: target.args.clone(),
            env: BTreeMap::new(),
            dialect: RemoteShellDialect::Unknown,
            lifetime_guard: None,
            bootstrap_status: ShellIntegrationBootstrapStatus::Unsupported,
            unavailable_reason: Some(reason),
            editing_nonce: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LocalShellKind {
    Bash,
    Zsh,
    Fish,
    PowerShell,
}

impl LocalShellKind {
    fn from_program(program: &OsStr) -> Option<Self> {
        local_shell_kind(program)
    }

    fn dialect(self) -> RemoteShellDialect {
        match self {
            Self::Bash | Self::Zsh => RemoteShellDialect::Posix,
            Self::Fish => RemoteShellDialect::Fish,
            Self::PowerShell => RemoteShellDialect::PowerShell,
        }
    }

    fn accepts_arguments(self, args: &[OsString]) -> bool {
        accepts_shell_arguments(self, args)
    }
}
