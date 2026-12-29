//! Draws the toolbar in all six zones: buttons, dragging, menus and overflow. All zones share one
//! set of rules, so a moved button keeps working the same way.

use std::collections::BTreeSet;

use gpui_kit::{
    Anchor, AnyElement, App, AppContext as _, ClickEvent, Context, DismissEvent, Div, Entity,
    Focusable as _, IntoElement, Render, SharedString, Stateful, Window,
    assets::IconName,
    base::Selectable as _,
    component::{
        Disableable as _, Icon, WindowExt as _,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
        popover::Popover,
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px,
};
use dustterm_application::preferences::{
    ToolRailSettings, ToolRailToolId, ToolbarItemId, ToolbarZone, WorkbenchActionItemId,
};
use dustterm_domain::preferences::ConfigurationMode;

use crate::{
    features::{
        connections::HostNavigationEvent,
    },
    panels::tools::{ToolPanels, ToolPresentation},
    theme::ThemeTokens,
};

use super::RootView;

pub(super) const TOP_BAR_TOOLBAR_BUTTON_SIZE: f32 = 26.0;
const CREATE_HOST_MENU_BASE_WIDTH: f32 = 184.0;
const OVERFLOW_MENU_BASE_WIDTH: f32 = 200.0;
const MENU_FONT_BASE_SIZE: f32 = 14.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ToolbarChromeDrag {
    pub(super) item: ToolbarItemId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct ToolbarZoneEntries {
    pub(super) top_left: Vec<ToolbarItemId>,
    pub(super) top_right: Vec<ToolbarItemId>,
    pub(super) left_bottom: Vec<ToolbarItemId>,
    pub(super) left_bottom_right: Vec<ToolbarItemId>,
    pub(super) right_main: Vec<ToolbarItemId>,
    pub(super) right_bottom: Vec<ToolbarItemId>,
}

impl ToolbarZoneEntries {
    pub(super) fn right_rail_is_empty(&self) -> bool {
        self.right_main.is_empty() && self.right_bottom.is_empty()
    }
}

#[derive(Clone)]
pub(super) struct ToolbarRenderContext {
    pub(super) compact_width: bool,
    pub(super) compact_panels: bool,
    pub(super) compact_active_tool: Option<ToolRailToolId>,
    pub(super) panels: super::workbench::ToolRailPanelSlots,
    pub(super) preferences_selected: bool,
    pub(super) sftp_workbench_selected: bool,
    pub(super) command_palette_tooltip: SharedString,
    pub(super) sidebar_toggle_label: SharedString,
    pub(super) rail_button_height: f32,
    pub(super) toolbar_locked: bool,
    pub(super) theme: ThemeTokens,
}

pub(super) fn project_toolbar_zones(
    settings: &ToolRailSettings,
    mut is_open_tool: impl FnMut(ToolRailToolId) -> bool,
    mut is_visible: impl FnMut(ToolbarItemId) -> bool,
) -> ToolbarZoneEntries {
    let mut entries = ToolbarZoneEntries::default();
    let mut seen = BTreeSet::new();
    for item in settings.order.iter().copied() {
        if !seen.insert(item) {
            continue;
        }
        if matches!(item, ToolbarItemId::Tool(ToolRailToolId::Context)) {
            continue;
        }
        let open_hidden_tool = matches!(item, ToolbarItemId::Tool(tool) if is_open_tool(tool));
        if (settings.is_hidden(item) && !open_hidden_tool) || !is_visible(item) {
            continue;
        }
        match settings.effective_zone(item) {
            ToolbarZone::TopLeft => entries.top_left.push(item),
            ToolbarZone::TopRight => entries.top_right.push(item),
            ToolbarZone::LeftBottom => entries.left_bottom.push(item),
            ToolbarZone::LeftBottomRight => entries.left_bottom_right.push(item),
            ToolbarZone::RightMain => entries.right_main.push(item),
            ToolbarZone::RightBottom => entries.right_bottom.push(item),
        }
    }
    entries
}

pub(crate) fn builtin_action_presentation(action: WorkbenchActionItemId) -> ToolPresentation {
    match action {
        WorkbenchActionItemId::ToggleHostSidebar => ToolPresentation::new(
            crate::locale::text("Toggle host sidebar"),
            crate::locale::text("Show or hide the left host sidebar"),
            IconName::PanelLeft,
        ),
        WorkbenchActionItemId::CommandPalette => ToolPresentation::new(
            crate::locale::text("Command Palette"),
            crate::locale::text("Quickly search hosts, tabs, commands, and workflows"),
            IconName::Search,
        ),
        WorkbenchActionItemId::Settings => ToolPresentation::new(
            crate::locale::text("Settings"),
            crate::locale::text("Open the application settings and preferences tab"),
            IconName::Settings,
        ),
        WorkbenchActionItemId::CreateHost => ToolPresentation::new(
            crate::locale::text("New or import"),
            crate::locale::text("Create a host, local host, group, or import SSH Config"),
            IconName::Plus,
        ),
        WorkbenchActionItemId::SftpWorkbench => ToolPresentation::new(
            crate::locale::text("SFTP workbench"),
            crate::locale::text("Open the dual-pane file browser and SFTP transfer workbench"),
            IconName::ArrowLeftRight,
        ),
        WorkbenchActionItemId::KeyVault => ToolPresentation::new(
            crate::locale::text("Key vault padlock"),
            crate::locale::text(
                "Appears after a master password or a security key is turned on. A click locks or unlocks the key vault",
            ),
            IconName::Lock,
        ),
    }
}

#[allow(dead_code)]
pub(super) fn toolbar_item_presentation(
    item: ToolbarItemId,
    tool_instances: &ToolPanels,
) -> Option<ToolPresentation> {
    match item {
        ToolbarItemId::Action(action) => Some(builtin_action_presentation(action)),
        ToolbarItemId::Tool(tool) => tool_instances.presentation(tool),
    }
}

pub(super) fn render_toolbar_zone_elements(
    root: &RootView,
    zone: ToolbarZone,
    items: &[ToolbarItemId],
    max_slots: usize,
    ctx: &ToolbarRenderContext,
    cx: &mut Context<RootView>,
) -> Vec<AnyElement> {
    let (visible, overflow) = super::workbench_layout::partition_toolbar_overflow(items, max_slots);
    let mut elements = Vec::with_capacity(visible.len() + usize::from(!overflow.is_empty()));
    for item in visible.iter().copied() {
        if let Some(element) = render_toolbar_item_button(root, item, zone, ctx, cx) {
            elements.push(element);
        }
    }
    if !overflow.is_empty() {
        elements.push(render_toolbar_overflow_button(
            root, zone, overflow, ctx, cx,
        ));
    }
    elements
}

pub(super) fn render_toolbar_item_button(
    root: &RootView,
    item: ToolbarItemId,
    zone: ToolbarZone,
    ctx: &ToolbarRenderContext,
    cx: &mut Context<RootView>,
) -> Option<AnyElement> {
    let (button, preview_icon, preview_label) = match item {
        ToolbarItemId::Action(WorkbenchActionItemId::ToggleHostSidebar) => {
            let presentation =
                builtin_action_presentation(WorkbenchActionItemId::ToggleHostSidebar);
            let label = ctx.sidebar_toggle_label.clone();
            let compact_width = ctx.compact_width;
            let button = apply_zone_button_style(
                Button::new("workbench-toggle-host-sidebar")
                    .debug_selector(|| "workbench-toggle-host-sidebar".into())
                    .icon(IconName::PanelLeft)
                    .accessibility_label(label.clone())
                    .tooltip(label)
                    .tab_stop(true),
                zone,
                false,
                ctx,
                cx,
            )
            .on_click(cx.listener(move |root, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                root.toggle_host_sidebar_from_toolbar(compact_width, window, cx);
            }))
            .into_any_element();
            (button, presentation.icon(), presentation.label())
        }
        ToolbarItemId::Action(WorkbenchActionItemId::CommandPalette) => {
            let presentation = builtin_action_presentation(WorkbenchActionItemId::CommandPalette);
            let tooltip = ctx.command_palette_tooltip.clone();
            let button = apply_zone_button_style(
                Button::new("workbench-command-palette")
                    .debug_selector(|| "workbench-command-palette".into())
                    .icon(IconName::Search)
                    .accessibility_label(tooltip.clone())
                    .tooltip(tooltip)
                    .tab_stop(true),
                zone,
                false,
                ctx,
                cx,
            )
            .on_click(cx.listener(|root, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                trigger_command_palette(root, window, cx);
            }))
            .into_any_element();
            (button, presentation.icon(), presentation.label())
        }
        ToolbarItemId::Action(WorkbenchActionItemId::Settings) => {
            let presentation = builtin_action_presentation(WorkbenchActionItemId::Settings);
            let label = presentation.label();
            let button = apply_zone_button_style(
                Button::new("workbench-open-preferences")
                    .debug_selector(|| "workbench-open-preferences".into())
                    .icon(IconName::Settings)
                    .accessibility_label(label.clone())
                    .tooltip(label.clone())
                    .tab_stop(true),
                zone,
                ctx.preferences_selected,
                ctx,
                cx,
            )
            .on_click(cx.listener(|root, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                open_preferences_from_toolbar(root, window, cx);
            }))
            .into_any_element();
            (button, presentation.icon(), label)
        }
        ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench) => {
            let presentation = builtin_action_presentation(WorkbenchActionItemId::SftpWorkbench);
            let label = presentation.label();
            let button = apply_zone_button_style(
                Button::new("workbench-sftp-workbench")
                    .debug_selector(|| "workbench-sftp-workbench".into())
                    .icon(IconName::ArrowLeftRight)
                    .accessibility_label(label.clone())
                    .tooltip(label.clone())
                    .tab_stop(true),
                zone,
                ctx.sftp_workbench_selected,
                ctx,
                cx,
            )
            .on_click(cx.listener(|root, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                root.open_shared_sftp_workbench(window, cx);
            }))
            .into_any_element();
            (button, presentation.icon(), label)
        }
        ToolbarItemId::Action(WorkbenchActionItemId::KeyVault) => {
            let presentation = builtin_action_presentation(WorkbenchActionItemId::KeyVault);
            let unlocked = root.key_vault_unlocked?;
            let button = apply_zone_button_style(
                Button::new("workbench-key-vault")
                    .debug_selector(|| "workbench-key-vault".into())
                    .icon(Icon::new(key_vault_icon(unlocked)).text_color(if unlocked {
                        ctx.theme.accent
                    } else {
                        ctx.theme.muted
                    }))
                    .accessibility_label(key_vault_action(unlocked))
                    .tab_stop(true),
                zone,
                false,
                ctx,
                cx,
            )
            .on_click(cx.listener(|root, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                root.toggle_key_vault(cx);
            }));
            let keys = root.services.vault_keys.clone();
            // Made when it is shown, because the time left changes.
            let button = div()
                .id("workbench-key-vault-tooltip")
                .tooltip(move |window, cx| {
                    let left = keys.as_ref().and_then(|keys| keys.time_to_lock());
                    Tooltip::new(super::key_vault::tooltip(left)).build(window, cx)
                })
                .child(button)
                .into_any_element();
            (button, presentation.icon(), presentation.label())
        }
        ToolbarItemId::Action(WorkbenchActionItemId::CreateHost) => {
            let presentation = builtin_action_presentation(WorkbenchActionItemId::CreateHost);
            (
                render_create_host_button(root, zone, ctx, cx),
                presentation.icon(),
                presentation.label(),
            )
        }
        ToolbarItemId::Tool(tool) => {
            let presentation = root.tool_instances.presentation(tool)?;
            let selected = toolbar_item_is_active(root, ToolbarItemId::Tool(tool), ctx);
            let toggled = if ctx.compact_panels {
                root.tool_rail_state.contains_open_tool(tool)
            } else {
                selected
            };
            let label = presentation.label();
            let compact_active_tool = ctx.compact_active_tool;
            let compact_panels = ctx.compact_panels;
            let button = apply_zone_button_style(
                Button::new(super::workbench::tool_rail_button_id(tool))
                    .icon(gpui_kit::component::Icon::new(presentation.icon()))
                    .accessibility_label(label.clone())
                    .tooltip(label.clone())
                    .tab_stop(true)
                    .toggled(toggled),
                zone,
                selected,
                ctx,
                cx,
            )
            .on_click(cx.listener(move |root, _: &ClickEvent, window, cx| {
                cx.stop_propagation();
                root.activate_compact_tool_rail_panel(
                    tool,
                    compact_active_tool,
                    compact_panels,
                    window,
                    cx,
                );
            }))
            .into_any_element();
            (button, presentation.icon(), label)
        }
    };

    Some(wrap_draggable_toolbar_item(
        button,
        item,
        zone,
        preview_icon,
        preview_label,
        ctx,
        cx,
    ))
}

