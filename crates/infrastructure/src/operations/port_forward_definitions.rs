//! Stores the port forwards of a host.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    operations::{PortForwardDefinition, PortForwardDefinitionRepository},
};
use serde::{Deserialize, Serialize};

use crate::storage::{AtomicCommitError, CommitMode, StorageCoordinator, commit_staged_file};

const PORT_FORWARD_DEFINITIONS_FILE_NAME: &str = "definitions.json";
const PORT_FORWARD_DEFINITIONS_SCHEMA_VERSION: u32 = 1;
const MAX_PORT_FORWARD_DEFINITIONS_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PORT_FORWARD_DEFINITIONS: usize = 2048;

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PortForwardDefinitionsDocument {
    #[serde(rename = "schema_version")]
    schema_version: u32,
    definitions: Vec<PortForwardDefinition>,
}

#[derive(Clone)]
pub struct PortForwardDefinitionStore {
    storage: StorageCoordinator,
}

impl PortForwardDefinitionStore {
    pub fn new(storage: StorageCoordinator) -> Self {
        Self { storage }
    }

    async fn read_definitions(&self) -> AppResult<Vec<PortForwardDefinition>> {
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let _lock = store.storage.lock().map_err(storage_lock_error)?;
            let Some(directory) = store.ensure_directory(false)? else {
                return Ok(Vec::new());
            };
            let path = directory.join(PORT_FORWARD_DEFINITIONS_FILE_NAME);
            let document = read_document(&path)?;
            Ok(document.definitions)
        })
        .await
        .map_err(|error| {
            AppError::infrastructure_with_source("The port forward definition read task ended unexpectedly", error)
        })?
    }

    async fn write_definition(
        &self,
        expected: Option<PortForwardDefinition>,
        definition: PortForwardDefinition,
    ) -> AppResult<()> {
        definition.validate()?;
        if let Some(expected) = expected.as_ref() {
            expected.validate()?;
            if expected.id != definition.id {
                return Err(AppError::invalid("Editing a forward cannot change its definition identifier"));
            }
        }
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let _lock = store.storage.lock().map_err(storage_lock_error)?;
            let directory = store
                .ensure_directory(true)?
                .ok_or_else(|| AppError::infrastructure("The port forward definition directory is unavailable"))?;
            let path = directory.join(PORT_FORWARD_DEFINITIONS_FILE_NAME);
            let original = read_document_bytes(&path)?;
            let mut document = parse_document(original.as_deref())?;
            validate_document(&document)?;
            let existing = document
                .definitions
                .iter_mut()
                .find(|existing| existing.id == definition.id);
            match (expected.as_ref(), existing) {
                (None, Some(_)) => {
                    return Err(AppError::conflict("The port forward definition already exists; reload it"));
                }
                (Some(_), None) => {
                    return Err(AppError::conflict("The port forward definition was deleted; reload the list"));
                }
                (Some(expected), Some(existing)) if &*existing == expected => {
                    *existing = definition;
                }
                (Some(_), Some(_)) => {
                    return Err(AppError::conflict("The port forward definition changed; reload it before editing"));
                }
                (None, None) => {
                    if document.definitions.len() >= MAX_PORT_FORWARD_DEFINITIONS {
                        return Err(AppError::invalid("The number of port forward definitions reached its limit"));
                    }
                    document.definitions.push(definition);
                }
            }
            document
                .definitions
                .sort_by(|left, right| left.id.cmp(&right.id));
            let updated = encode_document(&document)?;
            commit_document(&path, original.as_deref(), &updated)
        })
        .await
        .map_err(|error| {
            AppError::infrastructure_with_source("The port forward definition save task ended unexpectedly", error)
        })?
    }

    async fn delete_definition(&self, expected: PortForwardDefinition) -> AppResult<bool> {
        expected.validate()?;
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let _lock = store.storage.lock().map_err(storage_lock_error)?;
            let Some(directory) = store.ensure_directory(false)? else {
                return Ok(false);
            };
            let path = directory.join(PORT_FORWARD_DEFINITIONS_FILE_NAME);
            let original = read_document_bytes(&path)?;
            let mut document = parse_document(original.as_deref())?;
            validate_document(&document)?;
            let Some(index) = document
                .definitions
                .iter()
                .position(|definition| definition.id == expected.id)
            else {
                return Ok(false);
            };
            if document.definitions[index] != expected {
                return Err(AppError::conflict("The port forward definition changed; confirm the deletion again"));
            }
            document.definitions.remove(index);
            let updated = encode_document(&document)?;
            commit_document(&path, original.as_deref(), &updated)?;
            Ok(true)
        })
        .await
        .map_err(|error| {
            AppError::infrastructure_with_source("The port forward definition delete task ended unexpectedly", error)
        })?
    }

    fn ensure_directory(&self, create: bool) -> AppResult<Option<PathBuf>> {
        let root = self.storage.root();
        let mut current = root.to_path_buf();
        for component in ["data", "port-forwards"] {
            current.push(component);
            match fs::symlink_metadata(&current) {
                Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
                Ok(_) => {
                    return Err(AppError::configuration_corrupt("Port forward definition directory")
                        .with_source(UnsafePortForwardPath));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound && !create => {
                    return Ok(None);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&current).map_err(|source| {
                        AppError::infrastructure_with_source("Creating the port forward definition directory failed", source)
                    })?;
                    let metadata = fs::symlink_metadata(&current).map_err(|source| {
                        AppError::infrastructure_with_source("Checking the port forward definition directory failed", source)
                    })?;
                    if !metadata.is_dir() || metadata.file_type().is_symlink() {
                        return Err(AppError::configuration_corrupt("Port forward definition directory")
                            .with_source(UnsafePortForwardPath));
                    }
                }
                Err(source) => {
                    return Err(AppError::infrastructure_with_source(
                        "Reading the port forward definition directory failed",
                        source,
                    ));
                }
            }
        }
        Ok(Some(current))
    }
}

