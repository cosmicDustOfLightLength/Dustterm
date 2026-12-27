//! Links terminal suggestions to Root; one controller owns the input state and checks.

use crate::features::commands::inline_suggestions::appendable_suffix;
pub use crate::features::commands::inline_suggestions::{
    InlineSuggestionController, TerminalSuggestionAcceptance,
};
mod menu;
use dustterm_application::{
    AppResult,
    commands::{CommandsService, TerminalSuggestionProgress, TerminalSuggestionQuery},
    executor::ApplicationTaskExecutor,
    preferences::{
        TerminalCommandSuggestionMenuShortcut, TerminalCommandSuggestionPresentation,
        TerminalInlineSuggestionAcceptKey, TerminalInlineSuggestionSettings,
    },
    sessions::{
        ShellEditingAvailability, ShellEditingShell, ShellEditingSnapshot,
        ShellEditingUnavailableReason, TerminalCommandContext, TerminalCommandContextVersion,
        UiInputProjection, UiSessionBinding, UiTerminalInputRequest,
    },
};
use dustterm_domain::commands::{
    CommandHistoryTarget, CommandSuggestionActivation, CommandSuggestionCandidate,
    CommandSuggestionFeedbackAction, CommandSuggestionFeedbackRequest, SuggestionQueryMode,
    SuggestionSourceState,
};
use dustterm_domain::sessions::{SessionOwner, SessionTarget};
use dustterm_terminal::input::{KeyPhase, TerminalKey, TerminalKeyEvent};
pub use menu::{
    TerminalCommandSuggestionMenu, TerminalCommandSuggestionMenuEvent,
    TerminalCommandSuggestionMenuKey, TerminalSuggestionMenuProjection,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub struct TerminalSuggestionJob {
    query: TerminalSuggestionQuery,
    request_cancellation: CancellationToken,
    snapshot: Option<ShellEditingSnapshot>,
}

pub struct TerminalSuggestionSnapshotJob {
    pub binding: UiSessionBinding,
    pub request_generation: u64,
    pub cancellation: CancellationToken,
}

struct PendingSnapshot {
    binding: UiSessionBinding,
    generation: u64,
    mode: SuggestionQueryMode,
    cancellation: CancellationToken,
    previous_input: Option<DismissedSuggestionInput>,
}

#[derive(Clone, Eq, PartialEq)]
struct DismissedSuggestionInput {
    binding: UiSessionBinding,
    prompt_epoch: u64,
    input: String,
    cursor: usize,
}

impl DismissedSuggestionInput {
    fn from_snapshot(snapshot: &ShellEditingSnapshot) -> Self {
        Self {
            binding: snapshot.binding.clone(),
            prompt_epoch: snapshot.context.prompt_epoch,
            input: snapshot.input.clone(),
            cursor: snapshot.cursor,
        }
    }
}

enum DismissedSuggestion {
    Confirmed(DismissedSuggestionInput),
    PendingInput(UiSessionBinding),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InlineSuggestionGhost {
    pub binding: dustterm_application::sessions::UiSessionBinding,
    pub expected_context: TerminalCommandContextVersion,
    pub request_generation: u64,
    pub candidate_id: String,
    pub text: String,
}

pub enum AcceptanceInputProgress {
    Next { event_index: usize },
    Complete {
        follow_up: Option<Box<TerminalSuggestionJob>>,
    },
    Invalidated,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TerminalSuggestionQueryState {
    #[default]
    Closed,
    Loading,
    Ready,
    Empty,
    Failed,
    Unavailable(ShellEditingUnavailableReason),
    InputTooLong,
}

struct PendingAcceptance {
    acceptance: TerminalSuggestionAcceptance,
    expected_context: TerminalCommandContextVersion,
    next_event_index: usize,
    input_in_flight: bool,
}

#[derive(Default)]
pub struct TerminalCommandSuggestionBridge {
    controller: InlineSuggestionController,
    settings: Option<TerminalInlineSuggestionSettings>,
    pending_acceptance: Option<PendingAcceptance>,
    query_state: TerminalSuggestionQueryState,
    pending_snapshot: Option<PendingSnapshot>,
    next_snapshot_generation: u64,
    confirmed_snapshot: Option<ShellEditingSnapshot>,
    dismissed_suggestion: Option<DismissedSuggestion>,
    progress_final: bool,
    partial_failure: bool,
}

impl TerminalCommandSuggestionBridge {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_settings(&mut self, settings: Option<TerminalInlineSuggestionSettings>) {
        let changed = self.settings != settings;
        self.settings = settings;
        if changed || !self.is_enabled() {
            self.clear();
        }
    }

    pub fn observe_context(&mut self, context: Option<&TerminalCommandContext>) -> bool {
        if !self.is_enabled() {
            self.clear();
            return false;
        }
        let Some(context) = context else {
            self.clear();
            return false;
        };
        if let Some(pending) = self.pending_acceptance.as_ref() {
            let binding = binding_for_context(context);
            if pending.acceptance.binding != binding
                || pending.expected_context != context.version()
            {
                self.clear();
                return false;
            }
        }
        if self.pending_snapshot.as_ref().is_some_and(|pending| {
            pending.binding == binding_for_context(context)
                && context.prompt_ready
                && !context.alternate_screen
        }) {
            return true;
        }
        if self.confirmed_snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.binding == binding_for_context(context)
                && snapshot.context == context.version()
                && context.prompt_ready
                && !context.alternate_screen
        }) {
            return true;
        }
        self.controller.observe_context(context)
    }

    pub fn request(
        &mut self,
        context: &TerminalCommandContext,
        input: String,
        cursor: usize,
        mode: SuggestionQueryMode,
    ) -> Option<TerminalSuggestionJob> {
        if self.pending_acceptance.is_some() {
            self.clear();
            return None;
        }
        if !self.mode_enabled(mode) {
            self.clear();
            return None;
        }
        let Some((query, request_cancellation)) =
            self.controller.update_input(context, input, cursor, mode)
        else {
            self.query_state = TerminalSuggestionQueryState::Closed;
            return None;
        };
        self.query_state = TerminalSuggestionQueryState::Loading;
        Some(TerminalSuggestionJob {
            query,
            request_cancellation,
            snapshot: None,
        })
    }

    pub fn begin_snapshot(
        &mut self,
        binding: UiSessionBinding,
        mode: SuggestionQueryMode,
    ) -> Option<TerminalSuggestionSnapshotJob> {
        if self.pending_acceptance.is_some() || !self.mode_enabled(mode) {
            return None;
        }
        let previous_input = if mode != SuggestionQueryMode::Menu || self.controller.is_suspended()
        {
            None
        } else {
            self.confirmed_snapshot
                .as_ref()
                .filter(|snapshot| snapshot.binding == binding)
                .map(DismissedSuggestionInput::from_snapshot)
                .or_else(|| match self.dismissed_suggestion.as_ref() {
                    Some(DismissedSuggestion::Confirmed(input)) if input.binding == binding => {
                        Some(input.clone())
                    }
                    _ => None,
                })
        };
        if mode == SuggestionQueryMode::Menu {
            self.dismissed_suggestion = None;
        }
        self.cancel_pending_snapshot();
        self.controller.cancel_query();
        self.confirmed_snapshot = None;
        self.partial_failure = false;
        self.progress_final = false;
        self.next_snapshot_generation = self.next_snapshot_generation.wrapping_add(1).max(1);
        let generation = self.next_snapshot_generation | (1_u64 << 63);
        let cancellation = CancellationToken::new();
        self.pending_snapshot = Some(PendingSnapshot {
            binding: binding.clone(),
            generation,
            mode,
            cancellation: cancellation.clone(),
            previous_input,
        });
        self.query_state = TerminalSuggestionQueryState::Loading;
        Some(TerminalSuggestionSnapshotJob {
            binding,
            request_generation: generation,
            cancellation,
        })
    }

    pub fn snapshot_is_current(&self, generation: u64, binding: &UiSessionBinding) -> bool {
        self.pending_snapshot.as_ref().is_some_and(|pending| {
            pending.generation == generation
                && &pending.binding == binding
                && !pending.cancellation.is_cancelled()
        })
    }

    pub fn snapshot_received(
        &mut self,
        generation: u64,
        context: &TerminalCommandContext,
        snapshot: ShellEditingSnapshot,
    ) -> Option<TerminalSuggestionJob> {
        if !self.snapshot_is_current(generation, &snapshot.binding) {
            return None;
        }
        let mode = self.pending_snapshot.as_ref()?.mode;
        let Some((query, request_cancellation)) = self
            .controller
            .update_shell_snapshot(context, &snapshot, mode)
        else {
            self.query_state = TerminalSuggestionQueryState::Failed;
            return None;
        };
        let dismissed = mode == SuggestionQueryMode::Inline
            && match self.dismissed_suggestion.as_ref() {
                Some(DismissedSuggestion::Confirmed(previous)) => {
                    previous.binding == snapshot.binding
                        && previous.prompt_epoch == snapshot.context.prompt_epoch
                        && previous.input == snapshot.input
                        && previous.cursor == snapshot.cursor
                }
                Some(DismissedSuggestion::PendingInput(binding)) => binding == &snapshot.binding,
                None => false,
            };
        self.pending_snapshot = None;
        if dismissed {
            self.dismissed_suggestion = Some(DismissedSuggestion::Confirmed(
                DismissedSuggestionInput::from_snapshot(&snapshot),
            ));
            self.controller.cancel_query();
            self.confirmed_snapshot = None;
            self.query_state = TerminalSuggestionQueryState::Closed;
            return None;
        }
        self.dismissed_suggestion = None;
        self.confirmed_snapshot = Some(snapshot.clone());
        self.progress_final = false;
        self.partial_failure = false;
        self.query_state = TerminalSuggestionQueryState::Loading;
        Some(TerminalSuggestionJob {
            query,
            request_cancellation,
            snapshot: Some(snapshot),
        })
    }

    pub fn snapshot_failed(
        &mut self,
        generation: u64,
        binding: &UiSessionBinding,
        availability: Option<ShellEditingAvailability>,
    ) -> bool {
        if !self.snapshot_is_current(generation, binding) {
            return false;
        }
        if self
            .pending_snapshot
            .as_ref()
            .is_some_and(|pending| pending.mode == SuggestionQueryMode::Menu)
        {
            self.query_state = match availability {
                Some(ShellEditingAvailability::Pending) => {
                    TerminalSuggestionQueryState::Unavailable(
                        ShellEditingUnavailableReason::IntegrationNotObserved,
                    )
                }
                Some(ShellEditingAvailability::Unavailable(reason)) => {
                    TerminalSuggestionQueryState::Unavailable(reason)
                }
                _ => TerminalSuggestionQueryState::Failed,
            };
        } else {
            self.pending_snapshot = None;
            self.query_state = TerminalSuggestionQueryState::Closed;
        }
        true
    }

    pub fn snapshot_input_too_long(&mut self, generation: u64, binding: &UiSessionBinding) -> bool {
        if !self.snapshot_failed(generation, binding, None) {
            return false;
        }
        if self.menu_is_open() {
            self.query_state = TerminalSuggestionQueryState::InputTooLong;
        }
        true
    }

    pub fn active_mode(&self) -> SuggestionQueryMode {
        if self.menu_is_open() {
            SuggestionQueryMode::Menu
        } else {
            SuggestionQueryMode::Inline
        }
    }

    pub fn request_current(
        &mut self,
        context: &TerminalCommandContext,
        mode: SuggestionQueryMode,
    ) -> Option<TerminalSuggestionJob> {
        if self.pending_acceptance.is_some() || self.controller.is_suspended() {
            return None;
        }
        if !self.observe_context(Some(context)) {
            return None;
        }
        let (input, cursor) = self.controller.input_projection()?;
        self.request(context, input.to_owned(), cursor, mode)
    }

    pub fn is_menu_shortcut(&self, event: TerminalKeyEvent) -> bool {
        let Some(settings) = self.settings.as_ref() else {
            return false;
        };
        if !self.mode_enabled(SuggestionQueryMode::Menu) || event.phase != KeyPhase::Press {
            return false;
        }
        let ctrl_space = settings.menu_shortcut == TerminalCommandSuggestionMenuShortcut::CtrlSpace
            && event.key == TerminalKey::Character(' ')
            && event.modifiers.control
            && !event.modifiers.shift
            && !event.modifiers.alt
            && !event.modifiers.super_key;
        let tab = settings.tab_opens_menu
            && event.key == TerminalKey::Tab
            && event.modifiers == Default::default();
        let alt_slash = event.key == TerminalKey::Character('/')
            && event.modifiers.alt
            && !event.modifiers.control
            && !event.modifiers.shift
            && !event.modifiers.super_key;
        ctrl_space || alt_slash || tab
    }

    pub fn menu_is_open(&self) -> bool {
        (self
            .pending_snapshot
            .as_ref()
            .is_some_and(|pending| pending.mode == SuggestionQueryMode::Menu)
            || self
                .controller
                .current_query()
                .is_some_and(|query| query.mode == SuggestionQueryMode::Menu))
            && self.query_state != TerminalSuggestionQueryState::Closed
    }

    pub fn menu_candidates(&self) -> &[CommandSuggestionCandidate] {
        if self.menu_is_open() && self.query_state == TerminalSuggestionQueryState::Ready {
            self.controller.candidates()
        } else {
            &[]
        }
    }

    pub fn menu_projection(&self) -> Option<TerminalSuggestionMenuProjection> {
        if let Some(pending) = self.pending_snapshot.as_ref()
            && pending.mode == SuggestionQueryMode::Menu
            && self.query_state != TerminalSuggestionQueryState::Closed
        {
            return Some(TerminalSuggestionMenuProjection {
                request_generation: pending.generation,
                state: self.query_state,
                partial_accept: false,
                candidates: Arc::from([]),
                selection_keys: Arc::from([]),
                partial_failure: false,
            });
        }
        let query = self.controller.current_query()?;
        if !self.menu_is_open() {
            return None;
        }

        Some(TerminalSuggestionMenuProjection {
            request_generation: query.request_generation,
            state: self.query_state,
            partial_accept: false,
            candidates: Arc::from(self.menu_candidates().to_vec()),
            partial_failure: self.partial_failure,
            selection_keys: self
                .menu_candidates()
                .iter()
                .map(|candidate| {
                    if candidate.activation == CommandSuggestionActivation::OpenSnippetPanel {
                        format!("snippet:{}", candidate.id)
                    } else {
                        format!(
                            "append:{}",
                            appendable_suffix(candidate, query).unwrap_or_default()
                        )
                    }
                })
                .collect::<Vec<_>>()
                .into(),
        })
    }

    pub fn dismiss_menu(&mut self) -> bool {
        if !self.menu_is_open() {
            return false;
        }
        self.remember_dismissed_input();
        self.cancel_pending_snapshot();
        self.controller.cancel_query();
        self.confirmed_snapshot = None;
        self.query_state = TerminalSuggestionQueryState::Closed;
        true
    }

    pub fn dismiss_inline(&mut self) -> bool {
        if self.inline_ghost().is_none() {
            return false;
        }
        self.remember_dismissed_input();
        self.controller.cancel_query();
        self.confirmed_snapshot = None;
        self.query_state = TerminalSuggestionQueryState::Closed;
        true
    }

    pub fn is_menu_projection_current(&self, request_generation: u64) -> bool {
        if !self.menu_is_open() {
            return false;
        }
        if let Some(pending) = self.pending_snapshot.as_ref()
            && pending.mode == SuggestionQueryMode::Menu
        {
            return pending.generation == request_generation;
        }
        self.controller.current_query().is_some_and(|query| {
            query.mode == SuggestionQueryMode::Menu
                && query.request_generation == request_generation
        })
    }

    pub fn fail_request(&mut self, request_generation: u64) -> bool {
        if !self.is_request_current(request_generation) || self.progress_final {
            return false;
        }
        self.progress_final = true;
        if self.controller.candidates().is_empty() {
            self.query_state = TerminalSuggestionQueryState::Failed;
        } else {
            self.partial_failure = true;
            self.query_state = TerminalSuggestionQueryState::Ready;
        }
        true
    }

    pub async fn run(
        job: TerminalSuggestionJob,
        executor: ApplicationTaskExecutor,
        commands: Arc<CommandsService>,
        updates: Option<dustterm_application::commands::TerminalSuggestionProgressPublisher>,
    ) -> AppResult<TerminalSuggestionProgress> {
        executor
            .run(move |task_cancellation| async move {
                match job.snapshot {
                    Some(snapshot) => {
                        commands
                            .terminal_suggestions_from_snapshot(
                                snapshot,
                                job.query.request_generation,
                                job.query.mode,
                                job.request_cancellation,
                                task_cancellation,
                                updates,
                            )
                            .await
                    }
                    None => commands
                        .terminal_suggestions(
                            job.query,
                            job.request_cancellation,
                            task_cancellation,
                        )
                        .await
                        .map(|batch| TerminalSuggestionProgress {
                            batch,
                            snapshot_revision: 0,
                            sources: Vec::new(),
                        }),
                }
            })
            .await
    }

    pub fn apply_progress(&mut self, progress: TerminalSuggestionProgress, is_final: bool) -> bool {
        if self.progress_final
            || self.confirmed_snapshot.as_ref().is_none_or(|snapshot| {
                snapshot.revision != progress.snapshot_revision
                    || snapshot.binding != progress.batch.binding
                    || snapshot.context != progress.batch.expected_context
            })
            || !self.controller.apply_batch(progress.batch)
        {
            return false;
        }
        let failed = progress
            .sources
            .iter()
            .any(|source| source.state == SuggestionSourceState::Failed);
        let pending = progress
            .sources
            .iter()
            .any(|source| source.state == SuggestionSourceState::Pending);
        self.partial_failure = failed;
        self.query_state = if !self.controller.candidates().is_empty() {
            TerminalSuggestionQueryState::Ready
        } else if pending && !is_final {
            TerminalSuggestionQueryState::Loading
        } else if failed {
            TerminalSuggestionQueryState::Failed
        } else {
            TerminalSuggestionQueryState::Empty
        };
        self.progress_final = is_final;
        true
    }

    pub fn is_request_current(&self, request_generation: u64) -> bool {
        self.pending_snapshot.as_ref().is_some_and(|pending| {
            pending.generation == request_generation && !pending.cancellation.is_cancelled()
        }) || self.controller.is_request_active()
            && self
                .controller
                .current_query()
                .is_some_and(|query| query.request_generation == request_generation)
    }

    pub fn suspend_for_pending_input(&mut self) {
        let menu_open = self.menu_is_open();
        if let Some(pending) = self.pending_snapshot.as_ref() {
            pending.cancellation.cancel();
        }
        if !menu_open {
            self.pending_snapshot = None;
        }
        self.confirmed_snapshot = None;
        self.controller.suspend_query();
        self.query_state = if menu_open {
            TerminalSuggestionQueryState::Loading
        } else {
            TerminalSuggestionQueryState::Closed
        };
    }

    pub fn inline_ghost(&self) -> Option<InlineSuggestionGhost> {
        if !self.mode_enabled(SuggestionQueryMode::Inline) {
            return None;
        }
        if self
            .confirmed_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.shell_prediction_visible == Some(true))
        {
            return None;
        }
        let query = self.controller.current_query()?;
        if query.mode != SuggestionQueryMode::Inline {
            return None;
        }
        let (candidate, suffix) = self.controller.candidates().iter().find_map(|candidate| {
            appendable_suffix(candidate, query).map(|suffix| (candidate, suffix))
        })?;
        Some(InlineSuggestionGhost {
            binding: query.binding.clone(),
            expected_context: query.expected_context,
            request_generation: query.request_generation,
            candidate_id: candidate.id.clone(),
            text: suffix.to_owned(),
        })
    }

    pub fn accept_on_key(
        &mut self,
        event: TerminalKeyEvent,
        context: &TerminalCommandContext,
    ) -> Option<TerminalSuggestionAcceptance> {
        let settings = self.settings.as_ref()?;
        let accept_key = settings.accept_key;
        let partial_accept = settings.partial_accept
            && event.modifiers.alt
            && !event.modifiers.control
            && !event.modifiers.shift
            && !event.modifiers.super_key;
        if !self.mode_enabled(SuggestionQueryMode::Inline)
            || accept_key != TerminalInlineSuggestionAcceptKey::RightArrow
            || event.key != TerminalKey::Right
            || event.phase != KeyPhase::Press
            || (event.modifiers != Default::default() && !partial_accept)
        {
            return None;
        }
        if !self.observe_context(Some(context)) {
            return None;
        }
        let ghost = self.inline_ghost()?;
        let mut acceptance = self
            .controller
            .accept(&ghost.candidate_id, partial_accept)?;
        acceptance.shell_snapshot = self.confirmed_snapshot.take();
        self.begin_acceptance(acceptance.clone());
        Some(acceptance)
    }

    pub fn accept_candidate(
        &mut self,
        candidate_id: &str,
        partial_accept: bool,
        context: &TerminalCommandContext,
    ) -> Option<TerminalSuggestionAcceptance> {
        if !self.observe_context(Some(context)) {
            return None;
        }
        let mode = self.controller.current_query()?.mode;
        if !self.mode_enabled(mode) {
            self.clear();
            return None;
        }
        let mut acceptance = self.controller.accept(candidate_id, partial_accept)?;
        acceptance.shell_snapshot = self.confirmed_snapshot.take();
        self.begin_acceptance(acceptance.clone());
        Some(acceptance)
    }

    pub fn accept_candidate_for_generation(
        &mut self,
        request_generation: u64,
        candidate_id: &str,
        partial_accept: bool,
        context: &TerminalCommandContext,
    ) -> Option<TerminalSuggestionAcceptance> {
        if !self.menu_is_open() || !self.is_request_current(request_generation) {
            return None;
        }
        self.accept_candidate(candidate_id, partial_accept, context)
    }

    pub fn acceptance_input_request(
        &mut self,
        acceptance: &TerminalSuggestionAcceptance,
        event_index: usize,
        context: &TerminalCommandContext,
    ) -> Option<UiTerminalInputRequest> {
        let pending = self.pending_acceptance.as_ref()?;
        if pending.acceptance.request_generation != acceptance.request_generation
            || pending.acceptance.binding != acceptance.binding
            || pending.next_event_index != event_index
            || pending.input_in_flight
            || pending.expected_context != context.version()
            || binding_for_context(context) != acceptance.binding
            || !self
                .controller
                .projection_matches(&acceptance.binding, context.version())
            || (acceptance.shell_snapshot.is_none()
                && context.availability
                    != dustterm_application::sessions::TerminalCommandAvailability::Available)
            || context.alternate_screen
            || !context.prompt_ready
        {
            return None;
        }
        let event = pending.acceptance.events.get(event_index)?.clone();
        self.pending_acceptance.as_mut()?.input_in_flight = true;
        Some(UiTerminalInputRequest {
            binding: acceptance.binding.clone(),
            expected_context: Some(context.version()),
            projection: UiInputProjection::Tracked,
            event,
        })
    }

    pub fn acceptance_input_written(
        &mut self,
        acceptance: &TerminalSuggestionAcceptance,
        event_index: usize,
        context: &TerminalCommandContext,
        mode: SuggestionQueryMode,
    ) -> AcceptanceInputProgress {
        let valid_progress = self.pending_acceptance.as_ref().is_some_and(|pending| {
            let previous = pending.expected_context;
            pending.acceptance.request_generation == acceptance.request_generation
                && pending.acceptance.binding == acceptance.binding
                && pending.next_event_index == event_index
                && pending.input_in_flight
                && binding_for_context(context) == acceptance.binding
                && context.session_generation == previous.session_generation
                && context.prompt_epoch == previous.prompt_epoch
                && previous.input_generation.checked_add(1) == Some(context.input_generation)
                && context.availability
                    == dustterm_application::sessions::TerminalCommandAvailability::Available
                && context.prompt_ready
                && !context.alternate_screen
        });
        if !valid_progress || !self.mode_enabled(mode) {
            self.clear();
            return AcceptanceInputProgress::Invalidated;
        }
        let Some(event) = self
            .pending_acceptance
            .as_ref()
            .and_then(|pending| pending.acceptance.events.get(event_index))
            .cloned()
        else {
            self.clear();
            return AcceptanceInputProgress::Invalidated;
        };
        if self
            .controller
            .apply_tracked_input(context, &event, mode)
            .is_none()
        {
            self.clear();
            return AcceptanceInputProgress::Invalidated;
        }
        self.controller.cancel_query();
        let Some(pending) = self.pending_acceptance.as_mut() else {
            self.clear();
            return AcceptanceInputProgress::Invalidated;
        };
        pending.expected_context = context.version();
        pending.next_event_index += 1;
        pending.input_in_flight = false;
        if pending.next_event_index < pending.acceptance.events.len() {
            return AcceptanceInputProgress::Next {
                event_index: pending.next_event_index,
            };
        }
        self.pending_acceptance = None;
        AcceptanceInputProgress::Complete {
            follow_up: self.request_current(context, mode).map(Box::new),
        }
    }

    pub fn acceptance_input_failed(
        &mut self,
        acceptance: &TerminalSuggestionAcceptance,
        event_index: usize,
    ) {
        let matches_pending = self.pending_acceptance.as_ref().is_some_and(|pending| {
            pending.acceptance.request_generation == acceptance.request_generation
                && pending.next_event_index == event_index
                && pending.input_in_flight
        });
        if matches_pending {
            self.clear();
        }
    }

    pub fn clear(&mut self) {
        self.cancel_pending_snapshot();
        self.controller.clear();
        self.pending_acceptance = None;
        self.confirmed_snapshot = None;
        self.dismissed_suggestion = None;
        self.progress_final = false;
        self.partial_failure = false;
        self.query_state = TerminalSuggestionQueryState::Closed;
    }

    pub fn confirm_shell_acceptance(
        &mut self,
        acceptance: &TerminalSuggestionAcceptance,
        result: &ShellEditingSnapshot,
        context: &TerminalCommandContext,
    ) -> bool {
        let Some(before) = acceptance.shell_snapshot.as_ref() else {
            return false;
        };
        let valid = self.pending_acceptance.as_ref().is_some_and(|pending| {
            pending.input_in_flight
                && pending.acceptance.request_generation == acceptance.request_generation
                && pending.acceptance.binding == acceptance.binding
                && before.binding == result.binding
                && result.binding == binding_for_context(context)
                && result.context == context.version()
                && result.context.session_generation == before.context.session_generation
                && result.context.prompt_epoch == before.context.prompt_epoch
                && before.context.input_generation.checked_add(1)
                    == Some(result.context.input_generation)
                && result.revision > before.revision
                && result.input == acceptance.input_after
                && result.cursor == acceptance.cursor_after
                && result.cursor_at_end()
                && context.prompt_ready
                && !context.alternate_screen
        });
        self.pending_acceptance = None;
        self.controller.clear();
        self.confirmed_snapshot = None;
        self.query_state = TerminalSuggestionQueryState::Closed;
        valid
    }

    fn cancel_pending_snapshot(&mut self) {
        if let Some(pending) = self.pending_snapshot.take() {
            pending.cancellation.cancel();
        }
    }

    fn remember_dismissed_input(&mut self) {
        let binding = self
            .pending_snapshot
            .as_ref()
            .map(|pending| pending.binding.clone())
            .or_else(|| {
                self.controller
                    .current_query()
                    .map(|query| query.binding.clone())
            });
        let dismissed = binding.and_then(|binding| {
            if self.controller.is_suspended() {
                return Some(DismissedSuggestion::PendingInput(binding));
            }
            self.confirmed_snapshot
                .as_ref()
                .filter(|snapshot| snapshot.binding == binding)
                .map(DismissedSuggestionInput::from_snapshot)
                .or_else(|| {
                    self.pending_snapshot
                        .as_ref()
                        .and_then(|pending| pending.previous_input.clone())
                })
                .map(DismissedSuggestion::Confirmed)
        });
        self.dismissed_suggestion = dismissed;
    }

    fn begin_acceptance(&mut self, acceptance: TerminalSuggestionAcceptance) {
        self.query_state = TerminalSuggestionQueryState::Closed;
        self.pending_acceptance = (!acceptance.events.is_empty()).then_some(PendingAcceptance {
            expected_context: acceptance.expected_context,
            next_event_index: 0,
            input_in_flight: false,
            acceptance,
        });
    }

    fn mode_enabled(&self, mode: SuggestionQueryMode) -> bool {
        let Some(settings) = self.settings.as_ref() else {
            return false;
        };
        if !settings.enabled {
            return false;
        }
        matches!(
            (settings.presentation, mode),
            (
                TerminalCommandSuggestionPresentation::Inline
                    | TerminalCommandSuggestionPresentation::InlineAndMenu,
                SuggestionQueryMode::Inline
            ) | (
                TerminalCommandSuggestionPresentation::InlineAndMenu,
                SuggestionQueryMode::Menu
            )
        )
    }

    fn is_enabled(&self) -> bool {
        self.settings.as_ref().is_some_and(|settings| {
            settings.enabled && settings.presentation != TerminalCommandSuggestionPresentation::Off
        })
    }
}

