//! Sets up terminal recording for the program and maintenance commands.

use std::{future::Future, pin::Pin, sync::Arc, time::Instant};

use dustterm_application::{
    AppError, AppResult,
    sessions::logging::{
        OutputRecordResult, SessionLogExportRequest, SessionLogRecord, SessionLogRepository,
        SessionLogStartRequest, SessionLogState, SessionOutputRecorder,
    },
};
use dustterm_domain::identity::SessionId;
use dustterm_infrastructure::{session_logs::SessionLogStore, storage::StorageCoordinator};
use tokio_util::sync::CancellationToken;

pub(crate) struct SessionLogRuntime {
    recorder: Arc<dyn SessionOutputRecorder>,
    repository: Arc<dyn SessionLogRepository>,
}

impl SessionLogRuntime {
    pub(crate) fn open(storage: StorageCoordinator) -> Self {
        match SessionLogStore::open(storage) {
            Ok(store) => {
                let store = Arc::new(store);
                Self {
                    recorder: store.clone(),
                    repository: store,
                }
            }
            Err(error) => {
                tracing::warn!(
                    event = "SESSION_LOG_STORAGE_UNAVAILABLE",
                    code = error.public_code().as_str(),
                );
                let unavailable = Arc::new(UnavailableSessionLogRepository);
                Self {
                    recorder: unavailable.clone(),
                    repository: unavailable,
                }
            }
        }
    }

    pub(crate) fn recorder(&self) -> Arc<dyn SessionOutputRecorder> {
        self.recorder.clone()
    }

    #[allow(dead_code)]
    pub(crate) fn repository(&self) -> Arc<dyn SessionLogRepository> {
        self.repository.clone()
    }

    pub(crate) async fn shutdown_until(&self, deadline: Instant) -> AppResult<()> {
        self.recorder.shutdown_until(deadline).await
    }
}

#[derive(Debug, Default)]
pub(crate) struct UnavailableSessionLogRepository;

fn unavailable<T>() -> AppResult<T> {
    Err(AppError::unsupported(
        "The terminal recording directory is unavailable; recording is off for now",
    ))
}

impl SessionLogRepository for UnavailableSessionLogRepository {
    fn start<'life0, 'async_trait>(
        &'life0 self,
        _cancellation: CancellationToken,
        _request: SessionLogStartRequest,
    ) -> Pin<Box<dyn Future<Output = AppResult<SessionLogState>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { unavailable() })
    }

    fn stop<'life0, 'async_trait>(
        &'life0 self,
        _cancellation: CancellationToken,
        _session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = AppResult<SessionLogState>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { unavailable() })
    }

    fn state<'life0, 'async_trait>(
        &'life0 self,
        _cancellation: CancellationToken,
        _session_id: SessionId,
    ) -> Pin<Box<dyn Future<Output = AppResult<SessionLogState>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { unavailable() })
    }

    fn list_records<'life0, 'async_trait>(
        &'life0 self,
        _cancellation: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = AppResult<Vec<SessionLogRecord>>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { unavailable() })
    }

    fn delete_record<'life0, 'async_trait>(
        &'life0 self,
        _cancellation: CancellationToken,
        _file_name: String,
    ) -> Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { unavailable() })
    }

    fn export_snapshot<'life0, 'async_trait>(
        &'life0 self,
        _cancellation: CancellationToken,
        _request: SessionLogExportRequest,
    ) -> Pin<Box<dyn Future<Output = AppResult<SessionLogRecord>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { unavailable() })
    }
}

impl SessionOutputRecorder for UnavailableSessionLogRepository {
    fn try_record_output(
        &self,
        _session_id: &SessionId,
        _sequence: u64,
        _bytes: &[u8],
    ) -> OutputRecordResult {
        OutputRecordResult::Ignored
    }

    fn finish_session<'life0, 'life1, 'async_trait>(
        &'life0 self,
        _session_id: &'life1 SessionId,
        _deadline: Instant,
    ) -> Pin<Box<dyn Future<Output = AppResult<SessionLogState>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(SessionLogState::inactive()) })
    }

    fn shutdown_until<'life0, 'async_trait>(
        &'life0 self,
        _deadline: Instant,
    ) -> Pin<Box<dyn Future<Output = AppResult<()>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async { Ok(()) })
    }
}
