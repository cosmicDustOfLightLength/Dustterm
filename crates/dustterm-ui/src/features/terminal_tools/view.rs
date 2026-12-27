//! Right panel with the terminal tools.

use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, IntoElement, Render,
    Subscription, Window, WindowAppearance, component::button::Button, div, prelude::*,
};
use dustterm_application::preferences::{TerminalKeywordHighlightSettings, ThemeMode};
use dustterm_application::sessions::{
    UiSessionBinding,
    logging::{SessionLogFormat, SessionLogState},
};
use dustterm_domain::identity::SessionId;
use dustterm_terminal::snapshot::{
    RenderSnapshot, SelectionViewport, TerminalPoint, TerminalRow, TerminalSearchRequest,
    TerminalSearchResult, TerminalSelection, TerminalSelectionKind, TerminalSelectionSide,
};

use crate::terminal_canvas::{
    TerminalCellOverlay, TerminalOverlayKind, TerminalOverlayStyle, scrollbar_drag_offset,
};
use crate::theme::ThemeTokens;

use super::selection::{
    CompletedViewportSelectionDrag, TerminalSelectionGestureFrame, TerminalSelectionGestureToken,
    ViewportCell, ViewportSelectionDrag,
};
use super::{
    BroadcastEvent, BroadcastTargetPicker, BroadcastTargetProjection, CommandBlockAction,
    CommandBlockProjection, CommandBlockTimeline, LatestSubmittedCommandBlock, SafeTerminalLink,
    SelectionControls, TerminalLogControls, TerminalLogEvent, TerminalSearchEvent,
    TerminalSearchToolbar, TerminalSelectionEvent, selection_from_viewport_drag,
    validate_terminal_link,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalToolsEvent {
    Search {
        session_id: SessionId,
        request_id: u64,
        request: TerminalSearchRequest,
        navigate: bool,
        safe_top_rows: u16,
    },
    SelectMatch {
        session_id: SessionId,
        request_id: u64,
        request: TerminalSearchRequest,
        selected_match: usize,
        safe_top_rows: u16,
    },
    RefreshSearch {
        session_id: SessionId,
        request_id: u64,
        request: TerminalSearchRequest,
        selected_match: Option<usize>,
    },
    ToggleSearch {
        session_id: SessionId,
    },
    ClearSearch {
        session_id: SessionId,
    },
    CloseSearch {
        session_id: SessionId,
        via_escape: bool,
        restore_focus: bool,
    },
    SetSelection {
        session_id: SessionId,
        selection: Option<TerminalSelection>,
        gesture_id: Option<u64>,
        started: bool,
        finalized: bool,
        expected_revision: Option<u64>,
        viewport: Option<SelectionViewport>,
    },
    CancelSelectionGesture {
        session_id: SessionId,
        gesture_id: u64,
    },
    CopySelection {
        session_id: SessionId,
    },
    ClearSelection {
        session_id: SessionId,
    },
    OpenLink {
        link: SafeTerminalLink,
    },
    BroadcastStart {
        session_ids: Vec<SessionId>,
    },
    BroadcastStop,
    BroadcastCancel,
    LogStart {
        session_id: SessionId,
        format: SessionLogFormat,
    },
    LogStop {
        session_id: SessionId,
    },
    LogRefresh {
        session_id: SessionId,
    },
    CommandBlockAction {
        session_id: SessionId,
        block_id: dustterm_application::sessions::CommandBlockId,
        capture_revision: Option<u64>,
        action: CommandBlockAction,
    },
}

pub struct TerminalToolsView {
    session_id: Option<SessionId>,
    search: Entity<TerminalSearchToolbar>,
    selection: Entity<SelectionControls>,
    broadcast: Entity<BroadcastTargetPicker>,
    logs: Entity<TerminalLogControls>,
    command_blocks: Entity<CommandBlockTimeline>,
    keyword_overlays: super::KeywordOverlayProjector,
    search_result: Option<TerminalSearchResult>,
    search_result_revision: Option<u64>,
    search_overlay_cache: RefCell<Option<SearchOverlayCache>>,
    selection_drag: Option<ViewportSelectionDrag>,
    selection_drag_generation: u64,
    selection_autoscroll_last: Option<Instant>,
    selection_autoscroll_scheduled: Option<(UiSessionBinding, u64)>,
    scrollbar_drag: Option<TerminalScrollbarDrag>,
    active_search_request_id: u64,
    search_visible: bool,
    broadcast_visible: bool,
    command_block_rail_visible: bool,
    log_available: bool,
    keyword_error: Option<String>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone, Debug, PartialEq)]
struct TerminalScrollbarDrag {
    binding: UiSessionBinding,
    initial_offset: usize,
    max_offset: usize,
    pointer_start_y: f32,
    thumb_travel: f32,
}

struct SearchOverlayCache {
    snapshot: RenderSnapshot,
    overlays: Arc<[TerminalCellOverlay]>,
}

impl SearchOverlayCache {
    fn matches(&self, snapshot: &RenderSnapshot) -> bool {
        self.snapshot.session_id == snapshot.session_id
            && self.snapshot.revision == snapshot.revision
            && self.snapshot.size == snapshot.size
            && self.snapshot.grid_epoch == snapshot.grid_epoch
            && self.snapshot.scroll_origin == snapshot.scroll_origin
            && self.snapshot.history_size == snapshot.history_size
            && self.snapshot.scrollback_offset == snapshot.scrollback_offset
            && Arc::ptr_eq(&self.snapshot.rows, &snapshot.rows)
    }
}

