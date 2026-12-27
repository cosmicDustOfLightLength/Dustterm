//! Port forwarding: the state in the domain and the tunnels that run separately.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex as StdMutex, MutexGuard as StdMutexGuard},
    time::Duration,
};

use async_trait::async_trait;
use dustterm_domain::{
    operations::{
        ForwardEndpoint, ForwardKind, ForwardState, PortForward, PortForwardConfig,
    },
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{Mutex, watch},
    task::{JoinHandle, JoinSet},
    time::{Instant, sleep_until, timeout_at},
};
use tokio_util::sync::CancellationToken;

use crate::{AppError, AppResult, PublicErrorCode};

const STOP_TIMEOUT: Duration = Duration::from_secs(6);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PortForwardSnapshot {
    pub forward: PortForward,
    pub actual_bind: ForwardEndpoint,
    pub proxy_url: Option<String>,
    pub failure_code: Option<PublicErrorCode>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortForwardDefinition {
    pub id: String,
    pub config: PortForwardConfig,
}

impl PortForwardDefinition {
    pub fn validate(&self) -> AppResult<()> {
        validate_definition_id(&self.id)?;
        validate_forward_config(&self.config)
    }
}

#[async_trait]
pub trait PortForwardDefinitionRepository: Send + Sync + 'static {
    async fn list(&self) -> AppResult<Vec<PortForwardDefinition>>;

    async fn create(&self, definition: PortForwardDefinition) -> AppResult<()>;

    async fn update(
        &self,
        expected: PortForwardDefinition,
        definition: PortForwardDefinition,
    ) -> AppResult<()>;

    async fn delete(&self, expected: PortForwardDefinition) -> AppResult<bool>;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ManagedPortForwardSnapshot {
    pub forward: PortForward,
    pub persistent: bool,
    pub actual_bind: Option<ForwardEndpoint>,
    pub proxy_url: Option<String>,
    pub failure_code: Option<PublicErrorCode>,
}

#[async_trait]
pub trait PortForwardRuntimeHandle: Send + Sync + 'static {
    fn actual_bind(&self) -> ForwardEndpoint;

    fn subscribe_failure(&self) -> watch::Receiver<Option<PublicErrorCode>>;

    async fn close_until(&self, deadline: Instant) -> AppResult<()>;
}

#[async_trait]
pub trait PortForwardRuntime: Send + Sync + 'static {
    async fn start(
        &self,
        id: String,
        config: PortForwardConfig,
        cancel: CancellationToken,
    ) -> AppResult<Arc<dyn PortForwardRuntimeHandle>>;
}

struct PortForwardRecord {
    forward: Mutex<PortForward>,
    runtime: Arc<dyn PortForwardRuntimeHandle>,
    failure_code: Mutex<Option<PublicErrorCode>>,
    stop_lock: Mutex<()>,
    monitor_cancel: CancellationToken,
    monitor_task: StdMutex<Option<JoinHandle<()>>>,
    changes: watch::Sender<u64>,
}

struct PendingStart {
    cancel: CancellationToken,
}

struct ForwardLifecycle {
    accepting: bool,
    starts: HashMap<String, PendingStart>,
    shutdown_deadline: Option<Instant>,
}

#[derive(Clone)]
pub struct PortForwardService {
    runtime: Arc<dyn PortForwardRuntime>,
    records: Arc<StdMutex<HashMap<String, Arc<PortForwardRecord>>>>,
    lifecycle: Arc<StdMutex<ForwardLifecycle>>,
    start_count: watch::Sender<usize>,
    changes: watch::Sender<u64>,
    definitions: Option<Arc<dyn PortForwardDefinitionRepository>>,
    definition_lock: Arc<Mutex<()>>,
}

