//! State of inline and menu suggestions. The shell's own edit snapshot is the source, never the
//! screen.

use std::fmt;

use dustterm_application::{
    commands::{TerminalSuggestionBatch, TerminalSuggestionQuery},
    sessions::{
        SHELL_EDITING_MAX_INPUT_CHARACTERS, SHELL_EDITING_MAX_SUFFIX_BYTES, ShellEditingSnapshot,
        TerminalCommandAvailability, TerminalCommandContext, TerminalCommandContextVersion,
        UiSessionBinding,
    },
};
use dustterm_domain::{
    commands::{
        CommandSuggestionActivation, CommandSuggestionCandidate, CommandSuggestionSensitivity,
        SuggestionPresentation, SuggestionQueryMode,
    },
    sessions::SessionOwner,
};
use dustterm_terminal::input::{InputModifiers, KeyPhase, TerminalInputEvent, TerminalKey};
use tokio_util::sync::CancellationToken;
use unicode_segmentation::UnicodeSegmentation;

const MAX_INPUT_CHARACTERS: usize = SHELL_EDITING_MAX_INPUT_CHARACTERS;
const MAX_INPUT_BYTES: usize = 32_000;
const MAX_CANDIDATES: usize = 20;

#[derive(Clone, Eq, PartialEq)]
pub struct TerminalSuggestionAcceptance {
    pub binding: UiSessionBinding,
    pub expected_context: TerminalCommandContextVersion,
    pub request_generation: u64,
    pub candidate_id: String,
    pub provider: dustterm_domain::commands::SuggestionProviderKind,
    pub source_id: Option<String>,
    pub activation: CommandSuggestionActivation,
    pub input_before: String,
    pub input_after: String,
    pub cursor_after: usize,
    pub replacement_text: String,
    pub events: Vec<TerminalInputEvent>,
    pub shell_snapshot: Option<ShellEditingSnapshot>,
}

impl fmt::Debug for TerminalSuggestionAcceptance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TerminalSuggestionAcceptance")
            .field("binding", &self.binding)
            .field("expected_context", &self.expected_context)
            .field("request_generation", &self.request_generation)
            .field("provider", &self.provider)
            .field("activation", &self.activation)
            .field("input_before", &"[redacted]")
            .field("input_after", &"[redacted]")
            .field("replacement_text", &"[redacted]")
            .field("event_count", &self.events.len())
            .field("shell_snapshot", &self.shell_snapshot)
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Projection {
    binding: UiSessionBinding,
    version: TerminalCommandContextVersion,
    input: String,
    cursor: usize,
    mode: SuggestionQueryMode,
}

enum ProjectionInputUpdate {
    Updated(String, usize),
    NoChange,
    Invalid,
}

#[derive(Default)]
pub struct InlineSuggestionController {
    projection: Option<Projection>,
    query: Option<TerminalSuggestionQuery>,
    batch: Option<TerminalSuggestionBatch>,
    query_cancellation: Option<CancellationToken>,
    suspended: bool,
    next_request_generation: u64,
}

impl InlineSuggestionController {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe_context(&mut self, context: &TerminalCommandContext) -> bool {
        if context.availability != TerminalCommandAvailability::Available
            || context.alternate_screen
            || !context.prompt_ready
            || !matches!(&context.owner, SessionOwner::Ui { .. })
        {
            self.clear();
            return false;
        }

        let binding = binding_for(context);
        let version = context.version();
        let Some(current) = self.projection.as_ref() else {
            if !context.prompt_line_empty {
                self.clear();
                return false;
            }
            self.projection = Some(empty_projection(binding, version));
            return true;
        };
        if current.binding == binding && current.version == version {
            return true;
        }

        let same_prompt = current.binding == binding
            && current.version.session_generation == version.session_generation
            && current.version.prompt_epoch == version.prompt_epoch;
        let next_tracked_input =
            current.version.input_generation.checked_add(1) == Some(version.input_generation);
        self.cancel_query();
        if same_prompt && next_tracked_input {
            if let Some(current) = self.projection.as_mut() {
                current.version = version;
            }
        } else {
            self.projection = Some(empty_projection(binding, version));
        }
        true
    }