fn wrap_draggable_toolbar_item(
    button: AnyElement,
    item: ToolbarItemId,
    zone: ToolbarZone,
    preview_icon: IconName,
    preview_label: SharedString,
    ctx: &ToolbarRenderContext,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let locked = ctx.toolbar_locked;
    let theme = ctx.theme;
    let root_entity = cx.entity();
    let is_create_host = matches!(
        item,
        ToolbarItemId::Action(WorkbenchActionItemId::CreateHost)
    );

    div()
        .id(format!("workbench-toolbar-slot-{}", item.as_str()))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme.control_radius)
        .when(is_create_host, |slot| {
            slot.capture_any_mouse_down(cx.listener(|root, _, _, _| {
                root.suppress_next_create_host_click = root.create_host_menu_open;
            }))
        })
        .when(!locked, move |slot| {
            let drag_root = root_entity.clone();
            let drag_icon = preview_icon.clone();
            let drag_label = preview_label.clone();
            slot.on_drag(ToolbarChromeDrag { item }, move |_, _, _, app| {
                let preview = app.new(|_| {
                    ToolbarChromeDragPreview::new(drag_icon.clone(), drag_label.clone(), theme)
                });
                drag_root.update(app, |root, cx| {
                    root.begin_toolbar_drag(item, &preview, cx);
                });
                preview
            })
        })
        .can_drop(move |dragged, _, _| {
            !locked
                && dragged
                    .downcast_ref::<ToolbarChromeDrag>()
                    .is_some_and(|drag| drag.item.allows_zone(zone))
        })
        .drag_over::<ToolbarChromeDrag>(move |style, dragged, _, _| {
            if !locked && dragged.item != item && dragged.item.allows_zone(zone) {
                style.bg(theme.accent.opacity(0.22))
            } else {
                style
            }
        })
        .on_drop(
            cx.listener(move |root, dragged: &ToolbarChromeDrag, _, cx| {
                root.reorder_toolbar_item_onto(dragged.item, item, zone, cx);
            }),
        )
        .child(button)
        .into_any_element()
}

