
use std::sync::Arc;

use super::*;

use dustterm_application::{
    AppResult,
    data_migration::{
        DataMigrationReadiness, DataMigrationRepository, DataMigrationService,
        StartupDisposition,
    },
    preferences::{InterfaceLanguage, ThemeMode},
};

fn test_inspection(recovery_pending: bool) -> DataMigrationInspection {
    DataMigrationInspection {
        readiness: if recovery_pending {
            DataMigrationReadiness::Current
        } else {
            DataMigrationReadiness::Blocked
        },
        data_format: Some(99),
        migration_contract: Some(5),
        blockers: Vec::new(),
        notices: Vec::new(),
        recovery_pending,
        disposition: if recovery_pending {
            StartupDisposition::MaintenanceRequired
        } else {
            StartupDisposition::RecoveryRequired
        },
        issues: Vec::new(),
        available_actions: Vec::new(),
    }
}

fn empty_report() -> DataMigrationReport {
    DataMigrationReport {
        outcome: dustterm_application::data_migration::DataMigrationOutcome::AlreadyCurrent,
        changed_file_count: 0,
        resumed: false,
        backup_relative_path: None,
        backup_relative_paths: Vec::new(),
        recovery_summary: None,
    }
}

struct StubMigration;

impl DataMigrationRepository for StubMigration {
    fn inspect(&self) -> AppResult<DataMigrationInspection> {
        Err(AppError::unsupported("Test text"))
    }

    fn migrate(&self) -> AppResult<DataMigrationReport> {
        Err(AppError::unsupported("Test text 2"))
    }
}

#[test]
fn single_instance_id_never_creates_a_missing_root() {
    let fixture = tempfile::tempdir().expect("isolated instance identity fixture");
    let root = fixture.path().join("missing").join("nested");
    let _ = crate::single_instance_id(&root).expect("read-only instance identity");
    assert!(!root.exists());
    assert!(!fixture.path().join("missing").exists());
}

#[test]
fn recovery_presentation_preserves_inspection_and_error_context() {
    use dustterm_application::data_migration::{
        DataMigrationReadiness, StartupDisposition,
    };

    let fixture = tempfile::tempdir().expect("isolated presentation fixture");
    std::fs::write(
        fixture.path().join("settings.toml"),
        "[appearance]\ninterfaceLanguage = \"zhCn\"\n",
    )
    .expect("write isolated language preference");
    let inspection = DataMigrationInspection {
        readiness: DataMigrationReadiness::Blocked,
        data_format: Some(99),
        migration_contract: Some(5),
        blockers: Vec::new(),
        notices: Vec::new(),
        recovery_pending: false,
        disposition: StartupDisposition::RecoveryRequired,
        issues: Vec::new(),
        available_actions: Vec::new(),
    };
    let presentation = presentation_for_parts(
        fixture.path(),
        Some(inspection.clone()),
        AppError::unsupported("Data folder needs confirmation"),
    );
    assert_eq!(presentation.inspection, Some(inspection));
    assert_eq!(presentation.headline_error.as_deref(), Some("The data folder needs confirmation."));
    assert!(presentation.allow_backup_and_initialize);
    assert!(presentation.diagnostic_json.contains("unsupported"));
    assert!(presentation.diagnostic_json.contains("dataFormat"));
}

#[test]
fn recovery_preferences_are_read_only_and_drive_localized_copy() {
    let fixture = tempfile::tempdir().expect("preference fixture");
    let settings = fixture.path().join("settings.toml");
    let source = b"themeMode = \"light\"\n[appearance]\ninterfaceLanguage = \"enUs\"\n";
    std::fs::write(&settings, source).expect("write preference fixture");
    let presentation = presentation_for_parts(
        fixture.path(),
        Some(test_inspection(false)),
        AppError::conflict("Data folder needs confirmation"),
    );
    assert_eq!(presentation.preferred_theme_mode, Some(ThemeMode::Light));
    assert_eq!(
        presentation.preferred_language,
        Some(InterfaceLanguage::EnUs)
    );
    assert_eq!(
        presentation.headline_error.as_deref(),
        Some("The data folder needs confirmation.")
    );
    assert!(presentation.allow_isolated_workspace);
    assert_eq!(
        std::fs::read(&settings).expect("read preference fixture"),
        source
    );
    assert_eq!(
        std::fs::read_dir(fixture.path())
            .expect("read fixture directory")
            .count(),
        1,
        "presentation construction must not create recovery files"
    );
    assert_eq!(
        localized_app_error(
            &AppError::infrastructure("The recovery background task ended unexpectedly"),
            Some(InterfaceLanguage::EnUs),
        ),
        "The recovery background task stopped unexpectedly."
    );
}

