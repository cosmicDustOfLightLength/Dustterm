//! Drag and drop between the file panel and the system file manager.

use std::{collections::HashSet, sync::Arc};

use gpui_kit::{
    Context, InteractiveElement as _, IntoElement, ParentElement, Pixels, Point, Render, Styled,
    Window, div,
};
use dustterm_domain::files::{
    ConflictPolicy, FileEndpoint, FileEntry, FileEntryKind, TransferKind, TransferRequest,
};

use crate::{locale, theme::ThemeTokens};

mod external;
#[cfg(windows)]
mod native_drag;

use super::{
    BatchEnqueueLabels, FilesPane, TransferBatchPlan, TransferEnqueueItem, child_endpoint,
    endpoint_name, parent_endpoint, valid_item_name,
};

#[derive(Clone)]
pub(super) struct FileTransferDrag {
    source_pane_id: u64,
    pub(super) source_side: usize,
    source_directory: FileEndpoint,
    source_generation: u64,
    entries: DraggedEntries,
    included_descendants: usize,
    tree_selection: Option<Arc<Vec<FileEntry>>>,
}

#[derive(Clone)]
enum DraggedEntries {
    Selection(Arc<Vec<FileEntry>>),
    Single(FileEntry),
}

impl FileTransferDrag {
    pub(super) fn new(
        source_pane_id: u64,
        source_side: usize,
        source_directory: FileEndpoint,
        source_generation: u64,
        entries: Arc<Vec<FileEntry>>,
        included_descendants: usize,
    ) -> Self {
        Self {
            source_pane_id,
            source_side,
            source_directory,
            source_generation,
            entries: DraggedEntries::Selection(entries),
            included_descendants,
            tree_selection: None,
        }
    }

    pub(super) fn single(
        source_pane_id: u64,
        source_side: usize,
        source_directory: FileEndpoint,
        source_generation: u64,
        entry: FileEntry,
    ) -> Self {
        Self {
            source_pane_id,
            source_side,
            source_directory,
            source_generation,
            entries: DraggedEntries::Single(entry),
            included_descendants: 0,
            tree_selection: None,
        }
    }

    fn entries(&self) -> &[FileEntry] {
        match &self.entries {
            DraggedEntries::Selection(entries) => entries.as_slice(),
            DraggedEntries::Single(entry) => std::slice::from_ref(entry),
        }
    }

    pub(super) fn with_tree_selection(mut self, entries: Arc<Vec<FileEntry>>) -> Self {
        self.tree_selection = Some(entries);
        self
    }

    fn copy_entries(&self) -> &[FileEntry] {
        self.tree_selection
            .as_deref()
            .map_or_else(|| self.entries(), |entries| entries.as_slice())
    }
    pub(super) fn selected_count(&self) -> usize {
        self.entries().len() + self.included_descendants
    }
}

pub(super) struct FileDragPreview {
    label: String,
    theme: ThemeTokens,
    cursor_offset: Point<Pixels>,
}

impl FileDragPreview {
    pub(super) fn new(count: usize, cursor_offset: Point<Pixels>, theme: ThemeTokens) -> Self {
        Self {
            label: format!(
                "{count} {}",
                locale::text(if count == 1 { "item" } else { "items" })
            ),
            theme,
            cursor_offset,
        }
    }
}

impl Render for FileDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child(
            div()
                .relative()
                .left(self.cursor_offset.x)
                .top(self.cursor_offset.y)
                .debug_selector(|| "files-drag-preview".into())
                .ml_3()
                .mt_3()
                .px_3()
                .py_2()
                .rounded_md()
                .border_1()
                .border_color(self.theme.border)
                .bg(self.theme.secondary)
                .text_color(self.theme.foreground)
                .text_size(self.theme.text_sm)
                .child(self.label.clone()),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DropRejection {
    UnsupportedKind,
    InvalidName,
    SourceOutsideSnapshot,
    SameParent,
    SameObject,
    TargetInsideSourceDirectory,
    InvalidDestination,
}

struct InternalDropPlan {
    items: Vec<(String, TransferRequest)>,
    issues: Vec<String>,
    included_descendants: usize,
}

#[derive(Clone, Copy)]
pub(super) struct DropDirectorySnapshot<'a> {
    pub(super) endpoint: &'a FileEndpoint,
    pub(super) generation: u64,
    pub(super) loading: bool,
    pub(super) listing_directory: Option<&'a FileEndpoint>,
}

pub(super) fn external_paths_drop_is_allowed(
    destination: &FileEndpoint,
    directory_ready: bool,
    busy: bool,
    has_paths: bool,
) -> bool {
    directory_ready && !busy && has_paths && !matches!(destination, FileEndpoint::Local { .. })
}

