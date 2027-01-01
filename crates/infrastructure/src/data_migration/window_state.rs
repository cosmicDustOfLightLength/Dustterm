//! Checks the saved window state.

use std::{
    fs,
    io,
    path::Path,
};

use dustterm_application::{
    AppResult,
    data_migration::{DataMigrationSubsystem, RecoveryImpact},
};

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

pub(super) fn plan_window_state_migration_outcome(root: &Path) -> AppResult<PlannerOutcome> {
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
    Ok(outcome)
}
