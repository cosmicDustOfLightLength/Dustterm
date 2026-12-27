//! Checks the paths and file lists of container copies.

use std::{
    fs,
    path::{Path, PathBuf},
};

use dustterm_domain::files::{ContainerRuntime, FileEndpoint, TransferKind};

use dustterm_application::{AppError, AppResult, operations::CommandExecutionTarget};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LocalManifest {
    pub root_name: String,
    pub entries: Vec<LocalManifestEntry>,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LocalManifestEntry {
    pub relative: Vec<String>,
    pub directory: bool,
    pub bytes: u64,
}

#[derive(Debug, Clone)]
pub(super) struct ContainerEndpoint<'a> {
    pub host_id: Option<&'a dustterm_domain::identity::HostId>,
    pub runtime: ContainerRuntime,
    pub container_id: &'a str,
    pub path: &'a dustterm_domain::files::RemotePath,
}

pub(super) fn container_endpoint(endpoint: &FileEndpoint) -> AppResult<ContainerEndpoint<'_>> {
    let FileEndpoint::Container {
        host_id,
        runtime,
        container_id,
        path,
    } = endpoint
    else {
        return Err(AppError::unsupported("Container transfers handle only container file endpoints"));
    };
    validate_container_id(container_id)?;
    if !path.as_str().starts_with('/')
        || path.as_str().len() > 4096
        || path.as_str().split('/').any(|segment| segment == "..")
    {
        return Err(AppError::invalid("The container transfer path must be a safe absolute path"));
    }
    Ok(ContainerEndpoint {
        host_id: host_id.as_ref(),
        runtime: *runtime,
        container_id,
        path,
    })
}

pub(super) fn runtime_program(runtime: ContainerRuntime) -> &'static str {
    match runtime {
        ContainerRuntime::Docker => "docker",
        ContainerRuntime::Podman => "podman",
    }
}

pub(super) fn validate_container_id(value: &str) -> AppResult<()> {
    let mut characters = value.chars();
    if !characters
        .next()
        .is_some_and(|character| character.is_ascii_alphanumeric())
        || value.len() > 128
        || !characters.all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '_' | '.' | '-')
        })
    {
        return Err(AppError::invalid("The container identifier format is invalid"));
    }
    Ok(())
}

pub(super) fn command_target(
    host_id: Option<&dustterm_domain::identity::HostId>,
) -> CommandExecutionTarget {
    host_id.map_or(CommandExecutionTarget::Local, |host| {
        CommandExecutionTarget::Host(host.clone())
    })
}

pub(super) fn collect_local_manifest(
    source: &Path,
    kind: TransferKind,
) -> AppResult<LocalManifest> {
    let metadata = fs::symlink_metadata(source)
        .map_err(|error| AppError::infrastructure_with_source("Reading the local transfer source failed", error))?;
    let root_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| AppError::invalid("The local transfer source needs an encodable file name"))?
        .to_owned();
    validate_archive_name(&root_name)?;
    let mut entries = Vec::new();
    let total_bytes;
    match (
        kind,
        metadata.file_type().is_file(),
        metadata.file_type().is_dir(),
        metadata.file_type().is_symlink(),
    ) {
        (TransferKind::File, true, _, false) => {
            total_bytes = metadata.len();
            entries.push(LocalManifestEntry {
                relative: Vec::new(),
                directory: false,
                bytes: metadata.len(),
            });
        }
        (TransferKind::Directory, _, true, false) => {
            let mut directory_bytes = 0_u64;
            collect_directory(source, Vec::new(), &mut entries, &mut directory_bytes)?;
            total_bytes = directory_bytes;
        }
        (_, _, _, true) => return Err(AppError::unsupported("Transfers do not follow or recreate symbolic links yet")),
        _ => return Err(AppError::invalid("The local source type does not match the transfer request")),
    }
    Ok(LocalManifest {
        root_name,
        entries,
        total_bytes,
    })
}