    pub fn update_input(
        &mut self,
        context: &TerminalCommandContext,
        input: String,
        cursor: usize,
        mode: SuggestionQueryMode,
    ) -> Option<(TerminalSuggestionQuery, CancellationToken)> {
        if !self.observe_context(context) || !valid_input(&input, cursor) {
            self.clear();
            return None;
        }
        self.make_query(input, cursor, mode)
    }

    pub fn update_shell_snapshot(
        &mut self,
        context: &TerminalCommandContext,
        snapshot: &ShellEditingSnapshot,
        mode: SuggestionQueryMode,
    ) -> Option<(TerminalSuggestionQuery, CancellationToken)> {
        if snapshot.binding != binding_for(context)
            || snapshot.context != context.version()
            || !matches!(&context.owner, SessionOwner::Ui { .. })
            || !context.prompt_ready
            || context.alternate_screen
            || !valid_input(&snapshot.input, snapshot.cursor)
        {
            self.clear();
            return None;
        }
        self.projection = Some(Projection {
            binding: snapshot.binding.clone(),
            version: snapshot.context,
            input: snapshot.input.clone(),
            cursor: snapshot.cursor,
            mode,
        });
        self.make_query(snapshot.input.clone(), snapshot.cursor, mode)
    }

    fn make_query(
        &mut self,
        input: String,
        cursor: usize,
        mode: SuggestionQueryMode,
    ) -> Option<(TerminalSuggestionQuery, CancellationToken)> {
        self.cancel_query();
        self.next_request_generation = self.next_request_generation.wrapping_add(1).max(1);

        let projection = self.projection.as_mut()?;
        projection.input = input.clone();
        projection.cursor = cursor;
        projection.mode = mode;
        let query = TerminalSuggestionQuery {
            binding: projection.binding.clone(),
            expected_context: projection.version,
            request_generation: self.next_request_generation,
            input,
            cursor,
            mode,
        };
        let cancellation = CancellationToken::new();
        self.query = Some(query.clone());
        self.batch = None;
        self.query_cancellation = Some(cancellation.clone());
        Some((query, cancellation))
    }

    pub fn apply_tracked_input(
        &mut self,
        context: &TerminalCommandContext,
        event: &TerminalInputEvent,
        mode: SuggestionQueryMode,
    ) -> Option<(TerminalSuggestionQuery, CancellationToken)> {
        let previous_version = self
            .projection
            .as_ref()
            .map(|projection| projection.version);
        if !self.observe_context(context) {
            return None;
        }
        let version_advanced = previous_version.is_some_and(|version| version != context.version());
        let projection = self.projection.as_ref()?;
        let input_before = projection.input.clone();
        let cursor_before = projection.cursor;
        let (input, cursor) = match edit_projection(&input_before, cursor_before, event) {
            ProjectionInputUpdate::Updated(input, cursor) => (input, cursor),
            ProjectionInputUpdate::NoChange if version_advanced => {
                return self.update_input(context, input_before, cursor_before, mode);
            }
            ProjectionInputUpdate::NoChange => return None,
            ProjectionInputUpdate::Invalid => {
                self.clear();
                return None;
            }
        };
        self.update_input(context, input, cursor, mode)
    }

    pub fn input_projection(&self) -> Option<(&str, usize)> {
        self.projection
            .as_ref()
            .map(|projection| (projection.input.as_str(), projection.cursor))
    }

    pub fn projection_matches(
        &self,
        binding: &UiSessionBinding,
        version: TerminalCommandContextVersion,
    ) -> bool {
        self.projection.as_ref().is_some_and(|projection| {
            &projection.binding == binding && projection.version == version
        })
    }