impl PortForwardService {
    pub fn new(runtime: Arc<dyn PortForwardRuntime>) -> Self {
        let (start_count, _) = watch::channel(0);
        let (changes, _) = watch::channel(0);
        Self {
            runtime,
            records: Arc::new(StdMutex::new(HashMap::new())),
            lifecycle: Arc::new(StdMutex::new(ForwardLifecycle {
                accepting: true,
                starts: HashMap::new(),
                shutdown_deadline: None,
            })),
            start_count,
            changes,
            definitions: None,
            definition_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn with_definition_repository(
        mut self,
        repository: Arc<dyn PortForwardDefinitionRepository>,
    ) -> Self {
        self.definitions = Some(repository);
        self
    }

    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub async fn start(
        &self,
        config: PortForwardConfig,
        cancel: CancellationToken,
    ) -> AppResult<PortForwardSnapshot> {
        let id = uuid::Uuid::new_v4().to_string();
        self.start_with_id(id, config, cancel).await
    }

    pub async fn start_definition(
        &self,
        id: &str,
        cancel: CancellationToken,
    ) -> AppResult<PortForwardSnapshot> {
        let _definition_guard = self.definition_lock.lock().await;
        let definitions = self.definition_repository()?;
        let definition = definitions
            .list()
            .await?
            .into_iter()
            .find(|definition| definition.id == id)
            .ok_or_else(|| AppError::not_found("The port forward definition does not exist"))?;
        self.start_with_id(definition.id, definition.config, cancel)
            .await
    }

    pub async fn create_definition(
        &self,
        config: PortForwardConfig,
    ) -> AppResult<PortForwardDefinition> {
        let id = uuid::Uuid::new_v4().to_string();
        self.create_definition_with_id(id, config).await
    }

    pub async fn create_definition_with_id(
        &self,
        id: String,
        config: PortForwardConfig,
    ) -> AppResult<PortForwardDefinition> {
        let definition = PortForwardDefinition { id, config };
        definition.validate()?;
        let _definition_guard = self.definition_lock.lock().await;
        let repository = self.definition_repository()?;
        repository.create(definition.clone()).await?;
        publish_forward_change(&self.changes);
        Ok(definition)
    }

    pub async fn get_definition(&self, id: &str) -> AppResult<Option<PortForwardDefinition>> {
        validate_definition_id(id)?;
        let _definition_guard = self.definition_lock.lock().await;
        let definition = self
            .definition_repository()?
            .list()
            .await?
            .into_iter()
            .find(|definition| definition.id == id);
        if let Some(definition) = definition.as_ref() {
            definition.validate()?;
        }
        Ok(definition)
    }

    pub async fn update_definition(
        &self,
        expected: PortForwardDefinition,
        config: PortForwardConfig,
    ) -> AppResult<PortForwardDefinition> {
        validate_forward_config(&config)?;
        expected.validate()?;
        if expected.config.host_id != config.host_id {
            return Err(AppError::invalid("Editing a forward cannot change its SSH host implicitly"));
        }
        let _definition_guard = self.definition_lock.lock().await;
        if lock_recover(&self.records).contains_key(&expected.id) {
            return Err(AppError::conflict("A running port forward's definition cannot be edited"));
        }
        let repository = self.definition_repository()?;
        let definition = PortForwardDefinition {
            id: expected.id.clone(),
            config,
        };
        repository.update(expected, definition.clone()).await?;
        publish_forward_change(&self.changes);
        Ok(definition)
    }

    pub async fn delete_definition(&self, expected: PortForwardDefinition) -> AppResult<()> {
        expected.validate()?;
        let _definition_guard = self.definition_lock.lock().await;
        if lock_recover(&self.records).contains_key(&expected.id) {
            return Err(AppError::conflict("Stop the port forward before deleting its definition"));
        }
        let repository = self.definition_repository()?;
        if !repository.delete(expected).await? {
            return Err(AppError::not_found("The port forward definition does not exist"));
        }
        publish_forward_change(&self.changes);
        Ok(())
    }

    pub async fn list_managed(&self) -> AppResult<Vec<ManagedPortForwardSnapshot>> {
        let definitions = self.definition_repository()?.list().await?;
        let mut items = HashMap::with_capacity(definitions.len());
        let mut definition_ids = std::collections::HashSet::with_capacity(definitions.len());
        for definition in definitions {
            definition
                .validate()
                .map_err(|_| AppError::configuration_corrupt("Port forward definition"))?;
            if !definition_ids.insert(definition.id.clone()) {
                return Err(AppError::configuration_corrupt("Port forward definition"));
            }
            let forward = PortForward {
                id: definition.id,
                config: definition.config,
                state: ForwardState::Stopped,
            };
            items.insert(
                forward.id.clone(),
                ManagedPortForwardSnapshot {
                    forward,
                    persistent: true,
                    actual_bind: None,
                    proxy_url: None,
                    failure_code: None,
                },
            );
        }
        for snapshot in self.list().await {
            let id = snapshot.forward.id.clone();
            let persistent = items.contains_key(&id);
            items.insert(
                id,
                ManagedPortForwardSnapshot {
                    forward: snapshot.forward,
                    persistent,
                    actual_bind: Some(snapshot.actual_bind),
                    proxy_url: snapshot.proxy_url,
                    failure_code: snapshot.failure_code,
                },
            );
        }
        let mut items: Vec<_> = items.into_values().collect();
        items.sort_by(|left, right| {
            left.forward
                .config
                .name
                .cmp(&right.forward.config.name)
                .then_with(|| left.forward.id.cmp(&right.forward.id))
        });
        Ok(items)
    }

    async fn start_with_id(
        &self,
        id: String,
        config: PortForwardConfig,
        cancel: CancellationToken,
    ) -> AppResult<PortForwardSnapshot> {
        validate_definition_id(&id)?;
        validate_forward_config(&config)?;
        if cancel.is_cancelled() {
            return Err(AppError::cancelled("Starting the port forward was cancelled"));
        }

        let operation_cancel = cancel.child_token();
        {
            let mut lifecycle = lock_recover(&self.lifecycle);
            if !lifecycle.accepting {
                return Err(AppError::cancelled("The application is exiting and no longer accepts port forwards"));
            }
            if lifecycle.starts.contains_key(&id) || lock_recover(&self.records).contains_key(&id) {
                return Err(AppError::conflict("This port forward definition is already running or starting"));
            }
            lifecycle.starts.insert(
                id.clone(),
                PendingStart {
                    cancel: operation_cancel.clone(),
                },
            );
            self.start_count.send_replace(lifecycle.starts.len());
        }
        let _permit = StartPermit {
            id: id.clone(),
            lifecycle: self.lifecycle.clone(),
            start_count: self.start_count.clone(),
        };

        let forward = PortForward::starting(id.clone(), config.clone());
        let runtime = self
            .runtime
            .start(id.clone(), config, operation_cancel.clone())
            .await?;
        let record = Arc::new(PortForwardRecord {
            forward: Mutex::new(forward),
            runtime,
            failure_code: Mutex::new(None),
            stop_lock: Mutex::new(()),
            monitor_cancel: CancellationToken::new(),
            monitor_task: StdMutex::new(None),
            changes: self.changes.clone(),
        });
        lock_recover(&self.records).insert(id.clone(), record.clone());
        let monitor = spawn_failure_monitor(record.clone());
        *lock_recover(&record.monitor_task) = Some(monitor);
        publish_forward_change(&self.changes);

        let activation = {
            let mut forward = record.forward.lock().await;
            let lifecycle = lock_recover(&self.lifecycle);
            if !lifecycle.accepting || operation_cancel.is_cancelled() {
                Err(AppError::cancelled("Starting the port forward was cancelled"))
            } else {
                forward
                    .activate()
                    .map_err(|_| AppError::conflict("The port forward stopped or failed before it finished starting"))
            }
        };
        if let Err(error) = activation {
            let deadline = lock_recover(&self.lifecycle)
                .shutdown_deadline
                .map_or(Instant::now() + STOP_TIMEOUT, |deadline| {
                    deadline.min(Instant::now() + STOP_TIMEOUT)
                });
            self.stop_record_until(&id, &record, deadline).await?;
            return Err(error);
        }
        publish_forward_change(&self.changes);

        self.get(&id)
            .await
            .ok_or_else(|| AppError::infrastructure("The state could not be read after the port forward started"))
    }

    fn definition_repository(&self) -> AppResult<Arc<dyn PortForwardDefinitionRepository>> {
        self.definitions
            .clone()
            .ok_or_else(|| AppError::unsupported("The port forward definition store is not configured"))
    }

    pub async fn list(&self) -> Vec<PortForwardSnapshot> {
        let records: Vec<_> = lock_recover(&self.records).values().cloned().collect();
        let mut snapshots = Vec::with_capacity(records.len());
        for record in records {
            snapshots.push(snapshot_record(&record).await);
        }
        snapshots.sort_by(|left, right| left.forward.id.cmp(&right.forward.id));
        snapshots
    }

    pub async fn get(&self, id: &str) -> Option<PortForwardSnapshot> {
        let record = lock_recover(&self.records).get(id).cloned()?;
        Some(snapshot_record(&record).await)
    }

    pub async fn stop(&self, id: &str) -> AppResult<()> {
        self.stop_until(id, Instant::now() + STOP_TIMEOUT).await
    }

    pub async fn stop_definition_instance(
        &self,
        expected: &PortForwardDefinition,
    ) -> AppResult<()> {
        let record = lock_recover(&self.records).get(&expected.id).cloned();
        let Some(record) = record else {
            return Ok(());
        };
        {
            let forward = record.forward.lock().await;
            if forward.config != expected.config {
                return Err(AppError::conflict("The port forward configuration changed; refresh and try again"));
            }
        }
        self.stop_record_until(&expected.id, &record, Instant::now() + STOP_TIMEOUT)
            .await
    }

    pub fn begin_shutdown(&self, deadline: Instant) {
        let mut lifecycle = lock_recover(&self.lifecycle);
        lifecycle.accepting = false;
        lifecycle.shutdown_deadline = Some(
            lifecycle
                .shutdown_deadline
                .map_or(deadline, |current| current.min(deadline)),
        );
        for pending in lifecycle.starts.values() {
            pending.cancel.cancel();
        }
        self.start_count.send_replace(lifecycle.starts.len());
    }

    pub async fn shutdown_until(&self, deadline: Instant) -> AppResult<()> {
        self.begin_shutdown(deadline);
        let mut starts = self.start_count.subscribe();

        let mut stops = JoinSet::new();
        let mut scheduled: HashSet<String> = HashSet::new();
        let mut first_error = None;
        loop {
            let records: Vec<(String, Arc<PortForwardRecord>)> = lock_recover(&self.records)
                .iter()
                .filter_map(|(id, record)| {
                    if scheduled.insert(id.clone()) {
                        Some((id.clone(), Arc::clone(record)))
                    } else {
                        None
                    }
                })
                .collect();
            for (id, record) in records {
                let service = self.clone();
                stops.spawn(async move { service.stop_record_until(&id, &record, deadline).await });
            }
            let has_starts = *starts.borrow_and_update() > 0;
            if stops.is_empty() && !has_starts {
                if lock_recover(&self.records)
                    .keys()
                    .any(|id| !scheduled.contains(id))
                {
                    continue;
                }
                break;
            }
            if !stops.is_empty() {
                match stops.join_next().await {
                    Some(Ok(Ok(()))) => {}
                    Some(Ok(Err(error))) => {
                        retain_cleanup_error(&mut first_error, error);
                    }
                    Some(Err(error)) => {
                        retain_cleanup_error(
                            &mut first_error,
                            AppError::infrastructure_with_source("The port forward cleanup task ended unexpectedly", error),
                        );
                    }
                    None => {}
                }
                continue;
            }
            tokio::select! {
                _ = sleep_until(deadline) => {
                    return Err(aggregate_cleanup_error(
                        first_error.take(),
                        AppError::timeout("Port forward cleanup on exit"),
                    ));
                }
                changed = starts.changed(), if has_starts => {
                    if changed.is_err() {
                        retain_cleanup_error(
                            &mut first_error,
                            AppError::infrastructure("The port forward start subscription is closed"),
                        );
                    }
                }
            }
        }
        if let Some(error) = first_error {
            return Err(error);
        }
        Ok(())
    }

    async fn stop_until(&self, id: &str, deadline: Instant) -> AppResult<()> {
        let record = lock_recover(&self.records)
            .get(id)
            .cloned()
            .ok_or_else(|| AppError::not_found("The port forward does not exist"))?;
        self.stop_record_until(id, &record, deadline).await
    }

    async fn stop_record_until(
        &self,
        id: &str,
        record: &Arc<PortForwardRecord>,
        deadline: Instant,
    ) -> AppResult<()> {
        let _stop_guard = timeout_at(deadline, record.stop_lock.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the port forward cleanup ownership"))?;
        {
            let mut forward = record.forward.lock().await;
            if forward.state == ForwardState::Stopped {
                drop(forward);
                cancel_failure_monitor_until(record, deadline).await?;
                self.remove_record_if_owned(id, record);
                return Ok(());
            }
            if forward.state != ForwardState::Closing {
                forward
                    .begin_close()
                    .map_err(|_| AppError::conflict("The port forward cannot start closing"))?;
            }
        }
        publish_forward_change(&record.changes);

        let close_result = match timeout_at(deadline, record.runtime.close_until(deadline)).await {
            Ok(result) => result,
            Err(_) => Err(AppError::timeout("Port forward resource cleanup")),
        };
        match close_result {
            Ok(()) => {
                if let Err(error) = cancel_failure_monitor_until(record, deadline).await {
                    mark_forward_failed(record, error.public_code()).await?;
                    return Err(error);
                }
                let mut forward = record.forward.lock().await;
                if forward.state == ForwardState::Failed {
                    forward
                        .begin_close()
                        .map_err(|_| AppError::conflict("A failed forward cannot enter the final closed state"))?;
                }
                forward
                    .stop()
                    .map_err(|_| AppError::conflict("The port forward cannot finish closing"))?;
                drop(forward);
                self.remove_record_if_owned(id, record);
                Ok(())
            }
            Err(error) => {
                let mut cleanup_error = error;
                if let Err(state_error) =
                    mark_forward_failed(record, cleanup_error.public_code()).await
                {
                    cleanup_error = cleanup_error.with_source(state_error);
                }
                if let Err(monitor_error) = cancel_failure_monitor_until(record, deadline).await {
                    cleanup_error = cleanup_error.with_source(monitor_error);
                }
                Err(cleanup_error)
            }
        }
    }

    fn remove_record_if_owned(&self, id: &str, record: &Arc<PortForwardRecord>) {
        let mut records = lock_recover(&self.records);
        if records
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, record))
        {
            records.remove(id);
            publish_forward_change(&self.changes);
        }
    }
}

fn validate_forward_config(config: &PortForwardConfig) -> AppResult<()> {
    config
        .validate()
        .map_err(|_| AppError::invalid("The port forward configuration is invalid"))?;
    if !is_valid_endpoint(&config.bind)
        || config
            .destination
            .as_ref()
            .is_some_and(|endpoint| !is_valid_endpoint(endpoint))
    {
        return Err(AppError::invalid("The port forward endpoint is invalid"));
    }
    Ok(())
}

fn is_valid_endpoint(endpoint: &ForwardEndpoint) -> bool {
    ForwardEndpoint::new(endpoint.host.clone(), endpoint.port.get())
        .is_ok_and(|normalized| normalized == *endpoint)
}

fn validate_definition_id(id: &str) -> AppResult<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(AppError::invalid("The port forward definition identifier is invalid"));
    }
    Ok(())
}

