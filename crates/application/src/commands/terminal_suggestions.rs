//! Inline and menu suggestions for a trusted terminal input context.

use std::time::Duration;

use dustterm_domain::{
    commands::{
        CommandSuggestionActivation, CommandSuggestionCandidate, CommandSuggestionRequest,
        NormalizedCommandHistory, SuggestionProviderKind, SuggestionQueryMode,
        SuggestionSourceState, SuggestionSourceStatus,
    },
    preferences::ConfigurationMode,
    sessions::{SessionLifecycle, SessionOwner, SessionTarget},
};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    AppError, AppResult,
    preferences::{
        TerminalCommandSuggestionPresentation, TerminalCommandSuggestionRemoteRefresh,
        TerminalInlineSuggestionSettings,
    },
    sessions::{
        SHELL_EDITING_MAX_INPUT_CHARACTERS, SHELL_EDITING_MAX_SUFFIX_BYTES, ShellEditingShell,
        ShellEditingSnapshot, TerminalCommandAvailability, TerminalCommandContextVersion,
        UiSessionBinding,
    },
};

use super::{CommandsService, execution};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TerminalSuggestionQuery {
    pub binding: UiSessionBinding,
    pub expected_context: TerminalCommandContextVersion,
    pub request_generation: u64,
    pub input: String,
    pub cursor: usize,
    pub mode: SuggestionQueryMode,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TerminalSuggestionBatch {
    pub binding: UiSessionBinding,
    pub expected_context: TerminalCommandContextVersion,
    pub request_generation: u64,
    pub candidates: Vec<CommandSuggestionCandidate>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TerminalSuggestionProgress {
    pub batch: TerminalSuggestionBatch,
    pub snapshot_revision: u64,
    pub sources: Vec<SuggestionSourceStatus>,
}

#[derive(Clone)]
pub struct TerminalSuggestionProgressPublisher(mpsc::Sender<TerminalSuggestionProgress>);

pub struct TerminalSuggestionProgressSubscription(mpsc::Receiver<TerminalSuggestionProgress>);

impl TerminalSuggestionProgressPublisher {
    pub fn channel() -> (Self, TerminalSuggestionProgressSubscription) {
        let (sender, receiver) = mpsc::channel(8);
        (
            Self(sender),
            TerminalSuggestionProgressSubscription(receiver),
        )
    }

    fn try_publish(&self, progress: TerminalSuggestionProgress) {
        let _ = self.0.try_send(progress);
    }
}

impl TerminalSuggestionProgressSubscription {
    pub async fn recv(&mut self) -> Option<TerminalSuggestionProgress> {
        self.0.recv().await
    }
}

impl CommandsService {
    pub async fn terminal_suggestions(
        &self,
        query: TerminalSuggestionQuery,
        request_cancellation: CancellationToken,
        task_cancellation: CancellationToken,
    ) -> AppResult<TerminalSuggestionBatch> {
        let result = self
            .terminal_suggestions_internal(
                query,
                None,
                request_cancellation,
                task_cancellation,
                None,
            )
            .await?;
        if !result.sources.is_empty()
            && result
                .sources
                .iter()
                .all(|source| source.state == SuggestionSourceState::Failed)
        {
            return Err(AppError::infrastructure("All terminal suggestion sources are unavailable"));
        }
        Ok(result.batch)
    }

    pub async fn terminal_suggestions_from_snapshot(
        &self,
        snapshot: ShellEditingSnapshot,
        request_generation: u64,
        mode: SuggestionQueryMode,
        request_cancellation: CancellationToken,
        task_cancellation: CancellationToken,
        updates: Option<TerminalSuggestionProgressPublisher>,
    ) -> AppResult<TerminalSuggestionProgress> {
        let query = TerminalSuggestionQuery {
            binding: snapshot.binding.clone(),
            expected_context: snapshot.context,
            request_generation,
            input: snapshot.input.clone(),
            cursor: snapshot.cursor,
            mode,
        };
        self.terminal_suggestions_internal(
            query,
            Some(snapshot),
            request_cancellation,
            task_cancellation,
            updates,
        )
        .await
    }

    async fn terminal_suggestions_internal(
        &self,
        query: TerminalSuggestionQuery,
        snapshot: Option<ShellEditingSnapshot>,
        request_cancellation: CancellationToken,
        task_cancellation: CancellationToken,
        updates: Option<TerminalSuggestionProgressPublisher>,
    ) -> AppResult<TerminalSuggestionProgress> {
        let provider_cancellation = CancellationToken::new();
        let query_future = self.query_terminal_suggestions(
            query,
            snapshot,
            provider_cancellation.clone(),
            updates,
        );
        tokio::pin!(query_future);
        tokio::select! {
            biased;
            _ = request_cancellation.cancelled() => {
                provider_cancellation.cancel();
                let _ = tokio::time::timeout(Duration::from_millis(4_750), &mut query_future).await;
                Err(AppError::cancelled("The terminal suggestion query expired"))
            }
            _ = task_cancellation.cancelled() => {
                provider_cancellation.cancel();
                let _ = tokio::time::timeout(Duration::from_millis(4_750), &mut query_future).await;
                Err(AppError::cancelled("The terminal suggestion task stopped"))
            }
            result = &mut query_future => result,
        }
    }

    async fn query_terminal_suggestions(
        &self,
        query: TerminalSuggestionQuery,
        snapshot: Option<ShellEditingSnapshot>,
        cancellation: CancellationToken,
        updates: Option<TerminalSuggestionProgressPublisher>,
    ) -> AppResult<TerminalSuggestionProgress> {
        validate_query(&query)?;
        let revision = snapshot.as_ref().map_or(0, |snapshot| snapshot.revision);
        let empty = || TerminalSuggestionProgress {
            batch: TerminalSuggestionBatch {
                binding: query.binding.clone(),
                expected_context: query.expected_context,
                request_generation: query.request_generation,
                candidates: Vec::new(),
            },
            snapshot_revision: revision,
            sources: Vec::new(),
        };
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The terminal suggestion query was cancelled"));
        }
        if !query.input.is_empty() && is_sensitive_input(&query.input) {
            return Ok(empty());
        }
        if snapshot
            .as_ref()
            .is_some_and(|snapshot| !snapshot.cursor_at_end())
        {
            return Ok(empty());
        }

        let preferences = self
            .preferences
            .as_ref()
            .ok_or_else(|| AppError::capability_not_supported("Terminal suggestions have no settings reader port"))?;
        let settings = match self.suggestion_settings_preview.current() {
            Some(settings) => settings,
            None => {
                preferences
                    .load_settings()
                    .await?
                    .settings
                    .terminal
                    .inline_suggestion
            }
        };
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The terminal suggestion query was cancelled"));
        }
        if !settings.enabled || !presentation_enabled(settings.presentation, query.mode) {
            return Ok(empty());
        }
        if !matches!(&query.binding.owner, SessionOwner::Ui { .. }) {
            return Ok(empty());
        }

        let session = match self.session_info(query.binding.session_id.clone()).await {
            Ok(session) => session,
            Err(error) if error.public_code() == crate::PublicErrorCode::NotFound => {
                return Ok(empty());
            }
            Err(error) => return Err(error),
        };
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The terminal suggestion query was cancelled"));
        }
        if session.lifecycle != SessionLifecycle::Running || session.owner != query.binding.owner {
            return Ok(empty());
        }
        let runtime = self
            .sessions
            .terminal_command_context(query.binding.session_id.clone())
            .await?;
        if !context_matches(&query, &runtime) {
            return Ok(empty());
        }

        let runtime_available = preferences.recovery_state().mode == ConfigurationMode::ReadWrite;
        let providers = selected_providers(
            &settings,
            query.mode,
            &query.input,
            matches!(&session.target, SessionTarget::Local(_)),
            matches!(&session.target, SessionTarget::Ssh(_)),
            runtime_available,
        );
        if providers.is_empty() {
            return Ok(empty());
        }
        let context_key = format!(
            "{}:{}:{}:{}:{}",
            query.binding.session_id.as_str(),
            query.expected_context.session_generation,
            query.expected_context.prompt_epoch,
            query.expected_context.input_generation,
            query.request_generation
        );
        let request = CommandSuggestionRequest {
            input: query.input.clone(),
            cursor: query.cursor,
            target: execution::history_target(&session.target),
            session_id: Some(query.binding.session_id.as_str().to_owned()),
            pane_id: execution::owner_pane(&session.owner).map(|id| id.as_str().to_owned()),
            profile_id: None,
            remote_host_id: execution::target_host(&session.target)
                .map(|id| id.as_str().to_owned()),
            cwd: snapshot.as_ref().and_then(|snapshot| snapshot.cwd.clone()),
            shell: snapshot
                .as_ref()
                .map(|snapshot| snapshot_shell_name(snapshot.shell).to_owned()),
            providers: Some(providers),
            limit: Some(100),
            mode: query.mode,
            generation: Some(query.request_generation),
            context_key: Some(context_key),
        };
        let (progress_sender, mut progress_receiver) = mpsc::channel(8);
        let provider = self.suggestions.suggest_with_progress(
            request,
            cancellation.clone(),
            updates.as_ref().map(|_| progress_sender),
        );
        tokio::pin!(provider);
        let result = loop {
            tokio::select! {
                result = &mut provider => break result?,
                Some(partial) = progress_receiver.recv(), if updates.is_some() => {
                    let latest = self.sessions.terminal_command_context(query.binding.session_id.clone()).await;
                    if !latest.as_ref().is_ok_and(|latest| context_matches(&query, latest)) {
                        cancellation.cancel();
                        let _ = tokio::time::timeout(Duration::from_millis(4_600), &mut provider).await;
                        return match latest {
                            Ok(_) => Ok(empty()),
                            Err(error) => Err(error),
                        };
                    }
                    if let Some(sender) = &updates {
                        let mut progress = empty();
                        progress.batch.candidates = terminal_candidates(&query, partial.candidates);
                        progress.sources = partial.sources;
                        sender.try_publish(progress);
                    }
                }
            }
        };
        if cancellation.is_cancelled() {
            return Err(AppError::cancelled("The terminal suggestion query was cancelled"));
        }
        let latest = self
            .sessions
            .terminal_command_context(query.binding.session_id.clone())
            .await?;
        if !context_matches(&query, &latest) {
            return Ok(empty());
        }
        let mut progress = empty();
        progress.batch.candidates = terminal_candidates(&query, result.candidates);
        progress.sources = result.sources;
        Ok(progress)
    }
}

