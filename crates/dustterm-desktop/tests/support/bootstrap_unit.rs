
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use dustterm_application::{
    AppError, AppResult,
    data_migration::{
        DataMigrationInspection, DataMigrationOutcome,
        DataMigrationReadiness, DataMigrationReport, DataMigrationRepository, DataMigrationService,
        StartupDisposition,
    },
};

use super::{
    allow_backup_and_initialize, legacy_window_state_enabled,
    migration_service, run_startup_migration,
};

fn inspection(
    readiness: DataMigrationReadiness,
    migration_contract: Option<u32>,
    recovery_pending: bool,
    disposition: StartupDisposition,
) -> DataMigrationInspection {
    DataMigrationInspection {
        readiness,
        data_format: Some(4),
        migration_contract,
        blockers: Vec::new(),
        notices: Vec::new(),
        recovery_pending,
        disposition,
        issues: Vec::new(),
        available_actions: Vec::new(),
    }
}

fn report(outcome: DataMigrationOutcome) -> DataMigrationReport {
    DataMigrationReport {
        outcome,
        changed_file_count: usize::from(outcome != DataMigrationOutcome::AlreadyCurrent),
        resumed: outcome == DataMigrationOutcome::Resumed,
        backup_relative_path: None,
        backup_relative_paths: Vec::new(),
        recovery_summary: None,
    }
}

struct RejectingMigration {
    called: Arc<AtomicBool>,
    error: AppError,
    inspection: DataMigrationInspection,
}

impl DataMigrationRepository for RejectingMigration {
    fn inspect(&self) -> AppResult<DataMigrationInspection> {
        Ok(self.inspection.clone())
    }

    fn migrate(&self) -> AppResult<DataMigrationReport> {
        self.called.store(true, Ordering::SeqCst);
        Err(self.error.clone())
    }
}

struct ContractThreeMigration {
    called: Arc<AtomicBool>,
}

impl DataMigrationRepository for ContractThreeMigration {
    fn inspect(&self) -> AppResult<DataMigrationInspection> {
        Ok(inspection(
            DataMigrationReadiness::Legacy,
            Some(3),
            false,
            StartupDisposition::MaintenanceRequired,
        ))
    }

    fn migrate(&self) -> AppResult<DataMigrationReport> {
        self.called.store(true, Ordering::SeqCst);
        Ok(report(DataMigrationOutcome::Migrated))
    }
}

#[test]
fn legacy_source_is_only_enabled_for_the_formal_default_root() {
    for formal_build in [false, true] {
        for explicit_root in [false, true] {
            for environment_override in [false, true] {
                for formal_root in [false, true] {
                    assert_eq!(
                        legacy_window_state_enabled(
                            formal_build,
                            explicit_root,
                            environment_override,
                            formal_root
                        ),
                        formal_root && formal_build && !explicit_root && !environment_override,
                    );
                }
            }
        }
    }
}

#[test]
fn failed_or_unknown_migration_never_starts_desktop_resources() {
    for error in [
        AppError::configuration_corrupt("Migration test"),
        AppError::unsupported("Test text"),
        AppError::conflict("Test text 2"),
        AppError::outcome_unknown("Test text 3"),
    ] {
        let called = Arc::new(AtomicBool::new(false));
        let expected_code = error.public_code();
        let expected_message = error.public_message();
        let service = DataMigrationService::new(Arc::new(RejectingMigration {
            called: Arc::clone(&called),
            error,
            inspection: inspection(
                DataMigrationReadiness::Blocked,
                Some(3),
                false,
                StartupDisposition::RecoveryRequired,
            ),
        }));
        let failure =
            run_startup_migration(&service).expect_err("migration failure must stop startup");
        assert!(called.load(Ordering::SeqCst));
        assert_eq!(failure.public_code(), expected_code);
        assert_eq!(failure.public_message(), expected_message);
        assert_eq!(
            failure
                .inspection
                .as_ref()
                .and_then(|inspection| inspection.migration_contract),
            Some(3),
            "rich inspection must survive the original failure"
        );
    }
}

