//! Plans the one-time change of configuration files; it only reads and returns the new contents.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use dustterm_application::{
    AppError, AppResult,
    connections::management::is_reserved_serial_host_tag,
    data_migration::{DataMigrationSubsystem, RecoveryImpact},
    preferences::{KeybindingPreference, SettingsSnapshot},
};
use dustterm_domain::preferences::ConfigDocumentPath;
use serde::Deserialize;
use toml_edit::{DocumentMut, InlineTable, Item, Key, Table, Value};

use super::workspace::outcome::PlannerOutcome;
use crate::configuration;

const HOST_SCHEMA_V1: i64 = 1;
const HOST_SCHEMA_V2: i64 = 2;
const HOST_SCHEMA_V3: i64 = 3;
const DOCUMENT_SCHEMA_V1: i64 = 1;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SettingsKeybindingMigrationView {
    keybindings: Vec<KeybindingPreference>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DocumentKind {
    Settings,
    Profile,
    HostGroups,
    Host,
    Snippet,
    Workflow,
}

struct DocumentSource {
    relative_path: PathBuf,
    document_path: ConfigDocumentPath,
    kind: DocumentKind,
    bytes: Vec<u8>,
}

pub(super) fn plan_configuration_migration_outcome(
    root: &Path,
) -> AppResult<PlannerOutcome> {
    let mut outcome = PlannerOutcome::new();
    let mut sources = collect_configuration_sources_salvage(root, &mut outcome, true)?;
    sources.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));
    for source in sources {
        let relative = source.relative_path.clone();
        match plan_document_edit(source) {
            Ok(Some(edit)) => {
                if path_contains_symlink(root, &edit.relative_path)? {
                    outcome.push_issue(
                        "unsafe_configuration_path",
                        DataMigrationSubsystem::Configuration,
                        RecoveryImpact::Notice,
                        Some(relative.to_string_lossy().replace('\\', "/")),
                        Some("The configuration path contains a symbolic link; the migration was skipped".to_owned()),
                    );
                } else {
                    outcome.push_edit(edit);
                }
            }
            Ok(None) => {}
            Err(_) => outcome.push_quarantine(
                DataMigrationSubsystem::Configuration,
                relative,
                "corrupt_configuration_document",
                RecoveryImpact::Notice,
                Some("The configuration file cannot be parsed or does not match the current format; it was archived".to_owned()),
                true,
            ),
        }
    }
    let mut guide_edits = Vec::new();
    if plan_config_guide_edit(root, &mut guide_edits).is_ok() {
        outcome.edits.extend(guide_edits);
    }
    Ok(outcome)
}