fn terminal_candidates(
    query: &TerminalSuggestionQuery,
    candidates: Vec<CommandSuggestionCandidate>,
) -> Vec<CommandSuggestionCandidate> {
    let mut retained = Vec::<CommandSuggestionCandidate>::new();
    for mut candidate in candidates {
        if candidate.activation == CommandSuggestionActivation::Insert {
            if query.cursor != query.input.chars().count()
                || candidate.replacement_range.end != query.cursor
                || candidate.replacement_range.start > query.cursor
            {
                continue;
            }
            let typed = query
                .input
                .chars()
                .skip(candidate.replacement_range.start)
                .collect::<String>();
            let Some(suffix) = candidate.replacement_text.strip_prefix(&typed) else {
                continue;
            };
            if suffix.is_empty()
                || suffix.len() > SHELL_EDITING_MAX_SUFFIX_BYTES
                || query.cursor + suffix.chars().count() > SHELL_EDITING_MAX_INPUT_CHARACTERS
                || suffix.chars().any(char::is_control)
            {
                continue;
            }
            candidate.suffix = suffix.to_owned();
        } else if query.mode != SuggestionQueryMode::Menu || !query.input.starts_with("::") {
            continue;
        }

        let existing = retained.iter_mut().find(|existing| {
            existing.activation == candidate.activation
                && if candidate.activation == CommandSuggestionActivation::Insert {
                    existing.suffix == candidate.suffix
                } else {
                    existing.replacement_range == candidate.replacement_range
                        && existing.replacement_text == candidate.replacement_text
                }
        });
        if let Some(existing) = existing {
            for explanation in candidate
                .source_explanation
                .into_iter()
                .chain(candidate.merged_source_explanations)
            {
                if !existing.merged_source_explanations.contains(&explanation) {
                    existing.merged_source_explanations.push(explanation);
                }
            }
        } else {
            retained.push(candidate);
        }
    }
    retained.truncate(20);
    retained
}

