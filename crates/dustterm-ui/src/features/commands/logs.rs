//! Separate command history view in the terminal toolbar.

use std::{collections::HashMap, sync::Arc, time::Instant};

use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, SharedString,
    Subscription, Window,
    component::{
        WindowExt as _,
        button::ButtonVariant,
        input::{InputEvent, InputState},
    },
    div,
    prelude::*,
    px,
};
use dustterm_application::{
    AppError, ApplicationTaskExecutor, PublicErrorCode,
    commands::{
        CommandHistoryAvailability, CommandsService, SnippetExecutionService, SnippetRenderResult,
    },
    preferences::ThemeMode,
    sessions::UiSessionBinding,
};
use dustterm_domain::{
    commands::{CommandHistoryEntry, CommandHistorySource, CommandHistoryTarget},
    identity::{HostId, PaneId},
    sessions::{SessionInfo, SessionOwner, SessionTarget},
};
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use super::history_query::history_timestamp;
use super::history_query::{
    HistoryScope, PAGE_SIZE, page_window as logs_page_window, target_label,
};
use crate::theme::{ThemeTokens, UiMetrics};
use crate::ui_motion::{TargetDataEntrance, motion_allowed};

#[path = "logs/recordings.rs"]
mod recordings;
#[path = "logs/render_history.rs"]
mod render_history;

use recordings::RecordingsTabState;
pub(crate) use recordings::{LogsPanelTab, LogsRecordingEvent, format_byte_size};
#[cfg(test)]
use render_history::{
    format_history_metadata, history_count_label, history_entry_context,
    history_entry_context_detail, history_page_size, history_range_label, pagination_visible,
    source_options,
};

pub(super) const HISTORY_LIMIT: usize = 100;

const DEFERRED_MUTATION_LIMIT: usize = 4;

#[derive(Clone, Copy)]
pub(super) struct HistoryGeometry {
    pub(super) row_height: gpui_kit::Pixels,
    pub(super) header_height: gpui_kit::Pixels,
    pub(super) pagination_height: gpui_kit::Pixels,
}

impl HistoryGeometry {
    pub(super) fn from_metrics(metrics: UiMetrics) -> Self {
        Self {
            row_height: metrics.control_height + metrics.panel_padding + metrics.gap,
            header_height: metrics.control_height + metrics.gap / 2. + px(1.),
            pagination_height: metrics.control_height + metrics.panel_padding + px(1.),
        }
    }
}

#[derive(Clone, Debug)]
pub struct LogsTarget {
    binding: UiSessionBinding,
    scope: HistoryScope,
    target: CommandHistoryTarget,
    detail: String,
}

impl PartialEq for LogsTarget {
    fn eq(&self, other: &Self) -> bool {
        self.binding == other.binding && self.scope == other.scope && self.target == other.target
    }
}

impl Eq for LogsTarget {}

impl LogsTarget {
    pub(crate) fn binding(&self) -> &UiSessionBinding {
        &self.binding
    }

    pub fn from_ui_session(
        binding: UiSessionBinding,
        session: &SessionInfo,
        remote_host_id: Option<HostId>,
    ) -> Option<Self> {
        if binding.session_id != session.session_id || binding.owner != session.owner {
            return None;
        }
        Self::from_ui_target(binding, &session.target, remote_host_id)
    }

    pub fn from_ui_target(
        binding: UiSessionBinding,
        target: &SessionTarget,
        trusted_host: Option<HostId>,
    ) -> Option<Self> {
        let pane_id = match &binding.owner {
            SessionOwner::Ui { pane_id, .. } => pane_id.clone(),
            SessionOwner::Service { .. } => {
                return None;
            }
        };
        if let SessionTarget::Ssh(ssh_target) = target
            && trusted_host
                .as_ref()
                .is_some_and(|host_id| host_id != &ssh_target.host_id)
        {
            return None;
        }
        Some(Self::from_session_parts(
            binding,
            target,
            pane_id,
            trusted_host,
        ))
    }

