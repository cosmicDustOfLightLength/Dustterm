//! Buttons of the server tools; answers for an old target are ignored.

use gpui_kit::Context;
use dustterm_application::{
    AppError, PublicErrorCode,
    operations::{
        ContainerLogs, ManagedPortForwardSnapshot, PortForwardDefinition, ServerInfoQuery,
        ServerInfoTier, TmuxCapability, TmuxCreateRequest,
    },
};
use dustterm_domain::files::{FileEndpoint, RemotePath};
use dustterm_domain::identity::HostId;
use dustterm_domain::operations::{
    ComposeAction, ComposeProjectTarget, ContainerListQuery, ContainerRuntime, ContainerTarget,
    ForwardState, PortForwardConfig, ServerInfoSnapshot, ServerInfoTarget, TmuxMutationReceipt,
    TmuxTarget,
};
use tokio_util::sync::CancellationToken;

use super::{
    ContainerPanelContext, ContainerReadKind, OperationsEvent, OperationsSection, OperationsView,
    TmuxDetailState,
    container_mutation::{ContainerOperation, ContainerOperationOutcome},
    container_panel::ContainerPanelActionTicket,
    forms::{ForwardFormTransition, container_command, forward_config, next_forward_form_open},
    state::{
        ContainerMutationRequest, LoadTicket, TmuxKilledDetailGuard, TmuxMutationIdentity,
        run_cancellable_request, run_section_request,
    },
};

