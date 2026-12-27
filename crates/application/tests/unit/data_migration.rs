//! Data migration DTO serialization contract.

use std::{path::PathBuf, sync::Arc};

use crate::{
    AppError, AppResult,
    data_migration::{
        BackupAndInitializeReport, DataMigrationBlocker, DataMigrationInspection,
        DataMigrationIssue, DataMigrationOutcome, DataMigrationReadiness, DataMigrationReport,
        DataMigrationRepository, DataMigrationService, DataMigrationSubsystem,
        IsolatedWorkspaceReport, RecoveredItem, RecoveryAction,
        RecoveryImpact, StartupDisposition, StartupRecoverySummary,
    },
};

#[test]
fn blocker_fields_serialize_as_camel_case() {
    let blocker = DataMigrationBlocker::UnsupportedCommandHistorySchema { schema_version: 2 };
    let value = serde_json::to_value(blocker).expect("blocker DTO must serialize");
    assert_eq!(
        value,
        serde_json::json!({
            "kind": "unsupportedCommandHistorySchema",
            "schemaVersion": 2
        })
    );
}

#[test]
fn blocker_paths_serialize_as_camel_case() {
    let blocker = DataMigrationBlocker::PendingLegacyTransaction {
        relative_path: ".storage-transactions/profile-default.json".to_owned(),
    };
    let value = serde_json::to_value(blocker).expect("blocker DTO must serialize");
    assert_eq!(
        value,
        serde_json::json!({
            "kind": "pendingLegacyTransaction",
            "relativePath": ".storage-transactions/profile-default.json"
        })
    );
}

fn current_inspection() -> DataMigrationInspection {
    DataMigrationInspection {
        readiness: DataMigrationReadiness::Current,
        data_format: Some(4),
        migration_contract: Some(5),
        blockers: Vec::new(),
        notices: Vec::new(),
        recovery_pending: false,
        disposition: StartupDisposition::Ready,
        issues: Vec::new(),
        available_actions: Vec::new(),
    }
}

fn already_current_report() -> DataMigrationReport {
    DataMigrationReport {
        outcome: DataMigrationOutcome::AlreadyCurrent,
        changed_file_count: 0,
        resumed: false,
        backup_relative_path: None,
        backup_relative_paths: Vec::new(),
        recovery_summary: None,
    }
}

#[test]
fn startup_assessment_contracts_serialize_as_camel_case() {
    let issue = DataMigrationIssue {
        code: "corrupt_command_history".to_owned(),
        subsystem: DataMigrationSubsystem::CommandHistory,
        impact: RecoveryImpact::FeatureUnavailable,
        relative_path: Some("data/command.sqlite".to_owned()),
        auto_recoverable: true,
        detail: Some("schema version 99".to_owned()),
        suggested_actions: vec![RecoveryAction::Retry, RecoveryAction::OpenDataDirectory],
    };
    let value = serde_json::to_value(&issue).expect("issue DTO must serialize");
    assert_eq!(
        value,
        serde_json::json!({
            "code": "corrupt_command_history",
            "subsystem": "commandHistory",
            "impact": "featureUnavailable",
            "relativePath": "data/command.sqlite",
            "autoRecoverable": true,
            "detail": "schema version 99",
            "suggestedActions": ["retry", "openDataDirectory"]
        })
    );
    let minimal = DataMigrationIssue {
        code: "corrupt_snippet".to_owned(),
        subsystem: DataMigrationSubsystem::Configuration,
        impact: RecoveryImpact::Notice,
        relative_path: None,
        auto_recoverable: true,
        detail: None,
        suggested_actions: Vec::new(),
    };
    let value = serde_json::to_value(minimal).expect("minimal issue DTO must serialize");
    assert!(value.get("relativePath").is_none());
    assert!(value.get("detail").is_none());
    assert!(value.get("suggestedActions").is_none());
    assert_eq!(
        serde_json::to_value(StartupDisposition::MaintenanceRequired).expect("disposition"),
        serde_json::json!("maintenanceRequired")
    );
    assert_eq!(
        serde_json::to_value(RecoveryImpact::ConfigurationReadOnly).expect("impact"),
        serde_json::json!("configurationReadOnly")
    );
    assert_eq!(
        serde_json::to_value(DataMigrationSubsystem::OperationalState).expect("subsystem"),
        serde_json::json!("operationalState")
    );
    assert_eq!(
        serde_json::to_value(RecoveryAction::OpenIsolatedWorkspace).expect("action"),
        serde_json::json!("openIsolatedWorkspace")
    );
}

