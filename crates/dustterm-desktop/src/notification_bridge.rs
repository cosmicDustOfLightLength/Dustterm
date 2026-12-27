//! Turns the end of a transfer into a system notification.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use dustterm_application::{
    AppError, AppResult,
    connections::management::HostManagementService,
    platform::{DesktopNotificationEvent, DesktopNotificationService, WindowVisibility},
    sessions::{SessionService, TerminalHostSignal},
    transfers::{TransferQueueSubscription, TransferService},
};
use dustterm_domain::{
    files::{FileEndpoint, TransferStatus, TransferSummary},
    identity::{HostId, TransferId},
};
use tokio::{
    runtime::Handle,
    task::JoinHandle,
    time::{Instant, timeout_at},
};
use tokio_util::sync::CancellationToken;

pub(crate) struct NotificationBridge {
    cancellation: CancellationToken,
    worker: Option<JoinHandle<()>>,
}

impl NotificationBridge {
    pub(crate) async fn start(
        runtime: Handle,
        transfers: TransferService,
        hosts: HostManagementService,
        sessions: Arc<dyn SessionService>,
        notifications: Arc<DesktopNotificationService>,
    ) -> Self {
        let subscription = transfers.subscribe();
        let host_signals = sessions.subscribe_host_signals();
        let cancellation = CancellationToken::new();
        let worker_cancellation = cancellation.clone();
        let worker = runtime.spawn(run_notification_bridge(
            NotificationBridgeServices {
                transfers,
                hosts,
                sessions,
                notifications,
            },
            subscription,
            host_signals,
            worker_cancellation,
        ));
        Self {
            cancellation,
            worker: Some(worker),
        }
    }

    pub(crate) fn begin_shutdown(&self) {
        self.cancellation.cancel();
    }

    pub(crate) async fn shutdown_until(&mut self, deadline: Instant) -> AppResult<()> {
        self.begin_shutdown();
        let Some(worker) = self.worker.as_mut() else {
            return Ok(());
        };
        match timeout_at(deadline, worker).await {
            Ok(Ok(())) => {
                self.worker.take();
                Ok(())
            }
            Ok(Err(error)) => {
                self.worker.take();
                Err(AppError::infrastructure_with_source(
                    "The system notification bridge task ended unexpectedly",
                    error,
                ))
            }
            Err(_) => Err(AppError::timeout("Wait for the system notification bridge to close")),
        }
    }
}

struct NotificationBridgeServices {
    transfers: TransferService,
    hosts: HostManagementService,
    sessions: Arc<dyn SessionService>,
    notifications: Arc<DesktopNotificationService>,
}

