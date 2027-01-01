//! Feedback on suggestions and cleaning of old entries, in the same database and backup.

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    commands::{CommandSuggestionFeedbackRepository, CommandSuggestionRetentionResult},
};
use dustterm_domain::commands::suggestion::CommandSuggestionFeedbackRequest;
use dustterm_domain::commands::{
    CommandHistoryTarget, CommandSuggestionFeedbackAction, NormalizedCommandHistory,
    SuggestionProviderKind, validate_history_context,
};
use rusqlite::{TransactionBehavior, params};
use uuid::Uuid;

use super::SqliteCommandHistoryRepository;

const MAX_RETENTION_DAYS: u32 = 3_650;
const MILLIS_PER_DAY: i64 = 86_400_000;

#[async_trait]
impl CommandSuggestionFeedbackRepository for SqliteCommandHistoryRepository {
    async fn record_feedback(&self, request: CommandSuggestionFeedbackRequest) -> AppResult<()> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || repository.record_feedback_sync(request))
            .await
            .map_err(|source| {
                AppError::infrastructure_with_source("The command suggestion feedback task did not finish", source)
            })?
    }

    async fn prune_expired(
        &self,
        feedback_retention_days: u32,
        audit_retention_days: u32,
    ) -> AppResult<CommandSuggestionRetentionResult> {
        let repository = self.clone();
        tokio::task::spawn_blocking(move || {
            repository.prune_expired_sync(feedback_retention_days, audit_retention_days)
        })
        .await
        .map_err(|source| {
            AppError::infrastructure_with_source("The command suggestion retention task did not finish", source)
        })?
    }
}

impl SqliteCommandHistoryRepository {
    fn record_feedback_sync(&self, request: CommandSuggestionFeedbackRequest) -> AppResult<()> {
        let feedback = normalize_feedback(request)?;
        let now = unix_timestamp_millis()?;
        let audit_id = Uuid::new_v4().to_string();

        let inner = self.require_inner()?;
        inner.follow_vault();
        let _storage_guard = inner
            .storage
            .lock()
            .map_err(|_| AppError::infrastructure("The command database store lock is unavailable"))?;
        let mut connection = inner
            .connection
            .lock()
            .map_err(|_| AppError::infrastructure("The command database connection is in a bad state"))?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("Starting the command suggestion feedback transaction failed", source))?;

        transaction
            .execute(
                "INSERT INTO command_suggestion_feedback (
                    id, action, provider, target, replacement_text, input, source_id,
                    session_id, pane_id, profile_id, remote_host_id, cwd, shell,
                    created_at_unix_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    Uuid::new_v4().to_string(),
                    action_as_str(feedback.action),
                    provider_as_str(feedback.provider),
                    target_as_str(feedback.target),
                    inner.cipher.sealed(&feedback.replacement_text),
                    inner.cipher.sealed(&feedback.input),
                    feedback.source_id,
                    feedback.session_id,
                    feedback.pane_id,
                    feedback.profile_id,
                    feedback.remote_host_id,
                    inner.cipher.sealed_option(feedback.cwd.as_deref()),
                    feedback.shell,
                    now,
                ],
            )
            .map_err(|source| sqlite_error("Saving the command suggestion feedback failed", source))?;

        transaction
            .execute(
                "INSERT INTO command_suggestion_audit_events (
                    id, event_kind, provider, target, decision, reason, remote_host_id,
                    cwd, pane_id, session_id, metadata_json, created_at_unix_ms
                 ) VALUES (?1, 'feedback', ?2, ?3, 'recorded', 'feedback-recorded',
                           ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    audit_id,
                    provider_as_str(feedback.provider),
                    target_as_str(feedback.target),
                    feedback.remote_host_id,
                    inner.cipher.sealed_option(feedback.cwd.as_deref()),
                    feedback.pane_id,
                    feedback.session_id,
                    action_metadata(feedback.action),
                    now,
                ],
            )
            .map_err(|source| sqlite_error("Recording the command suggestion audit event failed", source))?;

        transaction
            .commit()
            .map_err(|source| sqlite_error("Committing the command suggestion feedback transaction failed", source))
    }

    fn prune_expired_sync(
        &self,
        feedback_retention_days: u32,
        audit_retention_days: u32,
    ) -> AppResult<CommandSuggestionRetentionResult> {
        let now = unix_timestamp_millis()?;
        let feedback_cutoff = retention_cutoff(now, feedback_retention_days);
        let audit_cutoff = retention_cutoff(now, audit_retention_days);

        let inner = self.require_inner()?;
        let _storage_guard = inner
            .storage
            .lock()
            .map_err(|_| AppError::infrastructure("The command database store lock is unavailable"))?;
        let mut connection = inner
            .connection
            .lock()
            .map_err(|_| AppError::infrastructure("The command database connection is in a bad state"))?;
        let transaction = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|source| sqlite_error("Starting the command suggestion cleanup transaction failed", source))?;

        let feedback_deleted = transaction
            .execute(
                "DELETE FROM command_suggestion_feedback WHERE created_at_unix_ms < ?1",
                [feedback_cutoff],
            )
            .map_err(|source| sqlite_error("Cleaning up expired command suggestion feedback failed", source))?;
        let audit_deleted = transaction
            .execute(
                "DELETE FROM command_suggestion_audit_events WHERE created_at_unix_ms < ?1",
                [audit_cutoff],
            )
            .map_err(|source| sqlite_error("Cleaning up expired command suggestion audits failed", source))?;

        let result = CommandSuggestionRetentionResult {
            feedback_deleted: u64::try_from(feedback_deleted)
                .map_err(|_| AppError::infrastructure("The feedback cleanup count is out of range"))?,
            audit_deleted: u64::try_from(audit_deleted)
                .map_err(|_| AppError::infrastructure("The audit cleanup count is out of range"))?,
        };

        transaction
            .commit()
            .map_err(|source| sqlite_error("Committing the command suggestion cleanup transaction failed", source))?;
        Ok(result)
    }
}

