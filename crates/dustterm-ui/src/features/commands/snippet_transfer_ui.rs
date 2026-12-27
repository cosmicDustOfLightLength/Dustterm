//! Interface for snippet import, export and management; files are handled by the application layer.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use gpui_kit::{Context, PathPromptOptions, Window};
use dustterm_application::{
    AppError, PublicErrorCode,
    commands::{SnippetImportBatchRequest, SnippetImportBatchState, SnippetImportPreview},
    configuration_directory::ConfigurationDirectoryKind,
    preferences::ConfigurationValidationScope,
};
use dustterm_domain::commands::CommandHistoryListRequest;
use tokio_util::sync::CancellationToken;

use super::CommandsView;

const SNIPPET_HISTORY_LIMIT: usize = 20;

#[derive(Clone, Eq, PartialEq)]
pub(super) struct SnippetImportCandidateRow {
    pub(super) source_index: usize,
    pub(super) title: String,
    pub(super) command: String,
    pub(super) title_conflicts: bool,
    pub(super) selected: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SnippetImportPhase {
    Reviewing,
    Committing,
    NotCommitted,
    OutcomeUnknown,
    Committed,
}

pub(super) struct SnippetImportReview {
    pub(super) candidates: Vec<SnippetImportCandidateRow>,
    pub(super) issues: Vec<String>,
    pub(super) phase: SnippetImportPhase,
    pub(super) status: Option<String>,
    preview: SnippetImportPreview,
    selected_source_indices: BTreeSet<usize>,
    batch_request: Option<SnippetImportBatchRequest>,
    batch_id: Option<String>,
}

impl SnippetImportReview {
    pub(super) fn selected_count(&self) -> usize {
        self.candidates
            .iter()
            .filter(|candidate| candidate.selected)
            .count()
    }