#[test]
fn recovery_data_state_marks_pending_transaction_as_partial_mutation() {
    let fixture = tempfile::tempdir().expect("partial mutation fixture");
    let root = fixture.path().join("root");
    std::fs::create_dir(&root).expect("create root");
    std::fs::create_dir(root.join(MIGRATION_DIRECTORY_NAME)).expect("create migration artifact");
    let presentation = presentation_for_parts(
        &root,
        Some(test_inspection(true)),
        AppError::outcome_unknown("After the migration commit the full current contract was not reached"),
    );
    match presentation.data_state {
        StartupRecoveryDataState::PartialMutation { backup_location } => {
            assert_eq!(backup_location.as_deref(), Some(MIGRATION_DIRECTORY_NAME));
        }
        other => panic!("expected partial mutation, got {other:?}"),
    }
}

#[test]
fn recovery_data_state_reads_pending_previous_root_backup_receipt() {
    let fixture = tempfile::tempdir().expect("backup receipt fixture");
    let root = fixture.path().join("root");
    let recovery = root.join(RECOVERY_DIRECTORY_NAME);
    std::fs::create_dir_all(&recovery).expect("create recovery fixture");
    std::fs::write(
        recovery.join(PENDING_BACKUP_RECEIPT_NAME),
        "{\"backupDirectoryName\":\"root-backup-2026\"}",
    )
    .expect("write receipt fixture");
    let presentation = presentation_for_parts(
        &root,
        Some(test_inspection(true)),
        AppError::infrastructure("Initializing the new root failed; the backup directory was kept"),
    );
    match presentation.data_state {
        StartupRecoveryDataState::PreviousRootBackedUp {
            backup_directory_name,
        } => assert_eq!(backup_directory_name, "root-backup-2026"),
        other => panic!("expected previous-root backup, got {other:?}"),
    }
}

#[test]
fn previous_backup_name_survives_retry_for_recovery_presentation() {
    let fixture = tempfile::tempdir().expect("backup context fixture");
    let root = fixture.path().join("root");
    std::fs::create_dir(&root).expect("create root");
    let mut context = StartupContext::new(
        ConfigRoot::from_path(root),
        DataMigrationService::new(Arc::new(StubMigration)),
        None,
    );
    let error = AppError::infrastructure_with_detail(
        "Initializing the new root failed; the backup directory was kept",
        "previous_root_backup_name=root-backup-retry".to_owned(),
        std::io::Error::other("isolated witness"),
    );
    context.recovery_state.observe_error(None, &error);
    let presentation = presentation_for_context(&context, None, error);
    assert!(matches!(
        presentation.data_state,
        StartupRecoveryDataState::PreviousRootBackedUp { .. }
    ));
}

#[test]
fn committed_history_does_not_force_partial_mutation() {
    let fixture = tempfile::tempdir().expect("committed history fixture");
    let root = fixture.path().join("root");
    let migration = root.join(MIGRATION_DIRECTORY_NAME);
    std::fs::create_dir_all(&migration).expect("create migration fixture");
    std::fs::write(migration.join("active.json"), "{\"state\":\"committed\"}")
        .expect("write committed journal");
    let presentation = presentation_for_parts(
        &root,
        Some(test_inspection(false)),
        AppError::unsupported("Data folder needs confirmation"),
    );
    assert_eq!(presentation.data_state, StartupRecoveryDataState::Untouched);
}

#[test]
fn already_current_report_preserves_untouched_healthy_context() {
    let fixture = tempfile::tempdir().expect("healthy context fixture");
    let mut context = StartupContext::new(
        ConfigRoot::from_path(fixture.path().to_path_buf()),
        DataMigrationService::new(Arc::new(StubMigration)),
        None,
    );
    context.observe_report(&empty_report());
    let mut inspection = test_inspection(false);
    inspection.readiness = DataMigrationReadiness::Current;
    inspection.disposition = StartupDisposition::Ready;
    let presentation = presentation_for_context(
        &context,
        Some(inspection),
        AppError::infrastructure("Could not open the workbench window"),
    );
    assert_eq!(presentation.data_state, StartupRecoveryDataState::Untouched);
}
