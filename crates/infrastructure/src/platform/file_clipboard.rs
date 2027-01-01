//! Puts downloaded files on the system clipboard.

use std::{
    fs::{self, OpenOptions},
    io,
    path::{Path, PathBuf},
};

#[cfg(windows)]
use std::time::Duration;

use async_trait::async_trait;
use dustterm_application::{AppError, AppResult, files::clipboard_download::FileClipboardPort};
use dustterm_domain::files::TransferKind;

pub struct SystemFileClipboard {
    downloads_directory: PathBuf,
}

impl SystemFileClipboard {
    pub fn new() -> AppResult<Self> {
        let downloads_directory = dirs::download_dir()
            .or_else(|| dirs::home_dir().map(|home| home.join("Downloads")))
            .ok_or_else(|| AppError::infrastructure("Could not find the system download directory"))?;
        if !downloads_directory.is_absolute() {
            return Err(AppError::invalid("The system download directory must be an absolute path"));
        }
        Ok(Self {
            downloads_directory,
        })
    }
}

#[async_trait]
impl FileClipboardPort for SystemFileClipboard {
    async fn reserve_download_target(
        &self,
        name: String,
        kind: TransferKind,
    ) -> AppResult<PathBuf> {
        self.ensure_supported()?;
        let directory = self.downloads_directory.clone();
        tokio::task::spawn_blocking(move || reserve_unique_download_path(&directory, &name, kind))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The clipboard download target creation task failed", source)
            })?
    }

    async fn publish_files(&self, paths: Vec<PathBuf>) -> AppResult<()> {
        self.ensure_supported()?;
        let expected_directory = self.downloads_directory.clone();
        tokio::task::spawn_blocking(move || {
            validate_clipboard_paths(&expected_directory, &paths)?;
            #[cfg(windows)]
            {
                write_windows_file_clipboard(&paths)
            }
            #[cfg(not(windows))]
            {
                Err(unsupported_clipboard("write"))
            }
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The system file clipboard write task failed", source)
        })?
    }

    async fn remove_download_target(&self, path: PathBuf, kind: TransferKind) -> AppResult<()> {
        let directory = self.downloads_directory.clone();
        tokio::task::spawn_blocking(move || remove_download_target(&directory, &path, kind))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The clipboard download target cleanup task failed", source)
            })?
    }

    fn ensure_supported(&self) -> AppResult<()> {
        #[cfg(windows)]
        {
            Ok(())
        }
        #[cfg(not(windows))]
        {
            Err(unsupported_clipboard("write"))
        }
    }
}

fn reserve_unique_download_path(
    downloads_directory: &Path,
    remote_name: &str,
    kind: TransferKind,
) -> AppResult<PathBuf> {
    let fallback = match kind {
        TransferKind::File => "remote-file",
        TransferKind::Directory => "remote-directory",
    };
    let name = safe_local_entry_name(remote_name, fallback);
    fs::create_dir_all(downloads_directory)
        .map_err(|source| AppError::infrastructure_with_source("Creating the system download directory failed", source))?;

    let initial = downloads_directory.join(&name);
    if reserve_local_path(&initial, kind)? {
        return Ok(initial);
    }

    let (stem, extension) = split_local_file_name(&name);
    for index in 2..1000 {
        let candidate = downloads_directory.join(format!("{stem} ({index}){extension}"));
        if reserve_local_path(&candidate, kind)? {
            return Ok(candidate);
        }
    }

    loop {
        let candidate =
            downloads_directory.join(format!("{stem}-{}{extension}", uuid::Uuid::new_v4()));
        if reserve_local_path(&candidate, kind)? {
            return Ok(candidate);
        }
    }
}

fn remove_download_target(
    downloads_directory: &Path,
    path: &Path,
    _kind: TransferKind,
) -> AppResult<()> {
    if path.parent() != Some(downloads_directory) || path.file_name().is_none() {
        return Err(AppError::invalid("The clipboard download target is not in the system download directory"));
    }
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Reading the clipboard download target failed",
                source,
            ));
        }
    };
    let result = if metadata.file_type().is_symlink() || metadata.is_file() {
        fs::remove_file(path)
    } else if metadata.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    result.map_err(|source| AppError::infrastructure_with_source("Deleting the clipboard download target failed", source))
}