#[test]
fn old_inspection_and_report_json_remain_decodable() {
    let old_inspection = r#"{
        "readiness": "blocked",
        "dataFormat": null,
        "migrationContract": null,
        "blockers": [{"kind": "futureDataFormat", "dataFormat": 9}],
        "notices": [],
        "recoveryPending": false
    }"#;
    let inspection: DataMigrationInspection =
        serde_json::from_str(old_inspection).unwrap();
    assert_eq!(inspection.disposition, StartupDisposition::Ready);
    assert!(inspection.issues.is_empty());
    assert!(inspection.available_actions.is_empty());
    assert_eq!(
        inspection.effective_disposition(),
        StartupDisposition::RecoveryRequired
    );
    assert!(inspection.requires_recovery());
    assert!(inspection.is_blocked());

    let old_report = r#"{"outcome":"alreadyCurrent","changedFileCount":0,"resumed":false,"backupRelativePath":null}"#;
    let report: DataMigrationReport = serde_json::from_str(old_report).unwrap();
    assert!(report.recovery_summary.is_none());
    let encoded = serde_json::to_value(&report).unwrap();
    assert!(encoded.get("recoverySummary").is_none());
    assert!(encoded.get("disposition").is_none());
}

#[test]
fn effective_disposition_covers_startup_paths() {
    let ready = current_inspection();
    assert_eq!(ready.effective_disposition(), StartupDisposition::Ready);
    assert!(!ready.requires_recovery());
    assert!(!ready.is_blocked());
    assert_eq!(ready.recommended_primary_action(), RecoveryAction::Retry);

    let mut fresh = current_inspection();
    fresh.readiness = DataMigrationReadiness::Fresh;
    assert_eq!(
        fresh.effective_disposition(),
        StartupDisposition::MaintenanceRequired
    );
    assert!(!fresh.requires_recovery());

    let mut legacy = current_inspection();
    legacy.readiness = DataMigrationReadiness::Legacy;
    assert_eq!(
        legacy.effective_disposition(),
        StartupDisposition::MaintenanceRequired
    );

    let mut pending = current_inspection();
    pending.readiness = DataMigrationReadiness::Legacy;
    pending.recovery_pending = true;
    assert_eq!(
        pending.effective_disposition(),
        StartupDisposition::MaintenanceRequired
    );
    assert_eq!(
        pending.recommended_primary_action(),
        RecoveryAction::ResumeTransaction
    );

    let mut blocked = current_inspection();
    blocked.readiness = DataMigrationReadiness::Blocked;
    blocked
        .blockers
        .push(DataMigrationBlocker::FutureDataFormat { data_format: 9 });
    assert_eq!(
        blocked.effective_disposition(),
        StartupDisposition::RecoveryRequired
    );
    assert!(blocked.requires_recovery());
    assert!(blocked.is_blocked());
    assert_eq!(
        blocked.recommended_primary_action(),
        RecoveryAction::OpenDataDirectory
    );

    let mut explicit_maintenance = current_inspection();
    explicit_maintenance.disposition = StartupDisposition::MaintenanceRequired;
    assert_eq!(
        explicit_maintenance.effective_disposition(),
        StartupDisposition::MaintenanceRequired
    );

    let mut explicit_recovery = current_inspection();
    explicit_recovery.disposition = StartupDisposition::RecoveryRequired;
    assert_eq!(
        explicit_recovery.effective_disposition(),
        StartupDisposition::RecoveryRequired
    );
}

