//! Chooses the data folder of release and development builds; pre-releases do not use the normal
//! one.

use std::{
    env,
    error::Error,
    ffi::OsString,
    fmt,
    path::{Component, Path, PathBuf},
};

#[cfg(windows)]
use std::ffi::OsStr;

pub(crate) const CONFIG_ROOT_ENV: &str = "DUSTTERM_CONFIG_ROOT";
/// The portable version keeps its data in this folder next to the program.
const PORTABLE_FOLDER: &str = "dustterm-data";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigRoot(PathBuf);

impl ConfigRoot {
    pub fn resolve() -> Result<Self, ConfigRootError> {
        let override_path = chosen_root();
        let formal_build = Self::uses_formal_default();
        let home = override_path.is_none().then(|| {
            if formal_build {
                dirs::home_dir()
            } else {
                development_home_dir()
            }
        });
        let path = resolve_from_inputs(override_path, home.flatten(), formal_build)?;
        Ok(Self(path))
    }

    #[allow(dead_code)]
    pub(crate) fn default_root() -> Result<PathBuf, ConfigRootError> {
        let formal_build = Self::uses_formal_default();
        let home = if formal_build {
            dirs::home_dir()
        } else {
            development_home_dir()
        };
        resolve_from_inputs(None, home, formal_build)
    }

    /// True when the data folder comes from the environment or from the portable version.
    pub(crate) fn is_chosen() -> bool {
        chosen_root().is_some()
    }

    /// True for the portable version, also when the environment points to other data.
    #[allow(dead_code)] // Only the desktop program updates itself.
    pub(crate) fn is_portable() -> bool {
        env::current_exe().is_ok_and(|program| portable_root(&program).is_some())
    }

    /// Data folders of Kerminal to copy on the first start; empty when the folder was chosen by hand.
    #[allow(dead_code)] // Only the desktop program imports data.
    pub(crate) fn kerminal_roots() -> Vec<PathBuf> {
        if chosen_root().is_some() {
            return Vec::new();
        }
        let (home, names) = if Self::uses_formal_default() {
            (dirs::home_dir(), [".kerminal", ".kerminal-gpui"])
        } else {
            (development_home_dir(), [".kerminal-gpui", ".kerminal"])
        };
        home.map(|home| names.map(|name| home.join(name)).to_vec())
            .unwrap_or_default()
    }

    pub(crate) const fn uses_formal_default() -> bool {
        !cfg!(debug_assertions) && env!("CARGO_PKG_VERSION_PRE").is_empty()
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }

    #[allow(dead_code)]
    pub(crate) fn from_path(path: PathBuf) -> Self {
        Self(path)
    }

    pub(crate) fn points_to_formal_default(path: &Path) -> bool {
        points_to_formal_default_from_inputs(path, dirs::home_dir(), env::current_dir().ok())
    }

    #[allow(dead_code)]
    pub(crate) fn points_to_default(path: &Path) -> bool {
        let current_dir = env::current_dir().ok();
        points_to_named_default(path, dirs::home_dir(), current_dir.as_deref(), ".dustterm")
            || points_to_named_default(
                path,
                if Self::uses_formal_default() {
                    dirs::home_dir()
                } else {
                    development_home_dir()
                },
                current_dir.as_deref(),
                ".dustterm-dev",
            )
    }
}

/// The environment variable wins, then the portable folder next to the program.
fn chosen_root() -> Option<OsString> {
    env::var_os(CONFIG_ROOT_ENV).or_else(|| {
        portable_root(&env::current_exe().ok()?).map(PathBuf::into_os_string)
    })
}

/// The folder has to exist already: the installed program never turns portable by itself.
fn portable_root(program: &Path) -> Option<PathBuf> {
    let folder = program.parent()?.join(PORTABLE_FOLDER);
    folder.is_dir().then_some(folder)
}

fn resolve_from_inputs(
    override_path: Option<OsString>,
    home_dir: Option<PathBuf>,
    formal_build: bool,
) -> Result<PathBuf, ConfigRootError> {
    if let Some(path) = override_path {
        if path.is_empty() {
            return Err(ConfigRootError::EmptyOverride);
        }
        return Ok(PathBuf::from(path));
    }

    if formal_build {
        formal_default_root(home_dir)
    } else {
        home_dir
            .map(|home| home.join(".dustterm-dev"))
            .ok_or(ConfigRootError::HomeDirectoryUnavailable)
    }
}

fn formal_default_root(home_dir: Option<PathBuf>) -> Result<PathBuf, ConfigRootError> {
    home_dir
        .map(|home| home.join(".dustterm"))
        .ok_or(ConfigRootError::HomeDirectoryUnavailable)
}

fn points_to_formal_default_from_inputs(
    path: &Path,
    home_dir: Option<PathBuf>,
    current_dir: Option<PathBuf>,
) -> bool {
    let Ok(formal_root) = formal_default_root(home_dir) else {
        return true;
    };
    if !formal_root.is_absolute() {
        return true;
    }
    let Some(path) = resolved_path_identity(path, current_dir.as_deref()) else {
        return true;
    };
    let Some(formal_root) = resolved_path_identity(&formal_root, current_dir.as_deref()) else {
        return true;
    };
    paths_may_match_formal_root(&path, &formal_root)
}