impl EventEmitter<TerminalToolsEvent> for TerminalToolsView {}

impl TerminalToolsView {
    pub fn new(session_id: Option<SessionId>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| TerminalSearchToolbar::new(session_id.clone(), window, cx));
        let selection = cx.new(|_| SelectionControls::new(session_id.clone()));
        let broadcast = cx.new(|_| BroadcastTargetPicker::new(Vec::new()));
        let logs = cx.new(|_| TerminalLogControls::new(session_id.clone()));
        let command_blocks = cx.new(|cx| {
            let mut timeline = CommandBlockTimeline::new();
            timeline.set_session(session_id.clone(), cx);
            timeline
        });

        let search_subscription = cx.subscribe(&search, |view, _, event, cx| match event.clone() {
            TerminalSearchEvent::Search {
                session_id,
                request_id,
                request,
                navigate,
                safe_top_rows,
            } => {
                if view.session_id.as_ref() != Some(&session_id)
                    || !view.search_visible
                    || request_id != view.search.read(cx).current_request_id()
                    || request_id == view.active_search_request_id
                {
                    return;
                }
                view.active_search_request_id = request_id;
                view.clear_search_result();
                cx.emit(TerminalToolsEvent::Search {
                    session_id,
                    request_id,
                    request,
                    navigate,
                    safe_top_rows,
                });
                cx.notify();
            }
            TerminalSearchEvent::SelectMatch {
                session_id,
                request_id,
                request,
                selected_match,
                safe_top_rows,
            } => {
                if view.session_id.as_ref() != Some(&session_id)
                    || !view.search_visible
                    || request_id != view.search.read(cx).current_request_id()
                    || request_id == view.active_search_request_id
                {
                    return;
                }
                view.active_search_request_id = request_id;
                view.clear_search_result();
                cx.emit(TerminalToolsEvent::SelectMatch {
                    session_id,
                    request_id,
                    request,
                    selected_match,
                    safe_top_rows,
                });
                cx.notify();
            }
            TerminalSearchEvent::Refresh {
                session_id,
                request_id,
                request,
                selected_match,
            } => {
                if view.session_id.as_ref() != Some(&session_id)
                    || !view.search_visible
                    || request_id != view.search.read(cx).current_request_id()
                    || request_id == view.active_search_request_id
                {
                    return;
                }
                view.active_search_request_id = request_id;
                view.clear_search_result();
                cx.emit(TerminalToolsEvent::RefreshSearch {
                    session_id,
                    request_id,
                    request,
                    selected_match,
                });
                cx.notify();
            }
            TerminalSearchEvent::Clear {
                session_id,
                request_id,
            } => {
                if view.session_id.as_ref() != Some(&session_id) {
                    return;
                }
                view.active_search_request_id = request_id;
                view.clear_search_result();
                cx.emit(TerminalToolsEvent::ClearSearch { session_id });
                cx.notify();
            }
            TerminalSearchEvent::Close {
                session_id,
                request_id,
                via_escape,
                restore_focus,
            } => {
                if view.session_id.as_ref() != Some(&session_id) {
                    return;
                }
                view.active_search_request_id = request_id;
                view.search_visible = false;
                view.clear_search_result();
                cx.emit(TerminalToolsEvent::CloseSearch {
                    session_id,
                    via_escape,
                    restore_focus,
                });
                cx.notify();
            }
        });
        let selection_subscription =
            cx.subscribe(&selection, |_, _, event, cx| match event.clone() {
                TerminalSelectionEvent::Copy { session_id } => {
                    cx.emit(TerminalToolsEvent::CopySelection { session_id });
                }
                TerminalSelectionEvent::Clear { session_id } => {
                    cx.emit(TerminalToolsEvent::ClearSelection { session_id });
                }
            });
        let broadcast_subscription =
            cx.subscribe(&broadcast, |view, _, event, cx| match event.clone() {
                BroadcastEvent::Start { session_ids } => {
                    cx.emit(TerminalToolsEvent::BroadcastStart { session_ids });
                }
                BroadcastEvent::Stop => cx.emit(TerminalToolsEvent::BroadcastStop),
                BroadcastEvent::Cancel => {
                    view.broadcast_visible = false;
                    cx.emit(TerminalToolsEvent::BroadcastCancel);
                    cx.notify();
                }
            });
        let logs_subscription = cx.subscribe(&logs, |_, _, event, cx| match event.clone() {
            TerminalLogEvent::Start { session_id, format } => {
                cx.emit(TerminalToolsEvent::LogStart { session_id, format });
            }
            TerminalLogEvent::Stop { session_id } => {
                cx.emit(TerminalToolsEvent::LogStop { session_id });
            }
            TerminalLogEvent::Refresh { session_id } => {
                cx.emit(TerminalToolsEvent::LogRefresh { session_id });
            }
        });
        let command_blocks_subscription = cx.subscribe(&command_blocks, |view, _, event, cx| {
            if view.session_id.as_ref() != Some(&event.session_id) {
                return;
            }
            cx.emit(TerminalToolsEvent::CommandBlockAction {
                session_id: event.session_id.clone(),
                block_id: event.block_id,
                capture_revision: event.capture_revision,
                action: event.action,
            });
        });