fn safe_local_entry_name(name: &str, fallback: &str) -> String {
    let candidate = name
        .trim()
        .trim_matches(|ch| matches!(ch, '/' | '\\'))
        .chars()
        .map(|ch| {
            if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            {
                '_'
            } else {
                ch
            }
        })
        .collect::<String>();
    let candidate = candidate.trim().trim_matches('.').to_owned();
    if candidate.is_empty() || candidate == ".." {
        fallback.to_owned()
    } else {
        candidate
    }
}

fn split_local_file_name(file_name: &str) -> (String, String) {
    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or(file_name)
        .to_owned();
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| format!(".{value}"))
        .unwrap_or_default();
    (stem, extension)
}

fn reserve_local_path(path: &Path, kind: TransferKind) -> AppResult<bool> {
    let result = match kind {
        TransferKind::File => OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map(|_| ()),
        TransferKind::Directory => fs::create_dir(path),
    };
    match result {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(source) => Err(AppError::infrastructure_with_source(
            "Reserving the clipboard download target failed",
            source,
        )),
    }
}

fn validate_clipboard_paths(downloads_directory: &Path, paths: &[PathBuf]) -> AppResult<()> {
    if paths.is_empty() {
        return Err(AppError::invalid("A system file clipboard path cannot be empty"));
    }
    for path in paths {
        if !path.is_absolute() || path.parent() != Some(downloads_directory) {
            return Err(AppError::invalid("The clipboard path is not in the system download directory"));
        }
        let metadata = fs::symlink_metadata(path).map_err(|source| {
            AppError::infrastructure_with_source("Reading the clipboard download result failed", source)
        })?;
        if metadata.file_type().is_symlink() || (!metadata.is_file() && !metadata.is_dir()) {
            return Err(AppError::unsupported("The system file clipboard supports only local files or directories"));
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn unsupported_clipboard(action: &str) -> AppError {
    AppError::unsupported(if action == "write" {
        "This platform does not support writing the system file clipboard yet"
    } else {
        "This platform does not support the system file clipboard yet"
    })
}

#[cfg(windows)]
const CF_HDROP: u32 = 15;

#[cfg(windows)]
#[repr(C)]
struct DropFiles {
    p_files: u32,
    point: windows_sys::Win32::Foundation::POINT,
    f_nc: i32,
    f_wide: i32,
}

#[cfg(windows)]
pub(super) struct OpenClipboardGuard {
    owner: windows_sys::Win32::Foundation::HWND,
}

#[cfg(windows)]
impl OpenClipboardGuard {
    pub(super) fn open() -> AppResult<Self> {
        use windows_sys::Win32::{
            Foundation::HWND,
            System::DataExchange::OpenClipboard,
            UI::WindowsAndMessaging::{CreateWindowExW, WS_POPUP},
        };

        const STATIC_CLASS: [u16; 7] = [83, 84, 65, 84, 73, 67, 0];
        const EMPTY_TITLE: [u16; 1] = [0];
        // SAFETY: the class and the title end with zero; the other pointers may be null.
        let owner: HWND = unsafe {
            CreateWindowExW(
                0,
                STATIC_CLASS.as_ptr(),
                EMPTY_TITLE.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        if owner.is_null() {
            return Err(AppError::infrastructure_with_source(
                "Creating the system clipboard owner window failed",
                io::Error::last_os_error(),
            ));
        }

        for _ in 0..40 {
            // SAFETY: `owner` is the window created above.
            if unsafe { OpenClipboard(owner) } != 0 {
                return Ok(Self { owner });
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        // SAFETY: `owner` was created above on this thread and nobody has it yet.
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(owner);
        }
        Err(AppError::infrastructure_with_source(
            "Another program is using the system clipboard",
            io::Error::last_os_error(),
        ))
    }
}

#[cfg(windows)]
impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: this guard opened the clipboard and owns the window, on this thread.
        unsafe {
            windows_sys::Win32::System::DataExchange::CloseClipboard();
            windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow(self.owner);
        }
    }
}

#[cfg(windows)]
fn dropfiles_payload(paths: &[PathBuf]) -> AppResult<Vec<u8>> {
    use std::{mem::size_of, os::windows::ffi::OsStrExt};
    use windows_sys::Win32::Foundation::POINT;

    let header = DropFiles {
        p_files: size_of::<DropFiles>() as u32,
        point: POINT { x: 0, y: 0 },
        f_nc: 0,
        f_wide: 1,
    };
    let mut payload = Vec::new();
    // SAFETY: `DropFiles` holds only numbers without gaps, and the slice is as long as `header`.
    let header_bytes = unsafe {
        std::slice::from_raw_parts(
            (&header as *const DropFiles).cast::<u8>(),
            size_of::<DropFiles>(),
        )
    };
    payload.extend_from_slice(header_bytes);
    for path in paths {
        let encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
        if encoded.is_empty() || encoded.contains(&0) {
            return Err(AppError::invalid("A system clipboard path is invalid"));
        }
        for unit in encoded.into_iter().chain(std::iter::once(0)) {
            payload.extend_from_slice(&unit.to_le_bytes());
        }
    }
    payload.extend_from_slice(&0u16.to_le_bytes());
    Ok(payload)
}

#[cfg(windows)]
pub(super) fn write_windows_file_clipboard(paths: &[PathBuf]) -> AppResult<()> {
    use windows_sys::Win32::{
        Foundation::GlobalFree,
        System::{
            DataExchange::{EmptyClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    };

    let payload = dropfiles_payload(paths)?;
    // SAFETY: only a size is passed; null is checked below.
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, payload.len()) };
    if memory.is_null() {
        return Err(AppError::infrastructure_with_source(
            "Allocating system clipboard memory failed",
            io::Error::last_os_error(),
        ));
    }
    // SAFETY: `memory` was allocated above and is not freed yet.
    let locked = unsafe { GlobalLock(memory) };
    if locked.is_null() {
        let source = io::Error::last_os_error();
        // SAFETY: the clipboard has not taken `memory`, so it is still ours, and it is not used after this.
        unsafe { GlobalFree(memory) };
        return Err(AppError::infrastructure_with_source(
            "Locking the system clipboard memory failed",
            source,
        ));
    }
    // SAFETY: the locked block was allocated with the length of `payload`.
    unsafe {
        std::ptr::copy_nonoverlapping(payload.as_ptr(), locked.cast::<u8>(), payload.len());
        GlobalUnlock(memory);
    }

    let _clipboard = match OpenClipboardGuard::open() {
        Ok(clipboard) => clipboard,
        Err(error) => {
            // SAFETY: the clipboard has not taken `memory`, so it is still ours, and it is not used after this.
            unsafe { GlobalFree(memory) };
            return Err(error);
        }
    };
    // SAFETY: the guard above has the clipboard open.
    if unsafe { EmptyClipboard() } == 0 {
        let source = io::Error::last_os_error();
        // SAFETY: the clipboard has not taken `memory`, so it is still ours, and it is not used after this.
        unsafe { GlobalFree(memory) };
        return Err(AppError::infrastructure_with_source(
            "Clearing the old system clipboard failed",
            source,
        ));
    }
    // SAFETY: the clipboard is open; if it takes `memory`, this function does not touch it again.
    if unsafe { SetClipboardData(CF_HDROP, memory) }.is_null() {
        let source = io::Error::last_os_error();
        // SAFETY: the clipboard has not taken `memory`, so it is still ours, and it is not used after this.
        unsafe { GlobalFree(memory) };
        return Err(AppError::infrastructure_with_source(
            "Writing the system file clipboard failed",
            source,
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/platform_file_clipboard.rs"]
mod tests;
