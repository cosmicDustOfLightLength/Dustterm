//! Read-only context panel and its refreshing.

use std::{future::Future, sync::Arc, task::Poll};

use gpui_kit::{Context, EventEmitter, IntoElement, Render, Window};
use dustterm_application::{
    ApplicationTaskExecutor,
    sessions::{CommandBlockSnapshot, SessionService},
};
use dustterm_domain::identity::SessionId;
use tokio_util::sync::CancellationToken;

mod projection;
mod render;

pub use projection::{
    ContextArtifactCategory, ContextArtifactIndex, ContextArtifactIndexState,
    ContextArtifactSummary, ContextConnectionKind, ContextConnectionStatus,
    ContextDiagnosticSeverity, ContextDiagnosticSummary, ContextLocationConfidence,
    ContextLocationSource, ContextLocationSummary, ContextNavigationTarget, ContextPaneSummary,
    ContextProjectionStatus, ContextRuntimeSummary, ContextSourceStatus, ContextSourceSummary,
    ContextTabSummary, ContextTargetSummary,
};

pub(crate) use projection::{
    ContextTerminalLinkIndex, ContextWorkspaceProjection,
};

pub(crate) use projection::terminal_link_identity_matches;

use projection::command_block_artifact_index;

#[derive(Clone, Eq, PartialEq)]
pub(crate) enum ContextPanelEvent {
    Navigate(ContextNavigationTarget),
    OpenLink {
        identity: crate::terminal_canvas::TerminalLinkSnapshotIdentity,
        candidate_id: crate::terminal_canvas::TerminalLinkCandidateId,
    },
}

pub(crate) struct ContextPanel {
    sessions: Option<Arc<dyn SessionService>>,
    executor: ApplicationTaskExecutor,
    projection: ContextWorkspaceProjection,
    command_artifacts: ContextArtifactIndex,
    active: bool,
    artifact_session_id: Option<SessionId>,
    artifact_generation: u64,
    artifact_cancellation: Option<CancellationToken>,
    collapsed_sections: std::collections::BTreeSet<ContextSection>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum ContextSection {
    Target,
    Workspace,
    Location,
    Resources,
    Discoveries,
}

impl EventEmitter<ContextPanelEvent> for ContextPanel {}

impl Drop for ContextPanel {
    fn drop(&mut self) {
        self.cancel_artifact_watch();
    }
}

impl ContextPanel {
    pub(crate) fn new(executor: ApplicationTaskExecutor) -> Self {
        Self {
            sessions: None,
            executor,
            projection: ContextWorkspaceProjection::unavailable(),
            command_artifacts: ContextArtifactIndex::not_connected(),
            active: false,
            artifact_session_id: None,
            artifact_generation: 0,
            artifact_cancellation: None,
            collapsed_sections: Default::default(),
        }
    }

    pub(crate) fn with_sessions(mut self, sessions: Arc<dyn SessionService>) -> Self {
        self.sessions = Some(sessions);
        self.reset_command_artifacts();
        self
    }

    pub(crate) fn projection(&self) -> &ContextWorkspaceProjection {
        &self.projection
    }

    pub(crate) fn set_projection(
        &mut self,
        projection: ContextWorkspaceProjection,
        cx: &mut Context<Self>,
    ) {
        let previous_session_id = self.artifact_session_id.clone();
        let next_session_id = projection
            .active_pane
            .as_ref()
            .and_then(|pane| pane.session_id.clone());
        self.projection = projection;
        if previous_session_id != next_session_id {
            self.cancel_artifact_watch();
            self.artifact_session_id = next_session_id;
            self.reset_command_artifacts();
            if self.active {
                self.start_artifact_watch(cx);
            }
        }
        cx.notify();
    }