pub(super) fn inspect_current_configuration_outcome(
    root: &Path,
) -> AppResult<PlannerOutcome> {
    let mut outcome = PlannerOutcome::new();
    let sources = collect_configuration_sources_salvage(root, &mut outcome, false)?;
    for source in sources {
        let relative = source.relative_path.clone();
        match validate_current_document_source(&source) {
            Ok(CurrentDocumentHealth::Healthy) => {}
            Ok(CurrentDocumentHealth::Future) => {
                outcome.push_issue(
                    "unsupported_configuration_document",
                    DataMigrationSubsystem::Configuration,
                    RecoveryImpact::FeatureUnavailable,
                    Some(relative.to_string_lossy().replace('\\', "/")),
                    Some("The configuration uses a newer schema; the original file was kept".to_owned()),
                );
            }
            Err(_) => outcome.push_quarantine(
                DataMigrationSubsystem::Configuration,
                relative,
                "corrupt_configuration_document",
                RecoveryImpact::Notice,
                Some("The current configuration file is damaged; it was archived separately".to_owned()),
                true,
            ),
        }
    }
    Ok(outcome)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CurrentDocumentHealth {
    Healthy,
    Future,
}

fn validate_current_document_source(
    source: &DocumentSource,
) -> AppResult<CurrentDocumentHealth> {
    let original = std::str::from_utf8(&source.bytes)
        .map_err(|error| storage_error("The configuration file is not valid UTF-8", error))?;
    let document = original
        .parse::<DocumentMut>()
        .map_err(|error| storage_error("The configuration file is not valid TOML", error))?;
    let schema_version = document
        .get("schema_version")
        .and_then(Item::as_integer)
        .ok_or_else(|| AppError::invalid("The existing configuration file has no valid schema_version"))?;
    let expected = if source.kind == DocumentKind::Host {
        HOST_SCHEMA_V3
    } else {
        DOCUMENT_SCHEMA_V1
    };
    if schema_version > expected {
        return Ok(CurrentDocumentHealth::Future);
    }
    if schema_version != expected {
        return Err(AppError::invalid("The root configuration schema does not match the marker"));
    }
    validate_document_identity(&source.document_path, &document)?;
    validate_migrated_document(&source.document_path, original)?;
    Ok(CurrentDocumentHealth::Healthy)
}

fn push_configuration_directory_plan(outcome: &mut PlannerOutcome, relative_path: PathBuf) {
    outcome.push_quarantine(
        DataMigrationSubsystem::Configuration,
        relative_path,
        "corrupt_configuration_document",
        RecoveryImpact::Notice,
        Some("A managed configuration path is a plain directory; it was archived as a whole".to_owned()),
        true,
    );
}

fn collect_configuration_sources_salvage(
    root: &Path,
    outcome: &mut PlannerOutcome,
    quarantine_oversized: bool,
) -> AppResult<Vec<DocumentSource>> {
    let mut sources = Vec::new();
    push_fixed_source_salvage(
        root,
        PathBuf::from("settings.toml"),
        ConfigDocumentPath::Settings,
        DocumentKind::Settings,
        &mut sources,
        outcome,
        quarantine_oversized,
    )?;
    push_fixed_source_salvage(
        root,
        PathBuf::from("hosts/groups.toml"),
        ConfigDocumentPath::HostGroups,
        DocumentKind::HostGroups,
        &mut sources,
        outcome,
        quarantine_oversized,
    )?;
    for (directory, kind) in [
        ("profiles", DocumentKind::Profile),
        ("hosts", DocumentKind::Host),
        ("snippets", DocumentKind::Snippet),
        ("workflows", DocumentKind::Workflow),
    ] {
        let absolute_directory = root.join(directory);
        let metadata = match fs::symlink_metadata(&absolute_directory) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                outcome.push_issue(
                    "unsafe_configuration_directory",
                    DataMigrationSubsystem::Configuration,
                    RecoveryImpact::Notice,
                    Some(directory.to_owned()),
                    Some("The configuration directory cannot be read".to_owned()),
                );
                continue;
            }
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            outcome.push_issue(
                "unsafe_configuration_directory",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::Notice,
                Some(directory.to_owned()),
                Some("The configuration directory is not a safe directory".to_owned()),
            );
            continue;
        }
        let entries = match fs::read_dir(&absolute_directory) {
            Ok(entries) => entries.filter_map(Result::ok).collect::<Vec<_>>(),
            Err(_) => {
                outcome.push_issue(
                    "unsafe_configuration_directory",
                    DataMigrationSubsystem::Configuration,
                    RecoveryImpact::Notice,
                    Some(directory.to_owned()),
                    Some("The configuration directory cannot be read".to_owned()),
                );
                continue;
            }
        };
        let mut entries = entries;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if path.extension() != Some(OsStr::new("toml")) {
                continue;
            }
            if kind == DocumentKind::Host && entry.file_name() == OsStr::new("groups.toml") {
                continue;
            }
            let Some(file_name) = entry.file_name().into_string().ok() else {
                outcome.push_issue(
                    "unsafe_configuration_path",
                    DataMigrationSubsystem::Configuration,
                    RecoveryImpact::Notice,
                    Some(directory.to_owned()),
                    Some("The configuration file name is not valid text".to_owned()),
                );
                continue;
            };
            let relative_path = PathBuf::from(directory).join(&file_name);
            let relative_text = relative_path.to_string_lossy().replace('\\', "/");
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };
            if file_type.is_dir() && !file_type.is_symlink() {
                push_configuration_directory_plan(outcome, relative_path);
                continue;
            }
            if file_type.is_symlink() || !file_type.is_file() {
                outcome.push_issue(
                    "unsafe_configuration_path",
                    DataMigrationSubsystem::Configuration,
                    RecoveryImpact::Notice,
                    Some(relative_text),
                    Some("The configuration path contains a link or a non-regular file; it was skipped".to_owned()),
                );
                continue;
            }
            let Some(id) = Path::new(&file_name).file_stem().and_then(OsStr::to_str) else {
                outcome.push_quarantine(
                    DataMigrationSubsystem::Configuration,
                    relative_path,
                    "corrupt_configuration_document",
                    RecoveryImpact::Notice,
                    Some("The configuration file name has no valid ID".to_owned()),
                    true,
                );
                continue;
            };
            let document_path = match document_path_for_id(kind, id) {
                Ok(path) => path,
                Err(_) => {
                    outcome.push_quarantine(
                        DataMigrationSubsystem::Configuration,
                        relative_path,
                        "corrupt_configuration_document",
                        RecoveryImpact::Notice,
                        Some("The configuration file ID is invalid".to_owned()),
                        true,
                    );
                    continue;
                }
            };
            if document_path
                .relative_path()
                .map_err(|_| AppError::invalid("The configuration file ID is invalid"))?
                != relative_path
            {
                outcome.push_quarantine(
                    DataMigrationSubsystem::Configuration,
                    relative_path,
                    "corrupt_configuration_document",
                    RecoveryImpact::Notice,
                    Some("The file name does not match the supported document path".to_owned()),
                    true,
                );
                continue;
            }
            let metadata = match fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            if metadata.len() > 16 * 1024 * 1024 {
                if quarantine_oversized {
                    outcome.push_quarantine(
                        DataMigrationSubsystem::Configuration,
                        relative_path,
                        "corrupt_configuration_document",
                        RecoveryImpact::Notice,
                        Some("The configuration file exceeds the migration size limit".to_owned()),
                        true,
                    );
                } else {
                    outcome.push_issue(
                        "unsupported_configuration_document",
                        DataMigrationSubsystem::Configuration,
                        RecoveryImpact::FeatureUnavailable,
                        Some(relative_text),
                        Some("The configuration file exceeds the health check limit; the original file was kept".to_owned()),
                    );
                }
                continue;
            }
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(_) => {
                    outcome.push_issue(
                        "unsafe_configuration_path",
                        DataMigrationSubsystem::Configuration,
                        RecoveryImpact::Notice,
                        Some(relative_text),
                        Some("The configuration file cannot be read; it was skipped".to_owned()),
                    );
                    continue;
                }
            };
            sources.push(DocumentSource {
                relative_path,
                document_path,
                kind,
                bytes,
            });
        }
    }
    Ok(sources)
}

