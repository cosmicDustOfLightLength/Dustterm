//! Opens the configuration folder.

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::Stdio,
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    configuration_directory::{ConfigurationDirectoryKind, ConfigurationDirectoryPort},
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug)]
pub struct SystemConfigurationDirectoryOpener {
    config_root: PathBuf,
}

impl SystemConfigurationDirectoryOpener {
    pub fn new(config_root: impl Into<PathBuf>) -> Self {
        Self {
            config_root: config_root.into(),
        }
    }
}

#[async_trait]
impl ConfigurationDirectoryPort for SystemConfigurationDirectoryOpener {
    async fn request_open(
        &self,
        kind: ConfigurationDirectoryKind,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The request to open the configuration folder was cancelled"));
        }

        let config_root = self.config_root.clone();
        let resolution_cancellation = cancellation.clone();
        let directory = tokio::task::spawn_blocking(move || {
            if resolution_cancellation.is_cancelled() {
                return Err(AppError::cancelled("The request to open the configuration folder was cancelled"));
            }

            resolve_configuration_directory(&config_root, kind)
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The configuration directory open task ended unexpectedly", source)
        })??;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The request to open the configuration folder was cancelled"));
        }
        spawn_directory_opener(&directory).await
    }

    async fn request_reveal_session_log(
        &self,
        file_name: String,
        cancellation: CancellationToken,
    ) -> AppResult<()> {
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Locating the recording file was cancelled"));
        }

        let config_root = self.config_root.clone();
        let resolution_cancellation = cancellation.clone();
        let file_path = tokio::task::spawn_blocking(move || {
            if resolution_cancellation.is_cancelled() {
                return Err(AppError::cancelled("Locating the recording file was cancelled"));
            }

            resolve_session_log_file(&config_root, &file_name)
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The recording file locate task ended unexpectedly", source)
        })??;
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("Locating the recording file was cancelled"));
        }
        spawn_file_revealer(&file_path).await
    }
}

fn resolve_configuration_directory(
    config_root: &Path,
    kind: ConfigurationDirectoryKind,
) -> AppResult<PathBuf> {
    let canonical_root = fs::canonicalize(config_root).map_err(|source| {
        AppError::infrastructure_with_source("Could not access the Dustterm configuration directory", source)
    })?;
    if kind == ConfigurationDirectoryKind::Root {
        let metadata = fs::symlink_metadata(&canonical_root).map_err(|source| {
            AppError::infrastructure_with_source("Could not check the Dustterm configuration directory", source)
        })?;
        if metadata.file_type().is_symlink() {
            return Err(AppError::invalid("The Dustterm configuration folder cannot be a symbolic link"));
        }
        if !metadata.is_dir() {
            return Err(AppError::invalid("The Dustterm configuration path is not a directory"));
        }
        return Ok(canonical_root);
    }

    let segments: &[&str] = match kind {
        ConfigurationDirectoryKind::Root => unreachable!(),
        ConfigurationDirectoryKind::Snippets => &["snippets"],
        ConfigurationDirectoryKind::SessionLogs => &["logs", "sessions"],
        ConfigurationDirectoryKind::Logs => &["logs"],
    };

    let mut current = canonical_root;
    for segment in segments {
        current = current.join(segment);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(AppError::invalid(match kind {
                    ConfigurationDirectoryKind::Snippets => "The snippet configuration directory cannot be a symbolic link",
                    ConfigurationDirectoryKind::SessionLogs => "The terminal recording directory cannot be a symbolic link",
                    ConfigurationDirectoryKind::Logs => "The log folder cannot be a symbolic link",
                    ConfigurationDirectoryKind::Root => "The Dustterm configuration folder cannot be a symbolic link",
                }));
            }
            Ok(_) => {
                return Err(AppError::invalid(match kind {
                    ConfigurationDirectoryKind::Snippets => "The snippet configuration path is not a directory",
                    ConfigurationDirectoryKind::SessionLogs => "The terminal recording path is not a directory",
                    ConfigurationDirectoryKind::Logs => "The log path is not a directory",
                    ConfigurationDirectoryKind::Root => "The Dustterm configuration path is not a directory",
                }));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => match fs::create_dir(&current)
            {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(source) => {
                    return Err(AppError::infrastructure_with_source(
                        if kind == ConfigurationDirectoryKind::Snippets {
                            "Could not create the snippet configuration directory"
                        } else {
                            "Could not create the terminal recording directory"
                        },
                        source,
                    ));
                }
            },
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    if kind == ConfigurationDirectoryKind::Snippets {
                        "Could not check the snippet configuration directory"
                    } else {
                        "Could not check the terminal recording directory"
                    },
                    source,
                ));
            }
        }
    }

    let canonical_directory = fs::canonicalize(&current).map_err(|source| {
        AppError::infrastructure_with_source(
            if kind == ConfigurationDirectoryKind::Snippets {
                "Could not resolve the snippet configuration directory"
            } else {
                "Could not resolve the terminal recording directory"
            },
            source,
        )
    })?;
    let metadata = fs::metadata(&canonical_directory).map_err(|source| {
        AppError::infrastructure_with_source(
            if kind == ConfigurationDirectoryKind::Snippets {
                "Could not check the snippet configuration directory"
            } else {
                "Could not check the terminal recording directory"
            },
            source,
        )
    })?;
    if canonical_directory != current || !metadata.is_dir() {
        return Err(AppError::invalid(
            if kind == ConfigurationDirectoryKind::Snippets {
                "The snippet configuration directory must be the real snippets directory under the configuration root"
            } else {
                "The terminal recording directory must be the real logs/sessions directory under the configuration root"
            },
        ));
    }
    Ok(canonical_directory)
}