use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct ServerMonitorTierRequest {
    ticket: LoadTicket,
    target: ServerInfoTarget,
    tier: ServerInfoTier,
    operations: std::sync::Arc<dustterm_application::operations::OperationsService>,
    executor: dustterm_application::ApplicationTaskExecutor,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ForwardFormIdentity {
    host_id: HostId,
    edit_expected: Option<PortForwardDefinition>,
    transient_id: Option<String>,
}

fn forward_save_error_is_relevant(
    original_form_matches: bool,
    another_form_open: bool,
    original_target_active: bool,
) -> bool {
    original_form_matches || (!another_form_open && original_target_active)
}

fn report_forward_save_error_immediately(code: PublicErrorCode) -> bool {
    code != PublicErrorCode::OutcomeUnknown
}

impl OperationsView {
    fn notify_forward_error(&self, message: String, generation: u64, cx: &mut Context<Self>) {
        if self.active && self.target_generation == generation {
            cx.emit(OperationsEvent::ForwardError { message });
        }
    }

    fn forward_form_identity(&self) -> Option<ForwardFormIdentity> {
        if !self.is_forward_form_open() {
            return None;
        }
        Some(ForwardFormIdentity {
            host_id: self.forward_form_host_id()?,
            edit_expected: self.forward_edit_expected.clone(),
            transient_id: self.forward_edit_transient_id.clone(),
        })
    }

    fn notify_forward_save_error(
        &self,
        message: String,
        generation: u64,
        original_form_matches: bool,
        cx: &mut Context<Self>,
    ) {
        if forward_save_error_is_relevant(
            original_form_matches,
            self.is_forward_form_open(),
            self.active && self.target_generation == generation,
        ) {
            cx.emit(OperationsEvent::ForwardError { message });
        }
    }
    fn begin_operation_mutation(&mut self) -> CancellationToken {
        self.status = None;
        self.status_is_success = false;
        let cancellation = CancellationToken::new();
        self.mutation_cancellation = Some(cancellation.clone());
        cancellation
    }

    fn finish_operation_mutation(&mut self) {
        self.mutation_cancellation = None;
        self.busy = false;
    }

    fn set_forward_success_notice(&mut self, _message: String) {
        self.status = None;
        self.status_is_success = false;
    }

    pub(super) fn cancel_operation_mutation(&mut self, cx: &mut Context<Self>) {
        let Some(cancellation) = self.mutation_cancellation.as_ref() else {
            return;
        };
        cancellation.cancel();
        self.status = Some(
            crate::locale::text(
                "Cancellation requested; waiting for the command result to confirm its state.",
            )
            .to_string(),
        );
        self.status_is_success = false;
        cx.notify();
    }

    pub(super) fn start_server_monitor(&mut self, cx: &mut Context<Self>) {
        if self.server_monitor_started || !self.active || !self.server_section_visible() {
            return;
        }
        self.server_monitor_started = true;
        let cancellation = self.server_monitor_cancellation.clone();
        cx.spawn(async move |this, cx| {
            let mut observed_revision = None;
            let mut observed_generation = None;
            let mut observed_immediate_revision = None;
            let mut observed_manual_refresh_revision = None;
            let mut observed_panel_active = false;
            let mut observed_section_visible = false;
            let mut last_sampled: Option<Instant> = None;
            loop {
                let Some(configuration) = this
                    .update(cx, |view, _| view.server_monitor_configuration())
                    .ok()
                else {
                    break;
                };
                if cancellation.is_cancelled() {
                    break;
                }
                if configuration.manual_refresh_revision != 0
                    && observed_manual_refresh_revision
                        != Some(configuration.manual_refresh_revision)
                {
                    observed_manual_refresh_revision = Some(configuration.manual_refresh_revision);
                    observed_revision = Some(configuration.revision);
                    observed_generation = Some(configuration.server_generation);
                    observed_immediate_revision = Some(configuration.immediate_revision);
                    observed_panel_active = configuration.panel_active;
                    observed_section_visible = configuration.server_section_visible;
                    last_sampled = Some(Instant::now());
                } else if observed_revision != Some(configuration.revision) {
                    observed_revision = Some(configuration.revision);
                    if last_sampled.is_some() {
                        last_sampled = Some(Instant::now());
                    }
                }
                let immediate = server_sample_is_immediate(
                    &configuration,
                    observed_generation,
                    observed_immediate_revision,
                    observed_panel_active,
                    observed_section_visible,
                    last_sampled,
                );
                let interval = configuration
                    .interval
                    .period(configuration.panel_active)
                    .and_then(|base| {
                        server_monitor_backoff_delay(base, configuration.consecutive_failures)
                    });
                let due = immediate
                    || interval.is_some_and(|interval| {
                        last_sampled.map_or(configuration.panel_active, |sampled| {
                            sampled.elapsed() >= interval
                        })
                    });

                if due && configuration.server_section_visible {
                    let tiers = this
                        .update(cx, |view, _| {
                            view.server_monitor_tiers(
                                configuration.server_generation,
                                configuration.revision,
                            )
                        })
                        .ok()
                        .flatten();
                    if let Some(tiers) = tiers {
                        for tier in tiers {
                            let request = this
                                .update(cx, |view, _| {
                                    view.begin_server_monitor_tier(
                                        configuration.server_generation,
                                        configuration.revision,
                                        tier,
                                    )
                                })
                                .ok()
                                .flatten();
                            let Some(request) = request else {
                                break;
                            };
                            let ticket = request.ticket.clone();
                            let result = run_server_tier_request(request).await;
                            let continue_sampling = matches!(&result, Ok(Some(_)));
                            let _ = this.update(cx, |view, cx| {
                                view.apply_server_tier_result(ticket, result, cx);
                            });
                            if !continue_sampling {
                                break;
                            }
                        }
                    }
                    observed_generation = Some(configuration.server_generation);
                    observed_immediate_revision = Some(configuration.immediate_revision);
                    observed_panel_active = configuration.panel_active;
                    observed_section_visible = configuration.server_section_visible;
                    last_sampled = Some(Instant::now());
                    continue;
                }

                observed_generation = Some(configuration.server_generation);
                observed_immediate_revision = Some(configuration.immediate_revision);
                observed_panel_active = configuration.panel_active;
                observed_section_visible = configuration.server_section_visible;
                let wait = if !configuration.server_section_visible || interval.is_none() {
                    Duration::from_secs(24 * 60 * 60)
                } else {
                    interval
                        .unwrap_or(Duration::from_secs(24 * 60 * 60))
                        .saturating_sub(
                            last_sampled
                                .map(|sampled| sampled.elapsed())
                                .unwrap_or(Duration::ZERO),
                        )
                };
                let wake = configuration.wake.clone();
                let timer = cx.background_executor().timer(wait);
                match cancellation
                    .run_until_cancelled(wake.run_until_cancelled(timer))
                    .await
                {
                    None => break,
                    Some(None) => continue,
                    Some(Some(())) => {}
                }
            }
        })
        .detach();
    }

    fn server_monitor_tiers(&self, generation: u64, revision: u64) -> Option<Vec<ServerInfoTier>> {
        if self.server_monitor_revision != revision
            || !self.server_section_visible()
            || self.server_generation != generation
            || self.server.is_loading()
        {
            return None;
        }
        Some(plan_server_monitor_tiers(self.server.data(), unix_now_ms()))
    }

    fn begin_server_monitor_tier(
        &mut self,
        generation: u64,
        revision: u64,
        tier: ServerInfoTier,
    ) -> Option<ServerMonitorTierRequest> {
        if self.server_monitor_revision != revision
            || !self.server_section_visible()
            || self.server_generation != generation
            || self.server.is_loading()
        {
            return None;
        }
        Some(ServerMonitorTierRequest {
            ticket: self.server.begin_background(generation),
            target: self.server_info_target.clone(),
            tier,
            operations: self.operations.clone(),
            executor: self.executor.clone(),
        })
    }

    fn apply_server_tier_result(
        &mut self,
        ticket: LoadTicket,
        result: dustterm_application::AppResult<Option<ServerInfoSnapshot>>,
        cx: &mut Context<Self>,
    ) {
        if self.server_generation != ticket.target_generation || !self.server.is_current(&ticket) {
            return;
        }
        match result {
            Ok(Some(snapshot)) => {
                let merged = merge_server_info_snapshot(self.server.data().cloned(), snapshot);
                if !self
                    .server_history
                    .complete_if_current(&mut self.server, &ticket, merged)
                {
                    return;
                }
                self.server_consecutive_failures = 0;
                self.complete_fixed_data_entrance(OperationsSection::ServerInfo, cx);
            }
            Ok(None) => {
                self.server.cancel(&ticket);
            }
            Err(error) => {
                self.server_consecutive_failures = next_server_monitor_failure_count(
                    self.server_consecutive_failures,
                    error.public_code(),
                );
                self.server
                    .complete(&ticket, Err(crate::locale::static_text(error.public_message()).to_owned()));
            }
        }
        cx.notify();
    }

    pub(super) fn load_server(&mut self, cx: &mut Context<Self>) {
        if !self.active || !self.server_section_visible() {
            return;
        }
        let ticket = self.server.begin(self.server_generation);
        let cancel_request = ticket.cancellation.clone();
        let generation = self.server_generation;
        let target = self.server_info_target.clone();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = run_section_request(executor, cancel_request, move |cancel| async move {
                operations.server_info.invalidate(&target).await;
                operations
                    .server_info
                    .snapshot(
                        ServerInfoQuery {
                            target,
                            tier: ServerInfoTier::Full,
                        },
                        cancel,
                    )
                    .await
            })
            .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    if view.server_generation != generation || !view.server.is_current(&ticket) {
                        return;
                    }
                    match result {
                        Ok(Some(snapshot)) => {
                            if !view.server_history.complete_if_current(
                                &mut view.server,
                                &ticket,
                                snapshot,
                            ) {
                                return;
                            }
                            view.server_consecutive_failures = 0;
                            view.notify_server_manual_refresh_completed();
                            view.complete_fixed_data_entrance(OperationsSection::ServerInfo, cx);
                        }
                        Ok(None) => {
                            view.server.cancel(&ticket);
                            cx.notify();
                            return;
                        }
                        Err(error) => {
                            view.server_consecutive_failures = next_server_monitor_failure_count(
                                view.server_consecutive_failures,
                                error.public_code(),
                            );
                            view.server
                                .complete(&ticket, Err(crate::locale::static_text(error.public_message()).to_owned()));
                            view.notify_server_manual_refresh_completed();
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn load_containers(&mut self, cx: &mut Context<Self>) {
        if !self.active
            || matches!(
                self.container_panel_context.as_ref(),
                Some(ContainerPanelContext::Unavailable { .. })
                    | Some(ContainerPanelContext::ContainerInfo { .. })
            )
            || matches!(
                self.container_panel_context.as_ref(),
                Some(ContainerPanelContext::Host { host_id, .. }) if host_id != &self.host_target
            )
            || matches!(
                self.container_panel_context.as_ref(),
                Some(ContainerPanelContext::WorkspaceHost { host_id, .. })
                    if Some(host_id) != self.host_target.as_ref()
            )
        {
            return;
        }
        let ticket = self.containers.begin(self.container_generation);
        let include_stopped = self.container_host.include_stopped();
        let cancel_request = ticket.cancellation.clone();
        let generation = self.container_generation;
        let target_host = self.host_target.clone();
        let runtime = self.runtime;
        let verifies_mutation = self
            .container_mutations
            .needs_refresh(&target_host, runtime);
        let panel_context = self.container_panel_context.clone();
        let query_host = target_host.clone();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = run_section_request(executor, cancel_request, move |cancel| async move {
                let rows = operations
                    .containers
                    .list(
                        ContainerListQuery {
                            host_id: query_host.clone(),
                            runtime,
                            include_stopped,
                        },
                        cancel,
                    )
                    .await?;
                let projects = operations
                    .containers
                    .known_compose_projects(&query_host, runtime)?;
                Ok((rows, projects))
            })
            .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    if view.container_generation != generation
                        || !super::container_panel::same_read_context_scope(
                            view.container_panel_context.as_ref(),
                            panel_context.as_ref(),
                        )
                    {
                        return;
                    }
                    match result {
                        Ok(Some((rows, projects))) => {
                            let inspect_target_missing =
                                view.container_inspect.target().is_some_and(|target| {
                                    !rows.iter().any(|row| &row.target == target)
                                });
                            let output_target_missing =
                                view.container_output.target().is_some_and(|target| {
                                    !rows.iter().any(|row| row.target == target.target)
                                });
                            if view.containers.complete(&ticket, Ok(rows)) {
                                view.complete_fixed_data_entrance(
                                    OperationsSection::Containers,
                                    cx,
                                );
                                view.compose_projects = projects;
                                if inspect_target_missing {
                                    view.container_inspect_request.cancel_pending();
                                    view.container_inspect.reset();
                                }
                                if output_target_missing {
                                    view.container_output_request.cancel_pending();
                                    view.container_output.reset();
                                    view.container_output_target_label = None;
                                }
                                if verifies_mutation
                                    || !view.container_mutations.blocks_scope(&target_host, runtime)
                                {
                                    view.dirty_targets
                                        .container_refreshed(&target_host, runtime);
                                }
                                if verifies_mutation {
                                    view.finish_container_mutation_refresh(
                                        &target_host,
                                        runtime,
                                        true,
                                    );
                                }
                            }
                        }
                        Ok(None) => {
                            if view.containers.cancel(&ticket) && verifies_mutation {
                                view.finish_container_mutation_refresh(
                                    &target_host,
                                    runtime,
                                    false,
                                );
                            }
                            cx.notify();
                            return;
                        }
                        Err(error) => {
                            if view
                                .containers
                                .complete(&ticket, Err(crate::locale::static_text(error.public_message()).to_owned()))
                                && verifies_mutation
                            {
                                view.finish_container_mutation_refresh(
                                    &target_host,
                                    runtime,
                                    false,
                                );
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn refresh_container_after_mutation(
        &mut self,
        target_is_current: bool,
        host_id: Option<dustterm_domain::identity::HostId>,
        runtime: ContainerRuntime,
        cx: &mut Context<Self>,
    ) {
        if target_is_current
            && self.active
            && !matches!(
                self.container_panel_context,
                Some(
                    ContainerPanelContext::Unavailable { .. }
                        | ContainerPanelContext::ContainerInfo { .. }
                )
            )
        {
            self.load_containers(cx);
        } else {
            self.remember_container_feedback(
                host_id,
                runtime,
                crate::locale::text(
                    "The container operation needs verification; its original host will be refreshed when you return.",
                ).to_string(),
            );
        }
    }

    fn finish_container_mutation_refresh(
        &mut self,
        host_id: &Option<dustterm_domain::identity::HostId>,
        runtime: ContainerRuntime,
        success: bool,
    ) {
        let Some((outcome, refreshed)) = self
            .container_mutations
            .finish_refresh(host_id, runtime, success)
        else {
            return;
        };
        self.clear_deferred_container_feedback(host_id, runtime);
        let (message, is_error) = container_operation_refresh_feedback(outcome, refreshed);
        if is_error {
            self.status = Some(message);
            self.status_is_success = false;
        } else {
            self.status = None;
            self.status_is_success = false;
        }
    }

    pub(super) fn tmux_snapshot_confirms_refresh(snapshot: &super::TmuxSnapshot) -> bool {
        snapshot.capability.available
    }

    pub(crate) fn refresh_tmux_if_idle(&mut self, cx: &mut Context<Self>) {
        if self.busy
            || !self.tmux_target_available()
            || self.tmux.phase() == super::state::SectionPhase::Loading
        {
            return;
        }
        self.load_tmux(cx);
    }

    pub(super) fn load_tmux(&mut self, cx: &mut Context<Self>) {
        if !self.tmux_target_available() {
            return;
        }
        let ticket = self.tmux.begin(self.target_generation);
        let cancel_request = ticket.cancellation.clone();
        let generation = self.target_generation;
        let target = self.tmux_target();
        let refreshed_target = target.clone();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = run_section_request(executor, cancel_request, move |cancel| async move {
                let capability = operations
                    .tmux
                    .probe(target.clone(), cancel.child_token())
                    .await?;
                let sessions = if capability.available {
                    operations.tmux.list_sessions(target, cancel).await?
                } else {
                    Vec::new()
                };
                Ok(super::TmuxSnapshot {
                    capability,
                    sessions,
                })
            })
            .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    if view.target_generation != generation {
                        return;
                    }
                    match result {
                        Ok(Some(snapshot)) => {
                            let list_confirmed = Self::tmux_snapshot_confirms_refresh(&snapshot);
                            let selected_session_missing = list_confirmed
                                && view.tmux_details.session_id.as_ref().is_some_and(
                                    |session_id| {
                                        !snapshot
                                            .sessions
                                            .iter()
                                            .any(|session| &session.id == session_id)
                                    },
                                );
                            if view.tmux.complete(&ticket, Ok(snapshot)) {
                                if selected_session_missing {
                                    view.tmux_details.cancel_pending_reads();
                                    let generation =
                                        view.tmux_details.generation.wrapping_add(1).max(1);
                                    view.tmux_details = TmuxDetailState {
                                        generation,
                                        ..TmuxDetailState::default()
                                    };
                                }
                                if list_confirmed {
                                    view.tmux_snapshot_generation =
                                        view.tmux_snapshot_generation.wrapping_add(1).max(1);
                                    if let Some(latest) = view.tmux.data() {
                                        let sessions = latest.sessions.clone();
                                        view.retain_expanded_tmux_sessions(&sessions);
                                        cx.emit(OperationsEvent::TmuxSnapshotUpdated {
                                            target: refreshed_target.clone(),
                                            snapshot_generation: view.tmux_snapshot_generation,
                                            sessions,
                                        });
                                    }
                                    view.dirty_targets.tmux_refreshed(&refreshed_target);
                                    view.complete_fixed_data_entrance(OperationsSection::Tmux, cx);
                                }
                                view.reconcile_tmux_dialog_session(cx);
                            }
                        }
                        Ok(None) => {
                            view.tmux.cancel(&ticket);
                            cx.notify();
                            return;
                        }
                        Err(error) => {
                            view.tmux
                                .complete(&ticket, Err(crate::locale::static_text(error.public_message()).to_owned()));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn load_forwards(&mut self, cx: &mut Context<Self>) {
        if !self.active || !self.section_selection.watches_forwards() {
            return;
        }
        if !self.forward_watch_started {
            self.start_forward_watch(cx);
        }
        let ticket = self.forwards.begin(self.target_generation);
        let cancel_request = ticket.cancellation.clone();
        let generation = self.target_generation;
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = run_section_request(executor, cancel_request, move |_| async move {
                operations.port_forwards.list_managed().await
            })
            .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    if view.target_generation != generation {
                        return;
                    }
                    match result {
                        Ok(Some(rows)) => {
                            if view.forwards.is_current(&ticket) {
                                let message = new_forward_failure_message(
                                    view.forwards.data().map(Vec::as_slice),
                                    &rows,
                                    view.section_selection.is_fixed(),
                                    view.host_target.as_ref(),
                                );
                                if view.forwards.complete(&ticket, Ok(rows)) {
                                    view.complete_fixed_data_entrance(
                                        OperationsSection::PortForwards,
                                        cx,
                                    );
                                    if let Some(message) = message {
                                        view.notify_forward_error(message, generation, cx);
                                    }
                                }
                            }
                        }
                        Ok(None) => {
                            view.forwards.cancel(&ticket);
                            cx.notify();
                            return;
                        }
                        Err(error) => {
                            let message = crate::locale::static_text(error.public_message()).to_owned();
                            if view.forwards.complete(&ticket, Err(message.clone())) {
                                view.notify_forward_error(message, generation, cx);
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn start_forward_watch(&mut self, cx: &mut Context<Self>) {
        if !self.active || !self.section_selection.watches_forwards() || self.forward_watch_started
        {
            return;
        }
        self.forward_watch_started = true;
        self.forward_watch_generation = self.forward_watch_generation.wrapping_add(1).max(1);
        let watch_generation = self.forward_watch_generation;
        let mut changes = self.operations.port_forwards.subscribe_changes();
        let cancellation = self.forward_watch_cancellation.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            loop {
                let task_cancellation = cancellation.clone();
                let mut pending_changes = changes;
                let next = executor
                    .clone()
                    .run(move |application_cancellation| async move {
                        let changed = application_cancellation
                            .run_until_cancelled(
                                task_cancellation.run_until_cancelled(pending_changes.changed()),
                            )
                            .await;
                        match changed {
                            Some(Some(Ok(()))) => {
                                let _ = pending_changes.borrow_and_update();
                                Ok(pending_changes)
                            }
                            Some(Some(Err(error))) => Err(AppError::infrastructure_with_source(
                                "The port forward status subscription is closed",
                                error,
                            )),
                            _ => Err(AppError::cancelled("The port forward status subscription was cancelled")),
                        }
                    })
                    .await;
                match next {
                    Ok(receiver) => changes = receiver,
                    Err(error) => {
                        if !cancellation.is_cancelled() {
                            let message = crate::locale::static_text(error.public_message()).to_owned();
                            cx.update(|app| {
                                let _ = this.update(app, |view, cx| {
                                    if view.forward_watch_generation == watch_generation
                                        && view.active
                                        && view.section_selection.watches_forwards()
                                    {
                                        view.forward_watch_started = false;
                                        view.forward_watch_cancellation.cancel();
                                        view.forward_watch_cancellation = CancellationToken::new();
                                        view.forward_watch_generation =
                                            view.forward_watch_generation.wrapping_add(1).max(1);
                                        view.status = Some(message.clone());
                                        view.notify_forward_error(
                                            message,
                                            view.target_generation,
                                            cx,
                                        );
                                        cx.notify();
                                    }
                                });
                            });
                        }
                        break;
                    }
                }
                let updated = cx.update(|app| {
                    this.update(app, |view, cx| {
                        if view.forward_watch_generation == watch_generation
                            && view.active
                            && view.section_selection.watches_forwards()
                        {
                            view.load_forwards(cx);
                        }
                    })
                });
                if updated.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn stop_forward_watch(&mut self) {
        self.forward_watch_cancellation.cancel();
        self.forward_watch_cancellation = CancellationToken::new();
        self.forward_watch_started = false;
        self.forward_watch_generation = self.forward_watch_generation.wrapping_add(1).max(1);
    }

    pub(super) fn select_runtime(&mut self, runtime: ContainerRuntime, cx: &mut Context<Self>) {
        if !self.active
            || matches!(
                self.container_panel_context.as_ref(),
                Some(ContainerPanelContext::Unavailable { .. })
                    | Some(ContainerPanelContext::ContainerInfo { .. })
            )
            || self.runtime == runtime
        {
            return;
        }
        self.reset_container_runtime_state(runtime, cx);
        self.load_containers(cx);
    }

    pub(super) fn request_container_mutation(
        &mut self,
        request: ContainerMutationRequest,
        ticket: &ContainerPanelActionTicket,
        cx: &mut Context<Self>,
    ) {
        if !self.container_action_ticket_is_current(ticket, Some(&request.target))
            || !self.container_mutation_allowed(&request.target)
        {
            return;
        }
        if let Some(context) = self.container_panel_context.clone() {
            cx.emit(OperationsEvent::ContainerMutationRequested { context, request });
        } else {
            self.mutate_container(request, cx);
        }
    }

    pub(super) fn request_compose_mutation(
        &mut self,
        target: ComposeProjectTarget,
        action: ComposeAction,
        ticket: &ContainerPanelActionTicket,
        cx: &mut Context<Self>,
    ) {
        if self.busy
            || self.root_confirmation_active()
            || !self.container_action_ticket_is_current(ticket, None)
            || !self.compose_mutation_allowed(&target)
        {
            return;
        }
        self.status = None;
        if action == ComposeAction::Down {
            self.compose_pending_down = Some(target);
            self.compose_pending_context = ticket.context.clone();
            self.confirmed_compose_down = None;
            cx.emit(OperationsEvent::RootConfirmationChanged);
        } else if let Some(context) = ticket.context.clone() {
            cx.emit(OperationsEvent::ComposeMutationRequested {
                context,
                target,
                action,
            });
        } else {
            self.execute_compose(target, action, cx);
        }
        cx.notify();
    }

    pub(super) fn tmux_target(&self) -> TmuxTarget {
        if self.is_fixed_tmux_view() {
            match self.tool_rail_target.as_ref() {
                Some(super::ToolRailOperationTarget::Ssh { host_id }) => {
                    if let Some(binding) = self
                        .tmux_attach_binding
                        .as_ref()
                        .filter(|binding| binding.target.host_id() == Some(host_id))
                    {
                        return binding.target.to_tmux_target();
                    }
                    return TmuxTarget {
                        host_id: Some(host_id.clone()),
                        ..TmuxTarget::default()
                    };
                }
                Some(super::ToolRailOperationTarget::Local) => {
                    if let Some(binding) = self
                        .tmux_attach_binding
                        .as_ref()
                        .filter(|binding| binding.target.host_id().is_none())
                    {
                        return binding.target.to_tmux_target();
                    }
                }
                Some(super::ToolRailOperationTarget::Unavailable) | None => {}
            }
        }
        TmuxTarget {
            host_id: self.host_target.clone(),
            ..TmuxTarget::default()
        }
    }

    pub(super) fn mutate_container(
        &mut self,
        request: ContainerMutationRequest,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.active || !self.container_mutation_allowed(&request.target) {
            return;
        }
        let ContainerMutationRequest {
            target,
            action,
            force,
        } = request;
        let operation = ContainerOperation::Container {
            target: target.clone(),
            action,
        };
        if !self.container_mutations.begin(operation.clone()) {
            return;
        }
        self.busy = true;
        let request_cancellation = self.begin_operation_mutation();
        let cancellation_status = request_cancellation.clone();
        let target_host = target.host_id.clone();
        let target_runtime = target.runtime;
        self.container_delete_confirmation = None;
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(request_cancellation, move |cancel| async move {
                    operations
                        .containers
                        .mutate_with_force(target, action, force, cancel)
                        .await
                })
                .await;
            let cancellation_requested = cancellation_status.is_cancelled();
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_operation_mutation();
                    let current_host = view.host_target.clone();
                    let current_runtime = view.runtime;
                    let target_is_current = view.dirty_targets.container_mutation_completed(
                        target_host.clone(),
                        target_runtime,
                        &current_host,
                        current_runtime,
                    );
                    let outcome = match result {
                        Ok(receipt) if receipt.applied => ContainerOperationOutcome::Applied,
                        Ok(_) => ContainerOperationOutcome::NoChange,
                        Err(error) => container_operation_error(error, cancellation_requested),
                    };
                    view.container_mutations.complete(&operation, outcome);
                    view.refresh_container_after_mutation(
                        target_is_current,
                        target_host,
                        target_runtime,
                        cx,
                    );
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn inspect_container(&mut self, target: ContainerTarget, cx: &mut Context<Self>) {
        if !self.active || !self.container_read_allowed(&target) {
            return;
        }
        let host_generation = self.target_generation;
        let container_generation = self.container_generation;
        let panel_context = self.container_panel_context.clone();
        let detail_target = target.clone();
        let ticket = self.container_inspect_request.begin();
        let operation_cancellation = ticket.cancellation.clone();
        let completed_ticket = ticket.clone();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        self.container_inspect.begin(detail_target.clone());
        cx.spawn(async move |this, cx| {
            let result =
                executor
                    .run(move |app_cancel| {
                        run_cancellable_request(
                            app_cancel,
                            operation_cancellation,
                            move |cancel| async move {
                                operations.containers.inspect(target, cancel).await
                            },
                        )
                    })
                    .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    if view.target_generation != host_generation
                        || view.container_generation != container_generation
                        || !super::container_panel::same_read_context_scope(
                            view.container_panel_context.as_ref(),
                            panel_context.as_ref(),
                        )
                        || !view.container_inspect_request.is_current(&completed_ticket)
                    {
                        return;
                    }
                    view.container_inspect_request.complete(&completed_ticket);
                    match result {
                        Ok(Some(details)) => {
                            view.container_inspect.complete(&detail_target, Ok(details));
                        }
                        Ok(None) => {
                            view.container_inspect.cancel(
                                crate::locale::text("Read cancelled; click Overview to retry.")
                                    .to_string(),
                            );
                        }
                        Err(error) => {
                            view.container_inspect
                                .complete(&detail_target, Err(crate::locale::static_text(error.public_message()).to_owned()));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn inspect_container_output(
        &mut self,
        target: ContainerTarget,
        logs: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.active || !self.container_read_allowed(&target) {
            return;
        }
        let name = self
            .containers
            .data()
            .and_then(|containers| containers.iter().find(|item| item.target == target))
            .map(|container| container.name.as_str());
        self.container_output_target_label = Some(format!(
            "{} · {}",
            if logs {
                crate::locale::text("Container logs")
            } else {
                crate::locale::text("Container stats")
            },
            container_output_target_label(&target, name),
        ));
        let host_generation = self.target_generation;
        let container_generation = self.container_generation;
        let panel_context = self.container_panel_context.clone();
        let output_target = super::ContainerOutputTarget {
            target: target.clone(),
            kind: if logs {
                super::ContainerOutputKind::Logs
            } else {
                super::ContainerOutputKind::Stats
            },
        };
        let ticket = self.container_output_request.begin();
        let operation_cancellation = ticket.cancellation.clone();
        let completed_ticket = ticket.clone();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        self.container_output.begin(output_target.clone());
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |app_cancel| {
                    run_cancellable_request(
                        app_cancel,
                        operation_cancellation,
                        move |cancel| async move {
                            if logs {
                                let output: ContainerLogs =
                                    operations.containers.logs(target, 200, cancel).await?;
                                let truncation = if output.truncated {
                                    crate::locale::text("\n(Log output truncated)").to_string()
                                } else {
                                    String::new()
                                };
                                Ok(super::ContainerOutputData::Logs(
                                    super::render::bounded_text(
                                        &format!(
                                            "{}\n{}{}",
                                            output.stdout, output.stderr, truncation
                                        ),
                                        24_000,
                                    ),
                                ))
                            } else {
                                let stats = operations.containers.stats(target, cancel).await?;
                                Ok(super::ContainerOutputData::Stats(stats))
                            }
                        },
                    )
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    if view.target_generation != host_generation
                        || view.container_generation != container_generation
                        || !super::container_panel::same_read_context_scope(
                            view.container_panel_context.as_ref(),
                            panel_context.as_ref(),
                        )
                        || !view.container_output_request.is_current(&completed_ticket)
                    {
                        return;
                    }
                    view.container_output_request.complete(&completed_ticket);
                    match result {
                        Ok(Some(details)) => {
                            view.container_output.complete(&output_target, Ok(details));
                        }
                        Ok(None) => {
                            view.container_output.cancel(
                                crate::locale::text(
                                    "Read cancelled; click Logs or Resources to retry.",
                                )
                                .to_string(),
                            );
                        }
                        Err(error) => {
                            view.container_output
                                .complete(&output_target, Err(crate::locale::static_text(error.public_message()).to_owned()));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn request_container_read(
        &mut self,
        target: ContainerTarget,
        kind: ContainerReadKind,
        ticket: &ContainerPanelActionTicket,
        cx: &mut Context<Self>,
    ) {
        if !self.container_action_ticket_is_current(ticket, Some(&target))
            || !self.container_read_allowed(&target)
        {
            return;
        }
        if let Some(context) = self.container_panel_context.clone() {
            cx.emit(OperationsEvent::ContainerReadRequested {
                context,
                target,
                kind,
            });
        } else {
            self.submit_container_read(target, kind, cx);
        }
    }
    pub(super) fn execute_compose(
        &mut self,
        target: ComposeProjectTarget,
        action: ComposeAction,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.compose_mutation_allowed(&target) {
            return;
        }
        let operation = ContainerOperation::Compose {
            target: target.clone(),
            action,
        };
        if !self.container_mutations.begin(operation.clone()) {
            return;
        }
        self.busy = true;
        let request_cancellation = self.begin_operation_mutation();
        let cancellation_status = request_cancellation.clone();
        let target_host = target.host_id.clone();
        let target_runtime = target.runtime;
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(request_cancellation, move |cancel| async move {
                    operations
                        .containers
                        .compose_action(target, action, cancel)
                        .await
                })
                .await;
            let cancellation_requested = cancellation_status.is_cancelled();
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_operation_mutation();
                    let current_host = view.host_target.clone();
                    let current_runtime = view.runtime;
                    let target_is_current = view.dirty_targets.container_mutation_completed(
                        target_host.clone(),
                        target_runtime,
                        &current_host,
                        current_runtime,
                    );
                    let outcome = match result {
                        Ok(_) => ContainerOperationOutcome::Applied,
                        Err(error) => container_operation_error(error, cancellation_requested),
                    };
                    view.container_mutations.complete(&operation, outcome);
                    view.refresh_container_after_mutation(
                        target_is_current,
                        target_host,
                        target_runtime,
                        cx,
                    );
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    #[allow(dead_code)]
    pub(super) fn request_compose_config(
        &mut self,
        host_id: Option<dustterm_domain::identity::HostId>,
        path: String,
        working_directory: Option<String>,
        ticket: &ContainerPanelActionTicket,
        cx: &mut Context<Self>,
    ) {
        if !self.container_action_ticket_is_current(ticket, None)
            || !matches!(
                self.container_panel_context,
                None | Some(ContainerPanelContext::Host { .. })
                    | Some(ContainerPanelContext::WorkspaceHost { .. })
            )
            || self.host_target != host_id
        {
            return;
        }
        let Some((endpoint, selection_name)) =
            compose_config_endpoint(host_id, &path, working_directory.as_deref())
        else {
            self.status = Some(
                crate::locale::text("The Compose config path is not a resolvable host file.")
                    .to_string(),
            );
            self.status_is_success = false;
            cx.notify();
            return;
        };
        cx.emit(OperationsEvent::OpenComposeConfigRequested {
            container_panel_context: self.container_panel_context.clone(),
            endpoint,
            selection_name,
            root_path: working_directory.filter(|path| !path.is_empty()),
        });
    }

    #[allow(dead_code)]
    pub(super) fn request_open_container_files(
        &mut self,
        target: ContainerTarget,
        path: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        if !self.active || !self.container_read_allowed(&target) {
            return;
        }
        let path = path.into();
        let path = if path.trim().is_empty() {
            "/".to_owned()
        } else {
            path
        };
        cx.emit(OperationsEvent::OpenContainerFilesRequested {
            container_panel_context: self.container_panel_context.clone(),
            target,
            path,
        });
    }

    pub(super) fn send_tmux_quickref(
        &mut self,
        item: super::quickref::TmuxQuickrefItem,
        cx: &mut Context<Self>,
    ) {
        if !self.tmux_target_available() {
            return;
        }
        if item.kind == super::TmuxQuickrefKind::Shortcut && !self.tmux_detach_ready() {
            self.status = Some(
                crate::locale::text(
                    "The active terminal is not attached to a tmux session; tmux shortcuts cannot be sent.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        }
        let session_id = self.tmux_current_session_id.clone().unwrap_or_default();
        let Some(binding) = self.tmux_quickref_binding.clone() else {
            self.status = Some(
                crate::locale::text(
                    "No confirmed tmux pane is available; copy the item and paste it yourself.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        cx.emit(OperationsEvent::SendTmuxQuickrefRequested {
            pane_id: binding.pane_id,
            binding: binding.binding,
            target: self.tmux_target(),
            session_id,
            text: item.payload.to_owned(),
            kind: item.kind,
        });
        self.status = None;
        cx.notify();
    }

    pub(super) fn request_container_logs(
        &mut self,
        target: ContainerTarget,
        ticket: &ContainerPanelActionTicket,
        cx: &mut Context<Self>,
    ) {
        if self.container_action_ticket_is_current(ticket, Some(&target))
            && self.container_read_allowed(&target)
        {
            let name = self
                .containers
                .data()
                .and_then(|rows| rows.iter().find(|row| row.target == target))
                .map(|row| row.name.clone())
                .or_else(|| {
                    self.container_inspect
                        .data()
                        .filter(|details| details.target == target)
                        .map(|details| details.name.clone())
                })
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| target.container_id.clone());
            cx.emit(OperationsEvent::ContainerLogsRequested {
                container_panel_context: self.container_panel_context.clone(),
                target,
                name,
            });
        }
    }

    pub(super) fn request_container_exec(
        &mut self,
        target: ContainerTarget,
        ticket: &ContainerPanelActionTicket,
        cx: &mut Context<Self>,
    ) {
        if !self.container_action_ticket_is_current(ticket, Some(&target))
            || !self.container_read_allowed(&target)
            || !matches!(
                self.container_panel_context,
                None | Some(ContainerPanelContext::Host { .. })
                    | Some(ContainerPanelContext::WorkspaceHost { .. })
            )
            || self.containers.data().is_some_and(|rows| {
                rows.iter().all(|row| {
                    row.target != target
                        || row.status != dustterm_domain::operations::ContainerStatus::Running
                })
            })
        {
            return;
        }
        match container_command("sh", Vec::new()) {
            Ok(command) => {
                self.status = None;
                self.status_is_success = false;
                cx.emit(OperationsEvent::ContainerExecRequested {
                    container_panel_context: self.container_panel_context.clone(),
                    target,
                    command,
                });
            }
            Err(error) => {
                self.status = Some(error.message().to_owned());
                self.status_is_success = false;
            }
        }
        cx.notify();
    }

    pub(super) fn create_tmux_session(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.ensure_tmux_dialog_current(cx) {
            return;
        }
        let target_available = self.tmux_target_available();
        let capability = self.tmux.data().map(|snapshot| &snapshot.capability);
        if !tmux_session_creation_enabled(self.busy, target_available, capability) {
            if !self.busy && target_available {
                self.status = Some(
                    crate::locale::text(
                        "Reload tmux and confirm it is available before creating a session.",
                    )
                    .to_string(),
                );
                cx.notify();
            }
            return;
        }
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let Some(frozen_working_directory) = self.tmux_create_cwd_snapshot.clone() else {
            self.status = Some(
                crate::locale::text(
                    "The create target context expired. Close and reopen the dialog.",
                )
                .to_string(),
            );
            cx.notify();
            return;
        };
        let name = self.input_value(&inputs.tmux_name, cx).trim().to_owned();
        let working_directory = self
            .input_value(&inputs.tmux_working_directory, cx)
            .trim()
            .to_owned();
        if name.is_empty() {
            self.status = Some(crate::locale::text("Enter a tmux session name.").to_string());
            cx.notify();
            return;
        }
        self.busy = true;
        let request_cancellation = self.begin_operation_mutation();
        let cancellation_status = request_cancellation.clone();
        let target = self.tmux_target();
        let working_directory = resolve_tmux_create_working_directory(
            &working_directory,
            frozen_working_directory.as_deref(),
        );
        let request = TmuxCreateRequest {
            target,
            name,
            working_directory,
        };
        let frozen_target = request.target.clone();
        let tmux_view_generation = self.tmux_view_generation;
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(request_cancellation, move |cancel| async move {
                    operations.tmux.create_session(request, cancel).await
                })
                .await;
            let cancellation_requested = cancellation_status.is_cancelled();
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_operation_mutation();
                    let current_target = view.tmux_target();
                    let current_view_generation = view.tmux_view_generation;
                    let disposition = view.dirty_targets.tmux_mutation_completed(
                        frozen_target.clone(),
                        &current_target,
                        tmux_view_generation,
                        current_view_generation,
                    );
                    if disposition.update_current_view && result.is_ok() {
                        view.clear_tmux_dialog();
                        cx.emit(OperationsEvent::RootConfirmationChanged);
                    }
                    view.apply_tmux_mutation_receipt(
                        &frozen_target,
                        TmuxMutationIdentity::Create,
                        tmux_mutation_feedback(result, cancellation_requested, view.compact_layout),
                    );
                    if disposition.refresh_current_target {
                        view.load_tmux(cx);
                    }
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn select_tmux_session(
        &mut self,
        session_id: String,
        session_name: String,
        cx: &mut Context<Self>,
    ) {
        if !self.tmux_target_available() {
            return;
        }
        let same_session = self.tmux_details.session_id.as_deref() == Some(session_id.as_str());
        self.tmux_details.cancel_pending_reads();
        if same_session {
            self.tmux_details.session_name = Some(session_name.clone());
        } else {
            let generation = self.tmux_details.generation.wrapping_add(1).max(1);
            self.tmux_details = TmuxDetailState {
                session_id: Some(session_id.clone()),
                session_name: Some(session_name),
                generation,
                ..TmuxDetailState::default()
            };
        }
        let generation = self.tmux_details.generation.wrapping_add(1).max(1);
        self.tmux_details.generation = generation;
        self.tmux_details.windows_loading = true;
        self.tmux_details.windows_error = None;
        let cancellation = CancellationToken::new();
        self.tmux_details.cancellation = Some(cancellation.clone());
        let target = self.tmux_target();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |app_cancel| {
                    run_cancellable_request(app_cancel, cancellation, move |cancel| async move {
                        operations.tmux.list_windows(target, session_id, cancel).await
                    })
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    if view.tmux_details.generation != generation {
                        return;
                    }
                    view.tmux_details.windows_loading = false;
                    view.tmux_details.cancellation = None;
                    match result {
                        Ok(Some(windows)) => {
                            let selected_window_exists = view
                                .tmux_details
                                .pane_target_window_id
                                .as_ref()
                                .is_none_or(|target_id| windows.iter().any(|window| &window.id == target_id));
                            if !selected_window_exists {
                                view.tmux_details.pane_target_window_id = None;
                                view.tmux_details.panes = None;
                                view.tmux_details.panes_error = None;
                                view.tmux_details.capture_target_pane_id = None;
                                view.tmux_details.capture = None;
                                view.tmux_details.capture_error = None;
                            }
                            view.tmux_details.windows = Some(windows);
                            view.tmux_details.windows_error = None;
                        }
                        Ok(None) => {
                            view.tmux_details.windows_error = Some(crate::locale::text(
                                "Read cancelled; click this session's Windows / panes action to retry.",
                            ).to_string());
                        }
                        Err(error) => {
                            view.tmux_details.windows_error =
                                Some(crate::locale::static_text(error.public_message()).to_owned());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn load_tmux_panes(&mut self, target_id: String, cx: &mut Context<Self>) {
        if !self.tmux_target_available() {
            return;
        }
        let same_window =
            self.tmux_details.pane_target_window_id.as_deref() == Some(target_id.as_str());
        self.tmux_details.cancel_pending_reads();
        if !same_window {
            self.tmux_details.panes = None;
            self.tmux_details.capture = None;
            self.tmux_details.capture_error = None;
            self.tmux_details.capture_target_pane_id = None;
        }
        let generation = self.tmux_details.generation.wrapping_add(1).max(1);
        self.tmux_details.generation = generation;
        self.tmux_details.pane_target_window_id = Some(target_id.clone());
        self.tmux_details.capture_request.cancel_pending();
        let cancellation = CancellationToken::new();
        self.tmux_details.cancellation = Some(cancellation.clone());
        self.tmux_details.panes_loading = true;
        self.tmux_details.panes_error = None;
        self.tmux_details.capture_loading = false;
        let target = self.tmux_target();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |app_cancel| {
                    run_cancellable_request(app_cancel, cancellation, move |cancel| async move {
                        operations.tmux.list_panes(target, target_id, cancel).await
                    })
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    if view.tmux_details.generation != generation {
                        return;
                    }
                    view.tmux_details.panes_loading = false;
                    view.tmux_details.cancellation = None;
                    match result {
                        Ok(Some(panes)) => {
                            let selected_pane_exists = view
                                .tmux_details
                                .capture_target_pane_id
                                .as_ref()
                                .is_none_or(|target_id| {
                                    panes.iter().any(|pane| &pane.id == target_id)
                                });
                            if !selected_pane_exists {
                                view.tmux_details.capture_target_pane_id = None;
                                view.tmux_details.capture = None;
                                view.tmux_details.capture_error = None;
                            }
                            view.tmux_details.panes = Some(panes);
                        }
                        Ok(None) => {
                            view.tmux_details.panes_error = Some(
                                crate::locale::text(
                                    "Pane list cancelled; click the current window to retry.",
                                )
                                .to_string(),
                            );
                        }
                        Err(error) => {
                            view.tmux_details.panes_error = Some(crate::locale::static_text(error.public_message()).to_owned())
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn capture_tmux_pane(&mut self, pane_id: String, cx: &mut Context<Self>) {
        if !self.tmux_target_available() {
            return;
        }
        let same_pane =
            self.tmux_details.capture_target_pane_id.as_deref() == Some(pane_id.as_str());
        if !same_pane {
            self.tmux_details.capture = None;
        }
        self.tmux_details.capture_target_pane_id = Some(pane_id.clone());
        let target = self.tmux_target();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        let generation = self.tmux_details.generation;
        let ticket = self.tmux_details.capture_request.begin();
        let operation_cancellation = ticket.cancellation.clone();
        let completed_ticket = ticket.clone();
        self.tmux_details.capture_loading = true;
        self.tmux_details.capture_error = None;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |app_cancel| {
                    run_cancellable_request(
                        app_cancel,
                        operation_cancellation,
                        move |cancel| async move {
                            operations.tmux.capture_pane(target, pane_id, 200, cancel).await
                        },
                    )
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    if view.tmux_details.generation != generation
                        || !view.tmux_details.capture_request.is_current(&completed_ticket)
                    {
                        return;
                    }
                    view.tmux_details.capture_request.complete(&completed_ticket);
                    view.tmux_details.capture_loading = false;
                    match result {
                        Ok(Some(capture)) => {
                            view.tmux_details.capture = Some(capture);
                            view.tmux_details.capture_error = None;
                        }
                        Ok(None) => {
                            view.tmux_details.capture_error = Some(crate::locale::text(
                                "Capture cancelled; click this pane's Capture 200 lines action to retry.",
                            ).to_string());
                        }
                        Err(error) => {
                            view.tmux_details.capture_error =
                                Some(crate::locale::static_text(error.public_message()).to_owned());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }
    pub(super) fn rename_tmux_session(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.ensure_tmux_dialog_current(cx) {
            return;
        }
        let Some(session_id) = self.tmux_rename_target.clone() else {
            return;
        };
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let name = self.input_value(&inputs.tmux_rename, cx).trim().to_owned();
        if name.is_empty() {
            self.status = Some(crate::locale::text("Enter a new tmux session name.").to_string());
            cx.notify();
            return;
        }
        self.busy = true;
        let request_cancellation = self.begin_operation_mutation();
        let cancellation_status = request_cancellation.clone();
        let renamed_session_id = session_id.clone();
        let target = self.tmux_target();
        let frozen_target = target.clone();
        let tmux_view_generation = self.tmux_view_generation;
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(request_cancellation, move |cancel| async move {
                    operations
                        .tmux
                        .rename_session(target, session_id, name, cancel)
                        .await
                })
                .await;
            let cancellation_requested = cancellation_status.is_cancelled();
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_operation_mutation();
                    let current_target = view.tmux_target();
                    let current_view_generation = view.tmux_view_generation;
                    let disposition = view.dirty_targets.tmux_mutation_completed(
                        frozen_target.clone(),
                        &current_target,
                        tmux_view_generation,
                        current_view_generation,
                    );
                    if disposition.update_current_view
                        && result.is_ok()
                        && view.tmux_rename_target.as_deref() == Some(renamed_session_id.as_str())
                    {
                        view.clear_tmux_dialog();
                        cx.emit(OperationsEvent::RootConfirmationChanged);
                    }
                    view.apply_tmux_mutation_receipt(
                        &frozen_target,
                        TmuxMutationIdentity::Rename {
                            session_id: renamed_session_id.clone(),
                        },
                        tmux_mutation_feedback(result, cancellation_requested, view.compact_layout),
                    );
                    if disposition.refresh_current_target {
                        view.load_tmux(cx);
                    }
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn kill_tmux_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.busy
            || !self.ensure_tmux_dialog_current(cx)
            || self.tmux_pending_kill.as_deref() != Some(session_id.as_str())
        {
            return;
        }
        self.busy = true;
        let request_cancellation = self.begin_operation_mutation();
        let cancellation_status = request_cancellation.clone();
        let target = self.tmux_target();
        let frozen_target = target.clone();
        let killed_session_id = session_id.clone();
        let tmux_view_generation = self.tmux_view_generation;
        let killed_detail_guard = TmuxKilledDetailGuard::freeze(
            &frozen_target,
            self.target_generation,
            &self.tmux_details,
            self.tmux_dialog_session.as_ref(),
        );
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(request_cancellation, move |cancel| async move {
                    operations
                        .tmux
                        .kill_session(target, session_id, cancel)
                        .await
                })
                .await;
            let cancellation_requested = cancellation_status.is_cancelled();
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_operation_mutation();
                    let current_target = view.tmux_target();
                    let current_view_generation = view.tmux_view_generation;
                    let disposition = view.dirty_targets.tmux_mutation_completed(
                        frozen_target.clone(),
                        &current_target,
                        tmux_view_generation,
                        current_view_generation,
                    );
                    let killed = matches!(&result, Ok(true));
                    let confirmed_killed_details =
                        killed_detail_guard.as_ref().is_some_and(|guard| {
                            guard.can_clear(
                                killed,
                                &view.tmux_target(),
                                view.target_generation,
                                &view.tmux_details,
                                view.tmux
                                    .data()
                                    .map(|snapshot| snapshot.sessions.as_slice())
                                    .unwrap_or(&[]),
                            )
                        });
                    if disposition.update_current_view && result.is_ok() {
                        view.clear_tmux_dialog();
                        cx.emit(OperationsEvent::RootConfirmationChanged);
                    }
                    let kill_receipt = match &result {
                        Ok(true) if view.compact_layout => None,
                        Ok(killed) => Some(kill_session_result_message(Ok(*killed))),
                        Err(error) => Some(mutation_error_message(
                            error.clone(),
                            cancellation_requested,
                        )),
                    };
                    view.apply_tmux_mutation_receipt(
                        &frozen_target,
                        TmuxMutationIdentity::Kill {
                            session_id: killed_session_id.clone(),
                        },
                        kill_receipt,
                    );
                    if confirmed_killed_details {
                        view.tmux_details.cancel_pending_reads();
                        let generation = view.tmux_details.generation.wrapping_add(1).max(1);
                        view.tmux_details = TmuxDetailState {
                            generation,
                            ..TmuxDetailState::default()
                        };
                    }
                    if disposition.refresh_current_target {
                        view.load_tmux(cx);
                    }
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn detach_tmux_session(&mut self, session_id: String, cx: &mut Context<Self>) {
        if self.busy || !self.tmux_target_available() {
            return;
        }
        self.busy = true;
        let request_cancellation = self.begin_operation_mutation();
        let cancellation_status = request_cancellation.clone();
        let target = self.tmux_target();
        let frozen_target = target.clone();
        let detached_session_id = session_id.clone();
        let tmux_view_generation = self.tmux_view_generation;
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(request_cancellation, move |cancel| async move {
                    operations
                        .tmux
                        .detach_session(target, session_id, cancel)
                        .await
                })
                .await;
            let cancellation_requested = cancellation_status.is_cancelled();
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_operation_mutation();
                    let current_target = view.tmux_target();
                    let current_view_generation = view.tmux_view_generation;
                    let disposition = view.dirty_targets.tmux_mutation_completed(
                        frozen_target.clone(),
                        &current_target,
                        tmux_view_generation,
                        current_view_generation,
                    );
                    let detach_receipt = match &result {
                        Ok(()) if view.compact_layout => None,
                        Ok(()) => Some(crate::locale::text("Client detached.").to_string()),
                        Err(error) => Some(mutation_error_message(
                            error.clone(),
                            cancellation_requested,
                        )),
                    };
                    view.apply_tmux_mutation_receipt(
                        &frozen_target,
                        TmuxMutationIdentity::Detach {
                            session_id: detached_session_id.clone(),
                        },
                        detach_receipt,
                    );
                    if disposition.refresh_current_target {
                        view.load_tmux(cx);
                    }
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn request_tmux_attach(
        &mut self,
        session_id: String,
        session_name: String,
        cx: &mut Context<Self>,
    ) {
        let target = self.tmux_target();
        if !self.tmux_session_attach_allowed(&target, &session_id) || !self.tmux_attach_ready() {
            return;
        }
        let terminal = self.tmux_attach_binding.clone();
        self.tmux_pending_attach =
            terminal
                .as_ref()
                .map(|terminal| super::TmuxPendingAttachTicket {
                    target: target.clone(),
                    session_id: session_id.clone(),
                    terminal: terminal.clone(),
                });
        cx.emit(OperationsEvent::TmuxAttachRequested {
            target,
            session_id,
            session_name,
            terminal,
        });
    }

    pub(super) fn save_forward(&mut self, start_after_save: bool, cx: &mut Context<Self>) {
        if self.busy || self.forward_save_pending.is_some() {
            return;
        }
        self.forward_form_error = None;
        if !self.can_save_forward() {
            let message = crate::locale::text(
                "The forward form has no frozen SSH host. Cancel it and reopen from an explicit SSH host.",
            )
            .to_string();
            self.forward_form_error = Some(message.clone());
            self.status = Some(message.clone());
            self.status_is_success = false;
            self.notify_forward_error(message, self.target_generation, cx);
            cx.notify();
            return;
        }
        let form_identity = self.forward_form_identity();
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let name = self.input_value(&inputs.forward_name, cx);
        let bind_host = self.input_value(&inputs.forward_bind_host, cx);
        let bind_port = self.input_value(&inputs.forward_bind_port, cx);
        let destination_host = self.input_value(&inputs.forward_destination_host, cx);
        let destination_port = self.input_value(&inputs.forward_destination_port, cx);
        let Some(form_host_id) = self.forward_form_host_id() else {
            return;
        };
        let mut config: PortForwardConfig = match forward_config(
            Some(form_host_id),
            &name,
            self.forward_kind,
            &bind_host,
            &bind_port,
            &destination_host,
            &destination_port,
        ) {
            Ok(config) => config,
            Err(error) => {
                let message = error.message();
                self.forward_form_error = Some(message.clone());
                self.status = Some(message.clone());
                self.status_is_success = false;
                self.notify_forward_save_error(
                    message,
                    self.target_generation,
                    form_identity.is_some(),
                    cx,
                );
                cx.notify();
                return;
            }
        };
        if let Some(expected) = self.forward_edit_expected.as_ref() {
            config.proxy_apply_scope = expected.config.proxy_apply_scope;
        }
        let transient_edit = self.forward_edit_transient_id.is_some();
        let attempted = PortForwardDefinition {
            id: self
                .forward_edit_expected
                .as_ref()
                .filter(|_| !transient_edit)
                .map(|definition| definition.id.clone())
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            config: config.clone(),
        };
        self.busy = true;
        let cancellation = self.begin_operation_mutation();
        let target_generation = self.target_generation;
        let cancellation_status = cancellation.clone();
        let expected = self.forward_edit_expected.clone();
        let new_id = attempted.id.clone();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled("Saving the forward definition was cancelled"));
                    }
                    let definition = match expected {
                        Some(expected) => {
                            operations.port_forwards.stop_definition_instance(&expected).await?;
                            if transient_edit {
                                operations.port_forwards.create_definition_with_id(new_id, config).await?
                            } else {
                                operations.port_forwards.update_definition(expected, config).await?
                            }
                        },
                        None => operations.port_forwards.create_definition_with_id(new_id, config).await?,
                    };
                    let start_result = if start_after_save {
                        Some(
                            operations
                                .port_forwards
                                .start_definition(&definition.id, cancel)
                                .await,
                        )
                    } else {
                        None
                    };
                    Ok((definition, start_result))
                })
                .await;
            let cancellation_requested = cancellation_status.is_cancelled();
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_operation_mutation();
                    let mut failure_message = None;
                    let original_form_matches = form_identity.is_some()
                        && view.forward_form_identity() == form_identity;
                    let forward_form_was_open = view
                        .inputs
                        .as_ref()
                        .is_some_and(|inputs| inputs.forward_form_open);
                    match result {
                        Ok((definition, None)) => {
                            view.forward_edit_expected = None;
                            view.forward_edit_was_active = false;
                            view.forward_edit_transient_id = None;
                            view.forward_add_host_expected = None;
                            view.forward_form_error = None;
                            if let Some(inputs) = view.inputs.as_mut() {
                                inputs.reset_forward_drafts();
                                inputs.forward_form_open = next_forward_form_open(
                                    inputs.forward_form_open,
                                    ForwardFormTransition::CreateSucceeded,
                                );
                            }
                            view.set_forward_success_notice(crate::locale::text(
                                format!("Saved forward definition: {}", definition.config.name),
                            ).to_string());
                        }
                        Ok((definition, Some(Ok(snapshot)))) => {
                            view.forward_edit_expected = None;
                            view.forward_edit_was_active = false;
                            view.forward_edit_transient_id = None;
                            view.forward_add_host_expected = None;
                            view.forward_form_error = None;
                            if let Some(inputs) = view.inputs.as_mut() {
                                inputs.reset_forward_drafts();
                                inputs.forward_form_open = next_forward_form_open(
                                    inputs.forward_form_open,
                                    ForwardFormTransition::CreateSucceeded,
                                );
                            }
                            view.set_forward_success_notice(crate::locale::text(
                                format!("Started {}: {}", definition.config.name, snapshot.actual_bind),
                            ).to_string());
                        }
                        Ok((definition, Some(Err(error)))) => {
                            view.forward_edit_expected = Some(definition);
                            view.forward_edit_was_active = false;
                            view.forward_edit_transient_id = None;
                            view.forward_add_host_expected = None;
                            if let Some(inputs) = view.inputs.as_mut() {
                                inputs.forward_form_open = next_forward_form_open(
                                    inputs.forward_form_open,
                                    ForwardFormTransition::CreateFailed,
                                );
                            }
                            let message = crate::locale::text(
                                format!("Definition saved, but start did not complete: {}. Adjust settings and retry here, or close and start it from the list.", crate::locale::static_text(error.public_message())),
                            ).to_string();
                            view.forward_form_error = Some(message.clone());
                            view.status = Some(message.clone());
                            view.status_is_success = false;
                            failure_message = Some(message);
                        }
                        Err(error) => {
                            let error_code = error.public_code();
                            let outcome_unknown = error_code == PublicErrorCode::OutcomeUnknown;
                            if outcome_unknown {
                                view.forward_save_pending = Some(attempted);
                            }
                            if let Some(inputs) = view.inputs.as_mut() {
                                inputs.forward_form_open = next_forward_form_open(
                                    inputs.forward_form_open,
                                    ForwardFormTransition::CreateFailed,
                                );
                            }
                            let message = if cancellation_requested {
                                mutation_error_message(error, true)
                            } else {
                                crate::locale::static_text(error.public_message()).to_owned()
                            };
                            view.forward_form_error = Some(message.clone());
                            view.status = Some(message.clone());
                            view.status_is_success = false;
                            if report_forward_save_error_immediately(error_code) {
                                failure_message = Some(message);
                            }
                        }
                    }
                    if let Some(message) = failure_message {
                        view.notify_forward_save_error(
                            message,
                            target_generation,
                            original_form_matches,
                            cx,
                        );
                    }
                    if forward_form_was_open
                        && view
                            .inputs
                            .as_ref()
                            .is_some_and(|inputs| !inputs.forward_form_open)
                    {
                        cx.emit(OperationsEvent::RootConfirmationChanged);
                    }
                    view.load_forwards(cx);
                    if view.forward_save_pending.is_some() {
                        view.reconcile_forward_save(cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn reconcile_forward_save(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(expected) = self.forward_save_pending.clone() else {
            return;
        };
        let form_identity = self.forward_form_identity();
        self.busy = true;
        let target_generation = self.target_generation;
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let id = expected.id.clone();
            let result = executor.run(move |_| async move {
                operations.port_forwards.get_definition(&id).await
            }).await;
            let _ = this.update(cx, |view, cx| {
                if view.forward_save_pending.as_ref() != Some(&expected) {
                    return;
                }
                view.busy = false;
                let original_form_matches = form_identity.is_some()
                    && view.forward_form_identity() == form_identity;
                let forward_form_was_open = view
                    .inputs
                    .as_ref()
                    .is_some_and(|inputs| inputs.forward_form_open);
                let mut failure_message = None;
                match result {
                    Ok(Some(actual)) if actual == expected => {
                        view.forward_save_pending = None;
                        view.forward_edit_expected = None;
                        view.forward_edit_was_active = false;
                        view.forward_edit_transient_id = None;
                        view.forward_add_host_expected = None;
                        view.forward_form_error = None;
                        if let Some(inputs) = view.inputs.as_mut() {
                            inputs.reset_forward_drafts();
                            inputs.forward_form_open = false;
                        }
                        view.status = Some(crate::locale::text(
                            "Verified: the definition was saved. It was not started automatically; start it from the list.",
                        ).to_string());
                        view.status_is_success = true;
                    }
                    Ok(None) => {
                        view.forward_save_pending = None;
                        let message = crate::locale::text(
                            "Verified: the original ID was not saved. The draft is retained; save again explicitly if needed. No automatic retry was made.",
                        )
                        .to_string();
                        view.forward_form_error = Some(message.clone());
                        view.status = Some(message.clone());
                        view.status_is_success = false;
                        failure_message = Some(message);
                    }
                    Ok(Some(_)) => {
                        let message = crate::locale::text(
                            "The saved content differs from this submission. Return to the list and review the current definition before editing again.",
                        )
                        .to_string();
                        view.forward_form_error = Some(message.clone());
                        view.status = Some(message.clone());
                        view.status_is_success = false;
                        failure_message = Some(message);
                    }
                    Err(error) => {
                        let message = crate::locale::text(
                            format!("The save result is still unknown; verification failed: {}", crate::locale::static_text(error.public_message())),
                        ).to_string();
                        view.forward_form_error = Some(message.clone());
                        view.status = Some(message.clone());
                        view.status_is_success = false;
                        failure_message = Some(message);
                    }
                }
                if let Some(message) = failure_message {
                    view.notify_forward_save_error(
                        message,
                        target_generation,
                        original_form_matches,
                        cx,
                    );
                }
                if forward_form_was_open
                    && view
                        .inputs
                        .as_ref()
                        .is_some_and(|inputs| !inputs.forward_form_open)
                {
                    cx.emit(OperationsEvent::RootConfirmationChanged);
                }
                view.load_forwards(cx);
                cx.notify();
            });
        }).detach();
        cx.notify();
    }

    pub(super) fn archive_forward_save_review(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.forward_save_pending.is_none() {
            return;
        }
        self.forward_save_pending = None;
        self.forward_edit_expected = None;
        self.forward_edit_was_active = false;
        self.forward_edit_transient_id = None;
        self.forward_add_host_expected = None;
        self.forward_form_error = None;
        let forward_form_was_open = self
            .inputs
            .as_ref()
            .is_some_and(|inputs| inputs.forward_form_open);
        if let Some(inputs) = self.inputs.as_mut() {
            inputs.reset_forward_drafts();
            inputs.forward_form_open = false;
        }
        if forward_form_was_open {
            cx.emit(OperationsEvent::RootConfirmationChanged);
        }
        self.status = Some(crate::locale::text(
            "The draft review was archived without confirming a successful save; current definitions were not modified.",
        ).to_string());
        self.status_is_success = false;
        self.load_forwards(cx);
        cx.notify();
    }

    #[allow(dead_code)]
    pub(super) fn retry_forward(&mut self, id: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let matched = self
            .forwards
            .data()
            .and_then(|rows| rows.iter().find(|row| row.forward.id == id))
            .cloned();
        let (persistent, transient_config, needs_stop) = match matched {
            Some(row) => (
                row.persistent,
                (!row.persistent).then_some(row.forward.config),
                row.forward.state == ForwardState::Failed,
            ),
            None => (true, None, true),
        };
        self.busy = true;
        let cancellation = self.begin_operation_mutation();
        let target_generation = self.target_generation;
        let cancellation_status = cancellation.clone();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |cancel| async move {
                    if needs_stop
                        && let Err(error) = operations.port_forwards.stop(&id).await
                        && error.public_code() != PublicErrorCode::NotFound
                    {
                        return Err(error);
                    }
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled("Retrying the port forward was cancelled"));
                    }
                    if persistent {
                        operations.port_forwards.start_definition(&id, cancel).await
                    } else if let Some(config) = transient_config {
                        operations.port_forwards.start(config, cancel).await
                    } else {
                        Err(AppError::not_found("The port forward definition does not exist"))
                    }
                })
                .await;
            let cancellation_requested = cancellation_status.is_cancelled();
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_operation_mutation();
                    match result {
                        Ok(snapshot) => view.set_forward_success_notice(
                            crate::locale::text(format!(
                                "Forward restarted: {}",
                                snapshot.actual_bind
                            ))
                            .to_string(),
                        ),
                        Err(error) => {
                            let message = mutation_error_message(error, cancellation_requested);
                            view.status = Some(message.clone());
                            view.status_is_success = false;
                            view.notify_forward_error(message, target_generation, cx);
                        }
                    }
                    view.load_forwards(cx);
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn start_saved_forward(&mut self, id: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        let cancellation = self.begin_operation_mutation();
        let target_generation = self.target_generation;
        let cancellation_status = cancellation.clone();
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |cancel| async move {
                    operations.port_forwards.start_definition(&id, cancel).await
                })
                .await;
            let cancellation_requested = cancellation_status.is_cancelled();
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_operation_mutation();
                    match result {
                        Ok(snapshot) => view.set_forward_success_notice(
                            crate::locale::text(format!(
                                "Forward started: {}",
                                snapshot.actual_bind
                            ))
                            .to_string(),
                        ),
                        Err(error) => {
                            let message = mutation_error_message(error, cancellation_requested);
                            view.status = Some(message.clone());
                            view.notify_forward_error(message, target_generation, cx);
                        }
                    }
                    view.load_forwards(cx);
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn request_delete_forward_definition(&mut self, id: String, cx: &mut Context<Self>) {
        if self.busy
            || !self.active
            || self.root_confirmation_active()
            || self.forwards.phase() != super::state::SectionPhase::Ready
        {
            return;
        }
        let Some(row) = self.forwards.data().and_then(|rows| {
            rows.iter().find(|row| {
                row.persistent
                    && row.forward.id == id
                    && (!self.section_selection.is_fixed()
                        || self.host_target.as_ref() == Some(&row.forward.config.host_id))
            })
        }) else {
            return;
        };
        self.forward_pending_delete = Some((
            PortForwardDefinition {
                id: row.forward.id.clone(),
                config: row.forward.config.clone(),
            },
            self.target_generation,
        ));
        self.status = None;
        cx.emit(OperationsEvent::RootConfirmationChanged);
        cx.notify();
    }

    pub(super) fn delete_forward_definition(
        &mut self,
        expected: PortForwardDefinition,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        if !self.active
            || !forward_delete_confirmation_current(
                &expected,
                self.forward_pending_delete.as_ref(),
                self.target_generation,
                self.forwards.phase(),
                self.forwards.data().map(Vec::as_slice),
            )
        {
            self.forward_pending_delete = None;
            self.status = Some(
                crate::locale::text(
                    "The tunnel target or definition changed. Refresh and select it again.",
                )
                .to_string(),
            );
            self.notify_forward_error(
                self.status.clone().unwrap_or_default(),
                self.target_generation,
                cx,
            );
            cx.emit(OperationsEvent::RootConfirmationChanged);
            cx.notify();
            return;
        }
        self.busy = true;
        self.forward_pending_delete = None;
        self.status = None;
        cx.emit(OperationsEvent::RootConfirmationChanged);
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        let target_generation = self.target_generation;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move {
                    operations
                        .port_forwards
                        .stop_definition_instance(&expected)
                        .await?;
                    operations.port_forwards.delete_definition(expected).await
                })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.busy = false;
                    let succeeded = result.is_ok();
                    let message = simple_result_message(result, "Forward definition deleted.");
                    if succeeded {
                        view.set_forward_success_notice(message);
                    } else {
                        view.status = Some(message.clone());
                        view.notify_forward_error(message, target_generation, cx);
                    }
                    view.load_forwards(cx);
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn stop_forward(&mut self, id: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = None;
        let operations = self.operations.clone();
        let executor = self.executor.clone();
        let target_generation = self.target_generation;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move { operations.port_forwards.stop(&id).await })
                .await;
            cx.update(|app| {
                let _ = this.update(app, |view, cx| {
                    view.busy = false;
                    let succeeded = result.is_ok();
                    let message = simple_result_message(result, "Port forward stopped.");
                    if succeeded {
                        view.set_forward_success_notice(message);
                    } else {
                        view.status = Some(message.clone());
                        view.notify_forward_error(message, target_generation, cx);
                    }
                    view.load_forwards(cx);
                });
            });
        })
        .detach();
        cx.notify();
    }
}

fn new_forward_failure_message(
    previous: Option<&[ManagedPortForwardSnapshot]>,
    current: &[ManagedPortForwardSnapshot],
    fixed_host: bool,
    host_id: Option<&dustterm_domain::identity::HostId>,
) -> Option<String> {
    let previous_states: std::collections::HashMap<_, _> = previous
        .unwrap_or_default()
        .iter()
        .map(|row| (row.forward.id.as_str(), row.forward.state))
        .collect();
    let failures = current
        .iter()
        .filter(|row| {
            row.forward.state == ForwardState::Failed
                && (!fixed_host || host_id == Some(&row.forward.config.host_id))
                && previous_states.get(row.forward.id.as_str()) != Some(&ForwardState::Failed)
        })
        .collect::<Vec<_>>();
    let first = failures.first()?;
    if failures.len() > 1 {
        Some(
            crate::locale::text(format!(
                "{} and {} other tunnels failed. Check the connection.",
                first.forward.config.name,
                failures.len() - 1
            ))
            .to_string(),
        )
    } else {
        Some(
            crate::locale::text(format!(
                "Tunnel {} failed. Check the connection.",
                first.forward.config.name
            ))
            .to_string(),
        )
    }
}

pub(super) fn tmux_session_creation_enabled(
    busy: bool,
    target_available: bool,
    capability: Option<&TmuxCapability>,
) -> bool {
    !busy && target_available && capability.is_some_and(|capability| capability.available)
}

pub(super) fn resolve_tmux_create_working_directory(
    input_value: &str,
    frozen_working_directory: Option<&str>,
) -> Option<String> {
    let input_value = input_value.trim();
    if input_value.is_empty() {
        frozen_working_directory.map(str::to_owned)
    } else {
        Some(input_value.to_owned())
    }
}

async fn run_server_tier_request(
    request: ServerMonitorTierRequest,
) -> dustterm_application::AppResult<Option<ServerInfoSnapshot>> {
    let ServerMonitorTierRequest {
        ticket,
        target,
        tier,
        operations,
        executor,
    } = request;
    run_section_request(executor, ticket.cancellation, move |cancel| async move {
        operations
            .server_info
            .snapshot(ServerInfoQuery { target, tier }, cancel)
            .await
    })
    .await
}

fn server_sample_is_immediate(
    configuration: &super::ServerMonitorConfiguration,
    observed_generation: Option<u64>,
    observed_immediate_revision: Option<u64>,
    observed_panel_active: bool,
    observed_section_visible: bool,
    last_sampled: Option<Instant>,
) -> bool {
    configuration.server_section_visible
        && configuration.panel_active
        && !server_monitor_paused_after_failures(configuration.consecutive_failures)
        && (observed_immediate_revision != Some(configuration.immediate_revision)
            || observed_generation != Some(configuration.server_generation)
            || !observed_panel_active
            || !observed_section_visible
            || last_sampled.is_none())
}

pub(super) fn plan_server_monitor_tiers(
    current: Option<&ServerInfoSnapshot>,
    now_unix_ms: u64,
) -> Vec<ServerInfoTier> {
    let Some(current) = current else {
        return vec![ServerInfoTier::Full];
    };
    let mut tiers = vec![ServerInfoTier::Fast];
    if sampled_tier_expired(
        current.sample_times.slow_at_unix_ms,
        now_unix_ms,
        Duration::from_secs(15),
    ) {
        tiers.push(ServerInfoTier::Slow);
    }
    if sampled_tier_expired(
        current.sample_times.static_info_at_unix_ms,
        now_unix_ms,
        Duration::from_secs(300),
    ) {
        tiers.push(ServerInfoTier::Static);
    }
    tiers
}

pub(super) const SERVER_MONITOR_MAX_CONSECUTIVE_FAILURES: u32 = 5;

pub(super) const fn server_monitor_paused_after_failures(consecutive_failures: u32) -> bool {
    consecutive_failures >= SERVER_MONITOR_MAX_CONSECUTIVE_FAILURES
}

pub(super) const fn next_server_monitor_failure_count(
    current: u32,
    code: dustterm_application::PublicErrorCode,
) -> u32 {
    match code {
        dustterm_application::PublicErrorCode::AuthenticationFailed
        | dustterm_application::PublicErrorCode::Unsupported
        | dustterm_application::PublicErrorCode::CapabilityNotSupported
        | dustterm_application::PublicErrorCode::NotFound
        | dustterm_application::PublicErrorCode::Invalid
        | dustterm_application::PublicErrorCode::ConfigurationCorrupt => {
            if current >= SERVER_MONITOR_MAX_CONSECUTIVE_FAILURES {
                current.saturating_add(1)
            } else {
                SERVER_MONITOR_MAX_CONSECUTIVE_FAILURES
            }
        }
        _ => current.saturating_add(1),
    }
}

pub(super) fn server_monitor_backoff_delay(
    base_interval: Duration,
    consecutive_failures: u32,
) -> Option<Duration> {
    if server_monitor_paused_after_failures(consecutive_failures) {
        return None;
    }
    if consecutive_failures == 0 {
        return Some(base_interval);
    }
    let backoff_secs = match consecutive_failures {
        1 => 3,
        2 => 6,
        3 => 12,
        _ => 30,
    };
    Some(base_interval.max(Duration::from_secs(backoff_secs)))
}

fn sampled_tier_expired(sampled_at_unix_ms: Option<u64>, now_unix_ms: u64, ttl: Duration) -> bool {
    let Some(sampled_at_unix_ms) = sampled_at_unix_ms else {
        return true;
    };
    if sampled_at_unix_ms > now_unix_ms {
        return true;
    }
    now_unix_ms.saturating_sub(sampled_at_unix_ms) >= ttl.as_millis().min(u64::MAX as u128) as u64
}

fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

fn merge_server_info_snapshot(
    previous: Option<ServerInfoSnapshot>,
    incoming: ServerInfoSnapshot,
) -> ServerInfoSnapshot {
    let Some(mut merged) = previous.filter(|previous| previous.target == incoming.target) else {
        return incoming;
    };
    let times = incoming.sample_times.clone();
    if times.fast_at_unix_ms.is_some() {
        merged.sample_times.fast_at_unix_ms = times.fast_at_unix_ms;
        merged.uptime_seconds = incoming.uptime_seconds;
        merged.cpu.usage_percent = incoming.cpu.usage_percent;
        merged.cpu.per_core_percent = incoming.cpu.per_core_percent;
        merged.cpu.load_average = incoming.cpu.load_average;
        merged.memory = incoming.memory;
        merged.network_counters = incoming.network_counters;
        merged.network_rates = incoming.network_rates;
        merged.network_probe_status = incoming.network_probe_status;
    }
    if times.slow_at_unix_ms.is_some() {
        merged.sample_times.slow_at_unix_ms = times.slow_at_unix_ms;
        merged.disks = incoming.disks;
        merged.process_count = incoming.process_count;
        merged.running_process_count = incoming.running_process_count;
        merged.processes = incoming.processes;
        merged.disk_probe_status = incoming.disk_probe_status;
        merged.process_probe_status = incoming.process_probe_status;
    }
    if times.static_info_at_unix_ms.is_some() {
        merged.sample_times.static_info_at_unix_ms = times.static_info_at_unix_ms;
        merged.hostname = incoming.hostname;
        merged.operating_system = incoming.operating_system;
        merged.architecture = incoming.architecture;
        merged.kernel = incoming.kernel;
        merged.cpu.model = incoming.cpu.model;
    }
    if times.gpu_at_unix_ms.is_some() {
        merged.sample_times.gpu_at_unix_ms = times.gpu_at_unix_ms;
        merged.gpus = incoming.gpus;
        merged.gpu_probe_status = incoming.gpu_probe_status;
    }
    if times.npu_at_unix_ms.is_some() {
        merged.sample_times.npu_at_unix_ms = times.npu_at_unix_ms;
        merged.npus = incoming.npus;
        merged.npu_probe_status = incoming.npu_probe_status;
    }
    merged.captured_at_unix_ms = incoming.captured_at_unix_ms;
    merged
}

fn mutation_error_message(error: AppError, cancellation_requested: bool) -> String {
    match error.public_code() {
        PublicErrorCode::OutcomeUnknown => crate::locale::static_text(error.public_message()).to_owned(),
        PublicErrorCode::Cancelled if cancellation_requested => crate::locale::text(
            "The use case returned a cancellation result; the remote action may have taken effect. Refreshing the original target.",
        )
        .to_string(),
        _ => crate::locale::static_text(error.public_message()).to_owned(),
    }
}

fn forward_delete_confirmation_current(
    expected: &PortForwardDefinition,
    pending: Option<&(PortForwardDefinition, u64)>,
    generation: u64,
    phase: super::state::SectionPhase,
    rows: Option<&[dustterm_application::operations::ManagedPortForwardSnapshot]>,
) -> bool {
    phase == super::state::SectionPhase::Ready
        && pending.is_some_and(|(definition, saved_generation)| {
            definition == expected && *saved_generation == generation
        })
        && rows.is_some_and(|rows| {
            rows.iter().any(|row| {
                row.persistent
                    && row.forward.id == expected.id
                    && row.forward.config == expected.config
            })
        })
}

fn container_operation_error(
    error: AppError,
    cancellation_requested: bool,
) -> ContainerOperationOutcome {
    let unknown = error.public_code() == PublicErrorCode::OutcomeUnknown
        || (error.public_code() == PublicErrorCode::Cancelled && cancellation_requested);
    let message = mutation_error_message(error, cancellation_requested);
    if unknown {
        ContainerOperationOutcome::Unknown(message)
    } else {
        ContainerOperationOutcome::Failed(message)
    }
}

fn container_operation_refresh_feedback(
    outcome: ContainerOperationOutcome,
    refreshed: bool,
) -> (String, bool) {
    if !refreshed {
        let message = match outcome {
            ContainerOperationOutcome::Applied => crate::locale::text(
                "The command completed, but refreshing the state failed. Refresh and verify before acting again.",
            ).to_string(),
            ContainerOperationOutcome::NoChange => crate::locale::text(
                "No change was applied, but refreshing failed. Refresh and verify before acting again.",
            ).to_string(),
            ContainerOperationOutcome::Failed(message) | ContainerOperationOutcome::Unknown(message) => format!(
                "{message}\n{}",
                crate::locale::text("Refreshing failed. Refresh and verify before acting again."),
            ),
        };
        return (message, true);
    }
    match outcome {
        ContainerOperationOutcome::Applied => (
            crate::locale::text("The command completed and the container list was refreshed.")
                .to_string(),
            false,
        ),
        ContainerOperationOutcome::NoChange => (
            crate::locale::text("No change was applied; the container list was refreshed.")
                .to_string(),
            false,
        ),
        ContainerOperationOutcome::Failed(message) => (message, true),
        ContainerOperationOutcome::Unknown(message) => (
            format!(
                "{message}\n{}",
                crate::locale::text(
                    "The list was refreshed. Verify the current state before acting again."
                ),
            ),
            true,
        ),
    }
}

fn mutation_message<T>(result: Result<T, AppError>) -> String
where
    T: HasRefreshRequired,
{
    match result {
        Ok(receipt) if receipt.refresh_required() => crate::locale::text(
            "The action completed; refresh failed and can be retried separately.",
        )
        .to_string(),
        Ok(_) => crate::locale::text("Action completed.").to_string(),
        Err(error) => crate::locale::static_text(error.public_message()).to_owned(),
    }
}

fn tmux_mutation_feedback(
    result: Result<TmuxMutationReceipt, AppError>,
    cancellation_requested: bool,
    compact: bool,
) -> Option<String> {
    match result {
        Ok(receipt) if compact && !receipt.refresh_required => None,
        Ok(receipt) => Some(mutation_message(Ok(receipt))),
        Err(error) => Some(mutation_error_message(error, cancellation_requested)),
    }
}

trait HasRefreshRequired {
    fn refresh_required(&self) -> bool;
}

impl HasRefreshRequired for TmuxMutationReceipt {
    fn refresh_required(&self) -> bool {
        self.refresh_required
    }
}

fn simple_result_message<T>(result: Result<T, AppError>, en: &str) -> String {
    result.map_or_else(
        |error| crate::locale::static_text(error.public_message()).to_owned(),
        |_| crate::locale::text(en).to_string(),
    )
}

fn kill_session_result_message(result: Result<bool, AppError>) -> String {
    match result {
        Ok(true) => crate::locale::text("tmux session ended.").to_string(),
        Ok(false) => {
            crate::locale::text("The tmux session no longer exists; no kill was performed.")
                .to_string()
        }
        Err(error) => crate::locale::static_text(error.public_message()).to_owned(),
    }
}

pub(super) fn compose_config_endpoint(
    host_id: Option<dustterm_domain::identity::HostId>,
    source_path: &str,
    working_directory: Option<&str>,
) -> Option<(FileEndpoint, String)> {
    let source_path = source_path.trim();
    if source_path.is_empty() || source_path.chars().any(char::is_control) {
        return None;
    }
    let working_directory = working_directory
        .map(str::trim)
        .filter(|dir| !dir.is_empty());
    match host_id {
        None => {
            let source = PathBuf::from(source_path);
            let path = if source.is_absolute() {
                source
            } else {
                let working_directory = PathBuf::from(working_directory?);
                if !working_directory.is_absolute() {
                    return None;
                }
                working_directory.join(source)
            };
            let selection_name = path.file_name()?.to_str()?.to_owned();
            Some((FileEndpoint::Local { path }, selection_name))
        }
        Some(host_id) => {
            let absolute_path = if source_path.starts_with('/') {
                source_path.to_owned()
            } else {
                let working_directory = working_directory?;
                if !working_directory.starts_with('/') {
                    return None;
                }
                format!("{}/{source_path}", working_directory.trim_end_matches('/'))
            };
            let path = RemotePath::parse(&absolute_path).ok()?;
            if !path.as_str().starts_with('/') {
                return None;
            }
            let selection_name = path.as_str().rsplit('/').next()?.to_owned();
            (!selection_name.is_empty())
                .then_some((FileEndpoint::Remote { host_id, path }, selection_name))
        }
    }
}

fn container_output_target_label(target: &ContainerTarget, container_name: Option<&str>) -> String {
    let host = target.host_id.as_ref().map_or_else(
        || crate::locale::text("local CLI").to_string(),
        |id| format!("host {id}"),
    );
    let name = container_name.unwrap_or("—");
    format!(
        "{} · {host} · {name} ({})",
        match target.runtime {
            ContainerRuntime::Docker => "Docker",
            ContainerRuntime::Podman => "Podman",
        },
        target.container_id,
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/operations_actions.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../tests/unit/operations_monitor.rs"]
mod monitor_tests;
