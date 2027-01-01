//! Path bar, toolbar and lists of the two-pane file view.

use chrono::{DateTime, Datelike, Local, Utc};
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, ExternalPaths, InteractiveElement as _, IntoElement,
    KeyDownEvent, Pixels, SharedString, StatefulInteractiveElement as _, Window,
    base::v_virtual_list,
    canvas,
    component::{
        ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
        input::{Enter, Escape, Input, InputGroup, InputGroupAddon, InputGroupText},
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px, relative, size,
};
use dustterm_application::{AppError, AppResult};
use dustterm_domain::files::{ConflictPolicy, FileEndpoint, FileEntry, FileEntryKind, RemotePath};
use std::{cmp::Ordering, path::PathBuf, rc::Rc, sync::Arc};

use crate::{locale, theme::ThemeTokens};
use gpui_kit::assets::IconName as AssetIconName;

use super::super::context_menu::{FileMenuSnapshot, FileMenuTarget, build_file_context_menu};
#[cfg(test)]
use super::super::context_menu::{select_context_entry, select_context_selection};
use super::super::drag_drop::{
    DropDirectorySnapshot, DropRejection, FileDragPreview, FileTransferDrag, copy_target_rejection,
    drop_rejection_message, external_drop_directory_ready, external_paths_drop_is_allowed,
    internal_drop_is_allowed,
};
use super::super::{FileListNavigation, FileSort, FileSortColumn};
use super::{FilesPane, asset_icon_button, icon_button};

#[derive(Clone, Copy)]
struct FileActionsView<'a> {
    side: usize,
    copy_target_available: bool,
    copy_target_rejection: Option<DropRejection>,
    transfer_submission_busy: bool,
    loading: bool,
    conflict_policy: ConflictPolicy,
    delete_confirmation: bool,
    delete_action_busy: bool,
    endpoint: &'a FileEndpoint,
    selected: Option<&'a FileEntry>,
    selected_count: usize,
    has_transferable_selection: bool,
    has_remote_selection: bool,
    visible_count: usize,
    total_entry_count: usize,
    file_count: usize,
    directory_count: usize,
    entry_filter: super::super::view_mode::FileEntryFilter,
    compact_layout: bool,
    show_hidden_files: bool,
    view_mode: super::super::view_mode::FilesViewMode,
}

