//! Gives files and folders of the data folder their present names.
//!
//! Versions up to 0.1.18 used the names of the original program. The records inside list these
//! names too, and the check at start would take a record with another name for damaged. Each step
//! can be repeated, so a start that was interrupted here just continues.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use dustterm_application::{AppError, AppResult};

use super::{journal, marker, recovery};
use crate::storage::{CommitMode, StorageCoordinator, commit_staged_file};

pub(super) const OLD_MARKER: &str = ".kerminal-format.toml";
const OLD_MIGRATION: &str = ".kerminal-migration";
const OLD_RECOVERY: &str = ".kerminal-recovery";
/// Files moved here while a folder is set aside; the record of an interrupted start names them.
pub(super) const OLD_STAGING_PREFIX: &str = ".kerminal-quarantine-";
const REWRITTEN_SUFFIX: &str = ".renaming";
const RENAME_TRIES: u32 = 10;

/// Call it before anything else looks at the data folder. Does nothing when no old name is there.
pub fn adopt_present_names(root: &Path) -> AppResult<()> {
    // The marker goes last: as long as it has the old name, the work is not finished.
    let names = [
        (OLD_MIGRATION, journal::MIGRATION_DIRECTORY),
        (OLD_RECOVERY, recovery::RECOVERY_DIRECTORY),
        (OLD_MARKER, marker::MARKER_FILE_NAME),
    ];
    if !names.iter().any(|(old, _)| exists(&root.join(old))) {
        return Ok(());
    }
    let storage = StorageCoordinator::new(root.to_path_buf());
    let _guard = storage
        .lock()
        .map_err(|error| AppError::infrastructure_with_source("The data folder is in use", error))?;
    let work = || -> io::Result<()> {
        rename_waiting_files(root, &root.join(OLD_MIGRATION))?;
        rewrite_migration_records(root, &root.join(OLD_MIGRATION))?;
        rewrite_recovery_records(root, &root.join(OLD_RECOVERY))?;
        make_room_for_last_record(root)?;
        for (old, new) in names {
            move_entry(&root.join(old), &root.join(new))?;
        }
        Ok(())
    };
    work().map_err(|error| {
        AppError::infrastructure_with_source(
            "Renaming files in the data folder failed; start Dustterm again",
            error,
        )
    })?;
    tracing::info!(event = "DATA_FOLDER_NAMES_ADOPTED");
    Ok(())
}