#[test]
fn contract_three_migrates_cleanly_without_an_exemption() {
    let called = Arc::new(AtomicBool::new(false));
    let service = DataMigrationService::new(Arc::new(ContractThreeMigration {
        called: Arc::clone(&called),
    }));
    let report =
        run_startup_migration(&service).expect("contract 3 is a supported previous format");
    assert!(called.load(Ordering::SeqCst));
    assert_eq!(report.outcome, DataMigrationOutcome::Migrated);
    assert_eq!(report.changed_file_count, 1);
}

#[test]
fn pending_recovery_and_transient_errors_are_never_swallowed() {
    let called = Arc::new(AtomicBool::new(false));
    let service = DataMigrationService::new(Arc::new(RejectingMigration {
        called: Arc::clone(&called),
        error: AppError::conflict("Test text 2"),
        inspection: inspection(
            DataMigrationReadiness::Current,
            Some(3),
            true,
            StartupDisposition::MaintenanceRequired,
        ),
    }));
    let failure = run_startup_migration(&service).expect_err("pending recovery must block");
    assert_eq!(failure.public_code(), AppError::conflict("x").public_code());
    assert!(
        failure
            .inspection
            .is_some_and(|inspection| inspection.recovery_pending)
    );
}

#[test]
fn successful_migration_commits_before_the_start_callback() {
    let fixture = tempfile::tempdir().expect("isolated bootstrap fixture");
    let root = fixture.path().join("new-current-root");
    let service = migration_service(&root, None);
    let report = run_startup_migration(&service).expect("migration succeeded");
    assert_eq!(report.outcome, DataMigrationOutcome::Initialized);
    assert_eq!(
        service
            .inspect()
            .expect("committed migration inspection")
            .readiness,
        DataMigrationReadiness::Current,
    );
}

#[test]
fn backup_initialization_requires_verified_root_ownership() {
    let fixture = tempfile::tempdir().expect("isolated backup policy fixture");
    let foreign = fixture.path().join("Documents");
    std::fs::create_dir(&foreign).expect("foreign directory");
    std::fs::write(foreign.join("notes.txt"), b"foreign").expect("foreign file");
    assert!(!allow_backup_and_initialize(&foreign, None));

    let generic_settings = fixture.path().join("generic-settings");
    std::fs::create_dir(&generic_settings).expect("generic settings directory");
    std::fs::write(generic_settings.join("settings.toml"), b"theme = 'system'")
        .expect("generic settings file");
    assert!(!allow_backup_and_initialize(&generic_settings, None));

    let owned = fixture.path().join("owned");
    std::fs::create_dir_all(owned.join("hosts")).expect("owned directory");
    std::fs::write(owned.join("hosts/groups.toml"), b"groups = []").expect("Dustterm file");
    assert!(allow_backup_and_initialize(&owned, None));

    let formatted = fixture.path().join("formatted");
    std::fs::create_dir(&formatted).expect("formatted directory");
    let mut formatted_inspection = inspection(
        DataMigrationReadiness::Current,
        Some(5),
        false,
        StartupDisposition::Ready,
    );
    formatted_inspection.data_format = Some(4);
    assert!(allow_backup_and_initialize(
        &formatted,
        Some(&formatted_inspection)
    ));

    let file = fixture.path().join("not-a-directory");
    std::fs::write(&file, b"file").expect("file fixture");
    assert!(!allow_backup_and_initialize(
        &file,
        Some(&formatted_inspection)
    ));
    assert!(!allow_backup_and_initialize(
        Path::new("/"),
        Some(&formatted_inspection)
    ));
}

#[cfg(unix)]
#[test]
fn backup_initialization_rejects_symlink_roots() {
    let fixture = tempfile::tempdir().expect("isolated symlink policy fixture");
    let target = fixture.path().join("target");
    std::fs::create_dir(&target).expect("target directory");
    std::fs::create_dir_all(target.join("hosts")).expect("ownership directory");
    std::fs::write(target.join("hosts/groups.toml"), b"groups = []").expect("ownership file");
    let link = fixture.path().join("link");
    std::os::unix::fs::symlink(&target, &link).expect("directory symlink");
    assert!(!allow_backup_and_initialize(&link, None));
}
