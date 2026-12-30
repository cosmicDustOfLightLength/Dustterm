//! Replaces the program with the downloaded version.
//!
//! A running program cannot replace its own file on Windows. It starts a copy of itself as a
//! helper, which waits until the program has closed, installs the update and starts it again.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    io::Read as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
    thread,
    time::Duration,
};

use super::release::Version;

const ARGUMENT: &str = "--install-update";
const INSTALLER: &str = "installer";
const SETUP: &str = "setup";
const PORTABLE: &str = "portable";
#[cfg(windows)]
pub(super) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const TRIES: usize = 60;
const PAUSE: Duration = Duration::from_millis(500);

static WAITING: Mutex<Option<WaitingInstallation>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Installation {
    /// Installed with the .msi file.
    Installer,
    /// Installed with the setup.exe file.
    Setup,
    Portable,
    /// Compiled from source or put somewhere by hand.
    Other,
}

impl Installation {
    pub(super) fn detect(portable: bool) -> Self {
        if !cfg!(windows) || cfg!(debug_assertions) {
            return Self::Other;
        }
        if portable {
            return Self::Portable;
        }
        // The setup.exe file puts its uninstaller next to the program.
        if std::env::current_exe().is_ok_and(|program| program.with_file_name("unins000.exe").is_file()) {
            return Self::Setup;
        }
        let installed = std::env::current_exe().is_ok_and(|program| {
            let lower = |path: &Path| path.to_string_lossy().to_lowercase();
            std::env::var_os("LOCALAPPDATA").is_some_and(|folder| {
                let folder = Path::new(&folder).join("Programs").join("Dustterm");
                program.parent().is_some_and(|parent| lower(parent) == lower(&folder))
            })
        });
        if installed { Self::Installer } else { Self::Other }
    }

    pub(super) fn file_name(self, version: Version) -> Option<String> {
        match self {
            Self::Installer => Some(format!("Dustterm-{version}-x64.msi")),
            Self::Setup => Some(format!("Dustterm-{version}-x64-setup.exe")),
            Self::Portable => Some(format!("Dustterm-{version}-x64-portable.zip")),
            Self::Other => None,
        }
    }