fn normalize_feedback(request: CommandSuggestionFeedbackRequest) -> AppResult<NormalizedFeedback> {
    let (replacement_text, input, source_id) = if request.provider
        == SuggestionProviderKind::Snippet
    {
        let source_id = request
            .source_id
            .as_deref()
            .filter(|source_id| safe_snippet_id(source_id))
            .map(str::to_owned);
        let snippet_id = source_id.as_deref().unwrap_or("unknown");
        (
            format!("@snippet:{snippet_id}"),
            "@snippet".to_owned(),
            source_id,
        )
    } else {
        let replacement = NormalizedCommandHistory::new(&request.replacement_text)
            .map_err(|_| AppError::invalid("The command suggestion feedback candidate is invalid"))?;
        let input = NormalizedCommandHistory::new(&request.input)
            .map_err(|_| AppError::invalid("The command suggestion feedback input is invalid"))?;
        if replacement.sensitive_skip_reason().is_some() || input.sensitive_skip_reason().is_some()
        {
            return Err(AppError::invalid("The command suggestion feedback seems to contain sensitive content"));
        }
        (
            replacement.command,
            input.command,
            request.source_id.clone(),
        )
    };

    validate_history_context(
        request.cwd.as_deref(),
        request.shell.as_deref(),
        &[
            source_id.as_deref(),
            request.session_id.as_deref(),
            request.pane_id.as_deref(),
            request.profile_id.as_deref(),
            request.remote_host_id.as_deref(),
        ],
    )
    .map_err(|_| AppError::invalid("The command suggestion feedback context is too long"))?;

    Ok(NormalizedFeedback {
        action: request.action,
        provider: request.provider,
        target: request.target,
        replacement_text,
        input,
        source_id,
        session_id: request.session_id,
        pane_id: request.pane_id,
        profile_id: request.profile_id,
        remote_host_id: request.remote_host_id,
        cwd: request.cwd,
        shell: request.shell,
    })
}

struct NormalizedFeedback {
    action: CommandSuggestionFeedbackAction,
    provider: SuggestionProviderKind,
    target: CommandHistoryTarget,
    replacement_text: String,
    input: String,
    source_id: Option<String>,
    session_id: Option<String>,
    pane_id: Option<String>,
    profile_id: Option<String>,
    remote_host_id: Option<String>,
    cwd: Option<String>,
    shell: Option<String>,
}

fn safe_snippet_id(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= 160
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn retention_cutoff(now_unix_ms: i64, retention_days: u32) -> i64 {
    let days = retention_days.clamp(1, MAX_RETENTION_DAYS) as i64;
    now_unix_ms.saturating_sub(days.saturating_mul(MILLIS_PER_DAY))
}

fn unix_timestamp_millis() -> AppResult<i64> {
    let duration = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|source| {
            AppError::infrastructure_with_source("The system time is before the Unix epoch", source)
        })?;
    i64::try_from(duration.as_millis())
        .map_err(|_| AppError::infrastructure("The system time is outside the command database range"))
}

const fn action_as_str(action: CommandSuggestionFeedbackAction) -> &'static str {
    match action {
        CommandSuggestionFeedbackAction::Accepted => "accepted",
        CommandSuggestionFeedbackAction::Dismissed => "dismissed",
    }
}

const fn provider_as_str(provider: SuggestionProviderKind) -> &'static str {
    match provider {
        SuggestionProviderKind::History => "history",
        SuggestionProviderKind::LocalPath | SuggestionProviderKind::RemotePath => "remotePath",
        SuggestionProviderKind::LocalCommand | SuggestionProviderKind::RemoteCommand => {
            "remoteCommand"
        }
        SuggestionProviderKind::Git => "git",
        SuggestionProviderKind::Spec => "spec",
        SuggestionProviderKind::Snippet => "snippet",
    }
}

const fn target_as_str(target: CommandHistoryTarget) -> &'static str {
    match target {
        CommandHistoryTarget::Local => "local",
        CommandHistoryTarget::Ssh => "ssh",
        CommandHistoryTarget::Telnet => "telnet",
        CommandHistoryTarget::Serial => "serial",
        CommandHistoryTarget::Container => "dockerContainer",
    }
}

const fn action_metadata(action: CommandSuggestionFeedbackAction) -> &'static str {
    match action {
        CommandSuggestionFeedbackAction::Accepted => r#"{"action":"accepted"}"#,
        CommandSuggestionFeedbackAction::Dismissed => r#"{"action":"dismissed"}"#,
    }
}

fn sqlite_error(context: &'static str, source: rusqlite::Error) -> AppError {
    AppError::infrastructure_with_source(context, source)
}