    pub fn apply_batch(&mut self, mut batch: TerminalSuggestionBatch) -> bool {
        if !self.is_request_active() {
            return false;
        }
        let Some(query) = self.query.as_ref() else {
            return false;
        };
        let matches = batch.binding == query.binding
            && batch.expected_context == query.expected_context
            && batch.request_generation == query.request_generation
            && self.projection.as_ref().is_some_and(|projection| {
                projection.binding == query.binding && projection.version == query.expected_context
            });
        if !matches {
            return false;
        }
        let presentation = presentation_for(query.mode);
        batch.candidates.retain(|candidate| {
            candidate.sensitivity != CommandSuggestionSensitivity::Sensitive
                && (candidate.sensitivity != CommandSuggestionSensitivity::Dangerous
                    || query.mode == SuggestionQueryMode::Menu)
                && candidate.allowed_presentations.contains(&presentation)
                && valid_candidate(candidate, &query.input)
                && (candidate.activation == CommandSuggestionActivation::OpenSnippetPanel
                    && query.mode == SuggestionQueryMode::Menu
                    || appendable_suffix(candidate, query).is_some())
        });
        batch.candidates.truncate(MAX_CANDIDATES);
        self.batch = Some(batch);
        true
    }

    pub fn candidates(&self) -> &[CommandSuggestionCandidate] {
        self.batch
            .as_ref()
            .map_or(&[], |batch| batch.candidates.as_slice())
    }

    pub fn current_query(&self) -> Option<&TerminalSuggestionQuery> {
        self.query.as_ref()
    }

    pub fn accept(
        &mut self,
        candidate_id: &str,
        partial_accept: bool,
    ) -> Option<TerminalSuggestionAcceptance> {
        if !self.is_request_active() {
            return None;
        }
        let query = self.query.as_ref()?;
        let projection = self.projection.as_ref()?;
        let batch = self.batch.as_ref()?;
        if projection.binding != query.binding
            || projection.version != query.expected_context
            || batch.binding != query.binding
            || batch.expected_context != query.expected_context
            || batch.request_generation != query.request_generation
        {
            self.clear();
            return None;
        }
        let candidate = batch
            .candidates
            .iter()
            .find(|candidate| candidate.id == candidate_id)?;
        let replacement_end = accepted_replacement_end(candidate, query, partial_accept);
        let replacement_text = candidate
            .replacement_text
            .chars()
            .take(replacement_end)
            .collect::<String>();
        let (input_after, cursor_after, events) =
            build_edit_plan(query, candidate, replacement_text.as_str())?;
        let acceptance = TerminalSuggestionAcceptance {
            binding: query.binding.clone(),
            expected_context: query.expected_context,
            request_generation: query.request_generation,
            candidate_id: candidate.id.clone(),
            provider: candidate.provider,
            source_id: candidate.source_id.clone(),
            activation: candidate.activation,
            input_before: query.input.clone(),
            input_after,
            cursor_after,
            replacement_text,
            events,
            shell_snapshot: None,
        };
        self.batch = None;
        self.cancel_query();
        Some(acceptance)
    }

    pub fn clear(&mut self) {
        self.cancel_query();
        self.projection = None;
        self.query = None;
        self.batch = None;
    }

    pub fn cancel_query(&mut self) {
        if let Some(cancellation) = self.query_cancellation.take() {
            cancellation.cancel();
        }
        self.query = None;
        self.batch = None;
        self.suspended = false;
    }

    pub fn suspend_query(&mut self) {
        if let Some(cancellation) = self.query_cancellation.take() {
            cancellation.cancel();
        }
        self.batch = None;
        self.suspended = true;
    }

    pub fn is_request_active(&self) -> bool {
        !self.suspended
            && self.query.is_some()
            && self
                .query_cancellation
                .as_ref()
                .is_some_and(|cancellation| !cancellation.is_cancelled())
    }

    pub fn is_suspended(&self) -> bool {
        self.suspended
    }
}

fn binding_for(context: &TerminalCommandContext) -> UiSessionBinding {
    UiSessionBinding {
        session_id: context.session_id.clone(),
        owner: context.owner.clone(),
        session_generation: context.session_generation,
    }
}

fn valid_input(input: &str, cursor: usize) -> bool {
    let characters = input.chars().count();
    characters <= MAX_INPUT_CHARACTERS
        && input.len() <= MAX_INPUT_BYTES
        && cursor <= characters
        && !input.chars().any(char::is_control)
}