struct FileEntryRowView {
    source_directory: FileEndpoint,
    source_generation: u64,
    selected_drag_entries: Arc<Vec<FileEntry>>,
    side: usize,
    index: usize,
    entry: FileEntry,
    selected: bool,
    keyboard_active: bool,
    ordered_names: Arc<Vec<String>>,
    columns: FileTableColumns,
    compact_layout: bool,
    row_height: f32,
    show_hidden_files: bool,
    theme: ThemeTokens,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileTableColumns {
    size: bool,
    modified: bool,
    permissions: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileBrowserLayout {
    columns: FileTableColumns,
}

struct FilePathBarView<'a> {
    endpoint: &'a FileEndpoint,
    path_input: &'a gpui_kit::Entity<gpui_kit::component::input::InputState>,
    side: usize,
    compact_layout: bool,
    show_scheme: bool,
    show_terminal_follow: bool,
    bookmarks: Vec<super::super::FileBookmark>,
    bookmarks_loading: bool,
    bookmark_error: Option<String>,
    current_path_bookmarkable: bool,
    current_path_is_bookmarked: bool,
    follow_terminal_directory: bool,
    theme: ThemeTokens,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BookmarkMenuState<'a> {
    Loading,
    Error(&'a str),
    Empty,
    Items(&'a [super::super::FileBookmark]),
}

fn bookmark_menu_state<'a>(
    loading: bool,
    error: Option<&'a str>,
    bookmarks: &'a [super::super::FileBookmark],
) -> BookmarkMenuState<'a> {
    if loading {
        BookmarkMenuState::Loading
    } else if let Some(error) = error {
        BookmarkMenuState::Error(error)
    } else if bookmarks.is_empty() {
        BookmarkMenuState::Empty
    } else {
        BookmarkMenuState::Items(bookmarks)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FileBrowserToolbarRow {
    Path,
    Actions,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FileBrowserToolbarProjection {
    rows: [FileBrowserToolbarRow; 2],
    show_terminal_follow: bool,
}

impl FileBrowserToolbarProjection {
    fn for_endpoint(compact_layout: bool, endpoint: &FileEndpoint) -> Self {
        Self {
            rows: [FileBrowserToolbarRow::Path, FileBrowserToolbarRow::Actions],
            show_terminal_follow: compact_layout && matches!(endpoint, FileEndpoint::Remote { .. }),
        }
    }
}

struct SortableHeadingView {
    side: usize,
    column: FileSortColumn,
    label: gpui_kit::SharedString,
    sort: FileSort,
    width: Option<Pixels>,
    right_aligned: bool,
    theme: ThemeTokens,
}

impl FileTableColumns {
    fn for_width(width: Pixels) -> Self {
        Self {
            size: width >= px(400.),
            modified: width >= px(320.),
            permissions: width >= px(540.),
        }
    }
}

impl FileBrowserLayout {
    fn for_width(width: Pixels) -> Self {
        Self {
            columns: FileTableColumns::for_width(width),
        }
    }
}

fn toolbar_button_size(theme: ThemeTokens) -> Pixels {
    theme.metrics.icon_size + theme.metrics.gap
}

fn entry_checkbox_width(theme: ThemeTokens) -> Pixels {
    theme.metrics.icon_size * (18. / 16.)
}

fn toolbar_icon_button(button: Button, disabled: bool) -> Button {
    button.ghost().when(disabled, |button| button.opacity(0.45))
}

fn render_file_more_menu(
    view: FileActionsView<'_>,
    theme: ThemeTokens,
    cx: &mut Context<FilesPane>,
) -> AnyElement {
    use super::super::view_mode::{FileEntryFilter, FilesViewMode};

    let FileActionsView {
        side,
        view_mode,
        conflict_policy,
        selected,
        selected_count,
        entry_filter,
        total_entry_count,
        file_count,
        directory_count,
        delete_confirmation,
        delete_action_busy,
        endpoint,
        has_remote_selection,
        transfer_submission_busy,
        compact_layout,
        ..
    } = view;
    let has_file =
        selected_count == 1 && selected.is_some_and(|entry| entry.kind == FileEntryKind::File);
    let has_selection = selected_count > 0;
    let can_upload = !matches!(endpoint, FileEndpoint::Local { .. });
    let entity = cx.entity().clone();
    let policies = [
        (
            ConflictPolicy::Rename,
            locale::text("Rename conflicts (default)"),
        ),
        (ConflictPolicy::Skip, locale::text("Skip conflicts")),
        (
            ConflictPolicy::Overwrite,
            locale::text("Overwrite files; merge folders"),
        ),
    ];
    let button_size = toolbar_button_size(theme);
    toolbar_icon_button(
        Button::new(format!("files-more-menu-{side}")).compact(),
        false,
    )
    .size(button_size)
    .flex_shrink_0()
    .debug_selector(move || format!("rr-files-more-menu-{side}"))
    .icon(IconName::Ellipsis)
    .tooltip(locale::text("More file actions"))
    .accessibility_label(locale::text("More file actions"))
    .dropdown_menu_with_anchor(
        gpui_kit::Anchor::TopRight,
        move |mut menu, window, menu_cx| {
            menu = crate::ui_popup::dropdown_menu(menu);
            let mut has_leading_section = false;
            if view_mode != FilesViewMode::Tree {
                let filter_name = match entry_filter {
                    FileEntryFilter::All => locale::text("All"),
                    FileEntryFilter::Files => locale::text("Files"),
                    FileEntryFilter::Directories => locale::text("Folders"),
                };
                let filter_label = locale::text(format!("File type: {filter_name}"));
                let filter_entity = entity.clone();
                menu = menu.submenu(filter_label, window, menu_cx, move |menu, _, _| {
                    let mut menu = crate::ui_popup::dropdown_menu(menu);
                    for (filter, label) in [
                        (
                            FileEntryFilter::All,
                            locale::text(format!("All {total_entry_count}")),
                        ),
                        (
                            FileEntryFilter::Files,
                            locale::text(format!("Files {file_count}")),
                        ),
                        (
                            FileEntryFilter::Directories,
                            locale::text(format!("Folders {directory_count}")),
                        ),
                    ] {
                        let filter_entity = filter_entity.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .checked(entry_filter == filter)
                                .on_click(move |_, _, app| {
                                    filter_entity.update(app, |pane, cx| {
                                        pane.set_file_entry_filter(side, filter, cx)
                                    });
                                }),
                        );
                    }
                    menu
                });
                has_leading_section = true;
            }
            if !compact_layout {
                if has_leading_section {
                    menu = menu.separator();
                }
                let action = entity.clone();
                menu = menu.item(
                    PopupMenuItem::new(if delete_action_busy {
                        locale::text("Deleting…")
                    } else if delete_confirmation {
                        locale::text("Confirm deletion")
                    } else {
                        locale::text("Delete selected items")
                    })
                    .danger()
                    .icon(Icon::new(AssetIconName::Trash))
                    .disabled(delete_action_busy || !has_selection)
                    .on_click(move |_, _, app| {
                        action.update(app, |pane, cx| {
                            pane.activate_side(side, cx);
                            pane.delete_selected(cx);
                        })
                    }),
                );
                if can_upload {
                    let action = entity.clone();
                    menu = menu.item(
                        PopupMenuItem::new(locale::text("Download selected items"))
                            .icon(Icon::new(AssetIconName::Download))
                            .disabled(transfer_submission_busy || !has_remote_selection)
                            .on_click(move |_, _, app| {
                                action.update(app, |pane, cx| {
                                    pane.activate_side(side, cx);
                                    pane.prompt_download(cx);
                                })
                            }),
                    );
                }
                has_leading_section = true;
            }
            if has_leading_section {
                menu = menu.item(PopupMenuItem::separator());
            }
            menu = menu.item(
                PopupMenuItem::label(locale::text("Default conflict policy (new transfers)"))
                    .disabled(true),
            );
            for (policy, label) in &policies {
                let policy = *policy;
                let entity = entity.clone();
                menu = menu.item(
                    PopupMenuItem::new(label.clone())
                        .checked(conflict_policy == policy)
                        .on_click(move |_, _, app| {
                            entity.update(app, |pane, cx| pane.set_conflict_policy(policy, cx));
                        }),
                );
            }
            let open_entity = entity.clone();
            menu = menu.item(PopupMenuItem::separator()).item(
                PopupMenuItem::new(locale::text("Open in editor"))
                    .icon(IconName::FileText)
                    .disabled(!has_file)
                    .on_click(move |_, _, app| {
                        open_entity.update(app, |pane, cx| {
                            pane.activate_side(side, cx);
                            if let Some(entry) = pane.panels[side].selected.as_ref()
                                && entry.kind == FileEntryKind::File
                            {
                                let endpoint = entry.endpoint.clone();
                                pane.request_open_file(endpoint, cx);
                            }
                        });
                    }),
            );
            menu
        },
    )
    .into_any_element()
}

pub(super) fn render_browser(
    pane: &mut FilesPane,
    side: usize,
    data_opacity: f32,
    window: &mut Window,
    theme: ThemeTokens,
    cx: &mut Context<FilesPane>,
) -> impl IntoElement {
    let path_input = pane.ensure_path_input(side, window, cx);
    let shared_host_picker = pane.host_picker.enabled && !pane.compact_layout;
    let host_picker_header = shared_host_picker
        .then(|| super::host_picker::render_selector_header(pane, side, theme, window, cx));
    let layout_state = window.use_keyed_state(
        format!("files-browser-layout-{}-{side}", cx.entity_id().as_u64()),
        cx,
        |_, _| FileBrowserLayout::for_width(px(0.)),
    );
    let layout = *layout_state.read(cx);
    let columns = layout.columns;
    let column_measurement = canvas(
        move |bounds, _, cx| {
            let measured = FileBrowserLayout::for_width(bounds.size.width);
            if *layout_state.read(cx) == measured {
                return;
            }
            cx.defer(move |cx| {
                layout_state.update(cx, |layout, cx| {
                    if *layout != measured {
                        *layout = measured;
                        cx.notify();
                    }
                });
            });
        },
        |_, (), _, _| {},
    )
    .absolute()
    .inset_0();
    let selected_entries = pane.selected_entries(side);
    let selected_count = selected_entries.len();
    let has_transferable_selection = selected_entries
        .iter()
        .any(super::super::context_menu::is_transferable);
    let has_remote_selection = selected_entries.iter().any(|entry| {
        !matches!(&entry.endpoint, FileEndpoint::Local { .. })
            && super::super::context_menu::is_transferable(entry)
    });
    let panel = &pane.panels[side];
    let endpoint = panel.endpoint.clone();
    let copy_target_rejection = copy_target_rejection(
        selected_entries.iter(),
        &endpoint,
        &pane.panels[1 - side].endpoint,
    );
    let toolbar_projection =
        FileBrowserToolbarProjection::for_endpoint(pane.compact_layout, &endpoint);
    let active = pane.active_side == side;
    let locked = side == 0 && pane.locked_left_host_id.is_some();
    let selected = panel.selected.clone();
    let panel_generation = panel.generation;
    let directory_ready = !pane.host_picker.target_pending[side]
        && external_drop_directory_ready(
            &endpoint,
            panel.listing.as_ref().map(|listing| &listing.directory),
            panel.loading,
        );
    let transfer_submission_busy = pane.transfer_submission_busy;
    let delete_confirmation = pane.delete_confirmation.as_ref().is_some_and(|confirmed| {
        confirmed.len() == selected_entries.len()
            && confirmed
                .iter()
                .zip(&selected_entries)
                .all(|(left, right)| left.endpoint == right.endpoint)
    });
    let selected_drag_entries = if pane.view_mode == super::super::view_mode::FilesViewMode::Tree {
        Arc::new(Vec::new())
    } else {
        Arc::new(selected_entries)
    };
    let conflict_policy = pane.queue.conflict_policy;
    let loading = panel.loading;
    let listing = panel
        .listing
        .as_ref()
        .filter(|listing| {
            &listing.directory == panel.requested_endpoint.as_ref().unwrap_or(&endpoint)
        })
        .cloned();
    let show_hidden_files = pane.show_hidden_files;
    let mut all_entries = listing
        .as_ref()
        .map(|listing| listing.entries.clone())
        .unwrap_or_default();
    all_entries.retain(|entry| show_hidden_files || !is_hidden_entry(entry));
    let all_count = all_entries.len();
    let file_count = all_entries
        .iter()
        .filter(|entry| entry.kind == FileEntryKind::File)
        .count();
    let directory_count = all_entries
        .iter()
        .filter(|entry| entry.kind == FileEntryKind::Directory)
        .count();
    let mut entries = all_entries
        .into_iter()
        .filter(|entry| panel.entry_filter.matches(entry.kind))
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| compare_entries(left, right, panel.sort));
    let ordered_names = Arc::new(
        entries
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<Vec<_>>(),
    );
    let list_focus_handle = panel
        .list_focus_handle
        .clone()
        .expect("FilesPane::initialize creates one focus owner per browser panel");
    let keyboard_active_name = list_focus_handle
        .is_focused(window)
        .then(|| {
            panel
                .keyboard_focus
                .active_name(&endpoint, ordered_names.as_slice())
                .map(str::to_owned)
        })
        .flatten();
    let tree_mode = pane.view_mode == super::super::view_mode::FilesViewMode::Tree;
    let tree_visible = if tree_mode {
        panel.tree.visible_endpoints(show_hidden_files)
    } else {
        Vec::new()
    };
    let visible_count = if tree_mode {
        tree_visible.len()
    } else {
        entries.len()
    };
    let bookmark_key = super::super::bookmark_target(&endpoint);
    let current_path_bookmarkable = bookmark_key.is_some();
    let current_path_is_bookmarked = bookmark_key.as_ref().is_some_and(|(target, path)| {
        pane.bookmarks
            .iter()
            .any(|bookmark| &bookmark.target == target && &bookmark.path == path)
    });
    let current_bookmark_target = bookmark_key.as_ref().map(|(target, _)| target);
    let bookmarks_loaded = current_bookmark_target
        .is_some_and(|target| pane.bookmarks_target.as_ref() == Some(target));
    let bookmarks_loading = current_bookmark_target
        .is_some_and(|target| pane.bookmark_request_target.as_ref() == Some(target));
    let bookmark_error = current_bookmark_target
        .filter(|target| pane.bookmark_error_target.as_ref() == Some(*target))
        .and_then(|_| pane.bookmark_error.clone());
    let path_bookmarks = if bookmarks_loaded {
        pane.bookmarks
            .iter()
            .filter(|bookmark| super::super::bookmark_endpoint(&endpoint, bookmark).is_some())
            .cloned()
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };

    let endpoint_heading: AnyElement = if pane.compact_layout || pane.file_workspace_layout {
        div().h(px(0.)).into_any_element()
    } else if let Some(header) = host_picker_header {
        header
    } else {
        render_endpoint_heading(
            &endpoint,
            side,
            locked,
            active,
            pane.target_names.display(&endpoint),
            pane.target_names.endpoint_detail(&endpoint),
            theme,
        )
        .into_any_element()
    };
    let mut panel_view = div()
        .id(format!("files-browser-{side}"))
        .debug_selector(move || format!("rr-files-browser-{side}"))
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .relative()
        .flex()
        .flex_col()
        .overflow_hidden()
        .when(!pane.compact_layout, |panel| {
            panel.rounded_md().border_1().border_color(if active {
                theme.accent.opacity(0.55)
            } else {
                theme.border
            })
        })
        .bg(theme.content_surface());
    let drop_endpoint_for_validation = endpoint.clone();
    let drop_endpoint_for_external = endpoint.clone();
    let drop_endpoint_for_internal = endpoint.clone();
    let drop_endpoint_for_external_feedback = endpoint.clone();
    let drop_endpoint_for_internal_feedback = endpoint.clone();
    let source_side_for_drop = 1 - side;
    let source_panel = &pane.panels[source_side_for_drop];
    let source_endpoint_for_drop = source_panel.endpoint.clone();
    let source_generation_for_drop = source_panel.generation;
    let source_loading_for_drop =
        source_panel.loading || pane.host_picker.target_pending[source_side_for_drop];
    let source_listing_directory_for_drop = source_panel
        .listing
        .as_ref()
        .map(|listing| listing.directory.clone());
    let source_endpoint_for_validation = source_endpoint_for_drop.clone();
    let source_listing_for_validation = source_listing_directory_for_drop.clone();
    let source_endpoint_for_feedback = source_endpoint_for_drop;
    let source_listing_for_feedback = source_listing_directory_for_drop;
    let pane_id_for_drop = cx.entity_id().as_u64();
    panel_view = panel_view
        .can_drop(move |payload, _, _| {
            if let Some(paths) = payload.downcast_ref::<ExternalPaths>() {
                external_paths_drop_is_allowed(
                    &drop_endpoint_for_validation,
                    directory_ready,
                    transfer_submission_busy,
                    !paths.paths().is_empty(),
                )
            } else if let Some(drag) = payload.downcast_ref::<FileTransferDrag>() {
                internal_drop_is_allowed(
                    drag,
                    pane_id_for_drop,
                    source_side_for_drop,
                    DropDirectorySnapshot {
                        endpoint: &source_endpoint_for_validation,
                        generation: source_generation_for_drop,
                        loading: source_loading_for_drop,
                        listing_directory: source_listing_for_validation.as_ref(),
                    },
                    side,
                    &drop_endpoint_for_validation,
                    directory_ready,
                    transfer_submission_busy,
                )
            } else {
                false
            }
        })
        .drag_over::<ExternalPaths>(move |style, paths, _, _| {
            if external_paths_drop_is_allowed(
                &drop_endpoint_for_external_feedback,
                directory_ready,
                transfer_submission_busy,
                !paths.paths().is_empty(),
            ) {
                style.border_2().border_color(theme.accent)
            } else {
                style
            }
        })
        .drag_over::<FileTransferDrag>(move |style, drag, _, _| {
            if internal_drop_is_allowed(
                drag,
                pane_id_for_drop,
                source_side_for_drop,
                DropDirectorySnapshot {
                    endpoint: &source_endpoint_for_feedback,
                    generation: source_generation_for_drop,
                    loading: source_loading_for_drop,
                    listing_directory: source_listing_for_feedback.as_ref(),
                },
                side,
                &drop_endpoint_for_internal_feedback,
                directory_ready,
                transfer_submission_busy,
            ) {
                style.border_2().border_color(theme.accent)
            } else {
                style
            }
        })
        .on_drop(cx.listener(move |pane, paths: &ExternalPaths, _, cx| {
            pane.handle_external_paths_drop(
                side,
                drop_endpoint_for_external.clone(),
                panel_generation,
                paths.paths().to_vec(),
                cx,
            );
        }))
        .on_drop(cx.listener(move |pane, drag: &FileTransferDrag, _, cx| {
            pane.handle_internal_file_drop(
                drag.clone(),
                side,
                drop_endpoint_for_internal.clone(),
                panel_generation,
                cx,
            );
        }))
        .child(column_measurement)
        .child(endpoint_heading);
    let path_bar = div()
        .w_full()
        .when(!pane.compact_layout && !pane.file_workspace_layout, |bar| {
            bar.capture_any_mouse_down(cx.listener(
                move |pane, _: &gpui_kit::MouseDownEvent, _, cx| {
                    pane.activate_side(side, cx);
                },
            ))
        })
        .child(render_path_bar(
            FilePathBarView {
                endpoint: &endpoint,
                path_input: &path_input,
                side,
                compact_layout: pane.compact_layout || pane.file_workspace_layout,
                show_scheme: !pane.file_workspace_layout && !pane.compact_layout,
                show_terminal_follow: toolbar_projection.show_terminal_follow
                    && pane.current_terminal_binding.is_some(),
                bookmarks: path_bookmarks,
                bookmarks_loading,
                bookmark_error,
                current_path_bookmarkable,
                current_path_is_bookmarked,
                follow_terminal_directory: pane.follow_terminal_directory,
                theme,
            },
            cx,
        ))
        .into_any_element();
    let actions_bar = render_file_actions(
        FileActionsView {
            side,
            copy_target_available: pane.can_transfer_selected_to_other_side(side),
            copy_target_rejection,
            transfer_submission_busy: pane.transfer_submission_busy,
            conflict_policy,
            delete_confirmation,
            delete_action_busy: pane.delete_action_busy,
            endpoint: &endpoint,
            selected: selected.as_ref(),
            selected_count,
            has_transferable_selection,
            has_remote_selection,
            visible_count,
            total_entry_count: all_count,
            file_count,
            directory_count,
            entry_filter: panel.entry_filter,
            compact_layout: pane.compact_layout || pane.file_workspace_layout,
            show_hidden_files,
            view_mode: pane.view_mode,
            loading,
        },
        theme,
        cx,
    );
    let mut path_bar = Some(path_bar);
    let mut actions_bar = Some(actions_bar);
    for row in toolbar_projection.rows {
        panel_view = match row {
            FileBrowserToolbarRow::Path => panel_view.child(
                path_bar
                    .take()
                    .expect("path toolbar row is projected exactly once"),
            ),
            FileBrowserToolbarRow::Actions => panel_view.child(
                actions_bar
                    .take()
                    .expect("actions toolbar row is projected exactly once"),
            ),
        };
    }
    if tree_mode && (listing.is_some() || panel.directory_error.is_none()) {
        let background_entity = cx.entity().clone();
        let background_snapshot = FileMenuSnapshot {
            side,
            generation: panel_generation,
            directory: endpoint.clone(),
            show_hidden: show_hidden_files,
            target: FileMenuTarget::Background,
        };
        let tree = div()
            .id(format!("files-browser-tree-{side}"))
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .when(
                !pane.compact_layout && !pane.file_workspace_layout,
                |tree| {
                    tree.capture_any_mouse_down(cx.listener(
                        move |pane, _: &gpui_kit::MouseDownEvent, _, cx| {
                            pane.activate_side(side, cx);
                        },
                    ))
                },
            )
            .child(super::tree::render_tree_content(
                pane,
                side,
                loading,
                listing.as_ref(),
                show_hidden_files,
                theme,
                cx,
            ))
            .context_menu(move |menu, _, app| {
                build_file_context_menu(
                    menu,
                    background_entity.clone(),
                    background_snapshot.clone(),
                    app,
                )
            });
        let tree = tree.when(data_opacity < 1.0, |tree| tree.opacity(data_opacity));
        return panel_view.child(tree);
    }

    let table_heading =
        render_table_heading(side, panel.sort, theme, columns, true, cx).into_any_element();

    let keyboard_names = Arc::clone(&ordered_names);
    let keyboard_directory = endpoint.clone();
    let keyboard_generation = panel_generation;
    let row_height = pane.file_row_height * window.rem_size().as_f32() / 16.;
    let list_debug_selector = if pane.compact_layout {
        format!("files-browser-list-{side}")
    } else {
        format!("central-files-browser-list-{side}")
    };
    let mut list = div()
        .id(format!("files-browser-list-{side}"))
        .debug_selector(move || list_debug_selector.clone())
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .overflow_hidden()
        .tab_group()
        .track_focus(&list_focus_handle)
        .tab_stop(true)
        .role(gpui_kit::Role::List)
        .aria_label(locale::text("File list"))
        .aria_keyshortcuts(concat!(
            "ArrowUp ArrowDown Shift+ArrowUp Shift+ArrowDown ",
            "PageUp PageDown Shift+PageUp Shift+PageDown ",
            "Home End Enter Space Control+A Meta+A Delete F2",
        ))
        .on_key_down(cx.listener(move |pane, event: &KeyDownEvent, window, cx| {
            let key = event.keystroke.key.to_ascii_lowercase();
            if matches!(
                key.as_str(),
                "up" | "down" | "pageup" | "pagedown" | "home" | "end"
            ) {
                pane.move_list_keyboard_focus(
                    FileListNavigation {
                        side,
                        generation: keyboard_generation,
                        directory: &keyboard_directory,
                        ordered_names: keyboard_names.as_slice(),
                        row_height,
                    },
                    event,
                    cx,
                );
                cx.stop_propagation();
            } else if key == "enter" {
                if let Some(entry) = pane.keyboard_active_entry(
                    side,
                    keyboard_generation,
                    &keyboard_directory,
                    keyboard_names.as_slice(),
                ) {
                    pane.open_entry(side, entry, cx);
                }
                cx.stop_propagation();
            } else if matches!(key.as_str(), "space" | " ") {
                if let Some(entry) = pane.keyboard_active_entry(
                    side,
                    keyboard_generation,
                    &keyboard_directory,
                    keyboard_names.as_slice(),
                ) {
                    let modifiers = event.keystroke.modifiers;
                    let gesture = if modifiers.shift && modifiers.secondary(cx) {
                        super::super::selection::SelectionGesture::AddRange
                    } else if modifiers.shift {
                        super::super::selection::SelectionGesture::Extend
                    } else {
                        super::super::selection::SelectionGesture::Toggle
                    };
                    pane.select_entry(side, entry, gesture, keyboard_names.as_slice(), cx);
                }
                cx.stop_propagation();
            } else if key == "a" && event.keystroke.modifiers.secondary(cx) {
                let snapshot_is_current = pane.browser_action_snapshot_is_current(
                    side,
                    keyboard_generation,
                    &keyboard_directory,
                ) && pane.panels.get(side).is_some_and(|panel| {
                    !panel.loading
                        && panel
                            .listing
                            .as_ref()
                            .is_some_and(|listing| listing.directory == keyboard_directory)
                });
                if snapshot_is_current {
                    pane.toggle_select_all(side, cx);
                }
                cx.stop_propagation();
            } else if key == "delete" && !pane.selected_entries(side).is_empty() {
                pane.activate_side(side, cx);
                pane.delete_selected(cx);
                cx.stop_propagation();
            } else if key == "f2" && pane.selected_entries(side).len() == 1 {
                pane.activate_side(side, cx);
                pane.prepare_rename(window, cx);
                cx.stop_propagation();
            }
        }));

    if loading && listing.is_none() {
        list = list.child(div().flex_1());
    } else if listing.is_none() {
        let can_retry = panel.directory_error.is_some() && panel.failed_directory.is_some();
        let retry_button = can_retry.then(|| {
            Button::new(format!("files-directory-error-retry-{side}"))
                .compact()
                .ghost()
                .icon(IconName::RefreshCw)
                .label(locale::text("Retry"))
                .accessibility_label(locale::text("Retry current directory"))
                .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                    pane.retry_panel_load(side, cx);
                }))
                .into_any_element()
        });
        let (title, detail) = panel.directory_error.as_ref().map_or_else(
            || {
                (
                    locale::text("Directory not loaded"),
                    locale::text("Refresh to read the current path."),
                )
            },
            |error| {
                (
                    locale::text("Could not read directory"),
                    error.clone().into(),
                )
            },
        );
        list = list.child(render_directory_state(
            IconName::FolderOpen,
            title,
            detail,
            false,
            retry_button,
            theme,
        ));
    } else if entries.is_empty() {
        if panel.entry_filter != super::super::view_mode::FileEntryFilter::All {
            list = list.child(render_directory_state(
                IconName::Search,
                locale::text("No matching items"),
                locale::text("Switch to All to see other items in this directory."),
                false,
                None,
                theme,
            ));
        } else {
            let hidden_only = listing
                .as_ref()
                .is_some_and(|listing| !listing.entries.is_empty());
            list = list.child(render_empty_directory(side, hidden_only, theme, cx));
        }
    } else {
        let rows = Rc::new(entries);
        let row_sizes = Rc::new(vec![size(px(1.), px(row_height)); rows.len()]);
        let selected_rows = Arc::new(
            rows.iter()
                .map(|entry| panel.selection.contains(&entry.name))
                .collect::<Vec<_>>(),
        );
        let list_scroll = panel.list_scroll.clone();
        let pane_entity = cx.entity().clone();
        let source_directory = endpoint.clone();
        let row_names = Arc::clone(&ordered_names);
        let drag_entries = Arc::clone(&selected_drag_entries);
        let source_generation = panel_generation;
        let active_name_for_rows = keyboard_active_name.clone();
        let compact_layout = pane.compact_layout;
        let list_rows = v_virtual_list(
            pane_entity,
            format!("files-list-rows-{side}"),
            row_sizes,
            move |_, range, _, cx| {
                range
                    .map(|index| {
                        let entry = rows[index].clone();
                        let selected = selected_rows[index];
                        let keyboard_active =
                            active_name_for_rows.as_deref() == Some(entry.name.as_str());
                        render_entry(
                            FileEntryRowView {
                                side,
                                index,
                                entry,
                                selected,
                                keyboard_active,
                                ordered_names: Arc::clone(&row_names),
                                columns,
                                compact_layout,
                                row_height,
                                show_hidden_files,
                                theme,
                                source_directory: source_directory.clone(),
                                source_generation,
                                selected_drag_entries: Arc::clone(&drag_entries),
                            },
                            cx,
                        )
                    })
                    .collect::<Vec<_>>()
            },
        )
        .track_scroll(&list_scroll);
        list = list.child(list_rows).vertical_scrollbar(&list_scroll);
    }

    let background_entity = cx.entity().clone();
    let background_snapshot = FileMenuSnapshot {
        side,
        generation: panel_generation,
        directory: endpoint.clone(),
        show_hidden: show_hidden_files,
        target: FileMenuTarget::Background,
    };
    let list = list
        .when(
            !pane.compact_layout && !pane.file_workspace_layout,
            |list| {
                list.capture_any_mouse_down(cx.listener(
                    move |pane, _: &gpui_kit::MouseDownEvent, _, cx| {
                        pane.activate_side(side, cx);
                    },
                ))
            },
        )
        .when(data_opacity < 1.0, |list| list.opacity(data_opacity))
        .context_menu(move |menu, _, app| {
            build_file_context_menu(
                menu,
                background_entity.clone(),
                background_snapshot.clone(),
                app,
            )
        });

    panel_view.child(table_heading).child(list)
}