fn aggregate_cleanup_error(primary: Option<AppError>, next: AppError) -> AppError {
    match primary {
        Some(primary) => primary.with_source(next),
        None => next,
    }
}

fn retain_cleanup_error(errors: &mut Option<AppError>, next: AppError) {
    *errors = Some(aggregate_cleanup_error(errors.take(), next));
}

struct StartPermit {
    id: String,
    lifecycle: Arc<StdMutex<ForwardLifecycle>>,
    start_count: watch::Sender<usize>,
}

fn publish_forward_change(changes: &watch::Sender<u64>) {
    changes.send_modify(|revision| *revision = revision.wrapping_add(1));
}

impl Drop for StartPermit {
    fn drop(&mut self) {
        let mut lifecycle = lock_recover(&self.lifecycle);
        lifecycle.starts.remove(&self.id);
        self.start_count.send_replace(lifecycle.starts.len());
    }
}

fn spawn_failure_monitor(record: Arc<PortForwardRecord>) -> JoinHandle<()> {
    let mut failures = record.runtime.subscribe_failure();
    let cancel = record.monitor_cancel.clone();
    tokio::spawn(async move {
        loop {
            let failure = *failures.borrow_and_update();
            if let Some(code) = failure {
                observe_failure_and_close(&record, code).await;
                return;
            }
            tokio::select! {
                _ = cancel.cancelled() => return,
                changed = failures.changed() => {
                    if changed.is_err() {
                        observe_failure_and_close(&record, PublicErrorCode::Infrastructure).await;
                        return;
                    }
                }
            }
        }
    })
}

