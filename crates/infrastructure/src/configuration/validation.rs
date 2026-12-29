//! Checks the configuration at startup.

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::connections::management::{
    AuthenticationFieldError, AuthenticationFieldPresence,
    validate_authentication_fields_for_protocol_name,
};
use dustterm_application::AppResult;
use dustterm_application::connections::management::{
    host_note_is_valid, is_reserved_serial_host_tag,
    validate_local_environment_reference,
};
use dustterm_application::preferences::{
    ConfigurationValidationDiagnostic, ConfigurationValidationReport, ConfigurationValidationScope,
    ConfigurationValidationSeverity,
};
use dustterm_domain::{
    connections::{CredentialRef, is_valid_private_key_path_str},
    identity::HostId,
    preferences::{
        ConfigDocumentPath, ConfigurationIssue, ConfigurationIssueKind, ConfigurationMode,
        ConfigurationRecoveryState,
    },
};

use super::{read_configuration_file, safe_relative_path, unreadable_issue};

const SETTINGS_SCHEMA_VERSION: i64 = 1;
const HOST_SCHEMA_VERSION: i64 = 3;

pub(super) fn inspect_startup_configuration(
    root: &Path,
) -> ConfigurationRecoveryState {
    let mut issues = Vec::new();
    inspect_startup_file(
        root,
        Path::new("settings.toml"),
        ConfigDocumentPath::Settings,
        &mut issues,
    );

    inspect_startup_file(
        root,
        Path::new("hosts/groups.toml"),
        ConfigDocumentPath::HostGroups,
        &mut issues,
    );
    inspect_startup_directory(
        root,
        "profiles",
        ConfigDirectoryKind::Profiles,
        &mut issues,
    );
    inspect_startup_directory(
        root,
        "hosts",
        ConfigDirectoryKind::Hosts,
        &mut issues,
    );
    inspect_startup_directory(
        root,
        "snippets",
        ConfigDirectoryKind::Snippets,
        &mut issues,
    );
    inspect_startup_directory(
        root,
        "workflows",
        ConfigDirectoryKind::Workflows,
        &mut issues,
    );
    issues.sort_by(|left, right| left.relative_path.cmp(&right.relative_path));

    let mode = if issues.is_empty() {
        ConfigurationMode::ReadWrite
    } else {
        ConfigurationMode::ReadOnlyRecovery
    };
    ConfigurationRecoveryState { mode, issues }
}

fn inspect_startup_directory(
    root: &Path,
    relative_directory: &str,
    kind: ConfigDirectoryKind,
    issues: &mut Vec<ConfigurationIssue>,
) {
    let directory = root.join(relative_directory);
    let entry_metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        Err(_) => {
            issues.push(unreadable_issue(relative_directory.to_owned()));
            return;
        }
    };
    let metadata = if entry_metadata.file_type().is_symlink() {
        match fs::metadata(&directory) {
            Ok(metadata) => metadata,
            Err(_) => {
                issues.push(unreadable_issue(relative_directory.to_owned()));
                return;
            }
        }
    } else {
        entry_metadata
    };
    if !metadata.is_dir() {
        issues.push(unreadable_issue(relative_directory.to_owned()));
        return;
    }

    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(_) => {
            issues.push(unreadable_issue(relative_directory.to_owned()));
            return;
        }
    };
    let mut entries = entries.collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.as_ref().map(|entry| entry.file_name()).ok());
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                issues.push(unreadable_issue(relative_directory.to_owned()));
                continue;
            }
        };
        let path = entry.path();
        if path.extension() != Some(OsStr::new("toml")) {
            continue;
        }
        if kind == ConfigDirectoryKind::Hosts && entry.file_name() == OsStr::new("groups.toml") {
            continue;
        }

        let relative = PathBuf::from(relative_directory).join(entry.file_name());
        let display_path = safe_relative_path(&relative);
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => {
                issues.push(unreadable_issue(display_path));
                continue;
            }
        };
        if !file_type.is_file() && !file_type.is_symlink() {
            issues.push(unreadable_issue(display_path));
            continue;
        }
        let Some(id) = path.file_stem().and_then(OsStr::to_str) else {
            issues.push(unreadable_issue(display_path));
            continue;
        };
        inspect_startup_file(root, &relative, kind.document_path(id), issues);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfigDirectoryKind {
    Profiles,
    Hosts,
    Snippets,
    Workflows,
}

impl ConfigDirectoryKind {
    fn document_path(self, id: &str) -> ConfigDocumentPath {
        match self {
            Self::Profiles => ConfigDocumentPath::Profile(id.to_owned()),
            Self::Hosts => ConfigDocumentPath::Host(id.to_owned()),
            Self::Snippets => ConfigDocumentPath::Snippet(id.to_owned()),
            Self::Workflows => ConfigDocumentPath::Workflow(id.to_owned()),
        }
    }
}

struct ValidationFile {
    path: ConfigDocumentPath,
    relative: PathBuf,
    label: String,
}

