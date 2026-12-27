//! Lock of the data folder, inside the program and between programs.

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sysinfo::{Pid, System};
use uuid::Uuid;

const STORAGE_LOCK_FILE: &str = ".storage.lock";
const STORAGE_LOCK_SCHEMA_VERSION: u32 = 1;
const MAX_STORAGE_LOCK_BYTES: u64 = 4 * 1024;
#[cfg(windows)]
const ROOT_LEASE_DIRECTORY: &str = "root-leases";
#[cfg(unix)]
const ROOT_LEASE_FALLBACK_PREFIX: &str = "dustterm-root-leases";
const ROOT_LEASE_FILE_PREFIX: &str = "root-lease-";

#[cfg(windows)]
const WINDOWS_LOCK_SENTINEL_OFFSET_HIGH: u32 = 0x4000_0000;

pub(crate) struct RootLease {
    _file: File,
}

#[derive(Clone)]
pub struct StorageCoordinator {
    root: Arc<PathBuf>,
    process_lock: Arc<Mutex<()>>,
}

impl StorageCoordinator {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Arc::new(root.into()),
            process_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn root(&self) -> &Path {
        self.root.as_path()
    }

    pub fn lock(&self) -> Result<StorageLock<'_>, StorageLockError> {
        let root_lease = acquire_root_lease_shared(self.root())?;
        self.lock_inner(Some(root_lease))
    }

    pub(crate) fn lock_under_exclusive_lease<'a>(
        &'a self,
        _exclusive_lease: &RootLease,
    ) -> Result<StorageLock<'a>, StorageLockError> {
        self.lock_inner(None)
    }

    fn lock_inner<'a>(
        &'a self,
        root_lease: Option<RootLease>,
    ) -> Result<StorageLock<'a>, StorageLockError> {
        let process_guard = self
            .process_lock
            .lock()
            .map_err(|_| StorageLockError::ProcessLockPoisoned)?;
        fs::create_dir_all(self.root.as_path()).map_err(StorageLockError::Io)?;
        let path = self.root.join(STORAGE_LOCK_FILE);
        let owner = current_lock_metadata().map_err(StorageLockError::Io)?;

        let mut contention_attempts = 0;
        let mut transient_attempts = 0;
        let file = loop {
            match ensure_safe_lock_path(&path) {
                Ok(()) => {}
                Err(StorageLockError::Io(error)) if is_transient_path_conflict(&error) => {
                    retry_transient_lock_conflict(&mut transient_attempts, error)?;
                    continue;
                }
                Err(error) => return Err(error),
            }
            match publish_lock_metadata(&self.root, &path, &owner) {
                Ok(file) => break file,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                    match reclaim_stale_lock(&self.root, &path, &owner)? {
                        StaleLockRecovery::Acquired(file) => break file,
                        StaleLockRecovery::Retry => continue,
                        StaleLockRecovery::RetryTransient(error) => {
                            retry_transient_lock_conflict(&mut transient_attempts, error)?;
                        }
                        StaleLockRecovery::Locked => {
                            contention_attempts += 1;
                            if contention_attempts >= 100 {
                                return Err(StorageLockError::Locked);
                            }
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                }
                Err(error) if is_transient_path_conflict(&error) => {
                    retry_transient_lock_conflict(&mut transient_attempts, error)?;
                }
                Err(error) => return Err(StorageLockError::Io(error)),
            }
        };

        if let Err(error) = sync_commit_directories(None, Some(self.root())) {
            tracing::warn!(
                event = "storage_lock_directory_sync_failed",
                error_kind = ?error.kind(),
                os_error_code = error.raw_os_error(),
            );
        }
        Ok(StorageLock {
            file,
            _root_lease: root_lease,
            _process_guard: process_guard,
            path,
            nonce: owner.nonce,
        })
    }
}

pub(crate) fn root_lease_path(root: &Path) -> Result<PathBuf, StorageLockError> {
    let identity = canonical_root_identity(root)?;
    Ok(root_lease_directory()?.join(root_lease_file_name(&identity)))
}

fn root_lease_directory() -> Result<PathBuf, StorageLockError> {
    #[cfg(windows)]
    let directory = dirs::data_local_dir()
        .map(|dir| dir.join("Dustterm").join(ROOT_LEASE_DIRECTORY))
        .or_else(|| dirs::home_dir().map(|dir| dir.join(".kerminal-leases")));

    #[cfg(unix)]
    let directory =
        Some(PathBuf::from("/tmp").join(format!("{ROOT_LEASE_FALLBACK_PREFIX}-{}", current_uid())));

    #[cfg(not(any(windows, unix)))]
    let directory = dirs::home_dir().map(|dir| dir.join(".kerminal-leases"));

    directory.ok_or_else(|| {
        StorageLockError::Io(io::Error::new(
            ErrorKind::NotFound,
            "no stable per-user root lease directory is available",
        ))
    })
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: geteuid takes no pointers and returns the effective user ID.
    unsafe { libc::geteuid() }
}

