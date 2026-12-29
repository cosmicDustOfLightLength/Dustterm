//! Paths, revisions and startup recovery state of configuration files.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum ConfigDocumentPath {
    Settings,
    Profile(String),
    HostGroups,
    Host(String),
    Snippet(String),
    Workflow(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigPathError {
    EmptyId,
    InvalidId,
    ReservedHostId,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ConfigRevision(String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigDocument {
    pub path: ConfigDocumentPath,
    pub revision: ConfigRevision,
    pub source: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConfigurationMode {
    ReadWrite,
    ReadOnlyRecovery,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ConfigurationIssueKind {
    MalformedToml,
    UnsupportedSchema,
    Unreadable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigurationIssue {
    pub relative_path: String,
    pub kind: ConfigurationIssueKind,
    pub line: Option<usize>,
    pub column: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigurationRecoveryState {
    pub mode: ConfigurationMode,
    pub issues: Vec<ConfigurationIssue>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalProfile {
    /// Icon chosen for a local host; other profiles have none.
    pub icon: Option<String>,
    pub id: String,
    pub name: String,
    pub shell: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub is_default: bool,
    pub sidebar_group_id: Option<String>,
    pub sort_order: i64,
    pub created_at: String,
    pub updated_at: String,
}

impl ConfigDocumentPath {
    pub fn relative_path(&self) -> Result<PathBuf, ConfigPathError> {
        match self {
            Self::Settings => Ok(PathBuf::from("settings.toml")),
            Self::Profile(id) => {
                Ok(PathBuf::from("profiles").join(format!("{}.toml", file_id(id, false)?)))
            }
            Self::HostGroups => Ok(PathBuf::from("hosts").join("groups.toml")),
            Self::Host(id) => {
                Ok(PathBuf::from("hosts").join(format!("{}.toml", file_id(id, true)?)))
            }
            Self::Snippet(id) => {
                Ok(PathBuf::from("snippets").join(format!("{}.toml", file_id(id, false)?)))
            }
            Self::Workflow(id) => {
                Ok(PathBuf::from("workflows").join(format!("{}.toml", file_id(id, false)?)))
            }
        }
    }
}

fn file_id(value: &str, host_id: bool) -> Result<&str, ConfigPathError> {
    if value.is_empty() {
        return Err(ConfigPathError::EmptyId);
    }
    if value == "."
        || value == ".."
        || !value.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
    {
        return Err(ConfigPathError::InvalidId);
    }
    if host_id && value.eq_ignore_ascii_case("groups") {
        return Err(ConfigPathError::ReservedHostId);
    }
    Ok(value)
}

impl ConfigRevision {
    pub fn from_sha256(hex_digest: String) -> Self {
        Self(hex_digest)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
