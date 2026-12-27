//! Limits, scoring and escaping shared by the remote suggestions.

use std::hash::{Hash, Hasher};

use dustterm_domain::{
    commands::{
        CommandSuggestionActivation, CommandSuggestionCandidate, CommandSuggestionReplacementRange,
        CommandSuggestionRequest, CommandSuggestionSensitivity, SuggestionProviderKind,
    },
    files::RemotePath,
    identity::HostId,
};

use super::RemoteCommandSuggestionProvider;

pub(super) fn requested(
    request: &CommandSuggestionRequest,
    provider: SuggestionProviderKind,
) -> bool {
    request
        .providers
        .as_ref()
        .is_none_or(|providers| providers.contains(&provider))
}

#[derive(Clone, Copy)]
pub(super) struct CandidateContext<'a> {
    pub(super) request: &'a CommandSuggestionRequest,
    pub(super) provider: SuggestionProviderKind,
    pub(super) token_start: usize,
}

pub(super) fn candidate(
    context: CandidateContext<'_>,
    display_text: String,
    replacement_text: String,
    description: &'static str,
    score: f64,
    source_identity: &str,
) -> CommandSuggestionCandidate {
    let CandidateContext {
        request,
        provider,
        token_start,
    } = context;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    provider.hash(&mut hasher);
    request.remote_host_id.hash(&mut hasher);
    request.session_id.hash(&mut hasher);
    request.cwd.hash(&mut hasher);
    source_identity.hash(&mut hasher);
    replacement_text.hash(&mut hasher);
    let id = format!("remote:{:016x}", hasher.finish());
    CommandSuggestionCandidate {
        id: id.clone(),
        provider,
        activation: CommandSuggestionActivation::Insert,
        display_text,
        replacement_text,
        replacement_range: CommandSuggestionReplacementRange {
            start: token_start,
            end: request.cursor,
        },
        suffix: String::new(),
        score,
        sensitivity: CommandSuggestionSensitivity::Normal,
        description: Some(description.to_owned()),
        source_explanation: Some(match provider {
            SuggestionProviderKind::RemotePath => "Directory entries (one level) from the current SSH host".to_owned(),
            SuggestionProviderKind::RemoteCommand => {
                "PATH and shell commands from the current SSH host".to_owned()
            }
            SuggestionProviderKind::Git => "Read-only Git information from the current SSH host".to_owned(),
            _ => "From a remote suggestion source".to_owned(),
        }),
        merged_source_explanations: Vec::new(),
        source_id: Some(id),
        allowed_presentations: CommandSuggestionCandidate::allowed_for(
            CommandSuggestionSensitivity::Normal,
        ),
        accept_boundaries: Vec::new(),
        context_key: request.context_key.clone(),
    }
}

pub(super) fn command_cache_key_for_git(
    host_id: &HostId,
    request: &CommandSuggestionRequest,
) -> (String, String) {
    RemoteCommandSuggestionProvider::cwd_cache_key(host_id, request)
}

pub(super) fn prefix_score(prefix: &str, candidate: &str, directory: bool) -> f64 {
    let suffix = candidate
        .chars()
        .count()
        .saturating_sub(prefix.chars().count());
    let length_score = 0.9 - (suffix.min(500) as f64 / 10_000.0);
    length_score + if directory { 0.025 } else { 0.0 }
}

pub(super) fn parse_remote_path(value: &str) -> Option<RemotePath> {
    RemotePath::parse(value).ok()
}