fn canonical_root_identity(root: &Path) -> Result<PathBuf, StorageLockError> {
    let absolute = std::path::absolute(root).map_err(StorageLockError::Io)?;
    let mut resolved = PathBuf::new();
    let mut missing = Vec::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                resolved.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::Normal(part) => {
                if !missing.is_empty() {
                    missing.push(part.to_os_string());
                    continue;
                }
                let candidate = resolved.join(part);
                match fs::canonicalize(&candidate) {
                    Ok(canonical) => resolved = canonical,
                    Err(error) if error.kind() == ErrorKind::NotFound => {
                        match fs::symlink_metadata(&candidate) {
                            Ok(_) => return Err(StorageLockError::Io(error)),
                            Err(metadata_error) if metadata_error.kind() == ErrorKind::NotFound => {
                                missing.push(part.to_os_string());
                            }
                            Err(metadata_error) => {
                                return Err(StorageLockError::Io(metadata_error));
                            }
                        }
                    }
                    Err(error) => return Err(StorageLockError::Io(error)),
                }
            }
            Component::ParentDir => {
                if !missing.is_empty() {
                    missing.pop();
                } else {
                    resolved =
                        fs::canonicalize(resolved.join("..")).map_err(StorageLockError::Io)?;
                }
            }
        }
    }
    let mut identity = fs::canonicalize(&resolved).map_err(StorageLockError::Io)?;
    for part in missing {
        identity.push(part);
    }
    Ok(identity)
}

fn root_identity_bytes(identity: &Path) -> Vec<u8> {
    #[cfg(windows)]
    let bytes = normalize_windows_root_identity(identity).into_bytes();
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::ffi::OsStrExt;
        identity.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(any(windows, unix)))]
    let bytes = identity.to_string_lossy().as_bytes().to_vec();
    bytes
}

#[cfg(windows)]
fn normalize_windows_root_identity(identity: &Path) -> String {
    let mut normalized = identity.to_string_lossy().replace('/', "\\");
    if normalized
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("\\\\?\\UNC\\"))
    {
        normalized = format!("\\\\{}", &normalized[8..]);
    } else if normalized.get(..4).is_some_and(|prefix| {
        prefix.eq_ignore_ascii_case("\\\\?\\") || prefix.eq_ignore_ascii_case("\\\\.\\")
    }) {
        normalized = normalized[4..].to_owned();
    }
    while normalized.len() > 3 && normalized.ends_with('\\') {
        normalized.pop();
    }
    normalized.to_lowercase()
}

fn root_lease_file_name(identity: &Path) -> String {
    let digest = Sha256::digest(root_identity_bytes(identity));
    format!(
        "{ROOT_LEASE_FILE_PREFIX}{}.lock",
        root_lease_hex(&digest[..])
    )
}

fn root_lease_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn ensure_root_lease_directory() -> Result<PathBuf, StorageLockError> {
    let directory = root_lease_directory()?;
    #[cfg(unix)]
    let create_result = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(&directory)
    };
    #[cfg(not(unix))]
    let create_result = fs::create_dir_all(&directory);
    match create_result {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(StorageLockError::Io(error)),
    }
    let metadata = fs::symlink_metadata(&directory).map_err(StorageLockError::Io)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(StorageLockError::UnsafeLockPath);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.uid() != current_uid() || metadata.permissions().mode() & 0o7777 != 0o700 {
            return Err(StorageLockError::UnsafeLockPath);
        }
        let verified = fs::symlink_metadata(&directory).map_err(StorageLockError::Io)?;
        if verified.file_type().is_symlink()
            || !verified.is_dir()
            || verified.uid() != current_uid()
            || verified.permissions().mode() & 0o7777 != 0o700
        {
            return Err(StorageLockError::UnsafeLockPath);
        }
    }
    Ok(directory)
}

pub(crate) fn acquire_root_lease_shared(root: &Path) -> Result<RootLease, StorageLockError> {
    acquire_root_lease(root, true)
}

pub(crate) fn acquire_root_lease_exclusive(root: &Path) -> Result<RootLease, StorageLockError> {
    acquire_root_lease(root, false)
}

fn acquire_root_lease(root: &Path, shared: bool) -> Result<RootLease, StorageLockError> {
    let path = root_lease_path(root)?;
    let directory = ensure_root_lease_directory()?;
    if path.parent() != Some(directory.as_path()) {
        return Err(StorageLockError::UnsafeLockPath);
    }
    ensure_safe_lock_path(&path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&path).map_err(StorageLockError::Io)?;
    ensure_safe_lock_path(&path)?;
    let result = if shared {
        file.try_lock_shared()
    } else {
        file.try_lock()
    };
    match result {
        Ok(()) => Ok(RootLease { _file: file }),
        Err(fs::TryLockError::WouldBlock) => Err(StorageLockError::Locked),
        Err(fs::TryLockError::Error(error)) => Err(StorageLockError::Io(error)),
    }
}

pub struct StorageLock<'a> {
    file: LockedStorageFile,
    _root_lease: Option<RootLease>,
    _process_guard: MutexGuard<'a, ()>,
    path: PathBuf,
    nonce: String,
}

