//! Reads and writes the format marker `.dustterm-format.toml`.

use std::{
    fs,
    io::{self, Read},
    path::Path,
};

use dustterm_application::{AppError, AppResult, data_migration::DataMigrationBlocker};
use serde::{Deserialize, Serialize};

pub(super) const MARKER_FILE_NAME: &str = ".dustterm-format.toml";
pub(super) const CURRENT_DATA_FORMAT: u32 = 4;
pub(super) const CURRENT_MIGRATION_CONTRACT: u32 = 5;
pub(super) const LEGACY_GIT_SYNC_MIGRATION_CONTRACT: u32 = 4;
pub(super) const PROFILE_HOST_SPLIT_CONTRACT: u32 = 3;
pub(super) const FILE_TABS_MIGRATION_CONTRACT: u32 = 3;
pub(super) const PREVIOUS_MIGRATION_CONTRACT: u32 = 2;
pub(super) const EARLIEST_MIGRATION_CONTRACT: u32 = 1;
const MAX_MARKER_BYTES: u64 = 4 * 1024;
const MAX_MARKER_PROBE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MarkerRead {
    Missing,
    Current,
    PreviousSupported(u32),
    Blocked(DataMigrationBlocker),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct MarkerFields {
    pub data_format: Option<u32>,
    pub migration_contract: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MarkerReadDetails {
    pub state: MarkerRead,
    pub fields: MarkerFields,
    pub protected_unclassifiable: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct FormatMarker {
    data_format: u32,
    migration_contract: u32,
}

pub(super) fn read_marker(root: &Path) -> AppResult<MarkerRead> {
    Ok(read_marker_detailed(root)?.state)
}

pub(super) fn read_marker_detailed(root: &Path) -> AppResult<MarkerReadDetails> {
    read_marker_file(&root.join(MARKER_FILE_NAME))
}

pub(super) fn read_marker_file(path: &Path) -> AppResult<MarkerReadDetails> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(MarkerReadDetails {
                state: MarkerRead::Missing,
                fields: MarkerFields::default(),
                protected_unclassifiable: false,
            });
        }
        Err(source) => {
            return Err(AppError::infrastructure_with_source(
                "Reading the user data format marker failed",
                source,
            ));
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Ok(MarkerReadDetails {
            state: MarkerRead::Blocked(DataMigrationBlocker::MarkerCorrupt),
            fields: MarkerFields::default(),
            protected_unclassifiable: false,
        });
    }
    if metadata.len() > MAX_MARKER_BYTES {
        let file = fs::File::open(path).map_err(|source| {
            AppError::infrastructure_with_source("Reading the user data format marker failed", source)
        })?;
        let mut probe = Vec::new();
        file.take(MAX_MARKER_PROBE_BYTES)
            .read_to_end(&mut probe)
            .map_err(|source| {
                AppError::infrastructure_with_source("Reading the user data format marker failed", source)
            })?;
        return Ok(MarkerReadDetails {
            state: MarkerRead::Blocked(DataMigrationBlocker::MarkerCorrupt),
            fields: probe_marker_fields(&probe),
            protected_unclassifiable: true,
        });
    }
    let bytes = fs::read(path).map_err(|source| {
        AppError::infrastructure_with_source("Reading the user data format marker failed", source)
    })?;
    classify_marker_bytes_detailed(&bytes)
}

pub(super) fn classify_marker_bytes(bytes: &[u8]) -> AppResult<MarkerRead> {
    Ok(classify_marker_bytes_detailed(bytes)?.state)
}

pub(super) fn classify_marker_bytes_detailed(bytes: &[u8]) -> AppResult<MarkerReadDetails> {
    if bytes.len() as u64 > MAX_MARKER_BYTES {
        let probe_len = bytes
            .len()
            .min(usize::try_from(MAX_MARKER_PROBE_BYTES).unwrap_or(usize::MAX));
        return Ok(MarkerReadDetails {
            state: MarkerRead::Blocked(DataMigrationBlocker::MarkerCorrupt),
            fields: probe_marker_fields(&bytes[..probe_len]),
            protected_unclassifiable: true,
        });
    }
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => return Ok(corrupt_marker()),
    };
    let value: toml::Value = match toml::from_str(text) {
        Ok(value) => value,
        Err(_) => return Ok(raw_future_marker(text).unwrap_or_else(corrupt_marker)),
    };
    let Some(table) = value.as_table() else {
        return Ok(raw_future_marker(text).unwrap_or_else(corrupt_marker));
    };
    let data_format_raw = probe_i64(table.get("data_format"));
    let migration_contract_raw = probe_i64(table.get("migration_contract"));
    let fields = MarkerFields {
        data_format: data_format_raw.map(saturate_u32),
        migration_contract: migration_contract_raw.map(saturate_u32),
    };
    if let Some(data_format) = data_format_raw
        && data_format > i64::from(CURRENT_DATA_FORMAT)
    {
        return Ok(MarkerReadDetails {
            state: MarkerRead::Blocked(DataMigrationBlocker::FutureDataFormat {
                data_format: saturate_u32(data_format),
            }),
            fields,
            protected_unclassifiable: false,
        });
    }
    if let Some(migration_contract) = migration_contract_raw
        && migration_contract > i64::from(CURRENT_MIGRATION_CONTRACT)
    {
        return Ok(MarkerReadDetails {
            state: MarkerRead::Blocked(DataMigrationBlocker::FutureMigrationContract {
                migration_contract: saturate_u32(migration_contract),
            }),
            fields,
            protected_unclassifiable: false,
        });
    }
    let marker = match toml::from_str::<FormatMarker>(text) {
        Ok(marker) => marker,
        Err(_) => {
            return Ok(raw_future_marker(text).unwrap_or(MarkerReadDetails {
                state: MarkerRead::Blocked(DataMigrationBlocker::MarkerCorrupt),
                fields,
                protected_unclassifiable: false,
            }));
        }
    };
    let state = if marker.data_format != CURRENT_DATA_FORMAT {
        MarkerRead::Blocked(DataMigrationBlocker::UnsupportedDataFormat {
            data_format: marker.data_format,
        })
    } else if matches!(
        marker.migration_contract,
        EARLIEST_MIGRATION_CONTRACT
            | PREVIOUS_MIGRATION_CONTRACT
            | FILE_TABS_MIGRATION_CONTRACT
            | LEGACY_GIT_SYNC_MIGRATION_CONTRACT
    ) {
        MarkerRead::PreviousSupported(marker.migration_contract)
    } else if marker.migration_contract != CURRENT_MIGRATION_CONTRACT {
        MarkerRead::Blocked(DataMigrationBlocker::UnsupportedMigrationContract {
            migration_contract: marker.migration_contract,
        })
    } else {
        MarkerRead::Current
    };
    Ok(MarkerReadDetails {
        state,
        fields,
        protected_unclassifiable: false,
    })
}