/// New contents that an interrupted migration has put next to the files it changes.
fn rename_waiting_files(root: &Path, folder: &Path) -> io::Result<()> {
    let active = fs::read(folder.join("active.json")).unwrap_or_default();
    let Ok(active) = serde_json::from_slice::<journal::MigrationJournal>(&active) else {
        return Ok(());
    };
    for (index, entry) in active.files.iter().enumerate() {
        // The path comes from a file, so it has to stay inside the data folder.
        let in_folder = Path::new(&entry.relative_path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        let path = root.join(&entry.relative_path);
        let (Some(name), true) = (path.file_name(), in_folder) else {
            continue;
        };
        let (name, operation) = (name.to_string_lossy(), &active.operation_id);
        let old = path.with_file_name(format!(".{name}.kerminal-{operation}-{index}.pending"));
        if exists(&old) {
            let name = if name == OLD_MARKER { marker::MARKER_FILE_NAME.into() } else { name };
            let new = format!(".{name}.dustterm-{operation}-{index}.pending");
            rename_patiently(&old, &path.with_file_name(new))?;
        }
    }
    Ok(())
}

/// When an older version has used the folder once more, its record is the last one. The present
/// record then goes to the finished ones, as at the start of any migration.
fn make_room_for_last_record(root: &Path) -> io::Result<()> {
    let record = root.join(journal::MIGRATION_DIRECTORY).join("active.json");
    if !root.join(OLD_MIGRATION).join("active.json").is_file() || !record.is_file() {
        return Ok(());
    }
    // A record that is damaged or not finished stays; the check after this deals with it.
    let Ok(Some(present)) = journal::read_active_journal(root) else {
        return Ok(());
    };
    if journal::archive_committed_journal(root, &present).is_err() {
        return Ok(());
    }
    match fs::remove_file(&record) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_plain_folder(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn children(folder: &Path) -> io::Result<Vec<PathBuf>> {
    fs::read_dir(folder)?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect()
}

fn rewrite_migration_records(root: &Path, folder: &Path) -> io::Result<()> {
    if !is_plain_folder(folder) {
        return Ok(());
    }
    let changes = [
        (quoted(OLD_MARKER), quoted(marker::MARKER_FILE_NAME)),
        (
            format!("\"{OLD_MIGRATION}"),
            format!("\"{}", journal::MIGRATION_DIRECTORY),
        ),
    ];
    for path in children(folder)? {
        if is_plain_folder(&path) {
            rewrite_records(root, &path, &changes)?;
            rename_markers(&path)?;
        }
    }
    rewrite_records(root, folder, &changes)
}

/// The paths inside `originals` stay as they are: they name what was set aside.
fn rewrite_recovery_records(root: &Path, folder: &Path) -> io::Result<()> {
    if !is_plain_folder(folder) {
        return Ok(());
    }
    let changes = [(
        format!("\"{OLD_RECOVERY}"),
        format!("\"{}", recovery::RECOVERY_DIRECTORY),
    )];
    for path in children(folder)? {
        if is_plain_folder(&path) {
            rewrite_records(root, &path, &changes)?;
        }
    }
    rewrite_records(root, folder, &changes)
}

fn quoted(name: &str) -> String {
    format!("\"{name}\"")
}

/// Changes the JSON files directly in `folder`.
fn rewrite_records(root: &Path, folder: &Path, changes: &[(String, String)]) -> io::Result<()> {
    for path in children(folder)? {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.ends_with(REWRITTEN_SUFFIX) {
            // Left by an interrupted start.
            fs::remove_file(&path)?;
            continue;
        }
        if !name.ends_with(".json") || !fs::symlink_metadata(&path)?.is_file() {
            continue;
        }
        // A damaged record stays as it is; the check after this deals with it.
        let Ok(text) = String::from_utf8(fs::read(&path)?) else {
            continue;
        };
        let changed = changes
            .iter()
            .fold(text.clone(), |text, (old, new)| text.replace(old, new));
        if changed == text {
            continue;
        }
        let staged = path.with_file_name(format!("{name}{REWRITTEN_SUFFIX}"));
        journal::write_new_file(root, &staged, changed.as_bytes()).map_err(io::Error::other)?;
        commit_staged_file(&staged, &path, CommitMode::ReplaceExisting)
            .map_err(|error| io::Error::other(format!("{error:?}")))?;
    }
    Ok(())
}

/// The copies of the marker in the backups of a migration.
fn rename_markers(folder: &Path) -> io::Result<()> {
    for path in children(folder)? {
        if is_plain_folder(&path) {
            rename_markers(&path)?;
        } else if path.file_name().is_some_and(|name| name == OLD_MARKER) {
            fs::rename(&path, path.with_file_name(marker::MARKER_FILE_NAME))?;
        }
    }
    Ok(())
}

/// Both names exist after an older version has used the folder once more. Then the present one
/// stays and only gets what it lacks.
fn move_entry(old: &Path, new: &Path) -> io::Result<()> {
    if !exists(old) {
        return Ok(());
    }
    if !exists(new) {
        return rename_patiently(old, new);
    }
    if is_plain_folder(old) && is_plain_folder(new) {
        for child in children(old)? {
            let target = new.join(child.file_name().unwrap_or_default());
            if !exists(&target) {
                rename_patiently(&child, &target)?;
            }
        }
        // Not empty when both have a file of the same name; nothing may be lost then.
        let _ = fs::remove_dir(old);
        return Ok(());
    }
    if old.file_name().is_some_and(|name| name == OLD_MARKER) {
        return fs::remove_file(old);
    }
    Ok(())
}

/// A virus scanner on Windows may hold a file for a moment.
fn rename_patiently(old: &Path, new: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match fs::rename(old, new) {
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied && tries < RENAME_TRIES =>
            {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/old_data_names.rs"]
mod tests;
