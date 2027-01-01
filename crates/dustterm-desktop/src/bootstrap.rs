//! Migration gate shared by the program and maintenance commands; it starts no services.

use std::{
    error::Error,
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use dustterm_application::{
    AppError, AppResult,
    data_migration::{
        DataMigrationInspection, DataMigrationReport, DataMigrationService,
    },
};
use dustterm_infrastructure::data_migration::FileDataMigrationRepository;

use crate::config_root::ConfigRoot;

pub(crate) fn migration_service(
    root: &Path,
    legacy_window_state: Option<&Path>,
) -> DataMigrationService {
    let repository = FileDataMigrationRepository::new(root);
    let repository = match legacy_window_state {
        Some(path) => repository.with_legacy_window_state(path),
        None => repository,
    };
    let repository = if ConfigRoot::points_to_formal_default(root) {
        repository.with_legacy_instance_check()
    } else {
        repository
    };
    DataMigrationService::new(Arc::new(repository))
}

pub(crate) struct PreparedMigrationService {
    pub service: DataMigrationService,
    #[allow(dead_code)]
    pub inspection: Option<DataMigrationInspection>,
    #[allow(dead_code)]
    pub inspection_error: Option<AppError>,
}

pub(crate) fn prepare_migration_service(
    root: &Path,
    legacy_window_state: Option<&Path>,
) -> AppResult<PreparedMigrationService> {
    let service = migration_service(root, legacy_window_state);
    let (inspection, inspection_error) = match service.inspect() {
        Ok(inspection) => (Some(inspection), None),
        Err(error) => (None, Some(error)),
    };
    Ok(PreparedMigrationService {
        service,
        inspection,
        inspection_error,
    })
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct StartupMigrationError {
    pub inspection: Option<DataMigrationInspection>,
    pub error: AppError,
}

#[allow(dead_code)]
impl StartupMigrationError {
    pub fn public_code(&self) -> dustterm_application::PublicErrorCode {
        self.error.public_code()
    }

    pub fn public_message(&self) -> &'static str {
        self.error.public_message()
    }
}

impl fmt::Display for StartupMigrationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.public_message())
    }
}

impl Error for StartupMigrationError {}

pub(crate) fn run_startup_migration(
    service: &DataMigrationService,
) -> Result<DataMigrationReport, Box<StartupMigrationError>> {
    service.migrate().map_err(|error| {
        Box::new(StartupMigrationError {
            inspection: service.inspect().ok(),
            error,
        })
    })
}

#[allow(dead_code)]
pub(crate) fn allow_backup_and_initialize(
    root: &Path,
    inspection: Option<&DataMigrationInspection>,
) -> bool {
    let absolute = if root.is_absolute() {
        root.to_path_buf()
    } else {
        let Ok(current) = std::env::current_dir() else {
            return false;
        };
        current.join(root)
    };
    let absolute = crate::config_root::normalize_path(&absolute);
    if absolute.parent().is_none() {
        return false;
    }
    let Ok(metadata) = std::fs::symlink_metadata(&absolute) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return false;
    }
    if ConfigRoot::points_to_default(&absolute) {
        return true;
    }
    if inspection.is_some_and(|inspection| inspection.data_format.is_some()) {
        return true;
    }
    has_dustterm_ownership_evidence(&absolute)
}

#[allow(dead_code)]
fn has_dustterm_ownership_evidence(root: &Path) -> bool {
    const OWNERSHIP_FILES: &[&str] = &[
        ".dustterm-format.toml",
        // Before the first start of a version after 0.1.18.
        ".kerminal-format.toml",
        "hosts/groups.toml",
        "vault/vault.json",
        "workspace/workspace.json",
    ];
    OWNERSHIP_FILES.iter().any(|relative| {
        std::fs::symlink_metadata(root.join(relative))
            .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
    })
}

pub(crate) fn legacy_window_state_path(explicit_root: bool) -> Option<PathBuf> {
    if !legacy_window_state_enabled(
        ConfigRoot::uses_formal_default(),
        explicit_root,
        ConfigRoot::is_chosen(),
        ConfigRoot::resolve()
            .ok()
            .is_some_and(|root| ConfigRoot::points_to_formal_default(root.as_path())),
    ) {
        return None;
    }
    dirs::config_dir().map(|directory| {
        directory
            .join("io.github.kongweiguang.kerminal")
            .join(".window-state.json")
    })
}

fn legacy_window_state_enabled(
    formal_build: bool,
    explicit_root: bool,
    environment_override: bool,
    formal_root: bool,
) -> bool {
    formal_build && formal_root && !explicit_root && !environment_override
}

#[cfg(test)]
#[path = "../tests/support/bootstrap_unit.rs"]
mod tests;
