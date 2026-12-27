//! Tracks the command line from confirmed input only. It is not read from the screen, not saved and
//! never guessed.

use std::collections::{HashMap, VecDeque};

use dustterm_application::sessions::{
    ShellEditingSnapshot, TerminalCommandAvailability, TerminalCommandContext,
    TerminalCommandContextVersion, TerminalCommandUnavailableReason, UiInputProjection,
    UiSessionBinding, UiTerminalInputRequest,
    command_blocks::{MAX_COMMAND_BLOCK_TEXT_BYTES, is_plain_command_enter},
};
use dustterm_domain::identity::SessionId;
use dustterm_domain::sessions::SessionOwner;
use dustterm_terminal::input::{
    InputModifiers, KeyPhase, TerminalInputEvent, TerminalKey, TerminalKeyEvent,
};

const MAX_TRACKED_SESSIONS: usize = 256;
const MAX_PENDING_INPUTS_PER_SESSION: usize = 128;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CommandLineInputTicket {
    binding: UiSessionBinding,
    sequence: u64,
    line_generation: u64,
    kind: TicketKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TicketKind {
    Edit,
    Submission,
}

#[derive(Clone, Eq, PartialEq)]
pub(super) struct CommandLineSubmission {
    pub(super) command: String,
    pub(super) expected_context: TerminalCommandContextVersion,
}

#[derive(Default)]
pub(super) struct CommandLineProjection {
    sessions: HashMap<SessionId, SessionLineProjection>,
    next_ticket_sequence: u64,
}

struct SessionLineProjection {
    binding: UiSessionBinding,
    context: TerminalCommandContextVersion,
    known_line: Option<LineBuffer>,
    must_wait_for_prompt: bool,
    line_generation: u64,
    pending: VecDeque<PendingTicket>,
}

struct PendingTicket {
    sequence: u64,
    line_generation: u64,
    kind: TicketKind,
}

struct LineBuffer {
    text: String,
    cursor: usize,
}

enum EditEffect {
    Insert(String),
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Noop,
}

impl CommandLineProjection {
    pub(super) fn seed_shell_snapshot(
        &mut self,
        snapshot: &ShellEditingSnapshot,
        context: &TerminalCommandContext,
    ) -> bool {
        if !context_matches_binding(&snapshot.binding, context)
            || snapshot.context != context.version()
            || !context.prompt_ready
            || context.alternate_screen
            || snapshot.input.len() > MAX_COMMAND_BLOCK_TEXT_BYTES
            || snapshot.input.chars().any(char::is_control)
            || snapshot.cursor > snapshot.input.chars().count()
            || (!self.sessions.contains_key(&snapshot.binding.session_id)
                && self.sessions.len() >= MAX_TRACKED_SESSIONS)
            || self
                .sessions
                .get(&snapshot.binding.session_id)
                .is_some_and(|state| state.binding != snapshot.binding || !state.pending.is_empty())
        {
            return false;
        }
        let cursor = snapshot
            .input
            .char_indices()
            .nth(snapshot.cursor)
            .map_or(snapshot.input.len(), |(offset, _)| offset);
        let state = self
            .sessions
            .entry(snapshot.binding.session_id.clone())
            .or_insert_with(|| {
                SessionLineProjection::from_context(snapshot.binding.clone(), context)
            });
        state.line_generation = state.line_generation.wrapping_add(1).max(1);
        state.context = snapshot.context;
        state.known_line = Some(LineBuffer {
            text: snapshot.input.clone(),
            cursor,
        });
        state.must_wait_for_prompt = false;
        true
    }

    pub(super) fn observe_context(
        &mut self,
        binding: &UiSessionBinding,
        context: &TerminalCommandContext,
    ) {
        if !context_matches_binding(binding, context) {
            self.invalidate_binding(binding);
            return;
        }

        if !self.sessions.contains_key(&binding.session_id)
            && self.sessions.len() >= MAX_TRACKED_SESSIONS
        {
            return;
        }

        let Some(state) = self.sessions.get_mut(&binding.session_id) else {
            self.sessions.insert(
                binding.session_id.clone(),
                SessionLineProjection::from_context(binding.clone(), context),
            );
            return;
        };

        if state.binding != *binding {
            *state = SessionLineProjection::from_context(binding.clone(), context);
            return;
        }

        if context.prompt_epoch < state.context.prompt_epoch
            || (context.prompt_epoch == state.context.prompt_epoch
                && context.input_generation < state.context.input_generation)
        {
            return;
        }

        if context.prompt_epoch != state.context.prompt_epoch {
            state.reset_for_context(context);
            return;
        }

        if context.input_generation != state.context.input_generation || !context_is_usable(context)
        {
            state.invalidate(context.version(), context_requires_new_prompt(context));
            if !state.must_wait_for_prompt && context_can_seed_empty(context) {
                state.known_line = Some(LineBuffer::empty());
            }
            return;
        }

        if state.known_line.is_none()
            && !state.must_wait_for_prompt
            && context_can_seed_empty(context)
        {
            state.known_line = Some(LineBuffer::empty());
        }
    }

    pub(super) fn register_input(
        &mut self,
        request: &UiTerminalInputRequest,
    ) -> Option<CommandLineInputTicket> {
        if !matches!(request.binding.owner, SessionOwner::Ui { .. }) {
            return None;
        }
        let committed_text_on_known_line = request.projection == UiInputProjection::Invalidates
            && matches!(&request.event, TerminalInputEvent::Text(_))
            && self
                .sessions
                .get(&request.binding.session_id)
                .is_some_and(|state| {
                    state.binding == request.binding
                        && state.known_line.is_some()
                        && !state.must_wait_for_prompt
                });
        let tracked =
            request.projection == UiInputProjection::Tracked || committed_text_on_known_line;
        let kind = if is_plain_command_enter(&request.event) {
            TicketKind::Submission
        } else if tracked {
            TicketKind::Edit
        } else {
            self.invalidate_binding(&request.binding);
            return None;
        };

        let state = self.sessions.get_mut(&request.binding.session_id)?;
        if state.binding != request.binding {
            return None;
        }
        if state.pending.len() >= MAX_PENDING_INPUTS_PER_SESSION {
            state.invalidate(state.context, true);
            return None;
        }

        self.next_ticket_sequence = self.next_ticket_sequence.wrapping_add(1).max(1);
        let ticket = CommandLineInputTicket {
            binding: request.binding.clone(),
            sequence: self.next_ticket_sequence,
            line_generation: state.line_generation,
            kind,
        };
        state.pending.push_back(PendingTicket {
            sequence: ticket.sequence,
            line_generation: ticket.line_generation,
            kind,
        });
        Some(ticket)
    }

    pub(super) fn promote_registered_committed_text(
        &self,
        request: &mut UiTerminalInputRequest,
        ticket: Option<&CommandLineInputTicket>,
    ) {
        if request.projection != UiInputProjection::Invalidates
            || !matches!(&request.event, TerminalInputEvent::Text(_))
        {
            return;
        }
        let (Some(ticket), Some(state)) = (ticket, self.sessions.get(&request.binding.session_id))
        else {
            return;
        };
        let ticket_is_live_known_line_edit = ticket.kind == TicketKind::Edit
            && ticket_matches_request(ticket, request)
            && ticket_matches_state(ticket, state)
            && state.known_line.is_some()
            && !state.must_wait_for_prompt
            && state.pending.iter().any(|pending| {
                pending.sequence == ticket.sequence
                    && pending.line_generation == ticket.line_generation
                    && pending.kind == TicketKind::Edit
            });
        if ticket_is_live_known_line_edit {
            request.projection = UiInputProjection::Tracked;
        }
    }

    pub(super) fn apply_ack(
        &mut self,
        ticket: &CommandLineInputTicket,
        request: &UiTerminalInputRequest,
        context: &TerminalCommandContext,
    ) {
        let Some(state) = self.sessions.get_mut(&ticket.binding.session_id) else {
            return;
        };
        if !ticket_matches_state(ticket, state) || !ticket_matches_request(ticket, request) {
            return;
        }
        if !state.consume_ticket(ticket) {
            state.invalidate(state.context, true);
            return;
        }
        if ticket.kind == TicketKind::Submission {
            state.finish_submission(context);
            return;
        }
        if !context_matches_binding(&ticket.binding, context) || !context_is_usable(context) {
            state.invalidate(context.version(), true);
            return;
        }

        let Some(effect) = edit_effect(&request.event) else {
            state.invalidate(context.version(), true);
            return;
        };
        if !state.apply_edit_ack(effect, context) {
            state.invalidate(context.version(), true);
        }
    }

    pub(super) fn apply_failure(&mut self, ticket: &CommandLineInputTicket) {
        let Some(state) = self.sessions.get_mut(&ticket.binding.session_id) else {
            return;
        };
        if !ticket_matches_state(ticket, state) {
            return;
        }
        if !state.pending.iter().any(|pending| {
            pending.sequence == ticket.sequence
                && pending.line_generation == ticket.line_generation
                && pending.kind == ticket.kind
        }) {
            return;
        }
        if !state.consume_ticket(ticket) {
            state.invalidate(state.context, true);
            return;
        }
        state.invalidate(state.context, true);
    }

    pub(super) fn prepare_submission(
        &self,
        ticket: &CommandLineInputTicket,
        request: &UiTerminalInputRequest,
        context: &TerminalCommandContext,
    ) -> Option<CommandLineSubmission> {
        let state = self.sessions.get(&ticket.binding.session_id)?;
        let line = state.known_line.as_ref()?;
        if ticket.kind != TicketKind::Submission
            || !ticket_matches_state(ticket, state)
            || !ticket_matches_request(ticket, request)
            || !is_plain_command_enter(&request.event)
            || state.pending.front().is_none_or(|pending| {
                pending.sequence != ticket.sequence
                    || pending.line_generation != ticket.line_generation
                    || pending.kind != TicketKind::Submission
            })
            || !context_matches_binding(&ticket.binding, context)
            || !context_is_usable(context)
            || context.version() != state.context
            || state.must_wait_for_prompt
            || line.text.is_empty()
            || line.text.len() > MAX_COMMAND_BLOCK_TEXT_BYTES
            || line.text.chars().any(char::is_control)
        {
            return None;
        }

        Some(CommandLineSubmission {
            command: line.text.clone(),
            expected_context: context.version(),
        })
    }

    pub(super) fn apply_submission_ack(
        &mut self,
        ticket: &CommandLineInputTicket,
        request: &UiTerminalInputRequest,
        context: &TerminalCommandContext,
    ) {
        let Some(state) = self.sessions.get_mut(&ticket.binding.session_id) else {
            return;
        };
        if ticket.kind != TicketKind::Submission
            || !ticket_matches_state(ticket, state)
            || !ticket_matches_request(ticket, request)
            || !is_plain_command_enter(&request.event)
            || !state.consume_ticket(ticket)
        {
            if ticket_matches_state(ticket, state) {
                state.invalidate(state.context, true);
            }
            return;
        }
        state.finish_submission(context);
    }

    pub(super) fn invalidate_binding(&mut self, binding: &UiSessionBinding) {
        if let Some(state) = self.sessions.get_mut(&binding.session_id)
            && state.binding == *binding
        {
            state.invalidate(state.context, true);
        }
    }
}

impl SessionLineProjection {
    fn from_context(binding: UiSessionBinding, context: &TerminalCommandContext) -> Self {
        let known_line = context_can_seed_empty(context).then(LineBuffer::empty);
        Self {
            binding,
            context: context.version(),
            known_line,
            must_wait_for_prompt: context_requires_new_prompt(context),
            line_generation: 1,
            pending: VecDeque::new(),
        }
    }

    fn reset_for_context(&mut self, context: &TerminalCommandContext) {
        self.line_generation = self.line_generation.wrapping_add(1).max(1);
        self.pending.clear();
        self.context = context.version();
        self.known_line = context_can_seed_empty(context).then(LineBuffer::empty);
        self.must_wait_for_prompt = context_requires_new_prompt(context);
    }

    fn invalidate(&mut self, context: TerminalCommandContextVersion, wait: bool) {
        self.line_generation = self.line_generation.wrapping_add(1).max(1);
        self.pending.clear();
        self.known_line = None;
        self.must_wait_for_prompt = wait;
        self.context = context;
    }

    fn consume_ticket(&mut self, ticket: &CommandLineInputTicket) -> bool {
        if ticket.binding != self.binding || ticket.line_generation != self.line_generation {
            return false;
        }
        let Some(front) = self.pending.front() else {
            return false;
        };
        if front.sequence != ticket.sequence || front.line_generation != ticket.line_generation {
            return false;
        }
        self.pending.pop_front();
        true
    }

    fn apply_edit_ack(&mut self, effect: EditEffect, context: &TerminalCommandContext) -> bool {
        if context.session_generation != self.binding.session_generation {
            return false;
        }
        if context.prompt_epoch < self.context.prompt_epoch
            || context.input_generation < self.context.input_generation
        {
            return false;
        }
        let input_delta = context
            .input_generation
            .checked_sub(self.context.input_generation);
        let mut line = self.known_line.take();

        if context.prompt_epoch != self.context.prompt_epoch {
            let fresh_prompt = context.prompt_epoch > self.context.prompt_epoch;
            let first_input_in_prompt = fresh_prompt
                && input_delta == Some(1)
                && context.prompt_ready
                && context.availability == TerminalCommandAvailability::Available
                && !context.alternate_screen;
            if first_input_in_prompt || context_can_seed_empty(context) {
                line = Some(LineBuffer::empty());
                self.must_wait_for_prompt = false;
            } else {
                self.context = context.version();
                self.pending.clear();
                self.line_generation = self.line_generation.wrapping_add(1).max(1);
                self.must_wait_for_prompt = context_requires_new_prompt(context);
                return false;
            }
        } else if input_delta.is_none_or(|delta| delta > 1) {
            return false;
        }

        let Some(mut line) = line else {
            return false;
        };
        if input_delta == Some(0) && !matches!(effect, EditEffect::Noop) {
            return false;
        }
        if input_delta != Some(0) && input_delta != Some(1) {
            return false;
        }
        if !line.apply(effect) || line.text.len() > MAX_COMMAND_BLOCK_TEXT_BYTES {
            return false;
        }

        self.known_line = Some(line);
        self.context = context.version();
        self.must_wait_for_prompt = false;
        true
    }

    fn finish_submission(&mut self, context: &TerminalCommandContext) {
        self.pending.clear();
        self.line_generation = self.line_generation.wrapping_add(1).max(1);
        if context.session_id == self.binding.session_id
            && context.owner == self.binding.owner
            && context.session_generation == self.binding.session_generation
            && context.prompt_epoch >= self.context.prompt_epoch
            && context.input_generation >= self.context.input_generation
        {
            self.context = context.version();
            self.known_line = context_can_seed_empty(context).then(LineBuffer::empty);
            self.must_wait_for_prompt = context_requires_new_prompt(context);
        } else {
            self.known_line = None;
            self.must_wait_for_prompt = true;
        }
    }
}

impl LineBuffer {
    fn empty() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
        }
    }

    fn apply(&mut self, effect: EditEffect) -> bool {
        if !self.text.is_ascii()
            && matches!(
                &effect,
                EditEffect::Backspace
                    | EditEffect::Delete
                    | EditEffect::Left
                    | EditEffect::Right
                    | EditEffect::Home
                    | EditEffect::End
            )
        {
            return false;
        }

        match effect {
            EditEffect::Insert(text) => {
                if text.chars().any(char::is_control)
                    || self.text.len().saturating_add(text.len()) > MAX_COMMAND_BLOCK_TEXT_BYTES
                {
                    return false;
                }
                self.text.insert_str(self.cursor, &text);
                self.cursor += text.len();
            }
            EditEffect::Backspace => {
                if let Some(start) = self.text[..self.cursor]
                    .char_indices()
                    .next_back()
                    .map(|p| p.0)
                {
                    self.text.drain(start..self.cursor);
                    self.cursor = start;
                }
            }
            EditEffect::Delete => {
                if let Some(character) = self.text[self.cursor..].chars().next() {
                    self.text
                        .drain(self.cursor..self.cursor.saturating_add(character.len_utf8()));
                }
            }
            EditEffect::Left => {
                if let Some(start) = self.text[..self.cursor]
                    .char_indices()
                    .next_back()
                    .map(|p| p.0)
                {
                    self.cursor = start;
                }
            }
            EditEffect::Right => {
                if let Some(character) = self.text[self.cursor..].chars().next() {
                    self.cursor = self.cursor.saturating_add(character.len_utf8());
                }
            }
            EditEffect::Home => self.cursor = 0,
            EditEffect::End => self.cursor = self.text.len(),
            EditEffect::Noop => {}
        }
        self.cursor <= self.text.len() && self.text.is_char_boundary(self.cursor)
    }
}

