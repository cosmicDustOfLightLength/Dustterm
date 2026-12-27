//! Turns recovery data into texts; it reads no files and invents no recovery steps.

use gpui_kit::{SharedString, assets::IconName};
use dustterm_application::data_migration::{
    DataMigrationBlocker, DataMigrationInspection, DataMigrationIssue, DataMigrationReadiness,
    DataMigrationSubsystem, RecoveryAction, RecoveryImpact,
    StartupDisposition,
};

use crate::locale::text;

use super::{StartupRecoveryBusyState, StartupRecoveryDataState, StartupRecoveryPresentation};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecoveryTone {
    Error,
    Warning,
    Accent,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveryHeadline {
    pub tone: RecoveryTone,
    pub title: SharedString,
    pub body: SharedString,
    pub reassurance: SharedString,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RecoveryIssueRow {
    pub subsystem: SharedString,
    pub description: SharedString,
    pub relative_path: Option<String>,
}

pub(crate) fn action_label(action: RecoveryAction) -> SharedString {
    match action {
        RecoveryAction::Retry => text("Retry"),
        RecoveryAction::ResumeTransaction => text("Resume recovery"),
        RecoveryAction::OpenIsolatedWorkspace => text("Start with new folder"),
        RecoveryAction::BackupAndInitialize => text("Back up and start fresh…"),
        RecoveryAction::OpenDataDirectory => text("Open data folder"),
        RecoveryAction::CopyDiagnostics => text("Copy diagnostics"),
        RecoveryAction::Exit => text("Exit"),
    }
}

pub(crate) fn action_icon(action: RecoveryAction) -> IconName {
    match action {
        RecoveryAction::Retry => IconName::RefreshCw,
        RecoveryAction::ResumeTransaction => IconName::RotateCcw,
        RecoveryAction::OpenIsolatedWorkspace => IconName::FolderPlus,
        RecoveryAction::BackupAndInitialize => IconName::ArchiveRestore,
        RecoveryAction::OpenDataDirectory => IconName::FolderOpen,
        RecoveryAction::CopyDiagnostics => IconName::Copy,
        RecoveryAction::Exit => IconName::LogOut,
    }
}

pub(crate) fn busy_state_for_action(action: RecoveryAction) -> StartupRecoveryBusyState {
    match action {
        RecoveryAction::Retry => StartupRecoveryBusyState::Retrying,
        RecoveryAction::ResumeTransaction => StartupRecoveryBusyState::Resuming,
        RecoveryAction::OpenIsolatedWorkspace => StartupRecoveryBusyState::OpeningIsolated,
        RecoveryAction::BackupAndInitialize => StartupRecoveryBusyState::BackingUpAndInitializing,
        RecoveryAction::OpenDataDirectory
        | RecoveryAction::CopyDiagnostics
        | RecoveryAction::Exit => StartupRecoveryBusyState::Idle,
    }
}

pub(crate) fn primary_action(presentation: &StartupRecoveryPresentation) -> RecoveryAction {
    let Some(inspection) = presentation.inspection.as_ref() else {
        return RecoveryAction::Retry;
    };
    let recommended = inspection.recommended_primary_action();
    if action_is_allowed(recommended, presentation) {
        return recommended;
    }
    inspection
        .available_actions
        .iter()
        .copied()
        .find(|action| action_is_allowed(*action, presentation))
        .unwrap_or(RecoveryAction::Retry)
}

pub(crate) fn secondary_actions(
    presentation: &StartupRecoveryPresentation,
    primary: RecoveryAction,
) -> Vec<RecoveryAction> {
    let mut actions = Vec::new();
    if primary != RecoveryAction::Exit {
        actions.push(RecoveryAction::Exit);
    }
    if primary != RecoveryAction::Retry {
        actions.push(RecoveryAction::Retry);
    }
    if primary != RecoveryAction::OpenIsolatedWorkspace
        && action_is_offered(presentation, RecoveryAction::OpenIsolatedWorkspace)
    {
        actions.push(RecoveryAction::OpenIsolatedWorkspace);
    }
    if primary != RecoveryAction::BackupAndInitialize
        && presentation.allow_backup_and_initialize
        && action_is_offered(presentation, RecoveryAction::BackupAndInitialize)
    {
        actions.push(RecoveryAction::BackupAndInitialize);
    }
    actions
}

fn action_is_allowed(action: RecoveryAction, presentation: &StartupRecoveryPresentation) -> bool {
    match action {
        RecoveryAction::OpenIsolatedWorkspace => presentation.allow_isolated_workspace,
        RecoveryAction::BackupAndInitialize => presentation.allow_backup_and_initialize,
        _ => true,
    }
}

fn action_is_offered(presentation: &StartupRecoveryPresentation, action: RecoveryAction) -> bool {
    if action == RecoveryAction::OpenIsolatedWorkspace {
        return presentation.allow_isolated_workspace;
    }
    if action == RecoveryAction::BackupAndInitialize && !presentation.allow_backup_and_initialize {
        return false;
    }
    presentation.inspection.as_ref().is_none_or(|inspection| {
        inspection.available_actions.is_empty() || inspection.available_actions.contains(&action)
    })
}

pub(crate) fn headline(presentation: &StartupRecoveryPresentation) -> RecoveryHeadline {
    match &presentation.data_state {
        StartupRecoveryDataState::Untouched => {}
        StartupRecoveryDataState::PartialMutation { backup_location } => {
            let location = backup_location
                .as_deref()
                .map(str::trim)
                .filter(|location| !location.is_empty());
            let (body, reassurance) = if let Some(location) = location {
                (
                    text(
                        "Automatic recovery or a transaction stopped midway; some files were moved into the recovery folder or are still intermediate.",
                    ),
                    text(format!(
                        "Backup location: {location}. Don't delete or overwrite any files manually."
                    )),
                )
            } else {
                (
                    text(
                        "Automatic recovery or a transaction stopped midway; some files may have been moved into the recovery folder or may still be intermediate.",
                    ),
                    text(
                        "The backup location can't be confirmed yet. Keep the current data folder and don't delete or overwrite files manually.",
                    ),
                )
            };
            return RecoveryHeadline {
                tone: RecoveryTone::Warning,
                title: text("Recovery was interrupted; data may be intermediate"),
                body,
                reassurance,
            };
        }
        StartupRecoveryDataState::PreviousRootBackedUp {
            backup_directory_name,
        } => {
            let backup_directory_name = backup_directory_name.trim();
            let reassurance = if backup_directory_name.is_empty() {
                text(
                    "The backup folder name can't be confirmed yet. Keep the sibling backup folder, then retry initialization.",
                )
            } else {
                text(format!(
                    "Backup folder: {backup_directory_name}. Keep it, then retry initialization."
                ))
            };
            return RecoveryHeadline {
                tone: RecoveryTone::Warning,
                title: text("Original folder backed up; initialization incomplete"),
                body: text(
                    "The original folder was moved to a sibling backup folder, but initializing the new folder then failed.",
                ),
                reassurance,
            };
        }
    }
    let reassurance =
        text("Original files have not been modified and remain intact in the data folder.");
    let Some(inspection) = presentation.inspection.as_ref() else {
        let body = presentation
            .headline_error
            .as_deref()
            .map(str::trim)
            .filter(|message| !message.is_empty())
            .map(|message| SharedString::from(message.to_owned()))
            .unwrap_or_else(|| text("Dustterm ran into a problem while checking the data folder."));
        return RecoveryHeadline {
            tone: RecoveryTone::Error,
            title: text("Couldn't finish checking the data folder"),
            body,
            reassurance,
        };
    };

    let future_version = inspection.blockers.iter().any(|blocker| {
        matches!(
            blocker,
            DataMigrationBlocker::FutureDataFormat { .. }
                | DataMigrationBlocker::FutureMigrationContract { .. }
        )
    }) || inspection.issues.iter().any(|issue| {
        let code = issue.code.to_ascii_lowercase();
        code.contains("future")
    });
    let unsupported_format = inspection.blockers.iter().any(|blocker| {
        matches!(
            blocker,
            DataMigrationBlocker::UnsupportedDataFormat { .. }
                | DataMigrationBlocker::UnsupportedMigrationContract { .. }
        )
    }) || inspection.issues.iter().any(|issue| {
        let code = issue.code.to_ascii_lowercase();
        issue.subsystem == DataMigrationSubsystem::FormatMarker && code.contains("unsupported")
    });
    let unknown_root = inspection
        .blockers
        .iter()
        .any(|blocker| matches!(blocker, DataMigrationBlocker::UnknownNonEmptyRoot))
        || inspection
            .issues
            .iter()
            .any(|issue| issue.code.eq_ignore_ascii_case("unknown_non_empty_root"));
    if future_version {
        return RecoveryHeadline {
            tone: RecoveryTone::Warning,
            title: text("Your data is from a newer version of Dustterm"),
            body: text("This version can't safely read the data, so startup was paused."),
            reassurance,
        };
    }
    if unsupported_format {
        return RecoveryHeadline {
            tone: RecoveryTone::Warning,
            title: text("This data format isn't supported by this version"),
            body: text("Dustterm can't open this data safely, so startup was paused."),
            reassurance,
        };
    }
    if unknown_root {
        return RecoveryHeadline {
            tone: RecoveryTone::Accent,
            title: text("This data folder can't be verified"),
            body: text(
                "This folder isn't empty and isn't a recognized Dustterm data folder, so startup was paused.",
            ),
            reassurance,
        };
    }
    if inspection.recovery_pending {
        return RecoveryHeadline {
            tone: RecoveryTone::Warning,
            title: text("Recovery was interrupted"),
            body: text("Dustterm can finish the interrupted recovery steps."),
            reassurance,
        };
    }
    if !inspection.blockers.is_empty()
        || !inspection.issues.is_empty()
        || inspection.requires_recovery()
    {
        return RecoveryHeadline {
            tone: RecoveryTone::Warning,
            title: text("Some data files need attention"),
            body: text("Dustterm paused startup to avoid overwriting or changing these files."),
            reassurance,
        };
    }
    RecoveryHeadline {
        tone: RecoveryTone::Accent,
        title: text("Data folder needs confirmation"),
        body: text("Dustterm paused startup to confirm the data folder state."),
        reassurance,
    }
}

pub(crate) fn tone_icon(tone: RecoveryTone) -> IconName {
    match tone {
        RecoveryTone::Error => IconName::ShieldAlert,
        RecoveryTone::Warning => IconName::TriangleAlert,
        RecoveryTone::Accent => IconName::Info,
    }
}

pub(crate) fn status_summary(presentation: &StartupRecoveryPresentation) -> SharedString {
    let Some(inspection) = presentation.inspection.as_ref() else {
        return text("Folder check is incomplete");
    };
    if inspection.recovery_pending {
        return text("Previous recovery is unfinished; you can continue");
    }
    if !inspection.blockers.is_empty()
        || !inspection.issues.is_empty()
        || inspection.requires_recovery()
    {
        return if matches!(
            &presentation.data_state,
            StartupRecoveryDataState::Untouched
        ) {
            text("Some data needs confirmation; original files are preserved")
        } else {
            text("Some data needs confirmation; keep the current folder intact")
        };
    }
    text("Data folder needs confirmation")
}

pub(crate) fn technical_summary(inspection: &DataMigrationInspection) -> SharedString {
    let mut parts = Vec::new();
    if let Some(format) = inspection.data_format {
        parts.push(text(format!("Data format {format}")));
    }
    if let Some(contract) = inspection.migration_contract {
        parts.push(text(format!("Migration contract {contract}")));
    }
    if inspection.recovery_pending {
        parts.push(text("Recovery pending"));
    }
    let subsystems = affected_subsystems(inspection);
    if !subsystems.is_empty() {
        let en = subsystems
            .iter()
            .map(|subsystem| subsystem_label_text(*subsystem))
            .collect::<Vec<_>>()
            .join(", ");
        parts.push(text(format!("Affected: {en}")));
    }
    if parts.is_empty() {
        parts.push(text("No additional technical summary"));
    }
    parts
        .into_iter()
        .map(|part| part.to_string())
        .collect::<Vec<_>>()
        .join(" · ")
        .into()
}

fn affected_subsystems(inspection: &DataMigrationInspection) -> Vec<DataMigrationSubsystem> {
    let mut subsystems = Vec::new();
    for issue in &inspection.issues {
        if !subsystems.contains(&issue.subsystem) {
            subsystems.push(issue.subsystem);
        }
    }
    for blocker in &inspection.blockers {
        let subsystem = blocker_subsystem(blocker);
        if !subsystems.contains(&subsystem) {
            subsystems.push(subsystem);
        }
    }
    if subsystems.is_empty()
        && inspection.effective_disposition() == StartupDisposition::RecoveryRequired
    {
        subsystems.push(DataMigrationSubsystem::Root);
    }
    subsystems
}

pub(crate) fn issue_rows(inspection: &DataMigrationInspection) -> Vec<RecoveryIssueRow> {
    let mut rows = Vec::new();
    for issue in &inspection.issues {
        push_issue_row(
            &mut rows,
            RecoveryIssueRow {
                subsystem: subsystem_label(issue.subsystem),
                description: issue_description(issue),
                relative_path: issue
                    .relative_path
                    .as_deref()
                    .and_then(sanitize_relative_path),
            },
        );
    }
    for blocker in &inspection.blockers {
        push_issue_row(
            &mut rows,
            RecoveryIssueRow {
                subsystem: subsystem_label(blocker_subsystem(blocker)),
                description: blocker_description(blocker),
                relative_path: blocker_relative_path(blocker).and_then(sanitize_relative_path),
            },
        );
    }
    if rows.is_empty() && inspection.readiness == DataMigrationReadiness::Blocked {
        push_issue_row(
            &mut rows,
            RecoveryIssueRow {
                subsystem: subsystem_label(DataMigrationSubsystem::Root),
                description: text("The data folder is protected; original files are untouched."),
                relative_path: None,
            },
        );
    }
    rows
}

fn push_issue_row(rows: &mut Vec<RecoveryIssueRow>, row: RecoveryIssueRow) {
    if rows.iter().any(|existing| {
        existing.subsystem == row.subsystem
            && existing.description == row.description
            && existing.relative_path == row.relative_path
    }) {
        return;
    }
    rows.push(row);
}

fn subsystem_label_text(subsystem: DataMigrationSubsystem) -> &'static str {
    match subsystem {
        DataMigrationSubsystem::Root => "Data folder",
        DataMigrationSubsystem::FormatMarker => "Format marker",
        DataMigrationSubsystem::MigrationJournal => "Migration journal",
        DataMigrationSubsystem::LegacyTransaction => "Legacy migration",
        DataMigrationSubsystem::Configuration => "Settings",
        DataMigrationSubsystem::Vault => "Credential vault",
        DataMigrationSubsystem::Workspace => "Workspace",
        DataMigrationSubsystem::WindowState => "Window state",
        DataMigrationSubsystem::OperationalState => "Operations config",
        DataMigrationSubsystem::CommandHistory => "Command history",
        DataMigrationSubsystem::Sync => "Config sync",
    }
}

pub(crate) fn subsystem_label(subsystem: DataMigrationSubsystem) -> SharedString {
    let en = subsystem_label_text(subsystem);
    text(en)
}

pub(crate) fn issue_description(issue: &DataMigrationIssue) -> SharedString {
    let code = issue.code.trim().to_ascii_lowercase();
    match code.as_str() {
        "future_data_format" | "future_migration_contract" | "future_version" => {
            text("The data is from a newer version of Dustterm; original files are untouched.")
        }
        "unsupported_data_format" | "unsupported_migration_contract" => {
            text("The data format isn't supported by this version; original files are untouched.")
        }
        "corrupt_settings" | "settings_corrupt" | "malformed_settings" => {
            text("The settings file is malformed; the original is preserved.")
        }
        "corrupt_command_history" | "command_history_corrupt" => {
            text("The command history database couldn't be read; the original is preserved.")
        }
        "corrupt_marker" | "format_marker_corrupt" => {
            text("The data format marker is damaged; the original is preserved.")
        }
        "corrupt_migration_journal" | "orphaned_migration_data" => {
            text("The migration journal is incomplete; original files are preserved.")
        }
        "pending_legacy_transaction" | "legacy_transaction_pending" => text(
            "The legacy data migration was interrupted and can be resumed; original files are untouched.",
        ),
        "corrupt_legacy_transaction" => {
            text("Legacy migration material is damaged; original files are preserved.")
        }
        "unknown_non_empty_root" => text(
            "The folder is non-empty and isn't a recognized Dustterm data folder; original files are untouched.",
        ),
        "managed_data_invalid" | "input_conflict" => {
            text("Existing data files need attention; originals are untouched.")
        }
        "unsupported_workspace_session_schema" | "workspace_session_schema" => {
            text("The workspace file version is unsupported; the original is preserved.")
        }
        "unsupported_command_history_schema" => {
            text("The command history version is unsupported; the original is preserved.")
        }
        "configuration_not_migratable" => {
            text("Settings couldn't be migrated automatically; originals are preserved.")
        }
        "window_state_not_migratable" => {
            text("The window state couldn't be migrated automatically; the original is preserved.")
        }
        _ => fallback_issue_description(issue),
    }
}

fn fallback_issue_description(issue: &DataMigrationIssue) -> SharedString {
    let en_subsystem = subsystem_label_text(issue.subsystem);
    match issue.impact {
        RecoveryImpact::RootProtected => {
            text("The data folder is protected; original files are untouched.")
        }
        RecoveryImpact::ConfigurationReadOnly => {
            text("Settings are in read-only recovery; original files are preserved.")
        }
        RecoveryImpact::FeatureUnavailable => text(format!(
            "{en_subsystem} is temporarily unavailable; original files are preserved."
        )),
        RecoveryImpact::Notice => text(format!(
            "{en_subsystem} has an item to review; original files are preserved."
        )),
    }
}

pub(crate) fn blocker_description(blocker: &DataMigrationBlocker) -> SharedString {
    match blocker {
        DataMigrationBlocker::MarkerCorrupt => {
            text("The data format marker is damaged; the original is preserved.")
        }
        DataMigrationBlocker::FutureDataFormat { data_format } => text(format!(
            "The data is from a newer version of Dustterm (data format {data_format}); original files are untouched."
        )),
        DataMigrationBlocker::UnsupportedDataFormat { data_format } => text(format!(
            "Data format {data_format} isn't supported by this version; original files are untouched."
        )),
        DataMigrationBlocker::FutureMigrationContract { migration_contract } => text(format!(
            "The data is from a newer version of Dustterm (migration contract {migration_contract}); original files are untouched."
        )),
        DataMigrationBlocker::UnsupportedMigrationContract { migration_contract } => text(format!(
            "Migration contract {migration_contract} isn't supported by this version; original files are untouched."
        )),
        DataMigrationBlocker::UnknownNonEmptyRoot => text(
            "The folder is non-empty and isn't a recognized Dustterm data folder; original files are untouched.",
        ),
        DataMigrationBlocker::PendingLegacyTransaction { .. } => text(
            "The last legacy data migration was interrupted and can be resumed; original files are untouched.",
        ),
        DataMigrationBlocker::CorruptLegacyTransaction { .. } => {
            text("Legacy migration material is damaged; the original is preserved.")
        }
        DataMigrationBlocker::CorruptMigrationJournal => {
            text("The migration journal is damaged; original files are preserved.")
        }
        DataMigrationBlocker::InputConflict { .. } => {
            text("An existing file conflicts with the migration target; originals are untouched.")
        }
        DataMigrationBlocker::ManagedDataInvalid { .. } => {
            text("Existing data couldn't be read or verified; originals are untouched.")
        }
        DataMigrationBlocker::ConfigurationNotMigratable => {
            text("Settings couldn't be migrated automatically; originals are preserved.")
        }
        DataMigrationBlocker::WindowStateNotMigratable => {
            text("The window state couldn't be migrated automatically; the original is preserved.")
        }
        DataMigrationBlocker::UnsupportedWorkspaceSessionSchema { version } => match version {
            Some(version) => text(format!(
                "Workspace file version v{version} is unsupported; the original is preserved."
            )),
            None => text("The workspace file structure is invalid; the original is preserved."),
        },
        DataMigrationBlocker::UnsupportedCommandHistorySchema { schema_version } => text(format!(
            "Command history schema {schema_version} is unsupported; the original is preserved."
        )),
        DataMigrationBlocker::CorruptCommandHistoryDatabase => {
            text("The command history database is damaged; the original is preserved.")
        }
        DataMigrationBlocker::OrphanedMigrationData => {
            text("Incomplete migration leftovers were found; original files are preserved.")
        }
    }
}

fn blocker_subsystem(blocker: &DataMigrationBlocker) -> DataMigrationSubsystem {
    match blocker {
        DataMigrationBlocker::MarkerCorrupt
        | DataMigrationBlocker::FutureDataFormat { .. }
        | DataMigrationBlocker::UnsupportedDataFormat { .. }
        | DataMigrationBlocker::FutureMigrationContract { .. }
        | DataMigrationBlocker::UnsupportedMigrationContract { .. } => {
            DataMigrationSubsystem::FormatMarker
        }
        DataMigrationBlocker::UnknownNonEmptyRoot => DataMigrationSubsystem::Root,
        DataMigrationBlocker::PendingLegacyTransaction { .. }
        | DataMigrationBlocker::CorruptLegacyTransaction { .. } => {
            DataMigrationSubsystem::LegacyTransaction
        }
        DataMigrationBlocker::CorruptMigrationJournal
        | DataMigrationBlocker::OrphanedMigrationData => DataMigrationSubsystem::MigrationJournal,
        DataMigrationBlocker::InputConflict { relative_path }
        | DataMigrationBlocker::ManagedDataInvalid { relative_path } => {
            subsystem_for_path(relative_path).unwrap_or(DataMigrationSubsystem::Root)
        }
        DataMigrationBlocker::ConfigurationNotMigratable => DataMigrationSubsystem::Configuration,
        DataMigrationBlocker::WindowStateNotMigratable => DataMigrationSubsystem::WindowState,
        DataMigrationBlocker::UnsupportedWorkspaceSessionSchema { .. } => {
            DataMigrationSubsystem::Workspace
        }
        DataMigrationBlocker::UnsupportedCommandHistorySchema { .. }
        | DataMigrationBlocker::CorruptCommandHistoryDatabase => {
            DataMigrationSubsystem::CommandHistory
        }
    }
}

fn subsystem_for_path(relative_path: &str) -> Option<DataMigrationSubsystem> {
    let normalized = relative_path.replace('\\', "/").trim().to_ascii_lowercase();
    if normalized.starts_with("profiles/")
        || normalized.starts_with("hosts/")
        || normalized.starts_with("snippets/")
        || normalized.starts_with("workflows/")
        || normalized == "settings.toml"
        || normalized.starts_with("settings")
        || normalized.starts_with("config")
    {
        Some(DataMigrationSubsystem::Configuration)
    } else if normalized.contains("vault") {
        Some(DataMigrationSubsystem::Vault)
    } else if normalized.contains("workspace") {
        Some(DataMigrationSubsystem::Workspace)
    } else if normalized.contains("command") || normalized.contains("history") {
        Some(DataMigrationSubsystem::CommandHistory)
    } else if normalized.contains("window") {
        Some(DataMigrationSubsystem::WindowState)
    } else if normalized.contains("sync") {
        Some(DataMigrationSubsystem::Sync)
    } else if normalized.contains("operation") || normalized.contains("forward") {
        Some(DataMigrationSubsystem::OperationalState)
    } else if normalized.contains("legacy") || normalized.contains("transaction") {
        Some(DataMigrationSubsystem::LegacyTransaction)
    } else if normalized.contains("journal") || normalized.contains("migration") {
        Some(DataMigrationSubsystem::MigrationJournal)
    } else {
        None
    }
}

fn blocker_relative_path(blocker: &DataMigrationBlocker) -> Option<&str> {
    match blocker {
        DataMigrationBlocker::PendingLegacyTransaction { relative_path }
        | DataMigrationBlocker::CorruptLegacyTransaction { relative_path }
        | DataMigrationBlocker::InputConflict { relative_path }
        | DataMigrationBlocker::ManagedDataInvalid { relative_path } => Some(relative_path),
        _ => None,
    }
}

pub(crate) fn sanitize_relative_path(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    let components = trimmed
        .split(['/', '\\'])
        .filter(|component| !component.is_empty())
        .collect::<Vec<_>>();
    if components.is_empty()
        || components
            .iter()
            .any(|component| matches!(*component, "." | ".."))
    {
        return None;
    }
    Some(components.join("/"))
}
