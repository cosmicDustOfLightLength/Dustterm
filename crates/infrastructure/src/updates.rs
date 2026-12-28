//! Updates from the releases on GitHub.
//!
//! Every release has a list of files with their SHA-256 sums, signed with a key that only the
//! owner of the repository has. The program trusts the signature, not the server.

mod installation;
mod release;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    updates::{AvailableUpdate, DownloadProgress, UpdateService},
};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

pub use installation::{run_from_args, start_waiting_installation};
use installation::{Installation, WaitingInstallation};
use release::{Release, Version, public_key};

const LATEST_RELEASE: &str =
    "https://github.com/cosmicDustOfLightLength/Dustterm/releases/latest";
const DOWNLOADS: &str = "https://github.com/cosmicDustOfLightLength/Dustterm/releases";
const LATEST_RELEASE_NOTES: &str =
    "https://api.github.com/repos/cosmicDustOfLightLength/Dustterm/releases/latest";

const SUMS: &str = "SHA256SUMS.txt";
const SIGNATURE: &str = "SHA256SUMS.txt.sig";
const NOTES: &str = "notes.txt";

const CHECK_PAUSE: Duration = Duration::from_secs(24 * 60 * 60);
const SMALL_FILE: u64 = 1024 * 1024;
const LARGEST_UPDATE: u64 = 512 * 1024 * 1024;
const LONGEST_NOTES: usize = 4_000;

/// Fetches one file; replaced in tests.
#[async_trait]
trait Fetch: Send + Sync {
    async fn fetch(&self, url: &str, target: &Path, limit: u64) -> AppResult<()>;
}

/// `curl` is a part of Windows 10 and later, so the program needs no HTTP library of its own.
struct Curl;

#[async_trait]
impl Fetch for Curl {
    async fn fetch(&self, url: &str, target: &Path, limit: u64) -> AppResult<()> {
        let seconds = if limit <= SMALL_FILE { "30" } else { "3600" };
        let mut command = tokio::process::Command::new(installation::system_program("curl"));
        command
            // `-q` has to be the first: no settings from the user's .curlrc.
            .args(["-q", "--silent", "--fail", "--location"])
            .args(["--proto", "=https", "--proto-redir", "=https", "--tlsv1.2"])
            .args(["--connect-timeout", "15", "--max-time", seconds])
            .args(["--speed-limit", "1", "--speed-time", "30"])
            .args(["--max-filesize", &limit.to_string()])
            .args(["--user-agent", "Dustterm", "--output"])
            .arg(target)
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(installation::CREATE_NO_WINDOW);
        let status = command.status().await.map_err(|error| {
            AppError::infrastructure_with_source("curl could not be started", error)
        })?;
        match status.code() {
            Some(0) => Ok(()),
            // With --fail: the server answered, but not with the file.
            Some(22) => Err(AppError::not_found("The file is not in the release")),
            code => {
                tracing::warn!(event = "UPDATE_DOWNLOAD_FAILED", code, url);
                Err(AppError::infrastructure("GitHub could not be reached"))
            }
        }
    }
}

pub struct GithubUpdates {
    folder: PathBuf,
    installation: Installation,
    current: Version,
    key: Option<[u8; 32]>,
    fetch: Arc<dyn Fetch>,
    /// Found by the last check.
    found: Mutex<Option<Release>>,
    /// Downloaded and compared with the signed sums.
    ready: Mutex<Option<WaitingInstallation>>,
}

impl GithubUpdates {
    /// `portable` is true when the program keeps its data next to itself.
    pub fn new(data_folder: &Path, portable: bool) -> Self {
        let updates = Self {
            folder: data_folder.join("updates"),
            installation: Installation::detect(portable),
            current: Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or_default(),
            key: public_key(include_str!("../../../installer/update-key.pem")),
            fetch: Arc::new(Curl),
            found: Mutex::default(),
            ready: Mutex::default(),
        };
        updates.remove_old_downloads();
        updates
    }

