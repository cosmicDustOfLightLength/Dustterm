//! Reads theme files, with limits.

use std::{fs::File, io::Read, path::Path};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    preferences::{MAX_THEME_IMPORT_BYTES, ThemeImportFileLoader},
};

#[derive(Clone, Copy, Debug, Default)]
pub struct LocalThemeImportFileLoader;

#[async_trait]
impl ThemeImportFileLoader for LocalThemeImportFileLoader {
    async fn load_theme_file(&self, path: &Path, max_bytes: usize) -> AppResult<Vec<u8>> {
        if max_bytes > MAX_THEME_IMPORT_BYTES {
            return Err(AppError::invalid("The theme file read budget exceeds the allowed size"));
        }
        let limit = max_bytes
            .checked_add(1)
            .and_then(|value| u64::try_from(value).ok())
            .ok_or_else(|| AppError::invalid("The theme file read budget is invalid"))?;
        let path = path.to_path_buf();
        tokio::task::spawn_blocking(move || {
            let file = File::open(path)
                .map_err(|error| AppError::infrastructure_with_source("Could not read the theme file", error))?;
            let mut bytes = Vec::new();
            file.take(limit)
                .read_to_end(&mut bytes)
                .map_err(|error| AppError::infrastructure_with_source("Could not read the theme file", error))?;
            if bytes.len() > max_bytes {
                return Err(AppError::invalid("The theme file exceeds the allowed size"));
            }
            Ok(bytes)
        })
        .await
        .map_err(|error| AppError::infrastructure_with_source("The theme file read task failed", error))?
    }
}

#[cfg(test)]
#[path = "../../tests/unit/theme_import_fs.rs"]
mod tests;