impl Drop for StorageLock<'_> {
    fn drop(&mut self) {
        let source = match read_locked_owner_source(self.file.as_file_mut()) {
            Ok(source) => source,
            Err(StorageLockError::Io(error)) => {
                tracing::warn!(
                    event = "storage_lock_release_failed",
                    reason = "read_owner_failed",
                    error_kind = ?error.kind(),
                    os_error_code = error.raw_os_error(),
                );
                return;
            }
            Err(_) => {
                tracing::warn!(
                    event = "storage_lock_release_failed",
                    reason = "owner_metadata_invalid",
                );
                return;
            }
        };
        let owner = match decode_lock_metadata(&source) {
            Ok(owner) => owner,
            Err(()) => {
                tracing::warn!(
                    event = "storage_lock_release_failed",
                    reason = "owner_metadata_invalid",
                );
                return;
            }
        };
        if owner.nonce != self.nonce {
            tracing::warn!(
                event = "storage_lock_release_skipped",
                reason = "owner_nonce_changed",
            );
            return;
        }
        match read_locked_owner_source(self.file.as_file_mut()) {
            Ok(current_source) if current_source == source => {}
            Ok(_) => {
                tracing::warn!(
                    event = "storage_lock_release_skipped",
                    reason = "owner_record_changed",
                );
                return;
            }
            Err(StorageLockError::Io(error)) => {
                tracing::warn!(
                    event = "storage_lock_release_failed",
                    reason = "recheck_owner_failed",
                    error_kind = ?error.kind(),
                    os_error_code = error.raw_os_error(),
                );
                return;
            }
            Err(_) => {
                tracing::warn!(
                    event = "storage_lock_release_failed",
                    reason = "owner_metadata_invalid",
                );
                return;
            }
        }
        match path_refers_to_open_file(&self.path, self.file.as_file()) {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    event = "storage_lock_release_skipped",
                    reason = "owner_path_changed",
                );
                return;
            }
            Err(StorageLockError::Io(error)) => {
                tracing::warn!(
                    event = "storage_lock_release_failed",
                    reason = "recheck_owner_path_failed",
                    error_kind = ?error.kind(),
                    os_error_code = error.raw_os_error(),
                );
                return;
            }
            Err(_) => {
                tracing::warn!(
                    event = "storage_lock_release_failed",
                    reason = "owner_path_unsafe",
                );
                return;
            }
        }

        match fs::remove_file(&self.path) {
            Ok(()) => {
                if let Some(parent) = self.path.parent()
                    && let Err(error) = sync_commit_directories(None, Some(parent))
                {
                    tracing::warn!(
                        event = "storage_lock_release_sync_failed",
                        error_kind = ?error.kind(),
                        os_error_code = error.raw_os_error(),
                    );
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(
                    event = "storage_lock_release_failed",
                    reason = "remove_owner_failed",
                    error_kind = ?error.kind(),
                    os_error_code = error.raw_os_error(),
                );
            }
        }
    }
}

#[derive(Debug)]
pub enum StorageLockError {
    ProcessLockPoisoned,
    UnsafeLockPath,
    Locked,
    InvalidMetadata,
    Io(io::Error),
}

impl std::fmt::Display for StorageLockError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::ProcessLockPoisoned => "The store process lock is in a bad state",
            Self::UnsafeLockPath => "The store lock path is not a regular file",
            Self::Locked => "Another process holds the store lock",
            Self::InvalidMetadata => "The store lock metadata is damaged or its version is unknown",
            Self::Io(_) => "Could not obtain the store lock",
        })
    }
}

impl std::error::Error for StorageLockError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::ProcessLockPoisoned
            | Self::UnsafeLockPath
            | Self::Locked
            | Self::InvalidMetadata => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LockMetadata {
    schema_version: u32,
    pid: u32,
    process_started_at_unix_seconds: u64,
    created_at_unix_ms: u64,
    nonce: String,
}

fn current_lock_metadata() -> io::Result<LockMetadata> {
    let pid = std::process::id();
    let process_started_at_unix_seconds = current_process_started_at()?;
    let created_at_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis()
        .try_into()
        .map_err(|_| io::Error::other("storage lock timestamp overflow"))?;
    Ok(LockMetadata {
        schema_version: STORAGE_LOCK_SCHEMA_VERSION,
        pid,
        process_started_at_unix_seconds,
        created_at_unix_ms,
        nonce: Uuid::new_v4().to_string(),
    })
}

fn current_process_started_at() -> io::Result<u64> {
    static START_TIME: OnceLock<u64> = OnceLock::new();
    if let Some(started_at) = START_TIME.get() {
        return Ok(*started_at);
    }

    let pid = std::process::id();
    let system = System::new_all()
        .map_err(|error| io::Error::other(format!("cannot read system processes: {error}")))?;
    let started_at = system
        .process(Pid::from_u32(pid))
        .map(|process| process.start_time())
        .filter(|started_at| *started_at > 0)
        .ok_or_else(|| io::Error::other("cannot determine current process start time"))?;
    let _ = START_TIME.set(started_at);
    Ok(*START_TIME.get().unwrap_or(&started_at))
}

fn ensure_safe_lock_path(path: &Path) -> Result<(), StorageLockError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(StorageLockError::UnsafeLockPath)
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StorageLockError::Io(error)),
    }
}

fn publish_lock_metadata(
    root: &Path,
    lock_path: &Path,
    owner: &LockMetadata,
) -> io::Result<LockedStorageFile> {
    let encoded = toml::to_string_pretty(owner)
        .map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    let pending_path = root.join(format!("{STORAGE_LOCK_FILE}.pending-{}", Uuid::new_v4()));
    let mut pending = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&pending_path)?;
    let staged = pending
        .write_all(encoded.as_bytes())
        .and_then(|()| pending.sync_all());
    if let Err(error) = staged {
        drop(pending);
        cleanup_pending_lock_file(&pending_path);
        return Err(error);
    }

    let pending = match LockedStorageFile::try_acquire(pending) {
        Ok(pending) => pending,
        Err(AdvisoryLockError::WouldBlock) => {
            cleanup_pending_lock_file(&pending_path);
            return Err(io::Error::new(
                ErrorKind::WouldBlock,
                "cannot lock staged storage owner",
            ));
        }
        Err(AdvisoryLockError::Io(error)) => {
            cleanup_pending_lock_file(&pending_path);
            return Err(error);
        }
    };

    let published = fs::hard_link(&pending_path, lock_path);
    cleanup_pending_lock_file(&pending_path);
    published?;
    Ok(pending)
}

fn cleanup_pending_lock_file(path: &Path) {
    if let Err(error) = fs::remove_file(path)
        && error.kind() != ErrorKind::NotFound
    {
        tracing::warn!(
            event = "storage_lock_pending_cleanup_failed",
            error_kind = ?error.kind(),
            os_error_code = error.raw_os_error(),
        );
    }
}