#[test]
fn issues_escalate_disposition_and_recommend_primary_action() {
    let mut degraded = current_inspection();
    degraded.disposition = StartupDisposition::MaintenanceRequired;
    degraded.issues.push(DataMigrationIssue {
        code: "corrupt_snippet".to_owned(),
        subsystem: DataMigrationSubsystem::Configuration,
        impact: RecoveryImpact::Notice,
        relative_path: Some("snippets/bad.toml".to_owned()),
        auto_recoverable: true,
        detail: None,
        suggested_actions: vec![RecoveryAction::Retry],
    });
    assert_eq!(
        degraded.effective_disposition(),
        StartupDisposition::MaintenanceRequired
    );
    assert_eq!(degraded.recommended_primary_action(), RecoveryAction::Retry);

    let mut config_read_only = current_inspection();
    config_read_only.issues.push(DataMigrationIssue {
        code: "corrupt_settings".to_owned(),
        subsystem: DataMigrationSubsystem::Configuration,
        impact: RecoveryImpact::ConfigurationReadOnly,
        relative_path: Some("settings.toml".to_owned()),
        auto_recoverable: true,
        detail: None,
        suggested_actions: vec![RecoveryAction::Retry, RecoveryAction::OpenDataDirectory],
    });
    assert_eq!(
        config_read_only.effective_disposition(),
        StartupDisposition::Ready
    );
    assert_eq!(
        config_read_only.recommended_primary_action(),
        RecoveryAction::Retry
    );

    let mut protected = current_inspection();
    protected.issues.push(DataMigrationIssue {
        code: "future_data_format".to_owned(),
        subsystem: DataMigrationSubsystem::FormatMarker,
        impact: RecoveryImpact::RootProtected,
        relative_path: None,
        auto_recoverable: false,
        detail: Some("detected data format 9".to_owned()),
        suggested_actions: vec![
            RecoveryAction::BackupAndInitialize,
            RecoveryAction::OpenIsolatedWorkspace,
        ],
    });
    assert_eq!(
        protected.effective_disposition(),
        StartupDisposition::RecoveryRequired
    );
    assert_eq!(
        protected.recommended_primary_action(),
        RecoveryAction::BackupAndInitialize
    );

    let mut available = current_inspection();
    available.disposition = StartupDisposition::RecoveryRequired;
    available.available_actions = vec![
        RecoveryAction::OpenIsolatedWorkspace,
        RecoveryAction::CopyDiagnostics,
    ];
    assert_eq!(
        available.recommended_primary_action(),
        RecoveryAction::OpenIsolatedWorkspace
    );
}

#[test]
fn recovery_summary_contract_round_trips() {
    let empty = StartupRecoverySummary::default();
    assert!(empty.is_empty());

    let summary = StartupRecoverySummary {
        recovery_dir_relative_path: Some(
            ".kerminal-recovery/20261218T143000Z-00000000-0000-0000-0000-000000000000"
                .to_owned(),
        ),
        items: vec![RecoveredItem {
            subsystem: DataMigrationSubsystem::Configuration,
            original_relative_path: "snippets/bad.toml".to_owned(),
            backup_relative_path:
                ".kerminal-recovery/20261218T143000Z-00000000-0000-0000-0000-000000000000/snippets/bad.toml"
                    .to_owned(),
            reason_code: "corrupt_snippet".to_owned(),
            impact: RecoveryImpact::FeatureUnavailable,
        }],
        isolated_workspace: true,
        previous_root_backup_name: Some(
            ".kerminal-backup-20261218T143000Z-00000000-0000-0000-0000-000000000000".to_owned(),
        ),
    };
    assert!(!summary.is_empty());
    let value = serde_json::to_value(&summary).expect("summary must serialize");
    assert_eq!(value["isolatedWorkspace"], true);
    assert!(value.get("degradedSubsystems").is_none());
    assert_eq!(
        value["items"][0]["originalRelativePath"],
        "snippets/bad.toml"
    );
    assert_eq!(value["items"][0]["reasonCode"], "corrupt_snippet");
    assert_eq!(value["items"][0]["impact"], "featureUnavailable");
    assert_eq!(
        value["previousRootBackupName"],
        ".kerminal-backup-20261218T143000Z-00000000-0000-0000-0000-000000000000"
    );
    let decoded: StartupRecoverySummary =
        serde_json::from_value(value).expect("summary round trip");
    assert_eq!(decoded, summary);
    let minimal: StartupRecoverySummary =
        serde_json::from_str("{}").expect("minimal summary decodes");
    assert_eq!(minimal, StartupRecoverySummary::default());

    let mut report = already_current_report();
    report.recovery_summary = Some(summary.clone());
    let value = serde_json::to_value(&report).expect("report with summary must serialize");
    assert!(value["recoverySummary"].get("degradedSubsystems").is_none());

    let legacy: StartupRecoverySummary = serde_json::from_str(
        r#"{"recoveryDirRelativePath":".kerminal-recovery/a","items":[],"degradedSubsystems":["plugins"],"isolatedWorkspace":false}"#,
    )
    .unwrap();
    assert_eq!(
        legacy.recovery_dir_relative_path.as_deref(),
        Some(".kerminal-recovery/a")
    );
    assert!(legacy.items.is_empty());
    assert!(!legacy.is_empty());
}