fn raw_future_marker(text: &str) -> Option<MarkerReadDetails> {
    let mut fields = MarkerFields::default();
    let mut data_future = None;
    let mut contract_future = None;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            break;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_value)) = raw_assignment(line) else {
            continue;
        };
        let Some(key) = raw_key_name(raw_key) else {
            continue;
        };
        if key != "data_format" && key != "migration_contract" {
            continue;
        }
        let Some(digits) = raw_positive_digits(raw_value) else {
            continue;
        };
        let saturated = raw_saturated_u32(&digits);
        if key == "data_format" {
            fields.data_format = Some(saturated);
            if data_future.is_none() && raw_digits_exceed(&digits, CURRENT_DATA_FORMAT) {
                data_future = Some(saturated);
            }
        } else {
            fields.migration_contract = Some(saturated);
            if contract_future.is_none() && raw_digits_exceed(&digits, CURRENT_MIGRATION_CONTRACT) {
                contract_future = Some(saturated);
            }
        }
    }
    let state = if let Some(data_format) = data_future {
        MarkerRead::Blocked(DataMigrationBlocker::FutureDataFormat { data_format })
    } else {
        let migration_contract = contract_future?;
        MarkerRead::Blocked(DataMigrationBlocker::FutureMigrationContract { migration_contract })
    };
    Some(MarkerReadDetails {
        state,
        fields,
        protected_unclassifiable: false,
    })
}

fn raw_assignment(line: &str) -> Option<(&str, &str)> {
    let mut quote = None;
    let mut escaped = false;
    for (index, byte) in line.bytes().enumerate() {
        match quote {
            Some(34) => {
                if escaped {
                    escaped = false;
                } else if byte == 92 {
                    escaped = true;
                } else if byte == 34 {
                    quote = None;
                }
            }
            Some(39) => {
                if byte == 39 {
                    quote = None;
                }
            }
            _ => match byte {
                34 | 39 => quote = Some(byte),
                b'=' => return Some((&line[..index], &line[index + 1..])),
                b'#' => return None,
                _ => {}
            },
        }
    }
    None
}

