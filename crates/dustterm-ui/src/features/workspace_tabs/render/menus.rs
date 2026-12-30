//! Menus of tabs and tab groups.

use gpui_kit::{
    Context, Entity, SharedString, Window,
    assets::IconName,
    component::{
        Icon,
        menu::{PopupMenu, PopupMenuItem},
    },
    div, linear_color_stop, linear_gradient,
    prelude::*,
    px, rgb,
};
use dustterm_application::workspace::WorkspaceTabGroupColor;

use super::super::{
    GroupTabMoveDirection, WorkspaceNameEditTarget, WorkspaceTabEvent, WorkspaceTabKind,
    WorkspaceTabs, group_color_presets, tab_group_color_tint, workspace_file_context_action_events,
};
use super::color_dialog::open_custom_group_color_dialog;
use crate::theme::ThemeTokens;

const GROUP_COLOR_DOT_SIZE: f32 = 10.;

pub(super) fn event_item(
    entity: Entity<WorkspaceTabs>,
    label: impl Into<SharedString>,
    event: WorkspaceTabEvent,
) -> PopupMenuItem {
    PopupMenuItem::new(label).on_click(move |_, _, app| {
        let event = event.clone();
        entity.update(app, |_, cx| cx.emit(event));
    })
}

fn group_color_dot(color: Option<&WorkspaceTabGroupColor>, theme: ThemeTokens) -> gpui_kit::Div {
    let dot = div()
        .flex_none()
        .size(px(GROUP_COLOR_DOT_SIZE))
        .rounded_full();
    match color {
        None => dot
            .border_1()
            .border_color(theme.muted)
            .bg(theme.muted.opacity(0.22)),
        Some(_) => dot
            .border_1()
            .border_color(theme.border)
            .bg(tab_group_color_tint(color, theme)),
    }
}

fn custom_color_dot(
    current_custom: Option<&WorkspaceTabGroupColor>,
    theme: ThemeTokens,
) -> gpui_kit::Div {
    if let Some(custom) = current_custom {
        group_color_dot(Some(custom), theme)
    } else {
        div()
            .flex_none()
            .size(px(GROUP_COLOR_DOT_SIZE))
            .rounded_full()
            .border_1()
            .border_color(theme.border)
            .bg(linear_gradient(
                135.,
                linear_color_stop(rgb(0x3b82f6), 0.),
                linear_color_stop(rgb(0xec4899), 1.),
            ))
    }
}