struct UnsupportedRecoveryRepository;

impl DataMigrationRepository for UnsupportedRecoveryRepository {
    fn inspect(&self) -> AppResult<DataMigrationInspection> {
        Ok(current_inspection())
    }

    fn migrate(&self) -> AppResult<DataMigrationReport> {
        Ok(already_current_report())
    }
}

struct ExplicitRecoveryRepository;

impl DataMigrationRepository for ExplicitRecoveryRepository {
    fn inspect(&self) -> AppResult<DataMigrationInspection> {
        Ok(current_inspection())
    }

    fn migrate(&self) -> AppResult<DataMigrationReport> {
        Ok(already_current_report())
    }

    fn backup_and_initialize(&self) -> AppResult<BackupAndInitializeReport> {
        Ok(BackupAndInitializeReport {
            backup_directory_name: ".kerminal-backup-20261218T143000Z-test".to_owned(),
            migration_report: already_current_report(),
        })
    }

    fn create_isolated_workspace(&self) -> AppResult<IsolatedWorkspaceReport> {
        Ok(IsolatedWorkspaceReport {
            isolated_root: PathBuf::from("isolated-root"),
            migration_report: already_current_report(),
        })
    }
}

#[test]
fn repository_recovery_operations_default_to_unsupported() {
    let service = DataMigrationService::new(Arc::new(UnsupportedRecoveryRepository));
    let backup = service
        .backup_and_initialize()
        .unwrap_err();
    assert_eq!(
        backup.public_code(),
        AppError::unsupported("x").public_code()
    );
    let isolated = service
        .create_isolated_workspace()
        .unwrap_err();
    assert_eq!(
        isolated.public_code(),
        AppError::unsupported("x").public_code()
    );
}

#[test]
fn service_forwards_explicit_recovery_operations() {
    let service = DataMigrationService::new(Arc::new(ExplicitRecoveryRepository));
    let backup = service
        .backup_and_initialize()
        .unwrap();
    assert_eq!(
        backup.backup_directory_name,
        ".kerminal-backup-20261218T143000Z-test"
    );
    assert_eq!(
        backup.migration_report.outcome,
        DataMigrationOutcome::AlreadyCurrent
    );
    let value = serde_json::to_value(&backup).expect("backup report must serialize");
    assert_eq!(
        value["backupDirectoryName"],
        ".kerminal-backup-20261218T143000Z-test"
    );
    assert_eq!(value["migrationReport"]["outcome"], "alreadyCurrent");

    let isolated = service
        .create_isolated_workspace()
        .unwrap();
    assert_eq!(isolated.isolated_root, PathBuf::from("isolated-root"));
    let value = serde_json::to_value(&isolated).expect("isolated report must serialize");
    assert_eq!(value["isolatedRoot"], "isolated-root");
    assert_eq!(value["migrationReport"]["outcome"], "alreadyCurrent");
}