#[allow(dead_code)]
fn points_to_named_default(
    path: &Path,
    home_dir: Option<PathBuf>,
    current_dir: Option<&Path>,
    directory_name: &str,
) -> bool {
    let Some(home_dir) = home_dir else {
        return false;
    };
    let default_root = home_dir.join(directory_name);
    if !default_root.is_absolute() {
        return false;
    }
    let Some(path) = resolved_path_identity(path, current_dir) else {
        return false;
    };
    let Some(default_root) = resolved_path_identity(&default_root, current_dir) else {
        return false;
    };
    paths_strictly_match_default(&path, &default_root)
}

pub(crate) fn resolved_path_identity(path: &Path, current_dir: Option<&Path>) -> Option<PathBuf> {
    #[cfg(windows)]
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && !matches!(
            prefix.kind(),
            std::path::Prefix::Disk(_)
                | std::path::Prefix::VerbatimDisk(_)
                | std::path::Prefix::UNC(_, _)
                | std::path::Prefix::VerbatimUNC(_, _)
        )
    {
        return None;
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        #[cfg(windows)]
        if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
            return None;
        }
        let current_dir = current_dir.filter(|directory| directory.is_absolute())?;
        current_dir.join(path)
    };

    let mut resolved = PathBuf::new();
    let mut unresolved_suffix = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) => {
                resolved.push(component.as_os_str());
            }
            Component::RootDir => {
                resolved.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if !unresolved_suffix.pop() {
                    resolved.pop();
                }
            }
            Component::Normal(name) if !unresolved_suffix.as_os_str().is_empty() => {
                unresolved_suffix.push(name);
            }
            Component::Normal(name) => {
                let candidate = resolved.join(name);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(_) => {
                        resolved = std::fs::canonicalize(candidate).ok()?;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        unresolved_suffix.push(name);
                    }
                    Err(_) => return None,
                }
            }
        }
    }

    if !unresolved_suffix.as_os_str().is_empty() {
        resolved.push(unresolved_suffix);
    }
    Some(normalize_path(&resolved))
}

#[allow(dead_code)]
pub(crate) fn resolved_instance_identity(
    path: &Path,
    current_dir: Option<&Path>,
) -> Option<PathBuf> {
    let resolved = resolved_path_identity(path, current_dir)?;
    #[cfg(windows)]
    let resolved = match normalize_windows_instance_identity(&resolved) {
        Some(identity) => identity,
        None => normalize_instance_prefix(resolved),
    };
    Some(resolved)
}

#[allow(dead_code)]
pub(crate) fn normalize_instance_identity(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        normalize_instance_prefix(path)
    }
    #[cfg(not(windows))]
    {
        normalize_path(&path)
    }
}

#[allow(dead_code)]
#[cfg(windows)]
fn normalize_windows_instance_identity(path: &Path) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    let mut identity = PathBuf::new();
    let mut missing_case_sensitive = None;

    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                if missing_case_sensitive.is_some() {
                    return None;
                }
                current.push(component.as_os_str());
                identity.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => return None,
            Component::Normal(name) => {
                if let Some(case_sensitive) = missing_case_sensitive {
                    identity.push(identity_component(name, case_sensitive));
                    continue;
                }
                let candidate = current.join(name);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(_) => {
                        let canonical = std::fs::canonicalize(&candidate).ok()?;
                        if canonical.parent().map(normalize_path) != Some(normalize_path(&current))
                        {
                            return None;
                        }
                        let case_sensitive = directory_case_sensitive(&current).unwrap_or(true);
                        let actual_name = canonical.file_name()?;
                        identity.push(identity_component(actual_name, case_sensitive));
                        current = canonical;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        let case_sensitive = directory_case_sensitive(&current).unwrap_or(true);
                        missing_case_sensitive = Some(case_sensitive);
                        identity.push(identity_component(name, case_sensitive));
                    }
                    Err(_) => return None,
                }
            }
        }
    }
    Some(normalize_instance_prefix(identity))
}

#[allow(dead_code)]
#[cfg(windows)]
fn directory_case_sensitive(path: &Path) -> Option<bool> {
    use std::{
        mem::size_of,
        os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    };
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_CASE_SENSITIVE_INFO, FILE_FLAG_BACKUP_SEMANTICS, FileCaseSensitiveInfo,
        GetFileInformationByHandleEx,
    };

    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let mut info = FILE_CASE_SENSITIVE_INFO::default();
    // SAFETY: `info` is writable and has the right length, and `file` stays open during the call.
    let result = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileCaseSensitiveInfo,
            (&mut info as *mut FILE_CASE_SENSITIVE_INFO).cast(),
            size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
        )
    };
    (result != 0).then_some(info.Flags != 0)
}

#[allow(dead_code)]
#[cfg(windows)]
fn identity_component(component: &OsStr, case_sensitive: bool) -> OsString {
    if case_sensitive {
        return component.to_os_string();
    }
    if let Some(value) = component.to_str().filter(|value| value.is_ascii()) {
        return OsString::from(value.to_ascii_uppercase());
    }
    windows_case_key(component).unwrap_or_else(|| component.to_os_string())
}