    fn can_change_selection(&self) -> bool {
        matches!(
            self.phase,
            SnippetImportPhase::Reviewing | SnippetImportPhase::NotCommitted
        )
    }
}

impl CommandsView {
    pub fn preview_snippet_import(&mut self, cx: &mut Context<Self>) {
        if self.snippet_transfer_busy {
            return;
        }
        if self.snippet_import_review.as_ref().is_some_and(|review| {
            matches!(
                review.phase,
                SnippetImportPhase::Committing | SnippetImportPhase::OutcomeUnknown
            )
        }) {
            self.status = Some(transfer_message(
                "Reconcile the current import batch before previewing another file.",
            ));
            cx.notify();
            return;
        }
        if self.snippet_transfer_files.is_none() {
            self.status = Some(transfer_message("The snippet file service is unavailable."));
            cx.notify();
            return;
        }

        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(crate::locale::text(
                "Choose a JSON v1 snippet file to preview",
            )),
        });
        let (generation, cancellation) = self.begin_snippet_transfer();
        self.status = Some(transfer_message("Choose a snippet file…"));
        let cancellation_for_picker = cancellation.clone();
        cx.spawn(async move |this, cx| {
            let selected = selected.await;
            let _ = this.update(cx, |view, cx| {
                if view.snippet_transfer_generation != generation
                    || cancellation_for_picker.is_cancelled()
                {
                    return;
                }
                match selected {
                    Ok(Ok(Some(mut paths))) => {
                        if let Some(path) = paths.pop() {
                            view.read_snippet_import(path, generation, cancellation, cx);
                        } else {
                            view.finish_snippet_transfer(generation);
                            view.status =
                                Some(transfer_message("The file picker returned no file path."));
                            cx.notify();
                        }
                    }
                    Ok(Ok(None)) => {
                        view.finish_snippet_transfer(generation);
                        view.status = None;
                        cx.notify();
                    }
                    Ok(Err(_)) | Err(_) => {
                        view.finish_snippet_transfer(generation);
                        view.status = Some(transfer_message(
                            "Could not read the selected file path. Try again.",
                        ));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub fn set_snippet_import_candidate_selected(
        &mut self,
        source_index: usize,
        selected: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(review) = self.snippet_import_review.as_mut() else {
            return;
        };
        if !review.can_change_selection() {
            return;
        }
        let Some(row) = review
            .candidates
            .iter_mut()
            .find(|candidate| candidate.source_index == source_index)
        else {
            return;
        };
        if row.selected == selected {
            return;
        }
        row.selected = selected;
        if selected {
            review.selected_source_indices.insert(source_index);
        } else {
            review.selected_source_indices.remove(&source_index);
        }
        review.batch_request = None;
        review.batch_id = None;
        review.phase = SnippetImportPhase::Reviewing;
        review.status = None;
        cx.notify();
    }

    pub fn confirm_snippet_import(&mut self, cx: &mut Context<Self>) {
        let Some(review) = self.snippet_import_review.as_ref() else {
            return;
        };
        if self.snippet_transfer_busy
            || !matches!(
                review.phase,
                SnippetImportPhase::Reviewing | SnippetImportPhase::NotCommitted
            )
        {
            return;
        }

        let request = match review.batch_request.clone() {
            Some(request) if review.phase == SnippetImportPhase::NotCommitted => request,
            _ => {
                let definitions = review
                    .preview
                    .candidates
                    .iter()
                    .filter(|candidate| {
                        review
                            .selected_source_indices
                            .contains(&candidate.source_index)
                    })
                    .map(|candidate| candidate.definition.clone())
                    .collect::<Vec<_>>();
                if definitions.is_empty() {
                    self.status = Some(transfer_message("Select at least one valid snippet."));
                    cx.notify();
                    return;
                }
                SnippetImportBatchRequest {
                    batch_id: self.commands.new_definition_id(),
                    definitions,
                }
            }
        };
        let batch_id = request.batch_id.clone();
        if let Some(review) = self.snippet_import_review.as_mut() {
            review.batch_id = Some(batch_id);
            review.batch_request = Some(request.clone());
            review.phase = SnippetImportPhase::Committing;
            review.status = Some(transfer_message("Importing selected snippets…"));
        }

        let (generation, cancellation) = self.begin_snippet_transfer();
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation.clone(), move |_| async move {
                    commands.import_snippet_batch(request).await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.finish_snippet_transfer(generation) {
                    return;
                }
                view.apply_snippet_import_result(result, generation, cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub fn reconcile_snippet_import(&mut self, cx: &mut Context<Self>) {
        let Some(review) = self.snippet_import_review.as_ref() else {
            return;
        };
        if self.snippet_transfer_busy || review.phase != SnippetImportPhase::OutcomeUnknown {
            return;
        }
        let Some(batch_id) = review.batch_id.clone() else {
            return;
        };
        let (generation, cancellation) = self.begin_snippet_transfer();
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        if let Some(review) = self.snippet_import_review.as_mut() {
            review.status = Some(transfer_message("Checking the import batch status…"));
        }
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation.clone(), move |_| async move {
                    commands.snippet_import_batch_status(batch_id).await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.finish_snippet_transfer(generation) {
                    return;
                }
                view.apply_snippet_import_result(result, generation, cx);
            });
        })
        .detach();
        cx.notify();
    }

    pub fn cancel_snippet_import_review(&mut self, cx: &mut Context<Self>) {
        if self.snippet_transfer_busy
            || self.snippet_import_review.as_ref().is_some_and(|review| {
                matches!(
                    review.phase,
                    SnippetImportPhase::Committing | SnippetImportPhase::OutcomeUnknown
                )
            })
        {
            return;
        }
        self.snippet_import_review = None;
        self.status = None;
        cx.emit(super::SnippetEditorVisibilityChanged {
            open: self.snippet_overlay_open(),
            focus_command_draft: false,
        });
        cx.notify();
    }

    pub fn export_snippets(&mut self, cx: &mut Context<Self>) {
        if self.snippet_transfer_busy {
            return;
        }
        if self.snippet_transfer_files.is_none() {
            self.status = Some(transfer_message("The snippet file service is unavailable."));
            cx.notify();
            return;
        }
        let selected = cx.prompt_for_new_path(Path::new("."), Some("dustterm-snippets.json"));
        let (generation, cancellation) = self.begin_snippet_transfer();
        let cancellation_for_picker = cancellation.clone();
        let executor = self.executor.clone();
        let commands = self.commands.clone();
        let Some(files) = self.snippet_transfer_files.clone() else {
            self.finish_snippet_transfer(generation);
            self.status = Some(transfer_message("The snippet file service is unavailable."));
            cx.notify();
            return;
        };
        cx.spawn(async move |this, cx| {
            let selected = selected.await;
            let path = match selected {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) => {
                    let _ = this.update(cx, |view, cx| {
                        if view.finish_snippet_transfer(generation) {
                            cx.notify();
                        }
                    });
                    return;
                }
                Ok(Err(_)) | Err(_) => {
                    let _ = this.update(cx, |view, cx| {
                        if view.finish_snippet_transfer(generation) {
                            view.status = Some(transfer_message(
                                "Could not read the export path. Try again.",
                            ));
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            if cancellation_for_picker.is_cancelled() {
                return;
            }
            let result = executor
                .run_cancellable(cancellation.clone(), move |operation_cancel| async move {
                    let source = commands.export_user_snippets().await?;
                    if operation_cancel.is_cancelled() {
                        return Err(AppError::cancelled("Snippet export was cancelled"));
                    }
                    files.write_export_file(path, source, operation_cancel).await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.finish_snippet_transfer(generation) {
                    return;
                }
                match result {
                    Ok(_) => {}
                    Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                        view.status = Some(transfer_message(
                            "The export result is unknown. It was not retried; check the target file before trying again.",
                        ));
                    }
                    Err(error) => view.status = Some(crate::locale::static_text(error.public_message()).to_owned()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn snippet_overlay_open(&self) -> bool {
        self.snippet_editor_open()
            || self.snippet_library_manager_open
            || self.snippet_import_review.is_some()
    }

    pub(crate) fn close_snippet_overlay(&mut self, cx: &mut Context<Self>) {
        if self.snippet_import_review.is_some() {
            self.cancel_snippet_import_review(cx);
        } else if self.snippet_library_manager_open {
            self.close_snippet_library_manager(cx);
        } else {
            self.handle_snippet_editor_escape(cx);
        }
    }

    pub(crate) fn focus_snippet_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.snippet_editor_open() {
            self.focus_snippet_editor(window, cx);
        } else if self.snippet_import_review.is_some() || self.snippet_library_manager_open {
            window.focus(&self.snippet_manager_focus, cx);
        }
    }

    pub fn open_snippet_library_manager(&mut self, cx: &mut Context<Self>) {
        if self.snippet_editor_open() || self.snippet_library_manager_open {
            return;
        }
        self.cancel_pending_snippet_command_request(cx);
        self.snippet_library_manager_open = true;
        self.snippet_usage_clear_confirm = false;
        self.snippet_history_entries.clear();
        self.snippet_history_loaded = false;
        self.snippet_manager_status = None;
        cx.emit(super::SnippetEditorVisibilityChanged {
            open: self.snippet_overlay_open(),
            focus_command_draft: false,
        });
        cx.notify();
    }

    pub(super) fn load_snippet_history(&mut self, cx: &mut Context<Self>) {
        if self.snippet_history_loading {
            return;
        }
        let target = self.snippet_history_target.clone();

        if let Some(previous) = self.snippet_history_cancellation.take() {
            previous.cancel();
        }
        self.snippet_history_generation = self.snippet_history_generation.wrapping_add(1).max(1);
        let generation = self.snippet_history_generation;
        let cancellation = CancellationToken::new();
        let request = target.as_ref().map_or_else(
            || CommandHistoryListRequest {
                limit: Some(SNIPPET_HISTORY_LIMIT),
                ..Default::default()
            },
            |target| target.snippet_history_request(SNIPPET_HISTORY_LIMIT),
        );
        let service = self.commands.clone();
        let executor = self.executor.clone();
        self.snippet_history_cancellation = Some(cancellation.clone());
        self.snippet_history_entries.clear();
        self.snippet_history_loaded = false;
        self.snippet_history_loading = true;
        self.snippet_manager_status = None;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation.clone(), move |_| async move {
                    service.list_history(request).await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.snippet_history_generation != generation
                    || view.snippet_history_target != target
                    || cancellation.is_cancelled()
                {
                    return;
                }
                view.snippet_history_cancellation = None;
                view.snippet_history_loading = false;
                match result {
                    Ok(entries) => {
                        view.snippet_history_entries = entries
                            .into_iter()
                            .filter(|entry| !entry.command.trim().is_empty())
                            .collect();
                        view.snippet_history_loaded = true;
                        view.snippet_manager_status = None;
                    }
                    Err(_) => {
                        view.snippet_history_entries.clear();
                        view.snippet_history_loaded = false;
                        view.snippet_manager_status = Some(transfer_message(
                            "Command history could not be loaded. Try again later.",
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn select_snippet_history_entry(
        &mut self,
        entry_id: &str,
        target: Option<&super::LogsTarget>,
        window: &mut gpui_kit::Window,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_history_loading
            || !self.snippet_history_loaded
            || self.snippet_history_target.as_ref() != target
        {
            self.snippet_manager_status = Some(transfer_message(
                "The terminal pane changed. Reload command history.",
            ));
            cx.notify();
            return;
        }
        let Some(command) = self
            .snippet_history_entries
            .iter()
            .find(|entry| entry.id == entry_id)
            .map(|entry| entry.command.clone())
        else {
            self.snippet_manager_status = Some(transfer_message(
                "This command history entry is stale. Reload the list.",
            ));
            cx.notify();
            return;
        };
        if !self.close_snippet_library_manager_for_editor(cx) {
            return;
        }
        self.request_new_snippet(Some(command), window, cx);
    }

    pub(super) fn request_clear_snippet_usage_confirmation(&mut self, cx: &mut Context<Self>) {
        if self.snippet_usage_clear_running {
            return;
        }
        self.snippet_usage_clear_confirm = true;
        self.snippet_manager_status = None;
        cx.notify();
    }

    pub(super) fn cancel_clear_snippet_usage(&mut self, cx: &mut Context<Self>) {
        if self.snippet_usage_clear_running {
            return;
        }
        self.snippet_usage_clear_confirm = false;
        self.snippet_manager_status = None;
        cx.notify();
    }

    pub(super) fn clear_snippet_usage(&mut self, cx: &mut Context<Self>) {
        if !self.snippet_usage_clear_confirm || self.snippet_usage_clear_running {
            return;
        }
        self.snippet_usage_clear_generation =
            self.snippet_usage_clear_generation.wrapping_add(1).max(1);
        let generation = self.snippet_usage_clear_generation;
        let service = self.commands.clone();
        let executor = self.executor.clone();
        self.snippet_usage_clear_running = true;
        self.snippet_manager_status = None;
        cx.spawn(async move |this, cx| {
            let result = executor
                .run(move |_| async move { service.clear_snippet_usage().await })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.snippet_usage_clear_generation != generation {
                    return;
                }
                view.snippet_usage_clear_running = false;
                match result {
                    Ok(_) => {
                        view.snippet_usage_clear_confirm = false;
                        view.refresh_snippet_page(cx);
                        view.snippet_manager_status = Some(transfer_message(
                            "Recent usage and counts were cleared. Favorites were kept.",
                        ));
                    }
                    Err(error) => {
                        view.snippet_manager_status = Some(crate::locale::static_text(error.public_message()).to_owned())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn close_snippet_library_manager(&mut self, cx: &mut Context<Self>) {
        if !self.close_snippet_library_manager_state(false) {
            return;
        }
        cx.emit(super::SnippetEditorVisibilityChanged {
            open: self.snippet_overlay_open(),
            focus_command_draft: false,
        });
        cx.notify();
    }

    pub(super) fn finish_snippet_library_manager(&mut self, cx: &mut Context<Self>) {
        if self.close_snippet_library_manager_state(true) {
            cx.emit(super::SnippetEditorVisibilityChanged {
                open: self.snippet_overlay_open(),
                focus_command_draft: false,
            });
            cx.notify();
        }
    }

    pub(super) fn snippet_library_manager_busy(&self) -> bool {
        self.snippet_validation_running
            || self.snippet_directory_request_pending
            || self.snippet_history_loading
            || self.snippet_usage_clear_running
    }

    fn close_snippet_library_manager_for_editor(&mut self, _cx: &mut Context<Self>) -> bool {
        self.close_snippet_library_manager_state(false)
    }

    fn close_snippet_library_manager_state(&mut self, allow_busy: bool) -> bool {
        if !self.snippet_library_manager_open {
            return false;
        }
        if !allow_busy && self.snippet_library_manager_busy() {
            return false;
        }
        if let Some(cancellation) = self.snippet_manager_cancellation.take() {
            cancellation.cancel();
        }
        if let Some(cancellation) = self.snippet_history_cancellation.take() {
            cancellation.cancel();
        }
        self.snippet_history_generation = self.snippet_history_generation.wrapping_add(1).max(1);
        self.snippet_history_loading = false;
        self.snippet_history_loaded = false;
        self.snippet_history_entries.clear();
        self.snippet_usage_clear_confirm = false;
        self.snippet_manager_generation = self.snippet_manager_generation.wrapping_add(1).max(1);
        self.snippet_validation_running = false;
        self.snippet_directory_request_pending = false;
        self.snippet_library_manager_open = false;
        self.snippet_manager_status = None;
        true
    }

    pub fn validate_snippet_configuration(&mut self, cx: &mut Context<Self>) {
        let Some(validation) = self.configuration_validation.clone() else {
            self.snippet_manager_status = Some(transfer_message(
                "Snippet configuration validation is unavailable.",
            ));
            cx.notify();
            return;
        };
        let (generation, cancellation) = self.begin_snippet_manager_operation();
        self.snippet_validation_running = true;
        self.snippet_manager_status = None;
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation.clone(), move |_| async move {
                    validation
                        .validate(ConfigurationValidationScope::Snippets)
                        .await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.finish_snippet_manager_operation(generation) {
                    return;
                }
                view.snippet_validation_running = false;
                match result {
                    Ok(report) => {
                        let count = report.checked.len();
                        view.snippet_manager_status = Some(transfer_message(format!(
                            "Validation complete: {count} checked, {} errors, {} warnings.",
                            report.error_count, report.warning_count
                        )));
                    }
                    Err(error) => {
                        view.snippet_manager_status = Some(crate::locale::static_text(error.public_message()).to_owned())
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub fn open_snippet_configuration_directory(&mut self, cx: &mut Context<Self>) {
        let Some(directory) = self.configuration_directory.clone() else {
            self.snippet_manager_status = Some(transfer_message(
                "The configuration directory service is unavailable.",
            ));
            cx.notify();
            return;
        };
        let (generation, cancellation) = self.begin_snippet_manager_operation();
        self.snippet_directory_request_pending = true;
        self.snippet_manager_status = None;
        let executor = self.executor.clone();
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation.clone(), move |operation_cancel| async move {
                    directory
                        .open(ConfigurationDirectoryKind::Snippets, operation_cancel)
                        .await
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.finish_snippet_manager_operation(generation) {
                    return;
                }
                view.snippet_directory_request_pending = false;
                view.snippet_manager_status = match result {
                    Ok(_) => Some(transfer_message(
                        "The OS accepted the directory request; this does not confirm a file manager window is visible.",
                    )),
                    Err(error) => Some(crate::locale::static_text(error.public_message()).to_owned()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn read_snippet_import(
        &mut self,
        path: PathBuf,
        generation: u64,
        cancellation: CancellationToken,
        cx: &mut Context<Self>,
    ) {
        let Some(files) = self.snippet_transfer_files.clone() else {
            self.finish_snippet_transfer(generation);
            self.status = Some(transfer_message("The snippet file service is unavailable."));
            cx.notify();
            return;
        };
        let commands = self.commands.clone();
        let executor = self.executor.clone();
        self.status = Some(transfer_message("Reading and checking the snippet file…"));
        cx.spawn(async move |this, cx| {
            let result = executor
                .run_cancellable(cancellation.clone(), move |operation_cancel| async move {
                    let source = files
                        .read_import_file(path, operation_cancel.clone())
                        .await?;
                    if operation_cancel.is_cancelled() {
                        return Err(AppError::cancelled("The snippet preview was cancelled"));
                    }
                    let preview = commands.preview_snippet_import(&source).await?;
                    Ok(preview)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if !view.finish_snippet_transfer(generation) {
                    return;
                }
                if cancellation.is_cancelled() {
                    view.status = None;
                    cx.notify();
                    return;
                }
                match result {
                    Ok(preview) => {
                        let candidates = preview
                            .candidates
                            .iter()
                            .map(|candidate| SnippetImportCandidateRow {
                                source_index: candidate.source_index,
                                title: candidate.definition.title.clone(),
                                command: candidate.definition.command.clone(),
                                title_conflicts: candidate.title_conflicts,
                                selected: true,
                            })
                            .collect::<Vec<_>>();
                        let selected_source_indices = candidates
                            .iter()
                            .filter(|candidate| candidate.selected)
                            .map(|candidate| candidate.source_index)
                            .collect();
                        let issues = preview
                            .issues
                            .iter()
                            .map(|issue| issue.message.clone())
                            .collect();
                        view.snippet_import_review = Some(SnippetImportReview {
                            candidates,
                            issues,
                            phase: SnippetImportPhase::Reviewing,
                            status: None,
                            preview,
                            selected_source_indices,
                            batch_request: None,
                            batch_id: None,
                        });
                        view.status = None;
                        cx.emit(super::SnippetEditorVisibilityChanged {
                            open: view.snippet_overlay_open(),
                            focus_command_draft: false,
                        });
                    }
                    Err(error) => view.status = Some(crate::locale::static_text(error.public_message()).to_owned()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_snippet_import_result(
        &mut self,
        result: Result<SnippetImportBatchState, AppError>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.snippet_transfer_generation != generation {
            return;
        }
        let mut imported_count = None;
        {
            let Some(review) = self.snippet_import_review.as_mut() else {
                return;
            };
            match result {
                Ok(SnippetImportBatchState::Committed(receipt)) => {
                    review.phase = SnippetImportPhase::Committed;
                    review.batch_request = None;
                    review.batch_id = None;
                    review.preview = SnippetImportPreview::default();
                    review.selected_source_indices.clear();
                    for row in &mut review.candidates {
                        row.selected = false;
                    }
                    review.status = Some(transfer_message(format!(
                        "Imported {} snippets.",
                        receipt.imported_ids.len()
                    )));
                    imported_count = Some(receipt.imported_ids.len());
                }
                Ok(SnippetImportBatchState::NotCommitted) => {
                    review.phase = SnippetImportPhase::NotCommitted;
                    review.status = Some(transfer_message(
                        "The batch was not committed. You can explicitly retry it or change the selection to create a new batch.",
                    ));
                }
                Ok(SnippetImportBatchState::OutcomeUnknown) => {
                    review.phase = SnippetImportPhase::OutcomeUnknown;
                    review.status = Some(transfer_message(
                        "The commit result is unknown. Query this batch; do not resubmit it.",
                    ));
                }
                Err(error) if error.public_code() == PublicErrorCode::OutcomeUnknown => {
                    review.phase = SnippetImportPhase::OutcomeUnknown;
                    review.status = Some(transfer_message(
                        "The commit result is unknown. Query this batch; do not resubmit it.",
                    ));
                }
                Err(error) => {
                    review.phase = SnippetImportPhase::NotCommitted;
                    review.status = Some(crate::locale::static_text(error.public_message()).to_owned());
                }
            }
        }
        if imported_count.is_some() {
            self.snippet_import_review = None;
            self.snippet_catalog_section =
                dustterm_application::commands::SnippetCatalogSection::Mine;
            self.refresh_snippet_page(cx);
            cx.emit(super::SnippetEditorVisibilityChanged {
                open: self.snippet_overlay_open(),
                focus_command_draft: false,
            });
        }
        cx.notify();
    }

    fn begin_snippet_transfer(&mut self) -> (u64, CancellationToken) {
        if let Some(previous) = self.snippet_transfer_cancellation.take() {
            previous.cancel();
        }
        self.snippet_transfer_generation = self.snippet_transfer_generation.wrapping_add(1).max(1);
        let generation = self.snippet_transfer_generation;
        let cancellation = CancellationToken::new();
        self.snippet_transfer_cancellation = Some(cancellation.clone());
        self.snippet_transfer_busy = true;
        (generation, cancellation)
    }

    fn finish_snippet_transfer(&mut self, generation: u64) -> bool {
        if self.snippet_transfer_generation != generation {
            return false;
        }
        self.snippet_transfer_busy = false;
        self.snippet_transfer_cancellation = None;
        true
    }

    fn begin_snippet_manager_operation(&mut self) -> (u64, CancellationToken) {
        if let Some(previous) = self.snippet_manager_cancellation.take() {
            previous.cancel();
        }
        self.snippet_manager_generation = self.snippet_manager_generation.wrapping_add(1).max(1);
        let generation = self.snippet_manager_generation;
        let cancellation = CancellationToken::new();
        self.snippet_manager_cancellation = Some(cancellation.clone());
        (generation, cancellation)
    }

    fn finish_snippet_manager_operation(&mut self, generation: u64) -> bool {
        if self.snippet_manager_generation != generation {
            return false;
        }
        self.snippet_manager_cancellation = None;
        true
    }
}

fn transfer_message(en_us: impl Into<gpui_kit::SharedString>) -> String {
    crate::locale::text(en_us).to_string()
}