fn render_endpoint_heading(
    endpoint: &FileEndpoint,
    side: usize,
    locked: bool,
    active: bool,
    display: super::super::target_names::FileTargetDisplay,
    full_target: String,
    theme: ThemeTokens,
) -> impl IntoElement {
    let label = endpoint_short_label(endpoint, locked, &display);
    let accessibility_label = full_target.clone();
    let tooltip_label = full_target;
    div()
        .id(format!("files-endpoint-heading-{side}"))
        .w_full()
        .h(theme.metrics.row_height)
        .flex_shrink_0()
        .px(theme.metrics.panel_padding)
        .flex()
        .items_center()
        .gap(theme.metrics.gap)
        .border_b_1()
        .border_color(theme.border)
        .aria_label(accessibility_label)
        .tooltip(move |window, cx| Tooltip::new(tooltip_label.clone()).build(window, cx))
        .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(if active {
            theme.accent
        } else {
            theme.subtle
        }))
        .child(
            div()
                .flex_1()
                .text_size(theme.text_xs)
                .min_w(px(0.))
                .overflow_hidden()
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .text_color(if active {
                    theme.foreground
                } else {
                    theme.muted
                })
                .text_ellipsis()
                .child(label),
        )
}

fn endpoint_short_label(
    endpoint: &FileEndpoint,
    locked: bool,
    display: &super::super::target_names::FileTargetDisplay,
) -> gpui_kit::SharedString {
    match endpoint {
        FileEndpoint::Local { .. } => locale::text("This device"),
        FileEndpoint::Remote { .. } if locked => {
            locale::text(format!("{} · locked", display.compact))
        }
        FileEndpoint::Remote { .. } | FileEndpoint::Container { .. } => {
            display.compact.clone().into()
        }
    }
}

