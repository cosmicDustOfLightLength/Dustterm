//! Imports chosen old profiles and keeps existing ones.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
};

use dustterm_application::{AppError, AppResult, data_migration::ProfileImportPreview};
use dustterm_domain::preferences::ConfigDocumentPath;
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value, value};
use zeroize::Zeroizing;

use super::{FileEdit, profile_hosts};
use crate::configuration;

const MAX_DOCUMENT_BYTES: u64 = 16 * 1024 * 1024;

struct SourceProfile {
    id: String,
    group_id: Option<String>,
    was_default: bool,
    source: Zeroizing<Vec<u8>>,
}

pub(super) struct ProfileImportPlan {
    pub(super) preview: ProfileImportPreview,
    pub(super) edits: Vec<FileEdit>,
}

pub(super) fn plan_profile_import(source: &Path, target: &Path) -> AppResult<ProfileImportPlan> {
    let profiles = source_profiles(source)?;
    if profiles.is_empty() {
        return Ok(ProfileImportPlan {
            preview: ProfileImportPreview {
                source_profiles: 0,
                new_profiles: 0,
                new_hosts: 0,
                groups_changed: false,
                vault_changed: false,
            },
            edits: Vec::new(),
        });
    }
    let required_groups = profiles
        .iter()
        .filter_map(|profile| profile.group_id.clone())
        .collect::<BTreeSet<_>>();
    let (group_edit, groups) = plan_groups(source, target, &required_groups)?;
    let mut vault_edits = Vec::new();
    let hosts = profile_hosts::plan_profile_hosts(
        source,
        target,
        &mut vault_edits,
        &groups,
        profile_hosts::ProfileHostMode::ExternalImport,
    )?;
    for profile in &profiles {
        let relative = ConfigDocumentPath::Profile(profile.id.clone())
            .relative_path()
            .map_err(|_| AppError::invalid("The profile ID is invalid"))?;
        let current = Zeroizing::new(
            read_optional(source, &relative)?
                .ok_or_else(|| AppError::conflict("The source profile disappeared"))?,
        );
        if current.as_slice() != profile.source.as_slice() {
            return Err(AppError::conflict("The source profile changed while the import was being planned"));
        }
    }
    let mut edits = plan_templates(target, &profiles)?;
    let preview = ProfileImportPreview {
        source_profiles: profiles.len(),
        new_profiles: edits.len(),
        new_hosts: hosts.edits.len(),
        groups_changed: group_edit.is_some(),
        vault_changed: !vault_edits.is_empty(),
    };
    edits.extend(group_edit);
    edits.extend(hosts.edits);
    edits.extend(vault_edits);
    Ok(ProfileImportPlan { preview, edits })
}

fn plan_templates(root: &Path, profiles: &[SourceProfile]) -> AppResult<Vec<FileEdit>> {
    let current_default = current_default_profile(root)?;
    let mut new_profile_ids = BTreeSet::new();
    for profile in profiles {
        let relative = ConfigDocumentPath::Profile(profile.id.clone())
            .relative_path()
            .map_err(|_| AppError::invalid("The profile ID is invalid"))?;
        if read_optional(root, &relative)?.is_none() {
            new_profile_ids.insert(profile.id.as_str());
        }
    }
    let default_id = if current_default.is_none() {
        profiles
            .iter()
            .find(|profile| profile.was_default && new_profile_ids.contains(profile.id.as_str()))
            .or_else(|| {
                profiles
                    .iter()
                    .find(|profile| new_profile_ids.contains(profile.id.as_str()))
            })
            .map(|profile| profile.id.as_str())
    } else {
        None
    };
    let mut edits = Vec::new();
    for profile in profiles {
        let path = ConfigDocumentPath::Profile(profile.id.clone());
        let relative = path
            .relative_path()
            .map_err(|_| AppError::invalid("The profile ID is invalid"))?;
        let text = std::str::from_utf8(profile.source.as_slice())
            .map_err(|_| AppError::invalid("The old profile is invalid"))?;
        let mut document = text
            .parse::<DocumentMut>()
            .map_err(|_| AppError::invalid("The old profile is invalid"))?;
        document.remove("sidebar_group_id");
        let before = read_optional(root, &relative)?;
        if let Some(before) = before {
            let existing_text =
                std::str::from_utf8(&before).map_err(|_| AppError::invalid("The existing profile is invalid"))?;
            configuration::validate_current_configuration_document(&path, existing_text)?;
            let mut existing: toml::Value = toml::from_str(existing_text)
                .map_err(|_| AppError::invalid("The existing profile is invalid"))?;
            let mut incoming: toml::Value = toml::from_str(&document.to_string())
                .map_err(|_| AppError::invalid("The old profile is invalid"))?;
            existing
                .as_table_mut()
                .ok_or_else(|| AppError::invalid("The existing profile is invalid"))?
                .remove("is_default");
            incoming
                .as_table_mut()
                .ok_or_else(|| AppError::invalid("The old profile is invalid"))?
                .remove("is_default");
            if existing != incoming {
                return Err(AppError::conflict("The profile with the same ID was changed; the import did not overwrite it"));
            }
            continue;
        }
        let is_default = default_id == Some(profile.id.as_str());
        document["is_default"] = value(is_default);
        let after = document.to_string();
        configuration::validate_current_configuration_document(&path, &after)?;
        edits.push(FileEdit {
            relative_path: relative,
            before: None,
            after: after.into_bytes(),
        });
    }
    Ok(edits)
}