    /// Leaves only what the last check has found.
    fn remove_old_downloads(&self) {
        let Ok(entries) = std::fs::read_dir(&self.folder) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if [SUMS, SIGNATURE, NOTES].iter().any(|kept| name == *kept) {
                continue;
            }
            let path = entry.path();
            let _ = if path.is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            };
        }
    }

    fn checked_recently(&self) -> bool {
        std::fs::metadata(self.folder.join(SUMS))
            .and_then(|data| data.modified())
            .ok()
            .and_then(|checked| SystemTime::now().duration_since(checked).ok())
            .is_some_and(|age| age < CHECK_PAUSE)
    }

    async fn fetch_release(&self) -> AppResult<()> {
        tokio::fs::create_dir_all(&self.folder)
            .await
            .map_err(|error| {
                AppError::infrastructure_with_source("The updates folder could not be made", error)
            })?;
        // New files get their final names only when the whole check has succeeded.
        let new = |name: &str| self.folder.join(format!("new-{name}"));
        let url = |name: &str| format!("{LATEST_RELEASE}/download/{name}");
        self.fetch.fetch(&url(SUMS), &new(SUMS), SMALL_FILE).await?;
        match self.fetch.fetch(&url(SIGNATURE), &new(SIGNATURE), SMALL_FILE).await {
            Ok(()) => {}
            Err(error) if error.public_code() == dustterm_application::PublicErrorCode::NotFound => {
                let _ = std::fs::remove_file(new(SIGNATURE));
            }
            Err(error) => return Err(error),
        }
        // The changes are only shown, so the update works without them too.
        let answer = new("notes.json");
        let notes = match self.fetch.fetch(LATEST_RELEASE_NOTES, &answer, SMALL_FILE).await {
            Ok(()) => std::fs::read(&answer).ok().and_then(|text| release::notes(&text)),
            Err(_) => None,
        };
        let _ = std::fs::remove_file(answer);
        let finish = || -> std::io::Result<()> {
            std::fs::write(self.folder.join(NOTES), notes.unwrap_or_default())?;
            let signature = self.folder.join(SIGNATURE);
            if new(SIGNATURE).exists() {
                std::fs::rename(new(SIGNATURE), signature)?;
            } else if signature.exists() {
                std::fs::remove_file(signature)?;
            }
            std::fs::rename(new(SUMS), self.folder.join(SUMS))
        };
        finish().map_err(|error| {
            AppError::infrastructure_with_source("The updates folder cannot be written", error)
        })
    }

    fn read_release(&self) -> AppResult<Option<AvailableUpdate>> {
        let sums = std::fs::read(self.folder.join(SUMS)).map_err(|error| {
            AppError::infrastructure_with_source("The list of files could not be read", error)
        })?;
        let signature = std::fs::read(self.folder.join(SIGNATURE)).unwrap_or_default();
        let release = Release::read(&sums, &signature, self.key.as_ref())
            .ok_or_else(|| AppError::infrastructure("The list of files in the release is damaged"))?;
        if release.version <= self.current {
            *lock(&self.found) = None;
            return Ok(None);
        }
        let file = self.installation.file_name(release.version);
        let can_install = release.signed && file.is_some_and(|name| release.sum(&name).is_some());
        let notes = std::fs::read_to_string(self.folder.join(NOTES)).unwrap_or_default();
        let update = AvailableUpdate {
            version: release.version.to_string(),
            notes: notes.trim().chars().take(LONGEST_NOTES).collect(),
            can_install,
        };
        *lock(&self.found) = Some(release);
        Ok(Some(update))
    }
}

#[async_trait]
impl UpdateService for GithubUpdates {
    fn checks_by_itself(&self) -> bool {
        self.installation != Installation::Other
    }

    fn release_page(&self) -> &'static str {
        LATEST_RELEASE
    }

    async fn check(
        &self,
        now: bool,
        cancel: CancellationToken,
    ) -> AppResult<Option<AvailableUpdate>> {
        if now || !self.checked_recently() {
            tokio::select! {
                () = cancel.cancelled() => return Err(AppError::cancelled("The check was cancelled")),
                result = self.fetch_release() => result?,
            }
        }
        self.read_release()
    }

    async fn download(
        &self,
        progress: DownloadProgress,
        cancel: CancellationToken,
    ) -> AppResult<()> {
        let release = lock(&self.found)
            .clone()
            .filter(|release| release.signed && release.version > self.current)
            .ok_or_else(|| AppError::conflict("There is no update to download"))?;
        let name = self
            .installation
            .file_name(release.version)
            .ok_or_else(|| AppError::unsupported("This program cannot update itself"))?;
        let expected = release
            .sum(&name)
            .ok_or_else(|| AppError::not_found("The update is not in the release"))?;
        *lock(&self.ready) = None;
        self.remove_old_downloads();
        let target = self.folder.join(&name);
        let url = format!("{DOWNLOADS}/download/v{}/{name}", release.version);
        let watch = async {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                progress.set(std::fs::metadata(&target).map_or(0, |data| data.len()));
            }
        };
        tokio::select! {
            () = cancel.cancelled() => return Err(AppError::cancelled("The download was cancelled")),
            () = watch => {}
            result = self.fetch.fetch(&url, &target, LARGEST_UPDATE) => result?,
        }
        let file = target.clone();
        let sum = tokio::task::spawn_blocking(move || file_sum(&file))
            .await
            .map_err(|error| AppError::infrastructure_with_source("The update could not be checked", error))?
            .map_err(|error| AppError::infrastructure_with_source("The update could not be read", error))?;
        if sum != expected {
            let _ = std::fs::remove_file(&target);
            tracing::warn!(event = "UPDATE_SUM_MISMATCH", file = name.as_str());
            return Err(AppError::infrastructure("The downloaded update is damaged"));
        }
        let ready = self.installation.prepare(&self.folder, &target).map_err(|error| {
            AppError::infrastructure_with_source("The update could not be unpacked", error)
        })?;
        *lock(&self.ready) = Some(ready);
        Ok(())
    }

    fn install_after_exit(&self) -> AppResult<()> {
        let ready = lock(&self.ready)
            .clone()
            .ok_or_else(|| AppError::conflict("There is no downloaded update"))?;
        installation::wait_for_exit(ready);
        Ok(())
    }
}

fn file_sum(path: &Path) -> std::io::Result<String> {
    let mut hash = Sha256::new();
    std::io::copy(&mut std::fs::File::open(path)?, &mut HashWriter(&mut hash))?;
    Ok(crate::encode_lower_hex(&hash.finalize()))
}

struct HashWriter<'a>(&'a mut Sha256);

impl std::io::Write for HashWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
#[path = "../tests/support/updates_unit.rs"]
mod tests;
