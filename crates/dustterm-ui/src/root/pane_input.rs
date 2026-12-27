//! Text input of one terminal pane, bound to one session for its whole life.

use std::ops::Range;

use gpui_kit::{
    Bounds, ClipboardItem, Context, EntityInputHandler, FocusHandle, Pixels, Point, UTF16Selection,
    Window, bounds, point, px, size,
};
use dustterm_application::sessions::UiSessionBinding;
use dustterm_domain::identity::SessionId;
use dustterm_terminal::{input::TerminalInputEvent, snapshot::TerminalCursor};

use crate::{
    root::terminal_ime::{
        ImeCompositionBinding, ImeInputDecision, ImeTextSource, TerminalImeState,
    },
    terminal_metrics::TerminalMetrics,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaneTextOrigin {
    Plain,
    Composition { generation: u64 },
}

pub(super) fn ime_diagnostics_enabled() -> bool {
    std::env::var_os("DUSTTERM_TERMINAL_RESIZE_DIAGNOSTICS").is_some_and(|value| value == "1")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaneTerminalInputEvent {
    pub binding: UiSessionBinding,
    pub event: TerminalInputEvent,
    pub text_origin: Option<PaneTextOrigin>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaneImePreview {
    pub text: String,
    pub selection_bytes: Range<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PaneTerminalViewportEvent {
    pub binding: UiSessionBinding,
}

#[derive(Clone, Debug)]
struct PaneImeProjection {
    cursor: TerminalCursor,
    scrollback_offset: usize,
    metrics: TerminalMetrics,
}

impl PaneImeProjection {
    fn allows_candidate_position(&self) -> bool {
        self.scrollback_offset == 0
    }
}

struct PaneInputState {
    binding: UiSessionBinding,
    ime: TerminalImeState,
    composition: Option<ImeCompositionBinding>,
    buffer: String,
    selection_bytes: Range<usize>,
    active: bool,
    focus_loss_pending: bool,
    plain_keydown_after_focus_loss: Option<String>,
}

impl PaneInputState {
    fn new(binding: UiSessionBinding) -> Self {
        let ime = TerminalImeState::new(binding.clone());
        Self {
            binding,
            ime,
            composition: None,
            buffer: String::new(),
            selection_bytes: 0..0,
            active: true,
            focus_loss_pending: false,
            plain_keydown_after_focus_loss: None,
        }
    }

    fn update_composition(
        &mut self,
        text: &str,
        selected_range_utf16: Option<Range<usize>>,
    ) -> Option<u64> {
        if !self.active {
            return None;
        }

        let token = self.ime.begin_or_update_composition();
        let generation = token.generation();
        self.composition = Some(token);
        self.focus_loss_pending = false;
        self.plain_keydown_after_focus_loss = None;
        self.buffer.clear();
        self.buffer.push_str(text);
        self.selection_bytes = selected_range_utf16
            .map(|range| utf16_range_to_bytes(&self.buffer, range))
            .unwrap_or_else(|| self.buffer.len()..self.buffer.len());
        Some(generation)
    }

    fn cancel_composition(&mut self) {
        if !self.active {
            return;
        }
        self.ime.cancel_for_close();
        self.composition = None;
        self.buffer.clear();
        self.selection_bytes = 0..0;
    }

    fn lose_focus(&mut self) {
        if !self.active {
            return;
        }
        let had_composition = self.composition.is_some();
        self.ime.cancel_for_focus_loss();
        self.composition = None;
        self.buffer.clear();
        self.selection_bytes = 0..0;
        self.focus_loss_pending = had_composition;
        self.plain_keydown_after_focus_loss = None;
    }

    fn note_plain_keydown_after_focus_loss(&mut self, text: Option<&str>) {
        if !self.focus_loss_pending {
            return;
        }
        self.plain_keydown_after_focus_loss =
            text.filter(|text| !text.is_empty()).map(str::to_owned);
    }

    fn commit_text(&mut self, text: &str) -> Option<(String, ImeTextSource)> {
        if !self.active {
            return None;
        }

        if self.focus_loss_pending && self.composition.is_none() {
            let matches_fresh_keydown =
                self.plain_keydown_after_focus_loss.take().as_deref() == Some(text);
            if !matches_fresh_keydown {
                return None;
            }
            self.focus_loss_pending = false;
        }

        let decision = match self.composition.as_ref() {
            Some(token) => self
                .ime
                .commit_composition(Some(token), Some(&self.binding), text),
            None => self.ime.accept_plain_text(Some(&self.binding), text),
        };
        self.composition = None;
        self.buffer.clear();
        self.selection_bytes = 0..0;

        match decision {
            ImeInputDecision::Accepted(bound) => Some((bound.text, bound.source)),
            ImeInputDecision::Stale { .. }
            | ImeInputDecision::Unbound
            | ImeInputDecision::CompositionActive => None,
        }
    }

    fn invalidate(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        self.ime.cancel_for_close();
        self.composition = None;
        self.buffer.clear();
        self.selection_bytes = 0..0;
    }

    fn can_send_kitty_associated_text(&self) -> bool {
        self.active && self.composition.is_none()
    }

    fn needs_focus_loss_cancellation(&self) -> bool {
        self.active && (self.composition.is_some() || self.plain_keydown_after_focus_loss.is_some())
    }
}

pub struct PaneTerminalInputHandler {
    state: PaneInputState,
    focus_handle: FocusHandle,
    projection: Option<PaneImeProjection>,
}

impl PaneTerminalInputHandler {
    pub fn new(binding: UiSessionBinding, focus_handle: FocusHandle) -> Self {
        Self {
            state: PaneInputState::new(binding),
            focus_handle,
            projection: None,
        }
    }

    pub fn binding(&self) -> &UiSessionBinding {
        &self.state.binding
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus_handle.clone()
    }

    pub fn ime_preview(&self) -> Option<PaneImePreview> {
        (self.is_composing()
            && self
                .projection
                .as_ref()
                .is_some_and(PaneImeProjection::allows_candidate_position))
        .then(|| PaneImePreview {
            text: self.state.buffer.clone(),
            selection_bytes: self.state.selection_bytes.clone(),
        })
    }

    pub fn is_composing(&self) -> bool {
        self.state.active && self.state.composition.is_some()
    }

    pub fn can_send_kitty_associated_text(&self) -> bool {
        self.state.can_send_kitty_associated_text()
    }

    pub fn needs_focus_loss_cancellation(&self) -> bool {
        self.state.needs_focus_loss_cancellation()
    }

    pub fn note_plain_keydown_after_focus_loss(&mut self, text: Option<&str>) {
        self.state.note_plain_keydown_after_focus_loss(text);
    }

    pub fn cancel_for_focus_loss(&mut self, cx: &mut Context<Self>) {
        self.state.lose_focus();
        cx.notify();
    }

    pub fn update_projection(
        &mut self,
        binding: &UiSessionBinding,
        snapshot_session_id: &SessionId,
        cursor: Option<TerminalCursor>,
        scrollback_offset: usize,
        metrics: TerminalMetrics,
    ) -> bool {
        if !projection_matches_binding(
            &self.state.binding,
            binding,
            snapshot_session_id,
            self.state.active,
        ) {
            self.projection = None;
            return false;
        }

        self.projection = cursor.map(|cursor| PaneImeProjection {
            cursor,
            scrollback_offset,
            metrics,
        });
        true
    }

    pub fn invalidate(&mut self, cx: &mut Context<Self>) {
        self.state.invalidate();
        self.projection = None;
        cx.notify();
    }

    pub fn emit_input_event(&mut self, event: TerminalInputEvent, cx: &mut Context<Self>) -> bool {
        if !self.state.active {
            return false;
        }
        cx.emit(PaneTerminalInputEvent {
            binding: self.state.binding.clone(),
            event,
            text_origin: None,
        });
        true
    }

    fn emit_text_commit(&mut self, text: &str, window: &Window, cx: &mut Context<Self>) {
        if ime_diagnostics_enabled() {
            tracing::info!(
                event = "TERMINAL_IME_DIAGNOSTIC",
                phase = 1_u64,
                count = text.encode_utf16().count() as u64,
                ime_focus_owned = u64::from(self.focus_handle.is_focused(window))
            );
        }
        if !self.focus_handle.is_focused(window) {
            if ime_diagnostics_enabled() {
                tracing::info!(
                    event = "TERMINAL_IME_DIAGNOSTIC",
                    phase = 2_u64,
                    ime_reason = 1_u64
                );
            }
            self.state.lose_focus();
            cx.notify();
            return;
        }
        let committed = self.state.commit_text(text);
        if ime_diagnostics_enabled() {
            tracing::info!(
                event = "TERMINAL_IME_DIAGNOSTIC",
                phase = 3_u64,
                ime_accepted = u64::from(committed.is_some())
            );
        }
        if let Some((text, source)) = committed {
            let text_origin = match source {
                ImeTextSource::Plain => PaneTextOrigin::Plain,
                ImeTextSource::Composition { generation } => {
                    PaneTextOrigin::Composition { generation }
                }
            };
            cx.emit(PaneTerminalInputEvent {
                binding: self.state.binding.clone(),
                event: TerminalInputEvent::Text(text),
                text_origin: Some(text_origin),
            });
        }
        cx.notify();
    }
}

impl gpui_kit::EventEmitter<PaneTerminalInputEvent> for PaneTerminalInputHandler {}
impl gpui_kit::EventEmitter<PaneTerminalViewportEvent> for PaneTerminalInputHandler {}

impl EntityInputHandler for PaneTerminalInputHandler {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        if !self.accepts_focused_text_input(window) {
            return None;
        }
        let byte_range = utf16_range_to_bytes(&self.state.buffer, range);
        *adjusted_range = Some(bytes_to_utf16_range(&self.state.buffer, byte_range.clone()));
        self.state.buffer.get(byte_range).map(str::to_owned)
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.accepts_focused_text_input(window)
            .then(|| UTF16Selection {
                range: bytes_to_utf16_range(&self.state.buffer, self.state.selection_bytes.clone()),
                reversed: false,
            })
    }

    fn marked_text_range(
        &self,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        (self.accepts_focused_text_input(window) && !self.state.buffer.is_empty())
            .then(|| 0..self.state.buffer.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if ime_diagnostics_enabled() {
            tracing::info!(
                event = "TERMINAL_IME_DIAGNOSTIC",
                phase = 4_u64,
                count = self.state.buffer.encode_utf16().count() as u64
            );
        }
        self.state.cancel_composition();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.emit_text_commit(text, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ime_diagnostics_enabled() {
            tracing::info!(
                event = "TERMINAL_IME_DIAGNOSTIC",
                phase = 5_u64,
                count = new_text.encode_utf16().count() as u64,
                ime_focus_owned = u64::from(self.focus_handle.is_focused(window))
            );
        }
        if !self.accepts_focused_text_input(window) {
            self.state.lose_focus();
            cx.notify();
            return;
        }
        let composition_started = self.state.composition.is_none();
        if self
            .state
            .update_composition(new_text, new_selected_range)
            .is_some()
        {
            if composition_started {
                cx.emit(PaneTerminalViewportEvent {
                    binding: self.state.binding.clone(),
                });
            }
            cx.notify();
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if !self.accepts_focused_text_input(window) {
            return None;
        }
        let projection = self.projection.as_ref()?;
        if !projection.allows_candidate_position() {
            return None;
        }
        let mut style = window.text_style();
        style.font_family = projection.metrics.font_family.clone();
        style.font_size = px(projection.metrics.font_size).into();
        style.line_height = px(projection.metrics.line_height).into();
        style.font_weight = crate::terminal_metrics::font_weight(projection.metrics.font_weight);

        let byte_end = utf16_range_to_bytes(&self.state.buffer, 0..range_utf16.start).end;
        let prefix = self.state.buffer.get(..byte_end)?;
        let prefix_width = if prefix.is_empty() {
            px(0.0)
        } else {
            window
                .text_system()
                .shape_line(
                    prefix.into(),
                    px(projection.metrics.font_size),
                    &[style.to_run(prefix.len())],
                    None,
                )
                .width()
        };
        let cell_width = projection.metrics.cell_width(window);
        let cell_origin = projection.metrics.cell_origin(
            element_bounds.origin,
            projection.cursor.row,
            projection.cursor.column,
            cell_width,
        );
        let origin = point(cell_origin.x + prefix_width, cell_origin.y);
        Some(bounds(
            origin,
            size(cell_width, px(projection.metrics.line_height)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.accepts_focused_text_input(window).then_some(0)
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        if self.accepts_focused_text_input(window) {
            self.state.selection_bytes = utf16_range_to_bytes(&self.state.buffer, range_utf16);
        }
    }

    fn text_length_utf16(&mut self, window: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        self.accepts_focused_text_input(window)
            .then(|| self.state.buffer.encode_utf16().count())
    }

    fn accepts_text_input(&self, window: &mut Window, _: &mut Context<Self>) -> bool {
        self.accepts_focused_text_input(window)
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if !self.accepts_focused_text_input(window) {
            self.state.lose_focus();
            cx.notify();
            return;
        }
        let Some(text) = item.text() else {
            return;
        };
        self.emit_input_event(TerminalInputEvent::Paste(text), cx);
    }
}

impl PaneTerminalInputHandler {
    fn accepts_focused_text_input(&self, window: &Window) -> bool {
        self.state.active && self.focus_handle.is_focused(window)
    }
}

pub(super) fn input_binding_is_focused(
    expected: &UiSessionBinding,
    registered: &UiSessionBinding,
    focused: Option<&UiSessionBinding>,
    focus_handle_is_focused: bool,
) -> bool {
    expected == registered && focused == Some(expected) && focus_handle_is_focused
}

fn utf16_range_to_bytes(text: &str, range: Range<usize>) -> Range<usize> {
    let start = byte_offset_for_utf16(text, range.start);
    let end = byte_offset_for_utf16(text, range.end);
    start.min(end)..start.max(end)
}

fn byte_offset_for_utf16(text: &str, target: usize) -> usize {
    let mut utf16_offset = 0;
    for (byte_offset, character) in text.char_indices() {
        if utf16_offset >= target {
            return byte_offset;
        }
        let next_offset = utf16_offset + character.len_utf16();
        if target < next_offset {
            return byte_offset;
        }
        utf16_offset = next_offset;
    }
    text.len()
}

fn bytes_to_utf16_range(text: &str, range: Range<usize>) -> Range<usize> {
    let start = byte_boundary_floor(text, range.start);
    let end = byte_boundary_floor(text, range.end);
    let start_utf16 = text[..start].encode_utf16().count();
    let end_utf16 = text[..end].encode_utf16().count();
    start_utf16.min(end_utf16)..start_utf16.max(end_utf16)
}

fn byte_boundary_floor(text: &str, offset: usize) -> usize {
    let mut boundary = offset.min(text.len());
    while !text.is_char_boundary(boundary) {
        boundary -= 1;
    }
    boundary
}

fn projection_matches_binding(
    handler_binding: &UiSessionBinding,
    projected_binding: &UiSessionBinding,
    snapshot_session_id: &SessionId,
    handler_is_active: bool,
) -> bool {
    handler_is_active
        && handler_binding == projected_binding
        && handler_binding.session_id == *snapshot_session_id
}

#[cfg(test)]
#[path = "../../tests/unit/pane_input.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/root_pane_input_ime_viewport.rs"]
mod ime_viewport_tests;
