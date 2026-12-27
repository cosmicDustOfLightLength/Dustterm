//! Command ports shared by the server tools. No shell text is built here; adapters start processes
//! and encode arguments.

mod containers;
mod port_forward;
mod server_info;
mod tmux;

pub use containers::{ContainerLogs, ContainerRuntimeService};
pub use port_forward::{
    ManagedPortForwardSnapshot, PortForwardDefinition, PortForwardDefinitionRepository,
    PortForwardRuntime, PortForwardRuntimeHandle, PortForwardService, PortForwardSnapshot,
};
pub use server_info::{ServerInfoCollector, ServerInfoQuery, ServerInfoService, ServerInfoTier};
pub use tmux::{TmuxCapability, TmuxCreateRequest, TmuxService};

use std::{
    collections::BTreeMap,
    error::Error,
    fmt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use dustterm_domain::{
    files::FileEndpoint,
    identity::{HostId, TransferId},
    operations::ContainerRuntime,
};
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

const COMMAND_STREAM_INPUT_CHUNK_MAX_BYTES: usize = 64 * 1024;

use crate::{
    AppError, AppResult, connections::RemoteConnectionService,
    preferences::ProfileRepository, sessions::SessionService,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CommandExecutionTarget {
    Local,
    Host(HostId),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandInvocation {
    pub program: String,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
    pub working_directory: Option<String>,
}

impl CommandInvocation {
    pub fn new(program: impl Into<String>, arguments: Vec<String>) -> Self {
        Self {
            program: program.into(),
            arguments,
            environment: BTreeMap::new(),
            working_directory: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommandExecutionLimits {
    pub timeout: Duration,
    pub max_output_bytes: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandExecutionResult {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: Option<i32>,
    pub truncated: bool,
    pub input_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandStreamEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandStreamExit {
    pub exit_code: Option<i32>,
    pub stderr: Vec<u8>,
    pub stderr_truncated: bool,
    pub input_complete: bool,
}

pub enum CommandStreamInputMessage {
    Data {
        bytes: Vec<u8>,
        acknowledgement: oneshot::Sender<AppResult<()>>,
    },
    Close {
        acknowledgement: oneshot::Sender<AppResult<()>>,
    },
}

#[derive(Debug, Clone)]
pub struct CommandStreamCompletion {
    pub execution: AppResult<CommandStreamExit>,
    pub cleanup: AppResult<()>,
}

#[derive(Debug, Clone)]
pub enum CommandStreamState {
    Running { attempt: u64 },
    CleanupPending { attempt: u64, error: AppError },
    Complete(CommandStreamCompletion),
}

#[derive(Clone)]
pub struct CommandStreamInput {
    sender: mpsc::Sender<CommandStreamInputMessage>,
    closed: Arc<Mutex<bool>>,
    cancellation: CancellationToken,
    delivery: Arc<CommandStreamInputDelivery>,
}

struct CommandStreamInputDelivery {
    required: AtomicBool,
    failed: AtomicBool,
    eof_acknowledged: AtomicBool,
}

struct InputDeliveryAttempt {
    delivery: Arc<CommandStreamInputDelivery>,
    acknowledged: bool,
}

impl InputDeliveryAttempt {
    fn new(delivery: Arc<CommandStreamInputDelivery>) -> Self {
        Self {
            delivery,
            acknowledged: false,
        }
    }

    fn acknowledge(&mut self) {
        self.acknowledged = true;
    }
}

impl Drop for InputDeliveryAttempt {
    fn drop(&mut self) {
        if !self.acknowledged {
            self.delivery.failed.store(true, Ordering::Release);
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum InputDeliveryStage {
    Data,
    Eof,
}

#[derive(Debug)]
struct InputDeliveryUnconfirmed {
    stage: InputDeliveryStage,
}

impl fmt::Display for InputDeliveryUnconfirmed {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.stage {
            InputDeliveryStage::Data => formatter.write_str("The stdin data was not confirmed by the writer"),
            InputDeliveryStage::Eof => formatter.write_str("The stdin EOF was not confirmed by the writer"),
        }
    }
}

impl Error for InputDeliveryUnconfirmed {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContainerStageCleanupRequest {
    pub transfer_id: TransferId,
    pub staging_endpoint: FileEndpoint,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StageCreationResult {
    Created,
    AlreadyExists,
}

#[async_trait]
pub trait ContainerStageCleanupCapability: Send + Sync + 'static {
    async fn create_stage_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> AppResult<StageCreationResult>;

    async fn cleanup_until(&self, deadline: tokio::time::Instant) -> AppResult<()>;
}

impl CommandStreamInput {
    pub fn new(
        sender: mpsc::Sender<CommandStreamInputMessage>,
        cancellation: CancellationToken,
    ) -> Self {
        Self {
            sender,
            closed: Arc::new(Mutex::new(false)),
            cancellation,
            delivery: Arc::new(CommandStreamInputDelivery {
                required: AtomicBool::new(false),
                failed: AtomicBool::new(false),
                eof_acknowledged: AtomicBool::new(false),
            }),
        }
    }

    pub async fn write(&self, bytes: Vec<u8>) -> AppResult<()> {
        if bytes.len() > COMMAND_STREAM_INPUT_CHUNK_MAX_BYTES {
            return Err(AppError::invalid("The operations command input block exceeds the safety limit"));
        }
        let closed = self.closed.lock().await;
        if *closed {
            return Err(AppError::conflict("The operations command stdin is closed"));
        }
        if self.delivery.failed.load(Ordering::Acquire) {
            return Err(input_delivery_unconfirmed(InputDeliveryStage::Data));
        }
        self.delivery.required.store(true, Ordering::Release);
        self.delivery
            .eof_acknowledged
            .store(false, Ordering::Release);
        let mut delivery_attempt = InputDeliveryAttempt::new(self.delivery.clone());
        let (acknowledgement, acknowledged) = oneshot::channel();
        tokio::select! {
            _ = self.cancellation.cancelled() => {
                self.delivery.failed.store(true, Ordering::Release);
                Err(AppError::cancelled("The operations command input was cancelled"))
            }
            result = self.sender.send(CommandStreamInputMessage::Data { bytes, acknowledgement }) => {
                if result.is_err() {
                    self.delivery.failed.store(true, Ordering::Release);
                    return if self.cancellation.is_cancelled() {
                        Err(AppError::cancelled("The operations command input was cancelled"))
                    } else {
                        Err(input_delivery_unconfirmed(InputDeliveryStage::Data))
                    };
                }
                match tokio::select! {
                    _ = self.cancellation.cancelled() => Err(AppError::cancelled("The operations command input was cancelled")),
                    acknowledgement = acknowledged => acknowledgement
                        .unwrap_or_else(|_| Err(input_delivery_unconfirmed(InputDeliveryStage::Data))),
                } {
                    Ok(()) => {
                        delivery_attempt.acknowledge();
                        Ok(())
                    }
                    Err(error) => {
                        self.delivery.failed.store(true, Ordering::Release);
                        if self.cancellation.is_cancelled() {
                            Err(AppError::cancelled("The operations command input was cancelled"))
                        } else if error.public_code() == crate::PublicErrorCode::Cancelled {
                            Err(input_delivery_unconfirmed(InputDeliveryStage::Data))
                        } else {
                            Err(error)
                        }
                    }
                }
            }
        }
    }

    pub async fn close(&self) -> AppResult<()> {
        let mut closed = self.closed.lock().await;
        if *closed {
            return if self.delivery.required.load(Ordering::Acquire)
                && !self.delivery.eof_acknowledged.load(Ordering::Acquire)
            {
                Err(input_delivery_unconfirmed(InputDeliveryStage::Eof))
            } else {
                Ok(())
            };
        }
        if self.cancellation.is_cancelled() {
            *closed = true;
            self.delivery.failed.store(true, Ordering::Release);
            return Err(AppError::cancelled("Closing the operations command stdin was cancelled"));
        }
        *closed = true;
        let (acknowledgement, acknowledged) = oneshot::channel();
        tokio::select! {
            _ = self.cancellation.cancelled() => {
                self.delivery.failed.store(true, Ordering::Release);
                Err(AppError::cancelled("Closing the operations command stdin was cancelled"))
            }
            result = self.sender.send(CommandStreamInputMessage::Close { acknowledgement }) => {
                if result.is_err() {
                    if self.delivery.required.load(Ordering::Acquire) {
                        self.delivery.failed.store(true, Ordering::Release);
                    }
                    return if self.cancellation.is_cancelled() {
                        Err(AppError::cancelled("Closing the operations command stdin was cancelled"))
                    } else {
                        Err(input_delivery_unconfirmed(InputDeliveryStage::Eof))
                    };
                }
                match tokio::select! {
                    _ = self.cancellation.cancelled() => Err(AppError::cancelled("Closing the operations command stdin was cancelled")),
                    acknowledgement = acknowledged => acknowledgement
                        .unwrap_or_else(|_| Err(input_delivery_unconfirmed(InputDeliveryStage::Eof))),
                } {
                    Ok(()) => {
                        self.delivery.eof_acknowledged.store(true, Ordering::Release);
                        Ok(())
                    }
                    Err(error) => {
                        if self.delivery.required.load(Ordering::Acquire) {
                            self.delivery.failed.store(true, Ordering::Release);
                        }
                        if self.cancellation.is_cancelled() {
                            Err(AppError::cancelled("Closing the operations command stdin was cancelled"))
                        } else if error.public_code() == crate::PublicErrorCode::Cancelled {
                            Err(input_delivery_unconfirmed(InputDeliveryStage::Eof))
                        } else {
                            Err(error)
                        }
                    }
                }
            }
        }
    }

    pub fn input_complete(&self) -> bool {
        !self.delivery.required.load(Ordering::Acquire)
            || (!self.delivery.failed.load(Ordering::Acquire)
                && self.delivery.eof_acknowledged.load(Ordering::Acquire))
    }
}

fn input_delivery_unconfirmed(stage: InputDeliveryStage) -> AppError {
    AppError::conflict("The operations command stdin was not confirmed as fully delivered")
        .with_source(InputDeliveryUnconfirmed { stage })
}

pub struct OperationsCommandStream {
    events: mpsc::Receiver<CommandStreamEvent>,
    input: CommandStreamInput,
    completion: watch::Receiver<CommandStreamState>,
    cancellation: CancellationToken,
    cleanup_deadline: watch::Sender<Option<tokio::time::Instant>>,
    shutdown_ceiling: watch::Receiver<Option<tokio::time::Instant>>,
}

impl OperationsCommandStream {
    pub fn new(
        events: mpsc::Receiver<CommandStreamEvent>,
        input_sender: mpsc::Sender<CommandStreamInputMessage>,
        completion: watch::Receiver<CommandStreamState>,
        cancellation: CancellationToken,
        cleanup_deadline: watch::Sender<Option<tokio::time::Instant>>,
        shutdown_ceiling: watch::Receiver<Option<tokio::time::Instant>>,
    ) -> Self {
        Self {
            events,
            input: CommandStreamInput::new(input_sender, cancellation.clone()),
            completion,
            cancellation,
            cleanup_deadline,
            shutdown_ceiling,
        }
    }

    pub fn input(&self) -> CommandStreamInput {
        self.input.clone()
    }

    pub async fn next_event(&mut self) -> AppResult<Option<CommandStreamEvent>> {
        loop {
            let state = { self.completion.borrow_and_update().clone() };
            match state {
                CommandStreamState::CleanupPending { error, .. } => return Err(error),
                CommandStreamState::Complete(_) => return Ok(self.events.recv().await),
                CommandStreamState::Running { .. } => {}
            }
            tokio::select! {
                event = self.events.recv() => return Ok(event),
                changed = self.completion.changed() => {
                    if changed.is_err() {
                        match self.completion.borrow_and_update().clone() {
                            CommandStreamState::Complete(_) => continue,
                            CommandStreamState::CleanupPending { error, .. } => return Err(error),
                            CommandStreamState::Running { .. } => {
                                return Err(AppError::infrastructure("The operations command worker state channel closed early"));
                            }
                        }
                    }
                }
            }
        }
    }

    pub async fn finish(&mut self) -> AppResult<CommandStreamExit> {
        let input = self.input.clone();
        let mut input_close = Box::pin(input.close());
        let mut input_close_result = None;
        let mut events_drained = false;
        let mut completed_report = None;
        while input_close_result.is_none() || !events_drained {
            let state = { self.completion.borrow_and_update().clone() };
            match state {
                CommandStreamState::CleanupPending { error, .. } => return Err(error),
                CommandStreamState::Complete(report) => completed_report = Some(report),
                CommandStreamState::Running { .. } => {}
            }
            tokio::select! {
                result = &mut input_close, if input_close_result.is_none() => {
                    input_close_result = Some(result);
                }
                event = self.events.recv(), if !events_drained => {
                    if event.is_none() {
                        events_drained = true;
                    }
                }
                changed = self.completion.changed(), if completed_report.is_none() => {
                    if changed.is_err() {
                        match self.completion.borrow_and_update().clone() {
                            CommandStreamState::Complete(report) => completed_report = Some(report),
                            CommandStreamState::CleanupPending { error, .. } => return Err(error),
                            CommandStreamState::Running { .. } => {
                                return Err(AppError::infrastructure("The operations command worker state channel closed early"));
                            }
                        }
                    } else {
                        match self.completion.borrow_and_update().clone() {
                            CommandStreamState::Complete(report) => completed_report = Some(report),
                            CommandStreamState::CleanupPending { error, .. } => return Err(error),
                            CommandStreamState::Running { .. } => {}
                        }
                    }
                }
            }
        }
        let completion = match completed_report {
            Some(report) => report,
            None => self.wait_for_report(None, None).await?,
        };
        combine_stream_completion(
            completion,
            input_close_result.unwrap_or(Ok(())),
            self.input.input_complete(),
            self.input.delivery.required.load(Ordering::Acquire),
        )
    }

    pub fn cleanup_pending_error(&self) -> Option<AppError> {
        match &*self.completion.borrow() {
            CommandStreamState::CleanupPending { error, .. } => Some(error.clone()),
            _ => None,
        }
    }

    pub async fn close_until(&mut self, requested_deadline: tokio::time::Instant) -> AppResult<()> {
        let shutdown_ceiling = { *self.shutdown_ceiling.borrow() };
        let deadline = shutdown_ceiling.map_or(requested_deadline, |ceiling| {
            requested_deadline.min(ceiling)
        });
        let previous_attempt = match &*self.completion.borrow_and_update() {
            CommandStreamState::Running { attempt }
            | CommandStreamState::CleanupPending { attempt, .. } => *attempt,
            CommandStreamState::Complete(report) => return report.cleanup.clone(),
        };
        self.cleanup_deadline.send_replace(Some(deadline));
        self.cancellation.cancel();
        self.events.close();
        let report = tokio::time::timeout_at(
            deadline,
            self.wait_for_report(Some(deadline), Some(previous_attempt)),
        )
        .await
        .map_err(|_| AppError::timeout("Operations command stream cleanup"))??;
        report.cleanup
    }

    async fn wait_for_report(
        &mut self,
        deadline: Option<tokio::time::Instant>,
        after_attempt: Option<u64>,
    ) -> AppResult<CommandStreamCompletion> {
        loop {
            let state = self.completion.borrow_and_update().clone();
            match state {
                CommandStreamState::Complete(report) => return Ok(report),
                CommandStreamState::CleanupPending { attempt, error }
                    if after_attempt.is_none_or(|previous| attempt > previous) =>
                {
                    return Err(error);
                }
                CommandStreamState::Running { .. } | CommandStreamState::CleanupPending { .. } => {}
            }
            match deadline {
                Some(deadline) => {
                    tokio::time::timeout_at(deadline, self.completion.changed())
                        .await
                        .map_err(|_| AppError::timeout("Operations command stream cleanup"))?
                        .map_err(|_| AppError::infrastructure("The operations command worker state channel is closed"))?;
                }
                None => self
                    .completion
                    .changed()
                    .await
                    .map_err(|_| AppError::infrastructure("The operations command worker state channel is closed"))?,
            }
        }
    }
}

impl Drop for OperationsCommandStream {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

fn combine_stream_completion(
    completion: CommandStreamCompletion,
    input_close: AppResult<()>,
    input_complete: bool,
    input_required: bool,
) -> AppResult<CommandStreamExit> {
    let execution = match (completion.execution, input_close) {
        (Ok(mut exit), Ok(())) => {
            exit.input_complete = input_complete;
            Ok(exit)
        }
        (Ok(mut exit), Err(error))
            if !input_complete
                && input_required
                && error.public_code() != crate::PublicErrorCode::Cancelled =>
        {
            exit.input_complete = false;
            Ok(exit)
        }
        (Ok(mut exit), Err(error))
            if !input_required && error.public_code() != crate::PublicErrorCode::Cancelled =>
        {
            exit.input_complete = true;
            Ok(exit)
        }
        (Ok(_), Err(error)) => Err(error),
        (Err(error), Ok(())) => Err(error),
        (Err(operation), Err(close)) => Err(operation.with_source(close)),
    };
    match (execution, completion.cleanup) {
        (Ok(exit), Ok(())) => Ok(exit),
        (Err(error), Ok(())) => Err(error),
        (Ok(_), Err(cleanup)) => Err(cleanup),
        (Err(operation), Err(cleanup)) => Err(operation.with_source(cleanup)),
    }
}

#[async_trait]
pub trait OperationsCommandExecutor: Send + Sync + 'static {
    async fn execute(
        &self,
        target: CommandExecutionTarget,
        invocation: CommandInvocation,
        limits: CommandExecutionLimits,
        cancel: CancellationToken,
    ) -> AppResult<CommandExecutionResult>;

    async fn execute_with_input(
        &self,
        _target: CommandExecutionTarget,
        _invocation: CommandInvocation,
        _input: Vec<u8>,
        _limits: CommandExecutionLimits,
        _cancel: CancellationToken,
    ) -> AppResult<CommandExecutionResult> {
        Err(AppError::unsupported("The current command runner does not support stdin streams"))
    }

    async fn execute_stream(
        &self,
        target: CommandExecutionTarget,
        invocation: CommandInvocation,
        limits: CommandExecutionLimits,
        cancel: CancellationToken,
    ) -> AppResult<OperationsCommandStream>;

    fn reserve_container_stage_cleanup(
        &self,
        request: ContainerStageCleanupRequest,
    ) -> AppResult<Arc<dyn ContainerStageCleanupCapability>>;

    fn begin_shutdown(&self, deadline: tokio::time::Instant);

    async fn shutdown_until(&self, deadline: tokio::time::Instant) -> AppResult<()>;
}

#[derive(Clone)]
pub struct OperationsService {
    pub containers: ContainerRuntimeService,
    pub tmux: TmuxService,
    pub server_info: ServerInfoService,
    pub port_forwards: PortForwardService,
    command_executor: Arc<dyn OperationsCommandExecutor>,
}

impl OperationsService {
    pub fn new(
        commands: Arc<dyn OperationsCommandExecutor>,
        sessions: Arc<dyn SessionService>,
        connections: Arc<dyn RemoteConnectionService>,
        profiles: Arc<dyn ProfileRepository>,
        server_info_collector: Arc<dyn ServerInfoCollector>,
        forward_runtime: Arc<dyn PortForwardRuntime>,
    ) -> Self {
        let port_forwards = PortForwardService::new(forward_runtime);
        Self {
            containers: ContainerRuntimeService::new(commands.clone(), sessions.clone()),
            tmux: TmuxService::new(commands.clone(), sessions, connections, profiles),
            server_info: ServerInfoService::new(server_info_collector),
            port_forwards,
            command_executor: commands,
        }
    }

    pub fn with_port_forward_definition_repository(
        mut self,
        repository: Arc<dyn PortForwardDefinitionRepository>,
    ) -> Self {
        self.port_forwards = self.port_forwards.with_definition_repository(repository);
        self
    }

    pub fn with_local_host_service(
        mut self,
        hosts: crate::connections::management::HostManagementService,
    ) -> Self {
        self.tmux = self.tmux.with_local_host_service(hosts);
        self
    }

    pub async fn shutdown(&self, timeout: Duration) -> AppResult<()> {
        if timeout.is_zero() {
            return Err(AppError::invalid("The operations cleanup deadline must be greater than zero"));
        }
        self.shutdown_until(tokio::time::Instant::now() + timeout)
            .await
    }

    pub fn begin_shutdown(&self, deadline: tokio::time::Instant) {
        self.port_forwards.begin_shutdown(deadline);
        self.command_executor.begin_shutdown(deadline);
    }

    pub async fn shutdown_until(&self, deadline: tokio::time::Instant) -> AppResult<()> {
        self.begin_shutdown(deadline);
        let (forward_result, command_result, server_info_result) = tokio::join!(
            self.port_forwards.shutdown_until(deadline),
            self.command_executor.shutdown_until(deadline),
            self.server_info.shutdown_until(deadline),
        );
        let mut failures = Vec::new();
        if let Err(error) = forward_result {
            failures.push(("The port forward cleanup on exit failed", error));
        }
        if let Err(error) = command_result {
            failures.push(("The operations command cleanup on exit failed", error));
        }
        if let Err(error) = server_info_result {
            failures.push(("The system monitor cleanup on exit failed", error));
        }
        match failures.len() {
            0 => Ok(()),
            1 => Err(failures.pop().expect("single failure").1),
            _ => Err(AppError::infrastructure_with_source(
                "Cleaning up several operations modules on exit failed",
                OperationShutdownFailure { failures },
            )),
        }
    }
}

pub(crate) async fn execute_with_deadline(
    executor: &dyn OperationsCommandExecutor,
    target: CommandExecutionTarget,
    invocation: CommandInvocation,
    limits: CommandExecutionLimits,
    cancel: CancellationToken,
) -> AppResult<CommandExecutionResult> {
    if limits.timeout.is_zero() || limits.max_output_bytes == 0 {
        return Err(AppError::invalid("The operations command budget must be greater than zero"));
    }
    if cancel.is_cancelled() {
        return Err(AppError::cancelled("The operations command was cancelled"));
    }
    let operation_cancel = cancel.child_token();
    let mut execution =
        Box::pin(executor.execute(target, invocation, limits, operation_cancel.clone()));
    let deadline = tokio::time::Instant::now() + limits.timeout;
    tokio::select! {
        _ = cancel.cancelled() => {
            operation_cancel.cancel();
            match wait_for_command_cleanup(&mut execution).await {
                Ok(()) => Err(AppError::cancelled("The operations command was cancelled")),
                Err(cleanup_error) => Err(
                    AppError::cancelled("The operations command was cancelled").with_source(cleanup_error),
                ),
            }
        }
        _ = tokio::time::sleep_until(deadline) => {
            operation_cancel.cancel();
            match wait_for_command_cleanup(&mut execution).await {
                Ok(()) => Err(AppError::timeout("Operations command")),
                Err(cleanup_error) => {
                    Err(AppError::timeout("Operations command").with_source(cleanup_error))
                }
            }
        }
        result = &mut execution => result,
    }
}

async fn wait_for_command_cleanup<F, T>(execution: &mut F) -> AppResult<()>
where
    F: std::future::Future<Output = AppResult<T>> + Unpin,
{
    execution.await.map(|_| ())
}

#[derive(Debug)]
struct OperationShutdownFailure {
    failures: Vec<(&'static str, AppError)>,
}

impl fmt::Display for OperationShutdownFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, (label, error)) in self.failures.iter().enumerate() {
            if index > 0 {
                formatter.write_str("; ")?;
            }
            write!(formatter, "{label}: {}", error.public_message())?;
        }
        Ok(())
    }
}

impl Error for OperationShutdownFailure {}

pub(crate) fn runtime_program(runtime: ContainerRuntime) -> &'static str {
    match runtime {
        ContainerRuntime::Docker => "docker",
        ContainerRuntime::Podman => "podman",
    }
}