pub(super) fn validate_configuration_root(
    root: &Path,
    requested: ConfigurationValidationScope,
) -> AppResult<ConfigurationValidationReport> {
    let mut report = ConfigurationValidationReport::new(requested);
    let needs_groups = requested.includes(ConfigurationValidationScope::Profiles)
        || requested.includes(ConfigurationValidationScope::Hosts);
    let groups_value = needs_groups.then(|| {
        read_validation_document(
            root,
            ConfigDocumentPath::HostGroups,
            Path::new("hosts/groups.toml"),
            ConfigurationValidationScope::Hosts,
            &mut report,
        )
    });
    let group_entries = groups_value
        .as_ref()
        .and_then(Option::as_ref)
        .and_then(|value| value.get("groups"))
        .and_then(toml::Value::as_array);
    let mut group_ids = std::collections::BTreeSet::new();
    if let Some(entries) = group_entries {
        for entry in entries {
            if let Some(id) = entry.get("id").and_then(toml::Value::as_str) {
                group_ids.insert(id.to_owned());
            }
        }
    }

    if requested.includes(ConfigurationValidationScope::Settings) {
        let settings = read_validation_document(
            root,
            ConfigDocumentPath::Settings,
            Path::new("settings.toml"),
            ConfigurationValidationScope::Settings,
            &mut report,
        );
        report.record_checked(
            ConfigurationValidationScope::Settings,
            "settings.toml",
            if settings.is_some() {
                "settings loaded"
            } else {
                "settings defaults active"
            },
        );
    }

    if requested.includes(ConfigurationValidationScope::Profiles) {
        let files = validation_directory_files(
            root,
            "profiles",
            ConfigDirectoryKind::Profiles,
            &mut report,
        );
        let mut loaded = 0usize;
        for file in files {
            let Some(value) = read_validation_document(
                root,
                file.path,
                &file.relative,
                ConfigurationValidationScope::Profiles,
                &mut report,
            ) else {
                continue;
            };
            loaded += 1;
            if value
                .get("sidebar_group_id")
                .and_then(toml::Value::as_str)
                .is_some_and(|group_id| !group_ids.contains(group_id))
            {
                report.record(ConfigurationValidationDiagnostic {
                    severity: ConfigurationValidationSeverity::Error,
                    scope: ConfigurationValidationScope::Profiles,
                    path: file.label,
                    message: "sidebar_group_id does not reference hosts/groups.toml".into(),
                    line: None,
                    column: None,
                    key: Some("sidebar_group_id".to_owned()),
                    recovery: Some(
                        "Add the group to hosts/groups.toml or clear sidebar_group_id.".to_owned(),
                    ),
                });
            }
        }
        report.record_checked(
            ConfigurationValidationScope::Profiles,
            "profiles/*.toml",
            format!("{loaded} profile(s) loaded"),
        );
    }

    if requested.includes(ConfigurationValidationScope::Hosts) {
        let raw_group_count = group_entries.map_or(0, |entries| entries.len());
        report.record_checked(
            ConfigurationValidationScope::Hosts,
            "hosts/groups.toml",
            format!("{raw_group_count} group(s) loaded"),
        );
        if let Some(entries) = group_entries {
            let mut seen = std::collections::BTreeSet::new();
            for entry in entries {
                let Some(id) = entry.get("id").and_then(toml::Value::as_str) else {
                    continue;
                };
                if !seen.insert(id) {
                    report.record(ConfigurationValidationDiagnostic {
                        severity: ConfigurationValidationSeverity::Error,
                        scope: ConfigurationValidationScope::Hosts,
                        path: "hosts/groups.toml".into(),
                        message: "duplicate group id".into(),
                        line: None,
                        column: None,
                        key: Some("id".to_owned()),
                        recovery: Some("Keep each hosts/groups.toml group id unique.".to_owned()),
                    });
                }
            }
        }
        let files =
            validation_directory_files(root, "hosts", ConfigDirectoryKind::Hosts, &mut report);
        let mut loaded = 0usize;
        for file in files {
            let Some(value) = read_validation_document(
                root,
                file.path,
                &file.relative,
                ConfigurationValidationScope::Hosts,
                &mut report,
            ) else {
                continue;
            };
            loaded += 1;
            if value
                .get("protocol")
                .and_then(toml::Value::as_str)
                .is_some_and(|protocol| !is_builtin_host_type(protocol))
            {
                report.record(ConfigurationValidationDiagnostic {
                    severity: ConfigurationValidationSeverity::Warning,
                    scope: ConfigurationValidationScope::Hosts,
                    path: file.label.clone(),
                    message: "This host type is not supported; the original configuration was kept".into(),
                    line: None,
                    column: None,
                    key: Some("protocol".into()),
                    recovery: None,
                });
            }
            if value
                .get("group_id")
                .and_then(toml::Value::as_str)
                .is_some_and(|group_id| !group_ids.contains(group_id))
            {
                report.record(ConfigurationValidationDiagnostic {
                    severity: ConfigurationValidationSeverity::Error,
                    scope: ConfigurationValidationScope::Hosts,
                    path: file.label,
                    message: "group_id does not reference hosts/groups.toml".into(),
                    line: None,
                    column: None,
                    key: Some("group_id".to_owned()),
                    recovery: Some(
                        "Add the group to hosts/groups.toml or clear group_id.".to_owned(),
                    ),
                });
            }
        }
        report.record_checked(
            ConfigurationValidationScope::Hosts,
            "hosts/*.toml",
            format!("{loaded} public host file(s) loaded"),
        );
    }

    if requested.includes(ConfigurationValidationScope::Snippets) {
        let files = validation_directory_files(
            root,
            "snippets",
            ConfigDirectoryKind::Snippets,
            &mut report,
        );
        let mut loaded = 0usize;
        for file in files {
            if read_validation_document(
                root,
                file.path,
                &file.relative,
                ConfigurationValidationScope::Snippets,
                &mut report,
            )
            .is_some()
            {
                loaded += 1;
            }
        }
        report.record_checked(
            ConfigurationValidationScope::Snippets,
            "snippets/*.toml",
            format!("{loaded} snippet(s) loaded"),
        );
    }

    if requested.includes(ConfigurationValidationScope::Workflows) {
        let files = validation_directory_files(
            root,
            "workflows",
            ConfigDirectoryKind::Workflows,
            &mut report,
        );
        let mut loaded = 0usize;
        for file in files {
            let label = file.label.clone();
            let Some(value) = read_validation_document(
                root,
                file.path,
                &file.relative,
                ConfigurationValidationScope::Workflows,
                &mut report,
            ) else {
                continue;
            };
            loaded += 1;
            validate_workflow_sequence(&value, &label, &mut report);
        }
        report.record_checked(
            ConfigurationValidationScope::Workflows,
            "workflows/*.toml",
            format!("{loaded} workflow(s) loaded"),
        );
    }

    if requested.includes(ConfigurationValidationScope::Profiles)
        && root
            .join(super::profile_default_transaction::profile_default_journal_path())
            .exists()
    {
        report.record(ConfigurationValidationDiagnostic {
            severity: ConfigurationValidationSeverity::Error,
            scope: ConfigurationValidationScope::Profiles,
            path: ".storage-transactions/profile-default.json".into(),
            message: "default profile transaction needs recovery".into(),
            line: None,
            column: None,
            key: None,
            recovery: Some(
                "Restart the application to recover the pending profile transaction.".to_owned(),
            ),
        });
    }
    Ok(report)
}

