//! Talks to the `adb` server on this computer; the `adb` program only starts it.

use std::{
    collections::HashMap,
    env, io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    connections::android::{AndroidDevice, AndroidDeviceRepository, AndroidDeviceState},
};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
    process::Command,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const FILE: &str = if cfg!(windows) { "adb.exe" } else { "adb" };
const DEFAULT_PORT: u16 = 5037;
const ANSWER_TIME: Duration = Duration::from_secs(3);
const START_TIME: Duration = Duration::from_secs(20);
/// Somebody may stop the server on purpose, for example to update adb.
const START_PAUSE: Duration = Duration::from_secs(15);

type Versions = HashMap<PathBuf, (Option<SystemTime>, Option<String>)>;

#[derive(Default)]
pub struct AdbDeviceRepository {
    last_start: Mutex<Option<(PathBuf, Instant)>>,
    versions: Mutex<Versions>,
}

#[async_trait]
impl AndroidDeviceRepository for AdbDeviceRepository {
    fn find(&self, configured: &str) -> Option<PathBuf> {
        if !configured.is_empty() {
            return program_at(Path::new(configured));
        }
        let own_folder = env::current_exe()
            .ok()
            .and_then(|program| program.parent().map(Path::to_owned));
        let variable = |name: &str| env::var_os(name).map(PathBuf::from);
        let sdk = [
            variable("ANDROID_HOME"),
            variable("ANDROID_SDK_ROOT"),
            if cfg!(windows) {
                variable("LOCALAPPDATA").map(|folder| folder.join("Android").join("Sdk"))
            } else if cfg!(target_os = "macos") {
                dirs::home_dir().map(|home| home.join("Library/Android/sdk"))
            } else {
                dirs::home_dir().map(|home| home.join("Android/Sdk"))
            },
        ];
        let path = env::var_os("PATH").unwrap_or_default();
        own_folder
            .into_iter()
            .flat_map(|folder| [folder.join("platform-tools"), folder])
            .chain(env::split_paths(&path))
            .chain(sdk.into_iter().flatten().map(|sdk| sdk.join("platform-tools")))
            // A relative folder in PATH would depend on where the program was started.
            .filter(|folder| folder.is_absolute())
            .find_map(|folder| program_at(&folder))
    }

    async fn version(&self, adb: &Path) -> Option<String> {
        let changed = std::fs::metadata(adb).and_then(|file| file.modified()).ok();
        let known = |versions: &Versions| {
            versions
                .get(adb)
                .filter(|(time, _)| *time == changed)
                .map(|(_, version)| version.clone())
        };
        if let Some(version) = known(&lock(&self.versions)) {
            return version;
        }
        let mut command = quiet_command(adb);
        command.arg("version").stdout(Stdio::piped());
        let version = match timeout(ANSWER_TIME * 2, command.output()).await {
            Ok(Ok(output)) if output.status.success() => {
                read_version(&String::from_utf8_lossy(&output.stdout))
            }
            _ => None,
        };
        lock(&self.versions).insert(adb.to_owned(), (changed, version.clone()));
        version
    }

    async fn list(&self, adb: &Path, cancel: CancellationToken) -> AppResult<Vec<AndroidDevice>> {
        tokio::select! {
            _ = cancel.cancelled() => Err(AppError::cancelled("Listing Android phones was cancelled")),
            devices = self.list_from_server(adb) => devices.map_err(|error| {
                AppError::infrastructure_with_source("Could not list the Android phones", error)
            }),
        }
    }
}

impl AdbDeviceRepository {
    async fn list_from_server(&self, adb: &Path) -> io::Result<Vec<AndroidDevice>> {
        let port = env::var("ANDROID_ADB_SERVER_PORT")
            .ok()
            .and_then(|port| port.parse().ok())
            .unwrap_or(DEFAULT_PORT);
        let answer = match ask_server(port, "host:devices-l").await {
            Err(error) if error.kind() != io::ErrorKind::InvalidData && self.may_start(adb) => {
                start_server(adb).await?;
                ask_server(port, "host:devices-l").await?
            }
            answer => answer?,
        };
        Ok(read_devices(&answer))
    }

    fn may_start(&self, adb: &Path) -> bool {
        let mut last = lock(&self.last_start);
        let waiting = last
            .as_ref()
            .is_some_and(|(program, time)| program == adb && time.elapsed() < START_PAUSE);
        if !waiting {
            *last = Some((adb.to_owned(), Instant::now()));
        }
        !waiting
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Takes the program itself or its folder.
fn program_at(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_owned());
    }
    Some(path.join(FILE)).filter(|file| file.is_file())
}

fn quiet_command(adb: &Path) -> Command {
    let mut command = Command::new(adb);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    command
}

async fn start_server(adb: &Path) -> io::Result<()> {
    let status = timeout(START_TIME, quiet_command(adb).arg("start-server").status()).await??;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("adb start-server failed"))
    }
}

/// One question to the server: four hexadecimal digits of the length, then the text.
async fn ask_server(port: u16, question: &str) -> io::Result<String> {
    let conversation = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await?;
        stream
            .write_all(format!("{:04x}{question}", question.len()).as_bytes())
            .await?;
        let mut head = [0_u8; 4];
        stream.read_exact(&mut head).await?;
        if &head != b"OKAY" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        stream.read_exact(&mut head).await?;
        let length = std::str::from_utf8(&head)
            .ok()
            .and_then(|digits| usize::from_str_radix(digits, 16).ok())
            .ok_or(io::ErrorKind::InvalidData)?;
        let mut answer = vec![0_u8; length];
        stream.read_exact(&mut answer).await?;
        Ok(String::from_utf8_lossy(&answer).into_owned())
    };
    timeout(ANSWER_TIME, conversation).await?
}

/// A line is `R58M123ABC  device product:x model:Pixel_7 device:y transport_id:1`.
fn read_devices(answer: &str) -> Vec<AndroidDevice> {
    answer
        .lines()
        .filter_map(|line| {
            let (serial, rest) = line.trim().split_once(char::is_whitespace)?;
            let rest = rest.trim_start();
            let state = match rest.split_whitespace().next()? {
                // The shell works in the recovery system too.
                "device" | "recovery" => AndroidDeviceState::Ready,
                "unauthorized" | "authorizing" => AndroidDeviceState::Unauthorized,
                "no" if rest.starts_with("no permissions") => AndroidDeviceState::NoPermission,
                _ => AndroidDeviceState::Offline,
            };
            let model = rest
                .split_whitespace()
                .find_map(|word| word.strip_prefix("model:"))
                .map(|model| model.replace('_', " ").trim().to_owned())
                .filter(|model| !model.is_empty());
            Some(AndroidDevice {
                serial: serial.to_owned(),
                model,
                state,
            })
        })
        .collect()
}

/// `Version 36.0.0-13206524` in the second line; very old programs have only the first one.
fn read_version(text: &str) -> Option<String> {
    let after = |start: &str| {
        text.lines()
            .find_map(|line| line.trim().strip_prefix(start))
            .map(|version| version.split('-').next().unwrap_or_default().trim().to_owned())
            .filter(|version| !version.is_empty())
    };
    after("Version ").or_else(|| after("Android Debug Bridge version "))
}

#[cfg(test)]
#[path = "../../tests/support/android_unit.rs"]
mod tests;