fn validate_query(query: &TerminalSuggestionQuery) -> AppResult<()> {
    let char_count = query.input.chars().count();
    if char_count > SHELL_EDITING_MAX_INPUT_CHARACTERS
        || query.input.len() > 32_000
        || query.cursor > char_count
        || query.input.chars().any(char::is_control)
    {
        return Err(AppError::invalid("The terminal suggestion context is invalid or too long"));
    }
    Ok(())
}

fn context_matches(
    query: &TerminalSuggestionQuery,
    runtime: &crate::sessions::TerminalCommandContext,
) -> bool {
    runtime.availability == TerminalCommandAvailability::Available
        && runtime.session_id == query.binding.session_id
        && runtime.owner == query.binding.owner
        && runtime.session_generation == query.binding.session_generation
        && runtime.version() == query.expected_context
        && runtime.prompt_ready
        && !runtime.alternate_screen
}

fn is_sensitive_input(input: &str) -> bool {
    match NormalizedCommandHistory::new(input) {
        Ok(normalized) => normalized.sensitive_skip_reason().is_some(),
        Err(_) => true,
    }
}

fn presentation_enabled(
    configured: TerminalCommandSuggestionPresentation,
    requested: SuggestionQueryMode,
) -> bool {
    matches!(
        (configured, requested),
        (
            TerminalCommandSuggestionPresentation::Inline
                | TerminalCommandSuggestionPresentation::InlineAndMenu,
            SuggestionQueryMode::Inline
        ) | (
            TerminalCommandSuggestionPresentation::InlineAndMenu,
            SuggestionQueryMode::Menu
        )
    )
}

