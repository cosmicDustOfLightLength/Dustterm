//! Data model of the built-in command suggestions.

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub(super) struct CommandSpec {
    pub schema_version: u32,
    pub command: String,
    pub aliases: Vec<String>,
    pub platforms: Vec<Platform>,
    pub shells: Vec<Shell>,
    pub description: String,
    pub source: SourceSpec,
    pub tested_version: String,
    pub owner: String,
    pub updated_at: String,
    pub safety: SafetySpec,
    pub subcommands: Vec<SubcommandSpec>,
    pub options: Vec<OptionSpec>,
    pub arguments: Vec<ArgumentSpec>,
}

impl Default for CommandSpec {
    fn default() -> Self {
        Self {
            schema_version: 0,
            command: String::new(),
            aliases: Vec::new(),
            platforms: Vec::new(),
            shells: Vec::new(),
            description: String::new(),
            source: SourceSpec::default(),
            tested_version: String::new(),
            owner: String::new(),
            updated_at: String::new(),
            safety: SafetySpec::default(),
            subcommands: Vec::new(),
            options: Vec::new(),
            arguments: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct SourceSpec {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Platform {
    Windows,
    Macos,
    Linux,
}

impl Platform {
    pub(super) fn is_current(self) -> bool {
        matches!(
            (self, std::env::consts::OS),
            (Self::Windows, "windows") | (Self::Macos, "macos") | (Self::Linux, "linux")
        )
    }
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Shell {
    Bash,
    Zsh,
    Fish,
    #[serde(rename = "power_shell")]
    Pwsh,
    Cmd,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Sensitivity {
    #[default]
    Normal,
    Dangerous,
    Sensitive,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub(super) struct SafetySpec {
    pub sensitivity: Sensitivity,
    pub allow_inline: bool,
    pub warning: Option<String>,
}

impl Default for SafetySpec {
    fn default() -> Self {
        Self {
            sensitivity: Sensitivity::Normal,
            allow_inline: true,
            warning: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub(super) struct SubcommandSpec {
    pub name: String,
    pub aliases: Vec<String>,
    pub path: Vec<String>,
    pub description: String,
    pub safety: SafetySpec,
}

impl Default for SubcommandSpec {
    fn default() -> Self {
        Self {
            name: String::new(),
            aliases: Vec::new(),
            path: Vec::new(),
            description: String::new(),
            safety: SafetySpec::default(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub(super) struct OptionSpec {
    pub name: String,
    pub aliases: Vec<String>,
    pub path: Vec<String>,
    pub description: String,
    pub argument: Option<OptionArgumentSpec>,
    pub relationships: RelationshipSpec,
    pub safety: SafetySpec,
}

impl Default for OptionSpec {
    fn default() -> Self {
        Self {
            name: String::new(),
            aliases: Vec::new(),
            path: Vec::new(),
            description: String::new(),
            argument: None,
            relationships: RelationshipSpec::default(),
            safety: SafetySpec::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct OptionArgumentSpec {
    pub placeholder: String,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ArgumentKind {
    #[default]
    String,
    Path,
    Directory,
    File,
    Integer,
    Enum,
    Host,
    Url,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub(super) struct ArgumentSpec {
    pub name: String,
    pub path: Vec<String>,
    pub description: String,
    pub kind: ArgumentKind,
    pub required: bool,
    pub values: Vec<String>,
    pub relationships: RelationshipSpec,
    pub safety: SafetySpec,
}

impl Default for ArgumentSpec {
    fn default() -> Self {
        Self {
            name: String::new(),
            path: Vec::new(),
            description: String::new(),
            kind: ArgumentKind::String,
            required: false,
            values: Vec::new(),
            relationships: RelationshipSpec::default(),
            safety: SafetySpec::default(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub(super) struct RelationshipSpec {
    pub conflicts_with: Vec<String>,
    pub requires: Vec<String>,
}