#[async_trait]
impl PortForwardDefinitionRepository for PortForwardDefinitionStore {
    async fn list(&self) -> AppResult<Vec<PortForwardDefinition>> {
        self.read_definitions().await
    }

    async fn create(&self, definition: PortForwardDefinition) -> AppResult<()> {
        self.write_definition(None, definition).await
    }

    async fn update(
        &self,
        expected: PortForwardDefinition,
        definition: PortForwardDefinition,
    ) -> AppResult<()> {
        self.write_definition(Some(expected), definition).await
    }

    async fn delete(&self, expected: PortForwardDefinition) -> AppResult<bool> {
        self.delete_definition(expected).await
    }
}

fn read_document(path: &Path) -> AppResult<PortForwardDefinitionsDocument> {
    let bytes = read_document_bytes(path)?;
    let document = parse_document(bytes.as_deref())?;
    validate_document(&document)?;
    Ok(document)
}

fn read_document_bytes(path: &Path) -> AppResult<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Reading the port forward definition metadata failed",
                source,
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(
            AppError::configuration_corrupt("Port forward definition file").with_source(UnsafePortForwardPath)
        );
    }
    if metadata.len() > MAX_PORT_FORWARD_DEFINITIONS_BYTES {
        return Err(AppError::configuration_corrupt("Port forward definition file")
            .with_source(PortForwardDocumentTooLarge));
    }
    let file = File::open(path)
        .map_err(|source| AppError::infrastructure_with_source("Opening the port forward definition failed", source))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_PORT_FORWARD_DEFINITIONS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|source| AppError::infrastructure_with_source("Reading the port forward definitions failed", source))?;
    if bytes.len() as u64 > MAX_PORT_FORWARD_DEFINITIONS_BYTES {
        return Err(AppError::configuration_corrupt("Port forward definition file")
            .with_source(PortForwardDocumentTooLarge));
    }
    Ok(Some(bytes))
}

fn parse_document(bytes: Option<&[u8]>) -> AppResult<PortForwardDefinitionsDocument> {
    let Some(bytes) = bytes else {
        return Ok(PortForwardDefinitionsDocument {
            schema_version: PORT_FORWARD_DEFINITIONS_SCHEMA_VERSION,
            definitions: Vec::new(),
        });
    };
    validate_config_shapes(bytes)?;
    let document: PortForwardDefinitionsDocument =
        serde_json::from_slice(bytes).map_err(|source| {
            AppError::configuration_corrupt("Port forward definition file").with_source(source)
        })?;
    if document.schema_version != PORT_FORWARD_DEFINITIONS_SCHEMA_VERSION {
        return Err(AppError::configuration_corrupt("Port forward definition file")
            .with_source(UnsupportedPortForwardSchema));
    }
    Ok(document)
}

fn validate_config_shapes(bytes: &[u8]) -> AppResult<()> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|source| {
        AppError::configuration_corrupt("Port forward definition file").with_source(source)
    })?;
    let definitions = value
        .get("definitions")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| AppError::configuration_corrupt("Port forward definition file"))?;
    for definition in definitions {
        let config = definition
            .get("config")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| AppError::configuration_corrupt("Port forward definition file"))?;
        if config.keys().any(|key| {
            ![
                "hostId",
                "name",
                "kind",
                "bind",
                "destination",
                "proxyProtocol",
                "remoteAccessScope",
                "proxyApplyScope",
            ]
            .contains(&key.as_str())
        }) {
            return Err(AppError::configuration_corrupt("Port forward definition file"));
        }
        for field in ["bind", "destination"] {
            let Some(endpoint) = config.get(field).filter(|value| !value.is_null()) else {
                continue;
            };
            if endpoint.as_object().is_none_or(|endpoint| {
                endpoint
                    .keys()
                    .any(|key| !["host", "port"].contains(&key.as_str()))
            }) {
                return Err(AppError::configuration_corrupt("Port forward definition file"));
            }
        }
    }
    Ok(())
}