pub(super) fn attach_toolbar_zone_drop_target(
    container: Stateful<Div>,
    zone: ToolbarZone,
    locked: bool,
    theme: ThemeTokens,
    cx: &mut Context<RootView>,
) -> Stateful<Div> {
    container
        .can_drop(move |dragged, _, _| {
            !locked
                && dragged
                    .downcast_ref::<ToolbarChromeDrag>()
                    .is_some_and(|drag| drag.item.allows_zone(zone))
        })
        .drag_over::<ToolbarChromeDrag>(move |style, dragged, _, _| {
            if !locked && dragged.item.allows_zone(zone) {
                style
                    .rounded(theme.control_radius)
                    .bg(theme.accent.opacity(0.12))
            } else {
                style
            }
        })
        .on_drop(
            cx.listener(move |root, dragged: &ToolbarChromeDrag, _, cx| {
                root.reorder_toolbar_item_to_zone_end(dragged.item, zone, cx);
            }),
        )
}

pub(super) fn render_toolbar_overflow_button(
    root: &RootView,
    zone: ToolbarZone,
    overflow_items: &[ToolbarItemId],
    ctx: &ToolbarRenderContext,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let has_active = overflow_items
        .iter()
        .copied()
        .any(|item| toolbar_item_is_active(root, item, ctx));
    let label = crate::locale::text("More tools and actions");
    let button_id = toolbar_overflow_button_id(zone);
    let button = apply_zone_button_style(
        Button::new(button_id)
            .debug_selector(move || button_id.into())
            .icon(IconName::Ellipsis)
            .accessibility_label(label.clone())
            .tooltip(label)
            .tab_stop(true),
        zone,
        has_active,
        ctx,
        cx,
    );

    let root_entity = cx.entity();
    let overflow_items = overflow_items.to_vec();
    let menu_ctx = ctx.clone();
    let menu_min_width = scaled_menu_width(OVERFLOW_MENU_BASE_WIDTH, ctx.theme);

    button
        .dropdown_menu_with_anchor(toolbar_menu_anchor(zone), move |menu, window, app| {
            let mut menu =
                crate::ui_popup::dropdown_menu(menu).min_w(menu_min_width);
            for item in overflow_items.iter().copied() {
                menu = append_overflow_menu_item(menu, item, &root_entity, &menu_ctx, window, app);
            }
            menu
        })
        .into_any_element()
}

