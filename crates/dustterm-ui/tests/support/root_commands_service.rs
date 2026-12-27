
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use dustterm_application::{
    AppError, AppResult,
    commands::{
        CommandHistoryAvailability, CommandHistoryClearRequest, CommandHistoryDraft,
        CommandHistoryRepository, CommandSuggestionProvider, CommandsService,
        SnippetImportBatchRequest, SnippetImportBatchState, SnippetRepository,
        VersionedCommandDefinition, WorkflowRepository,
    },
    sessions::SessionService,
};
use dustterm_domain::{
    commands::{
        CommandHistoryEntry, CommandHistoryListRequest, CommandSuggestionCandidate,
        CommandSuggestionRequest, CommandWorkflow, SnippetCatalogItem, SnippetCatalogListRequest,
        SnippetCatalogOrigin, SnippetDefinition, SuggestionProviderKind, WorkflowListRequest,
    },
    preferences::ConfigRevision,
};
use tokio_util::sync::CancellationToken;

struct UnusedHistoryRepository {
    calls: Arc<CatalogCalls>,
}
struct UnusedCommandCatalog {
    calls: Arc<CatalogCalls>,
}
struct UnusedSuggestions;

#[derive(Default)]
pub struct CatalogCalls {
    pub snippet_lists: AtomicUsize,
    pub workflow_lists: AtomicUsize,
    pub history_lists: AtomicUsize,
}

pub fn empty_commands_service_with_calls(
    sessions: Arc<dyn SessionService>,
) -> (CommandsService, Arc<CatalogCalls>) {
    let calls = Arc::new(CatalogCalls::default());
    let service = build_commands_service(
        Arc::new(UnusedHistoryRepository {
            calls: calls.clone(),
        }),
        sessions,
        calls.clone(),
    );
    (service, calls)
}

#[allow(dead_code)]
pub fn commands_service_with_history(
    history: Arc<dyn CommandHistoryRepository>,
    sessions: Arc<dyn SessionService>,
) -> (CommandsService, Arc<CatalogCalls>) {
    let calls = Arc::new(CatalogCalls::default());
    let service = build_commands_service(history, sessions, calls.clone());
    (service, calls)
}

fn build_commands_service(
    history: Arc<dyn CommandHistoryRepository>,
    sessions: Arc<dyn SessionService>,
    calls: Arc<CatalogCalls>,
) -> CommandsService {
    CommandsService::new(
        history,
        Arc::new(UnusedCommandCatalog {
            calls: calls.clone(),
        }),
        Arc::new(UnusedCommandCatalog {
            calls: calls.clone(),
        }),
        Arc::new(UnusedSuggestions),
        sessions,
    )
}

#[async_trait]
impl CommandHistoryRepository for UnusedHistoryRepository {
    fn availability(&self) -> CommandHistoryAvailability {
        CommandHistoryAvailability::Available
    }

    async fn list(
        &self,
        _request: CommandHistoryListRequest,
    ) -> AppResult<Vec<CommandHistoryEntry>> {
        self.calls.history_lists.fetch_add(1, Ordering::AcqRel);
        Ok(Vec::new())
    }

    async fn append(&self, _draft: CommandHistoryDraft) -> AppResult<CommandHistoryEntry> {
        Err(AppError::unsupported(
            "history storage is not used in this test",
        ))
    }

    async fn delete(&self, _entry_id: String) -> AppResult<bool> {
        Err(AppError::unsupported(
            "history storage is not used in this test",
        ))
    }

    async fn clear(&self, _request: CommandHistoryClearRequest) -> AppResult<u64> {
        Err(AppError::unsupported(
            "history storage is not used in this test",
        ))
    }
}

#[async_trait]
impl SnippetRepository for UnusedCommandCatalog {
    async fn list(
        &self,
        _request: SnippetCatalogListRequest,
    ) -> AppResult<Vec<SnippetCatalogItem>> {
        self.calls.snippet_lists.fetch_add(1, Ordering::AcqRel);
        Ok(Vec::new())
    }