fn read_validation_document(
    root: &Path,
    document_path: ConfigDocumentPath,
    relative: &Path,
    scope: ConfigurationValidationScope,
    report: &mut ConfigurationValidationReport,
) -> Option<toml::Value> {
    let label = safe_relative_path(relative);
    let absolute = root.join(relative);
    let source = match read_configuration_file(&absolute) {
        Ok(Some(source)) => source,
        Ok(None) => return None,
        Err(_) => {
            report.record(ConfigurationValidationDiagnostic {
                severity: ConfigurationValidationSeverity::Error,
                scope,
                path: label,
                message: "The configuration file cannot be read".into(),
                line: None,
                column: None,
                key: None,
                recovery: Some("Check the file permissions or restore this file from a backup.".to_owned()),
            });
            return None;
        }
    };
    if let Err(failure) = validate_document(&document_path, &source) {
        report.record(ConfigurationValidationDiagnostic {
            severity: ConfigurationValidationSeverity::Error,
            scope,
            path: label,
            message: failure.message.into(),
            line: failure.line,
            column: failure.column,
            key: None,
            recovery: Some("Fix the files in the report, then run the configuration check again.".to_owned()),
        });
        return None;
    }
    match toml::from_str(&source) {
        Ok(value) => Some(value),
        Err(_) => {
            report.record(ConfigurationValidationDiagnostic {
                severity: ConfigurationValidationSeverity::Error,
                scope,
                path: label,
                message: "The configuration document cannot be parsed".into(),
                line: None,
                column: None,
                key: None,
                recovery: Some("Fix the files in the report, then run the configuration check again.".to_owned()),
            });
            None
        }
    }
}

fn validation_directory_files(
    root: &Path,
    relative_directory: &str,
    kind: ConfigDirectoryKind,
    report: &mut ConfigurationValidationReport,
) -> Vec<ValidationFile> {
    let scope = match kind {
        ConfigDirectoryKind::Profiles => ConfigurationValidationScope::Profiles,
        ConfigDirectoryKind::Hosts => ConfigurationValidationScope::Hosts,
        ConfigDirectoryKind::Snippets => ConfigurationValidationScope::Snippets,
        ConfigDirectoryKind::Workflows => ConfigurationValidationScope::Workflows,
    };
    let directory = root.join(relative_directory);
    let link_metadata = match fs::symlink_metadata(&directory) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => {
            report.record(ConfigurationValidationDiagnostic {
                severity: ConfigurationValidationSeverity::Error,
                scope,
                path: relative_directory.into(),
                message: "The configuration directory cannot be read".into(),
                line: None,
                column: None,
                key: None,
                recovery: Some("Check the directory permissions or restore the configuration directory from a backup.".to_owned()),
            });
            return Vec::new();
        }
    };
    let metadata = if link_metadata.file_type().is_symlink() {
        match fs::metadata(&directory) {
            Ok(metadata) => metadata,
            Err(_) => {
                report.record(ConfigurationValidationDiagnostic {
                    severity: ConfigurationValidationSeverity::Error,
                    scope,
                    path: relative_directory.into(),
                    message: "The configuration directory link cannot be read".into(),
                    line: None,
                    column: None,
                    key: None,
                    recovery: Some("Fix the directory link or restore the configuration directory from a backup.".to_owned()),
                });
                return Vec::new();
            }
        }
    } else {
        link_metadata
    };
    if !metadata.is_dir() {
        report.record(ConfigurationValidationDiagnostic {
            severity: ConfigurationValidationSeverity::Error,
            scope,
            path: relative_directory.into(),
            message: "The configuration path is not a directory".into(),
            line: None,
            column: None,
            key: None,
            recovery: Some("Restore this path as a configuration directory.".to_owned()),
        });
        return Vec::new();
    }
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(_) => {
            report.record(ConfigurationValidationDiagnostic {
                severity: ConfigurationValidationSeverity::Error,
                scope,
                path: relative_directory.into(),
                message: "The configuration directory cannot be read".into(),
                line: None,
                column: None,
                key: None,
                recovery: Some("Check the directory permissions or restore the configuration directory from a backup.".to_owned()),
            });
            return Vec::new();
        }
    };
    let mut entries = entries.collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.as_ref().map(|entry| entry.file_name()).ok());
    let mut files = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => {
                report.record(ConfigurationValidationDiagnostic {
                    severity: ConfigurationValidationSeverity::Error,
                    scope,
                    path: relative_directory.into(),
                    message: "The configuration directory contains an item that cannot be read".into(),
                    line: None,
                    column: None,
                    key: None,
                    recovery: Some("Check the directory permissions and run the configuration check again.".to_owned()),
                });
                continue;
            }
        };
        let path = entry.path();
        if path.extension() != Some(OsStr::new("toml"))
            || (kind == ConfigDirectoryKind::Hosts
                && entry.file_name() == OsStr::new("groups.toml"))
        {
            continue;
        }
        let relative = PathBuf::from(relative_directory).join(entry.file_name());
        let label = safe_relative_path(&relative);
        let Some(id) = path.file_stem().and_then(OsStr::to_str) else {
            report.record(ConfigurationValidationDiagnostic {
                severity: ConfigurationValidationSeverity::Error,
                scope,
                path: label,
                message: "The configuration file name is invalid".into(),
                line: None,
                column: None,
                key: None,
                recovery: Some("Rename the file to a valid configuration ID, then try again.".to_owned()),
            });
            continue;
        };
        files.push(ValidationFile {
            path: kind.document_path(id),
            relative,
            label,
        });
    }
    files
}

fn validate_workflow_sequence(
    value: &toml::Value,
    path: &str,
    report: &mut ConfigurationValidationReport,
) {
    let Some(steps) = value.get("steps").and_then(toml::Value::as_array) else {
        return;
    };
    let mut ids = std::collections::BTreeSet::new();
    let mut previous_sort_order = None;
    for step in steps {
        let Some(table) = step.as_table() else {
            continue;
        };
        if let Some(id) = table.get("id").and_then(toml::Value::as_str)
            && !ids.insert(id)
        {
            report.record(ConfigurationValidationDiagnostic {
                severity: ConfigurationValidationSeverity::Error,
                scope: ConfigurationValidationScope::Workflows,
                path: path.into(),
                message: "duplicate workflow step id".into(),
                line: None,
                column: None,
                key: Some("steps.id".to_owned()),
                recovery: Some("Make each workflow step id unique within the workflow.".to_owned()),
            });
        }
        if let Some(sort_order) = table.get("sort_order").and_then(toml::Value::as_integer) {
            if previous_sort_order.is_some_and(|previous| sort_order <= previous) {
                report.record(ConfigurationValidationDiagnostic {
                    severity: ConfigurationValidationSeverity::Error,
                    scope: ConfigurationValidationScope::Workflows,
                    path: path.into(),
                    message: "workflow step sort_order must increase".into(),
                    line: None,
                    column: None,
                    key: Some("steps.sort_order".to_owned()),
                    recovery: Some(
                        "Sort workflow steps by increasing sort_order values.".to_owned(),
                    ),
                });
            }
            previous_sort_order = Some(sort_order);
        }
    }
}