fn append_overflow_menu_item(
    menu: PopupMenu,
    item: ToolbarItemId,
    root_entity: &Entity<RootView>,
    ctx: &ToolbarRenderContext,
    window: &mut Window,
    app: &mut Context<PopupMenu>,
) -> PopupMenu {
    match item {
        ToolbarItemId::Action(WorkbenchActionItemId::CreateHost) => {
            let live_can_edit = {
                let live_root = root_entity.read(app);
                live_root.connections_panel.is_some()
                    && live_root.configuration_recovery.mode != ConfigurationMode::ReadOnlyRecovery
            };
            let create_label =
                builtin_action_presentation(WorkbenchActionItemId::CreateHost).label();
            if !live_can_edit {
                menu.item(
                    PopupMenuItem::new(create_label)
                        .icon(IconName::Plus)
                        .disabled(true),
                )
            } else {
                let submenu_root = root_entity.clone();
                let theme = ctx.theme;
                menu.submenu_with_icon(
                    Some(Icon::new(IconName::Plus)),
                    create_label,
                    window,
                    app,
                    move |submenu, _, submenu_app| {
                        populate_create_host_menu(submenu, submenu_root.clone(), theme, submenu_app)
                    },
                )
            }
        }
        ToolbarItemId::Action(WorkbenchActionItemId::ToggleHostSidebar) => {
            let click_root = root_entity.clone();
            let compact_width = ctx.compact_width;
            menu.item(
                PopupMenuItem::new(ctx.sidebar_toggle_label.clone())
                    .icon(IconName::PanelLeft)
                    .checked(false)
                    .on_click(move |_, window, app| {
                        defer_root_action(
                            click_root.clone(),
                            window,
                            app,
                            move |root, window, cx| {
                                root.toggle_host_sidebar_from_toolbar(compact_width, window, cx);
                            },
                        );
                    }),
            )
        }
        ToolbarItemId::Action(WorkbenchActionItemId::CommandPalette) => {
            let click_root = root_entity.clone();
            menu.item(
                PopupMenuItem::new(ctx.command_palette_tooltip.clone())
                    .icon(IconName::Search)
                    .checked(false)
                    .on_click(move |_, window, app| {
                        defer_root_action(click_root.clone(), window, app, trigger_command_palette);
                    }),
            )
        }
        ToolbarItemId::Action(WorkbenchActionItemId::Settings) => {
            let click_root = root_entity.clone();
            let settings_label =
                builtin_action_presentation(WorkbenchActionItemId::Settings).label();
            menu.item(
                PopupMenuItem::new(settings_label)
                    .icon(IconName::Settings)
                    .checked(ctx.preferences_selected)
                    .on_click(move |_, window, app| {
                        defer_root_action(
                            click_root.clone(),
                            window,
                            app,
                            open_preferences_from_toolbar,
                        );
                    }),
            )
        }
        ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench) => {
            let click_root = root_entity.clone();
            let sftp_label =
                builtin_action_presentation(WorkbenchActionItemId::SftpWorkbench).label();
            menu.item(
                PopupMenuItem::new(sftp_label)
                    .icon(IconName::ArrowLeftRight)
                    .checked(ctx.sftp_workbench_selected)
                    .on_click(move |_, window, app| {
                        defer_root_action(click_root.clone(), window, app, |root, window, cx| {
                            root.open_shared_sftp_workbench(window, cx);
                        });
                    }),
            )
        }
        ToolbarItemId::Action(WorkbenchActionItemId::KeyVault) => {
            let Some(unlocked) = root_entity.read(app).key_vault_unlocked else {
                return menu;
            };
            let click_root = root_entity.clone();
            menu.item(
                PopupMenuItem::new(key_vault_action(unlocked))
                    .icon(key_vault_icon(unlocked))
                    .on_click(move |_, window, app| {
                        defer_root_action(click_root.clone(), window, app, |root, _, cx| {
                            root.toggle_key_vault(cx);
                        });
                    }),
            )
        }
        ToolbarItemId::Tool(tool) => {
            let Some((presentation, is_active)) = ({
                let live_root = root_entity.read(app);
                live_root
                    .tool_instances
                    .presentation(tool)
                    .map(|presentation| {
                        let active =
                            toolbar_item_is_active(live_root, ToolbarItemId::Tool(tool), ctx);
                        (presentation, active)
                    })
            }) else {
                return menu;
            };
            let click_root = root_entity.clone();
            let compact_active_tool = ctx.compact_active_tool;
            let compact_panels = ctx.compact_panels;
            menu.item(
                PopupMenuItem::new(presentation.label())
                    .icon(gpui_kit::component::Icon::new(presentation.icon()))
                    .checked(is_active)
                    .on_click(move |_, window, app| {
                        defer_root_action(
                            click_root.clone(),
                            window,
                            app,
                            move |root, window, cx| {
                                root.activate_compact_tool_rail_panel(
                                    tool,
                                    compact_active_tool,
                                    compact_panels,
                                    window,
                                    cx,
                                );
                            },
                        );
                    }),
            )
        }
    }
}