fn selected_providers(
    settings: &TerminalInlineSuggestionSettings,
    mode: SuggestionQueryMode,
    input: &str,
    is_local: bool,
    is_ssh: bool,
    runtime_available: bool,
) -> Vec<SuggestionProviderKind> {
    let mut providers = Vec::with_capacity(8);
    if settings.providers.history {
        providers.push(SuggestionProviderKind::History);
    }
    if settings.providers.spec {
        providers.push(SuggestionProviderKind::Spec);
    }
    if mode == SuggestionQueryMode::Menu && input.starts_with("::") {
        providers.push(SuggestionProviderKind::Snippet);
    }
    if is_local {
        providers.push(SuggestionProviderKind::LocalPath);
        providers.push(SuggestionProviderKind::LocalCommand);
        if settings.providers.git {
            providers.push(SuggestionProviderKind::Git);
        }
    }
    let remote_enabled = runtime_available
        && settings.remote_probe_enabled
        && settings.remote_refresh == TerminalCommandSuggestionRemoteRefresh::Safe;
    if remote_enabled && is_ssh {
        if settings.providers.remote_path {
            providers.push(SuggestionProviderKind::RemotePath);
        }
        if settings.providers.remote_command {
            providers.push(SuggestionProviderKind::RemoteCommand);
        }
        if settings.providers.git {
            providers.push(SuggestionProviderKind::Git);
        }
    }
    providers
}

fn snapshot_shell_name(shell: ShellEditingShell) -> &'static str {
    match shell {
        ShellEditingShell::Bash => "bash",
        ShellEditingShell::Zsh => "zsh",
        ShellEditingShell::Fish => "fish",
        ShellEditingShell::PowerShell => "powershell",
    }
}

#[cfg(test)]
#[path = "../../tests/unit/terminal_suggestion_policy.rs"]
mod tests;