fn push_fixed_source_salvage(
    root: &Path,
    relative_path: PathBuf,
    document_path: ConfigDocumentPath,
    kind: DocumentKind,
    sources: &mut Vec<DocumentSource>,
    outcome: &mut PlannerOutcome,
    quarantine_oversized: bool,
) -> AppResult<()> {
    let absolute_path = root.join(&relative_path);
    let relative_text = relative_path.to_string_lossy().replace('\\', "/");
    let metadata = match fs::symlink_metadata(&absolute_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {
            outcome.push_issue(
                "unsafe_configuration_path",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::Notice,
                Some(relative_text),
                Some("The configuration file state cannot be read; it was skipped".to_owned()),
            );
            return Ok(());
        }
    };
    if metadata.is_dir() && !metadata.file_type().is_symlink() {
        push_configuration_directory_plan(outcome, relative_path);
        return Ok(());
    }
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        outcome.push_issue(
            "unsafe_configuration_path",
            DataMigrationSubsystem::Configuration,
            RecoveryImpact::Notice,
            Some(relative_text),
            Some("The configuration path contains a link or a non-regular file; it was skipped".to_owned()),
        );
        return Ok(());
    }
    if metadata.len() > 16 * 1024 * 1024 {
        if quarantine_oversized {
            outcome.push_quarantine(
                DataMigrationSubsystem::Configuration,
                relative_path,
                "corrupt_configuration_document",
                RecoveryImpact::Notice,
                Some("The configuration file exceeds the migration size limit".to_owned()),
                true,
            );
        } else {
            outcome.push_issue(
                "unsupported_configuration_document",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::FeatureUnavailable,
                Some(relative_text),
                Some("The configuration file exceeds the health check limit; the original file was kept".to_owned()),
            );
        }
        return Ok(());
    }
    let bytes = match fs::read(&absolute_path) {
        Ok(bytes) => bytes,
        Err(_) => {
            outcome.push_issue(
                "unsafe_configuration_path",
                DataMigrationSubsystem::Configuration,
                RecoveryImpact::Notice,
                Some(relative_text),
                Some("The configuration file cannot be read; it was skipped".to_owned()),
            );
            return Ok(());
        }
    };
    sources.push(DocumentSource {
        relative_path,
        document_path,
        kind,
        bytes,
    });
    Ok(())
}

fn document_path_for_id(kind: DocumentKind, id: &str) -> AppResult<ConfigDocumentPath> {
    let path = match kind {
        DocumentKind::Profile => ConfigDocumentPath::Profile(id.to_owned()),
        DocumentKind::Host => ConfigDocumentPath::Host(id.to_owned()),
        DocumentKind::Snippet => ConfigDocumentPath::Snippet(id.to_owned()),
        DocumentKind::Workflow => ConfigDocumentPath::Workflow(id.to_owned()),
        DocumentKind::Settings | DocumentKind::HostGroups => {
            return Err(AppError::invalid("A fixed configuration path cannot use a directory ID"));
        }
    };
    path.relative_path()
        .map_err(|_| AppError::invalid("The configuration file ID is invalid"))?;
    Ok(path)
}

fn path_contains_symlink(root: &Path, relative_path: &Path) -> AppResult<bool> {
    let mut absolute = root.to_path_buf();
    for component in relative_path.components() {
        let Component::Normal(component) = component else {
            return Err(AppError::invalid("The migration target is not a safe relative path"));
        };
        absolute.push(component);
        match fs::symlink_metadata(&absolute) {
            Ok(metadata) if metadata.file_type().is_symlink() => return Ok(true),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(AppError::conflict("The configuration path disappeared during the migration precheck"));
            }
            Err(error) => return Err(storage_error("Checking the configuration path for links failed", error)),
        }
    }
    Ok(false)
}

fn plan_document_edit(
    source: DocumentSource,
) -> AppResult<Option<super::FileEdit>> {
    let original = std::str::from_utf8(&source.bytes)
        .map_err(|error| storage_error("The configuration file is not valid UTF-8", error))?;
    let mut document = original
        .parse::<DocumentMut>()
        .map_err(|error| storage_error("The configuration file is not valid TOML", error))?;
    let schema_version = document
        .get("schema_version")
        .and_then(Item::as_integer)
        .ok_or_else(|| AppError::invalid("The existing configuration file has no valid schema_version"))?;

    let migrated = match source.kind {
        DocumentKind::Host => migrate_host_document(&mut document, schema_version)?,
        DocumentKind::Settings => {
            require_document_schema(schema_version)?;
            let mut migrated = migrate_settings_keybindings(&mut document)?;
            if let Some(sftp) = document.get_mut("sftp") {
                migrated |= normalize_alias(
                    sftp,
                    "timeoutSeconds",
                    "idleTimeoutSeconds",
                    &source.relative_path,
                )?;
            }
            migrated
        }
        DocumentKind::Snippet => {
            require_document_schema(schema_version)?;
            let mut migrated = false;
            for (section, old, current) in [
                ("variables", "defaultValue", "default_value"),
                ("variables", "renderStrategy", "render_strategy"),
                ("context_bindings", "targetId", "target_id"),
            ] {
                if let Some(item) = document.get_mut(section) {
                    migrated |= normalize_alias(item, old, current, &source.relative_path)?;
                }
            }
            if let Some(variables) = document.get_mut("variables") {
                migrated |= migrate_missing_snippet_variable_fields(variables);
            }
            migrated
        }
        DocumentKind::Profile => {
            require_document_schema(schema_version)?;
            document.remove("sidebar_group_id").is_some()
        }
        DocumentKind::HostGroups | DocumentKind::Workflow => {
            require_document_schema(schema_version)?;
            false
        }
    };

    validate_document_identity(&source.document_path, &document)?;
    if !migrated {
        validate_migrated_document(&source.document_path, original)?;
        return Ok(None);
    }

    let replacement = document.to_string();
    validate_migrated_document(&source.document_path, &replacement)?;
    let after = replacement.into_bytes();
    if after == source.bytes {
        return Ok(None);
    }
    Ok(Some(super::FileEdit {
        relative_path: source.relative_path,
        before: Some(source.bytes),
        after,
    }))
}