fn key_vault_icon(unlocked: bool) -> IconName {
    if unlocked { IconName::LockOpen } else { IconName::Lock }
}

fn key_vault_action(unlocked: bool) -> SharedString {
    if unlocked {
        crate::locale::text("Lock the key vault")
    } else {
        crate::locale::text("Unlock the key vault")
    }
}

fn apply_zone_button_style(
    button: Button,
    zone: ToolbarZone,
    selected: bool,
    ctx: &ToolbarRenderContext,
    cx: &App,
) -> Button {
    match zone {
        ToolbarZone::TopLeft | ToolbarZone::TopRight => button
            .compact()
            .ghost()
            .w(px(TOP_BAR_TOOLBAR_BUTTON_SIZE))
            .h(px(TOP_BAR_TOOLBAR_BUTTON_SIZE))
            .flex_none()
            .selected(selected),
        ToolbarZone::LeftBottom | ToolbarZone::LeftBottomRight => button
            .compact()
            .ghost()
            .w(ctx.theme.metrics.control_height)
            .h(ctx.theme.metrics.control_height)
            .flex_none()
            .selected(selected),
        ToolbarZone::RightMain | ToolbarZone::RightBottom => button
            .compact()
            .ghost()
            .w(px(ctx.rail_button_height))
            .h(px(ctx.rail_button_height))
            .flex_none()
            .selected(selected)
            .custom(ctx.theme.rail_button_variant(selected, cx)),
    }
}