impl Drop for TerminalCommandSuggestionBridge {
    fn drop(&mut self) {
        self.clear();
    }
}

fn binding_for_context(context: &TerminalCommandContext) -> UiSessionBinding {
    UiSessionBinding {
        session_id: context.session_id.clone(),
        owner: context.owner.clone(),
        session_generation: context.session_generation,
    }
}

impl TerminalSuggestionJob {
    pub const fn request_generation(&self) -> u64 {
        self.query.request_generation
    }
}

pub(super) fn accepted_feedback_request(
    acceptance: &TerminalSuggestionAcceptance,
    target: &SessionTarget,
) -> Option<CommandSuggestionFeedbackRequest> {
    let snapshot = acceptance.shell_snapshot.as_ref()?;
    let SessionOwner::Ui { pane_id, .. } = &acceptance.binding.owner else {
        return None;
    };
    if snapshot.binding != acceptance.binding
        || snapshot.context != acceptance.expected_context
        || snapshot.input != acceptance.input_before
        || !snapshot.cursor_at_end()
        || acceptance.activation != CommandSuggestionActivation::Insert
        || acceptance
            .input_after
            .strip_prefix(&snapshot.input)
            .is_none_or(str::is_empty)
    {
        return None;
    }
    let (target, remote_host_id) = match target {
        SessionTarget::Local(_) => (CommandHistoryTarget::Local, None),
        SessionTarget::Ssh(target) => (
            CommandHistoryTarget::Ssh,
            Some(target.host_id.as_str().to_owned()),
        ),
        SessionTarget::Telnet(_) | SessionTarget::Serial(_) | SessionTarget::Container(_) => {
            return None;
        }
    };
    let shell = match snapshot.shell {
        ShellEditingShell::Bash => "bash",
        ShellEditingShell::Zsh => "zsh",
        ShellEditingShell::Fish => "fish",
        ShellEditingShell::PowerShell => "powershell",
    };
    Some(CommandSuggestionFeedbackRequest {
        action: CommandSuggestionFeedbackAction::Accepted,
        provider: acceptance.provider,
        replacement_text: acceptance.replacement_text.clone(),
        input: snapshot.input.clone(),
        target,
        source_id: acceptance.source_id.clone(),
        session_id: Some(acceptance.binding.session_id.as_str().to_owned()),
        pane_id: Some(pane_id.as_str().to_owned()),
        profile_id: None,
        remote_host_id,
        cwd: snapshot.cwd.clone(),
        shell: Some(shell.to_owned()),
    })
}

#[cfg(test)]
#[path = "../../tests/unit/root_command_suggestions.rs"]
mod tests;
