//! One-time migration of the old window state.

use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use dustterm_application::{
    AppError, AppResult,
    data_migration::{DataMigrationSubsystem, RecoveryImpact},
    platform::window_state::{WindowRect, WindowStateSnapshot},
};
use serde::Deserialize;

use super::FileEdit;
use super::workspace::outcome::PlannerOutcome;
use crate::platform::window_state::validate_current_window_state;

const CURRENT_FILE_NAME: &str = "window-state.json";
const MAX_STATE_BYTES: u64 = 16 * 1024;

pub(super) fn inspect_current_window_state_outcome(root: &Path) -> AppResult<PlannerOutcome> {
    let mut outcome = PlannerOutcome::new();
    let current_path = root.join(CURRENT_FILE_NAME);
    let metadata = match fs::symlink_metadata(&current_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(outcome),
        Err(_) => {
            outcome.push_issue(
                "unsafe_window_state_path",
                DataMigrationSubsystem::WindowState,
                RecoveryImpact::FeatureUnavailable,
                Some(CURRENT_FILE_NAME.to_owned()),
                Some("The window state cannot be read right now; the original file was kept".to_owned()),
            );
            return Ok(outcome);
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        outcome.push_issue(
            "unsafe_window_state_path",
            DataMigrationSubsystem::WindowState,
            RecoveryImpact::FeatureUnavailable,
            Some(CURRENT_FILE_NAME.to_owned()),
            Some("The window state path is not a safe regular file; the original path was kept".to_owned()),
        );
        return Ok(outcome);
    }
    if metadata.len() > MAX_STATE_BYTES {
        outcome.push_issue(
            "unsupported_window_state",
            DataMigrationSubsystem::WindowState,
            RecoveryImpact::FeatureUnavailable,
            Some(CURRENT_FILE_NAME.to_owned()),
            Some("The window state exceeds the health check limit; the original file was kept".to_owned()),
        );
        return Ok(outcome);
    }
    let bytes = match fs::read(&current_path) {
        Ok(bytes) => bytes,
        Err(_) => {
            outcome.push_issue(
                "unsafe_window_state_path",
                DataMigrationSubsystem::WindowState,
                RecoveryImpact::FeatureUnavailable,
                Some(CURRENT_FILE_NAME.to_owned()),
                Some("The window state cannot be read right now; the original file was kept".to_owned()),
            );
            return Ok(outcome);
        }
    };
    let document = match serde_json::from_slice::<serde_json::Value>(&bytes) {
        Ok(document) => document,
        Err(_) => {
            outcome.push_quarantine(
                DataMigrationSubsystem::WindowState,
                CURRENT_FILE_NAME,
                "corrupt_window_state",
                RecoveryImpact::Notice,
                Some("The window state JSON is damaged; it was archived separately".to_owned()),
                true,
            );
            return Ok(outcome);
        }
    };
    if document
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .is_some_and(|version| version > 1)
    {
        outcome.push_issue(
            "unsupported_window_state",
            DataMigrationSubsystem::WindowState,
            RecoveryImpact::FeatureUnavailable,
            Some(CURRENT_FILE_NAME.to_owned()),
            Some("The window state uses a newer schema; the original file was kept".to_owned()),
        );
        return Ok(outcome);
    }
    match validate_current_window_state(&current_path) {
        Ok(true) => {}
        Ok(false) => {}
        Err(_) => outcome.push_quarantine(
            DataMigrationSubsystem::WindowState,
            CURRENT_FILE_NAME,
            "corrupt_window_state",
            RecoveryImpact::Notice,
            Some("The window state content is damaged; it was archived separately".to_owned()),
            true,
        ),
    }
    Ok(outcome)
}

pub(super) fn plan_window_state_migration_outcome(
    root: &Path,
    legacy_path: Option<&Path>,
) -> AppResult<PlannerOutcome> {
    let mut outcome = PlannerOutcome::new();
    let current_path = root.join(CURRENT_FILE_NAME);
    match validate_current_window_state(&current_path) {
        Ok(true) => return Ok(outcome),
        Ok(false) => {}
        Err(_) => {
            match fs::symlink_metadata(&current_path) {
                Ok(metadata) if !metadata.file_type().is_symlink() && metadata.is_file() => {
                    outcome.push_quarantine(
                        DataMigrationSubsystem::WindowState,
                        CURRENT_FILE_NAME,
                        "corrupt_window_state",
                        RecoveryImpact::Notice,
                        Some("The window state file is damaged or its version is not supported".to_owned()),
                        true,
                    );
                }
                Ok(_) => outcome.push_issue(
                    "unsafe_window_state_path",
                    DataMigrationSubsystem::WindowState,
                    RecoveryImpact::Notice,
                    Some(CURRENT_FILE_NAME.to_owned()),
                    Some("The window state path is not a regular file that can be isolated safely".to_owned()),
                ),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => outcome.push_issue(
                    "unsafe_window_state_path",
                    DataMigrationSubsystem::WindowState,
                    RecoveryImpact::Notice,
                    Some(CURRENT_FILE_NAME.to_owned()),
                    Some("The window state store cannot be read right now".to_owned()),
                ),
            }
            return Ok(outcome);
        }
    }
    let Some(legacy_path) = legacy_path else {
        return Ok(outcome);
    };
    let snapshot = match read_legacy_file(legacy_path) {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) | Err(_) => {
            outcome.push_issue(
                "window_state_legacy_skipped",
                DataMigrationSubsystem::WindowState,
                RecoveryImpact::Notice,
                None,
                Some("The old window state is missing or invalid; it was not imported".to_owned()),
            );
            return Ok(outcome);
        }
    };
    let mut after = serde_json::to_vec(&serde_json::json!({
        "schema_version": 1,
        "revision": 1,
        "state": {
            "normal_bounds": snapshot.normal_bounds,
            "maximized": snapshot.maximized,
            "fullscreen": snapshot.fullscreen,
        },
    }))
    .map_err(|_| AppError::infrastructure("Could not encode the migrated window state"))?;
    after.push(b'\n');
    outcome.push_edit(FileEdit {
        relative_path: PathBuf::from(CURRENT_FILE_NAME),
        before: None,
        after,
    });
    Ok(outcome)
}