fn toolbar_menu_anchor(zone: ToolbarZone) -> Anchor {
    match zone {
        ToolbarZone::TopLeft => Anchor::TopLeft,
        ToolbarZone::TopRight | ToolbarZone::RightMain => Anchor::TopRight,
        ToolbarZone::LeftBottom => Anchor::BottomLeft,
        ToolbarZone::LeftBottomRight | ToolbarZone::RightBottom => Anchor::BottomRight,
    }
}

fn toolbar_overflow_button_id(zone: ToolbarZone) -> &'static str {
    match zone {
        ToolbarZone::TopLeft => "workbench-toolbar-overflow-top-left",
        ToolbarZone::TopRight => "workbench-toolbar-overflow-top-right",
        ToolbarZone::LeftBottom => "workbench-toolbar-overflow-left-bottom",
        ToolbarZone::LeftBottomRight => "workbench-toolbar-overflow-left-bottom-right",
        ToolbarZone::RightMain => "workbench-toolbar-overflow-right-main",
        ToolbarZone::RightBottom => "workbench-toolbar-overflow-right-bottom",
    }
}

fn toolbar_item_is_active(
    root: &RootView,
    item: ToolbarItemId,
    ctx: &ToolbarRenderContext,
) -> bool {
    match item {
        ToolbarItemId::Action(WorkbenchActionItemId::Settings) => ctx.preferences_selected,
        ToolbarItemId::Action(WorkbenchActionItemId::SftpWorkbench) => ctx.sftp_workbench_selected,
        ToolbarItemId::Action(
            WorkbenchActionItemId::ToggleHostSidebar
            | WorkbenchActionItemId::CommandPalette
            | WorkbenchActionItemId::KeyVault
            | WorkbenchActionItemId::CreateHost,
        ) => false,
        ToolbarItemId::Tool(tool) => {
            if ctx.compact_panels {
                root.compact_tool_drawer_open && ctx.compact_active_tool == Some(tool)
            } else {
                super::workbench::tool_is_in_panel_slots(tool, ctx.panels)
            }
        }
    }
}