fn validate_migrated_document(
    path: &ConfigDocumentPath,
    source: &str,
) -> AppResult<()> {
    configuration::validate_current_configuration_document(path, source)
}

fn validate_document_identity(path: &ConfigDocumentPath, document: &DocumentMut) -> AppResult<()> {
    let expected_id = match path {
        ConfigDocumentPath::Profile(id)
        | ConfigDocumentPath::Host(id)
        | ConfigDocumentPath::Snippet(id)
        | ConfigDocumentPath::Workflow(id) => Some(id.as_str()),
        ConfigDocumentPath::Settings | ConfigDocumentPath::HostGroups => None,
    };
    if expected_id
        .is_some_and(|expected| document.get("id").and_then(Item::as_str) != Some(expected))
    {
        return Err(AppError::invalid("The configuration document ID does not match its file name"));
    }
    Ok(())
}

fn require_document_schema(schema_version: i64) -> AppResult<()> {
    if schema_version == DOCUMENT_SCHEMA_V1 {
        Ok(())
    } else {
        Err(AppError::invalid("This ordinary configuration schema_version is not supported"))
    }
}

fn migrate_settings_keybindings(document: &mut DocumentMut) -> AppResult<bool> {
    if document.get("keybindings").is_none() {
        return Ok(false);
    }
    let parsed = toml_edit::de::from_document::<SettingsKeybindingMigrationView>(document.clone())
        .map_err(|source| AppError::configuration_corrupt("Settings").with_source(source))?;
    let existing_count = parsed.keybindings.len();
    if existing_count == 0 {
        return Ok(false);
    }

    let completed = complete_keybinding_actions_for_upgrade(parsed.keybindings);
    if completed.len() == existing_count {
        return Ok(false);
    }
    let additions = completed.into_iter().skip(existing_count);
    let keybindings = document
        .get_mut("keybindings")
        .ok_or_else(|| AppError::conflict("The shortcut configuration disappeared during the migration precheck"))?;
    for binding in additions {
        append_keybinding_default(keybindings, &binding)?;
    }
    Ok(true)
}

fn complete_keybinding_actions_for_upgrade(
    mut keybindings: Vec<KeybindingPreference>,
) -> Vec<KeybindingPreference> {
    if keybindings.is_empty() {
        return keybindings;
    }

    let defaults = SettingsSnapshot::default().keybindings;
    for action in ["application.quit", "terminal.paste"] {
        if keybindings.iter().any(|binding| binding.action == action) {
            continue;
        }
        let default = defaults
            .iter()
            .find(|binding| binding.action == action)
            .cloned();
        let Some(default) = default else {
            continue;
        };
        let default = if action == "terminal.paste" {
            paste_default_preserving_existing_bindings(&keybindings, default)
        } else {
            default
        };
        keybindings.push(default);
    }
    keybindings
}

fn paste_default_preserving_existing_bindings(
    existing: &[KeybindingPreference],
    mut paste: KeybindingPreference,
) -> KeybindingPreference {
    if binding_exists_on_platform(
        existing,
        KeybindingPlatform::Windows,
        &paste.windows_binding,
    ) {
        paste.windows_binding.clear();
    }
    if let Some(linux) = paste.linux_binding.as_mut()
        && binding_exists_on_platform(existing, KeybindingPlatform::Linux, linux)
    {
        linux.clear();
    }
    if binding_exists_on_platform(existing, KeybindingPlatform::Mac, &paste.mac_binding) {
        paste.mac_binding.clear();
    }
    paste
}

fn binding_exists_on_platform(
    existing: &[KeybindingPreference],
    platform: KeybindingPlatform,
    candidate: &str,
) -> bool {
    let Some(candidate) = first_canonical_stroke(candidate) else {
        return false;
    };
    existing.iter().any(|preference| {
        let binding = match platform {
            KeybindingPlatform::Windows => {
                fallback_binding(&preference.windows_binding, &preference.binding)
            }
            KeybindingPlatform::Linux => preference.linux_binding.as_deref().unwrap_or_else(|| {
                fallback_binding(&preference.windows_binding, &preference.binding)
            }),
            KeybindingPlatform::Mac => {
                fallback_binding(&preference.mac_binding, &preference.binding)
            }
        };
        first_canonical_stroke(binding).as_deref() == Some(candidate.as_str())
    })
}

fn fallback_binding<'a>(platform_binding: &'a str, generic_binding: &'a str) -> &'a str {
    if platform_binding.trim().is_empty() {
        generic_binding
    } else {
        platform_binding
    }
}

