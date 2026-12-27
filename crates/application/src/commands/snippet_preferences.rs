//! Port for favourite snippets and their usage counts.

use async_trait::async_trait;
use dustterm_domain::commands::{
    SnippetPreference, SnippetPreferenceKey, SnippetUsageClearResult, SnippetUsageReceipt,
    SnippetUsageRecordRequest,
};

use super::{AppError, AppResult, CommandsService, validate_catalog_id};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnippetPreferenceAvailability {
    Available,
    Unavailable {
        reason: SnippetPreferenceUnavailableReason,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SnippetPreferenceUnavailableReason {
    NotConfigured,
    MigrationRequired(u32),
    UnsupportedSchemaVersion(u32),
    CorruptDatabase,
    StorageUnavailable,
    BackupFailed,
    StorageLockUnavailable,
}

#[async_trait]
pub trait SnippetPreferenceRepository: Send + Sync + 'static {
    fn availability(&self) -> SnippetPreferenceAvailability;

    async fn list(&self, keys: Vec<SnippetPreferenceKey>) -> AppResult<Vec<SnippetPreference>>;

    async fn set_favorite(
        &self,
        key: SnippetPreferenceKey,
        favorite: bool,
    ) -> AppResult<SnippetPreference>;

    async fn record_usage(
        &self,
        request: SnippetUsageRecordRequest,
    ) -> AppResult<SnippetUsageReceipt>;

    async fn clear_usage(&self) -> AppResult<SnippetUsageClearResult>;
}

impl CommandsService {
    pub fn snippet_preference_availability(&self) -> SnippetPreferenceAvailability {
        self.snippet_preferences.as_ref().map_or(
            SnippetPreferenceAvailability::Unavailable {
                reason: SnippetPreferenceUnavailableReason::NotConfigured,
            },
            |repository| repository.availability(),
        )
    }

    pub fn with_snippet_preference_repository(
        mut self,
        repository: std::sync::Arc<dyn SnippetPreferenceRepository>,
    ) -> Self {
        self.snippet_preferences = Some(repository);
        self
    }

    pub async fn set_snippet_favorite(
        &self,
        key: SnippetPreferenceKey,
        favorite: bool,
    ) -> AppResult<SnippetPreference> {
        validate_catalog_id(&key.snippet_id)?;
        let repository = self.require_snippet_preferences()?;
        if !self
            .snippets
            .catalog_identity_exists(key.origin, key.snippet_id.clone())
            .await?
        {
            return Err(AppError::not_found("The snippet catalog identity does not exist"));
        }
        repository.set_favorite(key, favorite).await
    }

    pub async fn record_snippet_usage(
        &self,
        request: SnippetUsageRecordRequest,
    ) -> AppResult<SnippetUsageReceipt> {
        validate_catalog_id(&request.key.snippet_id)?;
        if request.receipt_id.is_empty()
            || request.receipt_id.chars().count() > 160
            || request.receipt_id.chars().any(char::is_control)
        {
            return Err(AppError::invalid("The snippet usage receipt identifier is invalid"));
        }
        let repository = self.require_snippet_preferences()?;
        if !self
            .snippets
            .catalog_identity_exists(request.key.origin, request.key.snippet_id.clone())
            .await?
        {
            return Err(AppError::not_found("The snippet catalog identity does not exist"));
        }
        repository.record_usage(request).await
    }

    pub async fn clear_snippet_usage(&self) -> AppResult<SnippetUsageClearResult> {
        self.require_snippet_preferences()?.clear_usage().await
    }

    fn require_snippet_preferences(&self) -> AppResult<&dyn SnippetPreferenceRepository> {
        let repository = self
            .snippet_preferences
            .as_deref()
            .ok_or_else(|| AppError::infrastructure("The snippet favourites and usage store is not configured"))?;
        if repository.availability() != SnippetPreferenceAvailability::Available {
            return Err(AppError::infrastructure("Snippet favourites and usage statistics are unavailable"));
        }
        Ok(repository)
    }
}