        Self {
            session_id,
            search,
            selection,
            broadcast,
            logs,
            command_blocks,
            keyword_overlays: super::KeywordOverlayProjector::default(),
            search_result: None,
            search_result_revision: None,
            search_overlay_cache: RefCell::new(None),
            selection_drag: None,
            selection_drag_generation: 0,
            selection_autoscroll_last: None,
            selection_autoscroll_scheduled: None,
            scrollbar_drag: None,
            active_search_request_id: 0,
            search_visible: false,
            broadcast_visible: false,
            command_block_rail_visible: false,
            log_available: false,
            keyword_error: None,
            _subscriptions: vec![
                search_subscription,
                selection_subscription,
                broadcast_subscription,
                logs_subscription,
                command_blocks_subscription,
            ],
        }
    }

    pub fn set_session(
        &mut self,
        session_id: Option<SessionId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.session_id == session_id {
            return;
        }
        self.session_id = session_id.clone();
        self.selection_drag = None;
        self.selection_drag_generation = self.selection_drag_generation.wrapping_add(1);
        self.selection_autoscroll_last = None;
        self.selection_autoscroll_scheduled = None;
        self.scrollbar_drag = None;
        self.clear_search_result();
        self.active_search_request_id = self.search.update(cx, |search, cx| {
            search.set_session(session_id.clone(), window, cx);
            search.current_request_id()
        });
        self.selection.update(cx, |selection, cx| {
            selection.set_session(session_id.clone(), cx);
        });
        self.logs.update(cx, |logs, cx| {
            logs.set_session(session_id.clone(), cx);
        });
        self.command_blocks
            .update(cx, |timeline, cx| timeline.set_session(session_id, cx));
        self.search_visible = false;
        cx.notify();
    }

    pub fn refresh_locale(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search
            .update(cx, |search, cx| search.refresh_locale(window, cx));
    }

    pub fn open_search_for(
        &mut self,
        session_id: &SessionId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session_id.as_ref() != Some(session_id) {
            return false;
        }
        let changed = !self.search_visible;
        self.search_visible = true;
        self.active_search_request_id = self.search.read(cx).current_request_id();
        self.search
            .update(cx, |search, cx| search.focus(window, cx));
        if changed {
            cx.notify();
        }
        true
    }

    pub(crate) fn search_overlay(&self) -> Option<Entity<TerminalSearchToolbar>> {
        (self.search_visible && self.session_id.is_some()).then(|| self.search.clone())
    }

    pub(crate) fn refresh_search_after_view_revision(
        &mut self,
        session_id: &SessionId,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session_id.as_ref() != Some(session_id) || !self.search_visible {
            return false;
        }
        self.search
            .update(cx, |search, cx| search.refresh_after_view_revision(cx))
    }

    pub fn set_search_result(
        &mut self,
        session_id: &SessionId,
        request_id: u64,
        result: TerminalSearchResult,
        revision: u64,
        reveal_safe_margin_reached: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id)
            || self.active_search_request_id != request_id
        {
            return;
        }
        self.clear_search_result();
        self.search_result = Some(result.clone());
        self.search_result_revision = Some(revision);
        self.search.update(cx, |search, cx| {
            search.set_result(
                session_id,
                request_id,
                result,
                reveal_safe_margin_reached,
                cx,
            );
        });
    }

    pub(crate) fn set_search_suspended(&mut self, suspended: bool, cx: &mut Context<Self>) -> bool {
        self.search.update(cx, |search, cx| {
            if suspended {
                search.suspend_pending(cx)
            } else {
                search.resume_pending(cx)
            }
        })
    }

    pub fn set_search_error(
        &mut self,
        session_id: &SessionId,
        request_id: u64,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id)
            || self.active_search_request_id != request_id
        {
            return;
        }
        self.clear_search_result();
        let message = message.into();
        self.search.update(cx, |search, cx| {
            search.set_error(session_id, request_id, message, cx);
        });
    }

    pub fn set_search_busy(
        &mut self,
        session_id: &SessionId,
        request_id: u64,
        busy: bool,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id)
            || self.active_search_request_id != request_id
        {
            return;
        }
        self.search.update(cx, |search, cx| {
            search.set_busy(session_id, request_id, busy, cx);
        });
    }

    pub fn set_selection_summary(
        &mut self,
        session_id: &SessionId,
        selected_chars: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.selection.update(cx, |selection, cx| {
            selection.set_selected_chars(session_id, selected_chars, cx);
        });
    }

    pub fn set_broadcast_targets(
        &mut self,
        targets: Vec<BroadcastTargetProjection>,
        cx: &mut Context<Self>,
    ) {
        self.broadcast
            .update(cx, |picker, cx| picker.set_targets(targets, cx));
    }

    pub fn set_broadcast_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.broadcast
            .update(cx, |picker, cx| picker.set_active(active, cx));
        self.broadcast_visible = active || self.broadcast_visible;
        cx.notify();
    }

    pub fn set_broadcast_pending(&mut self, pending: bool, cx: &mut Context<Self>) {
        self.broadcast
            .update(cx, |picker, cx| picker.set_pending(pending, cx));
    }

    pub fn set_broadcast_error(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        let message = message.into();
        self.broadcast
            .update(cx, |picker, cx| picker.set_error(message, cx));
        self.broadcast_visible = true;
        cx.notify();
    }

    pub fn set_log_available(&mut self, available: bool, cx: &mut Context<Self>) {
        if self.log_available == available {
            return;
        }
        self.log_available = available;
        cx.notify();
    }

    pub fn set_log_state(
        &mut self,
        session_id: &SessionId,
        state: SessionLogState,
        cx: &mut Context<Self>,
    ) {
        self.logs
            .update(cx, |logs, cx| logs.set_state(session_id, state, cx));
    }

    pub fn set_log_error(
        &mut self,
        session_id: &SessionId,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let message = message.into();
        self.logs
            .update(cx, |logs, cx| logs.set_error(session_id, message, cx));
    }

    pub fn set_log_pending(
        &mut self,
        session_id: &SessionId,
        pending: bool,
        cx: &mut Context<Self>,
    ) {
        self.logs.update(cx, |logs, cx| {
            logs.set_pending(session_id, pending, cx);
        });
    }

    pub fn log_status_projection(&self, cx: &App) -> (bool, bool, bool, Option<SessionLogFormat>) {
        let logs = self.logs.read(cx);
        (
            self.log_available && self.session_id.is_some(),
            logs.is_active(),
            logs.is_pending(),
            logs.active_format(),
        )
    }

    pub fn set_command_blocks(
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
        self.command_blocks.update(cx, |timeline, cx| {
            timeline.set_blocks(session_id, session_generation, revision, blocks, cx)
        });
    }

    pub fn set_command_block_snapshot_error(
        &mut self,
        session_id: &SessionId,
        message: String,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id) {
            return;
        }
        self.command_blocks.update(cx, |timeline, cx| {
            timeline.set_snapshot_error(session_id, message, cx)
        });
    }

    pub fn set_command_block_content(
        &mut self,
        session_id: &SessionId,
        session_generation: u64,
        block_id: dustterm_application::sessions::CommandBlockId,
        content: super::command_blocks::CommandBlockContent,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id) {
            return;
        }
        self.command_blocks.update(cx, |timeline, cx| {
            timeline.set_content_state(session_id, session_generation, block_id, content, cx)
        });
    }

    pub fn set_command_block_notice(
        &mut self,
        session_id: &SessionId,
        session_generation: u64,
        block_id: dustterm_application::sessions::CommandBlockId,
        notice: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if self.session_id.as_ref() != Some(session_id) {
            return;
        }
        self.command_blocks.update(cx, |timeline, cx| {
            timeline.set_notice(session_id, session_generation, block_id, notice, cx)
        });
    }

    pub(crate) fn command_block_export_text(
        &self,
        block_id: dustterm_application::sessions::CommandBlockId,
        cx: &App,
    ) -> Option<String> {
        self.command_blocks.read(cx).export_text(block_id)
    }

    pub(crate) fn command_block_export_revision(
        &self,
        block_id: dustterm_application::sessions::CommandBlockId,
        cx: &App,
    ) -> Option<u64> {
        self.command_blocks.read(cx).export_revision(block_id)
    }

    pub(crate) fn command_block_is_expanded(
        &self,
        block_id: dustterm_application::sessions::CommandBlockId,
        cx: &App,
    ) -> bool {
        self.command_blocks.read(cx).is_expanded(block_id)
    }

    pub(crate) fn command_block_ids(
        &self,
        cx: &App,
    ) -> Vec<dustterm_application::sessions::CommandBlockId> {
        self.command_blocks.read(cx).block_ids()
    }

    pub(crate) fn expanded_command_block_ids(
        &self,
        cx: &App,
    ) -> Vec<dustterm_application::sessions::CommandBlockId> {
        self.command_blocks.read(cx).expanded_block_ids()
    }

    pub(crate) fn contains_command_block(
        &self,
        block_id: dustterm_application::sessions::CommandBlockId,
        cx: &App,
    ) -> bool {
        self.command_blocks.read(cx).contains_block(block_id)
    }

    pub(crate) fn command_block_binding(&self, cx: &App) -> Option<(SessionId, u64)> {
        self.command_blocks
            .read(cx)
            .binding()
            .map(|(session_id, generation)| (session_id.clone(), generation))
    }

    pub(crate) fn latest_submitted_command_block(
        &self,
        expected_session_id: &SessionId,
        cx: &App,
    ) -> Option<LatestSubmittedCommandBlock> {
        if self.session_id.as_ref() != Some(expected_session_id) {
            return None;
        }
        let timeline = self.command_blocks.read(cx);
        if timeline.binding()?.0 != expected_session_id {
            return None;
        }
        timeline.latest_submitted_command_block()
    }

    pub fn set_command_block_rail_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.command_block_rail_visible == visible {
            return;
        }
        self.command_block_rail_visible = visible;
        cx.notify();
    }

    pub fn session_id(&self) -> Option<&SessionId> {
        self.session_id.as_ref()
    }

    pub fn update_keyword_rules(
        &mut self,
        settings: TerminalKeywordHighlightSettings,
        theme_mode: ThemeMode,
        appearance: WindowAppearance,
        cx: &mut Context<Self>,
    ) -> Result<bool, String> {
        let dark_theme = effective_dark_theme(theme_mode, appearance);
        match self.keyword_overlays.update(settings, dark_theme) {
            Ok(projection_changed) => {
                let error_cleared = self.keyword_error.take().is_some();
                let visible_state_changed = projection_changed || error_cleared;
                if visible_state_changed {
                    cx.notify();
                }
                Ok(visible_state_changed)
            }
            Err(error) => {
                let message = crate::locale::text(
                    "Terminal keyword settings are invalid; the last valid rules remain active",
                )
                .to_string();
                if self.keyword_error.as_ref() != Some(&message) {
                    self.keyword_error = Some(message);
                    cx.notify();
                }
                Err(error)
            }
        }
    }

    pub(crate) fn render_overlays(&self, snapshot: &RenderSnapshot) -> Arc<[TerminalCellOverlay]> {
        if self.session_id.as_ref() != Some(&snapshot.session_id) || snapshot.size.columns() == 0 {
            return Arc::from([]);
        }

        let mut overlays = self.search_overlays(snapshot).to_vec();
        overlays.extend(
            self.keyword_overlays
                .project(snapshot)
                .iter()
                .map(|matched| TerminalCellOverlay {
                    range: matched.range.clone(),
                    kind: TerminalOverlayKind::Keyword,
                    style: Some(TerminalOverlayStyle {
                        foreground: matched.style.foreground,
                        background: matched.style.background,
                    }),
                }),
        );
        Arc::from(overlays)
    }

    fn clear_search_result(&mut self) {
        self.search_result = None;
        self.search_result_revision = None;
        *self.search_overlay_cache.get_mut() = None;
    }

    fn search_overlays(&self, snapshot: &RenderSnapshot) -> Arc<[TerminalCellOverlay]> {
        let Some(result) = self.search_result.as_ref() else {
            return Arc::from([]);
        };
        if let Some(cache) = self.search_overlay_cache.borrow().as_ref()
            && cache.matches(snapshot)
        {
            return cache.overlays.clone();
        }
        let projected = if result.projection.is_some() {
            result.project_visible_matches(snapshot)
        } else if crate::terminal_canvas::search_result_revision_matches(
            self.search_result_revision,
            snapshot.revision,
        ) {
            Some(Arc::from(
                result
                    .matches
                    .iter()
                    .cloned()
                    .enumerate()
                    .collect::<Vec<_>>(),
            ))
        } else {
            None
        };
        let mut overlays = Vec::new();
        if let Some(projected) = projected {
            for (match_index, matched) in projected.iter() {
                for row in snapshot.rows.iter() {
                    let line = row.absolute_line;
                    if line < matched.range.start.line || line > matched.range.end.line {
                        continue;
                    }
                    let start_column = if line == matched.range.start.line {
                        matched.range.start.column.min(snapshot.size.columns())
                    } else {
                        0
                    };
                    let end_column = if line == matched.range.end.line {
                        matched.range.end.column.min(snapshot.size.columns())
                    } else {
                        snapshot.size.columns()
                    };
                    if start_column >= end_column {
                        continue;
                    }
                    overlays.push(TerminalCellOverlay {
                        range: TerminalPoint {
                            line,
                            column: start_column,
                        }..TerminalPoint {
                            line,
                            column: end_column,
                        },
                        kind: if result.selected_match == Some(*match_index) {
                            TerminalOverlayKind::ActiveSearch
                        } else {
                            TerminalOverlayKind::Search
                        },
                        style: None,
                    });
                }
            }
        }
        let overlays: Arc<[TerminalCellOverlay]> = Arc::from(overlays);
        *self.search_overlay_cache.borrow_mut() = Some(SearchOverlayCache {
            snapshot: snapshot.clone(),
            overlays: overlays.clone(),
        });
        overlays
    }

    pub fn emit_viewport_selection(
        &mut self,
        rows: &[TerminalRow],
        columns: u16,
        start: ViewportCell,
        end: ViewportCell,
        kind: TerminalSelectionKind,
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(session_id), Some(selection)) = (
            self.session_id.clone(),
            selection_from_viewport_drag(rows, columns, start, end, kind),
        ) else {
            return false;
        };
        cx.emit(TerminalToolsEvent::SetSelection {
            session_id,
            selection: Some(selection),
            gesture_id: None,
            started: false,
            finalized: true,
            expected_revision: None,
            viewport: None,
        });
        true
    }

    pub fn begin_terminal_selection_drag(
        &mut self,
        session_id: SessionId,
        start: TerminalPoint,
        open_link_on_click: bool,
    ) -> bool {
        self.begin_terminal_selection_drag_with_clear(session_id, start, open_link_on_click, false)
    }

    pub fn begin_terminal_selection_drag_with_clear(
        &mut self,
        session_id: SessionId,
        start: TerminalPoint,
        open_link_on_click: bool,
        clear_selection_on_click: bool,
    ) -> bool {
        self.selection_autoscroll_last = None;
        self.selection_autoscroll_scheduled = None;
        self.scrollbar_drag = None;
        if self.session_id.as_ref() != Some(&session_id) {
            self.selection_drag = None;
            self.selection_drag_generation = self.selection_drag_generation.wrapping_add(1);
            return false;
        }
        self.selection_drag_generation = self.selection_drag_generation.wrapping_add(1);
        self.selection_drag = Some(ViewportSelectionDrag::new_with_clear_selection_on_click(
            session_id,
            start,
            open_link_on_click,
            clear_selection_on_click,
        ));
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_canvas_selection_gesture(
        &mut self,
        binding: UiSessionBinding,
        start: TerminalPoint,
        cell: ViewportCell,
        selection_kind: TerminalSelectionKind,
        expected_revision: u64,
        viewport: SelectionViewport,
        open_link_on_click: bool,
        clear_selection_on_click: bool,
        cx: &mut Context<Self>,
    ) -> Option<TerminalSelectionGestureToken> {
        if self.selection_drag.is_some() {
            self.cancel_canvas_selection_gesture(cx);
        }
        self.selection_autoscroll_last = None;
        self.selection_autoscroll_scheduled = None;
        self.scrollbar_drag = None;
        if self.session_id.as_ref() != Some(&binding.session_id) {
            self.cancel_viewport_selection_drag();
            return None;
        }
        self.selection_drag_generation = self.selection_drag_generation.wrapping_add(1);
        let generation = self.selection_drag_generation;
        let token = TerminalSelectionGestureToken::for_canvas_gesture(binding.clone(), generation);
        self.selection_drag = Some(
            ViewportSelectionDrag::for_canvas_gesture(
                binding.clone(),
                generation,
                token.gesture_id(),
                start,
                cell,
                selection_kind,
                open_link_on_click,
                clear_selection_on_click,
            )
            .with_start_viewport(&viewport),
        );
        cx.emit(TerminalToolsEvent::SetSelection {
            session_id: binding.session_id,
            selection: Some(TerminalSelection {
                start,
                end: start,
                kind: selection_kind,
            }),
            gesture_id: Some(token.gesture_id()),
            started: true,
            finalized: false,
            expected_revision: Some(expected_revision),
            viewport: Some(viewport),
        });
        Some(token)
    }

    pub(crate) fn update_canvas_selection_gesture(
        &mut self,
        token: &TerminalSelectionGestureToken,
        end: TerminalPoint,
        cell: ViewportCell,
        edge_direction: i8,
        viewport: SelectionViewport,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session_id.as_ref() != Some(&token.binding().session_id) {
            return false;
        }
        let Some(drag) = self.selection_drag.as_mut() else {
            return false;
        };
        let Some(_) = drag.frame_state(token.binding(), token.generation()) else {
            return false;
        };
        if let Some(selection) = drag.update(end, cell, edge_direction, &viewport) {
            cx.emit(TerminalToolsEvent::SetSelection {
                session_id: token.binding().session_id.clone(),
                selection: Some(selection),
                gesture_id: Some(token.gesture_id()),
                started: false,
                finalized: false,
                expected_revision: None,
                viewport: Some(viewport),
            });
        }
        true
    }

    pub(crate) fn update_canvas_selection_pointer(
        &mut self,
        token: &TerminalSelectionGestureToken,
        cell: ViewportCell,
        side: Option<TerminalSelectionSide>,
        edge_direction: i8,
    ) -> bool {
        if self.session_id.as_ref() != Some(&token.binding().session_id) {
            return false;
        }
        let Some(drag) = self.selection_drag.as_mut() else {
            return false;
        };
        if drag
            .frame_state(token.binding(), token.generation())
            .is_none()
        {
            return false;
        }
        drag.update_pointer(cell, side, edge_direction);
        true
    }

    pub(crate) fn register_canvas_selection_scroll(
        &mut self,
        binding: &UiSessionBinding,
        gesture_id: u64,
        offset: usize,
        requested_at: Instant,
    ) -> Option<u64> {
        if self.session_id.as_ref() != Some(&binding.session_id) {
            return None;
        }
        let drag = self.selection_drag.as_mut()?;
        drag.register_pending_scroll(binding, gesture_id, offset, requested_at)
    }

    pub(crate) fn acknowledge_canvas_selection_scroll(
        &mut self,
        binding: &UiSessionBinding,
        gesture_id: u64,
        request_id: u64,
        min_snapshot_revision: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.session_id.as_ref() != Some(&binding.session_id) {
            return false;
        }
        let acknowledged = self.selection_drag.as_mut().is_some_and(|drag| {
            drag.acknowledge_pending_scroll(binding, gesture_id, request_id, min_snapshot_revision)
        });
        if acknowledged {
            cx.notify();
        }
        acknowledged
    }

    pub(crate) fn clear_canvas_pending_scroll(
        &mut self,
        token: &TerminalSelectionGestureToken,
    ) -> bool {
        let Some(drag) = self.selection_drag.as_mut() else {
            return false;
        };
        if drag
            .frame_state(token.binding(), token.generation())
            .is_none()
        {
            return false;
        }
        drag.clear_pending_scroll();
        true
    }

    pub(crate) fn defer_canvas_selection_release(
        &mut self,
        token: &TerminalSelectionGestureToken,
        cell: ViewportCell,
        side: Option<TerminalSelectionSide>,
        plain_unmodified_release: bool,
        modifier_is_held: bool,
        click_count: usize,
    ) -> bool {
        let Some(drag) = self.selection_drag.as_mut() else {
            return false;
        };
        if drag
            .frame_state(token.binding(), token.generation())
            .is_none()
        {
            return false;
        }
        drag.defer_release_until_scroll_ack(
            cell,
            side,
            plain_unmodified_release,
            modifier_is_held,
            click_count,
        );
        true
    }

    pub(crate) fn canvas_selection_gesture_frame(
        &self,
        token: &TerminalSelectionGestureToken,
    ) -> Option<TerminalSelectionGestureFrame> {
        if self.session_id.as_ref() != Some(&token.binding().session_id) {
            return None;
        }
        self.selection_drag
            .as_ref()?
            .frame_state(token.binding(), token.generation())
    }

    pub(crate) fn active_canvas_selection_gesture(
        &self,
        binding: &UiSessionBinding,
    ) -> Option<TerminalSelectionGestureToken> {
        if self.session_id.as_ref() != Some(&binding.session_id) {
            return None;
        }
        self.selection_drag.as_ref()?.token_for_binding(binding)
    }

    pub(crate) fn has_active_selection_gesture(&self, binding: &UiSessionBinding) -> bool {
        self.active_canvas_selection_gesture(binding).is_some()
    }

    pub(crate) fn cancel_canvas_interaction_for_other_binding(
        &mut self,
        binding: Option<&UiSessionBinding>,
        cx: &mut Context<Self>,
    ) {
        let selection_mismatch = self
            .selection_drag
            .as_ref()
            .is_some_and(|drag| !drag.belongs_to_binding(binding));
        let scrollbar_mismatch = self
            .scrollbar_drag
            .as_ref()
            .is_some_and(|drag| Some(&drag.binding) != binding);
        if selection_mismatch || scrollbar_mismatch {
            self.cancel_canvas_selection_gesture(cx);
        }
    }

    pub(crate) fn cancel_canvas_selection_gesture(&mut self, cx: &mut Context<Self>) {
        if let Some((session_id, gesture_id)) = self
            .selection_drag
            .as_ref()
            .and_then(ViewportSelectionDrag::canvas_cancellation_identity)
        {
            cx.emit(TerminalToolsEvent::CancelSelectionGesture {
                session_id,
                gesture_id,
            });
        }
        self.cancel_viewport_selection_drag();
    }

    pub(crate) fn cancel_canvas_selection_gesture_if(
        &mut self,
        gesture_id: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let matches = self
            .selection_drag
            .as_ref()
            .and_then(ViewportSelectionDrag::canvas_cancellation_identity)
            .is_some_and(|(_, current)| current == gesture_id);
        if matches {
            self.cancel_canvas_selection_gesture(cx);
        }
        matches
    }

    pub(crate) fn begin_canvas_autoscroll_schedule(
        &mut self,
        token: &TerminalSelectionGestureToken,
    ) -> bool {
        if self
            .canvas_selection_gesture_frame(token)
            .is_none_or(|frame| frame.edge_direction == 0 && frame.pending_scroll.is_none())
        {
            return false;
        }
        let key = (token.binding().clone(), token.generation());
        if self.selection_autoscroll_scheduled.as_ref() == Some(&key) {
            return false;
        }
        self.selection_autoscroll_scheduled = Some(key);
        true
    }

    pub(crate) fn finish_canvas_autoscroll_schedule(
        &mut self,
        token: &TerminalSelectionGestureToken,
    ) {
        let key = (token.binding().clone(), token.generation());
        if self.selection_autoscroll_scheduled.as_ref() == Some(&key) {
            self.selection_autoscroll_scheduled = None;
        }
    }

    pub(crate) fn should_autoscroll_canvas_gesture(
        &mut self,
        token: &TerminalSelectionGestureToken,
        now: Instant,
    ) -> bool {
        if self
            .canvas_selection_gesture_frame(token)
            .is_none_or(|frame| frame.edge_direction == 0)
        {
            self.selection_autoscroll_last = None;
            return false;
        }
        let elapsed = self
            .selection_autoscroll_last
            .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_millis(50));
        if elapsed {
            self.selection_autoscroll_last = Some(now);
        }
        elapsed
    }

    pub(crate) fn finish_canvas_selection_gesture(
        &mut self,
        token: &TerminalSelectionGestureToken,
        end: TerminalPoint,
        viewport: SelectionViewport,
        plain_unmodified_release: bool,
        cx: &mut Context<Self>,
    ) -> Option<CompletedViewportSelectionDrag> {
        if self.session_id.as_ref() != Some(&token.binding().session_id)
            || self
                .selection_drag
                .as_ref()?
                .frame_state(token.binding(), token.generation())
                .is_none()
        {
            return None;
        }
        self.selection_drag_generation = self.selection_drag_generation.wrapping_add(1);
        self.selection_autoscroll_last = None;
        self.selection_autoscroll_scheduled = None;
        let drag = self.selection_drag.take()?;
        let completed = drag.finish_after_release_in_viewport(
            &token.binding().session_id,
            end,
            &viewport,
            plain_unmodified_release,
        )?;
        if completed.clear_selection {
            cx.emit(TerminalToolsEvent::ClearSelection {
                session_id: token.binding().session_id.clone(),
            });
        } else {
            cx.emit(TerminalToolsEvent::SetSelection {
                session_id: token.binding().session_id.clone(),
                selection: completed.selection,
                gesture_id: Some(token.gesture_id()),
                started: false,
                finalized: true,
                expected_revision: None,
                viewport: Some(viewport),
            });
        }
        Some(completed)
    }

    pub fn finish_terminal_selection_drag(
        &mut self,
        session_id: &SessionId,
        end: TerminalPoint,
        cx: &mut Context<Self>,
    ) -> Option<CompletedViewportSelectionDrag> {
        self.finish_terminal_selection_drag_after_release(session_id, end, false, cx)
    }

    pub fn finish_terminal_selection_drag_after_release(
        &mut self,
        session_id: &SessionId,
        end: TerminalPoint,
        plain_unmodified_release: bool,
        cx: &mut Context<Self>,
    ) -> Option<CompletedViewportSelectionDrag> {
        if self.session_id.as_ref() != Some(session_id) {
            self.selection_drag = None;
            return None;
        }
        let drag = self.selection_drag.take()?;
        let completed = drag.finish_after_release(session_id, end, plain_unmodified_release)?;
        if let Some(selection) = completed.selection {
            cx.emit(TerminalToolsEvent::SetSelection {
                session_id: session_id.clone(),
                selection: Some(selection),
                gesture_id: None,
                started: false,
                finalized: true,
                expected_revision: None,
                viewport: None,
            });
        } else if completed.clear_selection {
            cx.emit(TerminalToolsEvent::ClearSelection {
                session_id: session_id.clone(),
            });
        }
        Some(completed)
    }

    pub fn cancel_viewport_selection_drag(&mut self) {
        self.selection_drag = None;
        self.selection_drag_generation = self.selection_drag_generation.wrapping_add(1);
        self.selection_autoscroll_last = None;
        self.selection_autoscroll_scheduled = None;
        self.scrollbar_drag = None;
    }

    pub(crate) fn begin_terminal_scrollbar_drag(
        &mut self,
        binding: UiSessionBinding,
        pointer_y: f32,
        offset: usize,
        max_offset: usize,
        thumb_travel: f32,
    ) -> bool {
        if self.session_id.as_ref() != Some(&binding.session_id)
            || !pointer_y.is_finite()
            || !thumb_travel.is_finite()
            || thumb_travel <= 0.0
            || max_offset == 0
        {
            self.scrollbar_drag = None;
            return false;
        }
        self.selection_drag = None;
        self.selection_drag_generation = self.selection_drag_generation.wrapping_add(1);
        self.selection_autoscroll_last = None;
        self.selection_autoscroll_scheduled = None;
        self.scrollbar_drag = Some(TerminalScrollbarDrag {
            binding,
            initial_offset: offset.min(max_offset),
            max_offset,
            pointer_start_y: pointer_y,
            thumb_travel,
        });
        true
    }

    pub(crate) fn has_active_scrollbar_drag(&self, binding: &UiSessionBinding) -> bool {
        self.session_id.as_ref() == Some(&binding.session_id)
            && self
                .scrollbar_drag
                .as_ref()
                .is_some_and(|drag| &drag.binding == binding)
    }

    pub(crate) fn update_terminal_scrollbar_drag(
        &self,
        binding: &UiSessionBinding,
        pointer_y: f32,
    ) -> Option<usize> {
        let drag = self.scrollbar_drag.as_ref()?;
        if &drag.binding != binding || !pointer_y.is_finite() || drag.thumb_travel <= 0.0 {
            return None;
        }
        scrollbar_drag_offset(
            drag.initial_offset,
            pointer_y - drag.pointer_start_y,
            drag.max_offset,
            drag.thumb_travel,
        )
    }

    pub(crate) fn finish_terminal_scrollbar_drag(&mut self, binding: &UiSessionBinding) -> bool {
        if self
            .scrollbar_drag
            .as_ref()
            .is_some_and(|drag| &drag.binding == binding)
        {
            self.scrollbar_drag = None;
            true
        } else {
            false
        }
    }

    pub fn emit_open_link(
        &mut self,
        raw_uri: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), super::TerminalLinkError> {
        let link = validate_terminal_link(raw_uri)?;
        cx.emit(TerminalToolsEvent::OpenLink { link });
        Ok(())
    }

    pub(crate) fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let restore_focus = self.search.read(cx).contains_focus(window, cx);
        self.search_visible = false;
        self.clear_search_result();
        self.active_search_request_id = self.search.update(cx, |search, cx| {
            search.dismiss_local(window, cx);
            search.current_request_id()
        });
        if let Some(session_id) = self.session_id.clone() {
            cx.emit(TerminalToolsEvent::CloseSearch {
                session_id,
                via_escape: false,
                restore_focus,
            });
        }
        cx.notify();
    }

    fn toggle_broadcast(&mut self, cx: &mut Context<Self>) {
        let is_active = self.broadcast_active(cx);
        if is_active || self.broadcast.read(cx).is_pending() {
            self.broadcast_visible = true;
        } else if self.broadcast_visible {
            self.broadcast_visible = false;
            self.broadcast
                .update(cx, |picker, cx| picker.cancel_selection(cx));
        } else {
            self.broadcast_visible = true;
        }
        cx.notify();
    }

    fn broadcast_active(&self, cx: &Context<Self>) -> bool {
        self.broadcast.read(cx).is_active()
    }
}