fn render_path_bar(view: FilePathBarView<'_>, cx: &mut Context<FilesPane>) -> impl IntoElement {
    let FilePathBarView {
        endpoint,
        path_input,
        side,
        compact_layout,
        show_scheme,
        show_terminal_follow,
        bookmarks,
        bookmarks_loading,
        bookmark_error,
        current_path_bookmarkable,
        current_path_is_bookmarked,
        follow_terminal_directory,
        theme,
    } = view;
    let scheme = match endpoint {
        FileEndpoint::Local { .. } => "file://",
        FileEndpoint::Remote { .. } => "sftp://",
        FileEndpoint::Container { .. } => "container://",
    };
    let full_path = endpoint_path(endpoint);
    let system_font_family = cx.theme().font_family.clone();
    let enter_input = path_input.clone();
    let escape_input = path_input.clone();
    let key_input = path_input.clone();
    let path_field = div()
        .id(format!("files-path-keyboard-{side}"))
        .debug_selector(move || format!("rr-files-path-input-{side}"))
        .min_w_0()
        .h(theme.metrics.control_height)
        .flex()
        .items_center()
        .tooltip(move |window, cx| Tooltip::new(full_path.clone()).build(window, cx))
        .capture_action(move |_: &Enter, _, cx| {
            if enter_input.read(cx).is_composing() {
                cx.stop_propagation();
            }
        })
        .capture_action(move |_: &Escape, window, cx| {
            crate::features::input_composition::cancel_input_composition(&escape_input, window, cx);
        })
        .on_key_down(cx.listener(move |pane, event: &KeyDownEvent, window, cx| {
            if key_input.read(cx).is_composing() {
                return;
            }
            match event.keystroke.key.to_ascii_lowercase().as_str() {
                "enter" => {
                    pane.commit_path_edit(side, cx);
                    cx.stop_propagation();
                }
                "escape" => {
                    pane.cancel_path_edit(side, window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            }
        }))
        .child(
            InputGroup::new(format!("files-path-{side}"))
                .small()
                .h_full()
                .rounded_md()
                .border_color(theme.border)
                .bg(theme.background)
                .input(
                    Input::new(path_input)
                        .w_full()
                        .h_full()
                        .text_size(theme.text_sm)
                        .when(compact_layout, |input| {
                            input.font_family(system_font_family)
                        })
                        .aria_label(locale::text("Directory path")),
                )
                .when(show_scheme, |group| {
                    group.addon(
                        InputGroupAddon::new(format!("files-path-scheme-{side}"))
                            .child(InputGroupText::new().text_color(theme.muted).child(scheme)),
                    )
                }),
        );

    let btn_size = toolbar_button_size(theme);
    let jump = toolbar_icon_button(
        Button::new(format!("files-path-jump-{side}")).compact(),
        false,
    )
    .size(btn_size)
    .flex_shrink_0()
    .icon(IconName::ArrowRight)
    .tooltip(locale::text("Go to entered path (Enter)"))
    .accessibility_label(locale::text("Go to entered path"))
    .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| pane.commit_path_edit(side, cx)));
    let bookmark_toggle = toolbar_icon_button(
        Button::new(format!("files-bookmark-toggle-{side}")).compact(),
        !current_path_bookmarkable,
    )
    .size(btn_size)
    .flex_shrink_0()
    .when(current_path_is_bookmarked, |button| {
        button.bg(theme.surface_selected()).text_color(theme.accent)
    })
    .icon(AssetIconName::Bookmark)
    .tooltip(locale::text(if current_path_is_bookmarked {
        "Remove bookmark for this path"
    } else {
        "Bookmark this path"
    }))
    .accessibility_label(locale::text("Bookmark current path"))
    .disabled(!current_path_bookmarkable)
    .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
        pane.toggle_bookmark(side, cx);
    }));
    let current_endpoint = endpoint.clone();
    let entity = cx.entity().clone();
    let bookmark_menu_button = Button::new(format!("files-bookmark-menu-{side}"))
        .debug_selector(move || format!("rr-files-bookmarks-{side}"))
        .compact()
        .size(btn_size)
        .flex_shrink_0()
        .ghost()
        .icon(IconName::ChevronDown)
        .tooltip(locale::text("Path bookmarks"))
        .accessibility_label(locale::text("Open path bookmarks"))
        .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |mut menu, window, _| {
            menu = crate::ui_popup::file_bookmark_menu(menu, theme, window.viewport_size().width);
            menu = menu.item(PopupMenuItem::label(locale::text("Path bookmarks")).disabled(true));
            match bookmark_menu_state(bookmarks_loading, bookmark_error.as_deref(), &bookmarks) {
                BookmarkMenuState::Loading => {
                    menu = menu.item(
                        PopupMenuItem::label(locale::text("Loading bookmarks…")).disabled(true),
                    );
                }
                BookmarkMenuState::Error(error) => {
                    menu = menu.item(PopupMenuItem::label(error.to_owned()).disabled(true));
                }
                BookmarkMenuState::Empty => {
                    menu = menu.item(
                        PopupMenuItem::label(locale::text(
                            "No bookmarks yet; click the bookmark icon to save the current path.",
                        ))
                        .disabled(true),
                    );
                }
                BookmarkMenuState::Items(bookmarks) => {
                    menu = menu.item(PopupMenuItem::separator());
                    for bookmark in bookmarks.iter().cloned() {
                        let Some(destination) =
                            super::super::bookmark_endpoint(&current_endpoint, &bookmark)
                        else {
                            continue;
                        };
                        let path = bookmark.path.clone();
                        let display_path = path.clone();
                        let remove_path = bookmark.clone();
                        let navigate_entity = entity.clone();
                        let remove_entity = entity.clone();
                        menu = menu.item(
                            PopupMenuItem::element(move |_, cx| {
                                let remove_entity = remove_entity.clone();
                                let remove_path = remove_path.clone();
                                let path = display_path.clone();
                                div()
                                    .flex()
                                    .min_w(px(0.))
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .min_w(px(0.))
                                            .flex_1()
                                            .overflow_hidden()
                                            .text_ellipsis()
                                            .child(path.clone()),
                                    )
                                    .child(
                                        Button::new(format!("files-bookmark-remove-{side}-{path}"))
                                            .compact()
                                            .ghost()
                                            .custom(
                                                ButtonCustomVariant::new(cx)
                                                    .foreground(theme.error)
                                                    .hover(theme.error.opacity(0.1))
                                                    .active(theme.error.opacity(0.16)),
                                            )
                                            .size(btn_size)
                                            .flex_shrink_0()
                                            .icon(Icon::new(AssetIconName::Trash))
                                            .tooltip(locale::text("Remove bookmark"))
                                            .accessibility_label(locale::text(format!(
                                                "Remove bookmark {path}"
                                            )))
                                            .on_click(move |_, _, app| {
                                                app.stop_propagation();
                                                remove_entity.update(app, |pane, cx| {
                                                    pane.remove_bookmark(
                                                        side,
                                                        remove_path.clone(),
                                                        cx,
                                                    );
                                                });
                                            }),
                                    )
                            })
                            .on_click(move |_, _, app| {
                                navigate_entity.update(app, |pane, cx| {
                                    pane.open_endpoint_on_side(side, destination.clone(), cx);
                                });
                            }),
                        );
                    }
                }
            }
            menu
        });

    let follow = show_terminal_follow.then(|| {
        toolbar_icon_button(
            Button::new(format!("files-follow-terminal-{side}")).compact(),
            false,
        )
        .size(btn_size)
        .flex_shrink_0()
        .when(follow_terminal_directory, |button| {
            button.bg(theme.surface_selected()).text_color(theme.accent)
        })
        .icon(IconName::SquareTerminal)
        .tooltip(locale::text(if follow_terminal_directory {
            "Following current SSH terminal directory (click to pause)"
        } else {
            "Follow the current SSH terminal directory"
        }))
        .accessibility_label(locale::text("Follow terminal directory"))
        .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
            pane.set_follow_terminal_directory(!follow_terminal_directory, cx);
        }))
    });
    let bookmark_control = div()
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap_0()
        .child(bookmark_toggle)
        .child(bookmark_menu_button);

    let path_controls = div()
        .w_full()
        .min_w_0()
        .min_h(theme.metrics.control_height)
        .flex()
        .flex_nowrap()
        .items_center()
        .gap(theme.metrics.gap / 2.)
        .child(path_field.flex_1())
        .child(jump)
        .child(bookmark_control)
        .when_some(follow, |bar, follow| bar.child(follow));

    div()
        .id(format!("files-path-bar-{side}"))
        .w_full()
        .min_h(theme.metrics.control_height + theme.metrics.gap / 2.)
        .flex_shrink_0()
        .px(theme.metrics.panel_padding)
        .pt(theme.metrics.gap / 2.)
        .flex()
        .items_center()
        .child(path_controls)
        .into_any_element()
}