fn resolve_session_log_file(config_root: &Path, file_name: &str) -> AppResult<PathBuf> {
    let mut components = Path::new(file_name).components();
    let valid_name = matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    ) && (file_name.ends_with(".log") || file_name.ends_with(".cast"));
    if !valid_name {
        return Err(AppError::invalid("The terminal recording file name is invalid"));
    }
    let directory =
        resolve_configuration_directory(config_root, ConfigurationDirectoryKind::SessionLogs)?;
    let candidate = directory.join(file_name);
    let metadata = fs::symlink_metadata(&candidate).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            AppError::not_found("The terminal recording does not exist")
        } else {
            AppError::infrastructure_with_source("Could not check the terminal recording", error)
        }
    })?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(AppError::invalid("The target is not a valid terminal recording"));
    }
    let canonical = fs::canonicalize(&candidate)
        .map_err(|source| AppError::infrastructure_with_source("Could not resolve the terminal recording", source))?;
    if canonical.parent() != Some(directory.as_path()) {
        return Err(AppError::invalid("The terminal recording is outside the allowed directory"));
    }
    Ok(canonical)
}

async fn spawn_directory_opener(directory: &Path) -> AppResult<()> {
    let invocation = opener_invocation(directory)?;
    spawn_opener_invocation(invocation).await
}

async fn spawn_file_revealer(file_path: &Path) -> AppResult<()> {
    let invocation = reveal_file_invocation(file_path)?;
    spawn_opener_invocation(invocation).await
}

async fn spawn_opener_invocation(invocation: OpenerInvocation) -> AppResult<()> {
    let mut child = tokio::process::Command::new(&invocation.program)
        .args(&invocation.arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|source| {
            AppError::infrastructure_with_source("The operating system did not accept the request to open the directory", source)
        })?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

fn opener_invocation(directory: &Path) -> AppResult<OpenerInvocation> {
    let program = if cfg!(windows) {
        OsString::from("explorer.exe")
    } else if cfg!(target_os = "macos") {
        OsString::from("open")
    } else if cfg!(target_os = "linux") {
        OsString::from("xdg-open")
    } else {
        return Err(AppError::unsupported(
            "This platform has no file manager adapter for the configuration folder",
        ));
    };
    Ok(OpenerInvocation {
        program,
        arguments: vec![normalize_explorer_path(directory)],
    })
}

fn reveal_file_invocation(file_path: &Path) -> AppResult<OpenerInvocation> {
    if cfg!(windows) {
        let mut arg = OsString::from("/select,");
        arg.push(normalize_explorer_path(file_path));
        Ok(OpenerInvocation {
            program: OsString::from("explorer.exe"),
            arguments: vec![arg],
        })
    } else if cfg!(target_os = "macos") {
        Ok(OpenerInvocation {
            program: OsString::from("open"),
            arguments: vec![OsString::from("-R"), file_path.as_os_str().to_owned()],
        })
    } else if cfg!(target_os = "linux") {
        let parent = file_path.parent().unwrap_or(file_path);
        Ok(OpenerInvocation {
            program: OsString::from("xdg-open"),
            arguments: vec![parent.as_os_str().to_owned()],
        })
    } else {
        Err(AppError::unsupported(
            "This platform has no adapter to show recordings in the file manager",
        ))
    }
}

fn normalize_explorer_path(path: &Path) -> OsString {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return OsString::from(stripped);
        }
    }
    path.as_os_str().to_owned()
}

struct OpenerInvocation {
    program: OsString,
    arguments: Vec<OsString>,
}

#[cfg(test)]
#[path = "../../tests/unit/configuration_directory.rs"]
mod tests;