pub(super) fn group_action_menu(
    entity: Entity<WorkspaceTabs>,
    group_id: String,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    let entity_for_menu = entity.clone();
    let menu_group_id = group_id.clone();
    move |menu, window, app| {
        let mut menu = crate::ui_popup::context_menu(menu, None);
        let (group, can_move_left, can_move_right, close_intent, close_outside_intent) = {
            let view = entity_for_menu.read(app);
            let Some(group) = view
                .groups
                .iter()
                .find(|group| group.id == menu_group_id)
                .cloned()
            else {
                return menu;
            };
            let (can_move_left, can_move_right) = view.can_move_group_step(&menu_group_id);
            let close_intent = view
                .close_group_intent(&menu_group_id)
                .filter(|intent| !intent.tab_ids().is_empty());
            let close_outside_intent = view
                .close_outside_group_intent(&menu_group_id)
                .filter(|intent| !intent.tab_ids().is_empty());
            (
                group,
                can_move_left,
                can_move_right,
                close_intent,
                close_outside_intent,
            )
        };
        let has_members = close_intent
            .as_ref()
            .is_some_and(|intent| !intent.tab_ids().is_empty());

        menu = menu.item(event_item(
            entity.clone(),
            if group.collapsed {
                crate::locale::text("Expand group")
            } else {
                crate::locale::text("Collapse group")
            },
            WorkspaceTabEvent::SetGroupCollapsed {
                group_id: group.id.clone(),
                collapsed: !group.collapsed,
            },
        ));

        let rename_entity = entity.clone();
        let rename_id = group.id.clone();
        menu = menu.item(
            PopupMenuItem::new(crate::locale::text("Rename group")).on_click(
                move |_, window, app| {
                    let group_id = rename_id.clone();
                    rename_entity.update(app, |tabs, cx| {
                        tabs.begin_group_rename(group_id, window, cx);
                    });
                },
            ),
        );

        let color_group_id = group.id.clone();
        let current_color = group.color.clone();
        let color_entity = entity.clone();
        menu = menu.separator().submenu(
            crate::locale::text("Group color"),
            window,
            app,
            move |submenu, _, _| {
                let mut submenu =
                    crate::ui_popup::context_menu(submenu, Some(px(176.)));
                for (label_en, preset_color) in group_color_presets() {
                    let is_selected = current_color == preset_color;
                    let label = crate::locale::text(label_en);
                    let dot_color = preset_color.clone();
                    let click_entity = color_entity.clone();
                    let event = WorkspaceTabEvent::SetGroupColor {
                        group_id: color_group_id.clone(),
                        color: preset_color,
                    };
                    submenu = submenu.item(
                        PopupMenuItem::element(move |window, cx| {
                            let item_theme = ThemeTokens::current(window, cx).for_workbench();
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(group_color_dot(dot_color.as_ref(), item_theme))
                                .child(label.clone())
                        })
                        .checked(is_selected)
                        .on_click(move |_, _, app| {
                            let event = event.clone();
                            click_entity.update(app, |_, cx| cx.emit(event));
                        }),
                    );
                }

                let current_custom = current_color
                    .as_ref()
                    .filter(|color| matches!(color, WorkspaceTabGroupColor::Custom(_)))
                    .cloned();
                let custom_hex_hint = current_custom.as_ref().and_then(|color| match color {
                    WorkspaceTabGroupColor::Custom(hex) => Some(hex.to_ascii_uppercase()),
                    _ => None,
                });
                let custom_selected = current_custom.is_some();
                let custom_entity = color_entity.clone();
                let custom_group_id = color_group_id.clone();
                submenu = submenu.separator().item(
                    PopupMenuItem::element(move |window, cx| {
                        let item_theme = ThemeTokens::current(window, cx).for_workbench();
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(custom_color_dot(current_custom.as_ref(), item_theme))
                                    .child(crate::locale::text("Custom color…")),
                            )
                            .when_some(custom_hex_hint.clone(), |row, hex| {
                                row.child(
                                    div()
                                        .flex_none()
                                        .text_size(item_theme.text_xs)
                                        .text_color(item_theme.muted)
                                        .child(hex),
                                )
                            })
                    })
                    .checked(custom_selected)
                    .on_click(move |_, window, app| {
                        let entity = custom_entity.clone();
                        let group_id = custom_group_id.clone();
                        window.defer(app, move |window, app| {
                            open_custom_group_color_dialog(entity, group_id, window, app);
                        });
                    }),
                );
                submenu
            },
        );

        if can_move_left {
            menu = menu.item(event_item(
                entity.clone(),
                crate::locale::text("Move group left"),
                WorkspaceTabEvent::MoveGroupStep {
                    group_id: group.id.clone(),
                    direction: GroupTabMoveDirection::Earlier,
                },
            ));
        }
        if can_move_right {
            menu = menu.item(event_item(
                entity.clone(),
                crate::locale::text("Move group right"),
                WorkspaceTabEvent::MoveGroupStep {
                    group_id: group.id.clone(),
                    direction: GroupTabMoveDirection::Later,
                },
            ));
        }

        menu = menu.separator();

        let ungroup = event_item(
            entity.clone(),
            if has_members {
                crate::locale::text("Ungroup tabs")
            } else {
                crate::locale::text("Delete empty group")
            },
            WorkspaceTabEvent::Ungroup(group.id.clone()),
        );
        menu = menu.item(if has_members {
            ungroup
        } else {
            ungroup.danger()
        });

        if let Some(close_intent) = close_intent {
            let close_entity = entity.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Close group tabs"))
                    .danger()
                    .on_click(move |_, window, app| {
                        let intent = close_intent.clone();
                        let close_entity = close_entity.clone();
                        window.defer(app, move |window, app| {
                            close_entity.update(app, |tabs, cx| {
                                tabs.request_close_batch(intent, window, cx);
                            });
                        });
                    }),
            );
        }
        if let Some(close_outside_intent) = close_outside_intent {
            let close_entity = entity.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Close tabs outside group"))
                    .danger()
                    .on_click(move |_, window, app| {
                        let intent = close_outside_intent.clone();
                        let close_entity = close_entity.clone();
                        window.defer(app, move |window, app| {
                            close_entity.update(app, |tabs, cx| {
                                tabs.request_close_batch(intent, window, cx);
                            });
                        });
                    }),
            );
        }
        menu
    }
}

