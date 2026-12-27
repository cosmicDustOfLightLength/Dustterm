//! Hands futures started by GPUI to the only Tokio runtime of the program.

use std::{
    future::Future,
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    runtime::Handle,
    sync::{oneshot, watch},
    time::{Instant, timeout_at},
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{AppError, AppResult};

pub async fn await_until<T>(
    deadline: std::time::Instant,
    operation: &'static str,
    future: impl Future<Output = AppResult<T>>,
) -> AppResult<T> {
    if std::time::Instant::now() >= deadline {
        return Err(AppError::Timeout { operation });
    }
    timeout_at(Instant::from_std(deadline), future)
        .await
        .map_err(|_| AppError::Timeout { operation })?
}

#[derive(Clone)]
pub struct ApplicationTaskExecutor {
    runtime: Handle,
    supervisor: Arc<TaskSupervisor>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ApplicationTaskSnapshot {
    pub accepting: bool,
    pub active_tasks: usize,
}

struct TaskSupervisor {
    lifecycle: Arc<Mutex<ApplicationTaskSnapshot>>,
    updates: watch::Sender<ApplicationTaskSnapshot>,
    cancellation: CancellationToken,
    tasks: TaskTracker,
}

struct CancelOnDrop {
    cancellation: CancellationToken,
    armed: bool,
}

impl ApplicationTaskExecutor {
    pub fn new(runtime: Handle) -> Self {
        let initial_snapshot = ApplicationTaskSnapshot {
            accepting: true,
            active_tasks: 0,
        };
        let (updates, _) = watch::channel(initial_snapshot);
        Self {
            runtime,
            supervisor: Arc::new(TaskSupervisor {
                lifecycle: Arc::new(Mutex::new(initial_snapshot)),
                updates,
                cancellation: CancellationToken::new(),
                tasks: TaskTracker::new(),
            }),
        }
    }

    pub fn subscribe_state(&self) -> watch::Receiver<ApplicationTaskSnapshot> {
        self.supervisor.updates.subscribe()
    }

    pub async fn run<T, Build, Fut>(&self, build: Build) -> AppResult<T>
    where
        T: Send + 'static,
        Build: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = AppResult<T>> + Send + 'static,
    {
        self.run_inner(None, build).await
    }

    pub async fn run_cancellable<T, Build, Fut>(
        &self,
        caller_cancellation: CancellationToken,
        build: Build,
    ) -> AppResult<T>
    where
        T: Send + 'static,
        Build: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = AppResult<T>> + Send + 'static,
    {
        self.run_inner(Some(caller_cancellation), build).await
    }

    async fn run_inner<T, Build, Fut>(
        &self,
        caller_cancellation: Option<CancellationToken>,
        build: Build,
    ) -> AppResult<T>
    where
        T: Send + 'static,
        Build: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = AppResult<T>> + Send + 'static,
    {
        let cancellation = self.supervisor.cancellation.child_token();
        let task_cancellation = cancellation.clone();
        let (result_sender, result_receiver) = oneshot::channel();
        let task = async move {
            if caller_cancellation
                .as_ref()
                .is_some_and(|cancellation| cancellation.is_cancelled())
            {
                task_cancellation.cancel();
            }
            let operation = build(task_cancellation.clone());
            let result = if let Some(caller_cancellation) = caller_cancellation {
                tokio::pin!(operation);
                tokio::select! {
                    biased;
                    _ = caller_cancellation.cancelled() => {
                        task_cancellation.cancel();
                        operation.await
                    },
                    result = &mut operation => result,
                }
            } else {
                operation.await
            };
            let _ = result_sender.send(result);
        };

        self.supervisor.spawn(&self.runtime, task)?;
        let mut cancel_on_drop = CancelOnDrop::new(cancellation);
        let result = result_receiver
            .await
            .map_err(|_| AppError::outcome_unknown("The background task ended without returning a result"))?;
        cancel_on_drop.disarm();
        result
    }

    pub fn begin_shutdown(&self) -> AppResult<()> {
        let close_result = self.supervisor.close_intake();
        self.supervisor.cancellation.cancel();
        self.supervisor.tasks.close();
        close_result
    }

    pub async fn shutdown_until(&self, deadline: Instant) -> AppResult<()> {
        let close_result = self.begin_shutdown();
        let wait_result = timeout_at(deadline, self.supervisor.tasks.wait())
            .await
            .map_err(|_| AppError::timeout("Background task shutdown"));
        close_result?;
        wait_result
    }

    pub async fn shutdown(&self) -> AppResult<()> {
        self.shutdown_until(Instant::now() + Duration::from_secs(5))
            .await
    }
}

impl TaskSupervisor {
    fn spawn<F>(&self, runtime: &Handle, task: F) -> AppResult<()>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .map_err(|_| AppError::infrastructure("The background task supervisor lock is unavailable"))?;
        if !lifecycle.accepting {
            return Err(AppError::cancelled("The application is closing; new background tasks are refused"));
        }
        lifecycle.active_tasks = lifecycle
            .active_tasks
            .checked_add(1)
            .ok_or_else(|| AppError::infrastructure("The background task counter is exhausted"))?;
        self.updates.send_replace(*lifecycle);

        let completion = TaskCompletion {
            lifecycle: Arc::clone(&self.lifecycle),
            updates: self.updates.clone(),
        };
        let tracked = self.tasks.track_future(async move {
            let _completion = completion;
            task.await;
        });
        drop(lifecycle);
        drop(runtime.spawn(tracked));
        Ok(())
    }

    fn close_intake(&self) -> AppResult<()> {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        lifecycle.accepting = false;
        self.updates.send_replace(*lifecycle);
        Ok(())
    }
}

struct TaskCompletion {
    lifecycle: Arc<Mutex<ApplicationTaskSnapshot>>,
    updates: watch::Sender<ApplicationTaskSnapshot>,
}

impl Drop for TaskCompletion {
    fn drop(&mut self) {
        let mut lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        lifecycle.active_tasks = lifecycle.active_tasks.saturating_sub(1);
        self.updates.send_replace(*lifecycle);
    }
}

impl CancelOnDrop {
    fn new(cancellation: CancellationToken) -> Self {
        Self {
            cancellation,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.cancellation.cancel();
        }
    }
}
