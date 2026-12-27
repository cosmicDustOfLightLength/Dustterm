//! Cards for OSC 133 command blocks; the terminal grid is not changed.

use std::{
    collections::{HashMap, HashSet},
    fmt,
};

use gpui_kit::{
    ClickEvent, Context, EventEmitter, IntoElement, Render, Window, component::button::Button, div,
    prelude::*, px,
};
use dustterm_application::sessions::{
    CommandBlockId, CommandBlockState, CommandBlockText, CommandBlockTextUnknownReason,
    CommandBlockUnknownReason,
};
use dustterm_domain::identity::SessionId;

use crate::theme::ThemeTokens;

#[path = "command_block_image.rs"]
pub(crate) mod image_export;

const MAX_VISIBLE_BLOCKS: usize = 128;
const MAX_COMMAND_BYTES: usize = 4096;
const MAX_OUTPUT_BYTES: usize = 12 * 1024;
const MAX_COPY_BYTES: usize = 256 * 1024;
const TRUNCATION_MARKER: &str = "\n… output truncated …";

#[derive(Clone, Eq, PartialEq)]
pub enum CommandBlockContent {
    NotRequested,
    Loading,
    Available {
        text: String,
        capture_revision: Option<u64>,
        truncated: bool,
        complete: bool,
    },
    Incomplete {
        text: String,
        capture_revision: Option<u64>,
        reason: String,
        truncated: bool,
    },
    Unavailable(CommandBlockContentUnavailable),
}

#[derive(Clone, Eq, PartialEq)]
pub enum CommandBlockContentUnavailable {
    NotCaptured,
    SensitiveOrUnsafe,
    WriteNotAcknowledged,
    Evicted,
    CaptureUnavailable,
    Incomplete(String),
    QueryFailed(String),
}