fn inspect_startup_file(
    root: &Path,
    relative: &Path,
    document_path: ConfigDocumentPath,
    issues: &mut Vec<ConfigurationIssue>,
) {
    let display_path = safe_relative_path(relative);
    let absolute = root.join(relative);
    let source = match read_configuration_file(&absolute) {
        Ok(Some(source)) => source,
        Ok(None) => return,
        Err(_) => {
            issues.push(unreadable_issue(display_path));
            return;
        }
    };
    if let Err(error) = validate_document(&document_path, &source) {
        issues.push(ConfigurationIssue {
            relative_path: display_path,
            kind: error.kind,
            line: error.line,
            column: error.column,
        });
    }
}

pub(super) fn validate_document(
    path: &ConfigDocumentPath,
    source: &str,
) -> Result<(), ValidationFailure> {
    let value = toml::from_str::<toml::Value>(source).map_err(|error| {
        let (line, column) = error
            .span()
            .map(|span| line_column(source, span.start))
            .map_or((None, None), |(line, column)| (Some(line), Some(column)));
        ValidationFailure::with_source(ConfigurationIssueKind::MalformedToml, line, column, error)
    })?;
    let table = value.as_table().ok_or_else(|| {
        ValidationFailure::plain(
            ConfigurationIssueKind::MalformedToml,
            Some(1),
            Some(1),
            "The TOML root must be a table",
        )
    })?;
    if path.relative_path().is_err() {
        return Err(ValidationFailure::plain(
            ConfigurationIssueKind::MalformedToml,
            Some(1),
            Some(1),
            "This configuration file name is not supported",
        ));
    }
    let expected = if matches!(path, ConfigDocumentPath::Host(_)) {
        HOST_SCHEMA_VERSION
    } else {
        SETTINGS_SCHEMA_VERSION
    };
    let schema_version = table
        .get("schema_version")
        .and_then(toml::Value::as_integer)
        .ok_or_else(|| {
            ValidationFailure::plain(
                ConfigurationIssueKind::UnsupportedSchema,
                Some(1),
                Some(1),
                "The configuration has no valid schema_version",
            )
        })?;
    if schema_version != expected {
        return Err(ValidationFailure::plain(
            ConfigurationIssueKind::UnsupportedSchema,
            Some(1),
            Some(1),
            "This configuration schema_version is not supported",
        ));
    }

    if let Some(expected_id) = document_id(path)
        && table.get("id").and_then(toml::Value::as_str) != Some(expected_id)
    {
        return Err(ValidationFailure::plain(
            ConfigurationIssueKind::MalformedToml,
            Some(1),
            Some(1),
            "The id in the configuration file must match its file name",
        ));
    }
    match path {
        ConfigDocumentPath::Settings => validate_settings_fields(source)?,
        ConfigDocumentPath::Profile(_) => validate_profile_fields(table)?,
        ConfigDocumentPath::HostGroups => validate_host_groups(table)?,
        ConfigDocumentPath::Host(_) => {
            let protocol = table
                .get("protocol")
                .and_then(toml::Value::as_str)
                .ok_or_else(|| {
                    ValidationFailure::plain(
                        ConfigurationIssueKind::MalformedToml,
                        Some(1),
                        Some(1),
                        "A host must declare its protocol explicitly",
                    )
                })?;
            if is_builtin_host_type(protocol) {
                validate_builtin_host_configuration(protocol, &value)?;
            } else {
                validate_unsupported_host_configuration(table)?;
            }
            if contains_inline_secret(&value) {
                return Err(ValidationFailure::plain(
                    ConfigurationIssueKind::MalformedToml,
                    Some(1),
                    Some(1),
                    "Host credentials must be referenced through the vault",
                ));
            }
        }
        ConfigDocumentPath::Snippet(_) => validate_snippet_fields(table)?,
        ConfigDocumentPath::Workflow(_) => validate_workflow_fields(table)?,
    }
    Ok(())
}

pub(crate) fn is_builtin_host_type(protocol: &str) -> bool {
    matches!(
        protocol,
        "ssh" | "sftp" | "telnet" | "serial" | "local"
    )
}

pub(super) fn validate_builtin_host_configuration(
    protocol: &str,
    value: &toml::Value,
) -> Result<(), ValidationFailure> {
    let table = value
        .as_table()
        .ok_or_else(|| invalid_configuration_shape("The host configuration must be a table"))?;
    if table.get("protocol").and_then(toml::Value::as_str) != Some(protocol) {
        return Err(invalid_configuration_shape("The host type does not match the codec"));
    }
    if protocol == "local" {
        validate_local_host_fields(table)
    } else {
        validate_host_fields(table, protocol)
    }
}

fn validate_unsupported_host_configuration(
    table: &toml::map::Map<String, toml::Value>,
) -> Result<(), ValidationFailure> {
    validate_required_fields(
        table,
        &[
            ("name", ValueKind::String),
            ("sort_order", ValueKind::Integer),
            ("created_at", ValueKind::String),
            ("updated_at", ValueKind::String),
        ],
        "A host field is missing or has an invalid type",
    )?;
    // Remote desktop hosts were built in, so they have no provider fields.
    if table.get("protocol").and_then(toml::Value::as_str) != Some("rdp") {
        validate_required_fields(
            table,
            &[
                ("provider_id", ValueKind::String),
                ("configuration_version", ValueKind::Integer),
                ("configuration", ValueKind::Table),
            ],
            "A host field is missing or has an invalid type",
        )?;
    }
    validate_optional_fields(
        table,
        &[("group_id", ValueKind::String)],
        "The host group is invalid",
    )?;
    Ok(())
}