    async fn catalog_identity_exists(
        &self,
        _origin: SnippetCatalogOrigin,
        _snippet_id: String,
    ) -> AppResult<bool> {
        Err(AppError::unsupported(
            "snippet catalog is not used in this test",
        ))
    }

    async fn commit_import_batch(
        &self,
        _request: SnippetImportBatchRequest,
    ) -> AppResult<SnippetImportBatchState> {
        Err(AppError::unsupported(
            "snippet import is not used in this test",
        ))
    }

    async fn import_batch_status(&self, _batch_id: String) -> AppResult<SnippetImportBatchState> {
        Err(AppError::unsupported(
            "snippet import is not used in this test",
        ))
    }

    async fn get_user(&self, _snippet_id: String) -> AppResult<Option<SnippetDefinition>> {
        Err(AppError::unsupported(
            "snippet catalog is not used in this test",
        ))
    }

    async fn save_user(&self, _definition: SnippetDefinition) -> AppResult<SnippetDefinition> {
        Err(AppError::unsupported(
            "snippet catalog is not used in this test",
        ))
    }

    async fn delete_user(&self, _snippet_id: String) -> AppResult<bool> {
        Err(AppError::unsupported(
            "snippet catalog is not used in this test",
        ))
    }

    async fn get_user_versioned(
        &self,
        _snippet_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<SnippetDefinition>>> {
        Err(AppError::unsupported(
            "snippet catalog is not used in this test",
        ))
    }

    async fn save_user_versioned(
        &self,
        _definition: SnippetDefinition,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<SnippetDefinition>> {
        Err(AppError::unsupported(
            "snippet catalog is not used in this test",
        ))
    }

    async fn delete_user_versioned(
        &self,
        _snippet_id: String,
        _expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        Err(AppError::unsupported(
            "snippet catalog is not used in this test",
        ))
    }
}

#[async_trait]
impl WorkflowRepository for UnusedCommandCatalog {
    async fn list(&self, _request: WorkflowListRequest) -> AppResult<Vec<CommandWorkflow>> {
        self.calls.workflow_lists.fetch_add(1, Ordering::AcqRel);
        Ok(Vec::new())
    }

    async fn get(&self, _workflow_id: String) -> AppResult<Option<CommandWorkflow>> {
        Err(AppError::unsupported(
            "workflow catalog is not used in this test",
        ))
    }

    async fn save(&self, _workflow: CommandWorkflow) -> AppResult<CommandWorkflow> {
        Err(AppError::unsupported(
            "workflow catalog is not used in this test",
        ))
    }

    async fn delete(&self, _workflow_id: String) -> AppResult<bool> {
        Err(AppError::unsupported(
            "workflow catalog is not used in this test",
        ))
    }

    async fn get_versioned(
        &self,
        _workflow_id: String,
    ) -> AppResult<Option<VersionedCommandDefinition<CommandWorkflow>>> {
        Err(AppError::unsupported(
            "workflow catalog is not used in this test",
        ))
    }

    async fn save_versioned(
        &self,
        _workflow: CommandWorkflow,
        _expected_revision: Option<ConfigRevision>,
    ) -> AppResult<VersionedCommandDefinition<CommandWorkflow>> {
        Err(AppError::unsupported(
            "workflow catalog is not used in this test",
        ))
    }

    async fn delete_versioned(
        &self,
        _workflow_id: String,
        _expected_revision: ConfigRevision,
    ) -> AppResult<bool> {
        Err(AppError::unsupported(
            "workflow catalog is not used in this test",
        ))
    }
}

#[async_trait]
impl CommandSuggestionProvider for UnusedSuggestions {
    fn supported_providers(&self) -> Vec<SuggestionProviderKind> {
        Vec::new()
    }

    async fn suggest(
        &self,
        _request: CommandSuggestionRequest,
        _cancellation: CancellationToken,
    ) -> AppResult<Vec<CommandSuggestionCandidate>> {
        Err(AppError::unsupported(
            "suggestions are not used in this test",
        ))
    }
}