    /// Unpacks the portable version; the installers need nothing.
    pub(super) fn prepare(self, folder: &Path, file: &Path) -> io::Result<WaitingInstallation> {
        let (kind, source) = match self {
            Self::Installer => (INSTALLER, file.to_owned()),
            Self::Setup => (SETUP, file.to_owned()),
            Self::Portable => (PORTABLE, unpack(folder, file)?),
            Self::Other => return Err(io::ErrorKind::Unsupported.into()),
        };
        Ok(WaitingInstallation {
            kind,
            source,
            helper: folder.join(format!("dustterm-update{}", std::env::consts::EXE_SUFFIX)),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct WaitingInstallation {
    kind: &'static str,
    source: PathBuf,
    helper: PathBuf,
}

/// Programs that belong to Windows are started by their full path, never from the PATH.
pub(super) fn system_program(name: &str) -> PathBuf {
    if cfg!(windows) {
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        Path::new(&windows).join("System32").join(format!("{name}.exe"))
    } else {
        name.into()
    }
}

/// `tar` of Windows 10 and later unpacks zip files.
fn unpack(folder: &Path, file: &Path) -> io::Result<PathBuf> {
    let target = folder.join("unpacked");
    let _ = fs::remove_dir_all(&target);
    fs::create_dir_all(&target)?;
    let mut command = Command::new(system_program("tar"));
    command
        .arg("-xf")
        .arg(file)
        .arg("-C")
        .arg(&target)
        .stdin(Stdio::null());
    hide_window(&mut command);
    if !command.status()?.success() {
        return Err(io::Error::other("tar could not unpack the file"));
    }
    // Everything is in one folder, such as Dustterm-0.2.0-portable.
    let inner = fs::read_dir(&target)?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.join(program_name()).is_file());
    inner.ok_or_else(|| io::Error::other("The program is missing in the unpacked files"))
}

fn program_name() -> String {
    format!("dustterm{}", std::env::consts::EXE_SUFFIX)
}

fn hide_window(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = command;
}

pub(super) fn wait_for_exit(installation: WaitingInstallation) {
    *super::lock(&WAITING) = Some(installation);
}

/// The last thing that the closing program does.
pub fn start_waiting_installation() {
    let Some(waiting) = super::lock(&WAITING).take() else {
        return;
    };
    if let Err(error) = start_helper(&waiting) {
        tracing::error!(event = "UPDATE_NOT_STARTED", %error);
    }
}

fn start_helper(waiting: &WaitingInstallation) -> io::Result<()> {
    let program = std::env::current_exe()?;
    fs::copy(&program, &waiting.helper)?;
    let mut command = Command::new(&waiting.helper);
    command
        .args([ARGUMENT, waiting.kind])
        .arg(&waiting.source)
        .arg(&program)
        // Not the program folder, because it could not be replaced then.
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut helper = command.spawn()?;
    // The pipe closes together with this program: that is what the helper waits for.
    std::mem::forget(helper.stdin.take());
    Ok(())
}

/// `Some` when this process was started as the helper; the value is its exit code.
pub fn run_from_args(arguments: impl IntoIterator<Item = OsString>) -> Option<i32> {
    let arguments: Vec<OsString> = arguments.into_iter().collect();
    if arguments.first().map(OsString::as_os_str) != Some(OsStr::new(ARGUMENT)) {
        return None;
    }
    let [_, kind, source, program] = arguments.as_slice() else {
        return Some(2);
    };
    let (source, program) = (Path::new(source), Path::new(program));
    let _ = io::stdin().read_to_end(&mut Vec::new());
    let installed = match kind.to_str() {
        Some(INSTALLER) => run_installer(source),
        Some(SETUP) => run_setup(source),
        Some(PORTABLE) => replace_files(source, program),
        _ => return Some(2),
    };
    // After a failure or a refused permission the old version starts again.
    let started = Command::new(program)
        .current_dir(program.parent().unwrap_or(Path::new(".")))
        .stdin(Stdio::null())
        .spawn();
    Some(i32::from(installed.is_err() || started.is_err()))
}

fn run_installer(file: &Path) -> io::Result<()> {
    let status = Command::new(system_program("msiexec"))
        .arg("/i")
        .arg(file)
        .args(["/passive", "/norestart"])
        .status()?;
    // 3010: installed, but Windows wants to restart later.
    match status.code() {
        Some(0 | 3010) => Ok(()),
        code => Err(io::Error::other(format!("msiexec ended with {code:?}"))),
    }
}

/// Shows only its progress and keeps the folder that was chosen before.
fn run_setup(file: &Path) -> io::Result<()> {
    let status = Command::new(file)
        .args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("setup ended with {:?}", status.code())))
    }
}

/// Folders are left out, so nothing touches the user's data in `dustterm-data`.
fn replace_files(source: &Path, program: &Path) -> io::Result<()> {
    let folder = program
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    let old = program.with_extension("old");
    let _ = fs::remove_file(&old);
    // Windows or an antivirus may still hold the file for a moment.
    retry(|| fs::rename(program, &old))?;
    if let Err(error) = retry(|| fs::copy(source.join(program_name()), program).map(drop)) {
        let _ = fs::remove_file(program);
        retry(|| fs::rename(&old, program))?;
        return Err(error);
    }
    let _ = retry(|| fs::remove_file(&old));
    for entry in fs::read_dir(source)?.flatten() {
        let path = entry.path();
        if path.is_file() && entry.file_name() != OsStr::new(&program_name()) {
            // Only the licence and the read-me file.
            let _ = fs::copy(&path, folder.join(entry.file_name()));
        }
    }
    Ok(())
}

fn retry(mut action: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for _ in 1..TRIES {
        if action().is_ok() {
            return Ok(());
        }
        thread::sleep(PAUSE);
    }
    action()
}

#[cfg(test)]
pub(super) fn replace_files_for_test(source: &Path, program: &Path) -> io::Result<()> {
    replace_files(source, program)
}