fn validate_document(document: &PortForwardDefinitionsDocument) -> AppResult<()> {
    if document.definitions.len() > MAX_PORT_FORWARD_DEFINITIONS {
        return Err(AppError::configuration_corrupt("Port forward definition file")
            .with_source(TooManyPortForwardDefinitions));
    }
    let mut ids = std::collections::HashSet::with_capacity(document.definitions.len());
    for definition in &document.definitions {
        definition
            .validate()
            .map_err(|error| AppError::configuration_corrupt("Port forward definition").with_source(error))?;
        if !ids.insert(definition.id.as_str()) {
            return Err(AppError::configuration_corrupt("Port forward definition file")
                .with_source(DuplicatePortForwardDefinition));
        }
    }
    Ok(())
}

fn encode_document(document: &PortForwardDefinitionsDocument) -> AppResult<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(document)
        .map_err(|source| AppError::infrastructure_with_source("Serializing the port forward definition failed", source))?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_PORT_FORWARD_DEFINITIONS_BYTES {
        return Err(AppError::invalid("The port forward definition file exceeds the size limit"));
    }
    Ok(bytes)
}

fn commit_document(path: &Path, original: Option<&[u8]>, updated: &[u8]) -> AppResult<()> {
    let staging = write_staging(path, updated)?;
    let current = match read_document_bytes(path) {
        Ok(current) => current,
        Err(error) => {
            let _ = fs::remove_file(&staging);
            return Err(error);
        }
    };
    if current.as_deref() != original {
        let _ = fs::remove_file(&staging);
        return Err(AppError::conflict(
            "The port forward definition changed while saving; reload it",
        ));
    }
    let mode = if original.is_some() {
        CommitMode::ReplaceExisting
    } else {
        CommitMode::CreateNew
    };
    match commit_staged_file(&staging, path, mode) {
        Ok(()) => {}
        Err(AtomicCommitError::NotCommitted(source)) => {
            let _ = fs::remove_file(&staging);
            if source.kind() == std::io::ErrorKind::AlreadyExists {
                return Err(AppError::conflict(
                    "The port forward definition appeared while creating it; reload it",
                ));
            }
            return Err(AppError::infrastructure_with_source(
                "Committing the port forward definition atomically failed",
                source,
            ));
        }
        Err(AtomicCommitError::CommitUnknown(source)) => {
            return Err(AppError::outcome_unknown_with_source(
                "The result of the port forward definition commit is unknown; reload it",
                source,
            ));
        }
    }
    match read_document_bytes(path) {
        Ok(Some(current)) if current == updated => {}
        Ok(_) => return Err(AppError::outcome_unknown("The port forward definition differs when read back after the commit")),
        Err(error) => {
            return Err(AppError::outcome_unknown_with_source(
                "The port forward definition could not be confirmed after the commit; reload it",
                error,
            ));
        }
    }
    Ok(())
}

fn write_staging(destination: &Path, contents: &[u8]) -> AppResult<PathBuf> {
    let parent = destination
        .parent()
        .ok_or_else(|| AppError::infrastructure("The port forward definition has no parent directory"))?;
    for _ in 0..8 {
        let staging = parent.join(format!(".definitions-{}.pending", uuid::Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&staging) {
            Ok(mut file) => {
                if let Err(source) = file.write_all(contents).and_then(|()| file.sync_all()) {
                    let _ = fs::remove_file(&staging);
                    return Err(AppError::infrastructure_with_source(
                        "Writing the port forward definition staging failed",
                        source,
                    ));
                }
                return Ok(staging);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(source) => {
                return Err(AppError::infrastructure_with_source(
                    "Creating the port forward definition staging failed",
                    source,
                ));
            }
        }
    }
    Err(AppError::conflict("The port forward definition staging name conflicts"))
}

fn storage_lock_error(source: crate::storage::StorageLockError) -> AppError {
    AppError::infrastructure_with_source("Could not lock the port forward definition store", source)
}

#[derive(Debug)]
struct UnsafePortForwardPath;

impl std::fmt::Display for UnsafePortForwardPath {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("port forward storage path is not a regular file or directory")
    }
}

impl std::error::Error for UnsafePortForwardPath {}

#[derive(Debug)]
struct PortForwardDocumentTooLarge;

impl std::fmt::Display for PortForwardDocumentTooLarge {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("port forward definitions exceed the size limit")
    }
}

impl std::error::Error for PortForwardDocumentTooLarge {}

#[derive(Debug)]
struct UnsupportedPortForwardSchema;

impl std::fmt::Display for UnsupportedPortForwardSchema {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("unsupported port forward definitions schema")
    }
}

impl std::error::Error for UnsupportedPortForwardSchema {}

#[derive(Debug)]
struct TooManyPortForwardDefinitions;

impl std::fmt::Display for TooManyPortForwardDefinitions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("too many port forward definitions")
    }
}

impl std::error::Error for TooManyPortForwardDefinitions {}

#[derive(Debug)]
struct DuplicatePortForwardDefinition;

impl std::fmt::Display for DuplicatePortForwardDefinition {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("duplicate port forward definition id")
    }
}

impl std::error::Error for DuplicatePortForwardDefinition {}