    pub(crate) fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            self.start_artifact_watch(cx);
        } else {
            self.cancel_artifact_watch();
            if self.artifact_session_id.is_some()
                && matches!(
                    &self.command_artifacts.state,
                    ContextArtifactIndexState::Available | ContextArtifactIndexState::Partial
                )
            {
                self.command_artifacts.state = ContextArtifactIndexState::Stale;
            }
            cx.notify();
        }
    }

    pub(crate) fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        self.start_artifact_watch(cx);
    }

    pub(super) fn toggle_section(&mut self, section: ContextSection, cx: &mut Context<Self>) {
        if !self.collapsed_sections.remove(&section) {
            self.collapsed_sections.insert(section);
        }
        cx.notify();
    }

    pub(super) fn section_collapsed(&self, section: ContextSection) -> bool {
        self.collapsed_sections.contains(&section)
    }

    fn reset_command_artifacts(&mut self) {
        self.command_artifacts = if self.sessions.is_none() {
            projection::ContextArtifactIndex::not_connected()
        } else if self.artifact_session_id.is_some() {
            projection::ContextArtifactIndex {
                state: ContextArtifactIndexState::Loading,
                entries: Vec::new(),
            }
        } else {
            projection::ContextArtifactIndex {
                state: ContextArtifactIndexState::Unavailable,
                entries: Vec::new(),
            }
        };
    }

    fn cancel_artifact_watch(&mut self) {
        self.artifact_generation = self.artifact_generation.wrapping_add(1).max(1);
        if let Some(cancellation) = self.artifact_cancellation.take() {
            cancellation.cancel();
        }
    }

    fn start_artifact_watch(&mut self, cx: &mut Context<Self>) {
        self.cancel_artifact_watch();
        if !self.active {
            return;
        }
        let (Some(sessions), Some(session_id)) = (
            self.sessions.clone(),
            self.projection
                .active_pane
                .as_ref()
                .and_then(|pane| pane.session_id.clone()),
        ) else {
            self.reset_command_artifacts();
            cx.notify();
            return;
        };

        self.artifact_session_id = Some(session_id.clone());
        self.reset_command_artifacts();
        self.artifact_generation = self.artifact_generation.wrapping_add(1).max(1);
        let generation = self.artifact_generation;
        let panel_cancellation = CancellationToken::new();
        self.artifact_cancellation = Some(panel_cancellation.clone());
        let executor = self.executor.clone();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let subscription_sessions = Arc::clone(&sessions);
            let subscription_session_id = session_id.clone();
            let mut subscription = match executor
                .run(move |_| async move {
                    subscription_sessions
                        .subscribe(subscription_session_id)
                        .await
                })
                .await
            {
                Ok(subscription) => subscription,
                Err(_) => {
                    this.update(cx, |panel, cx| {
                        panel.apply_artifact_error(generation, &session_id, cx);
                    })
                    .ok();
                    return;
                }
            };
            if panel_cancellation.is_cancelled() {
                return;
            }

            loop {
                let query_sessions = Arc::clone(&sessions);
                let query_session_id = session_id.clone();
                let query_panel_cancellation = panel_cancellation.clone();
                let result = executor
                    .run(move |executor_cancellation| async move {
                        let service_cancellation = CancellationToken::new();
                        let operation_cancellation = service_cancellation.clone();
                        let operation = query_sessions
                            .command_block_snapshot(query_session_id, &operation_cancellation);
                        await_with_cooperative_cancellation(
                            operation,
                            service_cancellation,
                            query_panel_cancellation,
                            executor_cancellation,
                        )
                        .await
                    })
                    .await;

                let should_continue = this
                    .update(cx, |panel, cx| {
                        if panel.artifact_generation != generation
                            || panel.artifact_session_id.as_ref() != Some(&session_id)
                            || !panel.active
                        {
                            return false;
                        }
                        match result {
                            Ok(snapshot) if snapshot.session_id.as_str() == session_id.as_str() => {
                                panel.apply_command_block_snapshot(snapshot, cx)
                            }
                            Ok(_) => panel.apply_artifact_error(generation, &session_id, cx),
                            Err(_) => panel.apply_artifact_error(generation, &session_id, cx),
                        }
                        panel.active && panel.artifact_generation == generation
                    })
                    .unwrap_or(false);
                if !should_continue {
                    break;
                }

                let should_read_again = loop {
                    match subscription.recv(&panel_cancellation).await {
                        Ok(Some(change))
                            if matches!(
                                change.kind,
                                dustterm_application::sessions::SessionChangeKind::Output
                                    | dustterm_application::sessions::SessionChangeKind::Lifecycle
                                    | dustterm_application::sessions::SessionChangeKind::Closed
                            ) =>
                        {
                            break true;
                        }
                        Ok(Some(_)) => continue,
                        Ok(None) | Err(_) => break false,
                    }
                };
                if !should_read_again {
                    break;
                }
            }
        })
        .detach();
    }

    fn apply_command_block_snapshot(
        &mut self,
        snapshot: CommandBlockSnapshot,
        cx: &mut Context<Self>,
    ) {
        self.command_artifacts = command_block_artifact_index(&snapshot);
        cx.notify();
    }

    fn apply_artifact_error(
        &mut self,
        generation: u64,
        session_id: &SessionId,
        cx: &mut Context<Self>,
    ) {
        if self.artifact_generation != generation
            || self.artifact_session_id.as_ref() != Some(session_id)
        {
            return;
        }
        self.command_artifacts = projection::ContextArtifactIndex {
            state: ContextArtifactIndexState::Unavailable,
            entries: Vec::new(),
        };
        cx.notify();
    }
}

impl Render for ContextPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_panel(window, cx)
    }
}

async fn await_with_cooperative_cancellation<T, F>(
    operation: F,
    service_cancellation: CancellationToken,
    panel_cancellation: CancellationToken,
    executor_cancellation: CancellationToken,
) -> T
where
    F: Future<Output = T> + Send,
{
    let mut operation = Box::pin(operation);
    let mut panel_cancelled = Box::pin(panel_cancellation.cancelled_owned());
    let mut executor_cancelled = Box::pin(executor_cancellation.cancelled_owned());
    let mut cancellation_sent = false;

    std::future::poll_fn(|context| {
        if let Poll::Ready(result) = operation.as_mut().poll(context) {
            return Poll::Ready(result);
        }
        if !cancellation_sent
            && (panel_cancelled.as_mut().poll(context).is_ready()
                || executor_cancelled.as_mut().poll(context).is_ready())
        {
            cancellation_sent = true;
            service_cancellation.cancel();
        }
        Poll::Pending
    })
    .await
}

#[cfg(test)]
#[path = "../../../tests/unit/context_projection.rs"]
mod tests;