    fn from_session_parts(
        binding: UiSessionBinding,
        session_target: &SessionTarget,
        pane_id: PaneId,
        remote_host_id: Option<HostId>,
    ) -> Self {
        let detail = match session_target {
            SessionTarget::Local(target) => target.program.to_string_lossy().into_owned(),
            SessionTarget::Ssh(target) => target.host_id.to_string(),
            SessionTarget::Telnet(target) => remote_host_id.as_ref().map_or_else(
                || format!("{}:{}", target.host, target.port),
                ToString::to_string,
            ),
            SessionTarget::Serial(target) => remote_host_id
                .as_ref()
                .map_or_else(|| target.device.display().to_string(), ToString::to_string),
            SessionTarget::Container(target) => target.container_id.clone(),
        };
        let (target, remote_host_id) = match session_target {
            SessionTarget::Local(_) => (CommandHistoryTarget::Local, None),
            SessionTarget::Ssh(target) => (
                CommandHistoryTarget::Ssh,
                remote_host_id.or_else(|| Some(target.host_id.clone())),
            ),
            SessionTarget::Telnet(_) => (CommandHistoryTarget::Telnet, remote_host_id),
            SessionTarget::Serial(_) => (CommandHistoryTarget::Serial, remote_host_id),
            SessionTarget::Container(_) => (CommandHistoryTarget::Container, None),
        };
        let scope = HistoryScope::pane(target, pane_id, remote_host_id);
        Self {
            binding,
            scope,
            target,
            detail,
        }
    }

    fn scope(&self) -> &HistoryScope {
        &self.scope
    }

    pub(crate) fn snippet_history_request(
        &self,
        limit: usize,
    ) -> dustterm_domain::commands::CommandHistoryListRequest {
        let scoped = self.scope.list_request(String::new(), None, limit);
        dustterm_domain::commands::CommandHistoryListRequest {
            pane_id: scoped.pane_id,
            limit: Some(limit),
            ..Default::default()
        }
    }

    pub(super) fn label(&self) -> SharedString {
        target_label(self.target)
    }

    pub(super) fn detail(&self) -> &str {
        &self.detail
    }