#[derive(Deserialize)]
struct LegacyWindowStateFile {
    main: LegacyWindowState,
}

#[derive(Deserialize)]
struct LegacyWindowState {
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    #[serde(default)]
    prev_x: Option<i32>,
    #[serde(default)]
    prev_y: Option<i32>,
    #[serde(default)]
    maximized: bool,
    #[serde(default)]
    fullscreen: bool,
}

fn read_legacy_file(path: &Path) -> AppResult<Option<WindowStateSnapshot>> {
    let Some(bytes) = read_bounded_file(path)? else {
        return Ok(None);
    };
    let file = serde_json::from_slice::<LegacyWindowStateFile>(&bytes)
        .map_err(|_| AppError::configuration_corrupt("Old window state"))?;
    let x = if file.main.maximized {
        file.main.prev_x.unwrap_or(file.main.x)
    } else {
        file.main.x
    };
    let y = if file.main.maximized {
        file.main.prev_y.unwrap_or(file.main.y)
    } else {
        file.main.y
    };
    let snapshot = WindowStateSnapshot {
        normal_bounds: WindowRect {
            x,
            y,
            width: file.main.width,
            height: file.main.height,
        },
        maximized: file.main.maximized,
        fullscreen: file.main.fullscreen,
        host_navigation: None,
    };
    if !snapshot.normal_bounds.is_valid() {
        return Err(AppError::configuration_corrupt("Old window state"));
    }
    Ok(Some(snapshot))
}

fn read_bounded_file(path: &Path) -> AppResult<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(AppError::infrastructure("Could not read the old window state")),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > MAX_STATE_BYTES
    {
        return Err(AppError::configuration_corrupt("Old window state"));
    }
    let file = fs::File::open(path).map_err(|_| AppError::infrastructure("Could not read the old window state"))?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_STATE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| AppError::infrastructure("Could not read the old window state"))?;
    if bytes.len() as u64 > MAX_STATE_BYTES {
        return Err(AppError::configuration_corrupt("Old window state"));
    }
    Ok(Some(bytes))
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_window_state_unit.rs"]
mod tests;
