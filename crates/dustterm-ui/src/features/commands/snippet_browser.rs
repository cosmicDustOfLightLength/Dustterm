//! Snippet search and its popup; reads and writes go through CommandsService.

use std::collections::HashSet;

use gpui_kit::{ClipboardItem, Context, IntoElement, Window};
use dustterm_application::{
    AppError, AppResult, PublicErrorCode,
    commands::{
        SnippetCatalogCursor, SnippetCatalogPageOutcome, SnippetCatalogPageRequest,
        SnippetCatalogRevision, SnippetCatalogSection, SnippetExecutionCatalogSnapshot,
        VersionedCommandDefinition,
    },
};
use dustterm_domain::commands::{
    SnippetCatalogItem, SnippetCatalogOrigin, SnippetDefaultAction, SnippetDefinition,
    SnippetPreference, SnippetPreferenceKey, SnippetRisk, SnippetScope, SnippetVariableKind,
};
use dustterm_domain::preferences::ConfigRevision;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroize;

use super::{
    CommandsSection, CommandsView, PanelReload, SnippetEditorVisibilityChanged,
    command_error_context, command_message, snippet_definition_from_catalog,
};

const SNIPPET_PAGE_SIZE: usize = 100;

fn finish_snippet_favorite_request(
    pending: &mut HashSet<SnippetPreferenceKey>,
    items: &mut [SnippetCatalogItem],
    key: &SnippetPreferenceKey,
    expected: bool,
    result: AppResult<SnippetPreference>,
) -> Option<AppResult<()>> {
    if !pending.remove(key) {
        return None;
    }
    Some(result.and_then(|preference| {
        if preference.key != *key || preference.favorite != expected {
            return Err(AppError::conflict(command_error_context(
                "The favorite receipt does not match the request; refresh and check",
            )));
        }
        if let Some(item) = items
            .iter_mut()
            .find(|item| item.origin == key.origin && item.id == key.snippet_id)
        {
            item.favorite = preference.favorite;
        }
        Ok(())
    }))
}