async fn run_notification_bridge(
    services: NotificationBridgeServices,
    mut subscription: TransferQueueSubscription,
    mut host_signals: tokio::sync::broadcast::Receiver<TerminalHostSignal>,
    cancellation: CancellationToken,
) {
    let NotificationBridgeServices {
        transfers,
        hosts,
        sessions,
        notifications,
    } = services;
    let mut active_since = HashMap::<TransferId, Instant>::new();
    let mut handled = HashSet::<TransferId>::new();
    let initial = transfers.list().await;
    let now = Instant::now();
    for summary in &initial {
        if is_terminal(summary.status) {
            handled.insert(summary.id.clone());
        } else {
            active_since.insert(summary.id.clone(), now);
        }
    }

    let mut transfer_subscription_open = true;
    let mut host_subscription_open = true;
    loop {
        if cancellation.is_cancelled() {
            return;
        }
        tokio::select! {
            _ = cancellation.cancelled() => return,
            wake = subscription.recv(cancellation.child_token()), if transfer_subscription_open => {
                if wake.is_none() {
                    transfer_subscription_open = false;
                    continue;
                }
                deliver_transfer_notifications(
                    &transfers,
                    &hosts,
                    &notifications,
                    &mut active_since,
                    &mut handled,
                    &cancellation,
                ).await;
            }
            signal = host_signals.recv(), if host_subscription_open => {
                match signal {
                    Ok(signal) => {
                        if matches!(&signal, TerminalHostSignal::ClipboardWrite { .. }) {
                            continue;
                        }
                        let (session_id, _) = signal.session_identity();
                        let current = tokio::select! {
                            biased;
                            _ = cancellation.cancelled() => return,
                            result = sessions.terminal_command_context(session_id.clone()) => result,
                        };
                        match current {
                            Ok(context) if signal.matches_session_context(&context) => {
                                deliver_terminal_notification(&notifications, signal, &cancellation).await;
                            }
                            Ok(_) => {}
                            Err(error) => tracing::warn!(
                                event = "TERMINAL_NOTIFICATION_GENERATION_UNAVAILABLE",
                                code = error.public_code().as_str()
                            ),
                        }
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(count)) => {
                        tracing::warn!(event = "TERMINAL_HOST_SIGNALS_LAGGED", skipped = count);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => host_subscription_open = false,
                }
            }
        }
    }
}

async fn deliver_terminal_notification(
    notifications: &DesktopNotificationService,
    signal: TerminalHostSignal,
    cancellation: &CancellationToken,
) {
    let event = match signal {
        TerminalHostSignal::DesktopNotification {
            session_id,
            title,
            body,
            ..
        } => DesktopNotificationEvent::TerminalNotification {
            session_id,
            title,
            body,
        },
        TerminalHostSignal::CommandCompleted {
            session_id,
            exit_code,
            duration_ms,
            ..
        } => DesktopNotificationEvent::TerminalCommandCompleted {
            session_id,
            exit_code,
            duration_ms,
        },
        TerminalHostSignal::Bell { session_id, .. } => {
            DesktopNotificationEvent::TerminalBell { session_id }
        }
        TerminalHostSignal::ClipboardWrite { .. } => return,
    };
    let visibility = match notifications.window_visibility() {
        Ok(visibility) => visibility,
        Err(error) => {
            tracing::warn!(
                event = "WINDOW_VISIBILITY_UNAVAILABLE",
                code = error.public_code().as_str()
            );
            return;
        }
    };
    if cancellation.is_cancelled() {
        return;
    }
    if let Err(error) = notifications.notify(event, visibility).await {
        tracing::warn!(
            event = "TERMINAL_NOTIFICATION_FAILED",
            code = error.public_code().as_str()
        );
    }
}

async fn deliver_transfer_notifications(
    transfers: &TransferService,
    hosts: &HostManagementService,
    notifications: &Arc<DesktopNotificationService>,
    active_since: &mut HashMap<TransferId, Instant>,
    handled: &mut HashSet<TransferId>,
    cancellation: &CancellationToken,
) {
    let summaries = transfers.list().await;
    let current_ids = summaries
        .iter()
        .map(|summary| summary.id.clone())
        .collect::<HashSet<_>>();
    active_since.retain(|id, _| current_ids.contains(id));
    handled.retain(|id| current_ids.contains(id));
    let observed_at = Instant::now();

    for summary in summaries {
        if cancellation.is_cancelled() {
            return;
        }
        if !is_terminal(summary.status) {
            active_since
                .entry(summary.id.clone())
                .or_insert(observed_at);
            continue;
        }
        if summary.cleanup_pending || !handled.insert(summary.id.clone()) {
            continue;
        }

        let Some(host_ids) = sftp_host_ids(&summary) else {
            active_since.remove(&summary.id);
            continue;
        };
        let duration = active_since
            .remove(&summary.id)
            .map(|started| observed_at.saturating_duration_since(started))
            .unwrap_or(Duration::ZERO);
        let host_label = resolve_host_label(hosts, &host_ids).await;
        if cancellation.is_cancelled() {
            return;
        }
        let Some(event) = notification_for(&summary, duration, host_label) else {
            continue;
        };
        let visibility = match notifications.window_visibility() {
            Ok(visibility) => visibility,
            Err(error) => {
                tracing::warn!(
                    event = "WINDOW_VISIBILITY_UNAVAILABLE",
                    code = error.public_code().as_str()
                );
                WindowVisibility::Foreground
            }
        };
        if cancellation.is_cancelled() {
            return;
        }
        if let Err(error) = notifications.notify(event, visibility).await {
            tracing::warn!(
                event = "SFTP_TRANSFER_NOTIFICATION_FAILED",
                code = error.public_code().as_str()
            );
        }
    }
}

fn is_terminal(status: TransferStatus) -> bool {
    matches!(
        status,
        TransferStatus::Succeeded
            | TransferStatus::Skipped
            | TransferStatus::Unchanged
            | TransferStatus::Failed
            | TransferStatus::Cancelled
    )
}

fn sftp_host_ids(summary: &TransferSummary) -> Option<Vec<HostId>> {
    let mut host_ids = Vec::with_capacity(2);
    for endpoint in [&summary.request.source, &summary.request.destination] {
        match endpoint {
            FileEndpoint::Remote { host_id, .. } => {
                if !host_ids.contains(host_id) {
                    host_ids.push(host_id.clone());
                }
            }
            FileEndpoint::Container { .. } => return None,
            FileEndpoint::Local { .. } => {}
        }
    }
    (!host_ids.is_empty()).then_some(host_ids)
}

async fn resolve_host_label(hosts: &HostManagementService, host_ids: &[HostId]) -> Option<String> {
    let mut labels = Vec::with_capacity(host_ids.len());
    for host_id in host_ids {
        match hosts.load_host(host_id).await {
            Ok(Some(host)) if !host.name.trim().is_empty() => labels.push(host.name),
            Ok(Some(_)) | Ok(None) => {}
            Err(error) => tracing::warn!(
                event = "SFTP_NOTIFICATION_HOST_LABEL_FAILED",
                code = error.public_code().as_str()
            ),
        }
    }
    (!labels.is_empty()).then(|| labels.join(" → "))
}

fn notification_for(
    summary: &TransferSummary,
    duration: Duration,
    host_label: Option<String>,
) -> Option<DesktopNotificationEvent> {
    match summary.status {
        TransferStatus::Succeeded => Some(DesktopNotificationEvent::SftpBatchCompleted {
            host_label,
            total_count: 1,
            succeeded_count: Some(1),
            failed_count: Some(0),
            duration,
            importance: None,
        }),
        TransferStatus::Failed => Some(DesktopNotificationEvent::SftpTransferFailed {
            host_label,
            failed_count: 1,
            importance: None,
        }),
        TransferStatus::Queued
        | TransferStatus::Connecting
        | TransferStatus::Transferring
        | TransferStatus::WaitingForRecovery
        | TransferStatus::Committing
        | TransferStatus::Cancelling
        | TransferStatus::Skipped
        | TransferStatus::Unchanged
        | TransferStatus::Cancelled => None,
    }
}

#[cfg(test)]
#[path = "../tests/support/terminal_host_notification_unit.rs"]
mod terminal_bridge_tests;

#[cfg(test)]
#[path = "../tests/support/notification_bridge_unit.rs"]
mod tests;