    pub(crate) fn with_pane_detail(mut self, pane_id: &PaneId, detail: String) -> Self {
        let matches_pane = matches!(
            &self.binding.owner,
            SessionOwner::Ui {
                pane_id: target_pane,
                ..
            } if target_pane == pane_id
        );
        if matches_pane && !detail.trim().is_empty() {
            self.detail = detail;
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HistoryReadKey {
    target: LogsTarget,
    query: String,
    source: Option<CommandHistorySource>,
}

#[derive(Clone, Debug)]
pub(crate) struct LogsTerminalFillCompleted {
    pub(crate) binding: UiSessionBinding,
    pub(crate) expected_focus: Option<FocusHandle>,
    pub(crate) generation: u64,
}

pub(super) struct HistoryFillOperation {
    generation: u64,
    pub(super) entry_id: String,
    target: LogsTarget,
    cancellation: CancellationToken,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HistoryFillStatus {
    Confirmed(String),
    Problem(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HistoryStatusPolicy {
    Replace,
    Preserve(u64),
}

#[derive(Clone, Debug)]
struct DeferredMutationOutcome {
    target: LogsTarget,
    message: MutationMessage,
}

#[derive(Clone, Debug)]
enum MutationMessage {
    Confirmed(String),
    Failed(String),
}

#[derive(Default)]
pub(super) struct HistoryFillFeedback {
    pub(super) generation: u64,
    pub(super) status: Option<HistoryFillStatus>,
    pub(super) unknown_target: Option<LogsTarget>,
}

impl HistoryFillFeedback {
    pub(super) fn begin_interaction(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1).max(1);
        if matches!(self.status, Some(HistoryFillStatus::Confirmed(_))) {
            self.status = None;
        }
        self.generation
    }

    fn confirm(&mut self, generation: u64, message: String) -> bool {
        if generation != self.generation {
            return false;
        }
        self.status = Some(HistoryFillStatus::Confirmed(message));
        true
    }

    fn fail(&mut self, message: String) {
        self.status = Some(HistoryFillStatus::Problem(message));
    }

    fn outcome_unknown(&mut self, target: LogsTarget) {
        self.unknown_target = Some(target);
        self.status = None;
    }
}

pub struct LogsView {
    pub(super) commands: Arc<CommandsService>,
    executor: ApplicationTaskExecutor,
    pub(super) terminal_fill_service: Option<Arc<SnippetExecutionService>>,
    pub(super) query: Entity<InputState>,
    pub(super) query_value: String,
    pub(super) target: Option<LogsTarget>,
    pub(super) host_display_names: HashMap<HostId, SharedString>,
    theme_mode: ThemeMode,
    pub(super) active: bool,
    pub(super) data_entrance: TargetDataEntrance,
    #[cfg_attr(not(test), allow(dead_code))]
    motion_allowed_for_test: Option<bool>,
    #[cfg_attr(not(test), allow(dead_code))]
    started_entrances_for_test: usize,
    #[cfg_attr(not(test), allow(dead_code))]
    stale_responses_rejected_for_test: usize,
    pub(super) source: Option<CommandHistorySource>,
    pub(super) page: usize,
    pub(super) page_size: usize,
    entries: Vec<CommandHistoryEntry>,
    history_snapshot_key: Option<HistoryReadKey>,
    pub(super) loading: bool,
    pub(super) error: Option<String>,
    pub(super) status: Option<String>,
    pub(super) copied_entry_id: Option<String>,
    pub(super) pending_clear_confirmation: Option<LogsTarget>,
    pub(super) fill_feedback: HistoryFillFeedback,
    pub(super) fill_operation: Option<HistoryFillOperation>,
    pub(super) clear_target_in_flight: Option<LogsTarget>,
    deferred_mutations: Vec<DeferredMutationOutcome>,
    generation: u64,
    read_key: Option<HistoryReadKey>,
    read_cancellation: Option<CancellationToken>,
    active_tab: LogsPanelTab,
    recordings: RecordingsTabState,
    _query_subscription: Subscription,
}

impl EventEmitter<LogsTerminalFillCompleted> for LogsView {}
impl EventEmitter<LogsRecordingEvent> for LogsView {}

impl LogsView {
    pub fn new(
        commands: Arc<CommandsService>,
        executor: ApplicationTaskExecutor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder(crate::locale::text("Search commands"))
        });
        let query_subscription =
            cx.subscribe_in(&query, window, |view, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change)
                    && view.query_value != view.query.read(cx).value()
                {
                    let query = view.query.read(cx).value().to_string();
                    view.set_query(query, cx);
                }
            });
        Self {
            commands,
            executor,
            terminal_fill_service: None,
            query,
            query_value: String::new(),
            target: None,
            host_display_names: HashMap::new(),
            theme_mode: ThemeMode::System,
            active: false,
            data_entrance: TargetDataEntrance::default(),
            motion_allowed_for_test: None,
            started_entrances_for_test: 0,
            stale_responses_rejected_for_test: 0,
            source: None,
            page: 1,
            page_size: PAGE_SIZE,
            entries: Vec::new(),
            history_snapshot_key: None,
            loading: false,
            error: None,
            status: None,
            copied_entry_id: None,
            pending_clear_confirmation: None,
            fill_feedback: HistoryFillFeedback::default(),
            fill_operation: None,
            clear_target_in_flight: None,
            deferred_mutations: Vec::new(),
            generation: 0,
            read_key: None,
            read_cancellation: None,
            active_tab: LogsPanelTab::History,
            recordings: RecordingsTabState::default(),
            _query_subscription: query_subscription,
        }
    }

    pub(crate) fn set_terminal_fill_service(
        &mut self,
        service: Option<Arc<SnippetExecutionService>>,
        cx: &mut Context<Self>,
    ) {
        self.terminal_fill_service = service;
        cx.notify();
    }

    pub(crate) fn terminal_fill_completion_is_current(
        &self,
        event: &LogsTerminalFillCompleted,
    ) -> bool {
        history_fill_completion_matches(
            self.active,
            self.fill_feedback.generation,
            self.target.as_ref(),
            self.fill_operation.is_some(),
            self.fill_feedback.unknown_target.is_some(),
            event,
        )
    }

    pub fn set_host_display_names(
        &mut self,
        names: HashMap<HostId, SharedString>,
        cx: &mut Context<Self>,
    ) {
        if self.host_display_names != names {
            self.host_display_names = names;
            cx.notify();
        }
    }

    pub fn refresh_locale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |input, cx| {
            input.set_placeholder(crate::locale::text("Search commands"), window, cx)
        });
        cx.notify();
    }

    pub fn set_target(&mut self, target: Option<LogsTarget>, cx: &mut Context<Self>) {
        if self.target == target {
            let detail_changed = self
                .target
                .as_ref()
                .zip(target.as_ref())
                .is_some_and(|(current, next)| current.detail != next.detail);
            if detail_changed {
                self.target = target;
                cx.notify();
            }
            return;
        }
        self.cancel_read();
        self.cancel_terminal_fill();
        self.fill_feedback.begin_interaction();
        self.deferred_mutations.clear();
        self.generation = self.generation.wrapping_add(1).max(1);
        self.target = target;
        self.entries.clear();
        self.history_snapshot_key = None;
        self.page = 1;
        self.loading = false;
        self.error = None;
        self.status = None;
        self.copied_entry_id = None;
        self.pending_clear_confirmation = None;
        let has_target = self.target.is_some();
        let allow_motion = has_target && self.data_motion_allowed(cx.reduce_motion());
        self.data_entrance
            .target_changed(has_target, allow_motion, Instant::now());
        if self.active {
            self.reload_history(cx);
        }
        cx.notify();
    }

    pub fn set_theme_mode(&mut self, mode: ThemeMode, cx: &mut Context<Self>) {
        if self.theme_mode != mode {
            self.theme_mode = mode;
            cx.notify();
        }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            self.loading = false;
            self.deliver_deferred_mutations(cx);
            self.reload_history(cx);
            if self.recordings.service.is_some()
                && (self.active_tab == LogsPanelTab::Recordings || !self.recordings.loaded)
            {
                self.reload_recordings(cx);
            }
        } else {
            self.cancel_terminal_fill();
            self.fill_feedback.begin_interaction();
            self.copied_entry_id = None;
            self.pending_clear_confirmation = None;
            self.recordings.clear_transient_state();
            self.data_entrance.settle();
        }
        cx.notify();
    }

    fn deliver_deferred_mutations(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.target.clone() else {
            return;
        };
        let delivered = self
            .deferred_mutations
            .iter()
            .position(|outcome| outcome.target == target)
            .map(|index| self.deferred_mutations.remove(index));
        let Some(outcome) = delivered else {
            return;
        };
        match outcome.message {
            MutationMessage::Confirmed(text) => {
                let interaction = self.fill_feedback.begin_interaction();
                self.status = Some(text.clone());
                self.fill_feedback.confirm(interaction, text);
            }
            MutationMessage::Failed(error) => {
                self.error = Some(error);
            }
        }
        cx.notify();
    }

    fn data_motion_allowed(&self, reduce_motion: bool) -> bool {
        if reduce_motion {
            return false;
        }
        if cfg!(test)
            && let Some(allowed) = self.motion_allowed_for_test
        {
            return allowed;
        }
        motion_allowed(false)
    }

    pub(super) fn copy_entry(&mut self, entry_id: &str, cx: &mut Context<Self>) {
        if !self.history_snapshot_is_current() {
            return;
        }
        let Some(target) = self.target.as_ref().filter(|_| self.active) else {
            return;
        };
        let Some(command) = self
            .entries
            .iter()
            .find(|entry| entry.id == entry_id && target.scope().contains_entry(entry))
            .map(|entry| entry.command.clone())
        else {
            return;
        };
        self.fill_feedback.begin_interaction();
        cx.write_to_clipboard(ClipboardItem::new_string(command));
        self.copied_entry_id = Some(entry_id.to_owned());
        self.status = Some(crate::locale::text("Command copied").to_string());
        cx.notify();
    }

    pub(super) fn save_entry_as_snippet(&mut self, entry_id: &str, cx: &mut Context<Self>) -> bool {
        if !self.history_snapshot_is_current() {
            return false;
        }
        let Some(target) = self.target.as_ref().filter(|_| self.active) else {
            return false;
        };
        let Some(command) = self
            .entries
            .iter()
            .find(|entry| entry.id == entry_id && target.scope().contains_entry(entry))
            .map(|entry| entry.command.clone())
            .filter(|command| !command.trim().is_empty())
        else {
            return false;
        };
        cx.emit(LogsRecordingEvent::SaveCommandAsSnippet { command });
        true
    }

    pub(super) fn dismiss_fill_problem(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.fill_feedback.status,
            Some(HistoryFillStatus::Problem(_))
        ) {
            self.fill_feedback.status = None;
            cx.notify();
        }
    }

    pub(super) fn fill_entry(
        &mut self,
        entry_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.active
            || self.loading
            || !self.history_snapshot_is_current()
            || self.clear_target_in_flight.is_some()
            || self.fill_operation.is_some()
            || self.fill_feedback.unknown_target.is_some()
        {
            return;
        }
        let (Some(target), Some(service)) =
            (self.target.clone(), self.terminal_fill_service.clone())
        else {
            return;
        };
        let Some(command) = self
            .entries
            .iter()
            .find(|entry| entry.id == entry_id && target.scope().contains_entry(entry))
            .map(|entry| entry.command.clone())
            .filter(|command| history_fill_command_is_valid(command))
        else {
            return;
        };

        let generation = self.fill_feedback.begin_interaction();
        let binding = target.binding().clone();
        let expected_focus = window.focused(cx);
        let cancellation = CancellationToken::new();
        self.fill_operation = Some(HistoryFillOperation {
            generation,
            entry_id: entry_id.to_owned(),
            target: target.clone(),
            cancellation: cancellation.clone(),
        });
        let executor = self.executor.clone();
        cx.spawn_in(window, async move |this, cx| {
            let fill_binding = binding.clone();
            let result = executor
                .run_cancellable(cancellation, move |operation_cancellation| async move {
                    service
                        .fill_direct(
                            SnippetRenderResult {
                                command,
                                sensitive: false,
                            },
                            fill_binding,
                            operation_cancellation,
                        )
                        .await
                        .map(|_| ())
                })
                .await;
            let _ = cx.update(|_, app| {
                let _ = this.update(app, |view, cx| {
                    if !view.fill_operation.as_ref().is_some_and(|operation| {
                        operation.generation == generation && operation.target == target
                    }) {
                        return;
                    }
                    view.fill_operation = None;
                    let same_target = view.target.as_ref() == Some(&target);
                    match result {
                        Ok(()) => {
                            let current = view.fill_feedback.confirm(
                                generation,
                                crate::locale::text(
                                    "Command filled in the original terminal; you can keep editing",
                                )
                                .to_string(),
                            );
                            if same_target && view.active && current {
                                cx.emit(LogsTerminalFillCompleted {
                                    binding,
                                    expected_focus,
                                    generation,
                                });
                            }
                        }
                        Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                            view.fill_feedback.outcome_unknown(target);
                        }
                        Err(error) if error.public_code() == PublicErrorCode::Cancelled => {
                            view.fill_feedback
                                .fail(crate::locale::text("Terminal fill cancelled").to_string());
                        }
                        Err(error) => {
                            view.fill_feedback.fail(crate::locale::static_text(error.public_message()).to_owned());
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn cancel_terminal_fill(&mut self) {
        if let Some(operation) = self.fill_operation.as_ref() {
            operation.cancellation.cancel();
        }
    }

    fn defer_mutation_outcome(&mut self, outcome: DeferredMutationOutcome) {
        if let Some(existing) = self
            .deferred_mutations
            .iter_mut()
            .find(|existing| existing.target == outcome.target)
        {
            *existing = outcome;
            return;
        }
        if self.deferred_mutations.len() >= DEFERRED_MUTATION_LIMIT {
            self.deferred_mutations.remove(0);
        }
        self.deferred_mutations.push(outcome);
    }

    pub(super) fn history_snapshot_is_current(&self) -> bool {
        let Some(target) = self.target.as_ref() else {
            return false;
        };
        self.history_snapshot_key.as_ref().is_some_and(|trusted| {
            trusted.target == *target
                && trusted.query == self.query_value
                && trusted.source == self.source
        })
    }

    pub(super) fn displayed_entries(&self) -> &[CommandHistoryEntry] {
        if self.history_snapshot_is_current() {
            &self.entries
        } else {
            &[]
        }
    }

    /// The commands of earlier runs can be read only while the vault is open.
    pub fn key_vault_changed(&mut self, cx: &mut Context<Self>) {
        if self.active {
            self.reload_history(cx);
        }
    }

    pub(super) fn reload_history(&mut self, cx: &mut Context<Self>) {
        self.reload_history_with(cx, HistoryStatusPolicy::Replace);
    }

    fn reload_history_after_mutation(&mut self, interaction: u64, cx: &mut Context<Self>) {
        self.reload_history_with(cx, HistoryStatusPolicy::Preserve(interaction));
    }

    fn reload_history_with(&mut self, cx: &mut Context<Self>, status_policy: HistoryStatusPolicy) {
        let Some(target) = self.target.clone() else {
            self.cancel_read();
            self.entries.clear();
            self.history_snapshot_key = None;
            self.loading = false;
            return;
        };
        let request_key = HistoryReadKey {
            target,
            query: self.query_value.clone(),
            source: self.source,
        };
        if !self.active {
            if self
                .read_key
                .as_ref()
                .is_some_and(|current| current != &request_key)
            {
                self.cancel_read();
                self.generation = self.generation.wrapping_add(1).max(1);
                self.loading = false;
            }
            return;
        }
        if self.clear_target_in_flight.as_ref() == Some(&request_key.target) {
            self.loading = true;
            cx.notify();
            return;
        }
        if self.read_key.as_ref() == Some(&request_key)
            && self
                .read_cancellation
                .as_ref()
                .is_some_and(|cancellation| !cancellation.is_cancelled())
        {
            return;
        }

        self.cancel_read();
        self.generation = self.generation.wrapping_add(1).max(1);
        let generation = self.generation;
        let cancellation = CancellationToken::new();
        self.read_cancellation = Some(cancellation.clone());
        self.read_key = Some(request_key.clone());
        let request = request_key.target.scope().list_request(
            request_key.query.clone(),
            request_key.source,
            HISTORY_LIMIT,
        );
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        let entrance_epoch = self.data_entrance.epoch();
        self.loading = true;
        self.error = None;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation, move |operation_cancellation| async move {
                    if operation_cancellation.is_cancelled() {
                        return Err(AppError::cancelled("History search was cancelled"));
                    }
                    let result = commands.list_history(request).await;
                    if operation_cancellation.is_cancelled() {
                        return Err(AppError::cancelled("History search was cancelled"));
                    }
                    result
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.response_is_current(generation, &request_key) {
                    if cfg!(test) {
                        view.stale_responses_rejected_for_test =
                            view.stale_responses_rejected_for_test.saturating_add(1);
                    }
                    return;
                }
                view.loading = false;
                view.read_key = None;
                view.read_cancellation = None;
                match result {
                    Ok(entries) => {
                        view.entries = entries.into_iter().take(HISTORY_LIMIT).collect();
                        view.history_snapshot_key = Some(request_key.clone());
                        view.page =
                            logs_page_window(view.page, view.entries.len(), view.page_size).0;
                        if status_policy == HistoryStatusPolicy::Replace {
                            view.status = None;
                        }
                        let animate = view.active
                            && view.data_entrance.awaiting_result()
                            && view.data_entrance.allows_motion()
                            && view.data_motion_allowed(cx.reduce_motion());
                        let entrance_started =
                            view.data_entrance
                                .ready(entrance_epoch, Instant::now(), animate);
                        if cfg!(test) && entrance_started {
                            view.started_entrances_for_test =
                                view.started_entrances_for_test.saturating_add(1);
                        }
                    }
                    Err(error) => {
                        view.error = Some(crate::locale::static_text(error.public_message()).to_owned());
                        if let HistoryStatusPolicy::Preserve(interaction) = status_policy
                            && view.fill_feedback.generation == interaction
                        {
                            view.status = None;
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn delete_entry(&mut self, requested_entry_id: &str, cx: &mut Context<Self>) {
        if !self.active
            || self.loading
            || !self.history_snapshot_is_current()
            || self.clear_target_in_flight.is_some()
        {
            return;
        }
        let Some(target) = self.target.clone() else {
            return;
        };
        let Some(entry_id) = self
            .entries
            .iter()
            .find(|entry| entry.id == requested_entry_id && target.scope().contains_entry(entry))
            .map(|entry| entry.id.clone())
        else {
            return;
        };
        self.fill_feedback.begin_interaction();
        self.copied_entry_id = None;
        self.pending_clear_confirmation = None;
        let interaction = self.fill_feedback.generation;
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        self.loading = true;
        self.error = None;
        self.status = Some(crate::locale::text("Deleting history entry…").to_string());
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled("History deletion was cancelled"));
                    }
                    let result = commands.delete_history(entry_id).await;
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled("Deleting command history was not confirmed"));
                    }
                    result
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.operation_target_is_current(&target) {
                    let message = match result {
                        Ok(true) => MutationMessage::Confirmed(
                            crate::locale::text("History entry deleted").to_string(),
                        ),
                        Ok(false) => MutationMessage::Confirmed(
                            crate::locale::text("History entry no longer exists").to_string(),
                        ),
                        Err(error) => MutationMessage::Failed(crate::locale::static_text(error.public_message()).to_owned()),
                    };
                    view.defer_mutation_outcome(DeferredMutationOutcome { target, message });
                    return;
                }
                match result {
                    Ok(true) => {
                        if view.fill_feedback.generation == interaction {
                            view.status =
                                Some(crate::locale::text("History entry deleted").to_string());
                        }
                        view.reload_history_after_mutation(interaction, cx);
                    }
                    Ok(false) => {
                        if view.fill_feedback.generation == interaction {
                            view.status = Some(
                                crate::locale::text("History entry no longer exists").to_string(),
                            );
                        }
                        view.reload_history_after_mutation(interaction, cx);
                    }
                    Err(error) => {
                        view.loading = false;
                        view.status = None;
                        view.error = Some(crate::locale::static_text(error.public_message()).to_owned());
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn arm_clear_history_confirmation(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<LogsTarget> {
        let available = matches!(
            self.commands.history_availability(),
            CommandHistoryAvailability::Available
        );
        if !self.active
            || !available
            || self.loading
            || self.clear_target_in_flight.is_some()
            || !self.history_snapshot_is_current()
            || self.entries.is_empty()
        {
            return None;
        }
        let target = self.target.clone()?;
        self.pending_clear_confirmation = Some(target.clone());
        cx.notify();
        Some(target)
    }

    pub(super) fn request_clear_history_confirmation(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(target) = self.arm_clear_history_confirmation(cx) else {
            return false;
        };
        let theme = ThemeTokens::current(window, cx).for_tool_panel();
        let entity = cx.entity().clone();
        let target_label = target.label();
        let target_detail = target.detail().to_owned();
        let expected_target = target;
        window.open_alert_dialog(cx, move |alert, _, _| {
            let confirm_entity = entity.clone();
            let cancel_entity = entity.clone();
            let close_entity = entity.clone();
            let confirm_target = expected_target.clone();
            alert
                .bg(theme.floating_surface)
                .rounded(theme.radius_dialog)
                .title(crate::locale::text(
                    "Clear command history?",
                ))
                .description(crate::locale::text(
                    "This will clear all command history for the current terminal regardless of active search filters. This action cannot be undone.",
                ))
                .child(
                    div()
                        .w_full()
                        .px(theme.metrics.panel_padding)
                        .py(theme.metrics.gap)
                        .rounded(theme.radius)
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .flex()
                        .items_center()
                        .gap(theme.metrics.gap)
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(theme.text_xs)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(theme.foreground)
                                .child(target_label.clone()),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .truncate()
                                .text_size(theme.text_xs)
                                .text_color(theme.muted)
                                .child(target_detail.clone()),
                        ),
                )
                .confirm()
                .cancel_text(crate::locale::text("Cancel"))
                .ok_text(crate::locale::text("Clear history"))
                .ok_variant(ButtonVariant::Danger)
                .on_ok(move |_, _, app| {
                    confirm_entity.update(app, |view, cx| {
                        view.confirm_clear_history(&confirm_target, cx);
                    });
                    true
                })
                .on_cancel(move |_, _, app| {
                    cancel_entity.update(app, |view, cx| {
                        view.cancel_clear_history_confirmation(cx);
                    });
                    true
                })
                .on_close(move |_, _, app| {
                    close_entity.update(app, |view, cx| {
                        view.cancel_clear_history_confirmation(cx);
                    });
                })
        });
        true
    }

    pub(super) fn cancel_clear_history_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.pending_clear_confirmation.take().is_some() {
            cx.notify();
        }
    }

    pub(super) fn confirm_clear_history(
        &mut self,
        expected_target: &LogsTarget,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(pending) = self.pending_clear_confirmation.take() else {
            return false;
        };
        if pending != *expected_target || self.target.as_ref() != Some(&pending) {
            cx.notify();
            return false;
        }
        self.clear_history(cx);
        true
    }

    fn clear_history(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.target.clone() else {
            return;
        };
        if self.loading
            || !self.history_snapshot_is_current()
            || self.clear_target_in_flight.is_some()
            || !self.active
        {
            return;
        }
        self.fill_feedback.begin_interaction();
        self.copied_entry_id = None;
        self.pending_clear_confirmation = None;
        let interaction = self.fill_feedback.generation;
        let scope = target.scope().clone();
        let request = scope.clear_request();
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        self.clear_target_in_flight = Some(target.clone());
        self.cancel_read();
        self.generation = self.generation.wrapping_add(1).max(1);
        self.loading = true;
        self.error = None;
        self.status = Some(crate::locale::text("Clearing history…").to_string());
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled("History cleanup was cancelled"));
                    }
                    let result = commands.clear_history(request).await;
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled("Clearing command history was not confirmed"));
                    }
                    result
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.clear_target_in_flight.as_ref() != Some(&target) {
                    return;
                }
                view.clear_target_in_flight = None;
                if view.operation_target_is_current(&target) {
                    match result {
                        Ok(count) => {
                            view.loading = false;
                            if view.fill_feedback.generation == interaction {
                                view.status = Some(
                                    crate::locale::text(format!("Cleared {count} history entries"))
                                        .to_string(),
                                );
                            }
                            view.reload_history_after_mutation(interaction, cx);
                        }
                        Err(error) => {
                            view.loading = false;
                            view.status = None;
                            view.error = Some(crate::locale::static_text(error.public_message()).to_owned());
                        }
                    }
                } else {
                    view.loading = false;
                    let message = match result {
                        Ok(count) => MutationMessage::Confirmed(
                            crate::locale::text(format!("Cleared {count} history entries"))
                                .to_string(),
                        ),
                        Err(error) => MutationMessage::Failed(crate::locale::static_text(error.public_message()).to_owned()),
                    };
                    view.defer_mutation_outcome(DeferredMutationOutcome { target, message });
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set_query(&mut self, query: String, cx: &mut Context<Self>) {
        if self.query_value == query {
            return;
        }
        self.fill_feedback.begin_interaction();
        self.status = None;
        self.copied_entry_id = None;
        self.query_value = query;
        self.page = 1;
        self.reload_history(cx);
    }

    pub(super) fn set_source(
        &mut self,
        source: Option<CommandHistorySource>,
        cx: &mut Context<Self>,
    ) {
        if self.source == source {
            return;
        }
        self.fill_feedback.begin_interaction();
        self.status = None;
        self.copied_entry_id = None;
        self.source = source;
        self.page = 1;
        self.reload_history(cx);
    }

    pub(super) fn has_active_filters(&self) -> bool {
        !self.query_value.trim().is_empty() || self.source.is_some()
    }

    pub(super) fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_feedback.begin_interaction();
        self.status = None;
        self.copied_entry_id = None;
        self.query_value.clear();
        self.page = 1;
        self.query.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
        });
        self.reload_history(cx);
        cx.notify();
    }

    pub(super) fn clear_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.query_value.is_empty() && self.source.is_none() {
            return;
        }
        self.fill_feedback.begin_interaction();
        self.status = None;
        self.copied_entry_id = None;
        self.query_value.clear();
        self.source = None;
        self.page = 1;
        self.query.update(cx, |input, cx| {
            input.set_value(String::new(), window, cx);
        });
        self.reload_history(cx);
        cx.notify();
    }

    pub(super) fn set_page(&mut self, page: usize, cx: &mut Context<Self>) {
        if !self.history_snapshot_is_current() {
            return;
        }
        let (page, _, _) = logs_page_window(page, self.entries.len(), self.page_size);
        if self.page != page {
            self.fill_feedback.begin_interaction();
            self.status = None;
            self.copied_entry_id = None;
            self.page = page;
            cx.notify();
        }
    }

    fn response_is_current(&self, generation: u64, request: &HistoryReadKey) -> bool {
        response_matches_request(self.generation, generation, self.read_key.as_ref(), request)
    }

    fn operation_target_is_current(&self, target: &LogsTarget) -> bool {
        operation_matches_target(self.active, self.target.as_ref(), target)
    }

    fn cancel_read(&mut self) {
        if let Some(cancellation) = self.read_cancellation.take() {
            cancellation.cancel();
        }
        self.read_key = None;
    }
}

fn response_matches_request(
    current_generation: u64,
    request_generation: u64,
    current_request: Option<&HistoryReadKey>,
    request: &HistoryReadKey,
) -> bool {
    current_generation == request_generation && current_request == Some(request)
}

fn operation_matches_target(
    active: bool,
    current_target: Option<&LogsTarget>,
    request_target: &LogsTarget,
) -> bool {
    active && current_target == Some(request_target)
}

pub(super) fn history_fill_command_is_valid(command: &str) -> bool {
    let command = command.trim();
    !command.is_empty() && !command.contains(['\r', '\n'])
}

fn history_fill_completion_matches(
    active: bool,
    generation: u64,
    target: Option<&LogsTarget>,
    operation_pending: bool,
    outcome_unknown: bool,
    event: &LogsTerminalFillCompleted,
) -> bool {
    active
        && generation == event.generation
        && !operation_pending
        && !outcome_unknown
        && target.is_some_and(|target| target.binding() == &event.binding)
}

#[cfg(test)]
#[path = "../../../tests/unit/command_logs.rs"]
mod tests;