fn validate_settings_fields(source: &str) -> Result<(), ValidationFailure> {
    let settings = super::settings::decode_settings(source).map_err(|error| {
        let (line, column) = error
            .span()
            .map(|span| line_column(source, span.start))
            .map_or((None, None), |(line, column)| (Some(line), Some(column)));
        ValidationFailure::with_source(ConfigurationIssueKind::MalformedToml, line, column, error)
    })?;
    settings
        .validated()
        .map(|_| ())
        .map_err(|source| ValidationFailure {
            kind: ConfigurationIssueKind::MalformedToml,
            line: None,
            column: None,
            message: "The setting field or value is invalid",
            source: Some(Box::new(source)),
        })
}

fn validate_profile_fields(
    table: &toml::map::Map<String, toml::Value>,
) -> Result<(), ValidationFailure> {
    if table.contains_key("sidebar_group_id") {
        return Err(invalid_configuration_shape("Profiles do not support host groups"));
    }
    let required = [
        ("id", ValueKind::String),
        ("name", ValueKind::String),
        ("shell", ValueKind::String),
        ("is_default", ValueKind::Boolean),
        ("sort_order", ValueKind::Integer),
        ("created_at", ValueKind::String),
        ("updated_at", ValueKind::String),
    ];
    for (field, kind) in required {
        let matches = table.get(field).is_some_and(|value| kind.matches(value));
        if !matches {
            return Err(ValidationFailure::plain(
                ConfigurationIssueKind::MalformedToml,
                Some(1),
                Some(1),
                "The profile lacks a valid required field",
            ));
        }
    }
    Ok(())
}