fn validate_drop_entry(
    entry: &FileEntry,
    source_directory: &FileEndpoint,
    destination_directory: &FileEndpoint,
) -> Result<(String, TransferKind), DropRejection> {
    let kind = match entry.kind {
        FileEntryKind::File => TransferKind::File,
        FileEntryKind::Directory => TransferKind::Directory,
        FileEntryKind::Symlink | FileEntryKind::Other => {
            return Err(DropRejection::UnsupportedKind);
        }
    };
    let name = endpoint_name(&entry.endpoint).ok_or(DropRejection::InvalidName)?;
    if !valid_item_name(&name) || name != entry.name {
        return Err(DropRejection::InvalidName);
    }
    if !entry.endpoint.same_filesystem(source_directory)
        || !endpoint_is_same_or_descendant(&entry.endpoint, source_directory)
    {
        return Err(DropRejection::SourceOutsideSnapshot);
    }
    if parent_endpoint(&entry.endpoint).as_ref() == Some(destination_directory) {
        return Err(DropRejection::SameParent);
    }
    let destination =
        child_endpoint(destination_directory, &name).ok_or(DropRejection::InvalidDestination)?;
    if entry.endpoint.same_object(&destination) {
        return Err(DropRejection::SameObject);
    }
    if kind == TransferKind::Directory
        && endpoint_is_same_or_descendant(destination_directory, &entry.endpoint)
    {
        return Err(DropRejection::TargetInsideSourceDirectory);
    }
    Ok((name, kind))
}

pub(super) fn copy_target_rejection<'a>(
    entries: impl IntoIterator<Item = &'a FileEntry>,
    source_directory: &FileEndpoint,
    destination_directory: &FileEndpoint,
) -> Option<DropRejection> {
    let mut rejection = None;
    for entry in entries {
        match validate_drop_entry(entry, source_directory, destination_directory) {
            Ok(_) => return None,
            Err(reason) if reason != DropRejection::UnsupportedKind && rejection.is_none() => {
                rejection = Some(reason);
            }
            Err(_) => {}
        }
    }
    rejection
}

pub(super) fn copy_selection_roots(
    entries: Vec<FileEntry>,
    source_directory: &FileEndpoint,
    destination_directory: &FileEndpoint,
) -> (Vec<FileEntry>, usize) {
    let safe_directories = entries
        .iter()
        .filter(|entry| {
            entry.kind == FileEntryKind::Directory
                && validate_drop_entry(entry, source_directory, destination_directory).is_ok()
        })
        .map(|entry| entry.endpoint.clone())
        .collect::<HashSet<_>>();
    let total = entries.len();
    let roots = entries
        .into_iter()
        .filter(|entry| {
            let mut parent = parent_endpoint(&entry.endpoint);
            while let Some(endpoint) = parent {
                if safe_directories.contains(&endpoint) {
                    return false;
                }
                parent = parent_endpoint(&endpoint).filter(|next| next != &endpoint);
            }
            true
        })
        .collect::<Vec<_>>();
    let included_descendants = total - roots.len();
    (roots, included_descendants)
}