fn clear_snippet_favorite_error(
    errors: &mut Vec<(SnippetPreferenceKey, String)>,
    status: &mut Option<String>,
    key: &SnippetPreferenceKey,
) {
    let previous = errors
        .iter()
        .map(|(_, message)| message.as_str())
        .collect::<Vec<_>>()
        .join("; ");
    errors.retain(|(failed_key, _)| failed_key != key);
    if !previous.is_empty() && status.as_deref() == Some(previous.as_str()) {
        *status = (!errors.is_empty()).then(|| {
            errors
                .iter()
                .map(|(_, message)| message.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        });
    }
}

fn record_snippet_favorite_error(
    errors: &mut Vec<(SnippetPreferenceKey, String)>,
    status: &mut Option<String>,
    key: SnippetPreferenceKey,
    message: String,
) {
    if let Some((_, existing)) = errors.iter_mut().find(|(failed_key, _)| failed_key == &key) {
        *existing = message;
    } else {
        errors.push((key, message));
    }
    *status = Some(
        errors
            .iter()
            .map(|(_, message)| message.as_str())
            .collect::<Vec<_>>()
            .join("; "),
    );
}

pub(super) fn snippet_preview_copy_is_allowed(sensitive: bool) -> bool {
    !sensitive
}

pub(super) fn is_snippet_search_shortcut(
    key: &str,
    control: bool,
    platform: bool,
    alt: bool,
    shift: bool,
) -> bool {
    if alt || shift {
        return false;
    }
    let command_modifier = control || platform;
    (key == "/" && !command_modifier) || (key.eq_ignore_ascii_case("f") && command_modifier)
}

fn snippet_copy_snapshot_matches(
    snapshot: &SnippetExecutionCatalogSnapshot,
    key: &SnippetPreferenceKey,
    definition: &SnippetDefinition,
    expected_revision: Option<&ConfigRevision>,
) -> bool {
    if &snapshot.key != key || &snapshot.definition != definition {
        return false;
    }
    match (&snapshot.revision, expected_revision, key.origin) {
        (SnippetCatalogRevision::User(actual), Some(expected), SnippetCatalogOrigin::User) => {
            actual == expected
        }
        (SnippetCatalogRevision::Builtin { .. }, None, SnippetCatalogOrigin::Builtin) => true,
        _ => false,
    }
}

#[derive(Clone)]
pub(super) struct PendingBuiltinSnippetCopy {
    source_key: SnippetPreferenceKey,
    expected_definition: SnippetDefinition,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) enum SnippetInlinePreview {
    #[default]
    Collapsed,
    Loading(SnippetPreferenceKey),
    Ready(SnippetPreferenceKey),
    Failed {
        key: SnippetPreferenceKey,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SnippetPreviewToggleAction {
    Collapse,
    RevealSelected,
    LoadExact,
}

impl SnippetInlinePreview {
    pub(super) fn matches_key(&self, key: &SnippetPreferenceKey) -> bool {
        match self {
            Self::Collapsed => false,
            Self::Loading(current) | Self::Ready(current) => current == key,
            Self::Failed { key: current, .. } => current == key,
        }
    }

    fn toggle_action(
        &self,
        key: &SnippetPreferenceKey,
        selected_key_matches: bool,
    ) -> SnippetPreviewToggleAction {
        if self.matches_key(key) {
            SnippetPreviewToggleAction::Collapse
        } else if selected_key_matches {
            SnippetPreviewToggleAction::RevealSelected
        } else {
            SnippetPreviewToggleAction::LoadExact
        }
    }

    pub(super) fn is_loading_key(&self, key: &SnippetPreferenceKey) -> bool {
        matches!(self, Self::Loading(current) if current == key)
    }

    fn finish_loading(&mut self, key: &SnippetPreferenceKey, result: Result<(), String>) -> bool {
        if !matches!(self, Self::Loading(current) if current == key) {
            return false;
        }
        *self = match result {
            Ok(()) => Self::Ready(key.clone()),
            Err(message) => Self::Failed {
                key: key.clone(),
                message,
            },
        };
        true
    }

    pub(super) fn reconcile_loaded_key(&mut self, loaded_key: &SnippetPreferenceKey) {
        match self {
            Self::Collapsed => {}
            Self::Loading(key) if key == loaded_key => {
                *self = Self::Ready(loaded_key.clone());
            }
            Self::Ready(key) | Self::Failed { key, .. } if key != loaded_key => {
                *self = Self::Collapsed;
            }
            Self::Loading(_) | Self::Ready(_) | Self::Failed { .. } => {}
        }
    }
}

#[derive(Clone)]
struct SnippetPageRequestTicket {
    page_generation: u64,
    query_generation: u64,
    cancellation: CancellationToken,
}

fn begin_snippet_page_request(
    page_generation: &mut u64,
    query_generation: u64,
    loading: &mut bool,
    active_cancellation: &mut Option<CancellationToken>,
    append: bool,
) -> Option<SnippetPageRequestTicket> {
    if append && *loading {
        return None;
    }
    if let Some(previous) = active_cancellation.take() {
        previous.cancel();
    }
    *loading = false;
    *page_generation = page_generation.wrapping_add(1).max(1);
    let cancellation = CancellationToken::new();
    *active_cancellation = Some(cancellation.clone());
    *loading = true;
    Some(SnippetPageRequestTicket {
        page_generation: *page_generation,
        query_generation,
        cancellation,
    })
}

fn is_current_snippet_page_request(
    ticket: &SnippetPageRequestTicket,
    page_generation: u64,
    query_generation: u64,
) -> bool {
    ticket.page_generation == page_generation
        && ticket.query_generation == query_generation
        && !ticket.cancellation.is_cancelled()
}

fn finish_snippet_page_request(
    ticket: &SnippetPageRequestTicket,
    page_generation: u64,
    query_generation: u64,
    loading: &mut bool,
    active_cancellation: &mut Option<CancellationToken>,
) -> bool {
    if !is_current_snippet_page_request(ticket, page_generation, query_generation) {
        return false;
    }
    *loading = false;
    *active_cancellation = None;
    true
}

pub(super) fn snippet_page_matches_filter(
    loaded_section: Option<SnippetCatalogSection>,
    loaded_query: Option<&str>,
    section: SnippetCatalogSection,
    query: &str,
) -> bool {
    loaded_section == Some(section) && loaded_query == Some(query)
}

pub(super) fn snippet_page_is_stale(
    loaded_section: Option<SnippetCatalogSection>,
    loaded_query: Option<&str>,
    section: SnippetCatalogSection,
    query: &str,
    has_error: bool,
    retrying_continuation: bool,
) -> bool {
    !snippet_page_matches_filter(loaded_section, loaded_query, section, query)
        || (has_error && !retrying_continuation)
}

pub(super) fn should_show_snippet_empty_state(
    item_count: usize,
    loading: bool,
    has_error: bool,
    loaded_filter_matches: bool,
) -> bool {
    item_count == 0 && !loading && !has_error && loaded_filter_matches
}

struct SnippetPageSuccessState<'a, T> {
    items: &'a mut Vec<T>,
    total_count: &'a mut usize,
    next_cursor: &'a mut Option<SnippetCatalogCursor>,
    loaded_section: &'a mut Option<SnippetCatalogSection>,
    loaded_query: &'a mut Option<String>,
    page_error: &'a mut Option<String>,
    retry_cursor: &'a mut Option<SnippetCatalogCursor>,
}

struct SnippetPageSuccess<T> {
    items: Vec<T>,
    total: usize,
    next_cursor: Option<SnippetCatalogCursor>,
    section: SnippetCatalogSection,
    query: String,
    append: bool,
}

fn apply_snippet_page_success<T>(
    state: SnippetPageSuccessState<'_, T>,
    page: SnippetPageSuccess<T>,
) {
    if page.append {
        state.items.extend(page.items);
    } else {
        *state.items = page.items;
    }
    *state.total_count = page.total;
    *state.next_cursor = page.next_cursor;
    *state.loaded_section = Some(page.section);
    *state.loaded_query = Some(page.query);
    *state.page_error = None;
    *state.retry_cursor = None;
}

fn record_snippet_page_failure(
    page_error: &mut Option<String>,
    retry_cursor: &mut Option<SnippetCatalogCursor>,
    message: String,
    failed_cursor: Option<SnippetCatalogCursor>,
) {
    *page_error = Some(message);
    *retry_cursor = failed_cursor;
}

impl CommandsView {
    pub(super) fn refresh_snippet_page(&mut self, cx: &mut Context<Self>) {
        self.snippet_inline_preview = SnippetInlinePreview::Collapsed;
        self.snippet_focused_index = None;
        self.snippet_query_generation = self.snippet_query_generation.wrapping_add(1).max(1);
        self.snippet_next_cursor = None;
        self.snippet_page_retry_cursor = None;
        self.snippet_page_error = None;
        self.load_snippet_page(None, cx);
    }

    pub(super) fn schedule_snippet_query(&mut self, query: String, cx: &mut Context<Self>) {
        let current_query = self
            .snippet_query
            .update(cx, |input, _| input.value().to_string());
        if current_query != query {
            return;
        }
        self.snippet_inline_preview = SnippetInlinePreview::Collapsed;
        self.snippet_focused_index = None;
        self.snippet_query_generation = self.snippet_query_generation.wrapping_add(1).max(1);
        self.snippet_next_cursor = None;
        self.snippet_page_retry_cursor = None;
        self.snippet_page_error = None;
        self.load_snippet_page(None, cx);
    }

    pub fn set_snippet_query(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_query.read(cx).value().as_ref() == query {
            return;
        }
        self.snippet_query
            .update(cx, |input, cx| input.set_value(query.clone(), window, cx));
        self.schedule_snippet_query(query, cx);
    }

    pub fn select_snippet_catalog_section(
        &mut self,
        section: SnippetCatalogSection,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_catalog_section == section {
            return;
        }
        self.cancel_pending_snippet_command_request(cx);
        self.snippet_inline_preview = SnippetInlinePreview::Collapsed;
        self.snippet_focused_index = None;
        self.snippet_query_generation = self.snippet_query_generation.wrapping_add(1).max(1);
        self.snippet_catalog_section = section;
        self.snippet_next_cursor = None;
        self.snippet_page_retry_cursor = None;
        self.snippet_page_error = None;
        self.load_snippet_page(None, cx);
    }

    pub(super) fn load_snippet_page(
        &mut self,
        cursor: Option<SnippetCatalogCursor>,
        cx: &mut Context<Self>,
    ) {
        let append = cursor.is_some();
        let Some(ticket) = begin_snippet_page_request(
            &mut self.snippet_page_generation,
            self.snippet_query_generation,
            &mut self.snippet_page_loading,
            &mut self.snippet_page_cancellation,
            append,
        ) else {
            return;
        };
        let request_cancel = ticket.cancellation.clone();
        let query = self
            .snippet_query
            .update(cx, |input, _| input.value().to_string());
        let request_section = self.snippet_catalog_section;
        let request_query = query.clone();
        let request = SnippetCatalogPageRequest {
            section: request_section,
            query: (!query.trim().is_empty()).then_some(query),
            scope: None,
            page_size: SNIPPET_PAGE_SIZE,
            cursor: cursor.clone(),
        };
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        let completion_ticket = ticket.clone();
        let failed_cursor = cursor.clone();

        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(request_cancel.clone(), move |cancellation| async move {
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Snippet catalog query was cancelled",
                        )));
                    }
                    commands
                        .list_snippet_page(request, |text| {
                            crate::locale::text(text.to_owned()).to_string()
                        })
                        .await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !is_current_snippet_page_request(
                    &completion_ticket,
                    view.snippet_page_generation,
                    view.snippet_query_generation,
                ) || !finish_snippet_page_request(
                    &completion_ticket,
                    view.snippet_page_generation,
                    view.snippet_query_generation,
                    &mut view.snippet_page_loading,
                    &mut view.snippet_page_cancellation,
                ) {
                    return;
                }
                match result {
                    Ok(SnippetCatalogPageOutcome::Page(page)) => {
                        apply_snippet_page_success(
                            SnippetPageSuccessState {
                                items: &mut view.snippet_page_items,
                                total_count: &mut view.snippet_total_count,
                                next_cursor: &mut view.snippet_next_cursor,
                                loaded_section: &mut view.snippet_page_loaded_section,
                                loaded_query: &mut view.snippet_page_loaded_query,
                                page_error: &mut view.snippet_page_error,
                                retry_cursor: &mut view.snippet_page_retry_cursor,
                            },
                            SnippetPageSuccess {
                                items: page.items,
                                total: page.total,
                                next_cursor: page.next_cursor,
                                section: request_section,
                                query: request_query,
                                append,
                            },
                        );
                        if view.compact_layout
                            && let Some(next) = view.snippet_next_cursor.clone()
                            && Some(&next) != failed_cursor.as_ref()
                        {
                            view.load_snippet_page(Some(next), cx);
                        }
                    }
                    Ok(SnippetCatalogPageOutcome::StaleCursor) => {
                        view.snippet_next_cursor = None;
                        view.snippet_page_retry_cursor = None;
                        let message = command_message(
                            "The snippet catalog changed; reloading the first page",
                        );
                        record_snippet_page_failure(
                            &mut view.snippet_page_error,
                            &mut view.snippet_page_retry_cursor,
                            message,
                            None,
                        );
                        if append {
                            view.load_snippet_page(None, cx);
                        }
                    }
                    Err(error) => {
                        let message = crate::locale::static_text(error.public_message()).to_owned();
                        record_snippet_page_failure(
                            &mut view.snippet_page_error,
                            &mut view.snippet_page_retry_cursor,
                            message,
                            failed_cursor,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn load_more_snippets(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.snippet_page_loading || self.snippet_page_error.is_some() {
            return;
        }
        let query = self
            .snippet_query
            .update(cx, |input, _| input.value().to_string());
        if !snippet_page_matches_filter(
            self.snippet_page_loaded_section,
            self.snippet_page_loaded_query.as_deref(),
            self.snippet_catalog_section,
            &query,
        ) {
            return;
        }
        let Some(cursor) = self.snippet_next_cursor.clone() else {
            return;
        };
        self.load_snippet_page(Some(cursor), cx);
    }

    pub fn retry_snippet_page(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.snippet_page_loading {
            return;
        }
        let query = self
            .snippet_query
            .update(cx, |input, _| input.value().to_string());
        let page_matches = snippet_page_matches_filter(
            self.snippet_page_loaded_section,
            self.snippet_page_loaded_query.as_deref(),
            self.snippet_catalog_section,
            &query,
        );
        let retry_cursor = if page_matches {
            self.snippet_page_retry_cursor.take()
        } else {
            None
        };
        if retry_cursor.is_none() {
            self.snippet_next_cursor = None;
        }
        self.snippet_page_error = None;
        self.status = None;
        self.load_snippet_page(retry_cursor, cx);
    }

    pub(super) fn copy_snippet(&mut self, key: SnippetPreferenceKey, cx: &mut Context<Self>) {
        let Some(selected) = self.selected_snippet.as_ref() else {
            self.status = Some(command_message(
                "Expand a snippet detail before copying its command template",
            ));
            cx.notify();
            return;
        };
        let selected_origin = if selected.revision.is_some() {
            SnippetCatalogOrigin::User
        } else {
            SnippetCatalogOrigin::Builtin
        };
        if selected.definition.id != key.snippet_id || selected_origin != key.origin {
            self.status = Some(command_message(
                "The snippet source changed; no command template was copied",
            ));
            cx.notify();
            return;
        }
        let expected_definition = selected.definition.clone();
        let expected_revision = selected.revision.clone();
        let (generation, cancellation) = self.begin_snippet_copy();
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation.clone(), move |operation_cancel| async move {
                    let snapshot = commands
                        .get_snippet_execution_snapshot(key.clone())
                        .await?
                        .ok_or_else(|| {
                            AppError::not_found(command_error_context(
                                "The snippet from that source no longer exists",
                            ))
                        })?;
                    if !snippet_copy_snapshot_matches(
                        &snapshot,
                        &key,
                        &expected_definition,
                        expected_revision.as_ref(),
                    ) {
                        return Err(AppError::conflict(command_error_context(
                            "The snippet content or revision changed; reopen it before copying",
                        )));
                    }
                    if operation_cancel.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Snippet copy was cancelled",
                        )));
                    }
                    Ok(snapshot.definition.command)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.snippet_copy_generation != generation || cancellation.is_cancelled() {
                    return;
                }
                view.snippet_copy_cancellation = None;
                match result {
                    Ok(template) => {
                        cx.write_to_clipboard(ClipboardItem::new_string(template));
                    }
                    Err(error) => view.status = Some(crate::locale::static_text(error.public_message()).to_owned()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn copy_snippet_inline_preview(
        &mut self,
        key: SnippetPreferenceKey,
        cx: &mut Context<Self>,
    ) {
        self.copy_snippet(key, cx);
    }

    pub(super) fn copy_snippet_preview(
        &mut self,
        key: SnippetPreferenceKey,
        cx: &mut Context<Self>,
    ) {
        let selected_matches = self.selected_snippet.as_ref().is_some_and(|selected| {
            !self.snippet_is_new
                && selected.definition.id == key.snippet_id
                && selected.revision.is_some() == (key.origin == SnippetCatalogOrigin::User)
        });
        if !selected_matches {
            self.set_snippet_feedback(
                command_message("The selected snippet changed; no command was copied"),
                cx,
            );
            return;
        }
        if !self.ensure_snippet_variables_valid(cx) {
            return;
        }
        let Some(mut rendered) = super::snippet_fill::render_selected_snippet_direct(self, cx)
        else {
            self.set_snippet_feedback(command_message("Select a snippet first"), cx);
            return;
        };
        if rendered.command.trim().is_empty() {
            self.set_snippet_feedback(command_message("Snippet command is empty"), cx);
            return;
        }
        if !snippet_preview_copy_is_allowed(rendered.sensitive) {
            rendered.command.zeroize();
            self.set_snippet_feedback(
                command_message("Commands with sensitive values cannot be copied"),
                cx,
            );
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(rendered.command));
        cx.notify();
    }
    pub(super) fn save_builtin_snippet_as_user(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_saving
            || self.confirm_snippet_delete
            || self.pending_snippet_transition.is_some()
        {
            self.set_snippet_feedback(
                command_message("Finish the current snippet operation before saving a copy"),
                cx,
            );
            return;
        }
        let Some(selected) = self.selected_snippet.as_ref() else {
            self.set_snippet_feedback(
                command_message("Open a built-in snippet before saving a copy"),
                cx,
            );
            return;
        };
        if self.snippet_is_new || selected.revision.is_some() {
            self.set_snippet_feedback(
                command_message("Only a built-in snippet can be saved as a user copy"),
                cx,
            );
            return;
        }
        let source = selected.definition.clone();
        let source_key = SnippetPreferenceKey {
            origin: SnippetCatalogOrigin::Builtin,
            snippet_id: source.id.clone(),
        };
        if let Some(pending) = self.pending_builtin_copy.clone() {
            if !pending_builtin_copy_matches_source(&pending, &source_key) {
                self.set_snippet_feedback(
                    command_message(
                        "A copy of another built-in snippet still needs reconciliation; reopen that source to check it. No new copy will be created",
                    ),
                    cx,
                );
                return;
            }
            self.reconcile_builtin_snippet_copy(pending, window, cx);
            return;
        }
        let values = match self.collect_snippet_draft_values(cx) {
            Ok(values) => values,
            Err(message) => {
                self.set_snippet_feedback(message, cx);
                return;
            }
        };
        let new_id = self.commands.new_definition_id();
        let definition = copy_builtin_definition_to_user(&source, values, new_id);
        let pending_copy = PendingBuiltinSnippetCopy {
            source_key,
            expected_definition: definition,
        };
        let expected_definition = pending_copy.expected_definition.clone();
        let service = self.commands.clone();
        let readback_service = service.clone();
        let executor = self.executor.clone();
        cancel_snippet_copy(self);
        self.snippet_generation = self.snippet_generation.wrapping_add(1).max(1);
        let generation = self.snippet_generation;
        self.pending_builtin_copy = Some(pending_copy);
        self.snippet_saving = true;
        self.snippet_editor_status = None;
        cx.spawn_in(window, async move |this, cx| {
            let save_definition = expected_definition.clone();
            let save_result = executor
                .run(move |cancellation| async move {
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Saving the snippet copy was cancelled",
                        )));
                    }
                    service.save_snippet_versioned(save_definition, None).await
                })
                .await;
            let result = if let Err(error) = save_result {
                if error.public_code() == PublicErrorCode::OutcomeUnknown {
                    let readback_expected = expected_definition.clone();
                    match executor
                        .run(move |cancellation| async move {
                            if cancellation.is_cancelled() {
                                return Err(AppError::cancelled(command_error_context(
                                    "Checking the snippet copy result was cancelled",
                                )));
                            }
                            let saved = readback_service
                                .get_user_snippet_versioned(readback_expected.id.clone())
                                .await?;
                            match saved {
                                Some(saved)
                                    if is_exact_user_snippet_copy(&readback_expected, &saved) =>
                                {
                                    Ok(saved)
                                }
                                _ => Err(AppError::outcome_unknown(command_error_context(
                                    "The snippet copy result is still unknown; its original ID is retained for another check",
                                ))),
                            }
                        })
                        .await
                    {
                        Ok(saved) => Ok(saved),
                        Err(_) => Err(error),
                    }
                } else {
                    Err(error)
                }
            } else {
                save_result
            };
            let _ = cx.update(|window, app| {
                let _ = this.update(app, |view, cx| {
                    view.finish_builtin_snippet_copy(generation, result, window, cx);
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn reconcile_builtin_snippet_copy(
        &mut self,
        pending: PendingBuiltinSnippetCopy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let service = self.commands.clone();
        let executor = self.executor.clone();
        let expected = pending.expected_definition.clone();
        self.snippet_generation = self.snippet_generation.wrapping_add(1).max(1);
        let generation = self.snippet_generation;
        self.snippet_saving = true;
        self.snippet_editor_status = None;
        cx.spawn_in(window, async move |this, cx| {
            let result = executor
                .run(move |cancellation| async move {
                    if cancellation.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Checking the snippet copy result was cancelled",
                        )));
                    }
                    let saved = service
                        .get_user_snippet_versioned(expected.id.clone())
                        .await?;
                    match saved {
                        Some(saved) if is_exact_user_snippet_copy(&expected, &saved) => Ok(saved),
                        _ => Err(AppError::outcome_unknown(command_error_context(
                            "No exact user copy was found yet; the original ID is retained and will not be recreated",
                        ))),
                    }
                })
                .await;
            let _ = cx.update(|_, app| {
                let _ = this.update(app, |view, cx| {
                    if view.snippet_generation != generation {
                        return;
                    }
                    view.snippet_saving = false;
                    match result {
                        Ok(_) => {
                            view.pending_builtin_copy = None;
                            view.set_snippet_feedback(
                                command_message(
                                    "The user copy is confirmed. The current built-in detail and runtime variables were kept",
                                ),
                                cx,
                            );
                            view.reload_panel(PanelReload::Session, cx);
                            view.refresh_snippet_page(cx);
                        }
                        Err(error) => {
                            if builtin_copy_failure_may_have_created_item(error.public_code()) {
                                view.refresh_snippet_page(cx);
                            }
                            view.set_snippet_feedback(crate::locale::static_text(error.public_message()).to_owned(), cx);
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn finish_builtin_snippet_copy(
        &mut self,
        generation: u64,
        result: Result<VersionedCommandDefinition<SnippetDefinition>, AppError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_generation != generation {
            return;
        }
        match result {
            Ok(saved)
                if self.pending_builtin_copy.as_ref().is_some_and(|pending| {
                    is_exact_user_snippet_copy(&pending.expected_definition, &saved)
                }) =>
            {
                self.pending_builtin_copy = None;
                self.finish_snippet_save(generation, Ok(saved), window, cx);
            }
            Ok(_) => {
                self.snippet_saving = false;
                self.set_snippet_feedback(
                    command_message(
                        "The save receipt does not match the reserved copy; its original ID is retained for reconciliation",
                    ),
                    cx,
                );
                self.refresh_snippet_page(cx);
            }
            Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                self.snippet_saving = false;
                self.set_snippet_feedback(
                    command_message(
                        "The copy result is unknown. Clicking “Check save result” again only checks the original ID and will not create another copy",
                    ),
                    cx,
                );
                self.refresh_snippet_page(cx);
            }
            Err(error) => {
                self.pending_builtin_copy = None;
                self.snippet_saving = false;
                self.set_snippet_feedback(crate::locale::static_text(error.public_message()).to_owned(), cx);
                if builtin_copy_failure_may_have_created_item(error.public_code()) {
                    self.refresh_snippet_page(cx);
                }
            }
        }
    }

    pub(super) fn builtin_copy_requires_reconciliation(&self) -> bool {
        self.pending_builtin_copy.is_some()
    }

    fn begin_snippet_copy(&mut self) -> (u64, CancellationToken) {
        cancel_snippet_copy(self);
        let cancellation = CancellationToken::new();
        self.snippet_copy_cancellation = Some(cancellation.clone());
        (self.snippet_copy_generation, cancellation)
    }

    pub fn set_snippet_favorite(
        &mut self,
        key: SnippetPreferenceKey,
        favorite: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.snippet_favorite_pending.insert(key.clone()) {
            return;
        }
        let title = self
            .snippet_page_items
            .iter()
            .find(|item| item.origin == key.origin && item.id == key.snippet_id)
            .map(|item| item.title.clone())
            .unwrap_or_else(|| key.snippet_id.clone());
        clear_snippet_favorite_error(&mut self.snippet_favorite_errors, &mut self.status, &key);
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        let completion_key = key.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |cancel| async move {
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Snippet favorite update was cancelled",
                        )));
                    }
                    commands.set_snippet_favorite(key, favorite).await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                let Some(result) = finish_snippet_favorite_request(
                    &mut view.snippet_favorite_pending,
                    &mut view.snippet_page_items,
                    &completion_key,
                    favorite,
                    result,
                ) else {
                    return;
                };
                if let Err(error) = result {
                    let message = command_message(format!(
                        "Updating favorite “{title}”: {}",
                        crate::locale::static_text(error.public_message())
                    ));
                    record_snippet_favorite_error(
                        &mut view.snippet_favorite_errors,
                        &mut view.status,
                        completion_key,
                        message,
                    );
                }
                view.snippet_next_cursor = None;
                view.snippet_page_retry_cursor = None;
                view.snippet_page_error = None;
                view.load_snippet_page(None, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn open_snippet_key(
        &mut self,
        key: SnippetPreferenceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_saving || self.confirm_snippet_delete {
            self.status = Some(command_message(
                "Finish the current snippet operation before switching",
            ));
            cx.notify();
            return;
        }
        cancel_snippet_copy(self);
        self.show_compact_detail(CommandsSection::Snippets, cx);
        if self.selected_snippet.as_ref().is_some_and(|selected| {
            let origin = if selected.revision.is_some() {
                SnippetCatalogOrigin::User
            } else {
                SnippetCatalogOrigin::Builtin
            };
            selected.definition.id == key.snippet_id && origin == key.origin
        }) {
            self.set_snippet_editor_open(true, cx);
            return;
        }
        if self.snippet_draft_is_dirty(cx) {
            self.pending_snippet_transition = Some(super::EditorTransition::OpenKey(key));
            self.set_snippet_editor_open(true, cx);
            self.status = Some(command_message(
                "The snippet draft has unsaved changes. Save, discard, or cancel the switch",
            ));
            cx.notify();
            return;
        }
        self.load_snippet_key(key, true, false, window, cx);
    }

    pub(super) fn toggle_snippet_preview(
        &mut self,
        key: SnippetPreferenceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_saving || self.confirm_snippet_delete {
            self.status = Some(command_message(
                "Finish the current snippet operation before switching",
            ));
            cx.notify();
            return;
        }

        let selected_key_matches = self.selected_snippet_matches_key(&key);
        match self
            .snippet_inline_preview
            .toggle_action(&key, selected_key_matches)
        {
            SnippetPreviewToggleAction::Collapse => {
                self.snippet_inline_preview = SnippetInlinePreview::Collapsed;
                cx.notify();
                return;
            }
            SnippetPreviewToggleAction::RevealSelected => {
                self.snippet_inline_preview = SnippetInlinePreview::Ready(key);
                self.status = None;
                cx.notify();
                return;
            }
            SnippetPreviewToggleAction::LoadExact => {}
        }

        if self.snippet_draft_is_dirty(cx) {
            self.pending_snippet_transition = Some(super::EditorTransition::PreviewKey(key));
            self.set_snippet_editor_open(true, cx);
            self.status = Some(command_message(
                "The snippet draft has unsaved changes. Save, discard, or cancel the switch",
            ));
            cx.notify();
            return;
        }

        self.snippet_inline_preview = SnippetInlinePreview::Loading(key.clone());
        self.status = None;
        self.load_snippet_key(key, false, true, window, cx);
    }

    pub(super) fn retry_snippet_preview(
        &mut self,
        key: SnippetPreferenceKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !matches!(
            &self.snippet_inline_preview,
            SnippetInlinePreview::Failed { key: failed, .. } if failed == &key
        ) {
            return;
        }
        if self.snippet_draft_is_dirty(cx) {
            self.pending_snippet_transition = Some(super::EditorTransition::PreviewKey(key));
            self.set_snippet_editor_open(true, cx);
            self.status = Some(command_message(
                "The snippet draft has unsaved changes. Save, discard, or cancel the switch",
            ));
            cx.notify();
            return;
        }
        self.snippet_inline_preview = SnippetInlinePreview::Loading(key.clone());
        self.load_snippet_key(key, false, true, window, cx);
    }

    pub(super) fn selected_snippet_matches_key(&self, key: &SnippetPreferenceKey) -> bool {
        self.selected_snippet.as_ref().is_some_and(|selected| {
            selected.definition.id == key.snippet_id
                && (selected.revision.is_some() == (key.origin == SnippetCatalogOrigin::User))
        })
    }

    pub(super) fn load_snippet_key(
        &mut self,
        key: SnippetPreferenceKey,
        open_after_load: bool,
        preview_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        let completion_key = key.clone();
        self.snippet_generation = self.snippet_generation.wrapping_add(1).max(1);
        let generation = self.snippet_generation;
        cx.spawn_in(window, async move |this, cx| {
            let loaded = executor
                .run(move |cancel| async move {
                    let item = commands
                        .get_snippet_catalog_item(key.clone())
                        .await?
                        .ok_or_else(|| {
                            AppError::not_found(command_error_context(
                                "The snippet from that source no longer exists",
                            ))
                        })?;
                    if item.origin != key.origin || item.id != key.snippet_id {
                        return Err(AppError::not_found(command_error_context(
                            "The snippet catalog identity changed",
                        )));
                    }
                    let definition = if key.origin == SnippetCatalogOrigin::User {
                        commands
                            .get_user_snippet_versioned(key.snippet_id.clone())
                            .await?
                            .ok_or_else(|| {
                                AppError::not_found(command_error_context(
                                    "User snippet definition no longer exists",
                                ))
                            })?
                    } else {
                        VersionedCommandDefinition {
                            definition: snippet_definition_from_catalog(item.clone()),
                            revision: None,
                        }
                    };
                    if cancel.is_cancelled() {
                        return Err(AppError::cancelled(command_error_context(
                            "Snippet loading was cancelled",
                        )));
                    }
                    Ok((definition, item.sensitive))
                })
                .await;
            let _ = cx.update(|window, app| {
                let _ = this.update(app, |view, cx| {
                    if view.snippet_generation != generation {
                        return;
                    }
                    if preview_only && !view.snippet_inline_preview.is_loading_key(&completion_key) {
                        return;
                    }
                    match loaded {
                        Ok((definition, sensitive)) => {
                            if !open_after_load
                                && view.selected_snippet.is_some()
                                && !view.snippet_draft_matches_saved(cx)
                            {
                                let conflict = command_message(
                                    "The snippet draft changed during refresh; the local draft was preserved.",
                                );
                                view.configuration_conflict = Some(conflict.clone());
                                view.status = Some(conflict);
                                if view.snippet_inline_preview.matches_key(&completion_key) {
                                    view.snippet_inline_preview = SnippetInlinePreview::Collapsed;
                                }
                                cx.notify();
                                return;
                            }
                            view.install_snippet(definition, window, cx);
                            view.selected_snippet_sensitive = sensitive;
                            view.show_compact_detail(CommandsSection::Snippets, cx);
                            if open_after_load {
                                view.set_snippet_editor_open(true, cx);
                            }
                        }
                        Err(error) => {
                            let message = crate::locale::static_text(error.public_message()).to_owned();
                            view.snippet_inline_preview
                                .finish_loading(&completion_key, Err(message.clone()));
                            if !preview_only {
                                view.status = Some(message);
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

    pub(super) fn set_snippet_editor_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.set_snippet_editor_open_with_focus(open, false, cx);
    }

    fn set_snippet_editor_open_with_focus(
        &mut self,
        open: bool,
        focus_command_draft: bool,
        cx: &mut Context<Self>,
    ) {
        if !open {
            self.cancel_pending_snippet_command_request(cx);
        } else if self.snippet_library_manager_open {
            return;
        }
        if self.snippet_editor_open == open {
            return;
        }
        self.snippet_editor_open = open;
        self.snippet_editor_status = None;
        self.snippet_editor_generation = self.snippet_editor_generation.wrapping_add(1).max(1);
        cx.emit(SnippetEditorVisibilityChanged {
            open: self.snippet_overlay_open(),
            focus_command_draft,
        });
        cx.notify();
    }

    pub fn snippet_editor_open(&self) -> bool {
        self.snippet_editor_open
    }

    pub(crate) fn render_snippet_editor_modal(
        &mut self,
        theme: crate::theme::ThemeTokens,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.render_snippet_dialog_content(theme, window, cx)
    }

    pub fn focus_snippet_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.snippet_editor_open() || self.snippet_library_manager_open {
            return;
        }
        let editable_title = self.snippet_is_new
            || self
                .selected_snippet
                .as_ref()
                .is_some_and(|snippet| snippet.revision.is_some());
        if editable_title {
            self.snippet_title
                .update(cx, |input, cx| input.focus(window, cx));
        } else if let Some(variable) = self.snippet_variables.first() {
            variable
                .input
                .update(cx, |input, cx| input.focus(window, cx));
        }
    }

    pub(crate) fn focus_command_draft(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.section != CommandsSection::History || self.snippet_editor_open {
            return false;
        }
        self.command_input
            .update(cx, |input, cx| input.focus(window, cx));
        true
    }

    pub fn handle_snippet_editor_escape(&mut self, cx: &mut Context<Self>) {
        if self.snippet_import_review.is_some() {
            self.cancel_snippet_import_review(cx);
        } else if self.snippet_library_manager_open {
            self.close_snippet_library_manager(cx);
        } else {
            self.close_snippet_editor(cx);
        }
    }

    pub fn close_snippet_editor(&mut self, cx: &mut Context<Self>) {
        self.close_snippet_editor_with_focus(false, cx);
    }

    pub(super) fn close_snippet_editor_for_fill(&mut self, cx: &mut Context<Self>) {
        self.close_snippet_editor_with_focus(true, cx);
    }

    fn close_snippet_editor_with_focus(
        &mut self,
        focus_command_draft: bool,
        cx: &mut Context<Self>,
    ) {
        if snippet_editor_close_blocked(
            self.snippet_saving,
            self.confirm_snippet_delete,
            self.pending_snippet_transition.is_some(),
        ) {
            self.snippet_editor_status = Some(command_message(
                "Finish the pending snippet decision before closing the editor",
            ));
            cx.notify();
            return;
        }
        self.set_snippet_editor_open_with_focus(false, focus_command_draft, cx);
    }

    pub(super) fn move_snippet_list_focus(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.snippet_page_items.len();
        if len == 0 {
            if self.snippet_focused_index.take().is_some() {
                cx.notify();
            }
            return;
        }
        let next = match self.snippet_focused_index {
            Some(current) => {
                let current = current.min(len - 1) as isize;
                (current + delta).rem_euclid(len as isize) as usize
            }
            None => {
                if delta < 0 {
                    len - 1
                } else {
                    0
                }
            }
        };
        self.snippet_focused_index = Some(next);
        cx.notify();
    }

    pub(super) fn activate_focused_snippet(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.snippet_focused_index else {
            return false;
        };
        let Some(item) = self.snippet_page_items.get(index) else {
            return false;
        };
        let query = self.snippet_query.read(cx).value().to_string();
        if snippet_page_is_stale(
            self.snippet_page_loaded_section,
            self.snippet_page_loaded_query.as_deref(),
            self.snippet_catalog_section,
            &query,
            self.snippet_page_error.is_some(),
            self.snippet_page_retry_cursor.is_some(),
        ) {
            return false;
        }
        let key = SnippetPreferenceKey {
            origin: item.origin,
            snippet_id: item.id.clone(),
        };
        self.toggle_snippet_preview(key, window, cx);
        true
    }

    pub(super) fn set_snippet_feedback(&mut self, message: String, cx: &mut Context<Self>) {
        if self.snippet_editor_open {
            self.snippet_editor_status = Some(message);
        } else {
            self.status = Some(message);
        }
        cx.notify();
    }

    pub fn handle_snippet_editor_modal_escape(&mut self, cx: &mut Context<Self>) {
        self.handle_snippet_editor_escape(cx);
    }
}

pub(super) fn snippet_editor_close_blocked(
    saving: bool,
    confirm_delete: bool,
    pending_transition: bool,
) -> bool {
    saving || confirm_delete || pending_transition
}

#[cfg(test)]
#[path = "../../../tests/unit/commands_snippet_browser.rs"]
mod tests;

fn copy_builtin_definition_to_user(
    source: &SnippetDefinition,
    values: super::SnippetDraftValues,
    new_id: String,
) -> SnippetDefinition {
    let mut definition = source.clone();
    definition.id = new_id;
    definition.title = values.title;
    definition.command = values.command;
    definition.description = values.description;
    definition.tags = values.tags;
    definition.sort_order = values.sort_order;
    definition.scope = values.scope;
    definition.category = values.category;
    definition.risk = values.risk;
    definition.default_action = values.default_action;
    definition.context_bindings = values.context_bindings;
    definition.variables = values
        .variables
        .into_iter()
        .map(|mut variable| {
            if variable.sensitive || variable.kind == SnippetVariableKind::Secret {
                variable.sensitive = true;
                variable.kind = SnippetVariableKind::Secret;
                variable.default_value = None;
                variable.suggestions.clear();
            }
            variable
        })
        .collect();
    definition.derived_from = Some(source.id.clone());
    definition
}

fn pending_builtin_copy_matches_source(
    pending: &PendingBuiltinSnippetCopy,
    source_key: &SnippetPreferenceKey,
) -> bool {
    &pending.source_key == source_key
}

fn is_exact_user_snippet_copy(
    expected: &SnippetDefinition,
    saved: &VersionedCommandDefinition<SnippetDefinition>,
) -> bool {
    saved.revision.is_some() && &saved.definition == expected
}

fn builtin_copy_failure_may_have_created_item(code: PublicErrorCode) -> bool {
    matches!(
        code,
        PublicErrorCode::OutcomeUnknown
            | PublicErrorCode::Infrastructure
            | PublicErrorCode::Timeout
    )
}

pub(super) fn cancel_snippet_page_request(cancellation: &mut Option<CancellationToken>) {
    if let Some(cancellation) = cancellation.take() {
        cancellation.cancel();
    }
}

pub(super) fn cancel_snippet_copy(view: &mut CommandsView) {
    view.snippet_copy_generation = view.snippet_copy_generation.wrapping_add(1).max(1);
    if let Some(cancellation) = view.snippet_copy_cancellation.take() {
        cancellation.cancel();
    }
}

impl gpui_kit::EventEmitter<SnippetEditorVisibilityChanged> for CommandsView {}

impl CommandsView {
    pub fn set_snippet_scope(&mut self, scope: SnippetScope, cx: &mut Context<Self>) {
        if self.snippet_scope != scope {
            self.snippet_scope = scope;
            cx.notify();
        }
    }

    pub fn set_snippet_risk(&mut self, risk: SnippetRisk, cx: &mut Context<Self>) {
        if self.snippet_risk != risk {
            self.snippet_risk = risk;
            cx.notify();
        }
    }

    pub fn set_snippet_default_action(
        &mut self,
        action: SnippetDefaultAction,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_default_action != action {
            self.snippet_default_action = action;
            cx.notify();
        }
    }
}