fn file_toolbar_count_label(
    view_mode: super::super::view_mode::FilesViewMode,
    visible_count: usize,
    total_entry_count: usize,
) -> SharedString {
    if view_mode == super::super::view_mode::FilesViewMode::Tree
        || visible_count == total_entry_count
    {
        locale::text(format!("{visible_count} items"))
    } else {
        locale::text(format!("{visible_count} / {total_entry_count} items"))
    }
}

fn file_toolbar_selection_label(selected_count: usize) -> SharedString {
    locale::text(format!("Selected {selected_count}"))
}

fn file_toolbar_count_tooltip(
    view_mode: super::super::view_mode::FilesViewMode,
    entry_filter: super::super::view_mode::FileEntryFilter,
    visible_count: usize,
    total_entry_count: usize,
    selected_count: usize,
) -> SharedString {
    let (count_scope, total_scope) = if view_mode == super::super::view_mode::FilesViewMode::Tree {
        (locale::text("Expanded items: "), SharedString::default())
    } else {
        let scope = match entry_filter {
            super::super::view_mode::FileEntryFilter::All => locale::text("Visible items: "),
            super::super::view_mode::FileEntryFilter::Files => locale::text("Visible files: "),
            super::super::view_mode::FileEntryFilter::Directories => {
                locale::text("Visible folders: ")
            }
        };
        let total_scope = if visible_count == total_entry_count {
            SharedString::default()
        } else {
            locale::text(format!(" · Directory items: {total_entry_count}"))
        };
        (scope, total_scope)
    };
    if selected_count == 0 {
        format!("{count_scope}{visible_count}{total_scope}").into()
    } else {
        let selection_scope = locale::text(" · Selected items: ");
        format!("{count_scope}{visible_count}{total_scope}{selection_scope}{selected_count}").into()
    }
}