fn canonical_shortcut(binding: &str) -> Option<String> {
    let binding = binding.trim();
    if binding.is_empty() {
        return None;
    }
    let mut strokes = Vec::new();
    for stroke in binding.split_whitespace() {
        let mut parts = stroke
            .split(['+', '-'])
            .filter(|part| !part.trim().is_empty())
            .map(|part| match part.trim().to_ascii_lowercase().as_str() {
                "control" => "ctrl".to_owned(),
                "command" | "meta" => "cmd".to_owned(),
                "option" => "alt".to_owned(),
                value if value.starts_with("key") && value.len() == 4 => value[3..].to_owned(),
                value if value.starts_with("digit") && value.len() == 6 => value[5..].to_owned(),
                value => value.to_owned(),
            })
            .collect::<Vec<_>>();
        parts.sort_unstable();
        strokes.push(parts.join("+"));
    }
    (!strokes.is_empty()).then(|| strokes.join(" "))
}

fn first_canonical_stroke(binding: &str) -> Option<String> {
    canonical_shortcut(binding)?
        .split_whitespace()
        .next()
        .map(str::to_owned)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KeybindingPlatform {
    Windows,
    Linux,
    Mac,
}

fn append_keybinding_default(
    keybindings: &mut Item,
    binding: &KeybindingPreference,
) -> AppResult<()> {
    let serialized = toml_edit::ser::to_document(binding)
        .map_err(|source| AppError::configuration_corrupt("Settings").with_source(source))?;
    let table = serialized.as_table().clone();
    match keybindings {
        Item::Value(Value::Array(rows)) => {
            rows.push(Value::InlineTable(table.into_inline_table()));
            Ok(())
        }
        Item::ArrayOfTables(rows) => {
            rows.push(table);
            Ok(())
        }
        _ => Err(AppError::invalid("The shortcut configuration is not a supported array")),
    }
}

fn migrate_missing_snippet_variable_fields(variables: &mut Item) -> bool {
    const DEFAULTS: [(&str, &str); 2] = [("kind", "text"), ("render_strategy", "shellArg")];
    match variables {
        Item::Table(table) => add_missing_table_defaults(table, &DEFAULTS),
        Item::ArrayOfTables(tables) => {
            let mut changed = false;
            for table in tables.iter_mut() {
                changed |= add_missing_table_defaults(table, &DEFAULTS);
            }
            changed
        }
        Item::Value(Value::InlineTable(table)) => add_missing_inline_defaults(table, &DEFAULTS),
        Item::Value(Value::Array(values)) => {
            let mut changed = false;
            for value in values.iter_mut() {
                if let Some(table) = value.as_inline_table_mut() {
                    changed |= add_missing_inline_defaults(table, &DEFAULTS);
                }
            }
            changed
        }
        _ => false,
    }
}

fn add_missing_table_defaults(table: &mut Table, defaults: &[(&str, &str)]) -> bool {
    let mut changed = false;
    for (key, value) in defaults {
        if !table.contains_key(key) {
            table.insert(key, toml_edit::value(*value));
            changed = true;
        }
    }
    changed
}

fn add_missing_inline_defaults(table: &mut InlineTable, defaults: &[(&str, &str)]) -> bool {
    let mut changed = false;
    for (key, value) in defaults {
        if !table.contains_key(key) {
            table.insert(*key, Value::from(*value));
            changed = true;
        }
    }
    changed
}

fn migrate_host_document(document: &mut DocumentMut, schema_version: i64) -> AppResult<bool> {
    if schema_version == HOST_SCHEMA_V3
        && document
            .get("protocol")
            .and_then(Item::as_str)
            .is_some_and(|protocol| {
                !matches!(
                    protocol,
                    "local" | "ssh" | "sftp" | "rdp" | "telnet" | "serial"
                )
            })
    {
        return Ok(false);
    }
    match schema_version {
        HOST_SCHEMA_V3 => return migrate_host_connection_options(document),
        HOST_SCHEMA_V1 => {
            if document.get("protocol").is_some() {
                return Err(AppError::conflict(
                    "Host schema v1 contains protocol, which is a half-migrated state",
                ));
            }
            let protocol = legacy_protocol(document);
            replace_host_schema_version(document)?;
            document
                .as_table_mut()
                .insert("protocol", toml_edit::value(protocol));
        }
        HOST_SCHEMA_V2 => replace_host_schema_version(document)?,
        _ => return Err(AppError::invalid("This host schema_version is not supported")),
    }

    migrate_legacy_serial_fields(document)?;
    if document
        .get("production")
        .is_some_and(|item| item.as_value().and_then(Value::as_bool).is_none())
    {
        return Err(AppError::invalid("The type of the retired host production field is invalid"));
    }
    document.as_table_mut().remove("production");
    migrate_host_connection_options(document)?;
    Ok(true)
}

fn migrate_host_connection_options(document: &mut DocumentMut) -> AppResult<bool> {
    if !matches!(
        document.get("protocol").and_then(Item::as_str),
        Some("ssh" | "sftp")
    ) {
        return Ok(false);
    }
    let Some(ssh_options) = document.get_mut("ssh_options") else {
        return Ok(false);
    };
    let ssh = ssh_options
        .as_table_like_mut()
        .ok_or_else(|| AppError::invalid("The old SSH options are not a supported table"))?;
    let mut changed = false;
    if let Some(terminal) = ssh.get_mut("terminal") {
        for (old, current) in [
            ("terminalType", "term"),
            ("connectTimeoutSeconds", "connect_timeout_seconds"),
            ("keepaliveSeconds", "keepalive_seconds"),
        ] {
            changed |= normalize_alias(terminal, old, current, Path::new("host-options"))?;
        }
    }
    let Some(mut transfer) = ssh.remove("transfer") else {
        return Ok(changed);
    };
    for (old, current) in [
        ("localStartDirectory", "local_start_directory"),
        ("remoteStartDirectory", "remote_start_directory"),
        ("preserveTimestamps", "preserve_mtime"),
        ("followSymlinks", "follow_source_symlinks"),
        ("maxConcurrentTransfers", "concurrency"),
    ] {
        normalize_alias(&mut transfer, old, current, Path::new("host-options"))?;
    }
    let legacy_table = transfer
        .as_table_like_mut()
        .ok_or_else(|| AppError::invalid("The old SFTP options are not a supported table"))?;
    for key in ["local_start_directory", "remote_start_directory"] {
        if legacy_table
            .get(key)
            .and_then(Item::as_str)
            .is_some_and(|path| path.trim().is_empty())
        {
            legacy_table.remove(key);
        }
    }
    if let Some(current) = ssh.get_mut("sftp") {
        let current = current
            .as_table_like_mut()
            .ok_or_else(|| AppError::invalid("The current SFTP options are not a supported table"))?;
        let entries = legacy_table
            .iter()
            .map(|(key, value)| (key.to_owned(), value.clone()))
            .collect::<Vec<_>>();
        for (key, value) in entries {
            if let Some(existing) = current.get(&key) {
                if !same_scalar_value(existing, &value) {
                    return Err(alias_conflict(Path::new("host-options")));
                }
            } else {
                current.insert(&key, value);
            }
        }
    } else {
        ssh.insert("sftp", transfer);
    }
    Ok(true)
}

fn migrate_legacy_serial_fields(document: &mut DocumentMut) -> AppResult<()> {
    let protocol = document
        .get("protocol")
        .and_then(Item::as_str)
        .ok_or_else(|| AppError::invalid("The old host has no valid protocol"))?;
    let serial_tags = parse_legacy_serial_tags(document)?;
    if protocol != "serial" {
        if serial_tags.has_reserved_tag || document.get("serial").is_some() {
            return Err(AppError::invalid("A non-serial host contains serial-only fields"));
        }
        return Ok(());
    }

    validate_legacy_serial_endpoint(document)?;

    if document.get("serial").is_some() {
        return Err(AppError::invalid("The old host already contains an unsupported serial table"));
    }
    let device = serial_tags
        .device
        .or_else(|| {
            document
                .get("host")
                .and_then(Item::as_str)
                .map(str::to_owned)
        })
        .ok_or_else(|| AppError::invalid("The old serial host has no device path"))?;
    let device = device.trim();
    if device.is_empty() || device.chars().any(char::is_control) {
        return Err(AppError::invalid("The old serial device path is invalid"));
    }

    let root = document.as_table_mut();
    let serial = root
        .entry("serial")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| AppError::invalid("The structure of the old host's serial field is invalid"))?;
    serial.insert("device", toml_edit::value(device));
    serial.insert(
        "baud_rate",
        toml_edit::value(i64::from(serial_tags.baud_rate.unwrap_or(9_600))),
    );
    serial.insert(
        "data_bits",
        toml_edit::value(i64::from(serial_tags.data_bits.unwrap_or(8))),
    );
    serial.insert(
        "stop_bits",
        toml_edit::value(i64::from(serial_tags.stop_bits.unwrap_or(1))),
    );
    serial.insert(
        "parity",
        toml_edit::value(serial_tags.parity.unwrap_or("none")),
    );
    serial.insert(
        "flow_control",
        toml_edit::value(serial_tags.flow_control.unwrap_or("none")),
    );
    root.remove("host");
    root.remove("port");
    root.remove("username");
    remove_legacy_serial_tags(root)?;
    Ok(())
}

