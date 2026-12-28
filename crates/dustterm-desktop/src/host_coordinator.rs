//! Coordinates quitting and the single instance, one step at a time.

use dustterm_application::{AppError, AppResult};
use dustterm_ui::QuitIntent;
use single_application::{PrimaryInstance, PrimaryInstanceShutdownHandle};
use tokio::{
    sync::{Mutex as AsyncMutex, mpsc, oneshot},
    task::JoinHandle,
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;

use crate::composition::DesktopComposition;
use crate::activation::{ActivationQueueSender, decode_message};

const HOST_QUEUE_CAPACITY: usize = 8;

#[derive(Clone, Debug)]
pub(crate) enum HostCommand {
    Quit {
        intent: QuitIntent,
        deadline: Instant,
    },
    Finalize {
        deadline: Instant,
    },
}

pub(crate) enum HostResponse {
    Quit {
        intent: QuitIntent,
        result: Result<(), String>,
    },
    Finalized(Result<(), String>),
}

struct HostRequest {
    command: HostCommand,
    completion: oneshot::Sender<HostResponse>,
}

#[derive(Clone)]
pub(crate) struct HostCoordinatorSender {
    sender: mpsc::Sender<HostRequest>,
}

pub(crate) struct HostCoordinator {
    sender: HostCoordinatorSender,
    task: JoinHandle<()>,
    composition: std::sync::Arc<AsyncMutex<DesktopComposition>>,
    listener: std::sync::Arc<AsyncMutex<PrimaryListener>>,
    finalize_receiver: Option<oneshot::Receiver<HostResponse>>,
    task_done: bool,
}

pub(crate) struct PrimaryListener {
    cancellation: CancellationToken,
    task: Option<JoinHandle<()>>,
    package_listener: Option<PrimaryInstanceShutdownHandle>,
}

impl HostCoordinator {
    pub(crate) fn start(
        handle: tokio::runtime::Handle,
        composition: std::sync::Arc<AsyncMutex<DesktopComposition>>,
        listener: PrimaryListener,
    ) -> Self {
        let (sender, receiver) = mpsc::channel(HOST_QUEUE_CAPACITY);
        let sender = HostCoordinatorSender { sender };
        let listener = std::sync::Arc::new(AsyncMutex::new(listener));
        let task = handle.spawn(run_host_coordinator(
            receiver,
            composition.clone(),
            listener.clone(),
        ));
        Self {
            sender,
            task,
            composition,
            listener,
            finalize_receiver: None,
            task_done: false,
        }
    }

    pub(crate) fn sender(&self) -> HostCoordinatorSender {
        self.sender.clone()
    }

    pub(crate) async fn finalize(&mut self, deadline: Instant) -> AppResult<()> {
        if !self.task_done && self.finalize_receiver.is_none() {
            tracing::info!(event = "HOST_FINALIZE_SUBMITTED");
            let (completion, receiver) = oneshot::channel();
            let request = HostRequest {
                command: HostCommand::Finalize { deadline },
                completion,
            };
            match timeout_at(deadline, self.sender.sender.send(request)).await {
                Ok(Ok(())) => self.finalize_receiver = Some(receiver),
                Ok(Err(_)) if self.task.is_finished() => {}
                Ok(Err(_)) => return Err(AppError::infrastructure("The desktop host coordinator stopped")),
                Err(_) => return Err(AppError::timeout("Wait for the host shutdown to enter the bounded queue")),
            }
        }

        let mut result = if let Some(receiver) = self.finalize_receiver.as_mut() {
            match timeout_at(deadline, receiver).await {
                Ok(Ok(HostResponse::Finalized(result))) => {
                    self.finalize_receiver = None;
                    result.map_err(|message| {
                        AppError::infrastructure_with_source(
                            "The final desktop host shutdown failed",
                            std::io::Error::other(message),
                        )
                    })
                }
                Ok(Ok(_)) => {
                    self.finalize_receiver = None;
                    Err(AppError::infrastructure("Host shutdown returned a result that does not match"))
                }
                Ok(Err(_)) => {
                    self.finalize_receiver = None;
                    Err(AppError::infrastructure("The desktop host returned no shutdown result"))
                }
                Err(_) => return Err(AppError::timeout("Wait for the desktop host shutdown receipt")),
            }
        } else {
            Err(AppError::infrastructure("The desktop host coordinator finished"))
        };

        if !self.task_done {
            match timeout_at(deadline, &mut self.task).await {
                Ok(Ok(())) => self.task_done = true,
                Ok(Err(join_error)) => {
                    self.task_done = true;
                    if result.is_ok() {
                        result = Err(AppError::infrastructure_with_source(
                            "The host coordinator ended unexpectedly",
                            join_error,
                        ));
                    }
                }
                Err(_) => return Err(AppError::timeout("Wait for the host coordinator to exit")),
            }
        }

        if result.is_err() {
            let mut composition = timeout_at(deadline, self.composition.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the desktop resource shutdown lock"))?;
            let cleanup = timeout_at(deadline, composition.shutdown_until(deadline))
                .await
                .map_err(|_| AppError::timeout("Retry the desktop resource shutdown"))?;
            let mut listener = timeout_at(deadline, self.listener.lock())
                .await
                .map_err(|_| AppError::timeout("Wait for the single-instance listener shutdown lock"))?;
            let listener_result = listener.stop_until(deadline).await;
            if cleanup.is_ok() && listener_result.is_ok() {
                return Ok(());
            }
        }
        result
    }
}

impl HostCoordinatorSender {
    pub(crate) async fn submit(&self, command: HostCommand) -> AppResult<HostResponse> {
        match &command {
            HostCommand::Quit { .. } => tracing::info!(event = "HOST_QUIT_SUBMITTED"),
            HostCommand::Finalize { .. } => tracing::info!(event = "HOST_FINALIZE_SUBMITTED"),
        }
        let (completion, receiver) = oneshot::channel();
        self.sender
            .send(HostRequest {
                command,
                completion,
            })
            .await
            .map_err(|_| {
                tracing::warn!(event = "HOST_COMMAND_SEND_FAILED", code = "infrastructure");
                AppError::infrastructure("The desktop host coordinator stopped")
            })?;
        receiver.await.map_err(|_| {
            tracing::warn!(event = "HOST_COMMAND_RECEIPT_LOST", code = "infrastructure");
            AppError::infrastructure("The desktop host coordinator returned no result")
        })
    }
}

impl PrimaryListener {
    pub(crate) fn new(
        activation_sender: ActivationQueueSender,
        runtime: tokio::runtime::Handle,
        primary: PrimaryInstance<String>,
    ) -> Self {
        let package_listener = primary.shutdown_handle();
        let cancellation = CancellationToken::new();
        let task = spawn_message_forwarder(
            &runtime,
            cancellation.clone(),
            primary,
            activation_sender,
        );
        Self {
            cancellation,
            task: Some(task),
            package_listener: Some(package_listener),
        }
    }

    async fn stop_until(&mut self, deadline: Instant) -> AppResult<()> {
        self.cancellation.cancel();
        let consumer_result = if let Some(task) = self.task.as_mut() {
            match timeout_at(deadline, task).await {
                Ok(Ok(())) => {
                    self.task = None;
                    Ok(())
                }
                Ok(Err(error)) => {
                    self.task = None;
                    Err(AppError::infrastructure_with_source(
                        "The primary instance message task ended unexpectedly",
                        error,
                    ))
                }
                Err(_) => Err(AppError::timeout("Wait for the primary instance message task to exit")),
            }
        } else {
            Ok(())
        };
        let package_result = if let Some(package_listener) = self.package_listener.as_ref() {
            match package_listener.shutdown_until(deadline).await {
                Ok(()) => {
                    self.package_listener = None;
                    Ok(())
                }
                Err(error) => Err(AppError::infrastructure_with_source(
                    "Close the single-instance socket listener",
                    error,
                )),
            }
        } else {
            Ok(())
        };

        match (consumer_result, package_result) {
            (Err(error), _) => Err(error),
            (Ok(()), Err(error)) => Err(error),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
}

fn spawn_message_forwarder(
    runtime: &tokio::runtime::Handle,
    cancellation: CancellationToken,
    primary: PrimaryInstance<String>,
    activation_sender: ActivationQueueSender,
) -> JoinHandle<()> {
    runtime.spawn(async move {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => {},
            _ = forward_primary_messages(primary, activation_sender) => {},
        }
    })
}

async fn forward_primary_messages(
    mut primary: PrimaryInstance<String>,
    queue: ActivationQueueSender,
) {
    while let Some(wire) = primary.recv().await {
        let request = match decode_message(&wire) {
            Ok(request) => request,
            Err(_) => {
                tracing::warn!(event = "SINGLE_INSTANCE_MESSAGE_INVALID");
                continue;
            }
        };
        if queue.submit(request).await.is_err() {
            tracing::warn!(event = "ACTIVATION_QUEUE_STOPPED");
            break;
        }
    }
}

async fn run_host_coordinator(
    mut receiver: mpsc::Receiver<HostRequest>,
    composition: std::sync::Arc<AsyncMutex<DesktopComposition>>,
    listener: std::sync::Arc<AsyncMutex<PrimaryListener>>,
) {
    let mut quiesced = false;
    let mut quit_failed = false;
    while let Some(request) = receiver.recv().await {
        match request.command {
            HostCommand::Quit { intent, deadline } => {
                tracing::info!(event = "HOST_QUIT_BEGIN");
                let stopped = ensure_quiesced(&composition, &mut quiesced, deadline).await;
                let stopped = allow_exit_after_retry(stopped, &mut quit_failed, &mut quiesced);
                let result = match stopped {
                    Ok(()) => stop_listener_until(&listener, deadline)
                        .await
                        .map_err(|error| error.public_message().to_owned()),
                    Err(error) => Err(error.public_message().to_owned()),
                };
                let shutdown_complete = result.is_ok();
                if shutdown_complete {
                    tracing::info!(event = "HOST_QUIT_COMPLETE");
                } else {
                    tracing::warn!(event = "HOST_QUIT_FAILED");
                }
                if request
                    .completion
                    .send(HostResponse::Quit { intent, result })
                    .is_ok()
                {
                    tracing::info!(event = "HOST_QUIT_RECEIPT_SENT");
                }
            }
            HostCommand::Finalize { deadline } => {
                tracing::info!(event = "HOST_FINALIZE_BEGIN");
                let shutdown = ensure_quiesced(&composition, &mut quiesced, deadline)
                    .await
                    .map_err(|error| error.public_message().to_owned());
                let listener_result = stop_listener_until(&listener, deadline)
                    .await
                    .map_err(|error| error.public_message().to_owned());
                let result = shutdown.and(listener_result);
                if result.is_ok() {
                    tracing::info!(event = "HOST_FINALIZE_COMPLETE");
                } else {
                    tracing::warn!(event = "HOST_FINALIZE_FAILED");
                }
                let _ = request.completion.send(HostResponse::Finalized(result));
                return;
            }
        }
    }
}

/// The first failure is shown, because something may still be saving. When the user asks again,
/// the program closes: one stuck terminal must not keep it open for ever.
fn allow_exit_after_retry(
    stopped: AppResult<()>,
    quit_failed: &mut bool,
    quiesced: &mut bool,
) -> AppResult<()> {
    let Err(error) = stopped else {
        return Ok(());
    };
    if !std::mem::replace(quit_failed, true) {
        return Err(error);
    }
    tracing::warn!(event = "HOST_QUIT_FORCED", code = error.public_code().as_str());
    *quiesced = true;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/support/host_coordinator_unit.rs"]
mod tests;

async fn ensure_quiesced(
    composition: &std::sync::Arc<AsyncMutex<DesktopComposition>>,
    quiesced: &mut bool,
    deadline: Instant,
) -> AppResult<()> {
    if *quiesced {
        return Ok(());
    }
    tracing::info!(event = "HOST_COMPOSITION_STOP_BEGIN");
    let result: AppResult<()> = async {
        let mut composition = timeout_at(deadline, composition.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the desktop resource shutdown lock"))?;
        composition.shutdown_until(deadline).await?;
        *quiesced = true;
        Ok(())
    }
    .await;
    match &result {
        Ok(()) => tracing::info!(event = "HOST_COMPOSITION_STOP_COMPLETE"),
        Err(error) => tracing::warn!(
            event = "HOST_COMPOSITION_STOP_FAILED",
            code = error.public_code().as_str()
        ),
    }
    result
}

async fn stop_listener_until(
    listener: &std::sync::Arc<AsyncMutex<PrimaryListener>>,
    deadline: Instant,
) -> AppResult<()> {
    tracing::info!(event = "HOST_LISTENER_STOP_BEGIN");
    let result: AppResult<()> = async {
        let mut listener = timeout_at(deadline, listener.lock())
            .await
            .map_err(|_| AppError::timeout("Wait for the single-instance listener shutdown lock"))?;
        listener.stop_until(deadline).await
    }
    .await;
    match &result {
        Ok(()) => tracing::info!(event = "HOST_LISTENER_STOP_COMPLETE"),
        Err(error) => tracing::warn!(
            event = "HOST_LISTENER_STOP_FAILED",
            code = error.public_code().as_str()
        ),
    }
    result
}