fn valid_candidate(candidate: &CommandSuggestionCandidate, input: &str) -> bool {
    let input_length = input.chars().count();
    let replacement_length = candidate.replacement_text.chars().count();
    candidate.replacement_range.start <= candidate.replacement_range.end
        && candidate.replacement_range.end <= input_length
        && candidate.score.is_finite()
        && safe_candidate_text(&candidate.id)
        && safe_candidate_text(&candidate.display_text)
        && safe_candidate_text(&candidate.suffix)
        && replacement_length <= MAX_INPUT_CHARACTERS
        && candidate.replacement_text.len() <= MAX_INPUT_BYTES
        && !candidate.replacement_text.chars().any(char::is_control)
        && candidate
            .description
            .as_deref()
            .is_none_or(safe_candidate_text)
        && candidate
            .source_explanation
            .as_deref()
            .is_none_or(safe_candidate_text)
        && candidate
            .merged_source_explanations
            .iter()
            .all(|value| safe_candidate_text(value))
}

fn safe_candidate_text(value: &str) -> bool {
    value.chars().count() <= MAX_INPUT_CHARACTERS
        && value.len() <= MAX_INPUT_BYTES
        && !value.chars().any(char::is_control)
}

fn presentation_for(mode: SuggestionQueryMode) -> SuggestionPresentation {
    match mode {
        SuggestionQueryMode::Inline => SuggestionPresentation::Inline,
        SuggestionQueryMode::Menu => SuggestionPresentation::Menu,
    }
}

pub(crate) fn appendable_suffix<'a>(
    candidate: &'a CommandSuggestionCandidate,
    query: &TerminalSuggestionQuery,
) -> Option<&'a str> {
    if candidate.activation != CommandSuggestionActivation::Insert
        || query.cursor != query.input.chars().count()
        || candidate.replacement_range.end != query.cursor
        || candidate.replacement_range.start > query.cursor
    {
        return None;
    }
    let typed = query
        .input
        .chars()
        .skip(candidate.replacement_range.start)
        .collect::<String>();
    candidate
        .replacement_text
        .strip_prefix(&typed)
        .filter(|suffix| {
            !suffix.is_empty()
                && suffix.len() <= SHELL_EDITING_MAX_SUFFIX_BYTES
                && query.cursor + suffix.chars().count() <= SHELL_EDITING_MAX_INPUT_CHARACTERS
        })
}

fn accepted_replacement_end(
    candidate: &CommandSuggestionCandidate,
    query: &TerminalSuggestionQuery,
    partial_accept: bool,
) -> usize {
    let total = candidate.replacement_text.chars().count();
    if !partial_accept || query.mode != SuggestionQueryMode::Inline {
        return total;
    }
    let typed_length = candidate
        .replacement_range
        .end
        .saturating_sub(candidate.replacement_range.start);
    candidate
        .accept_boundaries
        .iter()
        .copied()
        .filter(|boundary| {
            *boundary > typed_length
                && *boundary < total
                && candidate
                    .replacement_text
                    .grapheme_indices(true)
                    .any(|(offset, _)| {
                        candidate.replacement_text[..offset].chars().count() == *boundary
                    })
                && !ends_with_unpaired_escape(&candidate.replacement_text, *boundary)
        })
        .min()
        .unwrap_or(total)
}

fn ends_with_unpaired_escape(text: &str, boundary: usize) -> bool {
    let prefix = text.chars().take(boundary).collect::<Vec<_>>();
    let Some(&last) = prefix.last() else {
        return false;
    };
    matches!(last, '\\' | '`')
        && prefix
            .iter()
            .rev()
            .take_while(|character| **character == last)
            .count()
            % 2
            == 1
}

fn build_edit_plan(
    query: &TerminalSuggestionQuery,
    candidate: &CommandSuggestionCandidate,
    replacement_text: &str,
) -> Option<(String, usize, Vec<TerminalInputEvent>)> {
    let start = candidate.replacement_range.start;
    let end = candidate.replacement_range.end;
    if start > end || !valid_input(&query.input, query.cursor) {
        return None;
    }
    if candidate.activation == CommandSuggestionActivation::OpenSnippetPanel {
        return Some((query.input.clone(), query.cursor, Vec::new()));
    }
    appendable_suffix(candidate, query)?;
    let typed = query.input.chars().skip(start).collect::<String>();
    let suffix = replacement_text
        .strip_prefix(&typed)
        .filter(|text| !text.is_empty())?;
    let mut updated = query.input.clone();
    updated.push_str(suffix);
    let cursor_after = query.cursor + suffix.chars().count();
    if !valid_input(&updated, cursor_after) {
        return None;
    }
    Some((
        updated,
        cursor_after,
        vec![TerminalInputEvent::Paste(suffix.to_owned())],
    ))
}