fn validate_legacy_serial_endpoint(document: &DocumentMut) -> AppResult<()> {
    if !document
        .get("host")
        .is_some_and(|item| item.as_str().is_some())
    {
        return Err(AppError::invalid("The old serial host's host field is missing or has an invalid type"));
    }
    let port = document.get("port").and_then(Item::as_integer);
    if !port.is_some_and(|port| (0..=u16::MAX as i64).contains(&port)) {
        return Err(AppError::invalid("The old serial host's port field is missing or out of range"));
    }
    if !document
        .get("username")
        .is_some_and(|item| item.as_str().is_some())
    {
        return Err(AppError::invalid("The old serial host's username field is missing or has an invalid type"));
    }
    Ok(())
}

#[derive(Default)]
struct LegacySerialTags {
    device: Option<String>,
    baud_rate: Option<u32>,
    data_bits: Option<u8>,
    stop_bits: Option<u8>,
    parity: Option<&'static str>,
    flow_control: Option<&'static str>,
    has_reserved_tag: bool,
}

fn parse_legacy_serial_tags(document: &DocumentMut) -> AppResult<LegacySerialTags> {
    let Some(item) = document.get("tags") else {
        return Ok(LegacySerialTags::default());
    };
    let tags = item
        .as_array()
        .ok_or_else(|| AppError::invalid("Old host tags must be an array of strings"))?;
    let mut parsed = LegacySerialTags::default();
    let mut seen_marker = false;
    for tag in tags.iter() {
        let tag = tag
            .as_str()
            .ok_or_else(|| AppError::invalid("Old host tags can contain only strings"))?;
        let tag = tag.trim();
        let (key, value) = tag
            .split_once(':')
            .map_or((tag, None), |(key, value)| (key.trim(), Some(value.trim())));
        let key = key.to_ascii_lowercase();
        let Some(value) = value else {
            if key == "serial" {
                if seen_marker {
                    return Err(AppError::invalid("The old host declares the serial tag twice"));
                }
                seen_marker = true;
                parsed.has_reserved_tag = true;
            } else if is_reserved_serial_host_tag(&key) {
                return Err(AppError::invalid("An old host serial tag has no value"));
            }
            continue;
        };
        let reserved = match key.as_str() {
            "serial" => {
                return Err(AppError::invalid("The old host serial tag cannot contain a value"));
            }
            "serial-port" => {
                set_legacy_once(
                    &mut parsed.device,
                    value.to_owned(),
                    "The old host declares serial-port twice",
                )?;
                true
            }
            "serial-baud" => {
                let number = value
                    .parse::<u32>()
                    .ok()
                    .filter(|number| (300..=4_000_000).contains(number))
                    .ok_or_else(|| AppError::invalid("The old host serial baud rate is invalid"))?;
                set_legacy_once(
                    &mut parsed.baud_rate,
                    number,
                    "The old host declares serial-baud twice",
                )?;
                true
            }
            "serial-data-bits" => {
                let number = value
                    .parse::<u8>()
                    .ok()
                    .filter(|number| (5..=8).contains(number))
                    .ok_or_else(|| AppError::invalid("The old host serial data bits are invalid"))?;
                set_legacy_once(
                    &mut parsed.data_bits,
                    number,
                    "The old host declares serial-data-bits twice",
                )?;
                true
            }
            "serial-stop-bits" => {
                let number = value
                    .parse::<u8>()
                    .ok()
                    .filter(|number| matches!(number, 1 | 2))
                    .ok_or_else(|| AppError::invalid("The old host serial stop bits are invalid"))?;
                set_legacy_once(
                    &mut parsed.stop_bits,
                    number,
                    "The old host declares serial-stop-bits twice",
                )?;
                true
            }
            "serial-parity" => {
                let canonical = match value.to_ascii_lowercase().as_str() {
                    "none" | "n" => "none",
                    "even" | "e" => "even",
                    "odd" | "o" => "odd",
                    _ => return Err(AppError::invalid("The old host serial parity is invalid")),
                };
                set_legacy_once(
                    &mut parsed.parity,
                    canonical,
                    "The old host declares serial-parity twice",
                )?;
                true
            }
            "serial-flow" => {
                let canonical = match value.to_ascii_lowercase().as_str() {
                    "none" | "n" => "none",
                    "xonxoff" | "x" => "xonxoff",
                    "rtscts" | "r" => "rtscts",
                    _ => return Err(AppError::invalid("The old host serial flow control is invalid")),
                };
                set_legacy_once(
                    &mut parsed.flow_control,
                    canonical,
                    "The old host declares serial-flow twice",
                )?;
                true
            }
            _ => false,
        };
        parsed.has_reserved_tag |= reserved;
    }
    Ok(parsed)
}