fn decode_lock_metadata(source: &str) -> Result<LockMetadata, ()> {
    let metadata = toml::from_str::<LockMetadata>(source).map_err(|_| ())?;
    if metadata.schema_version != STORAGE_LOCK_SCHEMA_VERSION
        || metadata.pid == 0
        || metadata.process_started_at_unix_seconds == 0
        || metadata.created_at_unix_ms == 0
        || metadata.nonce.trim().is_empty()
    {
        return Err(());
    }
    Ok(metadata)
}

fn owner_is_provably_dead(owner: &LockMetadata) -> bool {
    #[cfg(unix)]
    if libc::pid_t::try_from(owner.pid).is_err() {
        return false;
    }

    if owner.pid == std::process::id() {
        return current_process_started_at()
            .map(|started_at| started_at != owner.process_started_at_unix_seconds)
            .unwrap_or(false);
    }

    let Ok(system) = System::new_all() else {
        return false;
    };
    match system.process(Pid::from_u32(owner.pid)) {
        Some(process) => {
            let observed_start_time = process.start_time();
            observed_start_time > 0 && observed_start_time != owner.process_started_at_unix_seconds
        }
        None => matches!(probe_target_pid(owner.pid), TargetPidStatus::Missing),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetPidStatus {
    Running,
    Missing,
    Unknown,
}

#[cfg(windows)]
fn probe_target_pid(pid: u32) -> TargetPidStatus {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    // SAFETY: OpenProcess only gets a handle for limited queries; it is closed at once.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return classify_windows_open_process_error(unsafe { GetLastError() });
    }

    // SAFETY: The handle has just been returned by OpenProcess and is used only here.
    if unsafe { CloseHandle(handle) } == 0 {
        tracing::warn!(
            event = "storage_lock_pid_probe_close_failed",
            os_error_code = unsafe { GetLastError() },
        );
    }
    TargetPidStatus::Running
}

#[cfg(windows)]
fn classify_windows_open_process_error(error_code: u32) -> TargetPidStatus {
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;

    if error_code == ERROR_INVALID_PARAMETER {
        TargetPidStatus::Missing
    } else {
        TargetPidStatus::Unknown
    }
}

#[cfg(unix)]
fn probe_target_pid(pid: u32) -> TargetPidStatus {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return TargetPidStatus::Unknown;
    };
    if pid <= 0 {
        return TargetPidStatus::Unknown;
    }

    // SAFETY: Signal 0 sends nothing; it only checks that the PID exists and may be reached.
    if unsafe { libc::kill(pid, 0) } == 0 {
        return TargetPidStatus::Running;
    }
    classify_unix_kill_error(io::Error::last_os_error().raw_os_error())
}

#[cfg(unix)]
fn classify_unix_kill_error(error_code: Option<i32>) -> TargetPidStatus {
    if error_code == Some(libc::ESRCH) {
        TargetPidStatus::Missing
    } else {
        TargetPidStatus::Unknown
    }
}

#[cfg(not(any(windows, unix)))]
fn probe_target_pid(_pid: u32) -> TargetPidStatus {
    TargetPidStatus::Unknown
}

enum StaleLockRecovery {
    Acquired(LockedStorageFile),
    Retry,
    RetryTransient(io::Error),
    Locked,
}

impl StaleLockRecovery {
    fn from_io(error: io::Error) -> Result<Self, StorageLockError> {
        if is_transient_path_conflict(&error) {
            Ok(Self::RetryTransient(error))
        } else {
            Err(StorageLockError::Io(error))
        }
    }
}