fn empty_projection(
    binding: UiSessionBinding,
    version: TerminalCommandContextVersion,
) -> Projection {
    Projection {
        binding,
        version,
        input: String::new(),
        cursor: 0,
        mode: SuggestionQueryMode::Inline,
    }
}

fn edit_projection(
    input: &str,
    cursor: usize,
    event: &TerminalInputEvent,
) -> ProjectionInputUpdate {
    match event {
        TerminalInputEvent::Text(text) | TerminalInputEvent::Paste(text) => {
            insert_projection_text(input, cursor, text)
        }
        TerminalInputEvent::KeyWithText { event, text, .. }
            if event.phase != KeyPhase::Release
                && !event.modifiers.control
                && !event.modifiers.alt
                && !event.modifiers.super_key =>
        {
            insert_projection_text(input, cursor, text)
        }
        TerminalInputEvent::KeyWithText { event, .. } if event.phase == KeyPhase::Release => {
            ProjectionInputUpdate::NoChange
        }
        TerminalInputEvent::Key(key) if key.phase == KeyPhase::Release => {
            ProjectionInputUpdate::NoChange
        }
        TerminalInputEvent::Key(key) if key.modifiers != InputModifiers::default() => {
            ProjectionInputUpdate::Invalid
        }
        TerminalInputEvent::Key(key) => {
            let mut characters = input.chars().collect::<Vec<_>>();
            if cursor > characters.len() {
                return ProjectionInputUpdate::Invalid;
            }
            let next_cursor = match key.key {
                TerminalKey::Character(_) => return ProjectionInputUpdate::Invalid,
                TerminalKey::Backspace => {
                    if cursor > 0 {
                        characters.remove(cursor - 1);
                    }
                    cursor.saturating_sub(1)
                }
                TerminalKey::Delete => {
                    if cursor < characters.len() {
                        characters.remove(cursor);
                    }
                    cursor
                }
                TerminalKey::Left => cursor.saturating_sub(1),
                TerminalKey::Right => cursor.saturating_add(1).min(characters.len()),
                TerminalKey::Home => 0,
                TerminalKey::End => characters.len(),
                TerminalKey::Enter
                | TerminalKey::Tab
                | TerminalKey::Escape
                | TerminalKey::BackTab
                | TerminalKey::Up
                | TerminalKey::Down
                | TerminalKey::Insert
                | TerminalKey::PageUp
                | TerminalKey::PageDown
                | TerminalKey::Function(_) => return ProjectionInputUpdate::Invalid,
            };
            let updated = characters.into_iter().collect::<String>();
            if valid_input(&updated, next_cursor) {
                ProjectionInputUpdate::Updated(updated, next_cursor)
            } else {
                ProjectionInputUpdate::Invalid
            }
        }
        TerminalInputEvent::KeyWithText { .. }
        | TerminalInputEvent::Mouse(_)
        | TerminalInputEvent::Wheel { .. }
        | TerminalInputEvent::Focus(_) => ProjectionInputUpdate::Invalid,
    }
}

fn insert_projection_text(input: &str, cursor: usize, text: &str) -> ProjectionInputUpdate {
    if text.is_empty() {
        return ProjectionInputUpdate::NoChange;
    }
    let mut characters = input.chars().collect::<Vec<_>>();
    if cursor > characters.len() || text.chars().any(char::is_control) {
        return ProjectionInputUpdate::Invalid;
    }
    let inserted_characters = text.chars().count();
    characters.splice(cursor..cursor, text.chars());
    let updated = characters.into_iter().collect::<String>();
    let next_cursor = cursor.saturating_add(inserted_characters);
    if valid_input(&updated, next_cursor) {
        ProjectionInputUpdate::Updated(updated, next_cursor)
    } else {
        ProjectionInputUpdate::Invalid
    }
}
