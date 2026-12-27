//! Menus for file lists, trees and empty space, with the target fixed when the menu opens.

use std::sync::Arc;

use gpui_kit::{
    App, Context, Entity, SharedString, Window,
    assets::IconName as AssetIconName,
    component::{
        Icon, IconName,
        menu::{PopupMenu, PopupMenuItem},
    },
};
use dustterm_domain::files::{FileEndpoint, FileEntry, FileEntryKind};

use crate::locale;

use super::{
    FilesPane, TransferTargetSnapshot,
    drag_drop::{
        DropRejection, copy_selection_roots, copy_target_rejection, drop_rejection_message,
    },
    selection::SelectionGesture,
    view_mode::FilesViewMode,
};

#[derive(Clone)]
pub(super) enum FileMenuTarget {
    Background,
    List {
        entry: FileEntry,
        selected: Arc<Vec<FileEntry>>,
        row_selected: bool,
        ordered_names: Arc<Vec<String>>,
    },
    Tree {
        entry: FileEntry,
        selected: Arc<Vec<FileEntry>>,
        row_selected: bool,
    },
}

#[derive(Clone)]
pub(super) struct FileMenuSnapshot {
    pub(super) side: usize,
    pub(super) generation: u64,
    pub(super) directory: FileEndpoint,
    pub(super) show_hidden: bool,
    pub(super) target: FileMenuTarget,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileMenuAction {
    CopyToOther,
    Open,
    OpenInWorkspace,
    Edit,
    Download,
    UploadFiles,
    UploadDirectories,
    NewDirectory,
    Refresh,
    ToggleHidden,
    CopyPath,
    Rename,
    Permissions,
    Delete,
    Separator,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileMenuItem {
    action: FileMenuAction,
    enabled: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CopyUnavailableReason {
    UnsupportedItems,
    Busy,
    SourceUnselected,
    DestinationUnselected,
    DirectoryNotReady,
    UnsafeTarget(DropRejection),
}

impl CopyUnavailableReason {
    fn message(self) -> SharedString {
        match self {
            Self::UnsupportedItems => locale::text("Links and special files cannot be copied"),
            Self::Busy => locale::text("A transfer is being submitted"),
            Self::SourceUnselected => locale::text("Select a source host first"),
            Self::DestinationUnselected => locale::text("Select a host on the opposite side"),
            Self::DirectoryNotReady => locale::text("Directories are not ready; check or refresh"),
            Self::UnsafeTarget(reason) => drop_rejection_message(reason).into(),
        }
    }
}

impl FileMenuSnapshot {
    fn is_multi(&self) -> bool {
        match &self.target {
            FileMenuTarget::Background => false,
            FileMenuTarget::List {
                selected,
                row_selected,
                ..
            }
            | FileMenuTarget::Tree {
                selected,
                row_selected,
                ..
            } => *row_selected && selected.len() > 1,
        }
    }

    fn entries(&self) -> Vec<&FileEntry> {
        match &self.target {
            FileMenuTarget::Background => Vec::new(),
            FileMenuTarget::List {
                entry, selected, ..
            }
            | FileMenuTarget::Tree {
                entry, selected, ..
            } => {
                if self.is_multi() {
                    selected.iter().collect()
                } else {
                    vec![entry]
                }
            }
        }
    }

    fn single_entry(&self) -> Option<&FileEntry> {
        if self.is_multi() {
            return None;
        }
        match &self.target {
            FileMenuTarget::Background => None,
            FileMenuTarget::List { entry, .. } | FileMenuTarget::Tree { entry, .. } => Some(entry),
        }
    }
}

pub(super) fn is_transferable(entry: &FileEntry) -> bool {
    matches!(entry.kind, FileEntryKind::File | FileEntryKind::Directory)
}

fn copy_unavailable_reason(
    pane: &FilesPane,
    snapshot: &FileMenuSnapshot,
) -> Option<CopyUnavailableReason> {
    if !snapshot
        .entries()
        .iter()
        .any(|entry| is_transferable(entry))
    {
        return Some(CopyUnavailableReason::UnsupportedItems);
    }
    if pane.transfer_submission_busy {
        return Some(CopyUnavailableReason::Busy);
    }
    if pane.host_picker.enabled {
        if pane.host_picker.target_unselected[snapshot.side] {
            return Some(CopyUnavailableReason::SourceUnselected);
        }
        if pane.host_picker.target_unselected[1 - snapshot.side] {
            return Some(CopyUnavailableReason::DestinationUnselected);
        }
    }
    if !pane.can_transfer_selected_to_other_side(snapshot.side) {
        return Some(CopyUnavailableReason::DirectoryNotReady);
    }
    copy_target_rejection(
        snapshot.entries(),
        &snapshot.directory,
        &pane.panels[1 - snapshot.side].endpoint,
    )
    .map(CopyUnavailableReason::UnsafeTarget)
}

fn file_menu_items(
    snapshot: &FileMenuSnapshot,
    compact: bool,
    can_copy: bool,
    busy: bool,
) -> Vec<FileMenuItem> {
    use FileMenuAction as Action;

    let item = |action, enabled| FileMenuItem { action, enabled };
    let separator = || item(Action::Separator, true);
    let entries = snapshot.entries();
    let transferable = entries.iter().any(|entry| is_transferable(entry));
    let downloadable = entries.iter().any(|entry| {
        is_transferable(entry) && !matches!(&entry.endpoint, FileEndpoint::Local { .. })
    });
    let mut items = Vec::new();

    if matches!(&snapshot.target, FileMenuTarget::Background) {
        if !matches!(&snapshot.directory, FileEndpoint::Local { .. }) {
            items.push(item(Action::UploadFiles, !busy));
            items.push(item(Action::UploadDirectories, !busy));
        }
        items.push(item(Action::OpenInWorkspace, true));
        items.push(item(Action::NewDirectory, true));
        items.push(separator());
        items.push(item(Action::Refresh, true));
        items.push(item(Action::ToggleHidden, true));
        items.push(item(Action::CopyPath, true));
        return items;
    }

    if !compact {
        items.push(item(Action::CopyToOther, can_copy && transferable && !busy));
    }
    if snapshot.is_multi() {
        items.push(item(Action::Download, downloadable && !busy));
        items.push(separator());
        items.push(item(Action::Refresh, true));
        items.push(item(Action::ToggleHidden, true));
        items.push(separator());
        items.push(item(Action::Delete, true));
        return items;
    }

    let Some(entry) = snapshot.single_entry() else {
        return items;
    };
    if entry.kind == FileEntryKind::Directory {
        items.push(item(Action::Open, true));
        items.push(item(Action::OpenInWorkspace, true));
    } else {
        items.push(item(Action::Edit, entry.kind == FileEntryKind::File));
    }
    items.push(item(Action::Download, downloadable && !busy));
    if entry.kind == FileEntryKind::Directory
        && !matches!(&entry.endpoint, FileEndpoint::Local { .. })
    {
        items.push(item(Action::UploadFiles, !busy));
        items.push(item(Action::UploadDirectories, !busy));
    }
    items.push(separator());
    items.push(item(Action::CopyPath, true));
    items.push(item(Action::Rename, true));
    if matches!(entry.kind, FileEntryKind::File | FileEntryKind::Directory)
        && entry.permissions.is_some()
        && super::permissions::supports_posix_mode_endpoint(&entry.endpoint)
    {
        items.push(item(Action::Permissions, true));
    }
    items.push(separator());
    items.push(item(Action::Delete, true));
    items
}

pub(super) fn build_file_context_menu(
    menu: PopupMenu,
    entity: Entity<FilesPane>,
    mut snapshot: FileMenuSnapshot,
    app: &mut App,
) -> PopupMenu {
    if !matches!(&snapshot.target, FileMenuTarget::Background) {
        let selection = entity.update(app, |pane, cx| {
            if !select_menu_snapshot(pane, &snapshot, cx) {
                return None;
            }
            let selected = pane.selected_entries(snapshot.side);
            let entry = match &snapshot.target {
                FileMenuTarget::List { entry, .. } | FileMenuTarget::Tree { entry, .. } => entry,
                FileMenuTarget::Background => return None,
            };
            selected
                .iter()
                .any(|candidate| {
                    candidate.endpoint == entry.endpoint && candidate.kind == entry.kind
                })
                .then_some(selected)
        });
        let Some(selection) = selection else {
            return crate::ui_popup::context_menu(menu, None).item(
                PopupMenuItem::new(locale::text(
                    "The directory or selection changed. Reopen the menu.",
                ))
                .disabled(true),
            );
        };
        match &mut snapshot.target {
            FileMenuTarget::List {
                selected,
                row_selected,
                ..
            }
            | FileMenuTarget::Tree {
                selected,
                row_selected,
                ..
            } => {
                *selected = Arc::new(selection);
                *row_selected = true;
            }
            FileMenuTarget::Background => {}
        }
    }
    let pane = entity.read(app);
    let target = pane.capture_transfer_target_snapshot(1 - snapshot.side);
    let copy_reason = copy_unavailable_reason(pane, &snapshot);
    let can_copy = copy_reason.is_none() && target.is_some();
    let items = file_menu_items(
        &snapshot,
        pane.compact_layout || pane.file_workspace_layout,
        can_copy,
        pane.transfer_submission_busy,
    );
    let mut menu = crate::ui_popup::context_menu(menu, None);
    for mut spec in items {
        if spec.action == FileMenuAction::Delete && pane.delete_action_busy {
            spec.enabled = false;
        }
        if spec.action == FileMenuAction::Separator {
            menu = menu.separator();
            continue;
        }
        let action_entity = entity.clone();
        let action_snapshot = snapshot.clone();
        let action_target = target.clone();
        let item =
            if spec.action == FileMenuAction::OpenInWorkspace && pane.file_workspace_layout {
                PopupMenuItem::new(locale::text("Open in new tab"))
                    .icon(IconName::FolderOpen)
                    .disabled(!spec.enabled)
            } else {
                render_file_menu_item(spec, &snapshot, &pane.panels[1 - snapshot.side].endpoint)
            }
            .on_click(move |_, window, app| {
                action_entity.update(app, |pane, cx| {
                    dispatch_file_menu_action(
                        pane,
                        &action_snapshot,
                        action_target.as_ref(),
                        spec.action,
                        window,
                        cx,
                    );
                });
            });
        menu = menu.item(item);
        if spec.action == FileMenuAction::CopyToOther
            && !spec.enabled
            && let Some(reason) = copy_reason
        {
            menu = menu.item(PopupMenuItem::label(reason.message()));
        }
    }
    menu
}

fn render_file_menu_item(
    spec: FileMenuItem,
    snapshot: &FileMenuSnapshot,
    destination: &FileEndpoint,
) -> PopupMenuItem {
    use FileMenuAction as Action;

    let entries = snapshot.entries();
    let count = entries.len();
    let transferable = if spec.action == Action::CopyToOther {
        let (roots, included) = copy_selection_roots(
            entries.iter().map(|entry| (**entry).clone()).collect(),
            &snapshot.directory,
            destination,
        );
        included
            + roots
                .iter()
                .filter(|entry| {
                    is_transferable(entry)
                        && copy_target_rejection(
                            std::iter::once(*entry),
                            &snapshot.directory,
                            destination,
                        )
                        .is_none()
                })
                .count()
    } else {
        0
    };
    let downloadable = entries
        .iter()
        .filter(|entry| {
            is_transferable(entry) && !matches!(&entry.endpoint, FileEndpoint::Local { .. })
        })
        .count();
    let directory = snapshot
        .single_entry()
        .is_some_and(|entry| entry.kind == FileEntryKind::Directory);
    let target_side_en = if snapshot.side == 0 { "right" } else { "left" };
    let item = match spec.action {
        Action::CopyToOther => {
            let en = if snapshot.is_multi() && transferable != count {
                format!("Copy {transferable} transferable items to {target_side_en}")
            } else if snapshot.is_multi() {
                format!("Copy {count} selected items to {target_side_en}")
            } else {
                format!("Copy to {target_side_en} panel")
            };
            PopupMenuItem::new(locale::text(en)).icon(if snapshot.side == 0 {
                IconName::ArrowRight
            } else {
                IconName::ArrowLeft
            })
        }
        Action::Open => PopupMenuItem::new(locale::text("Open")).icon(IconName::FolderOpen),
        Action::OpenInWorkspace => {
            PopupMenuItem::new(locale::text("Open in file workspace")).icon(IconName::FolderOpen)
        }
        Action::Edit => PopupMenuItem::new(locale::text("Open in editor"))
            .icon(Icon::new(AssetIconName::FileSearch)),
        Action::Download => {
            let en = if snapshot.is_multi() && downloadable != count {
                format!("Download {downloadable} transferable items")
            } else if snapshot.is_multi() {
                format!("Download {count} selected items")
            } else if directory {
                "Download folder".to_owned()
            } else {
                "Download".to_owned()
            };
            PopupMenuItem::new(locale::text(en)).icon(Icon::new(AssetIconName::Download))
        }
        Action::UploadFiles => PopupMenuItem::new(if directory {
            locale::text("Upload files into this folder")
        } else {
            locale::text("Upload files")
        })
        .icon(Icon::new(AssetIconName::Upload)),
        Action::UploadDirectories => PopupMenuItem::new(if directory {
            locale::text("Upload folders into this folder")
        } else {
            locale::text("Upload folder")
        })
        .icon(Icon::new(AssetIconName::FolderPlus)),
        Action::NewDirectory => PopupMenuItem::new(locale::text("New folder"))
            .icon(Icon::new(AssetIconName::FolderPlus)),
        Action::Refresh => {
            PopupMenuItem::new(locale::text("Refresh directory")).icon(IconName::RefreshCw)
        }
        Action::ToggleHidden => PopupMenuItem::new(if snapshot.show_hidden {
            locale::text("Hide hidden files")
        } else {
            locale::text("Show hidden files")
        })
        .icon(if snapshot.show_hidden {
            IconName::EyeOff
        } else {
            IconName::Eye
        })
        .checked(snapshot.show_hidden),
        Action::CopyPath => PopupMenuItem::new(if snapshot.single_entry().is_some() {
            locale::text("Copy path")
        } else {
            locale::text("Copy current path")
        })
        .icon(IconName::Copy),
        Action::Rename => {
            PopupMenuItem::new(locale::text("Rename")).icon(Icon::new(AssetIconName::Pencil))
        }
        Action::Permissions => PopupMenuItem::new(locale::text("Change permissions"))
            .icon(Icon::new(AssetIconName::Pencil)),
        Action::Delete => {
            let en = if snapshot.is_multi() {
                format!("Delete {count} selected items")
            } else if directory {
                "Delete folder".to_owned()
            } else {
                "Delete".to_owned()
            };
            PopupMenuItem::new(locale::text(en))
                .danger()
                .icon(Icon::new(AssetIconName::Trash))
        }
        Action::Separator => return PopupMenuItem::separator(),
    };
    item.disabled(!spec.enabled)
}

fn dispatch_file_menu_action(
    pane: &mut FilesPane,
    snapshot: &FileMenuSnapshot,
    target: Option<&TransferTargetSnapshot>,
    action: FileMenuAction,
    window: &mut Window,
    cx: &mut Context<FilesPane>,
) {
    use FileMenuAction as Action;

    if (action == Action::CopyToOther && pane.transfer_submission_busy)
        || (action == Action::Delete && pane.delete_action_busy)
    {
        return;
    }
    if !pane.browser_action_snapshot_is_current(
        snapshot.side,
        snapshot.generation,
        &snapshot.directory,
    ) {
        pane.status =
            Some(locale::text("The source directory changed. Reopen the menu.").to_string());
        cx.notify();
        return;
    }
    match action {
        Action::Refresh => {
            pane.refresh_panel(snapshot.side, cx);
            return;
        }
        Action::ToggleHidden => {
            pane.toggle_hidden_files(cx);
            return;
        }
        Action::Separator => return,
        _ => {}
    }
    if !select_menu_snapshot(pane, snapshot, cx) {
        return;
    }
    let entry = snapshot.single_entry();
    match action {
        Action::CopyToOther => {
            if !pane.can_transfer_selected_to_other_side(snapshot.side)
                || !target.is_some_and(|target| pane.transfer_target_is_current(target))
            {
                pane.status = Some(
                    locale::text("The destination changed or is not ready. Reopen the menu.")
                        .to_string(),
                );
                cx.notify();
                return;
            }
            pane.transfer_selected(cx);
        }
        Action::Open => {
            if let Some(entry) = entry {
                pane.open_entry(snapshot.side, entry.clone(), cx);
            }
        }
        Action::OpenInWorkspace => pane.request_open_directory_in_workspace(
            entry
                .map(|entry| entry.endpoint.clone())
                .unwrap_or_else(|| snapshot.directory.clone()),
            cx,
        ),
        Action::Edit => {
            if let Some(entry) = entry {
                pane.request_open_file(entry.endpoint.clone(), cx);
            }
        }
        Action::Download => pane.prompt_download(cx),
        Action::UploadFiles => pane.prompt_upload_files_to(
            entry
                .map(|entry| entry.endpoint.clone())
                .unwrap_or_else(|| snapshot.directory.clone()),
            cx,
        ),
        Action::UploadDirectories => pane.prompt_upload_directories_to(
            entry
                .map(|entry| entry.endpoint.clone())
                .unwrap_or_else(|| snapshot.directory.clone()),
            cx,
        ),
        Action::NewDirectory => pane.prepare_create_directory(window, cx),
        Action::CopyPath => pane.copy_path_to_clipboard(
            entry
                .map(|entry| &entry.endpoint)
                .unwrap_or(&snapshot.directory),
            cx,
        ),
        Action::Rename => pane.prepare_rename(window, cx),
        Action::Permissions => pane.prepare_permissions(snapshot.side, window, cx),
        Action::Delete => pane.delete_selected(cx),
        Action::Refresh | Action::ToggleHidden | Action::Separator => {}
    }
}

fn select_menu_snapshot(
    pane: &mut FilesPane,
    snapshot: &FileMenuSnapshot,
    cx: &mut Context<FilesPane>,
) -> bool {
    if pane.show_hidden_files != snapshot.show_hidden {
        return false;
    }
    match &snapshot.target {
        FileMenuTarget::Background => {
            pane.activate_side(snapshot.side, cx);
            true
        }
        FileMenuTarget::List {
            entry,
            selected,
            ordered_names,
            ..
        } => {
            if pane.view_mode == FilesViewMode::Tree
                || !pane.panels[snapshot.side]
                    .listing
                    .as_ref()
                    .is_some_and(|listing| {
                        listing.entries.iter().any(|current| {
                            current.endpoint == entry.endpoint && current.kind == entry.kind
                        })
                    })
                || !select_context_selection(
                    pane,
                    snapshot.side,
                    selected,
                    snapshot.generation,
                    &snapshot.directory,
                    cx,
                )
            {
                return false;
            }
            select_context_entry(
                pane,
                snapshot.side,
                entry.clone(),
                ordered_names,
                snapshot.generation,
                &snapshot.directory,
                cx,
            )
        }
        FileMenuTarget::Tree {
            entry, selected, ..
        } => {
            if pane.view_mode != FilesViewMode::Tree
                || !pane.panels[snapshot.side]
                    .tree
                    .visible_endpoints(snapshot.show_hidden)
                    .contains(&entry.endpoint)
                || !pane.panels[snapshot.side]
                    .tree
                    .entry(&entry.endpoint)
                    .is_some_and(|current| current.kind == entry.kind)
                || !select_tree_selection(
                    pane,
                    snapshot.side,
                    selected,
                    snapshot.generation,
                    &snapshot.directory,
                    snapshot.show_hidden,
                    cx,
                )
            {
                return false;
            }
            select_tree_row(
                pane,
                snapshot.side,
                entry,
                snapshot.generation,
                &snapshot.directory,
                cx,
            )
        }
    }
}

pub(super) fn select_context_entry(
    pane: &mut FilesPane,
    side: usize,
    entry: FileEntry,
    ordered_names: &[String],
    generation: u64,
    directory: &FileEndpoint,
    cx: &mut Context<FilesPane>,
) -> bool {
    if !pane.browser_action_snapshot_is_current(side, generation, directory) {
        return false;
    }
    let already_selected = pane
        .panels
        .get(side)
        .is_some_and(|panel| panel.selection.contains(&entry.name));
    pane.activate_side(side, cx);
    if !already_selected {
        pane.select_entry(side, entry, SelectionGesture::Replace, ordered_names, cx);
    }
    true
}

pub(super) fn select_context_selection(
    pane: &mut FilesPane,
    side: usize,
    expected: &[FileEntry],
    generation: u64,
    directory: &FileEndpoint,
    cx: &mut Context<FilesPane>,
) -> bool {
    if !pane.browser_action_snapshot_is_current(side, generation, directory) {
        return false;
    }
    let current = pane.selected_entries(side);
    if !same_selection(&current, expected) {
        report_selection_changed(pane, cx);
        return false;
    }
    pane.activate_side(side, cx);
    true
}

pub(super) fn select_tree_row(
    pane: &mut FilesPane,
    side: usize,
    entry: &FileEntry,
    generation: u64,
    directory: &FileEndpoint,
    cx: &mut Context<FilesPane>,
) -> bool {
    if !pane.browser_action_snapshot_is_current(side, generation, directory) {
        return false;
    }
    pane.activate_side(side, cx);
    if !pane.panels[side].tree.is_selected(&entry.endpoint) {
        pane.select_tree_entry(side, entry.endpoint.clone(), SelectionGesture::Replace, cx);
    }
    true
}

pub(super) fn select_tree_selection(
    pane: &mut FilesPane,
    side: usize,
    expected: &[FileEntry],
    generation: u64,
    directory: &FileEndpoint,
    show_hidden: bool,
    cx: &mut Context<FilesPane>,
) -> bool {
    if !pane.browser_action_snapshot_is_current(side, generation, directory) {
        return false;
    }
    let current = pane.panels[side].tree.selected_entries(show_hidden);
    if !same_selection(&current, expected) {
        report_selection_changed(pane, cx);
        return false;
    }
    pane.activate_side(side, cx);
    true
}

fn same_selection(current: &[FileEntry], expected: &[FileEntry]) -> bool {
    current.len() == expected.len()
        && current
            .iter()
            .zip(expected)
            .all(|(left, right)| left.endpoint == right.endpoint && left.kind == right.kind)
}

fn report_selection_changed(pane: &mut FilesPane, cx: &mut Context<FilesPane>) {
    pane.status =
        Some(locale::text("The context menu selection changed. Open the menu again.").to_string());
    cx.notify();
}

#[cfg(test)]
#[path = "../../../tests/unit/files_menu_policy.rs"]
mod tests;