#[derive(Clone, Eq, PartialEq)]
pub struct CommandBlockProjection {
    pub id: CommandBlockId,
    pub command: CommandBlockText,
    pub state: CommandBlockState,
    pub content: CommandBlockContent,
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct LatestSubmittedCommandBlock {
    pub(crate) id: CommandBlockId,
    pub(crate) session_generation: u64,
    pub(crate) capture_revision: Option<u64>,
    pub(crate) command: String,
}

impl fmt::Debug for LatestSubmittedCommandBlock {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LatestSubmittedCommandBlock")
            .field("id", &self.id)
            .field("session_generation", &self.session_generation)
            .field("capture_revision", &self.capture_revision)
            .field("command", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandBlockAction {
    ToggleExpanded { expanded: bool },
    CopyText,
    CopyImage,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandBlockEvent {
    pub session_id: SessionId,
    pub block_id: CommandBlockId,
    pub capture_revision: Option<u64>,
    pub action: CommandBlockAction,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextHighlightRange {
    pub start_byte: usize,
    pub end_byte: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextSegment {
    pub text: String,
    pub highlighted: bool,
}

pub struct CommandBlockTimeline {
    session_id: Option<SessionId>,
    session_generation: Option<u64>,
    revision: u64,
    blocks: Vec<CommandBlockProjection>,
    expanded: HashSet<CommandBlockId>,
    notices: HashMap<CommandBlockId, String>,
    snapshot_error: Option<String>,
}

impl EventEmitter<CommandBlockEvent> for CommandBlockTimeline {}

impl CommandBlockTimeline {
    pub fn new() -> Self {
        Self {
            session_id: None,
            session_generation: None,
            revision: 0,
            blocks: Vec::new(),
            expanded: HashSet::new(),
            notices: HashMap::new(),
            snapshot_error: None,
        }
    }

    pub fn set_session(&mut self, session_id: Option<SessionId>, cx: &mut Context<Self>) {
        if self.session_id == session_id {
            return;
        }
        self.session_id = session_id;
        self.session_generation = None;
        self.revision = 0;
        self.blocks.clear();
        self.expanded.clear();
        self.notices.clear();
        self.snapshot_error = None;
        cx.notify();
    }

    pub fn set_blocks(
        &mut self,
        session_id: &SessionId,
        session_generation: u64,
        revision: u64,
        blocks: Vec<CommandBlockProjection>,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id) {
            return;
        }
        if !should_accept_snapshot(
            self.session_generation,
            self.revision,
            session_generation,
            revision,
        ) {
            return;
        }

        let generation_changed = self.session_generation != Some(session_generation);
        if generation_changed {
            self.expanded.clear();
            self.notices.clear();
            self.blocks.clear();
        }
        let mut previous = self
            .blocks
            .drain(..)
            .map(|block| (block.id, block))
            .collect::<HashMap<_, _>>();
        let blocks = blocks
            .into_iter()
            .rev()
            .take(MAX_VISIBLE_BLOCKS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|mut block| {
                if let Some(old) = previous.remove(&block.id)
                    && block.content == CommandBlockContent::NotRequested
                {
                    block.content = old.content;
                }
                block
            })
            .collect::<Vec<_>>();
        let live_ids = blocks.iter().map(|block| block.id).collect::<HashSet<_>>();
        self.expanded.retain(|block_id| live_ids.contains(block_id));
        self.notices
            .retain(|block_id, _| live_ids.contains(block_id));
        self.session_generation = Some(session_generation);
        self.revision = revision;
        self.blocks = blocks;
        self.snapshot_error = None;
        cx.notify();
    }

    pub fn set_content(
        &mut self,
        session_id: &SessionId,
        session_generation: u64,
        block_id: CommandBlockId,
        content: CommandBlockContent,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id)
            || self.session_generation != Some(session_generation)
            || !self.blocks.iter().any(|block| block.id == block_id)
        {
            return;
        }
        if let Some(block) = self.blocks.iter_mut().find(|block| block.id == block_id) {
            block.content = content;
        }
        cx.notify();
    }

    pub fn set_notice(
        &mut self,
        session_id: &SessionId,
        session_generation: u64,
        block_id: CommandBlockId,
        notice: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id)
            || self.session_generation != Some(session_generation)
            || !self.blocks.iter().any(|block| block.id == block_id)
        {
            return;
        }
        if let Some(notice) = notice {
            self.notices.insert(block_id, notice);
        } else {
            self.notices.remove(&block_id);
        }
        cx.notify();
    }

    pub fn set_snapshot_error(
        &mut self,
        session_id: &SessionId,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id) {
            return;
        }
        self.snapshot_error = Some(message);
        cx.notify();
    }

    pub fn expanded_block_ids(&self) -> Vec<CommandBlockId> {
        self.expanded.iter().copied().collect()
    }

    pub fn binding(&self) -> Option<(&SessionId, u64)> {
        Some((self.session_id.as_ref()?, self.session_generation?))
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty() && self.snapshot_error.is_none()
    }

    pub(crate) fn block(&self, block_id: CommandBlockId) -> Option<&CommandBlockProjection> {
        self.blocks.iter().find(|block| block.id == block_id)
    }

    pub(crate) fn contains_block(&self, block_id: CommandBlockId) -> bool {
        self.block(block_id).is_some()
    }

    pub(crate) fn export_text(&self, block_id: CommandBlockId) -> Option<String> {
        block_export_text(self.block(block_id)?)
    }

    pub(crate) fn export_revision(&self, block_id: CommandBlockId) -> Option<u64> {
        block_export_revision(self.block(block_id)?)
    }

    pub(crate) fn is_expanded(&self, block_id: CommandBlockId) -> bool {
        self.expanded.contains(&block_id)
    }

    pub(crate) fn block_ids(&self) -> Vec<CommandBlockId> {
        self.blocks.iter().map(|block| block.id).collect()
    }

    pub(crate) fn latest_submitted_command_block(&self) -> Option<LatestSubmittedCommandBlock> {
        let block = self
            .blocks
            .iter()
            .rev()
            .find(|block| match &block.command {
                CommandBlockText::Known(command) => !command.trim().is_empty(),
                CommandBlockText::Unknown(_) => true,
            })?;
        let (_, session_generation) = self.binding()?;
        if block.id.session_generation != session_generation {
            return None;
        }
        let CommandBlockText::Known(command) = &block.command else {
            return None;
        };

        Some(LatestSubmittedCommandBlock {
            id: block.id,
            session_generation,
            capture_revision: self.export_revision(block.id),
            command: command.clone(),
        })
    }

    pub(crate) fn set_content_state(
        &mut self,
        session_id: &SessionId,
        session_generation: u64,
        block_id: CommandBlockId,
        content: CommandBlockContent,
        cx: &mut Context<Self>,
    ) {
        self.set_content(session_id, session_generation, block_id, content, cx);
    }

    fn toggle_expanded(&mut self, block_id: CommandBlockId, cx: &mut Context<Self>) {
        let Some(session_id) = self.session_id.clone() else {
            return;
        };
        let expanded = if self.expanded.remove(&block_id) {
            false
        } else {
            self.expanded.insert(block_id);
            true
        };
        if expanded
            && let Some(block) = self.blocks.iter_mut().find(|block| block.id == block_id)
            && block.content == CommandBlockContent::NotRequested
        {
            block.content = CommandBlockContent::Loading;
        }
        self.emit_action(
            session_id,
            block_id,
            CommandBlockAction::ToggleExpanded { expanded },
            cx,
        );
        cx.notify();
    }

    fn emit_action(
        &self,
        session_id: SessionId,
        block_id: CommandBlockId,
        action: CommandBlockAction,
        cx: &mut Context<Self>,
    ) {
        cx.emit(CommandBlockEvent {
            session_id,
            block_id,
            capture_revision: self.export_revision(block_id),
            action,
        });
    }
}

pub fn command_block_timeline_visible(rail_visible: bool, has_blocks: bool) -> bool {
    rail_visible && has_blocks
}

pub(crate) fn should_accept_snapshot(
    current_generation: Option<u64>,
    current_revision: u64,
    incoming_generation: u64,
    incoming_revision: u64,
) -> bool {
    current_generation != Some(incoming_generation) || incoming_revision >= current_revision
}

impl Default for CommandBlockTimeline {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for CommandBlockTimeline {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        let session_id = self.session_id.clone();
        let expanded = self.expanded.clone();
        let notices = self.notices.clone();
        let snapshot_error = self.snapshot_error.clone();
        let cards = self
            .blocks
            .iter()
            .rev()
            .map(|block| {
                let block_id = block.id;
                let is_expanded = expanded.contains(&block_id);
                let command = command_label(&block.command);
                let status = outcome_label(block.state);
                let status_color = match block.state {
                    CommandBlockState::Finished {
                        exit_code: Some(code),
                    } if code != 0 => theme.error,
                    CommandBlockState::Unknown(_) => theme.error,
                    _ => theme.muted,
                };
                let expand_label = if is_expanded {
                    crate::locale::text("Collapse output")
                } else {
                    crate::locale::text("Expand output")
                };
                let mut header = div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_size(theme.text_xs)
                            .text_color(status_color)
                            .child(crate::locale::text(status)),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new(format!("terminal-command-block-expand-{block_id:?}"))
                            .compact()
                            .label(expand_label)
                            .on_click(cx.listener(move |timeline, _: &ClickEvent, _, cx| {
                                timeline.toggle_expanded(block_id, cx);
                            })),
                    );
                let can_export = block_export_text(block).is_some();
                if can_export {
                    let copy_session = session_id.clone();
                    header = header.child(
                        Button::new(format!("terminal-command-block-copy-text-{block_id:?}"))
                            .compact()
                            .label(crate::locale::text("Copy text"))
                            .on_click(cx.listener(move |timeline, _: &ClickEvent, _, cx| {
                                if let Some(session_id) = copy_session.clone() {
                                    timeline.emit_action(
                                        session_id,
                                        block_id,
                                        CommandBlockAction::CopyText,
                                        cx,
                                    );
                                }
                            })),
                    );
                    let image_session = session_id.clone();
                    header = header.child(
                        Button::new(format!("terminal-command-block-copy-image-{block_id:?}"))
                            .compact()
                            .label(crate::locale::text("Copy image"))
                            .on_click(cx.listener(move |timeline, _: &ClickEvent, _, cx| {
                                if let Some(session_id) = image_session.clone() {
                                    timeline.emit_action(
                                        session_id,
                                        block_id,
                                        CommandBlockAction::CopyImage,
                                        cx,
                                    );
                                }
                            })),
                    );
                }

                let mut card = div()
                    .id(format!("terminal-command-block-{}", block_dom_id(block_id)))
                    .w_full()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded_md()
                    .bg(theme.panel)
                    .text_color(theme.foreground)
                    .child(header)
                    .child(div().text_color(theme.foreground).child(command));

                if is_expanded {
                    card = card.child(render_content(&block.content, &theme));
                }
                if let Some(notice) = notices.get(&block_id) {
                    card = card.child(
                        div()
                            .id(format!(
                                "terminal-command-block-notice-{}",
                                block_dom_id(block_id)
                            ))
                            .w_full()
                            .text_size(theme.text_xs)
                            .text_color(theme.error)
                            .child(crate::locale::text(notice.clone())),
                    );
                }
                card
            })
            .collect::<Vec<_>>();