fn set_legacy_once<T>(slot: &mut Option<T>, value: T, message: &'static str) -> AppResult<()> {
    if slot.replace(value).is_some() {
        return Err(AppError::invalid(message));
    }
    Ok(())
}

fn remove_legacy_serial_tags(root: &mut Table) -> AppResult<()> {
    let Some(tags) = root.get_mut("tags") else {
        return Ok(());
    };
    let tags = tags
        .as_array_mut()
        .ok_or_else(|| AppError::invalid("Old host tags must be an array of strings"))?;
    tags.retain(|tag| {
        tag.as_str().is_none_or(|tag| {
            let key = tag
                .split_once(':')
                .map_or(tag, |(key, _)| key)
                .trim()
                .to_ascii_lowercase();
            !is_reserved_serial_host_tag(&key)
        })
    });
    Ok(())
}

fn legacy_protocol(document: &DocumentMut) -> &'static str {
    let tags = document
        .get("tags")
        .and_then(Item::as_array)
        .into_iter()
        .flat_map(|tags| tags.iter())
        .filter_map(Value::as_str)
        .map(|tag| tag.trim().to_ascii_lowercase())
        .collect::<Vec<_>>();
    if tags.iter().any(|tag| tag == "serial") {
        "serial"
    } else if tags.iter().any(|tag| tag == "telnet") {
        "telnet"
    } else if tags.iter().any(|tag| tag == "rdp") {
        "rdp"
    } else {
        "ssh"
    }
}

fn replace_host_schema_version(document: &mut DocumentMut) -> AppResult<()> {
    let item = document
        .get_mut("schema_version")
        .and_then(Item::as_value_mut)
        .ok_or_else(|| AppError::invalid("The host schema_version format is invalid"))?;
    let mut replacement = Value::from(HOST_SCHEMA_V3);
    *replacement.decor_mut() = item.decor().clone();
    *item = replacement;
    Ok(())
}