fn source_profiles(root: &Path) -> AppResult<Vec<SourceProfile>> {
    let directory = root.join("profiles");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        _ => return Err(AppError::conflict("The import source profile directory is not safe")),
    }
    let mut entries = fs::read_dir(directory)
        .map_err(|_| AppError::conflict("The import source profile directory cannot be read"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| AppError::conflict("The import source profile directory cannot be read"))?;
    entries.sort_by_key(|entry| entry.file_name());
    let mut profiles = Vec::new();
    for entry in entries {
        let file_name = entry
            .file_name()
            .into_string()
            .map_err(|_| AppError::invalid("The profile file name is invalid"))?;
        if Path::new(&file_name).extension() != Some(OsStr::new("toml")) {
            continue;
        }
        if profiles.len() >= 16_384 {
            return Err(AppError::invalid("The number of profiles exceeds the import limit"));
        }
        let id = Path::new(&file_name)
            .file_stem()
            .and_then(OsStr::to_str)
            .ok_or_else(|| AppError::invalid("The profile file name is invalid"))?
            .to_owned();
        let path = ConfigDocumentPath::Profile(id.clone());
        let relative = path
            .relative_path()
            .map_err(|_| AppError::invalid("The profile ID is invalid"))?;
        if relative != PathBuf::from("profiles").join(&file_name) {
            return Err(AppError::invalid("The profile file name does not match its ID"));
        }
        let source = Zeroizing::new(
            read_optional(root, &relative)?
                .ok_or_else(|| AppError::conflict("The source profile disappeared"))?,
        );
        let text = std::str::from_utf8(source.as_slice())
            .map_err(|_| AppError::invalid("The old profile is invalid"))?;
        let mut document = text
            .parse::<DocumentMut>()
            .map_err(|_| AppError::invalid("The old profile is invalid"))?;
        if document.get("id").and_then(Item::as_str) != Some(id.as_str()) {
            return Err(AppError::invalid("The profile file name does not match its ID"));
        }
        let group_id = match document.get("sidebar_group_id") {
            Some(item) => Some(
                item.as_str()
                    .ok_or_else(|| AppError::invalid("The old profile group is invalid"))?
                    .to_owned(),
            ),
            None => None,
        };
        let was_default = document
            .get("is_default")
            .and_then(Item::as_bool)
            .ok_or_else(|| AppError::invalid("The old profile default is invalid"))?;
        document.remove("sidebar_group_id");
        configuration::validate_current_configuration_document(&path, &document.to_string())?;
        profiles.push(SourceProfile {
            id,
            group_id,
            was_default,
            source,
        });
    }
    Ok(profiles)
}

fn current_default_profile(root: &Path) -> AppResult<Option<String>> {
    let directory = root.join("profiles");
    match fs::symlink_metadata(&directory) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(AppError::conflict("The target profile directory is not safe")),
    }
    let mut found = None;
    for entry in
        fs::read_dir(directory).map_err(|_| AppError::conflict("The target profile directory cannot be read"))?
    {
        let entry = entry.map_err(|_| AppError::conflict("The target profile directory cannot be read"))?;
        let file_name = entry.file_name();
        let Some(id) = Path::new(&file_name).file_stem().and_then(OsStr::to_str) else {
            continue;
        };
        if Path::new(&file_name).extension() != Some(OsStr::new("toml")) {
            continue;
        }
        let path = ConfigDocumentPath::Profile(id.to_owned());
        let relative = path
            .relative_path()
            .map_err(|_| AppError::invalid("The target profile ID is invalid"))?;
        let bytes = read_optional(root, &relative)?
            .ok_or_else(|| AppError::conflict("The target profile disappeared"))?;
        let text =
            std::str::from_utf8(&bytes).map_err(|_| AppError::invalid("The target profile is invalid"))?;
        configuration::validate_current_configuration_document(&path, text)?;
        let document: toml::Value =
            toml::from_str(text).map_err(|_| AppError::invalid("The target profile is invalid"))?;
        if document.get("is_default").and_then(toml::Value::as_bool) == Some(true)
            && found.replace(id.to_owned()).is_some()
        {
            return Err(AppError::conflict("The target has several default profiles"));
        }
    }
    Ok(found)
}