fn validate_local_host_fields(
    table: &toml::map::Map<String, toml::Value>,
) -> Result<(), ValidationFailure> {
    validate_required_fields(
        table,
        &[
            ("id", ValueKind::String),
            ("name", ValueKind::String),
            ("sort_order", ValueKind::Integer),
            ("created_at", ValueKind::String),
            ("updated_at", ValueKind::String),
            ("local", ValueKind::Table),
        ],
        "A local host field is missing or has an invalid type",
    )?;
    validate_optional_fields(
        table,
        &[
            ("group_id", ValueKind::String),
            ("icon", ValueKind::String),
            ("migration_origin", ValueKind::String),
        ],
        "The local host metadata type is invalid",
    )?;
    if [
        "host",
        "port",
        "username",
        "auth_type",
        "credential_ref",
        "secret_ref",
        "key_passphrase_ref",
        "serial",
        "ssh_options",
        "rdp_options",
        "env",
        "environment",
    ]
    .iter()
    .any(|field| table.contains_key(*field))
    {
        return Err(invalid_configuration_shape(
            "A local host cannot contain a remote connection or plain-text environment",
        ));
    }
    let Some(local) = table.get("local").and_then(toml::Value::as_table) else {
        return Err(invalid_configuration_shape("The local host start configuration is invalid"));
    };
    if local.contains_key("env") || local.contains_key("environment") {
        return Err(invalid_configuration_shape(
            "The local host environment must use a vault reference",
        ));
    }
    validate_required_fields(
        local,
        &[
            ("shell", ValueKind::String),
            ("args", ValueKind::StringArray),
        ],
        "A local host start field is invalid",
    )?;
    validate_optional_fields(
        local,
        &[
            ("cwd", ValueKind::String),
            ("environment_ref", ValueKind::String),
        ],
        "A local host start field type is invalid",
    )?;
    let shell = local
        .get("shell")
        .and_then(toml::Value::as_str)
        .unwrap_or_default();
    let name = table
        .get("name")
        .and_then(toml::Value::as_str)
        .unwrap_or_default();
    if name.trim().is_empty()
        || name.len() > 256
        || name.contains('\0')
        || shell.trim().is_empty()
        || shell.len() > 1024
        || shell.contains('\0')
        || local
            .get("cwd")
            .and_then(toml::Value::as_str)
            .is_some_and(|cwd| cwd.len() > 4096 || cwd.contains('\0'))
        || local
            .get("args")
            .and_then(toml::Value::as_array)
            .is_some_and(|args| {
                args.iter().any(|arg| {
                    arg.as_str()
                        .is_none_or(|arg| arg.len() > 16 * 1024 || arg.contains('\0'))
                })
            })
    {
        return Err(invalid_configuration_shape("A local host start field exceeds the limit"));
    }
    if let Some(origin) = table.get("migration_origin").and_then(toml::Value::as_str)
        && (origin.len() != 64
            || !origin
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    {
        return Err(invalid_configuration_shape("The local host's migration source marker is invalid"));
    }
    if let Some(raw) = local.get("environment_ref").and_then(toml::Value::as_str) {
        let host_id = table
            .get("id")
            .and_then(toml::Value::as_str)
            .and_then(|id| HostId::parse(id).ok())
            .ok_or_else(|| invalid_configuration_shape("The local host identifier is invalid"))?;
        let reference = CredentialRef::new(raw)
            .map_err(|_| invalid_configuration_shape("The local host environment reference is invalid"))?;
        validate_local_environment_reference(&host_id, &reference)
            .map_err(|_| invalid_configuration_shape("The local host environment reference does not match"))?;
    }
    Ok(())
}

fn validate_host_groups(
    table: &toml::map::Map<String, toml::Value>,
) -> Result<(), ValidationFailure> {
    let Some(groups) = table.get("groups") else {
        return Ok(());
    };
    let Some(groups) = groups.as_array() else {
        return Err(invalid_configuration_shape("The host group list type is invalid"));
    };
    for group in groups {
        let Some(group) = group.as_table() else {
            return Err(invalid_configuration_shape("The host group structure is invalid"));
        };
        validate_required_fields(
            group,
            &[
                ("id", ValueKind::String),
                ("name", ValueKind::String),
                ("sort_order", ValueKind::Integer),
                ("created_at", ValueKind::String),
                ("updated_at", ValueKind::String),
            ],
            "A host group field is missing or has an invalid type",
        )?;
    }
    Ok(())
}

fn validate_host_fields(
    table: &toml::map::Map<String, toml::Value>,
    protocol: &str,
) -> Result<(), ValidationFailure> {
    validate_required_fields(
        table,
        &[
            ("id", ValueKind::String),
            ("name", ValueKind::String),
            ("auth_type", ValueKind::String),
            ("sort_order", ValueKind::Integer),
            ("created_at", ValueKind::String),
            ("updated_at", ValueKind::String),
        ],
        "A host field is missing or has an invalid type",
    )?;

    if protocol == "serial" {
        if ["host", "port", "username"]
            .iter()
            .any(|field| table.contains_key(*field))
        {
            return Err(invalid_configuration_shape(
                "A serial host must not also declare network endpoint fields",
            ));
        }
        validate_serial_fields(table)?;
    } else {
        validate_required_fields(
            table,
            &[
                ("host", ValueKind::String),
                ("port", ValueKind::Integer),
                ("username", ValueKind::String),
            ],
            "A network host endpoint field is missing or has an invalid type",
        )?;
        let port = table.get("port").and_then(toml::Value::as_integer);
        if !port.is_some_and(|port| (1..=u16::MAX as i64).contains(&port)) {
            return Err(invalid_configuration_shape("The host port type is invalid"));
        }
        if table.contains_key("serial") {
            return Err(invalid_configuration_shape("A non-serial host must not declare the serial table"));
        }
    }
    validate_optional_fields(
        table,
        &[
            ("group_id", ValueKind::String),
            ("icon", ValueKind::String),
            ("credential_ref", ValueKind::String),
            ("secret_ref", ValueKind::String),
            ("key_passphrase_ref", ValueKind::String),
            ("note", ValueKind::String),
            ("tags", ValueKind::StringArray),
            ("ssh_options", ValueKind::Table),
            ("rdp_options", ValueKind::Table),
            ("serial", ValueKind::Table),
        ],
        "The host extension field type is invalid",
    )?;
    validate_host_auth_fields(table, protocol)?;
    if table
        .get("note")
        .and_then(toml::Value::as_str)
        .is_some_and(|note| !host_note_is_valid(note))
    {
        return Err(invalid_configuration_shape(
            "Host notes cannot exceed 4096 characters or contain unsupported control characters",
        ));
    }
    if table
        .get("tags")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .any(is_reserved_serial_host_tag)
    {
        return Err(invalid_configuration_shape(
            "Serial parameters must use the serial table; tags can hold only user tags",
        ));
    }
    validate_host_connection_options(table)?;
    Ok(())
}

fn validate_host_auth_fields(
    table: &toml::map::Map<String, toml::Value>,
    protocol: &str,
) -> Result<(), ValidationFailure> {
    let auth_type = table
        .get("auth_type")
        .and_then(toml::Value::as_str)
        .unwrap_or_default();
    if table
        .get("credential_ref")
        .and_then(toml::Value::as_str)
        .is_some_and(|path| !is_valid_private_key_path_str(path))
    {
        return Err(invalid_configuration_shape("The host private key path is invalid"));
    }
    let fields = AuthenticationFieldPresence::new(
        table.contains_key("secret_ref"),
        table.contains_key("credential_ref"),
        table.contains_key("key_passphrase_ref"),
    );
    match validate_authentication_fields_for_protocol_name(protocol, auth_type, fields) {
        Ok(_) => Ok(()),
        Err(AuthenticationFieldError::UnsupportedMode) => {
            Err(invalid_configuration_shape("The host authentication method does not match the protocol"))
        }
        Err(AuthenticationFieldError::InvalidFieldCombination) => {
            Err(invalid_configuration_shape("The host credential fields do not match the authentication mode"))
        }
    }
}

fn validate_host_connection_options(
    table: &toml::map::Map<String, toml::Value>,
) -> Result<(), ValidationFailure> {
    if let Some(ssh) = table.get("ssh_options").and_then(toml::Value::as_table) {
        validate_optional_fields(
            ssh,
            &[
                ("terminal", ValueKind::Table),
                ("sftp", ValueKind::Table),
            ],
            "The SSH option table type is invalid",
        )?;
        if let Some(terminal) = ssh.get("terminal").and_then(toml::Value::as_table) {
            validate_optional_fields(
                terminal,
                &[
                    ("connect_timeout_seconds", ValueKind::Integer),
                    ("keepalive_seconds", ValueKind::Integer),
                    ("term", ValueKind::String),
                    ("working_directory", ValueKind::String),
                    ("forward_agent", ValueKind::Boolean),
                    ("host_key_policy", ValueKind::String),
                    ("shell_integration", ValueKind::Boolean),
                ],
                "The SSH terminal option type is invalid",
            )?;
            if terminal
                .get("host_key_policy")
                .and_then(toml::Value::as_str)
                .is_some_and(|policy| !matches!(policy, "autoTrust" | "strict"))
            {
                return Err(invalid_configuration_shape("The SSH host key policy is invalid"));
            }
            for (key, minimum) in [("connect_timeout_seconds", 1), ("keepalive_seconds", 0)] {
                if terminal
                    .get(key)
                    .and_then(toml::Value::as_integer)
                    .is_some_and(|value| !(minimum..=600).contains(&value))
                {
                    return Err(invalid_configuration_shape("The SSH timeout or keepalive range is invalid"));
                }
            }
            if terminal
                .get("term")
                .and_then(toml::Value::as_str)
                .is_some_and(|value| {
                    value.is_empty()
                        || value.len() > 128
                        || value
                            .chars()
                            .any(|character| character.is_whitespace() || character.is_control())
                })
                || terminal
                    .get("working_directory")
                    .and_then(toml::Value::as_str)
                    .is_some_and(|value| {
                        value.trim().is_empty() || value.chars().any(char::is_control)
                    })
            {
                return Err(invalid_configuration_shape("The SSH terminal type or directory is invalid"));
            }
        }
        if let Some(sftp) = ssh.get("sftp").and_then(toml::Value::as_table) {
            validate_optional_fields(
                sftp,
                &[
                    ("enabled", ValueKind::Boolean),
                    ("preserve_mtime", ValueKind::Boolean),
                    ("follow_source_symlinks", ValueKind::Boolean),
                    ("local_start_directory", ValueKind::String),
                    ("remote_start_directory", ValueKind::String),
                    ("concurrency", ValueKind::Integer),
                ],
                "The SFTP option type is invalid",
            )?;
            if sftp
                .get("concurrency")
                .and_then(toml::Value::as_integer)
                .is_some_and(|value| !(1..=8).contains(&value))
                || sftp
                    .get("local_start_directory")
                    .and_then(toml::Value::as_str)
                    .is_some_and(|value| {
                        value.trim().is_empty()
                            || !Path::new(value).is_absolute()
                            || value.chars().any(char::is_control)
                    })
                || sftp
                    .get("remote_start_directory")
                    .and_then(toml::Value::as_str)
                    .is_some_and(|value| {
                        !value.starts_with('/')
                            || value.contains('\\')
                            || value.split('/').any(|part| part == "..")
                            || value.chars().any(char::is_control)
                    })
            {
                return Err(invalid_configuration_shape("The SFTP directory or concurrency range is invalid"));
            }
        }
    }
    Ok(())
}

fn validate_serial_fields(
    host: &toml::map::Map<String, toml::Value>,
) -> Result<(), ValidationFailure> {
    let serial = host
        .get("serial")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| invalid_configuration_shape("A serial host must declare the serial table"))?;
    validate_required_fields(
        serial,
        &[
            ("device", ValueKind::String),
            ("baud_rate", ValueKind::Integer),
            ("data_bits", ValueKind::Integer),
            ("stop_bits", ValueKind::Integer),
            ("parity", ValueKind::String),
            ("flow_control", ValueKind::String),
        ],
        "A serial parameter field is missing or has an invalid type",
    )?;
    let device = serial.get("device").and_then(toml::Value::as_str);
    let baud_rate = serial.get("baud_rate").and_then(toml::Value::as_integer);
    let data_bits = serial.get("data_bits").and_then(toml::Value::as_integer);
    let stop_bits = serial.get("stop_bits").and_then(toml::Value::as_integer);
    let parity = serial.get("parity").and_then(toml::Value::as_str);
    let flow_control = serial.get("flow_control").and_then(toml::Value::as_str);
    if !device.is_some_and(|value| {
        !value.trim().is_empty() && value.trim() == value && !value.chars().any(char::is_control)
    }) || !baud_rate.is_some_and(|value| (300..=4_000_000).contains(&value))
        || !data_bits.is_some_and(|value| (5..=8).contains(&value))
        || !stop_bits.is_some_and(|value| matches!(value, 1 | 2))
        || !parity.is_some_and(|value| matches!(value, "none" | "odd" | "even"))
        || !flow_control.is_some_and(|value| matches!(value, "none" | "xonxoff" | "rtscts"))
    {
        return Err(invalid_configuration_shape("A serial parameter value is invalid"));
    }
    Ok(())
}

