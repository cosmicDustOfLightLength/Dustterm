//! Builds a limited, checkable list of a folder for dragging files out on Windows.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use dustterm_domain::files::{FileEndpoint, FileEntry, FileEntryKind, TransferKind};
use tokio_util::sync::CancellationToken;

use crate::{
    AppError, AppResult,
    files::{FileService, drag_out::DragOutSource},
};

const MAX_RELATIVE_PATH_UNITS: usize = 259;
const MAX_COMPONENT_UNITS: usize = 255;
const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 64;

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DragManifest {
    pub entries: Vec<DragManifestEntry>,
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DragManifestEntry {
    pub source: FileEndpoint,
    pub relative_path: String,
    pub kind: TransferKind,
    pub size: Option<u64>,
    pub root_index: usize,
}

impl DragManifest {
    pub fn new(entries: Vec<DragManifestEntry>) -> Self {
        Self { entries }
    }
}

impl DragManifestEntry {
    pub fn new(
        source: FileEndpoint,
        relative_path: String,
        kind: TransferKind,
        size: Option<u64>,
        root_index: usize,
    ) -> Self {
        Self {
            source,
            relative_path,
            kind,
            size,
            root_index,
        }
    }
}

pub async fn build_drag_manifest(
    files: FileService,
    cancellation: CancellationToken,
    roots: Vec<DragOutSource>,
) -> AppResult<DragManifest> {
    if roots.is_empty() {
        return Err(AppError::invalid("There is no file or directory to drag out"));
    }
    if roots.len() > MAX_ENTRIES {
        return Err(AppError::invalid("The drag-out exceeds the limit of 10000 items"));
    }

    let mut entries = Vec::new();
    let mut uppercase_targets = HashSet::new();
    let mut lowercase_targets = HashSet::new();
    let mut parent_listings: HashMap<FileEndpoint, HashMap<FileEndpoint, FileEntry>> =
        HashMap::new();
    for (root_index, root) in roots.into_iter().enumerate() {
        ensure_active(&cancellation)?;
        validate_component(&root.name)?;
        let parent = parent_endpoint(&root.endpoint)?;
        if child_endpoint(&parent, &root.name)? != root.endpoint {
            return Err(AppError::conflict("The drag-out source name does not match its path; refresh and try again"));
        }
        if !parent_listings.contains_key(&parent) {
            let listing = read_verified_directory(&files, &cancellation, parent.clone()).await?;
            let mut index = HashMap::with_capacity(listing.len());
            for entry in listing {
                ensure_active(&cancellation)?;
                if index.insert(entry.endpoint.clone(), entry).is_some() {
                    return Err(AppError::conflict("The drag-out source directory contains duplicates; refresh and try again"));
                }
            }
            parent_listings.insert(parent.clone(), index);
        }
        let listing = parent_listings
            .get(&parent)
            .ok_or_else(|| AppError::infrastructure("The drag-out source directory snapshot is unavailable"))?;
        let root_entry = listing
            .get(&root.endpoint)
            .filter(|entry| entry.name == root.name)
            .cloned()
            .ok_or_else(|| AppError::not_found("The drag-out source no longer exists; refresh and try again"))?;
        if entry_kind(&root_entry)? != root.kind {
            return Err(AppError::conflict("The drag-out source type changed; refresh and try again"));
        }

        let mut pending = vec![(root_entry, root.name, 1_usize)];
        while let Some((entry, relative_path, depth)) = pending.pop() {
            ensure_active(&cancellation)?;
            if depth > MAX_DEPTH {
                return Err(AppError::invalid("The drag-out directory is more than 64 levels deep"));
            }
            if relative_path.encode_utf16().count() > MAX_RELATIVE_PATH_UNITS {
                return Err(AppError::invalid("A relative drag-out path exceeds the Windows length limit"));
            }
            if entries.len() >= MAX_ENTRIES {
                return Err(AppError::invalid("The drag-out exceeds the limit of 10000 items"));
            }
            if !uppercase_targets.insert(relative_path.to_uppercase())
                || !lowercase_targets.insert(relative_path.to_lowercase())
            {
                return Err(AppError::conflict("Dragged-out items have a name conflict in the Windows target"));
            }
            let kind = entry_kind(&entry)?;
            entries.push(DragManifestEntry::new(
                entry.endpoint.clone(),
                relative_path.clone(),
                kind,
                (kind == TransferKind::File).then_some(entry.size).flatten(),
                root_index,
            ));

            if kind == TransferKind::Directory {
                let mut children =
                    read_verified_directory(&files, &cancellation, entry.endpoint.clone()).await?;
                if entries
                    .len()
                    .saturating_add(pending.len())
                    .saturating_add(children.len())
                    > MAX_ENTRIES
                {
                    return Err(AppError::invalid("The drag-out exceeds the limit of 10000 items"));
                }
                for child in &children {
                    validate_component(&child.name)?;
                    if child_endpoint(&entry.endpoint, &child.name)? != child.endpoint {
                        return Err(AppError::conflict("A drag-out directory entry path does not match; refresh and try again"));
                    }
                    // Reject unsupported children before sorting or descending into siblings.
                    entry_kind(child)?;
                }
                children.sort_by(|left, right| {
                    left.name
                        .to_uppercase()
                        .cmp(&right.name.to_uppercase())
                        .then_with(|| left.name.cmp(&right.name))
                });
                for child in children.into_iter().rev() {
                    let child_path = format!("{relative_path}/{}", child.name);
                    pending.push((child, child_path, depth + 1));
                }
            }
        }
    }
    ensure_active(&cancellation)?;
    Ok(DragManifest::new(entries))
}

pub async fn validate_prepared_drag_manifest(
    files: FileService,
    cancellation: CancellationToken,
    manifest: &DragManifest,
    paths: &[(PathBuf, bool)],
) -> AppResult<()> {
    ensure_active(&cancellation)?;
    if paths.is_empty() || paths.len() > MAX_ENTRIES || manifest.entries.is_empty() {
        return Err(AppError::invalid("The drag-out staging manifest is invalid"));
    }

    let mut roots: Vec<Option<&DragManifestEntry>> = vec![None; paths.len()];
    for entry in &manifest.entries {
        if entry.root_index >= paths.len() {
            return Err(AppError::invalid("The drag-out staging root index is invalid"));
        }
        if !entry.relative_path.contains('/') && roots[entry.root_index].replace(entry).is_some() {
            return Err(AppError::invalid("A drag-out staging root item is duplicated"));
        }
    }
    let mut prepared_roots = Vec::with_capacity(paths.len());
    for ((path, is_directory), root) in paths.iter().zip(roots) {
        let root = root.ok_or_else(|| AppError::invalid("A drag-out staging root item is missing"))?;
        validate_component(&root.relative_path)?;
        if !path.is_absolute()
            || path.file_name().and_then(|name| name.to_str()) != Some(root.relative_path.as_str())
            || *is_directory != (root.kind == TransferKind::Directory)
        {
            return Err(AppError::conflict("The drag-out staging target does not match the original manifest"));
        }
        prepared_roots.push(DragOutSource {
            endpoint: FileEndpoint::Local { path: path.clone() },
            name: root.relative_path.clone(),
            kind: root.kind,
            external_target_lease: None,
        });
    }
    let prepared = build_drag_manifest(files, cancellation, prepared_roots).await?;
    if manifest.entries.len() != prepared.entries.len()
        || manifest
            .entries
            .iter()
            .zip(&prepared.entries)
            .any(|(expected, actual)| {
                expected.root_index != actual.root_index
                    || expected.relative_path != actual.relative_path
                    || expected.kind != actual.kind
                    || (expected.kind == TransferKind::File
                        && expected.size.is_some()
                        && expected.size != actual.size)
            })
    {
        return Err(AppError::conflict("The drag-out source changed; drag it again"));
    }
    Ok(())
}

async fn read_verified_directory(
    files: &FileService,
    cancellation: &CancellationToken,
    endpoint: FileEndpoint,
) -> AppResult<Vec<FileEntry>> {
    ensure_active(cancellation)?;
    let listing = files
        .list_directory(cancellation.clone(), endpoint.clone())
        .await?;
    ensure_active(cancellation)?;
    if listing.directory != endpoint {
        return Err(AppError::conflict("The drag-out directory response does not match the source; refresh and try again"));
    }
    Ok(listing.entries)
}

fn entry_kind(entry: &FileEntry) -> AppResult<TransferKind> {
    match entry.kind {
        FileEntryKind::File => Ok(TransferKind::File),
        FileEntryKind::Directory => Ok(TransferKind::Directory),
        FileEntryKind::Symlink | FileEntryKind::Other => Err(AppError::unsupported(
            "Dragging out does not support symbolic links or special files; change the selection and try again",
        )),
    }
}

fn validate_component(name: &str) -> AppResult<()> {
    if name.is_empty()
        || matches!(name, "." | "..")
        || name.ends_with([' ', '.'])
        || name.encode_utf16().count() > MAX_COMPONENT_UNITS
        || name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
    {
        return Err(AppError::invalid(
            "The file name cannot be saved safely on Windows; rename it and try again",
        ));
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let reserved = matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        });
    if reserved {
        return Err(AppError::invalid(
            "The file name is a reserved Windows device name; rename it and try again",
        ));
    }
    Ok(())
}