fn collect_directory(
    directory: &Path,
    relative: Vec<String>,
    entries: &mut Vec<LocalManifestEntry>,
    total_bytes: &mut u64,
) -> AppResult<()> {
    let metadata = fs::symlink_metadata(directory)
        .map_err(|error| AppError::infrastructure_with_source("Reading the local transfer directory failed", error))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(AppError::unsupported("Directory transfers accept only regular directories and files"));
    }
    entries.push(LocalManifestEntry {
        relative: relative.clone(),
        directory: true,
        bytes: 0,
    });
    let mut children = fs::read_dir(directory)
        .map_err(|error| AppError::infrastructure_with_source("Reading the local transfer directory failed", error))?
        .map(|entry| entry.map(|entry| (entry.file_name(), entry.path())))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| AppError::infrastructure_with_source("Reading the local directory entry failed", error))?;
    children.sort_by(|left, right| left.0.cmp(&right.0));
    for (name, path) in children {
        let name = name
            .to_str()
            .ok_or_else(|| AppError::unsupported("The local path contains a name that cannot be encoded"))?
            .to_owned();
        validate_archive_name(&name)?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| AppError::infrastructure_with_source("Reading the local directory entry failed", error))?;
        let mut child_relative = relative.clone();
        child_relative.push(name);
        if metadata.file_type().is_symlink() {
            return Err(AppError::unsupported("Directory transfers do not follow or recreate symbolic links yet"));
        }
        if metadata.is_dir() {
            collect_directory(&path, child_relative, entries, total_bytes)?;
        } else if metadata.is_file() {
            let opened = fs::File::open(&path)
                .and_then(|file| file.metadata())
                .map_err(|error| {
                    AppError::infrastructure_with_source("Opening the local transfer file failed", error)
                })?;
            if !opened.is_file() || opened.len() != metadata.len() {
                return Err(AppError::conflict("The local transfer file changed before it was read"));
            }
            *total_bytes = total_bytes.saturating_add(opened.len());
            entries.push(LocalManifestEntry {
                relative: child_relative,
                directory: false,
                bytes: opened.len(),
            });
        } else {
            return Err(AppError::unsupported("Directory transfers do not support devices, pipes or sockets"));
        }
    }
    Ok(())
}

pub(super) fn validate_archive_name(name: &str) -> AppResult<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return Err(AppError::invalid("The transfer object name is invalid"));
    }
    Ok(())
}

pub(super) fn remote_child(
    path: &dustterm_domain::files::RemotePath,
    name: &str,
) -> AppResult<dustterm_domain::files::RemotePath> {
    path.join_name(name)
        .map_err(|_| AppError::invalid("A container transfer path entry is invalid"))
}

pub(super) fn canonical_local_target(path: &Path) -> AppResult<PathBuf> {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| AppError::invalid("The local target must have an encodable file name"))?;
    validate_archive_name(name)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canonical_parent = fs::canonicalize(parent)
        .map_err(|error| AppError::infrastructure_with_source("Resolving the local target directory failed", error))?;
    let metadata = fs::symlink_metadata(&canonical_parent)
        .map_err(|error| AppError::infrastructure_with_source("Reading the local target directory failed", error))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(AppError::invalid("The parent path of the local target must be a regular directory"));
    }
    Ok(canonical_parent.join(name))
}

pub(super) fn renamed_local_candidate(path: &Path, index: u32) -> AppResult<PathBuf> {
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| AppError::invalid("The local target must have an encodable file name"))?;
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && !extension.is_empty() => {
            (stem, format!(".{extension}"))
        }
        _ => (name, String::new()),
    };
    let parent = path
        .parent()
        .ok_or_else(|| AppError::invalid("The local target has no parent directory"))?;
    Ok(parent.join(format!("{stem} ({index}){extension}")))
}

pub(super) fn renamed_remote_candidate(
    path: &dustterm_domain::files::RemotePath,
    index: u32,
) -> AppResult<dustterm_domain::files::RemotePath> {
    let name = path
        .as_str()
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .ok_or_else(|| AppError::invalid("The container target must have a file name"))?;
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() && !extension.is_empty() => {
            (stem, format!(".{extension}"))
        }
        _ => (name, String::new()),
    };
    let parent = path
        .parent()
        .ok_or_else(|| AppError::invalid("The container target has no parent directory"))?;
    remote_child(&parent, &format!("{stem} ({index}){extension}"))
}

pub(super) fn joined_remote_path(
    base: &dustterm_domain::files::RemotePath,
    archive_name: &str,
    relative: &[String],
) -> AppResult<dustterm_domain::files::RemotePath> {
    let mut path = remote_child(base, archive_name)?;
    for part in relative {
        path = remote_child(&path, part)?;
    }
    Ok(path)
}