fn validate_snippet_fields(
    table: &toml::map::Map<String, toml::Value>,
) -> Result<(), ValidationFailure> {
    validate_required_fields(
        table,
        &[
            ("id", ValueKind::String),
            ("title", ValueKind::String),
            ("command", ValueKind::String),
            ("scope", ValueKind::String),
            ("sort_order", ValueKind::Integer),
            ("created_at", ValueKind::String),
            ("updated_at", ValueKind::String),
        ],
        "A snippet field is missing or has an invalid type",
    )?;
    validate_scope(table, "scope", "The snippet scope is invalid")?;
    validate_optional_fields(
        table,
        &[
            ("description", ValueKind::String),
            ("tags", ValueKind::StringArray),
            ("category", ValueKind::String),
            ("risk", ValueKind::String),
            ("default_action", ValueKind::String),
            ("variables", ValueKind::TableArray),
            ("context_bindings", ValueKind::TableArray),
            ("derived_from", ValueKind::String),
        ],
        "The snippet extension field type is invalid",
    )?;
    validate_snippet_variables(table)
}

fn validate_snippet_variables(
    table: &toml::map::Map<String, toml::Value>,
) -> Result<(), ValidationFailure> {
    let Some(variables) = table.get("variables") else {
        return Ok(());
    };
    let Some(variables) = variables.as_array() else {
        return Err(invalid_configuration_shape("The snippet variable list type is invalid"));
    };
    for variable in variables {
        let Some(variable) = variable.as_table() else {
            return Err(invalid_configuration_shape("The snippet variable structure is invalid"));
        };
        validate_required_fields(
            variable,
            &[
                ("name", ValueKind::String),
                ("label", ValueKind::String),
                ("description", ValueKind::String),
                ("kind", ValueKind::String),
                ("required", ValueKind::Boolean),
                ("render_strategy", ValueKind::String),
            ],
            "A snippet variable field is missing or has an invalid type",
        )?;
        validate_optional_fields(
            variable,
            &[
                ("default_value", ValueKind::String),
                ("suggestions", ValueKind::StringArray),
                ("validation", ValueKind::String),
                ("sensitive", ValueKind::Boolean),
            ],
            "The snippet variable extension field type is invalid",
        )?;
        if variable.get("kind").and_then(toml::Value::as_str) == Some("secret") {
            let has_default = variable
                .get("default_value")
                .and_then(toml::Value::as_str)
                .is_some_and(|value| !value.is_empty());
            let has_suggestions = variable
                .get("suggestions")
                .and_then(toml::Value::as_array)
                .is_some_and(|values| !values.is_empty());
            if has_default || has_suggestions {
                return Err(invalid_configuration_shape(
                    "A secret snippet variable cannot have a default value or suggestions",
                ));
            }
        }
    }
    if let Some(bindings) = table.get("context_bindings") {
        for binding in bindings.as_array().into_iter().flatten() {
            let Some(binding) = binding.as_table() else {
                return Err(invalid_configuration_shape("The snippet context binding structure is invalid"));
            };
            validate_required_fields(
                binding,
                &[("kind", ValueKind::String)],
                "A snippet context binding field is missing or has an invalid type",
            )?;
            validate_optional_fields(
                binding,
                &[("target_id", ValueKind::String)],
                "A snippet context binding field type is invalid",
            )?;
            if !binding
                .get("kind")
                .and_then(toml::Value::as_str)
                .is_some_and(|kind| matches!(kind, "global" | "workspace" | "host" | "hostGroup"))
            {
                return Err(invalid_configuration_shape("The snippet context binding type is invalid"));
            }
        }
    }
    Ok(())
}