fn raw_key_name(raw: &str) -> Option<String> {
    let key = raw.trim();
    if key.len() >= 2 {
        let bytes = key.as_bytes();
        let first = bytes[0];
        let last = bytes[key.len() - 1];
        if first == 34 && last == 34 {
            let value = toml::from_str::<toml::Value>(&format!("{key} = 0")).ok()?;
            let table = value.as_table()?;
            if table.len() != 1
                || table.values().next().and_then(toml::Value::as_integer) != Some(0)
            {
                return None;
            }
            return table.keys().next().cloned();
        }
        if first == 39 && last == 39 {
            return Some(key[1..key.len() - 1].to_owned());
        }
    }
    if key.is_empty() {
        None
    } else {
        Some(key.to_owned())
    }
}

fn raw_positive_digits(value: &str) -> Option<String> {
    let value = value.trim_start();
    let value = value.strip_prefix('+').unwrap_or(value);
    let bytes = value.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_digit) {
        return None;
    }
    let mut digits = String::new();
    for (index, byte) in bytes.iter().copied().enumerate() {
        if byte.is_ascii_digit() {
            digits.push(char::from(byte));
        } else if byte == b'_' {
            continue;
        } else if index > 0
            && (byte.is_ascii_whitespace() || matches!(byte, b'#' | b',' | b']' | b'}'))
        {
            break;
        } else {
            return None;
        }
    }
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

fn raw_significant_digits(digits: &str) -> &str {
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        "0"
    } else {
        significant
    }
}

fn raw_digits_exceed(digits: &str, upper: u32) -> bool {
    let significant = raw_significant_digits(digits);
    let upper = upper.to_string();
    significant.len() > upper.len()
        || significant.len() == upper.len() && significant > upper.as_str()
}

fn raw_saturated_u32(digits: &str) -> u32 {
    if raw_digits_exceed(digits, u32::MAX) {
        u32::MAX
    } else {
        raw_significant_digits(digits).parse().unwrap_or(u32::MAX)
    }
}

fn probe_marker_fields(bytes: &[u8]) -> MarkerFields {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return MarkerFields::default();
    };
    let Ok(value) = toml::from_str::<toml::Value>(text) else {
        return MarkerFields::default();
    };
    let Some(table) = value.as_table() else {
        return MarkerFields::default();
    };
    MarkerFields {
        data_format: probe_i64(table.get("data_format")).map(saturate_u32),
        migration_contract: probe_i64(table.get("migration_contract")).map(saturate_u32),
    }
}

fn probe_i64(value: Option<&toml::Value>) -> Option<i64> {
    value
        .and_then(toml::Value::as_integer)
        .filter(|number| *number >= 0)
}

fn saturate_u32(value: i64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn corrupt_marker() -> MarkerReadDetails {
    MarkerReadDetails {
        state: MarkerRead::Blocked(DataMigrationBlocker::MarkerCorrupt),
        fields: MarkerFields::default(),
        protected_unclassifiable: false,
    }
}

pub(super) fn current_marker_bytes() -> Vec<u8> {
    format!(
        "data_format = {CURRENT_DATA_FORMAT}\nmigration_contract = {CURRENT_MIGRATION_CONTRACT}\n"
    )
    .into_bytes()
}

pub(super) fn previous_marker_bytes() -> Vec<u8> {
    format!(
        "data_format = {CURRENT_DATA_FORMAT}\nmigration_contract = {PREVIOUS_MIGRATION_CONTRACT}\n"
    )
    .into_bytes()
}

pub(super) fn earliest_marker_bytes() -> Vec<u8> {
    format!(
        "data_format = {CURRENT_DATA_FORMAT}\nmigration_contract = {EARLIEST_MIGRATION_CONTRACT}\n"
    )
    .into_bytes()
}

pub(super) fn file_tabs_marker_bytes() -> Vec<u8> {
    format!(
        "data_format = {CURRENT_DATA_FORMAT}\nmigration_contract = {FILE_TABS_MIGRATION_CONTRACT}\n"
    )
    .into_bytes()
}

pub(super) fn legacy_git_sync_marker_bytes() -> Vec<u8> {
    format!(
        "data_format = {CURRENT_DATA_FORMAT}\nmigration_contract = {LEGACY_GIT_SYNC_MIGRATION_CONTRACT}\n"
    )
    .into_bytes()
}

#[cfg(test)]
#[path = "../../tests/support/data_migration_marker_unit.rs"]
mod tests;