pub(super) fn tab_action_menu(
    entity: Entity<WorkspaceTabs>,
    tab_id: dustterm_domain::identity::TabId,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    let view = entity.clone();
    let tab_for_rename = tab_id.clone();
    move |menu, window, app| {
        let mut menu = crate::ui_popup::context_menu(menu, None);
        let (
            current_group_id,
            target_groups,
            right_intent,
            others_intent,
            group_others_intent,
            can_move_group_tab_earlier,
            can_move_group_tab_later,
            exists,
            tab_kind,
            secondary_window,
            connected,
        ) = {
            let tabs = view.read(app);
            let selected_tab = tabs.projection.iter().find(|tab| tab.id == tab_for_rename);
            let exists = selected_tab.is_some();
            let current_group_id = selected_tab.and_then(|tab| tab.group_id.clone());
            let tab_kind = selected_tab.map(|tab| tab.kind.clone());
            let group_tab_ids = current_group_id
                .as_ref()
                .map(|group_id| {
                    tabs.projection
                        .iter()
                        .filter(|tab| tab.group_id.as_ref() == Some(group_id))
                        .map(|tab| tab.id.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let group_tab_position = group_tab_ids
                .iter()
                .position(|candidate| candidate == &tab_for_rename);
            let mut target_groups = tabs
                .groups
                .iter()
                .filter(|group| current_group_id.as_deref() != Some(group.id.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            target_groups.sort_by_key(|group| group.order);
            (
                current_group_id,
                target_groups,
                tabs.close_right_intent(&tab_for_rename)
                    .filter(|intent| !intent.tab_ids().is_empty()),
                tabs.close_others_intent(&tab_for_rename)
                    .filter(|intent| !intent.tab_ids().is_empty()),
                tabs.close_group_others_intent(&tab_for_rename)
                    .filter(|intent| !intent.tab_ids().is_empty()),
                group_tab_position.is_some_and(|position| position > 0),
                group_tab_position.is_some_and(|position| position + 1 < group_tab_ids.len()),
                exists,
                tab_kind,
                tabs.secondary_window,
                tabs.connections.get(&tab_for_rename).copied(),
            )
        };
        if !exists {
            return menu;
        }
        if let Some(kind) = tab_kind.as_ref().filter(|kind| kind.is_transient()) {
            let close_label = match kind {
                WorkspaceTabKind::SftpWorkbench => crate::locale::text("Close workbench"),
                WorkspaceTabKind::Preferences => crate::locale::text("Close settings"),
                _ => crate::locale::text("Close"),
            };
            let close_entity = view.clone();
            let close_id = tab_for_rename.clone();
            return menu.item(PopupMenuItem::new(close_label).icon(IconName::X).danger().on_click(
                move |_, window, app| {
                    let tab_id = close_id.clone();
                    let close_entity = close_entity.clone();
                    window.defer(app, move |window, app| {
                        close_entity.update(app, |tabs, cx| {
                            tabs.request_close_tab(tab_id, window, cx);
                        });
                    });
                },
            ));
        }
        if tab_kind == Some(WorkspaceTabKind::Terminal) {
            let label = if secondary_window {
                crate::locale::text("Move to main window")
            } else {
                crate::locale::text("Move to new window")
            };
            menu = menu.item(event_item(
                view.clone(),
                label,
                WorkspaceTabEvent::TransferWindow(tab_for_rename.clone()),
            ).icon(IconName::AppWindow));
            menu = menu.item(event_item(
                view.clone(),
                crate::locale::text("Duplicate tab"),
                WorkspaceTabEvent::Duplicate(tab_for_rename.clone()),
            ).icon(IconName::CopyPlus));
        }
        if let Some(tab_kind) = tab_kind {
            for event in workspace_file_context_action_events(&tab_kind, &tab_for_rename) {
                let WorkspaceTabEvent::FileAction { action, .. } = &event else {
                    continue;
                };
                let (label_en, icon) = match action {
                    super::super::WorkspaceFileTabAction::CopyFullPath => {
                        ("Copy full path", IconName::Copy)
                    }
                    super::super::WorkspaceFileTabAction::Reload => ("Reload", IconName::RefreshCw),
                };
                menu = menu.item(event_item(
                    view.clone(),
                    crate::locale::text(label_en),
                    event,
                ).icon(icon));
            }
        }
        let rename_entity = view.clone();
        let rename_id = tab_for_rename.clone();
        menu = menu.item(PopupMenuItem::new(crate::locale::text("Rename")).icon(IconName::Pencil).on_click(
            move |_, window, app| {
                let tab_id = rename_id.clone();
                rename_entity.update(app, |tabs, cx| {
                    tabs.begin_tab_rename(tab_id, window, cx);
                });
            },
        ));

        menu = menu.separator();

        let create_entity = view.clone();
        let create_tab_id = tab_for_rename.clone();
        menu = menu.item(
            PopupMenuItem::new(crate::locale::text("Create group from tab")).icon(IconName::FolderPlus).on_click(
                move |_, window, app| {
                    let tab_id = create_tab_id.clone();
                    create_entity.update(app, |tabs, cx| {
                        tabs.begin_name_edit(
                            WorkspaceNameEditTarget::CreateGroup { tab_id },
                            String::new(),
                            crate::locale::text("Group name"),
                            window,
                            cx,
                        );
                    });
                },
            ),
        );

        if current_group_id.is_some() {
            menu = menu.item(event_item(
                view.clone(),
                crate::locale::text("Move out of group"),
                WorkspaceTabEvent::MoveToGroup {
                    tab_id: tab_for_rename.clone(),
                    group_id: None,
                },
            ).icon(IconName::FolderOutput));
        }
        if !target_groups.is_empty() {
            let move_entity = view.clone();
            let move_tab_id = tab_for_rename.clone();
            menu = menu.submenu_with_icon(
                Some(Icon::new(IconName::FolderInput)),
                crate::locale::text("Move to group"),
                window,
                app,
                move |submenu, _, _| {
                    let mut submenu = crate::ui_popup::context_menu(submenu, None);
                    for group in &target_groups {
                        let dot_color = group.color.clone();
                        let title = group.title.clone();
                        let click_entity = move_entity.clone();
                        let event = WorkspaceTabEvent::MoveToGroup {
                            tab_id: move_tab_id.clone(),
                            group_id: Some(group.id.clone()),
                        };
                        submenu = submenu.item(
                            PopupMenuItem::element(move |window, cx| {
                                let item_theme = ThemeTokens::current(window, cx).for_workbench();
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(group_color_dot(dot_color.as_ref(), item_theme))
                                    .child(title.clone())
                            })
                            .on_click(move |_, _, app| {
                                let event = event.clone();
                                click_entity.update(app, |_, cx| cx.emit(event));
                            }),
                        );
                    }
                    submenu
                },
            );
        }

        if let Some(group_id) = current_group_id.as_ref() {
            if can_move_group_tab_earlier {
                menu = menu.item(event_item(
                    view.clone(),
                    crate::locale::text("Move left in group"),
                    WorkspaceTabEvent::MoveWithinGroup {
                        tab_id: tab_for_rename.clone(),
                        group_id: group_id.clone(),
                        direction: GroupTabMoveDirection::Earlier,
                    },
                ).icon(IconName::ArrowLeft));
            }
            if can_move_group_tab_later {
                menu = menu.item(event_item(
                    view.clone(),
                    crate::locale::text("Move right in group"),
                    WorkspaceTabEvent::MoveWithinGroup {
                        tab_id: tab_for_rename.clone(),
                        group_id: group_id.clone(),
                        direction: GroupTabMoveDirection::Later,
                    },
                ).icon(IconName::ArrowRight));
            }
        }

        menu = menu.separator();

        if let Some(connected) = connected {
            menu = menu.item(
                event_item(
                    view.clone(),
                    crate::locale::text("Disconnect"),
                    WorkspaceTabEvent::Disconnect(tab_for_rename.clone()),
                )
                .icon(IconName::Unplug)
                .disabled(!connected),
            );
        }

        let close_entity = view.clone();
        let close_id = tab_for_rename.clone();
        menu = menu.item(
            PopupMenuItem::new(crate::locale::text("Close")).icon(IconName::X)
                .danger()
                .on_click(move |_, window, app| {
                    let tab_id = close_id.clone();
                    let close_entity = close_entity.clone();
                    window.defer(app, move |window, app| {
                        close_entity.update(app, |tabs, cx| {
                            tabs.request_close_tab(tab_id, window, cx);
                        });
                    });
                }),
        );

        if let Some(intent) = group_others_intent {
            let group_others_entity = view.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Close other tabs in group")).icon(IconName::ListX)
                    .danger()
                    .on_click(move |_, window, app| {
                        let intent = intent.clone();
                        let group_others_entity = group_others_entity.clone();
                        window.defer(app, move |window, app| {
                            group_others_entity.update(app, |tabs, cx| {
                                tabs.request_close_batch(intent, window, cx);
                            });
                        });
                    }),
            );
        }

        if let Some(intent) = right_intent {
            let right_entity = view.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Close tabs to the right")).icon(IconName::ArrowRightToLine)
                    .danger()
                    .on_click(move |_, window, app| {
                        let intent = intent.clone();
                        let right_entity = right_entity.clone();
                        window.defer(app, move |window, app| {
                            right_entity.update(app, |tabs, cx| {
                                tabs.request_close_batch(intent, window, cx);
                            });
                        });
                    }),
            );
        }
        if let Some(intent) = others_intent {
            let others_entity = view.clone();
            menu = menu.item(
                PopupMenuItem::new(crate::locale::text("Close other tabs")).icon(IconName::CopyX)
                    .danger()
                    .on_click(move |_, window, app| {
                        let intent = intent.clone();
                        let others_entity = others_entity.clone();
                        window.defer(app, move |window, app| {
                            others_entity.update(app, |tabs, cx| {
                                tabs.request_close_batch(intent, window, cx);
                            });
                        });
                    }),
            );
        }
        menu
    }
}

pub(super) fn tab_kind_label(kind: &WorkspaceTabKind) -> SharedString {
    match kind {
        WorkspaceTabKind::Terminal => crate::locale::text("Terminal"),
        WorkspaceTabKind::SftpTransfer => crate::locale::text("Transfer"),
        WorkspaceTabKind::SftpWorkbench => crate::locale::text("SFTP"),
        WorkspaceTabKind::FileWorkspace => crate::locale::text("File workspace"),
        WorkspaceTabKind::WorkspaceFile => crate::locale::text("File"),
        WorkspaceTabKind::Preferences => crate::locale::text("Settings"),
        WorkspaceTabKind::Extension(name) => crate::locale::text(name),
        WorkspaceTabKind::Unsupported(name) => crate::locale::text(format!("Unsupported: {name}")),
    }
}