        let mut timeline = div()
            .id("terminal-command-block-timeline")
            .w_full()
            .flex()
            .flex_col()
            .gap_1();
        if let Some(error) = snapshot_error {
            timeline = timeline.child(
                div()
                    .id("terminal-command-block-snapshot-error")
                    .w_full()
                    .p_2()
                    .rounded_md()
                    .text_color(theme.error)
                    .child(crate::locale::text(error)),
            );
        }
        timeline.children(cards)
    }
}

fn command_label(command: &CommandBlockText) -> String {
    match command {
        CommandBlockText::Known(command) => {
            format!("$ {}", truncate_at_boundary(command, MAX_COMMAND_BYTES))
        }
        CommandBlockText::Unknown(reason) => match reason {
            CommandBlockTextUnknownReason::NotCaptured => {
                crate::locale::text("Command text was not captured").to_string()
            }
            CommandBlockTextUnknownReason::SensitiveOrUnsafe => {
                crate::locale::text("Command text is hidden by safety rules").to_string()
            }
            CommandBlockTextUnknownReason::WriteNotAcknowledged => {
                crate::locale::text("Command text was not acknowledged").to_string()
            }
        },
    }
}

fn outcome_label(state: CommandBlockState) -> String {
    match state {
        CommandBlockState::Running => crate::locale::text("Running").to_string(),
        CommandBlockState::Finished { exit_code: Some(0) } => {
            crate::locale::text("Succeeded · exit code 0").to_string()
        }
        CommandBlockState::Finished {
            exit_code: Some(code),
        } => crate::locale::text(format!("Failed · exit code {code}")).to_string(),
        CommandBlockState::Finished { exit_code: None } => {
            crate::locale::text("Finished · exit code unknown").to_string()
        }
        CommandBlockState::Unknown(reason) => unknown_state_label(reason),
    }
}

fn unknown_state_label(reason: CommandBlockUnknownReason) -> String {
    match reason {
        CommandBlockUnknownReason::Superseded => crate::locale::text("Superseded").to_string(),
        CommandBlockUnknownReason::Disconnected => crate::locale::text("Disconnected").to_string(),
        CommandBlockUnknownReason::ReaderFailed => {
            crate::locale::text("Output read failed").to_string()
        }
        CommandBlockUnknownReason::WriterFailed => {
            crate::locale::text("Input write failed").to_string()
        }
        CommandBlockUnknownReason::Closed => crate::locale::text("Session closed").to_string(),
        CommandBlockUnknownReason::Reconnected => {
            crate::locale::text("Session reconnected").to_string()
        }
    }
}

pub(crate) fn block_export_text(block: &CommandBlockProjection) -> Option<String> {
    let CommandBlockText::Known(command) = &block.command else {
        return None;
    };
    block_export_revision(block)?;
    let (output, status_suffix) = match &block.content {
        CommandBlockContent::Available {
            text,
            truncated,
            complete,
            ..
        } => (
            text.as_str(),
            if *truncated {
                crate::locale::text("\n… transcript was truncated …").to_string()
            } else if !complete {
                crate::locale::text("\n… output is still being captured and may be incomplete …")
                    .to_string()
            } else {
                String::new()
            },
        ),
        CommandBlockContent::Incomplete {
            text,
            reason,
            truncated,
            ..
        } => (
            text.as_str(),
            format!(
                "\n\n… {}: {}{} …",
                crate::locale::text("Output is incomplete"),
                reason,
                if *truncated {
                    crate::locale::text("; transcript was truncated")
                } else {
                    "".into()
                },
            ),
        ),
        CommandBlockContent::NotRequested
        | CommandBlockContent::Loading
        | CommandBlockContent::Unavailable(_) => return None,
    };
    let mut payload = format!("$ {command}\n{output}");
    if status_suffix.is_empty() {
        return Some(truncate_with_marker(&payload, MAX_COPY_BYTES));
    }
    payload = truncate_with_marker(&payload, MAX_COPY_BYTES.saturating_sub(status_suffix.len()));
    payload.push_str(&status_suffix);
    Some(payload)
}

pub(crate) fn block_export_revision(block: &CommandBlockProjection) -> Option<u64> {
    match &block.content {
        CommandBlockContent::Available {
            capture_revision: Some(revision),
            ..
        }
        | CommandBlockContent::Incomplete {
            capture_revision: Some(revision),
            ..
        } => Some(*revision),
        _ => None,
    }
}

pub(crate) fn capture_revision_matches(expected: Option<u64>, current: Option<u64>) -> bool {
    expected.is_some() && expected == current
}

fn truncate_with_marker(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    if max_bytes == 0 {
        return String::new();
    }
    if max_bytes < TRUNCATION_MARKER.len() {
        let end = previous_char_boundary(TRUNCATION_MARKER, max_bytes);
        return TRUNCATION_MARKER[..end].to_owned();
    }
    let content_budget = max_bytes.saturating_sub(TRUNCATION_MARKER.len());
    let end = previous_char_boundary(text, content_budget.min(text.len()));
    format!("{}{}", &text[..end], TRUNCATION_MARKER)
}

fn render_content(content: &CommandBlockContent, theme: &ThemeTokens) -> gpui_kit::AnyElement {
    let (text, notice) = match content {
        CommandBlockContent::NotRequested => (
            crate::locale::text("Expand to load output.").to_string(),
            None,
        ),
        CommandBlockContent::Loading => (crate::locale::text("Loading output…").to_string(), None),
        CommandBlockContent::Available {
            text,
            truncated,
            complete,
            ..
        } => {
            let locally_truncated = text.len() > MAX_OUTPUT_BYTES;
            let preview = truncate_at_boundary(text, MAX_OUTPUT_BYTES);
            let notice = if *truncated || locally_truncated {
                Some(crate::locale::text("Output is truncated").to_string())
            } else if !complete {
                Some(crate::locale::text("Output is still being captured").to_string())
            } else {
                None
            };
            (preview, notice)
        }
        CommandBlockContent::Incomplete {
            text,
            reason,
            truncated,
            ..
        } => {
            let preview = truncate_at_boundary(text, MAX_OUTPUT_BYTES);
            let suffix = if *truncated {
                crate::locale::text(" · truncated")
            } else {
                "".into()
            };
            (
                preview,
                Some(format!(
                    "{}{} · {}",
                    crate::locale::text("Incomplete output"),
                    suffix,
                    reason
                )),
            )
        }
        CommandBlockContent::Unavailable(reason) => (content_unavailable_label(reason), None),
    };
    let mut output = div()
        .id("terminal-command-block-output")
        .w_full()
        .max_h(px(260.))
        .overflow_y_scroll()
        .p_2()
        .rounded_sm()
        .bg(theme.background)
        .text_size(px(11.))
        .text_color(theme.foreground)
        .child(text);
    if let Some(notice) = notice {
        output = output.child(
            div()
                .w_full()
                .text_size(theme.text_xs)
                .text_color(theme.muted)
                .child(crate::locale::text(notice)),
        );
    }
    output.into_any_element()
}

fn content_unavailable_label(reason: &CommandBlockContentUnavailable) -> String {
    match reason {
        CommandBlockContentUnavailable::NotCaptured => {
            crate::locale::text("Output was not captured").to_string()
        }
        CommandBlockContentUnavailable::SensitiveOrUnsafe => {
            crate::locale::text("Output is unavailable due to safety rules").to_string()
        }
        CommandBlockContentUnavailable::WriteNotAcknowledged => {
            crate::locale::text("Command input was not acknowledged; output is not associated")
                .to_string()
        }
        CommandBlockContentUnavailable::Evicted => {
            crate::locale::text("Output was evicted from the bounded buffer").to_string()
        }
        CommandBlockContentUnavailable::CaptureUnavailable => {
            crate::locale::text("Output transcript is unavailable").to_string()
        }
        CommandBlockContentUnavailable::Incomplete(reason) => {
            crate::locale::text(format!("Output is incomplete · {reason}")).to_string()
        }
        CommandBlockContentUnavailable::QueryFailed(message) => message.clone(),
    }
}

pub fn normalized_text_segments(text: &str, ranges: &[TextHighlightRange]) -> Vec<TextSegment> {
    if text.is_empty() {
        return Vec::new();
    }

    let mut normalized = ranges
        .iter()
        .filter_map(|range| {
            if range.start_byte >= range.end_byte || range.start_byte >= text.len() {
                return None;
            }
            let start = previous_char_boundary(text, range.start_byte.min(text.len()));
            let end = next_char_boundary(text, range.end_byte.min(text.len()));
            (start < end).then_some(start..end)
        })
        .collect::<Vec<_>>();
    normalized.sort_by_key(|range| (range.start, range.end));

    let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
    for range in normalized {
        if let Some(previous) = merged.last_mut()
            && range.start <= previous.end
        {
            previous.end = previous.end.max(range.end);
            continue;
        }
        merged.push(range);
    }

    let mut segments = Vec::with_capacity(merged.len().saturating_mul(2).saturating_add(1));
    let mut cursor = 0;
    for range in merged {
        if cursor < range.start {
            segments.push(TextSegment {
                text: text[cursor..range.start].to_owned(),
                highlighted: false,
            });
        }
        segments.push(TextSegment {
            text: text[range.clone()].to_owned(),
            highlighted: true,
        });
        cursor = range.end;
    }
    if cursor < text.len() {
        segments.push(TextSegment {
            text: text[cursor..].to_owned(),
            highlighted: false,
        });
    }
    segments
}

fn truncate_at_boundary(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let end = previous_char_boundary(text, max_bytes);
    format!("{}…", &text[..end])
}

fn previous_char_boundary(text: &str, mut offset: usize) -> usize {
    while offset > 0 && !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn next_char_boundary(text: &str, mut offset: usize) -> usize {
    while offset < text.len() && !text.is_char_boundary(offset) {
        offset += 1;
    }
    offset
}

fn block_dom_id(block_id: CommandBlockId) -> String {
    format!(
        "{}-{}-{}",
        block_id.session_generation, block_id.prompt_epoch, block_id.ordinal
    )
}

#[cfg(test)]
#[path = "../../../tests/unit/terminal_command_blocks.rs"]
mod tests;