fn endpoint_is_same_or_descendant(candidate: &FileEndpoint, ancestor: &FileEndpoint) -> bool {
    if !candidate.same_filesystem(ancestor) {
        return false;
    }
    if candidate == ancestor {
        return true;
    }

    let mut current = candidate.clone();
    while let Some(parent) = parent_endpoint(&current) {
        if &parent == ancestor {
            return true;
        }
        if parent == current {
            break;
        }
        current = parent;
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(super) fn internal_drop_is_allowed(
    drag: &FileTransferDrag,
    current_pane_id: u64,
    current_source_side: usize,
    current_source: DropDirectorySnapshot<'_>,
    destination_side: usize,
    destination_directory: &FileEndpoint,
    destination_ready: bool,
    busy: bool,
) -> bool {
    if busy
        || !destination_ready
        || drag.source_pane_id != current_pane_id
        || drag.source_side != current_source_side
        || !drop_directory_is_current(
            &drag.source_directory,
            drag.source_generation,
            current_source,
        )
        || drag.source_side == destination_side
        || drag.copy_entries().is_empty()
    {
        return false;
    }

    drag.copy_entries().iter().any(|entry| {
        validate_drop_entry(entry, &drag.source_directory, destination_directory).is_ok()
    })
}

fn plan_internal_drop(
    drag: &FileTransferDrag,
    destination_directory: &FileEndpoint,
    conflict_policy: ConflictPolicy,
) -> InternalDropPlan {
    let (selected, included_descendants) = if drag.tree_selection.is_some() {
        copy_selection_roots(
            drag.copy_entries().to_vec(),
            &drag.source_directory,
            destination_directory,
        )
    } else {
        (drag.entries().to_vec(), drag.included_descendants)
    };
    let (items, issues) = plan_copy_entries(
        &selected,
        &drag.source_directory,
        destination_directory,
        conflict_policy,
    );
    InternalDropPlan {
        items,
        issues,
        included_descendants,
    }
}

pub(super) fn plan_copy_entries(
    entries: &[FileEntry],
    source_directory: &FileEndpoint,
    destination_directory: &FileEndpoint,
    conflict_policy: ConflictPolicy,
) -> (Vec<(String, TransferRequest)>, Vec<String>) {
    let mut plan = InternalDropPlan {
        items: Vec::with_capacity(entries.len()),
        issues: Vec::new(),
        included_descendants: 0,
    };
    for entry in entries {
        let (name, kind) = match validate_drop_entry(entry, source_directory, destination_directory)
        {
            Ok(candidate) => candidate,
            Err(rejection) => {
                plan.issues.push(format!(
                    "{}: {}",
                    entry.name,
                    drop_rejection_message(rejection)
                ));
                continue;
            }
        };
        let Some(destination) = child_endpoint(destination_directory, &name) else {
            plan.issues.push(format!(
                "{}: {}",
                name,
                locale::text("The destination does not support this name.")
            ));
            continue;
        };
        plan.items.push((
            name,
            TransferRequest {
                source: entry.endpoint.clone(),
                destination,
                kind,
                conflict_policy,
                idle_timeout_seconds: None,
            },
        ));
    }
    (plan.items, plan.issues)
}

fn drop_directory_is_current(
    expected_endpoint: &FileEndpoint,
    expected_generation: u64,
    current: DropDirectorySnapshot<'_>,
) -> bool {
    current.endpoint == expected_endpoint
        && current.generation == expected_generation
        && !current.loading
        && current.listing_directory == Some(expected_endpoint)
}

fn drop_targets_are_current(
    pane: &FilesPane,
    pane_id: u64,
    drag: &FileTransferDrag,
    destination_side: usize,
    destination_directory: &FileEndpoint,
    destination_generation: u64,
) -> bool {
    if drag.source_pane_id != pane_id
        || drag.source_side == destination_side
        || drag.source_side >= pane.panels.len()
        || destination_side >= pane.panels.len()
    {
        return false;
    }
    let source = &pane.panels[drag.source_side];
    let destination = &pane.panels[destination_side];
    !pane.transfer_submission_busy
        && drop_directory_is_current(
            &drag.source_directory,
            drag.source_generation,
            DropDirectorySnapshot {
                endpoint: &source.endpoint,
                generation: source.generation,
                loading: source.loading,
                listing_directory: source.listing.as_ref().map(|listing| &listing.directory),
            },
        )
        && drop_directory_is_current(
            destination_directory,
            destination_generation,
            DropDirectorySnapshot {
                endpoint: &destination.endpoint,
                generation: destination.generation,
                loading: destination.loading,
                listing_directory: destination
                    .listing
                    .as_ref()
                    .map(|listing| &listing.directory),
            },
        )
}

impl FilesPane {
    pub(super) fn handle_internal_file_drop(
        &mut self,
        drag: FileTransferDrag,
        destination_side: usize,
        destination_directory: FileEndpoint,
        destination_generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.transfer_submission_busy {
            let _ = self.begin_transfer_submission(cx);
            return;
        }
        if !drop_targets_are_current(
            self,
            cx.entity_id().as_u64(),
            &drag,
            destination_side,
            &destination_directory,
            destination_generation,
        ) {
            self.status = Some(
                locale::text("A source or target directory changed. Refresh it and drop again.")
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let Some(target) = self.capture_transfer_target_snapshot(destination_side) else {
            self.status = Some(
                locale::text("The destination folder is not ready. Refresh it and drop again.")
                    .to_string(),
            );
            cx.notify();
            return;
        };

        let InternalDropPlan {
            items,
            issues,
            included_descendants,
        } = plan_internal_drop(&drag, &destination_directory, self.queue.conflict_policy);
        let items = items
            .into_iter()
            .map(|(name, request)| TransferEnqueueItem {
                name,
                external_target_lease: self.external_target_lease_for_request(&request),
                request,
            })
            .collect::<Vec<_>>();

        if items.is_empty() {
            self.status = Some(format!(
                "{} {}",
                locale::text("No transfer was queued:"),
                issues.join("; ")
            ));
            cx.notify();
            return;
        }

        self.enqueue_transfer_batch(
            TransferBatchPlan {
                items,
                total: drag.selected_count(),
                included_by_selected_directories: included_descendants,
                issues,
                labels: BatchEnqueueLabels {
                    action_en: "Dropped copy tasks queued",
                },
                target,
            },
            cx,
        );
    }
}

pub(super) fn drop_rejection_message(rejection: DropRejection) -> String {
    locale::text(match rejection {
        DropRejection::UnsupportedKind => "symbolic links and special files are not transferred.",
        DropRejection::InvalidName => "the name cannot be represented safely.",
        DropRejection::SourceOutsideSnapshot => {
            "the item no longer belongs to the source directory."
        }
        DropRejection::SameParent => "source and target are the same directory.",
        DropRejection::SameObject => "source and target identify the same item.",
        DropRejection::TargetInsideSourceDirectory => {
            "a directory cannot be copied into itself or a descendant."
        }
        DropRejection::InvalidDestination => "the destination does not support this name.",
    })
    .to_string()
}

pub(super) fn external_drop_directory_ready(
    endpoint: &FileEndpoint,
    listing_directory: Option<&FileEndpoint>,
    loading: bool,
) -> bool {
    !loading && listing_directory == Some(endpoint)
}

#[cfg(test)]
#[path = "../../../tests/unit/files_drag_drop.rs"]
mod drag_drop_tests;