fn open_preferences_from_toolbar(
    root: &mut RootView,
    window: &mut Window,
    cx: &mut Context<RootView>,
) {
    root.close_create_host_menu();
    if root.compact_host_drawer_open {
        root.close_compact_drawer(window, cx);
    }
    root.open_preferences_tab(window, cx);
}

fn trigger_command_palette(root: &mut RootView, window: &mut Window, cx: &mut Context<RootView>) {
    root.close_create_host_menu();
    if root.workspace_modal_active(window, cx)
        || root.quit_ready_intent.is_some()
        || window.has_active_dialog(cx)
        || window.has_active_prompt()
    {
        return;
    }
    root.open_quick_open(
        crate::features::quick_open::QuickOpenMode::CommandPalette,
        window,
        cx,
    );
}

fn render_create_host_button(
    root: &RootView,
    zone: ToolbarZone,
    ctx: &ToolbarRenderContext,
    cx: &mut Context<RootView>,
) -> AnyElement {
    let readonly = root.configuration_recovery.mode == ConfigurationMode::ReadOnlyRecovery;
    let has_connections = root.connections_panel.is_some();
    let can_edit = has_connections && !readonly;
    let label = if readonly {
        crate::locale::text("Configuration is read-only")
    } else if !has_connections {
        crate::locale::text("Host connection services are unavailable")
    } else {
        builtin_action_presentation(WorkbenchActionItemId::CreateHost).label()
    };
    let button = apply_zone_button_style(
        Button::new("workbench-create-host")
            .debug_selector(|| "workbench-create-host".into())
            .icon(IconName::Plus)
            .accessibility_label(label.clone())
            .tooltip(label)
            .tab_stop(true),
        zone,
        false,
        ctx,
        cx,
    );
    if !can_edit {
        return button.disabled(true).into_any_element();
    }

    let button = button.on_click(cx.listener(|root, _: &ClickEvent, window, cx| {
        cx.stop_propagation();
        if root.workspace_modal_active(window, cx)
            || root.quit_ready_intent.is_some()
            || window.has_active_dialog(cx)
            || window.has_active_prompt()
        {
            root.close_create_host_menu();
            cx.notify();
            return;
        }
        if root.suppress_next_create_host_click {
            root.suppress_next_create_host_click = false;
            return;
        }
        if root.create_host_menu_open {
            root.close_create_host_menu();
        } else {
            root.create_host_menu_open = true;
        }
        cx.notify();
    }));

    let root_entity = cx.entity();
    let on_open_root = root_entity.clone();
    let theme = ctx.theme;
    Popover::new("workbench-create-host-popover")
        .appearance(false)
        .overlay_closable(false)
        .anchor(toolbar_menu_anchor(zone))
        // The button opens the menu itself; this mouse button does not exist in practice.
        .mouse_button(gpui_kit::MouseButton::Navigate(
            gpui_kit::NavigationDirection::Forward,
        ))
        .open(root.create_host_menu_open)
        .on_open_change(move |open, _, app| {
            on_open_root.update(app, |root, cx| {
                if root.create_host_menu_open != *open {
                    if *open {
                        root.create_host_menu_open = true;
                    } else {
                        root.close_create_host_menu();
                    }
                    cx.notify();
                }
            });
        })
        .trigger(button)
        .content(move |_, window, cx| {
            if let Some(menu) = root_entity.read(cx).create_host_menu.clone() {
                return menu;
            }
            let menu_root = root_entity.clone();
            let menu = PopupMenu::build(window, cx, move |menu, _, app| {
                populate_create_host_menu(menu, menu_root.clone(), theme, app)
            });
            root_entity.update(cx, |root, _| {
                root.create_host_menu = Some(menu.clone());
            });
            menu.focus_handle(cx).focus(window, cx);

            let popover_state = cx.entity().downgrade();
            let dismiss_root = root_entity.downgrade();
            window
                .subscribe(&menu, cx, move |_, _: &DismissEvent, window, cx| {
                    if let Some(popover_state) = popover_state.upgrade() {
                        popover_state.update(cx, |state, cx| {
                            state.dismiss(window, cx);
                        });
                    }
                    if let Some(root_entity) = dismiss_root.upgrade() {
                        root_entity.update(cx, |root, cx| {
                            root.close_create_host_menu();
                            cx.notify();
                        });
                    }
                })
                .detach();

            menu
        })
        .into_any_element()
}

