//! Find and replace; heavy work never blocks the interface.

use std::{ops::Range, sync::Arc, time::Duration};

use gpui_kit::{
    AppContext as _, Context, Entity, HighlightStyle, Window,
    component::input::{EditorState, TextDecoration},
};
use dustterm_application::AppError;
use dustterm_domain::files::FileEndpoint;
use tokio_util::sync::CancellationToken;

use super::search_model::{
    EditorSearchIndex, EditorSearchMatcher, EditorSearchOption, SearchWorkError,
};
use super::workspace::{EditorStatus, FileEditorWorkspace};
use crate::theme::ThemeTokens;

const SEARCH_DEBOUNCE: Duration = Duration::from_millis(70);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SearchDecorationStyles {
    normal: HighlightStyle,
    active: HighlightStyle,
}

impl SearchDecorationStyles {
    pub(super) fn from_theme(theme: ThemeTokens) -> Self {
        let normal_background = theme.warning;
        let active_background = theme.accent;
        Self {
            normal: HighlightStyle {
                color: Some(theme.foreground_on(normal_background)),
                background_color: Some(normal_background),
                ..Default::default()
            },
            active: HighlightStyle {
                color: Some(theme.foreground_on(active_background)),
                background_color: Some(active_background),
                ..Default::default()
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum SearchActivity {
    #[default]
    Idle,
    Scanning,
    Locating,
    Replacing,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SearchTicket {
    endpoint: FileEndpoint,
    load_generation: u64,
    document_generation: u64,
    search_generation: u64,
}

#[derive(Clone)]
pub(super) struct EditorSearchResults {
    ticket: SearchTicket,
    text: Arc<str>,
    matcher: EditorSearchMatcher,
    index: Arc<EditorSearchIndex>,
}

impl EditorSearchResults {
    pub(super) fn total_matches(&self) -> usize {
        self.index.total_matches()
    }
}

struct SearchScanOutput {
    text: Arc<str>,
    matcher: EditorSearchMatcher,
    index: EditorSearchIndex,
    selected_index: Option<usize>,
    selected_range: Option<Range<usize>>,
}

struct ReplaceCurrentCompletion {
    ticket: SearchTicket,
    operation_generation: u64,
    selected_index: usize,
    editor: Entity<EditorState>,
    result: Result<Result<Option<String>, SearchWorkError>, AppError>,
}

struct ReplaceAllCompletion {
    ticket: SearchTicket,
    operation_generation: u64,
    editor: Entity<EditorState>,
    endpoint: FileEndpoint,
    result: Result<Result<(String, usize), SearchWorkError>, AppError>,
}

impl FileEditorWorkspace {
    pub(super) fn update_search_decoration_theme(
        &mut self,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) {
        let styles = SearchDecorationStyles::from_theme(theme);
        if self.search_decoration_styles == styles {
            return;
        }
        self.search_decoration_styles = styles;
        self.apply_search_decorations(cx);
    }

    pub(super) fn sync_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.search_query = query;
        self.start_search(true, cx);
        cx.notify();
    }

    pub(super) fn current_search_query(&self, cx: &mut Context<Self>) -> String {
        self.find_input
            .update(cx, |state, _| state.value().to_string())
    }

    pub(super) fn toggle_search_option(
        &mut self,
        option: EditorSearchOption,
        cx: &mut Context<Self>,
    ) {
        match option {
            EditorSearchOption::MatchCase => {
                self.search_options.match_case = !self.search_options.match_case
            }
            EditorSearchOption::WholeWord => {
                self.search_options.whole_word = !self.search_options.whole_word
            }
            EditorSearchOption::Regex => self.search_options.regex = !self.search_options.regex,
        }
        let query = self
            .find_input
            .update(cx, |state, _| state.value().to_string());
        self.sync_search_query(query, cx);
    }

    pub(super) fn refresh_search_document(
        &mut self,
        endpoint: &FileEndpoint,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter_mut().find(|tab| &tab.endpoint == endpoint) else {
            return;
        };
        tab.document_generation = tab.document_generation.wrapping_add(1).max(1);
        if self.active_endpoint.as_ref() == Some(endpoint) && self.search_visible() {
            self.start_search(false, cx);
        }
        cx.notify();
    }

    pub(super) fn clear_search_projection(&mut self, cx: &mut Context<Self>) {
        self.search_generation = next_generation(self.search_generation);
        self.cancel_search_operation();
        self.search_results = None;
        self.search_current_range = None;
        self.search_match_index = None;
        self.search_error = None;
        self.clear_search_decorations(cx);
    }

    pub(super) fn move_search(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.search_activity != SearchActivity::Idle {
            return;
        }
        let Some(results) = self.search_results.clone() else {
            return;
        };
        let count = results.index.total_matches();
        if count == 0 {
            return;
        }
        let target_index = match self.search_match_index {
            None if forward => 0,
            None => count - 1,
            Some(index) if forward => (index + 1) % count,
            Some(0) => count - 1,
            Some(index) => index - 1,
        };
        self.search_match_index = Some(target_index);
        if let Some(range) = results.index.highlights().get(target_index).cloned() {
            self.apply_search_range(&results.ticket, target_index, range, cx);
            return;
        }

        let (operation_generation, cancellation) =
            self.begin_search_operation(SearchActivity::Locating);
        self.search_current_range = None;
        self.apply_search_decorations(cx);
        let matcher = results.matcher.clone();
        let text = results.text.clone();
        let index = results.index.clone();
        let ticket = results.ticket.clone();
        let executor = self.executor.clone();
        let background = cx.background_executor().clone();
        let window_handle = self.window_handle;
        let task = cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation.clone(), move |work_cancellation| async move {
                    let result = background
                        .spawn(async move {
                            matcher.resolve_range_at(
                                &text,
                                &index,
                                target_index,
                                &work_cancellation,
                            )
                        })
                        .await;
                    Ok::<_, AppError>(result)
                })
                .await;
            let _ = cx.update_window(window_handle, |_, _, app| {
                let _ = this.update(app, |workspace, cx| {
                    workspace.finish_search_navigation(
                        ticket,
                        operation_generation,
                        target_index,
                        result,
                        cx,
                    );
                });
            });
        });
        self.search_operation_task = Some(task);
        cx.notify();
    }

    pub(super) fn replace_current(
        &mut self,
        replacement: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_replace_match() {
            return;
        }
        let Some(results) = self.search_results.clone() else {
            return;
        };
        let Some(range) = self.search_current_range.clone() else {
            return;
        };
        let Some(editor) = self.active_tab().and_then(|tab| tab.editor.clone()) else {
            return;
        };
        let selected_index = self.search_match_index.unwrap_or(0);
        let (operation_generation, cancellation) =
            self.begin_search_operation(SearchActivity::Replacing);
        let matcher = results.matcher.clone();
        let text = results.text.clone();
        let ticket = results.ticket.clone();
        let executor = self.executor.clone();
        let background = cx.background_executor().clone();
        let window_handle = self.window_handle;
        let replacement_for_worker = replacement;
        let task = cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation.clone(), move |work_cancellation| async move {
                    let result = background
                        .spawn(async move {
                            matcher.replace_current(
                                &text,
                                &range,
                                &replacement_for_worker,
                                &work_cancellation,
                            )
                        })
                        .await;
                    Ok::<_, AppError>(result)
                })
                .await;
            let _ = cx.update_window(window_handle, |_, window, app| {
                let _ = this.update(app, |workspace, cx| {
                    workspace.finish_replace_current(
                        ReplaceCurrentCompletion {
                            ticket,
                            operation_generation,
                            selected_index,
                            editor,
                            result,
                        },
                        window,
                        cx,
                    );
                });
            });
        });
        self.search_operation_task = Some(task);
        cx.notify();
    }

    pub(super) fn replace_all(
        &mut self,
        replacement: String,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_replace_match() {
            return;
        }
        let Some(results) = self.search_results.clone() else {
            return;
        };
        let Some(editor) = self.active_tab().and_then(|tab| tab.editor.clone()) else {
            return;
        };
        let (operation_generation, cancellation) =
            self.begin_search_operation(SearchActivity::Replacing);
        let matcher = results.matcher.clone();
        let text = results.text.clone();
        let ticket = results.ticket.clone();
        let endpoint = ticket.endpoint.clone();
        let executor = self.executor.clone();
        let background = cx.background_executor().clone();
        let window_handle = self.window_handle;
        let task = cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation.clone(), move |work_cancellation| async move {
                    let result = background
                        .spawn(async move {
                            matcher.replace_all(&text, &replacement, &work_cancellation)
                        })
                        .await;
                    Ok::<_, AppError>(result)
                })
                .await;
            let _ = cx.update_window(window_handle, |_, window, app| {
                let _ = this.update(app, |workspace, cx| {
                    workspace.finish_replace_all(
                        ReplaceAllCompletion {
                            ticket,
                            operation_generation,
                            editor,
                            endpoint,
                            result,
                        },
                        window,
                        cx,
                    );
                });
            });
        });
        self.search_operation_task = Some(task);
        cx.notify();
    }

    fn start_search(&mut self, select_first: bool, cx: &mut Context<Self>) {
        let previous_index = self.search_match_index.unwrap_or(0);
        self.search_generation = next_generation(self.search_generation);
        self.cancel_search_operation();
        self.search_results = None;
        self.search_current_range = None;
        self.search_match_index = None;
        self.search_error = None;
        self.clear_search_decorations(cx);

        if !self.search_visible() || self.search_query.is_empty() {
            return;
        }
        let query = self.search_query.clone();
        let options = self.search_options;
        let Some(tab) = self.active_tab() else {
            return;
        };
        let Some(editor) = tab.editor.clone() else {
            return;
        };
        let ticket = SearchTicket {
            endpoint: tab.endpoint.clone(),
            load_generation: tab.load_generation,
            document_generation: tab.document_generation,
            search_generation: self.search_generation,
        };
        let rope = editor.update(cx, |state, _| state.text().clone());
        let desired_index = if select_first { 0 } else { previous_index };
        let (operation_generation, cancellation) =
            self.begin_search_operation(SearchActivity::Scanning);
        let executor = self.executor.clone();
        let background = cx.background_executor().clone();
        let window_handle = self.window_handle;
        let task = cx.spawn(async move |this, cx| {
            background.timer(SEARCH_DEBOUNCE).await;
            let result = executor
                .run_cancellable(cancellation.clone(), move |work_cancellation| async move {
                    let result = background
                        .spawn(async move {
                            if work_cancellation.is_cancelled() {
                                return Err(SearchWorkError::Cancelled);
                            }
                            let matcher = EditorSearchMatcher::compile(&query, options)?
                                .ok_or(SearchWorkError::InvalidCapture)?;
                            if work_cancellation.is_cancelled() {
                                return Err(SearchWorkError::Cancelled);
                            }
                            let text: Arc<str> = Arc::from(rope.to_string());
                            let index = matcher.scan(&text, &work_cancellation)?;
                            let selected_index = (index.total_matches() > 0).then(|| {
                                desired_index.min(index.total_matches().saturating_sub(1))
                            });
                            let selected_range = match selected_index {
                                Some(match_index) => Some(
                                    matcher
                                        .resolve_range_at(
                                            &text,
                                            &index,
                                            match_index,
                                            &work_cancellation,
                                        )?
                                        .ok_or(SearchWorkError::InvalidCapture)?,
                                ),
                                None => None,
                            };
                            Ok::<_, SearchWorkError>(SearchScanOutput {
                                text,
                                matcher,
                                index,
                                selected_index,
                                selected_range,
                            })
                        })
                        .await;
                    Ok::<_, AppError>(result)
                })
                .await;
            let _ = cx.update_window(window_handle, |_, _, app| {
                let _ = this.update(app, |workspace, cx| {
                    workspace.finish_search_scan(
                        ticket,
                        editor,
                        operation_generation,
                        select_first,
                        result,
                        cx,
                    );
                });
            });
        });
        self.search_operation_task = Some(task);
    }

    fn finish_search_scan(
        &mut self,
        ticket: SearchTicket,
        editor: Entity<EditorState>,
        operation_generation: u64,
        select_first: bool,
        result: Result<Result<SearchScanOutput, SearchWorkError>, AppError>,
        cx: &mut Context<Self>,
    ) {
        if !self.search_ticket_is_current(&ticket)
            || self.search_operation_generation != operation_generation
        {
            return;
        }
        self.finish_search_operation();
        match result {
            Ok(Ok(output)) => {
                self.search_match_index = output.selected_index;
                self.search_current_range = output.selected_range.clone();
                self.search_results = Some(Arc::new(EditorSearchResults {
                    ticket,
                    text: output.text,
                    matcher: output.matcher,
                    index: Arc::new(output.index),
                }));
                self.apply_search_decorations(cx);
                if select_first && let Some(range) = output.selected_range {
                    editor.update(cx, |state, cx| state.set_selected_range(range, cx));
                }
            }
            Ok(Err(SearchWorkError::Cancelled)) | Err(AppError::Cancelled { .. }) => {}
            Ok(Err(SearchWorkError::InvalidCapture)) => {
                self.search_error = Some(
                    crate::locale::text(
                        "A search result could not be located. Change the query and try again.",
                    )
                    .to_string(),
                );
            }
            Ok(Err(SearchWorkError::InvalidPattern(error))) => {
                self.search_error = Some(error);
            }
            Ok(Err(
                error @ (SearchWorkError::ReplacementLimitExceeded
                | SearchWorkError::OutputAllocationFailed),
            )) => {
                self.search_error = Some(search_work_error_message(&error));
            }
            Err(error) => self.search_error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn finish_search_navigation(
        &mut self,
        ticket: SearchTicket,
        operation_generation: u64,
        target_index: usize,
        result: Result<Result<Option<Range<usize>>, SearchWorkError>, AppError>,
        cx: &mut Context<Self>,
    ) {
        if !self.search_ticket_is_current(&ticket)
            || self.search_operation_generation != operation_generation
        {
            return;
        }
        self.finish_search_operation();
        match result {
            Ok(Ok(Some(range))) => self.apply_search_range(&ticket, target_index, range, cx),
            Ok(Ok(None)) | Ok(Err(SearchWorkError::InvalidCapture)) => {
                self.search_error = Some(
                    crate::locale::text("The search index is no longer valid. Re-enter the query.")
                        .to_string(),
                );
                self.search_results = None;
                self.search_current_range = None;
                self.search_match_index = None;
                self.clear_search_decorations(cx);
            }
            Ok(Err(SearchWorkError::InvalidPattern(error))) => {
                self.search_error = Some(error);
            }
            Ok(Err(
                error @ (SearchWorkError::ReplacementLimitExceeded
                | SearchWorkError::OutputAllocationFailed),
            )) => {
                self.search_error = Some(search_work_error_message(&error));
            }
            Ok(Err(SearchWorkError::Cancelled)) | Err(AppError::Cancelled { .. }) => {}
            Err(error) => self.search_error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn finish_replace_current(
        &mut self,
        completion: ReplaceCurrentCompletion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ReplaceCurrentCompletion {
            ticket,
            operation_generation,
            selected_index,
            editor,
            result,
        } = completion;
        if !self.search_ticket_is_current(&ticket)
            || self.search_operation_generation != operation_generation
        {
            return;
        }
        self.finish_search_operation();
        match result {
            Ok(Ok(Some(expanded))) => {
                if self.can_replace_active()
                    && self.search_match_index == Some(selected_index)
                    && let Some(range) = self.search_current_range.clone()
                {
                    editor.update(cx, |state, cx| {
                        state.set_selected_range(range, cx);
                        state.replace(expanded, window, cx);
                    });
                    self.refresh_dirty(&ticket.endpoint, cx);
                    self.status = Some(EditorStatus::Message(
                        crate::locale::text("Replaced 1 occurrence").to_string(),
                    ));
                } else {
                    self.start_search(false, cx);
                }
            }
            Ok(Ok(None)) => self.start_search(false, cx),
            Ok(Err(SearchWorkError::Cancelled)) | Err(AppError::Cancelled { .. }) => {}
            Ok(Err(SearchWorkError::InvalidCapture)) => {
                self.search_error = Some(
                    crate::locale::text(
                        "The selected match changed. Search again before replacing.",
                    )
                    .to_string(),
                );
            }
            Ok(Err(SearchWorkError::InvalidPattern(error))) => {
                self.search_error = Some(error);
            }
            Ok(Err(
                error @ (SearchWorkError::ReplacementLimitExceeded
                | SearchWorkError::OutputAllocationFailed),
            )) => {
                self.search_error = Some(search_work_error_message(&error));
            }
            Err(error) => self.status = Some(EditorStatus::Message(error.to_string())),
        }
        cx.notify();
    }

    fn finish_replace_all(
        &mut self,
        completion: ReplaceAllCompletion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ReplaceAllCompletion {
            ticket,
            operation_generation,
            editor,
            endpoint,
            result,
        } = completion;
        if !self.search_ticket_is_current(&ticket)
            || self.search_operation_generation != operation_generation
        {
            return;
        }
        self.finish_search_operation();
        match result {
            Ok(Ok((updated, count))) if self.can_replace_active() => {
                if count > 0 {
                    editor.update(cx, |state, cx| state.replace_all(updated, window, cx));
                    self.refresh_dirty(&endpoint, cx);
                }
                self.status = Some(EditorStatus::Message(
                    crate::locale::text(format!("Replaced {count} occurrence(s)")).to_string(),
                ));
            }
            Ok(Ok(_)) => self.start_search(false, cx),
            Ok(Err(SearchWorkError::Cancelled)) | Err(AppError::Cancelled { .. }) => {}
            Ok(Err(SearchWorkError::InvalidCapture)) => {
                self.search_error = Some(
                    crate::locale::text(
                        "The replacement plan was invalid. The document was not changed.",
                    )
                    .to_string(),
                );
            }
            Ok(Err(SearchWorkError::InvalidPattern(error))) => {
                self.search_error = Some(error);
            }
            Ok(Err(
                error @ (SearchWorkError::ReplacementLimitExceeded
                | SearchWorkError::OutputAllocationFailed),
            )) => {
                self.search_error = Some(search_work_error_message(&error));
            }
            Err(error) => self.status = Some(EditorStatus::Message(error.to_string())),
        }
        cx.notify();
    }

    fn apply_search_decorations(&self, cx: &mut Context<Self>) {
        let Some(results) = &self.search_results else {
            self.clear_search_decorations(cx);
            return;
        };
        let mut ranges = results.index.highlights().to_vec();
        if let Some(current) = &self.search_current_range
            && !ranges.contains(current)
        {
            if ranges.len() == 256 {
                ranges.pop();
            }
            ranges.push(current.clone());
        }
        ranges.sort_unstable_by_key(|range| (range.start, range.end));
        ranges.dedup();
        for tab in &self.tabs {
            if let Some(decorations) = &tab.search_decorations {
                if tab.endpoint == results.ticket.endpoint {
                    decorations.set(
                        search_decorations(
                            &ranges,
                            self.search_current_range.as_ref(),
                            self.search_decoration_styles,
                        ),
                        cx,
                    );
                } else {
                    decorations.set(Vec::new(), cx);
                }
            }
        }
    }

    fn apply_search_range(
        &mut self,
        ticket: &SearchTicket,
        target_index: usize,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) {
        if !self.search_ticket_is_current(ticket) {
            return;
        }
        self.cancel_search_operation();
        self.search_match_index = Some(target_index);
        self.search_current_range = Some(range.clone());
        self.search_activity = SearchActivity::Idle;
        self.search_operation_cancellation = None;
        self.search_operation_task = None;
        self.apply_search_decorations(cx);
        if let Some(editor) = self.active_tab().and_then(|tab| tab.editor.clone()) {
            editor.update(cx, |state, cx| state.set_selected_range(range, cx));
        }
        cx.notify();
    }

    fn search_ticket_is_current(&self, ticket: &SearchTicket) -> bool {
        self.search_visible()
            && self.search_generation == ticket.search_generation
            && self.active_endpoint.as_ref() == Some(&ticket.endpoint)
            && self.tabs.iter().any(|tab| {
                tab.endpoint == ticket.endpoint
                    && tab.load_generation == ticket.load_generation
                    && tab.document_generation == ticket.document_generation
                    && tab.editor.is_some()
            })
    }

    fn begin_search_operation(&mut self, activity: SearchActivity) -> (u64, CancellationToken) {
        self.cancel_search_operation();
        let generation = self.search_operation_generation;
        let cancellation = CancellationToken::new();
        self.search_operation_cancellation = Some(cancellation.clone());
        self.search_activity = activity;
        (generation, cancellation)
    }

    fn cancel_search_operation(&mut self) {
        if let Some(cancellation) = self.search_operation_cancellation.take() {
            cancellation.cancel();
        }
        self.search_operation_task = None;
        self.search_operation_generation = next_generation(self.search_operation_generation);
        self.search_activity = SearchActivity::Idle;
    }

    fn finish_search_operation(&mut self) {
        self.search_operation_cancellation = None;
        self.search_operation_task = None;
        self.search_activity = SearchActivity::Idle;
    }

    fn clear_search_decorations(&self, cx: &mut Context<Self>) {
        for tab in &self.tabs {
            if let Some(decorations) = &tab.search_decorations {
                decorations.set(Vec::new(), cx);
            }
        }
    }

    fn refresh_dirty(&mut self, endpoint: &FileEndpoint, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|tab| &tab.endpoint == endpoint) else {
            return;
        };
        let content = self.tabs[index]
            .editor
            .as_ref()
            .map(|editor| editor.update(cx, |state, _| state.text().to_string()))
            .unwrap_or_default();
        self.update_dirty(endpoint, content, cx);
    }
}

fn search_work_error_message(error: &SearchWorkError) -> String {
    let en = match error {
        SearchWorkError::ReplacementLimitExceeded => {
            "The replacement would exceed the editor's 10 MiB limit. The document was not changed."
        }
        SearchWorkError::OutputAllocationFailed => {
            "Memory for the replacement result could not be allocated. The document was not changed."
        }
        _ => "Replacement failed. The document was not changed.",
    };
    crate::locale::text(en).to_string()
}

fn next_generation(generation: u64) -> u64 {
    generation.wrapping_add(1).max(1)
}

fn search_decorations(
    matches: &[Range<usize>],
    active_match: Option<&Range<usize>>,
    styles: SearchDecorationStyles,
) -> Vec<TextDecoration> {
    matches
        .iter()
        .map(|range| {
            let style = if active_match.is_some_and(|active| active == range) {
                styles.active
            } else {
                styles.normal
            };
            TextDecoration::new(range.clone(), style)
        })
        .collect()
}

#[cfg(test)]
#[path = "../../../tests/unit/editor_search_decorations.rs"]
mod decoration_tests;