fn render_file_actions(
    view: FileActionsView<'_>,
    theme: ThemeTokens,
    cx: &mut Context<FilesPane>,
) -> AnyElement {
    let FileActionsView {
        side,
        copy_target_available,
        copy_target_rejection,
        transfer_submission_busy,
        loading,
        endpoint,
        selected_count,
        has_transferable_selection,
        has_remote_selection,
        visible_count,
        total_entry_count,
        entry_filter,
        compact_layout,
        show_hidden_files,
        view_mode,
        delete_confirmation,
        delete_action_busy,
        ..
    } = view;
    let can_upload = !matches!(endpoint, FileEndpoint::Local { .. });

    let more_view = view;
    let button_size = toolbar_button_size(theme);
    let divider_height = theme.metrics.icon_size;
    let mode_entity = cx.entity().clone();
    let view_mode_icon = match view_mode {
        super::super::view_mode::FilesViewMode::List => AssetIconName::List,
        super::super::view_mode::FilesViewMode::Tree => AssetIconName::ListTree,
    };
    let view_switcher = toolbar_icon_button(
        Button::new(format!("files-view-mode-{side}")).compact(),
        false,
    )
    .size(button_size)
    .flex_shrink_0()
    .icon(Icon::new(view_mode_icon))
    .tooltip(match view_mode {
        super::super::view_mode::FilesViewMode::List => {
            locale::text("Switch file view (current: List)")
        }
        super::super::view_mode::FilesViewMode::Tree => {
            locale::text("Switch file view (current: Tree)")
        }
    })
    .accessibility_label(locale::text("Switch file view"))
    .debug_selector(move || {
        if compact_layout {
            "rr-files-view-menu".into()
        } else {
            format!("rr-files-view-menu-{side}")
        }
    })
    .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |mut menu, _, _| {
        menu = crate::ui_popup::file_view_menu(menu, theme);
        for (mode, label) in [
            (
                super::super::view_mode::FilesViewMode::List,
                locale::text("List mode"),
            ),
            (
                super::super::view_mode::FilesViewMode::Tree,
                locale::text("Tree mode"),
            ),
        ] {
            let action_entity = mode_entity.clone();
            menu = menu.item(
                PopupMenuItem::new(label)
                    .icon(match mode {
                        super::super::view_mode::FilesViewMode::List => AssetIconName::List,
                        super::super::view_mode::FilesViewMode::Tree => AssetIconName::ListTree,
                    })
                    .checked(view_mode == mode)
                    .on_click(move |_, _, app| {
                        action_entity.update(app, |pane, cx| {
                            pane.activate_side(side, cx);
                            pane.set_file_view_mode(mode, cx);
                        });
                    }),
            );
        }
        menu
    });
    let more = render_file_more_menu(more_view, theme, cx);

    let parent_disabled = super::super::parent_endpoint(endpoint).is_none();
    let parent = toolbar_icon_button(
        icon_button(
            format!("files-parent-{side}"),
            IconName::ArrowUp,
            locale::text("Parent directory"),
            parent_disabled,
        ),
        parent_disabled,
    )
    .size(button_size)
    .flex_shrink_0()
    .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| pane.navigate_parent(side, cx)));
    let refresh_disabled = loading;
    let refresh = toolbar_icon_button(
        icon_button(
            format!("files-refresh-{side}"),
            IconName::RefreshCw,
            locale::text("Refresh directory"),
            refresh_disabled,
        ),
        false,
    )
    .size(button_size)
    .flex_shrink_0()
    .loading(refresh_disabled)
    .loading_icon(IconName::RefreshCw)
    .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| pane.refresh_panel(side, cx)));

    let count_label = file_toolbar_count_label(view_mode, visible_count, total_entry_count);
    let count_tooltip = file_toolbar_count_tooltip(
        view_mode,
        entry_filter,
        visible_count,
        total_entry_count,
        selected_count,
    );
    let selection_label =
        (selected_count > 0).then(|| file_toolbar_selection_label(selected_count));

    let mut actions = div()
        .id(format!("files-actions-{side}"))
        .debug_selector(move || format!("rr-files-actions-{side}"))
        .w_full()
        .min_h(theme.metrics.row_height)
        .flex_shrink_0()
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap / 2.)
        .flex()
        .flex_wrap()
        .items_center()
        .gap(theme.metrics.gap / 4.)
        .border_b_1()
        .border_color(theme.border)
        .child(parent)
        .child(refresh);
    actions = actions
        .child(
            toolbar_icon_button(
                icon_button(
                    format!("files-toggle-hidden-{side}"),
                    if show_hidden_files {
                        IconName::EyeOff
                    } else {
                        IconName::Eye
                    },
                    if show_hidden_files {
                        locale::text("Hide hidden files")
                    } else {
                        locale::text("Show hidden files")
                    },
                    false,
                ),
                false,
            )
            .size(button_size)
            .flex_shrink_0()
            .when(show_hidden_files, |button| {
                button.bg(theme.surface_selected()).text_color(theme.accent)
            })
            .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| pane.toggle_hidden_files(cx))),
        )
        .child(
            div()
                .id(format!("files-navigation-divider-{side}"))
                .debug_selector(move || format!("files-navigation-divider-{side}"))
                .w(px(1.))
                .h(divider_height)
                .mx(px(2.))
                .flex_shrink_0()
                .bg(theme.border),
        );
    if can_upload {
        let upload_files_entity = cx.entity().clone();
        let upload_directories_entity = cx.entity().clone();
        actions = actions.child(
            toolbar_icon_button(
                asset_icon_button(
                    format!("files-upload-{side}"),
                    AssetIconName::Upload,
                    locale::text("Choose local files and upload"),
                    transfer_submission_busy,
                ),
                transfer_submission_busy,
            )
            .size(button_size)
            .flex_shrink_0()
            .debug_selector(|| "rr-files-upload-menu".into())
            .dropdown_menu(move |menu, _, _| {
                let menu = crate::ui_popup::file_upload_menu(menu, theme);
                let upload_files_entity = upload_files_entity.clone();
                let upload_directories_entity = upload_directories_entity.clone();
                menu.item(upload_menu_item(
                    format!("files-upload-menu-file-{side}"),
                    AssetIconName::Upload,
                    locale::text("Upload files"),
                    theme,
                    move |_, _, app| {
                        upload_files_entity.update(app, |pane, cx| {
                            pane.activate_side(side, cx);
                            pane.prompt_upload_files(cx);
                        });
                    },
                ))
                .item(upload_menu_item(
                    format!("files-upload-menu-folder-{side}"),
                    AssetIconName::FolderOpen,
                    locale::text("Upload folder"),
                    theme,
                    move |_, _, app| {
                        upload_directories_entity.update(app, |pane, cx| {
                            pane.activate_side(side, cx);
                            pane.prompt_upload_directories(cx);
                        });
                    },
                ))
            }),
        );
    }
    actions = actions.child(
        toolbar_icon_button(
            asset_icon_button(
                format!("files-new-folder-{side}"),
                AssetIconName::FolderPlus,
                locale::text("Create a folder in this directory"),
                false,
            ),
            false,
        )
        .size(button_size)
        .flex_shrink_0()
        .debug_selector(move || format!("files-new-folder-{side}"))
        .on_click(cx.listener(move |pane, _: &ClickEvent, window, cx| {
            pane.activate_side(side, cx);
            pane.prepare_create_directory(window, cx);
        })),
    );
    let delete_label = if delete_action_busy {
        locale::text("Deleting…")
    } else if delete_confirmation {
        locale::text("Confirm deletion")
    } else {
        locale::text("Delete selected items")
    };
    let delete_disabled = delete_action_busy || selected_count == 0;
    actions = actions.child(
        toolbar_icon_button(
            asset_icon_button(
                format!("files-delete-{side}"),
                AssetIconName::Trash,
                delete_label,
                delete_disabled,
            ),
            delete_disabled,
        )
        .size(button_size)
        .flex_shrink_0()
        .debug_selector(move || format!("rr-files-delete-{side}"))
        .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
            pane.activate_side(side, cx);
            pane.delete_selected(cx);
        })),
    );
    if compact_layout {
        if can_upload {
            actions = actions.child(
                div()
                    .id(format!("files-download-divider-{side}"))
                    .debug_selector(move || format!("files-download-divider-{side}"))
                    .w(px(1.))
                    .h(divider_height)
                    .mx(px(2.))
                    .flex_shrink_0()
                    .bg(theme.border),
            );
            actions = actions.child(
                toolbar_icon_button(
                    icon_button(
                        format!("files-download-{side}"),
                        IconName::ArrowDown,
                        locale::text("Download selected items"),
                        transfer_submission_busy || !has_remote_selection,
                    ),
                    transfer_submission_busy || !has_remote_selection,
                )
                .size(button_size)
                .flex_shrink_0()
                .debug_selector(move || format!("files-download-{side}"))
                .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                    pane.activate_side(side, cx);
                    pane.prompt_download(cx);
                })),
            );
        }
    } else {
        let copy_label = if !copy_target_available {
            locale::text("The opposite directory is not ready")
        } else if let Some(reason) = copy_target_rejection {
            drop_rejection_message(reason).into()
        } else if has_transferable_selection {
            if side == 0 {
                locale::text("Copy to right panel")
            } else {
                locale::text("Copy to left panel")
            }
        } else {
            locale::text("Select an item to copy")
        };
        let copy_disabled = !copy_target_available
            || copy_target_rejection.is_some()
            || !has_transferable_selection
            || transfer_submission_busy;
        actions = actions.child(
            div()
                .id(format!("files-transfer-divider-{side}"))
                .debug_selector(move || format!("files-transfer-divider-{side}"))
                .w(px(1.))
                .h(divider_height)
                .mx(px(2.))
                .flex_shrink_0()
                .bg(theme.border),
        );
        actions = actions.child(
            toolbar_icon_button(
                icon_button(
                    format!("files-copy-to-other-{side}"),
                    if side == 0 {
                        IconName::ArrowRight
                    } else {
                        IconName::ArrowLeft
                    },
                    if transfer_submission_busy {
                        locale::text("Preparing transfer…")
                    } else {
                        copy_label
                    },
                    copy_disabled,
                ),
                copy_disabled,
            )
            .size(button_size)
            .flex_shrink_0()
            .debug_selector(move || format!("files-copy-to-other-{side}"))
            .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
                pane.activate_side(side, cx);
                pane.transfer_selected(cx);
            })),
        );
    }
    let summary_gap = theme.metrics.gap / 2.;
    let count_summary = div()
        .id(format!("files-toolbar-count-{side}"))
        .debug_selector(move || format!("files-toolbar-count-{side}"))
        .flex_shrink_1()
        .min_w(px(0.))
        .flex()
        .items_center()
        .justify_end()
        .gap(summary_gap)
        .text_size(theme.text_xs)
        .text_color(theme.muted)
        .whitespace_nowrap()
        .overflow_hidden()
        .aria_label(count_tooltip.clone())
        .child(
            div()
                .id(format!("files-toolbar-visible-count-{side}"))
                .min_w(px(0.))
                .flex_shrink_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .tooltip(move |window, cx| Tooltip::new(count_tooltip.clone()).build(window, cx))
                .child(count_label),
        )
        .when_some(selection_label, |summary, label| {
            summary.child(
                div()
                    .id(format!("files-toolbar-selection-{side}"))
                    .debug_selector(move || format!("files-toolbar-selection-{side}"))
                    .flex_shrink_0()
                    .whitespace_nowrap()
                    .text_color(theme.accent)
                    .child(label),
            )
        });

    actions
        .child(
            div()
                .flex_1()
                .min_w(button_size * 2. + theme.metrics.gap / 2.)
                .flex()
                .items_center()
                .justify_end()
                .gap(summary_gap)
                .child(count_summary)
                .child(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .gap(theme.metrics.gap / 4.)
                        .child(view_switcher)
                        .child(more),
                ),
        )
        .into_any_element()
}