fn is_transient_path_conflict(error: &io::Error) -> bool {
    if error.kind() == ErrorKind::NotFound {
        return true;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{
            ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND,
            ERROR_SHARING_VIOLATION,
        };
        matches!(
            error.raw_os_error(),
            Some(code)
                if code == ERROR_ACCESS_DENIED as i32
                    || code == ERROR_FILE_NOT_FOUND as i32
                    || code == ERROR_PATH_NOT_FOUND as i32
                    || code == ERROR_SHARING_VIOLATION as i32
        )
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn retry_transient_lock_conflict(
    attempts: &mut u32,
    error: io::Error,
) -> Result<(), StorageLockError> {
    const MAX_TRANSIENT_ATTEMPTS: u32 = 100;
    *attempts += 1;
    if *attempts >= MAX_TRANSIENT_ATTEMPTS {
        return Err(StorageLockError::Io(error));
    }
    std::thread::sleep(Duration::from_millis(1));
    Ok(())
}

fn reclaim_stale_lock(
    root: &Path,
    lock_path: &Path,
    replacement: &LockMetadata,
) -> Result<StaleLockRecovery, StorageLockError> {
    match ensure_safe_lock_path(lock_path) {
        Ok(()) => {}
        Err(StorageLockError::Io(error)) => return StaleLockRecovery::from_io(error),
        Err(error) => return Err(error),
    }
    let file = match OpenOptions::new().read(true).open(lock_path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(StaleLockRecovery::Retry),
        Err(error) => return StaleLockRecovery::from_io(error),
    };
    let mut locked_file = match LockedStorageFile::try_acquire(file) {
        Ok(file) => file,
        Err(AdvisoryLockError::WouldBlock) => return Ok(StaleLockRecovery::Locked),
        Err(AdvisoryLockError::Io(error)) => return StaleLockRecovery::from_io(error),
    };

    match path_refers_to_open_file(lock_path, locked_file.as_file()) {
        Ok(true) => {}
        Ok(false) => return Ok(StaleLockRecovery::Retry),
        Err(StorageLockError::Io(error)) => return StaleLockRecovery::from_io(error),
        Err(error) => return Err(error),
    }
    let first_source = match read_locked_owner_source(locked_file.as_file_mut()) {
        Ok(source) => source,
        Err(StorageLockError::Io(error)) => return StaleLockRecovery::from_io(error),
        Err(error) => return Err(error),
    };
    let first_owner =
        decode_lock_metadata(&first_source).map_err(|_| StorageLockError::InvalidMetadata)?;
    if !owner_is_provably_dead(&first_owner) {
        return Ok(StaleLockRecovery::Locked);
    }

    let confirmed_source = match read_locked_owner_source(locked_file.as_file_mut()) {
        Ok(source) => source,
        Err(StorageLockError::Io(error)) => return StaleLockRecovery::from_io(error),
        Err(error) => return Err(error),
    };
    let confirmed_owner =
        decode_lock_metadata(&confirmed_source).map_err(|_| StorageLockError::InvalidMetadata)?;
    if confirmed_source != first_source
        || confirmed_owner.nonce != first_owner.nonce
        || !owner_is_provably_dead(&confirmed_owner)
    {
        return Ok(StaleLockRecovery::Locked);
    }
    match path_refers_to_open_file(lock_path, locked_file.as_file()) {
        Ok(true) => {}
        Ok(false) => return Ok(StaleLockRecovery::Retry),
        Err(StorageLockError::Io(error)) => return StaleLockRecovery::from_io(error),
        Err(error) => return Err(error),
    }

    match fs::remove_file(lock_path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(StaleLockRecovery::Retry);
        }
        Err(error) => return StaleLockRecovery::from_io(error),
    }
    drop(locked_file);
    if let Some(parent) = lock_path.parent()
        && let Err(error) = sync_commit_directories(None, Some(parent))
    {
        return StaleLockRecovery::from_io(error);
    }

    match publish_lock_metadata(root, lock_path, replacement) {
        Ok(file) => Ok(StaleLockRecovery::Acquired(file)),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(StaleLockRecovery::Locked),
        Err(error) => StaleLockRecovery::from_io(error),
    }
}

fn read_locked_owner_source(file: &mut File) -> Result<String, StorageLockError> {
    file.seek(SeekFrom::Start(0))
        .map_err(StorageLockError::Io)?;
    if file.metadata().map_err(StorageLockError::Io)?.len() > MAX_STORAGE_LOCK_BYTES {
        return Err(StorageLockError::InvalidMetadata);
    }
    let mut bytes = Vec::new();
    (&mut *file)
        .take(MAX_STORAGE_LOCK_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(StorageLockError::Io)?;
    if bytes.len() as u64 > MAX_STORAGE_LOCK_BYTES {
        return Err(StorageLockError::InvalidMetadata);
    }
    String::from_utf8(bytes).map_err(|_| StorageLockError::InvalidMetadata)
}

struct LockedStorageFile {
    file: File,
    #[cfg(windows)]
    overlapped: windows_sys::Win32::System::IO::OVERLAPPED,
}

enum AdvisoryLockError {
    WouldBlock,
    Io(io::Error),
}

impl LockedStorageFile {
    fn try_acquire(file: File) -> Result<Self, AdvisoryLockError> {
        #[cfg(unix)]
        {
            match file.try_lock() {
                Ok(()) => Ok(Self { file }),
                Err(std::fs::TryLockError::WouldBlock) => Err(AdvisoryLockError::WouldBlock),
                Err(std::fs::TryLockError::Error(error)) => Err(AdvisoryLockError::Io(error)),
            }
        }

        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;

            use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
            use windows_sys::Win32::Storage::FileSystem::{
                LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, LockFileEx,
            };
            use windows_sys::Win32::System::IO::{OVERLAPPED, OVERLAPPED_0, OVERLAPPED_0_0};

            let mut overlapped = OVERLAPPED {
                Anonymous: OVERLAPPED_0 {
                    Anonymous: OVERLAPPED_0_0 {
                        Offset: 0,
                        OffsetHigh: WINDOWS_LOCK_SENTINEL_OFFSET_HIGH,
                    },
                },
                ..OVERLAPPED::default()
            };
            // SAFETY: OVERLAPPED stays valid during the synchronous lock; the range is one byte
            // after the end of the file.
            let locked = unsafe {
                LockFileEx(
                    file.as_raw_handle(),
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    1,
                    0,
                    &mut overlapped,
                )
            };
            if locked == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
                    return Err(AdvisoryLockError::WouldBlock);
                }
                return Err(AdvisoryLockError::Io(error));
            }
            Ok(Self { file, overlapped })
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = file;
            Err(AdvisoryLockError::Io(io::Error::new(
                ErrorKind::Unsupported,
                "advisory storage lock is unavailable on this platform",
            )))
        }
    }

    fn as_file(&self) -> &File {
        &self.file
    }

    fn as_file_mut(&mut self) -> &mut File {
        &mut self.file
    }
}

impl Drop for LockedStorageFile {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;

            use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;

            // SAFETY: `overlapped` is the same as when locking, the handle is still open and the
            // lock covers only that byte.
            let unlocked =
                unsafe { UnlockFileEx(self.file.as_raw_handle(), 0, 1, 0, &mut self.overlapped) };
            if unlocked == 0 {
                let error = io::Error::last_os_error();
                tracing::warn!(
                    event = "storage_lock_os_unlock_failed",
                    error_kind = ?error.kind(),
                    os_error_code = error.raw_os_error(),
                );
            }
        }
    }
}