fn parent_endpoint(endpoint: &FileEndpoint) -> AppResult<FileEndpoint> {
    match endpoint {
        FileEndpoint::Local { path } => {
            if !path.is_absolute() {
                return Err(AppError::invalid("A local drag-out source must use an absolute path"));
            }
            Ok(FileEndpoint::Local {
                path: path
                    .parent()
                    .ok_or_else(|| AppError::invalid("The file system root cannot be dragged out"))?
                    .to_path_buf(),
            })
        }
        FileEndpoint::Remote { host_id, path } => Ok(FileEndpoint::Remote {
            host_id: host_id.clone(),
            path: path
                .parent()
                .ok_or_else(|| AppError::invalid("The file system root cannot be dragged out"))?,
        }),
        FileEndpoint::Container {
            host_id,
            runtime,
            container_id,
            path,
        } => Ok(FileEndpoint::Container {
            host_id: host_id.clone(),
            runtime: *runtime,
            container_id: container_id.clone(),
            path: path
                .parent()
                .ok_or_else(|| AppError::invalid("The file system root cannot be dragged out"))?,
        }),
    }
}

fn child_endpoint(parent: &FileEndpoint, name: &str) -> AppResult<FileEndpoint> {
    validate_component(name)?;
    match parent {
        FileEndpoint::Local { path } => Ok(FileEndpoint::Local {
            path: path.join(name),
        }),
        FileEndpoint::Remote { host_id, path } => Ok(FileEndpoint::Remote {
            host_id: host_id.clone(),
            path: path
                .join_name(name)
                .map_err(|_| AppError::invalid("A drag-out directory entry name is invalid"))?,
        }),
        FileEndpoint::Container {
            host_id,
            runtime,
            container_id,
            path,
        } => Ok(FileEndpoint::Container {
            host_id: host_id.clone(),
            runtime: *runtime,
            container_id: container_id.clone(),
            path: path
                .join_name(name)
                .map_err(|_| AppError::invalid("A drag-out directory entry name is invalid"))?,
        }),
    }
}

fn ensure_active(cancellation: &CancellationToken) -> AppResult<()> {
    if cancellation.is_cancelled() {
        Err(AppError::cancelled("Dragging out the file was cancelled"))
    } else {
        Ok(())
    }
}