fn upload_menu_item(
    id: String,
    icon: AssetIconName,
    label: SharedString,
    theme: ThemeTokens,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> PopupMenuItem {
    let accessible_label = label.clone();
    PopupMenuItem::element(move |_, _| {
        div()
            .id(id.clone())
            .w_full()
            .h(theme.metrics.row_height)
            .flex()
            .flex_row()
            .items_center()
            .gap(theme.metrics.gap)
            .rounded(theme.control_radius)
            .text_size(theme.text_sm)
            .line_height(relative(1.25))
            .text_color(theme.foreground)
            .aria_label(accessible_label.clone())
            .child(
                Icon::new(icon)
                    .size(theme.metrics.icon_size)
                    .text_color(theme.file_upload_menu_icon()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(label.clone()),
            )
    })
    .on_click(on_click)
}

fn render_table_heading(
    side: usize,
    sort: FileSort,
    theme: ThemeTokens,
    columns: FileTableColumns,
    sortable: bool,
    cx: &mut Context<FilesPane>,
) -> impl IntoElement {
    let name_label: AnyElement = if sortable {
        sortable_heading(
            SortableHeadingView {
                side,
                column: FileSortColumn::Name,
                label: locale::text("Name"),
                sort,
                width: None,
                right_aligned: false,
                theme,
            },
            cx,
        )
        .into_any_element()
    } else {
        div()
            .flex()
            .items_center()
            .child(locale::text("Name"))
            .into_any_element()
    };
    let name_heading = div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .items_center()
        .child(name_label);
    let mut heading = div()
        .w_full()
        .h(toolbar_button_size(theme))
        .flex_shrink_0()
        .px(theme.metrics.panel_padding)
        .flex()
        .items_center()
        .gap(theme.metrics.gap)
        .border_b_1()
        .border_color(theme.border)
        .text_size(theme.text_xs)
        .text_color(theme.subtle)
        .child(div().w(entry_checkbox_width(theme)).flex_shrink_0())
        .child(div().w(theme.metrics.icon_size).flex_shrink_0())
        .child(name_heading);
    if columns.permissions {
        heading = heading.child(
            div()
                .w(px(76.))
                .flex_shrink_0()
                .text_right()
                .text_size(theme.text_xs)
                .child(locale::text("Permissions")),
        );
    }
    if columns.size {
        heading = heading.child(sortable_heading(
            SortableHeadingView {
                side,
                column: FileSortColumn::Size,
                label: locale::text("Size"),
                sort,
                width: Some(px(68.)),
                right_aligned: true,
                theme,
            },
            cx,
        ));
    }
    if columns.modified {
        heading = heading.child(sortable_heading(
            SortableHeadingView {
                side,
                column: FileSortColumn::Modified,
                label: locale::text("Time"),
                sort,
                width: Some(px(92.)),
                right_aligned: true,
                theme,
            },
            cx,
        ));
    }
    heading
}

fn sortable_heading(view: SortableHeadingView, cx: &mut Context<FilesPane>) -> impl IntoElement {
    let SortableHeadingView {
        side,
        column,
        label,
        sort,
        width,
        right_aligned,
        theme,
    } = view;
    let label_text = label.to_string();
    let displayed = if sort.column == column {
        format!("{} {}", label_text, if sort.descending { "↓" } else { "↑" })
    } else {
        label_text.clone()
    };
    let accessible = locale::text(format!("Sort by {label_text}"));
    let hover_pad = theme.metrics.gap / 2.;
    div()
        .id(format!("files-sort-{side}-{:?}", column))
        .when(width.is_none(), |this| this.flex_1().min_w(px(0.)))
        .when_some(width, |this, width| this.w(width).flex_shrink_0())
        .flex()
        .items_center()
        .when(right_aligned, |this| this.justify_end())
        .when(!right_aligned, |this| this.ml(-hover_pad))
        .px(hover_pad)
        .rounded(theme.radius_sm)
        .cursor_pointer()
        .role(gpui_kit::Role::Button)
        .tab_index(0)
        .aria_label(accessible)
        .aria_keyshortcuts("Enter Space")
        .text_color(theme.subtle)
        .hover(|style| style.bg(theme.surface_hover()).text_color(theme.foreground))
        .on_key_down(cx.listener(move |pane, event: &KeyDownEvent, _, cx| {
            if matches!(
                event.keystroke.key.to_ascii_lowercase().as_str(),
                "enter" | "space" | " "
            ) {
                pane.toggle_sort(side, column, cx);
                cx.stop_propagation();
            }
        }))
        .on_click(cx.listener(move |pane, _: &ClickEvent, _, cx| {
            pane.toggle_sort(side, column, cx);
        }))
        .child(displayed)
}

pub(super) fn file_entry_surface(
    theme: ThemeTokens,
    selected: bool,
    hovered: bool,
) -> gpui_kit::Hsla {
    if selected {
        theme.surface_selected()
    } else if hovered {
        theme.surface_hover()
    } else {
        theme.panel.opacity(0.)
    }
}

fn render_entry(view: FileEntryRowView, cx: &mut Context<FilesPane>) -> AnyElement {
    let FileEntryRowView {
        side,
        index,
        entry,
        selected,
        keyboard_active,
        ordered_names,
        columns,
        compact_layout,
        row_height,
        show_hidden_files,
        theme,
        source_directory,
        source_generation,
        selected_drag_entries,
    } = view;
    let kind_icon = match entry.kind {
        FileEntryKind::Directory => IconName::FolderOpen,
        FileEntryKind::File => IconName::FileText,
        FileEntryKind::Symlink => IconName::ExternalLink,
        FileEntryKind::Other => IconName::File,
    };
    let accessible_kind = match entry.kind {
        FileEntryKind::Directory => locale::text("folder"),
        FileEntryKind::File => locale::text("file"),
        FileEntryKind::Symlink => locale::text("symbolic link"),
        FileEntryKind::Other => locale::text("special item"),
    };
    let size = super::format_size(entry.size);
    let supports_posix_mode =
        crate::features::files::permissions::supports_posix_mode_endpoint(&entry.endpoint);
    let mode = if supports_posix_mode {
        entry
            .permissions
            .map(|mode| super::super::permissions::format_posix_mode(entry.kind, mode))
            .unwrap_or_else(|| "—".to_owned())
    } else {
        "—".to_owned()
    };
    let mode_tooltip = (!supports_posix_mode)
        .then(|| locale::text("Windows ACL (POSIX permissions not supported)"));
    let modified = format_file_modified(&entry);
    let modified_tooltip = format_file_modified_tooltip(&entry);
    let name = entry.name.clone();
    let name_tooltip = name.clone();
    let context_entity = cx.entity().clone();
    let context_snapshot = FileMenuSnapshot {
        side,
        generation: source_generation,
        directory: source_directory.clone(),
        show_hidden: show_hidden_files,
        target: FileMenuTarget::List {
            entry: entry.clone(),
            selected: Arc::clone(&selected_drag_entries),
            row_selected: selected,
            ordered_names: Arc::clone(&ordered_names),
        },
    };
    let accessible_name = format!("{}, {}", entry.name, accessible_kind);
    let row_selector = format!("files-row-{side}-{name}");
    let row_debug_selector = if compact_layout {
        row_selector.clone()
    } else {
        format!("central-files-row-{side}-{name}")
    };
    let mono_font_family = cx.theme().mono_font_family.clone();
    let click_entry = entry.clone();
    let toggle_entry = entry.clone();
    let double_click_entry = entry.clone();
    let click_names = Arc::clone(&ordered_names);
    let click_directory = source_directory.clone();
    let click_generation = source_generation;
    let mut row = div()
        .id(row_selector)
        .debug_selector(move || row_debug_selector.clone())
        .w_full()
        .h(px(row_height))
        .flex_shrink_0()
        .px(theme.metrics.panel_padding)
        .flex()
        .items_center()
        .gap(theme.metrics.gap)
        .border_b_1()
        .border_color(if keyboard_active {
            theme.accent
        } else {
            theme.border
        })
        .bg(file_entry_surface(theme, selected, false))
        .hover(|style| style.bg(file_entry_surface(theme, selected, true)))
        .cursor_pointer()
        .role(gpui_kit::Role::ListItem)
        .aria_label(accessible_name)
        .aria_selected(selected)
        .aria_keyshortcuts("Enter Space Shift+Space Control+Space")
        .on_click(cx.listener(move |pane, event: &ClickEvent, window, cx| {
            if !pane.browser_action_snapshot_is_current(side, click_generation, &click_directory) {
                return;
            }
            let modifiers = event.modifiers();
            let gesture = if modifiers.shift && modifiers.secondary(cx) {
                super::super::selection::SelectionGesture::AddRange
            } else if modifiers.shift {
                super::super::selection::SelectionGesture::Extend
            } else if modifiers.secondary(cx) {
                super::super::selection::SelectionGesture::Toggle
            } else {
                super::super::selection::SelectionGesture::Replace
            };
            pane.select_entry(
                side,
                click_entry.clone(),
                gesture,
                click_names.as_slice(),
                cx,
            );
            pane.focus_browser_list(side, window, cx);
            if event.click_count() > 1 {
                pane.open_entry(side, double_click_entry.clone(), cx);
            }
        }))
        .child({
            let toggle_names = Arc::clone(&ordered_names);
            let toggle_directory = source_directory.clone();
            let toggle_generation = source_generation;
            div()
                .id(format!("files-entry-toggle-{name}"))
                .w(entry_checkbox_width(theme))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_size(theme.text_xs)
                .text_color(if selected { theme.accent } else { theme.subtle })
                .child(if selected {
                    IconName::Check
                } else {
                    IconName::Square
                })
                .on_click(cx.listener(move |pane, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    if !pane.browser_action_snapshot_is_current(
                        side,
                        toggle_generation,
                        &toggle_directory,
                    ) {
                        return;
                    }
                    pane.select_entry(
                        side,
                        toggle_entry.clone(),
                        super::super::selection::SelectionGesture::Toggle,
                        toggle_names.as_slice(),
                        cx,
                    );
                    pane.focus_browser_list(side, window, cx);
                }))
        })
        .child(
            div()
                .w(theme.metrics.icon_size)
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.accent)
                .child(kind_icon),
        )
        .child(
            div()
                .id(format!("files-entry-name-{name}"))
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .text_size(theme.text_body)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .whitespace_nowrap()
                .text_ellipsis()
                .tooltip(move |window, cx| Tooltip::new(name_tooltip.clone()).build(window, cx))
                .child(name),
        );
    if keyboard_active {
        row = row.aria_active_descendant();
    }
    if matches!(entry.kind, FileEntryKind::File | FileEntryKind::Directory) {
        let drag_payload = if selected {
            FileTransferDrag::new(
                cx.entity_id().as_u64(),
                side,
                source_directory,
                source_generation,
                Arc::clone(&selected_drag_entries),
                0,
            )
        } else {
            FileTransferDrag::single(
                cx.entity_id().as_u64(),
                side,
                source_directory,
                source_generation,
                entry,
            )
        };
        row = row.on_drag(drag_payload, move |payload, cursor_offset, _, app| {
            let count = payload.selected_count();
            app.new(move |_| FileDragPreview::new(count, cursor_offset, theme))
        });
        #[cfg(target_os = "windows")]
        {
            let drag_entity = cx.entity().clone();
            row = row.external_drag_payload(move |drag: &FileTransferDrag, _, app| {
                drag_entity.update(app, |pane, cx| pane.external_drag_payload(drag, cx))
            });
        }
    }
    if columns.permissions {
        let mut cell = div()
            .id(format!("files-permissions-{side}-{index}"))
            .w(px(76.))
            .flex_shrink_0()
            .text_right()
            .text_size(theme.text_xs)
            .text_color(theme.subtle)
            .font_family(mono_font_family.clone())
            .child(mode);
        if let Some(tooltip) = mode_tooltip {
            cell = cell.tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx));
        }
        row = row.child(cell);
    }
    if columns.size {
        row = row.child(
            div()
                .w(px(68.))
                .flex_shrink_0()
                .text_right()
                .text_size(theme.text_xs)
                .font_family(mono_font_family.clone())
                .text_color(theme.subtle)
                .child(size),
        );
    }
    if columns.modified {
        row = row.child(
            div()
                .id(format!("files-modified-{side}-{index}"))
                .w(px(92.))
                .flex_shrink_0()
                .overflow_hidden()
                .text_right()
                .text_size(theme.text_xs)
                .font_family(mono_font_family)
                .text_color(theme.subtle)
                .whitespace_nowrap()
                .text_ellipsis()
                .tooltip(move |window, cx| Tooltip::new(modified_tooltip.clone()).build(window, cx))
                .child(modified),
        );
    }
    row.context_menu(move |menu, _, app| {
        build_file_context_menu(
            menu,
            context_entity.clone(),
            context_snapshot.clone(),
            app,
        )
    })
    .into_any_element()
}