fn path_refers_to_open_file(path: &Path, opened_file: &File) -> Result<bool, StorageLockError> {
    ensure_safe_lock_path(path)?;
    let current_path_file = match OpenOptions::new().read(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(StorageLockError::Io(error)),
    };
    ensure_safe_lock_path(path)?;
    same_file_object(opened_file, &current_path_file).map_err(StorageLockError::Io)
}

#[cfg(unix)]
fn same_file_object(left: &File, right: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let left = left.metadata()?;
    let right = right.metadata()?;
    if left.ino() == 0 || right.ino() == 0 {
        return Err(io::Error::new(
            ErrorKind::Unsupported,
            "stable file identity is unavailable",
        ));
    }
    Ok(left.dev() == right.dev() && left.ino() == right.ino())
}

#[cfg(windows)]
fn same_file_object(left: &File, right: &File) -> io::Result<bool> {
    fn file_identity(file: &File) -> io::Result<(u64, [u8; 16])> {
        use std::os::windows::io::AsRawHandle;

        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
        };

        let mut info = FILE_ID_INFO::default();
        // SAFETY: `info` is a writable FILE_ID_INFO and the handle stays open during the call.
        let success = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FileIdInfo,
                (&mut info as *mut FILE_ID_INFO).cast(),
                std::mem::size_of::<FILE_ID_INFO>() as u32,
            )
        };
        if success == 0 {
            return Err(io::Error::last_os_error());
        }
        let identifier = info.FileId.Identifier;
        if identifier.iter().all(|byte| *byte == 0) {
            return Err(io::Error::new(
                ErrorKind::Unsupported,
                "stable file identity is unavailable",
            ));
        }
        Ok((info.VolumeSerialNumber, identifier))
    }

    let left_identity = file_identity(left)?;
    let right_identity = file_identity(right)?;
    Ok(left_identity == right_identity)
}

#[cfg(not(any(unix, windows)))]
fn same_file_object(_left: &File, _right: &File) -> io::Result<bool> {
    Err(io::Error::new(
        ErrorKind::Unsupported,
        "stable file identity is unavailable on this platform",
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitMode {
    CreateNew,
    ReplaceExisting,
    MoveNoReplace,
    MoveStagedNoReplace,
}

#[derive(Debug)]
pub enum AtomicCommitError {
    NotCommitted(io::Error),
    CommitUnknown(io::Error),
}

impl std::fmt::Display for AtomicCommitError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::NotCommitted(_) => "The atomic commit did not finish",
            Self::CommitUnknown(_) => "The result of the atomic commit is unknown",
        })
    }
}

impl std::error::Error for AtomicCommitError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotCommitted(error) | Self::CommitUnknown(error) => Some(error),
        }
    }
}

pub fn commit_staged_file(
    source: &Path,
    destination: &Path,
    mode: CommitMode,
) -> Result<(), AtomicCommitError> {
    #[cfg(windows)]
    {
        windows_api_path(source).map_err(AtomicCommitError::NotCommitted)?;
        windows_api_path(destination).map_err(AtomicCommitError::NotCommitted)?;
    }

    let source_metadata = fs::symlink_metadata(source).map_err(AtomicCommitError::NotCommitted)?;
    if source_metadata.file_type().is_symlink() {
        return Err(AtomicCommitError::NotCommitted(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging source must not be a symbolic link",
        )));
    }
    if mode != CommitMode::MoveNoReplace && !source_metadata.is_file() {
        return Err(AtomicCommitError::NotCommitted(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging source must be a regular file",
        )));
    }
    if matches!(mode, CommitMode::CreateNew | CommitMode::ReplaceExisting)
        && source.parent() != destination.parent()
    {
        return Err(AtomicCommitError::NotCommitted(io::Error::new(
            io::ErrorKind::InvalidInput,
            "staging file must share its destination directory",
        )));
    }

    if mode == CommitMode::ReplaceExisting {
        let metadata =
            fs::symlink_metadata(destination).map_err(AtomicCommitError::NotCommitted)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(AtomicCommitError::NotCommitted(io::Error::new(
                io::ErrorKind::InvalidInput,
                "replacement destination must be a regular file",
            )));
        }
        preserve_replacement_permissions(source, &metadata)
            .map_err(AtomicCommitError::NotCommitted)?;
    }

    if mode != CommitMode::MoveNoReplace {
        sync_staged_file(source).map_err(AtomicCommitError::NotCommitted)?;
    }

    let committed = match mode {
        CommitMode::CreateNew | CommitMode::MoveNoReplace | CommitMode::MoveStagedNoReplace => {
            rename_no_replace(source, destination).map_err(AtomicCommitError::NotCommitted)
        }
        CommitMode::ReplaceExisting => {
            replace_existing_file(source, destination).map_err(classify_replace_failure)
        }
    };
    committed?;

    sync_commit_directories(source.parent(), destination.parent())
        .map_err(AtomicCommitError::CommitUnknown)
}

pub(crate) fn commit_staged_file_with_replace_retry(
    source: &Path,
    destination: &Path,
    mode: CommitMode,
    expected_staged: &[u8],
    revalidate: impl FnOnce() -> bool,
) -> Result<(), AtomicCommitError> {
    #[cfg(windows)]
    {
        commit_staged_file_with_replace_retry_using(
            source,
            destination,
            mode,
            expected_staged,
            revalidate,
            commit_staged_file,
            wait_for_replace_retry,
        )
    }
    #[cfg(not(windows))]
    {
        let _ = (expected_staged, revalidate);
        commit_staged_file(source, destination, mode)
    }
}