fn normalize_alias(
    item: &mut Item,
    legacy_key: &str,
    canonical_key: &str,
    relative_path: &Path,
) -> AppResult<bool> {
    match item {
        Item::Table(table) => {
            normalize_table_alias(table, legacy_key, canonical_key, relative_path)
        }
        Item::ArrayOfTables(tables) => {
            let mut migrated = false;
            for table in tables.iter_mut() {
                migrated |= normalize_table_alias(table, legacy_key, canonical_key, relative_path)?;
            }
            Ok(migrated)
        }
        Item::Value(Value::InlineTable(table)) => {
            normalize_inline_alias(table, legacy_key, canonical_key, relative_path)
        }
        Item::Value(Value::Array(array)) => {
            let mut migrated = false;
            for value in array.iter_mut() {
                if let Some(table) = value.as_inline_table_mut() {
                    migrated |=
                        normalize_inline_alias(table, legacy_key, canonical_key, relative_path)?;
                }
            }
            Ok(migrated)
        }
        _ => Ok(false),
    }
}

fn normalize_table_alias(
    table: &mut Table,
    legacy_key: &str,
    canonical_key: &str,
    relative_path: &Path,
) -> AppResult<bool> {
    let Some(legacy_value) = table.get(legacy_key).cloned() else {
        return Ok(false);
    };
    if let Some(canonical_value) = table.get(canonical_key) {
        if !same_scalar_value(&legacy_value, canonical_value) {
            return Err(alias_conflict(relative_path));
        }
        table.remove(legacy_key);
        return Ok(true);
    }

    let (old_key, value) = table
        .remove_entry(legacy_key)
        .ok_or_else(|| AppError::conflict("The document changed while the configuration migration read its alias"))?;
    let new_key = Key::new(canonical_key)
        .with_leaf_decor(old_key.leaf_decor().clone())
        .with_dotted_decor(old_key.dotted_decor().clone());
    table.insert_formatted(&new_key, value);
    Ok(true)
}

fn normalize_inline_alias(
    table: &mut InlineTable,
    legacy_key: &str,
    canonical_key: &str,
    relative_path: &Path,
) -> AppResult<bool> {
    let Some(legacy_value) = table.get(legacy_key).cloned() else {
        return Ok(false);
    };
    if let Some(canonical_value) = table.get(canonical_key) {
        if !same_scalar_value(
            &Item::Value(legacy_value),
            &Item::Value(canonical_value.clone()),
        ) {
            return Err(alias_conflict(relative_path));
        }
        table.remove(legacy_key);
        return Ok(true);
    }

    let (old_key, value) = table
        .remove_entry(legacy_key)
        .ok_or_else(|| AppError::conflict("The document changed while the configuration migration read its alias"))?;
    let new_key = Key::new(canonical_key)
        .with_leaf_decor(old_key.leaf_decor().clone())
        .with_dotted_decor(old_key.dotted_decor().clone());
    table.insert_formatted(&new_key, value);
    Ok(true)
}

fn same_scalar_value(left: &Item, right: &Item) -> bool {
    let (Some(left), Some(right)) = (left.as_value(), right.as_value()) else {
        return false;
    };
    match (left, right) {
        (Value::String(left), Value::String(right)) => left.value() == right.value(),
        (Value::Integer(left), Value::Integer(right)) => left.value() == right.value(),
        (Value::Float(left), Value::Float(right)) => left.value() == right.value(),
        (Value::Boolean(left), Value::Boolean(right)) => left.value() == right.value(),
        (Value::Datetime(left), Value::Datetime(right)) => left.value() == right.value(),
        _ => false,
    }
}

fn alias_conflict(_relative_path: &Path) -> AppError {
    AppError::conflict("The configuration has both old and new fields with different values; the migration was refused")
}

fn plan_config_guide_edit(root: &Path, edits: &mut Vec<super::FileEdit>) -> AppResult<()> {
    let relative_path = PathBuf::from("dustterm-config.md");
    let absolute_path = root.join(&relative_path);
    let metadata = match fs::symlink_metadata(&absolute_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(storage_error("Reading the configuration guide metadata failed", error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Ok(());
    }
    let before =
        fs::read(&absolute_path).map_err(|error| storage_error("Reading the configuration guide failed", error))?;
    if !is_outdated_config_guide(&before) {
        return Ok(());
    }
    let after = configuration::managed_config_guide();
    if before != after {
        edits.push(super::FileEdit {
            relative_path,
            before: Some(before),
            after,
        });
    }
    Ok(())
}

pub(super) fn plan_current_config_guide_edit(root: &Path) -> AppResult<Option<super::FileEdit>> {
    let mut edits = Vec::new();
    plan_config_guide_edit(root, &mut edits)?;
    Ok(edits.pop())
}

/// A guide written by an older version and not edited since. The first line holds the checksum of
/// the rest, so an edited guide does not pass and is kept.
pub(super) fn is_outdated_config_guide(contents: &[u8]) -> bool {
    use dustterm_application::preferences::CONFIG_GUIDE_REVISION;
    configuration::config_guide_marker(contents)
        .is_some_and(|(revision, _)| revision <= CONFIG_GUIDE_REVISION)
        && contents != configuration::managed_config_guide()
}

fn storage_error<E>(context: &'static str, source: E) -> AppError
where
    E: std::error::Error + Send + Sync + 'static,
{
    AppError::infrastructure_with_source(context, source)
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_configuration_unit.rs"]
mod tests;
