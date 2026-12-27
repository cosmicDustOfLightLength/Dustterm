//! Use cases and results of the migration of 0.4 user data.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use crate::AppResult;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum DataMigrationBlocker {
    MarkerCorrupt,
    FutureDataFormat {
        data_format: u32,
    },
    UnsupportedDataFormat {
        data_format: u32,
    },
    FutureMigrationContract {
        migration_contract: u32,
    },
    UnsupportedMigrationContract {
        migration_contract: u32,
    },
    UnknownNonEmptyRoot,
    PendingLegacyTransaction {
        relative_path: String,
    },
    CorruptLegacyTransaction {
        relative_path: String,
    },
    CorruptMigrationJournal,
    InputConflict {
        relative_path: String,
    },
    ManagedDataInvalid {
        relative_path: String,
    },
    ConfigurationNotMigratable,
    WindowStateNotMigratable,
    UnsupportedWorkspaceSessionSchema {
        version: Option<u32>,
    },
    UnsupportedCommandHistorySchema {
        schema_version: u32,
    },
    CorruptCommandHistoryDatabase,
    OrphanedMigrationData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DataMigrationNotice {
    SqliteWalPresent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartupDisposition {
    #[default]
    Ready,
    MaintenanceRequired,
    RecoveryRequired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecoveryImpact {
    Notice,
    FeatureUnavailable,
    ConfigurationReadOnly,
    RootProtected,
}

impl RecoveryImpact {
    fn recovery_priority(self) -> u8 {
        match self {
            Self::RootProtected => 3,
            Self::ConfigurationReadOnly => 2,
            Self::FeatureUnavailable => 1,
            Self::Notice => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DataMigrationSubsystem {
    Root,
    FormatMarker,
    MigrationJournal,
    LegacyTransaction,
    Configuration,
    Vault,
    Workspace,
    WindowState,
    OperationalState,
    CommandHistory,
    Sync,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RecoveryAction {
    Retry,
    ResumeTransaction,
    OpenIsolatedWorkspace,
    BackupAndInitialize,
    OpenDataDirectory,
    CopyDiagnostics,
    Exit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataMigrationIssue {
    pub code: String,
    pub subsystem: DataMigrationSubsystem,
    pub impact: RecoveryImpact,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    pub auto_recoverable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggested_actions: Vec<RecoveryAction>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataMigrationInspection {
    pub readiness: DataMigrationReadiness,
    pub data_format: Option<u32>,
    pub migration_contract: Option<u32>,
    pub blockers: Vec<DataMigrationBlocker>,
    pub notices: Vec<DataMigrationNotice>,
    pub recovery_pending: bool,
    #[serde(default)]
    pub disposition: StartupDisposition,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<DataMigrationIssue>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub available_actions: Vec<RecoveryAction>,
}

impl DataMigrationInspection {
    pub fn effective_disposition(&self) -> StartupDisposition {
        if self.has_root_protected_signal() {
            return StartupDisposition::RecoveryRequired;
        }
        if self.disposition == StartupDisposition::MaintenanceRequired
            || self.readiness != DataMigrationReadiness::Current
            || self.recovery_pending
            || !self.blockers.is_empty()
        {
            return StartupDisposition::MaintenanceRequired;
        }
        StartupDisposition::Ready
    }

    pub fn is_blocked(&self) -> bool {
        self.requires_recovery()
    }

    pub fn requires_recovery(&self) -> bool {
        self.effective_disposition() == StartupDisposition::RecoveryRequired
    }

    fn has_root_protected_signal(&self) -> bool {
        self.disposition == StartupDisposition::RecoveryRequired
            || self
                .issues
                .iter()
                .any(|issue| issue.impact == RecoveryImpact::RootProtected)
            || self.blockers.iter().any(|blocker| {
                matches!(
                    blocker,
                    DataMigrationBlocker::UnknownNonEmptyRoot
                        | DataMigrationBlocker::FutureDataFormat { .. }
                        | DataMigrationBlocker::FutureMigrationContract { .. }
                )
            })
            || (self.readiness == DataMigrationReadiness::Blocked
                && self
                    .blockers
                    .iter()
                    .any(|blocker| matches!(blocker, DataMigrationBlocker::MarkerCorrupt)))
    }

    pub fn recommended_primary_action(&self) -> RecoveryAction {
        let disposition = self.effective_disposition();
        if disposition == StartupDisposition::MaintenanceRequired && self.recovery_pending {
            return RecoveryAction::ResumeTransaction;
        }
        let mut best: Option<(u8, RecoveryAction)> = None;
        for issue in &self.issues {
            let Some(action) = issue.suggested_actions.first().copied() else {
                continue;
            };
            let priority = issue.impact.recovery_priority();
            if best.is_none_or(|(current, _)| priority > current) {
                best = Some((priority, action));
            }
        }
        if let Some((_, action)) = best {
            return action;
        }
        if let Some(action) = self.available_actions.first().copied() {
            return action;
        }
        match disposition {
            StartupDisposition::RecoveryRequired => RecoveryAction::OpenDataDirectory,
            StartupDisposition::MaintenanceRequired | StartupDisposition::Ready => {
                RecoveryAction::Retry
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DataMigrationReadiness {
    Fresh,
    Current,
    Legacy,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveredItem {
    pub subsystem: DataMigrationSubsystem,
    pub original_relative_path: String,
    pub backup_relative_path: String,
    pub reason_code: String,
    pub impact: RecoveryImpact,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupRecoverySummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_dir_relative_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<RecoveredItem>,
    #[serde(default)]
    pub isolated_workspace: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_root_backup_name: Option<String>,
}

impl StartupRecoverySummary {
    pub fn is_empty(&self) -> bool {
        self.recovery_dir_relative_path.is_none()
            && self.items.is_empty()
            && !self.isolated_workspace
            && self.previous_root_backup_name.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DataMigrationReport {
    pub outcome: DataMigrationOutcome,
    pub changed_file_count: usize,
    pub resumed: bool,
    pub backup_relative_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub backup_relative_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_summary: Option<StartupRecoverySummary>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileImportPreview {
    pub source_profiles: usize,
    pub new_profiles: usize,
    pub new_hosts: usize,
    pub groups_changed: bool,
    pub vault_changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DataMigrationOutcome {
    AlreadyCurrent,
    Initialized,
    Migrated,
    Resumed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupAndInitializeReport {
    pub backup_directory_name: String,
    pub migration_report: DataMigrationReport,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IsolatedWorkspaceReport {
    pub isolated_root: PathBuf,
    pub migration_report: DataMigrationReport,
}

pub trait DataMigrationRepository: Send + Sync + 'static {
    fn inspect(&self) -> AppResult<DataMigrationInspection>;

    fn migrate(&self) -> AppResult<DataMigrationReport>;

    fn preview_legacy_profiles(&self, _source_root: &Path) -> AppResult<ProfileImportPreview> {
        Err(crate::AppError::unsupported(
            "The current data store does not support importing old profiles",
        ))
    }

    fn import_legacy_profiles(&self, _source_root: &Path) -> AppResult<DataMigrationReport> {
        Err(crate::AppError::unsupported(
            "The current data store does not support importing old profiles",
        ))
    }

    fn backup_and_initialize(&self) -> AppResult<BackupAndInitializeReport> {
        Err(crate::AppError::unsupported(
            "The current data store does not support backup and a fresh start",
        ))
    }

    fn create_isolated_workspace(&self) -> AppResult<IsolatedWorkspaceReport> {
        Err(crate::AppError::unsupported(
            "The current data store cannot create an isolated workspace",
        ))
    }
}

#[derive(Clone)]
pub struct DataMigrationService {
    repository: Arc<dyn DataMigrationRepository>,
}

impl DataMigrationService {
    pub fn new(repository: Arc<dyn DataMigrationRepository>) -> Self {
        Self { repository }
    }

    pub fn inspect(&self) -> AppResult<DataMigrationInspection> {
        self.repository.inspect()
    }

    pub fn migrate(&self) -> AppResult<DataMigrationReport> {
        self.repository.migrate()
    }

    pub fn preview_legacy_profiles(&self, source_root: &Path) -> AppResult<ProfileImportPreview> {
        self.repository.preview_legacy_profiles(source_root)
    }

    pub fn import_legacy_profiles(&self, source_root: &Path) -> AppResult<DataMigrationReport> {
        self.repository.import_legacy_profiles(source_root)
    }

    pub fn backup_and_initialize(&self) -> AppResult<BackupAndInitializeReport> {
        self.repository.backup_and_initialize()
    }

    pub fn create_isolated_workspace(&self) -> AppResult<IsolatedWorkspaceReport> {
        self.repository.create_isolated_workspace()
    }
}

#[cfg(test)]
#[path = "../tests/unit/data_migration.rs"]
mod tests;