impl Render for TerminalToolsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThemeTokens::current(window, cx);
        let selection = self.selection.clone();
        let broadcast = self.broadcast.clone();
        let logs = self.logs.clone();
        let keyword_error = self.keyword_error.clone();
        let show_search = self.search_visible;
        let show_broadcast = self.broadcast_visible;
        let show_logs = self.log_available && self.session_id.is_some();
        let search_label = if show_search {
            crate::locale::text("Hide search")
        } else {
            crate::locale::text("Search terminal")
        };
        let broadcast_label = if self.broadcast_active(cx) {
            crate::locale::text("Broadcast is active")
        } else if show_broadcast {
            crate::locale::text("Cancel broadcast selection")
        } else {
            crate::locale::text("Choose broadcast targets")
        };

        let panel = div()
            .id("terminal-tools-view")
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .bg(theme.materials.panel)
            .text_color(theme.foreground)
            .child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .bg(theme.materials.chrome)
                    .child(
                        Button::new("terminal-tools-search-toggle")
                            .compact()
                            .label(search_label)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                if let Some(session_id) = view.session_id.clone() {
                                    cx.emit(TerminalToolsEvent::ToggleSearch { session_id });
                                }
                            })),
                    )
                    .child(
                        Button::new("terminal-tools-broadcast-toggle")
                            .compact()
                            .label(broadcast_label)
                            .on_click(cx.listener(|view, _: &ClickEvent, _, cx| {
                                view.toggle_broadcast(cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(selection),
            );

        let mut content = div()
            .id("terminal-tools-content")
            .w_full()
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1();
        if let Some(error) = keyword_error {
            content = content.child(
                div()
                    .id("terminal-tools-keyword-error")
                    .w_full()
                    .p_2()
                    .rounded_md()
                    .text_color(theme.error)
                    .child(crate::locale::text(error)),
            );
        }
        if show_broadcast {
            content = content.child(broadcast);
        }
        if show_logs {
            content = content.child(logs);
        }
        panel.child(content)
    }
}

fn effective_dark_theme(mode: ThemeMode, appearance: WindowAppearance) -> bool {
    match mode {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ),
    }
}