fn validate_workflow_fields(
    table: &toml::map::Map<String, toml::Value>,
) -> Result<(), ValidationFailure> {
    validate_required_fields(
        table,
        &[
            ("id", ValueKind::String),
            ("title", ValueKind::String),
            ("scope", ValueKind::String),
            ("sort_order", ValueKind::Integer),
            ("created_at", ValueKind::String),
            ("updated_at", ValueKind::String),
        ],
        "A workflow field is missing or has an invalid type",
    )?;
    validate_scope(table, "scope", "The workflow scope is invalid")?;
    validate_optional_fields(
        table,
        &[
            ("description", ValueKind::String),
            ("tags", ValueKind::StringArray),
            ("steps", ValueKind::TableArray),
        ],
        "The workflow extension field type is invalid",
    )?;
    if let Some(steps) = table.get("steps") {
        for step in steps.as_array().into_iter().flatten() {
            let Some(step) = step.as_table() else {
                return Err(invalid_configuration_shape("The workflow step structure is invalid"));
            };
            validate_required_fields(
                step,
                &[
                    ("id", ValueKind::String),
                    ("title", ValueKind::String),
                    ("command", ValueKind::String),
                    ("requires_confirmation", ValueKind::Boolean),
                    ("sort_order", ValueKind::Integer),
                    ("created_at", ValueKind::String),
                    ("updated_at", ValueKind::String),
                ],
                "A workflow step field is missing or has an invalid type",
            )?;
            validate_optional_fields(
                step,
                &[
                    ("description", ValueKind::String),
                    ("scope", ValueKind::String),
                ],
                "A workflow step field type is invalid",
            )?;
            if step.contains_key("scope") {
                validate_scope(step, "scope", "The workflow step scope is invalid")?;
            }
        }
    }
    Ok(())
}

fn validate_scope(
    table: &toml::map::Map<String, toml::Value>,
    field: &str,
    message: &'static str,
) -> Result<(), ValidationFailure> {
    if table
        .get(field)
        .and_then(toml::Value::as_str)
        .is_some_and(|scope| matches!(scope, "any" | "local" | "ssh"))
    {
        Ok(())
    } else {
        Err(invalid_configuration_shape(message))
    }
}

fn validate_required_fields(
    table: &toml::map::Map<String, toml::Value>,
    fields: &[(&str, ValueKind)],
    message: &'static str,
) -> Result<(), ValidationFailure> {
    if fields
        .iter()
        .all(|(field, kind)| table.get(*field).is_some_and(|value| kind.matches(value)))
    {
        Ok(())
    } else {
        Err(invalid_configuration_shape(message))
    }
}

fn validate_optional_fields(
    table: &toml::map::Map<String, toml::Value>,
    fields: &[(&str, ValueKind)],
    message: &'static str,
) -> Result<(), ValidationFailure> {
    if fields
        .iter()
        .all(|(field, kind)| table.get(*field).is_none_or(|value| kind.matches(value)))
    {
        Ok(())
    } else {
        Err(invalid_configuration_shape(message))
    }
}

fn invalid_configuration_shape(message: &'static str) -> ValidationFailure {
    ValidationFailure::plain(
        ConfigurationIssueKind::MalformedToml,
        Some(1),
        Some(1),
        message,
    )
}

pub(super) fn document_id(path: &ConfigDocumentPath) -> Option<&str> {
    match path {
        ConfigDocumentPath::Profile(id)
        | ConfigDocumentPath::Host(id)
        | ConfigDocumentPath::Snippet(id)
        | ConfigDocumentPath::Workflow(id) => Some(id),
        ConfigDocumentPath::Settings | ConfigDocumentPath::HostGroups => None,
    }
}

fn contains_inline_secret(value: &toml::Value) -> bool {
    match value {
        toml::Value::Table(table) => table.iter().any(|(key, value)| {
            let normalized = key
                .chars()
                .filter(|character| character.is_ascii_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect::<String>();
            matches!(
                normalized.as_str(),
                "password"
                    | "credentialsecret"
                    | "inlineprivatekey"
                    | "keypassphrase"
                    | "privatekey"
                    | "privatekeybody"
            ) || contains_inline_secret(value)
        }),
        toml::Value::Array(values) => values.iter().any(contains_inline_secret),
        _ => false,
    }
}

fn line_column(source: &str, byte_offset: usize) -> (usize, usize) {
    let mut end = byte_offset.min(source.len());
    while !source.is_char_boundary(end) {
        end -= 1;
    }
    let prefix = source.get(..end).unwrap_or_default();
    let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = prefix
        .rsplit_once('\n')
        .map_or(prefix.chars().count() + 1, |(_, tail)| {
            tail.chars().count() + 1
        });
    (line, column)
}

#[derive(Debug)]
pub(super) struct ValidationFailure {
    kind: ConfigurationIssueKind,
    line: Option<usize>,
    column: Option<usize>,
    message: &'static str,
    source: Option<Box<dyn Error + Send + Sync>>,
}

impl ValidationFailure {
    fn with_source<E>(
        kind: ConfigurationIssueKind,
        line: Option<usize>,
        column: Option<usize>,
        source: E,
    ) -> Self
    where
        E: Error + Send + Sync + 'static,
    {
        Self {
            kind,
            line,
            column,
            message: "The configuration document cannot be parsed",
            source: Some(Box::new(source)),
        }
    }

    fn plain(
        kind: ConfigurationIssueKind,
        line: Option<usize>,
        column: Option<usize>,
        message: &'static str,
    ) -> Self {
        Self {
            kind,
            line,
            column,
            message,
            source: None,
        }
    }
}

impl std::fmt::Display for ValidationFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message)
    }
}

impl Error for ValidationFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn Error + 'static))
    }
}

#[derive(Clone, Copy)]
enum ValueKind {
    String,
    Boolean,
    Integer,
    Table,
    StringArray,
    TableArray,
}

impl ValueKind {
    fn matches(self, value: &toml::Value) -> bool {
        match self {
            Self::String => value.is_str(),
            Self::Boolean => value.is_bool(),
            Self::Integer => value.is_integer(),
            Self::Table => value.is_table(),
            Self::StringArray => value
                .as_array()
                .is_some_and(|values| values.iter().all(toml::Value::is_str)),
            Self::TableArray => value
                .as_array()
                .is_some_and(|values| values.iter().all(toml::Value::is_table)),
        }
    }
}