fn ticket_matches_state(ticket: &CommandLineInputTicket, state: &SessionLineProjection) -> bool {
    ticket.binding == state.binding && ticket.line_generation == state.line_generation
}

fn ticket_matches_request(
    ticket: &CommandLineInputTicket,
    request: &UiTerminalInputRequest,
) -> bool {
    ticket.binding == request.binding
}

fn context_matches_binding(binding: &UiSessionBinding, context: &TerminalCommandContext) -> bool {
    matches!(binding.owner, SessionOwner::Ui { .. })
        && context.session_id == binding.session_id
        && context.owner == binding.owner
        && context.session_generation == binding.session_generation
}

fn context_is_usable(context: &TerminalCommandContext) -> bool {
    context.availability == TerminalCommandAvailability::Available
        && context.prompt_ready
        && !context.alternate_screen
}

fn context_can_seed_empty(context: &TerminalCommandContext) -> bool {
    context_is_usable(context) && context.prompt_line_empty
}

fn context_requires_new_prompt(context: &TerminalCommandContext) -> bool {
    if context_can_seed_empty(context) {
        return false;
    }
    if context.alternate_screen || context.prompt_epoch == 0 {
        return true;
    }
    if context.availability
        == TerminalCommandAvailability::Unavailable(
            TerminalCommandUnavailableReason::PromptNotReady,
        )
    {
        return false;
    }
    if !context.prompt_line_empty {
        return true;
    }
    match context.availability {
        TerminalCommandAvailability::Unavailable(_) => true,
        TerminalCommandAvailability::Available => !context.prompt_ready,
    }
}

