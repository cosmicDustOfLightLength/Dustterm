//! Types for asking for command suggestions and showing them.

use serde::{Deserialize, Serialize};

use super::history::CommandHistoryTarget;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SuggestionProviderKind {
    History,
    LocalPath,
    LocalCommand,
    RemotePath,
    RemoteCommand,
    Git,
    Spec,
    Snippet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestionSourceState {
    Pending,
    Ready,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SuggestionSourceStatus {
    pub provider: SuggestionProviderKind,
    pub state: SuggestionSourceState,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CommandSuggestionResult {
    pub candidates: Vec<CommandSuggestionCandidate>,
    pub sources: Vec<SuggestionSourceStatus>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandSuggestionActivation {
    #[default]
    Insert,
    OpenSnippetPanel,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandSuggestionSensitivity {
    #[default]
    Normal,
    Sensitive,
    Dangerous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SuggestionPresentation {
    Inline,
    Menu,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandSuggestionReplacementRange {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandSuggestionCandidate {
    pub id: String,
    pub provider: SuggestionProviderKind,
    pub activation: CommandSuggestionActivation,
    pub display_text: String,
    pub replacement_text: String,
    pub replacement_range: CommandSuggestionReplacementRange,
    pub suffix: String,
    pub score: f64,
    pub sensitivity: CommandSuggestionSensitivity,
    pub description: Option<String>,
    pub source_explanation: Option<String>,
    pub merged_source_explanations: Vec<String>,
    pub source_id: Option<String>,
    pub allowed_presentations: Vec<SuggestionPresentation>,
    pub accept_boundaries: Vec<usize>,
    pub context_key: Option<String>,
}

impl CommandSuggestionCandidate {
    pub fn allowed_for(sensitivity: CommandSuggestionSensitivity) -> Vec<SuggestionPresentation> {
        match sensitivity {
            CommandSuggestionSensitivity::Normal => {
                vec![SuggestionPresentation::Inline, SuggestionPresentation::Menu]
            }
            CommandSuggestionSensitivity::Sensitive => Vec::new(),
            CommandSuggestionSensitivity::Dangerous => vec![SuggestionPresentation::Menu],
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SuggestionQueryMode {
    #[default]
    Inline,
    Menu,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandSuggestionRequest {
    pub input: String,
    pub cursor: usize,
    pub target: CommandHistoryTarget,
    pub session_id: Option<String>,
    pub pane_id: Option<String>,
    pub profile_id: Option<String>,
    pub remote_host_id: Option<String>,
    pub cwd: Option<String>,
    pub shell: Option<String>,
    pub providers: Option<Vec<SuggestionProviderKind>>,
    pub limit: Option<usize>,
    pub mode: SuggestionQueryMode,
    pub generation: Option<u64>,
    pub context_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CommandSuggestionFeedbackAction {
    Accepted,
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandSuggestionFeedbackRequest {
    pub action: CommandSuggestionFeedbackAction,
    pub provider: SuggestionProviderKind,
    pub replacement_text: String,
    pub input: String,
    pub target: CommandHistoryTarget,
    pub source_id: Option<String>,
    pub session_id: Option<String>,
    pub pane_id: Option<String>,
    pub profile_id: Option<String>,
    pub remote_host_id: Option<String>,
    pub cwd: Option<String>,
    pub shell: Option<String>,
}