fn populate_create_host_menu(
    menu: PopupMenu,
    root_entity: Entity<RootView>,
    theme: ThemeTokens,
    app: &App,
) -> PopupMenu {
    let live_root = root_entity.read(app);
    let live_can_edit = live_root.connections_panel.is_some()
        && live_root.configuration_recovery.mode != ConfigurationMode::ReadOnlyRecovery;
    let live_import_available = live_can_edit
        && live_root
            .connections_panel
            .as_ref()
            .is_some_and(|panel| panel.read(app).ssh_config_import_available());

    let create_host_root = root_entity.clone();
    let create_local_root = root_entity.clone();
    let create_group_root = root_entity.clone();
    let menu_min_width = scaled_menu_width(CREATE_HOST_MENU_BASE_WIDTH, theme);
    let mut menu = crate::ui_popup::dropdown_menu(menu)
        .min_w(menu_min_width)
        .item(
            PopupMenuItem::new(crate::locale::text("New host…"))
                .icon(IconName::Plus)
                .disabled(!live_can_edit)
                .on_click(move |_, window, app| {
                    dispatch_create_host_navigation_event(
                        create_host_root.clone(),
                        HostNavigationEvent::CreateHostRequested {
                            group_id: None,
                            group_explicit: false,
                        },
                        window,
                        app,
                    );
                }),
        )
        .item(
            PopupMenuItem::new(crate::locale::text("New local host…"))
                .icon(crate::features::connections::host_icons::local_host_icon_name())
                .disabled(!live_can_edit)
                .on_click(move |_, window, app| {
                    dispatch_create_host_navigation_event(
                        create_local_root.clone(),
                        HostNavigationEvent::CreateLocalProfileRequested { group_id: None },
                        window,
                        app,
                    );
                }),
        )
        .item(
            PopupMenuItem::new(crate::locale::text("New group…"))
                .icon(IconName::FolderPlus)
                .disabled(!live_can_edit)
                .on_click(move |_, window, app| {
                    dispatch_create_host_navigation_event(
                        create_group_root.clone(),
                        HostNavigationEvent::CreateGroupRequested,
                        window,
                        app,
                    );
                }),
        );

    if live_import_available {
        let import_root = root_entity;
        menu = menu.separator().item(
            PopupMenuItem::new(crate::locale::text("Import SSH Config…"))
                .icon(IconName::Download)
                .on_click(move |_, window, app| {
                    dispatch_create_host_navigation_event(
                        import_root.clone(),
                        HostNavigationEvent::ImportSshConfigRequested,
                        window,
                        app,
                    );
                }),
        );
    }
    menu
}

fn defer_root_action(
    root_entity: Entity<RootView>,
    window: &mut Window,
    app: &mut App,
    action: impl FnOnce(&mut RootView, &mut Window, &mut Context<RootView>) + 'static,
) {
    window.defer(app, move |window, app| {
        root_entity.update(app, |root, cx| action(root, window, cx));
    });
}

fn dispatch_create_host_navigation_event(
    root_entity: Entity<RootView>,
    event: HostNavigationEvent,
    window: &mut Window,
    app: &mut App,
) {
    defer_root_action(root_entity, window, app, move |root, window, cx| {
        super::connections::handle_host_navigation_event(root, &event, window, cx);
    });
}

fn scaled_menu_width(base_width: f32, theme: ThemeTokens) -> gpui_kit::Pixels {
    px(base_width * theme.text_body.as_f32() / MENU_FONT_BASE_SIZE)
}

pub(super) struct ToolbarChromeDragPreview {
    icon: IconName,
    label: SharedString,
    theme: ThemeTokens,
}

impl ToolbarChromeDragPreview {
    pub(super) fn new(icon: IconName, label: SharedString, theme: ThemeTokens) -> Self {
        Self { icon, label, theme }
    }
}

impl Render for ToolbarChromeDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(self.theme.metrics.gap)
            .py(self.theme.metrics.gap / 2.)
            .flex()
            .items_center()
            .gap(self.theme.metrics.gap / 2.)
            .rounded(self.theme.control_radius)
            .border_1()
            .border_color(self.theme.accent)
            .bg(self.theme.panel)
            .text_color(self.theme.foreground)
            .text_size(self.theme.text_xs)
            .child(
                gpui_kit::component::Icon::new(self.icon)
                    .text_color(self.theme.foreground)
                    .size(self.theme.metrics.icon_size),
            )
            .child(self.label.clone())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/toolbar_chrome.rs"]
mod tests;