async fn observe_failure_and_close(record: &PortForwardRecord, failure_code: PublicErrorCode) {
    if let Err(error) = mark_forward_failed(record, failure_code).await {
        *record.failure_code.lock().await = Some(error.public_code());
    }
    if let Err(error) = record
        .runtime
        .close_until(Instant::now() + STOP_TIMEOUT)
        .await
    {
        *record.failure_code.lock().await = Some(error.public_code());
        publish_forward_change(&record.changes);
    }
}

async fn mark_forward_failed(record: &PortForwardRecord, code: PublicErrorCode) -> AppResult<()> {
    let mut forward = record.forward.lock().await;
    if matches!(
        forward.state,
        ForwardState::Starting | ForwardState::Active | ForwardState::Closing
    ) {
        forward
            .fail()
            .map_err(|_| AppError::conflict("The state change after the port forward failed is invalid"))?;
    }
    *record.failure_code.lock().await = Some(code);
    drop(forward);
    publish_forward_change(&record.changes);
    Ok(())
}

async fn cancel_failure_monitor_until(
    record: &PortForwardRecord,
    deadline: Instant,
) -> AppResult<()> {
    record.monitor_cancel.cancel();
    let mut task = match lock_recover(&record.monitor_task).take() {
        Some(task) => task,
        None => return Ok(()),
    };
    match timeout_at(deadline, &mut task).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(AppError::infrastructure_with_source(
            "The port forward fault monitor could not exit",
            error,
        )),
        Err(error) => {
            task.abort();
            let _ = task.await;
            Err(AppError::infrastructure_with_source(
                "The port forward fault monitor timed out while exiting",
                error,
            ))
        }
    }
}

async fn snapshot_record(record: &PortForwardRecord) -> PortForwardSnapshot {
    let forward = record.forward.lock().await.clone();
    let actual_bind = record.runtime.actual_bind();
    let proxy_url = proxy_url(&forward.config.kind, &actual_bind);
    PortForwardSnapshot {
        forward,
        actual_bind,
        proxy_url,
        failure_code: *record.failure_code.lock().await,
    }
}

fn proxy_url(kind: &ForwardKind, actual_bind: &ForwardEndpoint) -> Option<String> {
    if !matches!(kind, ForwardKind::Dynamic | ForwardKind::RemoteDynamic) {
        return None;
    }
    let host = match actual_bind.host.as_str() {
        "0.0.0.0" => "127.0.0.1",
        "::" => "::1",
        host => host,
    };
    let endpoint = ForwardEndpoint::new(host, actual_bind.port.get()).ok()?;
    Some(format!("socks5h://{endpoint}"))
}

fn lock_recover<T>(mutex: &StdMutex<T>) -> StdMutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}