#[allow(dead_code)]
#[cfg(windows)]
fn windows_case_key(component: &OsStr) -> Option<OsString> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Globalization::{CSTR_EQUAL, CompareStringOrdinal};

    let source: Vec<u16> = component.encode_wide().collect();
    let mapped = component.to_str()?.to_uppercase();
    let mapped_wide: Vec<u16> = mapped.encode_utf16().collect();
    if source.is_empty()
        || source.contains(&0)
        || mapped_wide.is_empty()
        || mapped_wide.contains(&0)
    {
        return None;
    }
    let source_len = i32::try_from(source.len()).ok()?;
    let mapped_len = i32::try_from(mapped_wide.len()).ok()?;
    // SAFETY: Both UTF-16 buffers stay valid during the call; the lengths are explicit.
    let comparison = unsafe {
        CompareStringOrdinal(
            source.as_ptr(),
            source_len,
            mapped_wide.as_ptr(),
            mapped_len,
            1,
        )
    };
    (comparison == CSTR_EQUAL).then(|| OsString::from(mapped))
}

#[allow(dead_code)]
#[cfg(windows)]
fn normalize_instance_prefix(path: PathBuf) -> PathBuf {
    let normalized = normalize_path(&path);
    let mut identity = PathBuf::new();
    for component in normalized.components() {
        match component {
            Component::Prefix(prefix) => match prefix.kind() {
                std::path::Prefix::Disk(drive) => {
                    identity.push(format!("{}:", char::from(drive).to_ascii_uppercase()));
                }
                std::path::Prefix::UNC(server, share) => {
                    let mut unc = OsString::from(r"\\");
                    unc.push(identity_component(server, false));
                    unc.push(r"\");
                    unc.push(identity_component(share, false));
                    identity.push(unc);
                }
                _ => identity.push(prefix.as_os_str()),
            },
            other => identity.push(other.as_os_str()),
        }
    }
    identity
}

#[allow(dead_code)]
pub(crate) fn paths_match(left: &Path, right: &Path) -> bool {
    let current_dir = env::current_dir().ok();
    let Some(left) = resolved_path_identity(left, current_dir.as_deref()) else {
        return false;
    };
    let Some(right) = resolved_path_identity(right, current_dir.as_deref()) else {
        return false;
    };
    paths_strictly_match_default(&left, &right)
}

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            #[cfg(windows)]
            Component::Prefix(prefix) => match prefix.kind() {
                std::path::Prefix::VerbatimDisk(drive) => {
                    normalized.push(format!("{}:", char::from(drive)));
                }
                std::path::Prefix::VerbatimUNC(server, share) => {
                    let mut unc = OsString::from(r"\\");
                    unc.push(server);
                    unc.push(r"\");
                    unc.push(share);
                    normalized.push(unc);
                }
                _ => normalized.push(prefix.as_os_str()),
            },
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

#[cfg(windows)]
fn paths_may_match_formal_root(left: &Path, right: &Path) -> bool {
    let left: Vec<_> = left.components().collect();
    let right: Vec<_> = right.components().collect();
    if left.len() != right.len() {
        return false;
    }
    for (left, right) in left.into_iter().zip(right) {
        let left = left.as_os_str().as_encoded_bytes();
        let right = right.as_os_str().as_encoded_bytes();
        if left == right || left.eq_ignore_ascii_case(right) {
            continue;
        }
        if left.is_ascii() && right.is_ascii() {
            return false;
        }
    }
    true
}

#[cfg(not(windows))]
fn paths_may_match_formal_root(left: &Path, right: &Path) -> bool {
    left == right
}

#[cfg(windows)]
fn paths_strictly_match_default(left: &Path, right: &Path) -> bool {
    let left: Vec<_> = left.components().collect();
    let right: Vec<_> = right.components().collect();
    if left.len() != right.len() {
        return false;
    }
    left.into_iter().zip(right).all(|(left, right)| {
        let left = left.as_os_str().as_encoded_bytes();
        let right = right.as_os_str().as_encoded_bytes();
        left == right || (left.is_ascii() && right.is_ascii() && left.eq_ignore_ascii_case(right))
    })
}

#[cfg(not(windows))]
fn paths_strictly_match_default(left: &Path, right: &Path) -> bool {
    left == right
}

fn development_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let key = "USERPROFILE";
    #[cfg(not(windows))]
    let key = "HOME";

    env::var_os(key).map(PathBuf::from)
}

#[derive(Debug)]
pub enum ConfigRootError {
    EmptyOverride,
    HomeDirectoryUnavailable,
}

impl fmt::Display for ConfigRootError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyOverride => formatter.write_str("DUSTTERM_CONFIG_ROOT cannot be empty"),
            Self::HomeDirectoryUnavailable => {
                formatter.write_str("user home directory is unavailable")
            }
        }
    }
}

impl Error for ConfigRootError {}

#[cfg(test)]
#[path = "../tests/support/config_root_unit.rs"]
mod tests;