fn file_modified_timestamp(entry: &FileEntry) -> Option<DateTime<Utc>> {
    entry
        .modified
        .as_deref()
        .and_then(|value| value.parse::<i128>().ok())
        .and_then(|value| {
            let (seconds, nanos) = if matches!(&entry.endpoint, FileEndpoint::Container { .. }) {
                (value, 0)
            } else {
                (
                    value.div_euclid(1_000_000_000),
                    u32::try_from(value.rem_euclid(1_000_000_000)).ok()?,
                )
            };
            DateTime::<Utc>::from_timestamp(i64::try_from(seconds).ok()?, nanos)
        })
        .filter(|timestamp| (1..=9999).contains(&timestamp.year()))
}

fn format_file_modified(entry: &FileEntry) -> String {
    file_modified_timestamp(entry)
        .map(|timestamp| {
            let local = timestamp.with_timezone(&Local);
            if local.year() == Local::now().year() {
                local.format("%m-%d %H:%M").to_string()
            } else {
                local.format("%Y-%m-%d").to_string()
            }
        })
        .unwrap_or_else(|| "—".to_owned())
}

fn format_file_modified_tooltip(entry: &FileEntry) -> String {
    file_modified_timestamp(entry)
        .map(|timestamp| {
            timestamp
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        })
        .unwrap_or_else(|| locale::text("Modified time unavailable").to_string())
}

pub(super) fn render_empty_directory(
    side: usize,
    hidden_only: bool,
    theme: ThemeTokens,
    cx: &mut Context<FilesPane>,
) -> impl IntoElement {
    div()
        .flex_1()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme.metrics.gap)
        .px(theme.metrics.panel_padding)
        .text_color(theme.subtle)
        .child(
            Icon::new(IconName::FolderOpen)
                .size(theme.metrics.icon_size)
                .text_color(theme.muted),
        )
        .child(
            div()
                .text_size(theme.text_sm)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .child(if hidden_only {
                    locale::text("Only hidden items")
                } else {
                    locale::text("This directory is empty")
                }),
        )
        .child(if hidden_only {
            Button::new(format!("files-empty-show-hidden-{side}"))
                .compact()
                .ghost()
                .icon(IconName::Eye)
                .label(locale::text("Show hidden items"))
                .on_click(cx.listener(|pane, _: &ClickEvent, _, cx| pane.toggle_hidden_files(cx)))
        } else {
            Button::new(format!("files-empty-create-{side}"))
                .compact()
                .ghost()
                .icon(IconName::Plus)
                .label(locale::text("New folder"))
                .tooltip(locale::text("Create a folder in this directory"))
                .on_click(cx.listener(move |pane, _: &ClickEvent, window, cx| {
                    pane.activate_side(side, cx);
                    pane.prepare_create_directory(window, cx);
                }))
        })
}

pub(super) fn render_directory_state(
    icon: IconName,
    title: gpui_kit::SharedString,
    detail: gpui_kit::SharedString,
    accent_icon: bool,
    action: Option<AnyElement>,
    theme: ThemeTokens,
) -> impl IntoElement {
    div()
        .flex_1()
        .w_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme.metrics.gap)
        .px(theme.metrics.panel_padding)
        .text_color(theme.subtle)
        .child(
            Icon::new(icon)
                .size(theme.metrics.icon_size)
                .text_color(if accent_icon {
                    theme.accent
                } else {
                    theme.muted
                }),
        )
        .child(
            div()
                .text_size(theme.text_sm)
                .font_weight(gpui_kit::FontWeight::MEDIUM)
                .text_color(theme.foreground)
                .child(title),
        )
        .child(
            div()
                .w_full()
                .min_w(px(0.))
                .text_center()
                .text_size(theme.text_xs)
                .text_color(theme.subtle)
                .child(detail),
        )
        .when_some(action, |state, action| {
            state.child(div().pt(theme.metrics.gap / 2.).child(action))
        })
}

pub(in crate::features::files) fn entry_sort_key(entry: &FileEntry) -> u8 {
    match entry.kind {
        FileEntryKind::Directory => 0,
        FileEntryKind::File => 1,
        FileEntryKind::Symlink => 2,
        FileEntryKind::Other => 3,
    }
}

pub(in crate::features::files) fn compare_entries(
    left: &FileEntry,
    right: &FileEntry,
    sort: FileSort,
) -> Ordering {
    let kind_order = entry_sort_key(left).cmp(&entry_sort_key(right));
    if kind_order != Ordering::Equal {
        return kind_order;
    }
    let primary = match sort.column {
        FileSortColumn::Name => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
        FileSortColumn::Size => left.size.cmp(&right.size),
        FileSortColumn::Modified => {
            let left_modified = left
                .modified
                .as_deref()
                .and_then(|value| value.parse::<i128>().ok());
            let right_modified = right
                .modified
                .as_deref()
                .and_then(|value| value.parse::<i128>().ok());
            left_modified.cmp(&right_modified)
        }
    };
    let primary = if sort.descending {
        primary.reverse()
    } else {
        primary
    };
    primary
        .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        .then_with(|| left.name.cmp(&right.name))
}

pub(in crate::features::files) fn endpoint_path(endpoint: &FileEndpoint) -> String {
    match endpoint {
        FileEndpoint::Local { path } => path.to_string_lossy().into_owned(),
        FileEndpoint::Remote { path, .. } | FileEndpoint::Container { path, .. } => {
            path.as_str().to_owned()
        }
    }
}

pub(in crate::features::files) fn endpoint_for_path(
    endpoint: &FileEndpoint,
    draft: &str,
) -> AppResult<FileEndpoint> {
    let draft = draft.trim();
    if draft.is_empty() {
        return Err(AppError::invalid("The file path cannot be empty"));
    }
    match endpoint {
        FileEndpoint::Local { path } => {
            let target = PathBuf::from(draft);
            let target = if target.is_absolute() {
                target
            } else {
                path.join(target)
            };
            Ok(FileEndpoint::Local { path: target })
        }
        FileEndpoint::Remote { host_id, path } => {
            let target = resolve_remote_path(path.as_str(), draft, false)?;
            Ok(FileEndpoint::Remote {
                host_id: host_id.clone(),
                path: target,
            })
        }
        FileEndpoint::Container {
            host_id,
            runtime,
            container_id,
            path,
        } => {
            let target = resolve_remote_path(path.as_str(), draft, true)?;
            Ok(FileEndpoint::Container {
                host_id: host_id.clone(),
                runtime: *runtime,
                container_id: container_id.clone(),
                path: target,
            })
        }
    }
}

fn resolve_remote_path(base: &str, draft: &str, container: bool) -> AppResult<RemotePath> {
    let combined = if draft.starts_with('/') || base == "." || base.is_empty() {
        draft.to_owned()
    } else {
        format!("{}/{}", base.trim_end_matches('/'), draft)
    };
    let parsed = if container {
        RemotePath::parse_container(&combined)
    } else {
        normalize_remote_path(&combined)
    };
    parsed.map_err(|_| AppError::invalid("The remote path format is invalid or leaves the root directory"))
}

fn normalize_remote_path(value: &str) -> Result<RemotePath, dustterm_domain::files::FilePathError> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return RemotePath::parse(value);
    }
    let absolute = value.starts_with('/');
    let mut segments = Vec::<&str>::new();
    for segment in value.split('/') {
        match segment {
            "" | "." => {}
            ".." if segments.last().is_some_and(|last| *last != "..") => {
                segments.pop();
            }
            ".." if absolute => {}
            value => segments.push(value),
        }
    }
    let joined = segments.join("/");
    let normalized = if absolute {
        if joined.is_empty() {
            "/".to_owned()
        } else {
            format!("/{joined}")
        }
    } else if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    };
    RemotePath::parse(&normalized)
}

pub(in crate::features::files) fn is_hidden_entry(entry: &FileEntry) -> bool {
    entry.is_hidden || entry.name.starts_with('.')
}

#[cfg(test)]
#[path = "../../../../tests/unit/files_browser_projection.rs"]
mod tests;

#[cfg(test)]
#[path = "../../../../tests/unit/files_browser_metadata.rs"]
mod metadata_tests;

#[cfg(test)]
#[path = "../../../../tests/unit/files_context_menu_regressions.rs"]
mod context_menu_regression_tests;