fn plan_groups(
    source: &Path,
    target: &Path,
    required: &BTreeSet<String>,
) -> AppResult<(Option<FileEdit>, BTreeSet<String>)> {
    if required.is_empty() {
        return Ok((None, BTreeSet::new()));
    }
    let relative = PathBuf::from("hosts/groups.toml");
    let source_bytes =
        read_optional(source, &relative)?.ok_or_else(|| AppError::conflict("The source has no host groups"))?;
    let source_text =
        std::str::from_utf8(&source_bytes).map_err(|_| AppError::invalid("The source host group is invalid"))?;
    configuration::validate_current_configuration_document(
        &ConfigDocumentPath::HostGroups,
        source_text,
    )?;
    let source_doc = source_text
        .parse::<DocumentMut>()
        .map_err(|_| AppError::invalid("The source host group is invalid"))?;
    let source_rows = group_tables(&source_doc)?;
    let mut source_by_id = BTreeMap::new();
    for table in source_rows {
        let id = table
            .get("id")
            .and_then(Item::as_str)
            .ok_or_else(|| AppError::invalid("The source host group is invalid"))?
            .to_owned();
        if source_by_id.insert(id, table).is_some() {
            return Err(AppError::conflict("A source host group ID is duplicated"));
        }
    }
    let before = read_optional(target, &relative)?;
    let mut target_doc = match before.as_ref() {
        Some(bytes) => {
            let text =
                std::str::from_utf8(bytes).map_err(|_| AppError::invalid("The target host group is invalid"))?;
            configuration::validate_current_configuration_document(
                &ConfigDocumentPath::HostGroups,
                text,
            )?;
            text.parse::<DocumentMut>()
                .map_err(|_| AppError::invalid("The target host group is invalid"))?
        }
        None => "schema_version = 1\n"
            .parse::<DocumentMut>()
            .map_err(|_| AppError::invalid("The host group could not be initialized"))?,
    };
    let mut target_by_id = BTreeMap::new();
    for table in group_tables(&target_doc)? {
        let id = table
            .get("id")
            .and_then(Item::as_str)
            .ok_or_else(|| AppError::invalid("The target host group is invalid"))?
            .to_owned();
        if target_by_id.insert(id, table).is_some() {
            return Err(AppError::conflict("A target host group ID is duplicated"));
        }
    }
    let mut additions = Vec::new();
    for id in required {
        let from = source_by_id
            .get(id)
            .ok_or_else(|| AppError::conflict("The source host group does not exist"))?;
        if let Some(existing) = target_by_id.get(id) {
            let old: toml::Value = toml::from_str(&from.to_string())
                .map_err(|_| AppError::invalid("The source host group is invalid"))?;
            let current: toml::Value = toml::from_str(&existing.to_string())
                .map_err(|_| AppError::invalid("The target host group is invalid"))?;
            if old != current {
                return Err(AppError::conflict("The host group with the same ID differs; the import did not overwrite it"));
            }
        } else {
            additions.push(from.clone());
        }
    }
    if additions.is_empty() {
        return Ok((None, required.clone()));
    }
    if target_doc.get("groups").is_none() {
        target_doc["groups"] = Item::ArrayOfTables(ArrayOfTables::new());
    }
    let groups = target_doc
        .get_mut("groups")
        .ok_or_else(|| AppError::invalid("The target host group is invalid"))?;
    for table in additions {
        match &mut *groups {
            Item::ArrayOfTables(tables) => tables.push(table),
            Item::Value(Value::Array(array)) => {
                array.push(Value::InlineTable(table.into_inline_table()))
            }
            _ => return Err(AppError::invalid("The target host group is invalid")),
        }
    }
    let after = target_doc.to_string();
    configuration::validate_current_configuration_document(
        &ConfigDocumentPath::HostGroups,
        &after,
    )?;
    Ok((
        Some(FileEdit {
            relative_path: relative,
            before,
            after: after.into_bytes(),
        }),
        required.clone(),
    ))
}

fn group_tables(document: &DocumentMut) -> AppResult<Vec<Table>> {
    match document.get("groups") {
        None => Ok(Vec::new()),
        Some(Item::ArrayOfTables(tables)) => Ok(tables.iter().cloned().collect()),
        Some(Item::Value(Value::Array(array))) => array
            .iter()
            .map(|value| {
                value
                    .as_inline_table()
                    .cloned()
                    .map(|table| table.into_table())
                    .ok_or_else(|| AppError::invalid("A host group row is invalid"))
            })
            .collect(),
        _ => Err(AppError::invalid("The host group list is invalid")),
    }
}

fn read_optional(root: &Path, relative: &Path) -> AppResult<Option<Vec<u8>>> {
    let mut current = root.to_path_buf();
    let parts = relative.components().collect::<Vec<_>>();
    for (index, part) in parts.iter().enumerate() {
        let Component::Normal(name) = part else {
            return Err(AppError::invalid("The import path is invalid"));
        };
        current.push(name);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(AppError::conflict("The import path cannot contain links"));
            }
            Ok(metadata)
                if index + 1 == parts.len()
                    && (!metadata.is_file() || metadata.len() > MAX_DOCUMENT_BYTES) =>
            {
                return Err(AppError::conflict("The import file is invalid or too large"));
            }
            Ok(metadata) if index + 1 < parts.len() && !metadata.is_dir() => {
                return Err(AppError::conflict("The import directory is invalid"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(AppError::conflict("The import file cannot be read")),
        }
    }
    fs::read(current)
        .map(Some)
        .map_err(|source| AppError::infrastructure_with_source("Reading the import file failed", source))
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_profile_import_unit.rs"]
mod tests;