fn edit_effect(event: &TerminalInputEvent) -> Option<EditEffect> {
    match event {
        TerminalInputEvent::Text(text) if !text.chars().any(char::is_control) => {
            Some(EditEffect::Insert(text.clone()))
        }
        TerminalInputEvent::Key(event) => key_effect(*event),
        TerminalInputEvent::KeyWithText { event, text, .. } => {
            if event.phase == KeyPhase::Release {
                return Some(EditEffect::Noop);
            }
            if matches!(event.key, TerminalKey::Character(_)) {
                if event.modifiers.control || event.modifiers.alt || event.modifiers.super_key {
                    return None;
                }
                return (!text.is_empty() && !text.chars().any(char::is_control))
                    .then(|| EditEffect::Insert(text.clone()));
            }
            if !text.is_empty() {
                return None;
            }
            key_effect(*event)
        }
        TerminalInputEvent::Paste(_)
        | TerminalInputEvent::Mouse(_)
        | TerminalInputEvent::Wheel { .. }
        | TerminalInputEvent::Focus(_) => None,
        TerminalInputEvent::Text(_) => None,
    }
}

fn key_effect(event: TerminalKeyEvent) -> Option<EditEffect> {
    if event.phase == KeyPhase::Release {
        return Some(EditEffect::Noop);
    }
    if event.modifiers != InputModifiers::default() {
        return None;
    }
    match event.key {
        TerminalKey::Backspace => Some(EditEffect::Backspace),
        TerminalKey::Delete => Some(EditEffect::Delete),
        TerminalKey::Left => Some(EditEffect::Left),
        TerminalKey::Right => Some(EditEffect::Right),
        TerminalKey::Home => Some(EditEffect::Home),
        TerminalKey::End => Some(EditEffect::End),
        _ => None,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/root_command_line_projection.rs"]
mod tests;