#[cfg(windows)]
fn commit_staged_file_with_replace_retry_using<C, W>(
    source: &Path,
    destination: &Path,
    mode: CommitMode,
    expected_staged: &[u8],
    revalidate: impl FnOnce() -> bool,
    mut commit: C,
    mut wait: W,
) -> Result<(), AtomicCommitError>
where
    C: FnMut(&Path, &Path, CommitMode) -> Result<(), AtomicCommitError>,
    W: FnMut(),
{
    let first = commit(source, destination, mode);
    if !is_replace_1175_unknown(&first, mode) {
        return first;
    }
    wait();
    if !staging_still_matches(source, expected_staged) || !revalidate() {
        return first;
    }
    match commit(source, destination, mode) {
        Ok(()) => Ok(()),
        Err(_) => first,
    }
}

#[cfg(windows)]
fn is_replace_1175_unknown(result: &Result<(), AtomicCommitError>, mode: CommitMode) -> bool {
    use windows_sys::Win32::Foundation::ERROR_UNABLE_TO_REMOVE_REPLACED;

    if mode != CommitMode::ReplaceExisting {
        return false;
    }
    let Err(AtomicCommitError::CommitUnknown(error)) = result else {
        return false;
    };
    error
        .raw_os_error()
        .and_then(|code| u32::try_from(code).ok())
        == Some(ERROR_UNABLE_TO_REMOVE_REPLACED)
}

#[cfg(windows)]
fn staging_still_matches(source: &Path, expected_staged: &[u8]) -> bool {
    let Ok(metadata) = fs::symlink_metadata(source) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return false;
    }
    let Ok(file) = OpenOptions::new().read(true).open(source) else {
        return false;
    };
    let mut staged = Vec::with_capacity(expected_staged.len().saturating_add(1));
    let mut bounded = file.take(expected_staged.len() as u64 + 1);
    match bounded.read_to_end(&mut staged) {
        Ok(_) => staged == expected_staged,
        Err(_) => false,
    }
}

#[cfg(windows)]
fn wait_for_replace_retry() {
    std::thread::sleep(Duration::from_millis(50));
}

pub(crate) fn remove_file_with_parent_sync(path: &Path) -> Result<(), AtomicCommitError> {
    remove_file_with_parent_sync_using(path, |parent| sync_commit_directories(None, Some(parent)))
}

fn remove_file_with_parent_sync_using(
    path: &Path,
    sync_parent: impl FnOnce(&Path) -> io::Result<()>,
) -> Result<(), AtomicCommitError> {
    let metadata = fs::symlink_metadata(path).map_err(AtomicCommitError::NotCommitted)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(AtomicCommitError::NotCommitted(io::Error::new(
            io::ErrorKind::InvalidInput,
            "delete target must be a regular file",
        )));
    }
    let parent = path.parent().ok_or_else(|| {
        AtomicCommitError::NotCommitted(io::Error::new(
            io::ErrorKind::InvalidInput,
            "delete target has no parent directory",
        ))
    })?;
    fs::remove_file(path).map_err(AtomicCommitError::NotCommitted)?;
    sync_parent(parent).map_err(AtomicCommitError::CommitUnknown)
}

#[cfg(test)]
#[path = "../tests/support/storage_remove_unit.rs"]
mod remove_file_tests;

#[cfg(all(test, windows))]
#[path = "../tests/unit/storage_replace_retry.rs"]
mod replace_retry_tests;

fn sync_staged_file(source: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        let metadata = fs::symlink_metadata(source)?;
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "staging source changed before durable sync",
            ));
        }
        let permissions = metadata.permissions();
        let was_readonly = permissions.readonly();
        if was_readonly {
            let mut writable_permissions = permissions.clone();
            #[expect(
                clippy::permissions_set_readonly_false)]
            writable_permissions.set_readonly(false);
            fs::set_permissions(source, writable_permissions)?;
        }

        let sync_result = OpenOptions::new()
            .write(true)
            .open(source)
            .and_then(|file| file.sync_all());
        if !was_readonly {
            return sync_result;
        }

        let restore_result = fs::set_permissions(source, permissions);
        match (sync_result, restore_result) {
            (Ok(()), Ok(())) => Ok(()),
            (Err(sync_error), Ok(())) => Err(sync_error),
            (Ok(()), Err(restore_error)) => Err(restore_error),
            (Err(sync_error), Err(restore_error)) => {
                Err(io::Error::other(StagedSyncAndRestoreError {
                    sync_error,
                    restore_error,
                }))
            }
        }
    }
    #[cfg(not(windows))]
    {
        File::open(source).and_then(|file| file.sync_all())
    }
}

#[cfg(windows)]
#[derive(Debug)]
struct StagedSyncAndRestoreError {
    sync_error: io::Error,
    restore_error: io::Error,
}

#[cfg(windows)]
impl std::fmt::Display for StagedSyncAndRestoreError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "staging flush failed ({:?}, {:?}) and read-only restoration failed ({:?}, {:?})",
            self.sync_error.kind(),
            self.sync_error.raw_os_error(),
            self.restore_error.kind(),
            self.restore_error.raw_os_error(),
        )
    }
}

#[cfg(windows)]
impl std::error::Error for StagedSyncAndRestoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.sync_error)
    }
}

fn preserve_replacement_permissions(source: &Path, destination: &fs::Metadata) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::set_permissions(source, destination.permissions())
    }
    #[cfg(windows)]
    {
        let _ = (source, destination);
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        fs::set_permissions(source, destination.permissions())
    }
}

fn sync_commit_directories(source: Option<&Path>, destination: Option<&Path>) -> io::Result<()> {
    #[cfg(unix)]
    {
        let mut directories = Vec::new();
        if let Some(source) = source {
            directories.push(source);
        }
        if let Some(destination) = destination
            && !directories.contains(&destination)
        {
            directories.push(destination);
        }
        for directory in directories {
            File::open(directory)?.sync_all()?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (source, destination);
    }
    Ok(())
}

fn classify_replace_failure(error: io::Error) -> AtomicCommitError {
    #[cfg(windows)]
    {
        AtomicCommitError::CommitUnknown(error)
    }
    #[cfg(not(windows))]
    {
        AtomicCommitError::NotCommitted(error)
    }
}

fn rename_no_replace(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};

        let source = windows_api_path(source)?;
        let destination = windows_api_path(destination)?;
        let result = unsafe {
            MoveFileExW(
                source.as_ptr(),
                destination.as_ptr(),
                MOVEFILE_WRITE_THROUGH,
            )
        };
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let source = CString::new(source.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        let destination = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                source.as_ptr(),
                libc::AT_FDCWD,
                destination.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let source = CString::new(source.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        let destination = CString::new(destination.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
        let result =
            unsafe { libc::renamex_np(source.as_ptr(), destination.as_ptr(), libc::RENAME_EXCL) };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        let _ = (source, destination);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "atomic no-replace rename is unavailable on this Unix target",
        ))
    }
}

fn replace_existing_file(source: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

        let destination = windows_api_path(destination)?;
        let source = windows_api_path(source)?;
        let result = unsafe {
            ReplaceFileW(
                destination.as_ptr(),
                source.as_ptr(),
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            )
        };
        if result == 0 {
            let error = io::Error::last_os_error();
            tracing::warn!(
                target: "dustterm_atomic_commit_diagnostic",
                event = "atomic_commit_failed",
                stage = "replace_file_w",
                mode = "replace_existing",
                error_kind = ?error.kind(),
                raw_os_error = error.raw_os_error(),
            );
            Err(error)
        } else {
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(source, destination)
    }
}

#[cfg(windows)]
pub(crate) fn windows_api_path(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;

    const SEPARATOR: u16 = b'\\' as u16;
    const EXTENDED_PREFIX: [u16; 4] = [b'\\' as u16, b'\\' as u16, b'?' as u16, SEPARATOR];

    let encoded_input = path.as_os_str().encode_wide().collect::<Vec<_>>();
    if encoded_input.contains(&0) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "path contains an embedded NUL",
        ));
    }
    let is_extended = encoded_input.starts_with(&EXTENDED_PREFIX);
    let absolute = if is_extended {
        if !path.is_absolute() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "extended path must be absolute",
            ));
        }
        path.to_path_buf()
    } else {
        std::path::absolute(path)?
    };
    let mut path_wide = absolute.as_os_str().encode_wide().collect::<Vec<_>>();
    if path_wide.contains(&0) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "path contains an embedded NUL",
        ));
    }
    for unit in &mut path_wide {
        if *unit == b'/' as u16 {
            *unit = SEPARATOR;
        }
    }

    if path_wide.starts_with(&EXTENDED_PREFIX) {
        let inner = &path_wide[EXTENDED_PREFIX.len()..];
        let is_drive_root = inner.len() >= 3
            && ((inner[0] >= b'A' as u16 && inner[0] <= b'Z' as u16)
                || (inner[0] >= b'a' as u16 && inner[0] <= b'z' as u16))
            && inner[1] == b':' as u16
            && inner[2] == SEPARATOR;
        let is_unc_marker = inner.len() >= 3
            && (inner[0] == b'U' as u16 || inner[0] == b'u' as u16)
            && (inner[1] == b'N' as u16 || inner[1] == b'n' as u16)
            && (inner[2] == b'C' as u16 || inner[2] == b'c' as u16);
        if is_unc_marker {
            if inner.get(3) != Some(&SEPARATOR) {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "extended UNC path requires a server and share",
                ));
            }
            let mut parts = inner[4..]
                .split(|unit| *unit == SEPARATOR)
                .filter(|part| !part.is_empty());
            if parts.next().is_none() || parts.next().is_none() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "extended UNC path requires a server and share",
                ));
            }
        } else if !is_drive_root && (inner.is_empty() || !inner.contains(&SEPARATOR)) {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "extended path has no rooted namespace",
            ));
        }
    } else if path_wide.starts_with(&[SEPARATOR, SEPARATOR, b'.' as u16, SEPARATOR]) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "device namespace paths are not file paths",
        ));
    } else if path_wide.starts_with(&[SEPARATOR, SEPARATOR]) {
        let unc_tail = &path_wide[2..];
        let mut parts = unc_tail
            .split(|unit| *unit == SEPARATOR)
            .filter(|part| !part.is_empty());
        if parts.next().is_none() || parts.next().is_none() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "UNC path requires a server and share",
            ));
        }
        let mut extended = EXTENDED_PREFIX.to_vec();
        extended.extend([b'U' as u16, b'N' as u16, b'C' as u16, SEPARATOR]);
        extended.extend_from_slice(unc_tail);
        path_wide = extended;
    } else if path_wide.len() < 3
        || !((path_wide[0] >= b'A' as u16 && path_wide[0] <= b'Z' as u16)
            || (path_wide[0] >= b'a' as u16 && path_wide[0] <= b'z' as u16))
        || path_wide[1] != b':' as u16
        || path_wide[2] != SEPARATOR
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "an absolute drive, UNC, or extended path is required",
        ));
    } else {
        let mut extended = EXTENDED_PREFIX.to_vec();
        extended.extend_from_slice(&path_wide);
        path_wide = extended;
    }

    path_wide.push(0);
    Ok(path_wide)
}

#[cfg(test)]
#[path = "../tests/support/storage_lock_probe_unit.rs"]
mod storage_lock_probe_unit;

#[cfg(all(test, windows))]
#[path = "../tests/support/storage_windows_path_unit.rs"]
mod storage_windows_path_unit;
