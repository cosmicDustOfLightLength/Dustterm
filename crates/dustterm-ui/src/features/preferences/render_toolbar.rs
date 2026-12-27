//! Toolbar settings: place, order and visibility of the icons.

use gpui_kit::{
    AnyElement, AppContext as _, ClickEvent, Context, CursorStyle, FontWeight, IntoElement, Render,
    SharedString, Window,
    assets::IconName,
    component::{
        Disableable as _, Icon,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenuItem},
        switch::Switch,
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px, rems,
};
use dustterm_application::preferences::{
    ToolRailPanelPlacement, ToolRailSettings, ToolRailToolId, ToolbarItemId, ToolbarZone,
};

use crate::{
    panels::tools::{ToolPresentation, builtin_presentation},
    theme::ThemeTokens,
};

use super::super::{
    layout::{
        settings_block, settings_group, settings_group_inner_radius, settings_page_header,
        settings_scroll_page, settings_section_heading,
    },
    panel::PreferencesPanel,
    render_settings::settings_ghost_variant,
};

const ZONE_CONTROL_WIDTH_REMS: f32 = 8.25;
const PLACEMENT_CONTROL_WIDTH_REMS: f32 = 6.25;
const DRAG_PREVIEW_MIN_WIDTH_REMS: f32 = 9.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolbarBucket {
    Zone(ToolbarZone),
    Hidden,
}

const ALL_BUCKETS: [ToolbarBucket; 7] = [
    ToolbarBucket::Zone(ToolbarZone::TopLeft),
    ToolbarBucket::Zone(ToolbarZone::TopRight),
    ToolbarBucket::Zone(ToolbarZone::LeftBottom),
    ToolbarBucket::Zone(ToolbarZone::LeftBottomRight),
    ToolbarBucket::Zone(ToolbarZone::RightMain),
    ToolbarBucket::Zone(ToolbarZone::RightBottom),
    ToolbarBucket::Hidden,
];

const ALL_ZONES: [ToolbarZone; 6] = [
    ToolbarZone::TopLeft,
    ToolbarZone::TopRight,
    ToolbarZone::LeftBottom,
    ToolbarZone::LeftBottomRight,
    ToolbarZone::RightMain,
    ToolbarZone::RightBottom,
];

const ALL_PLACEMENTS: [ToolRailPanelPlacement; 5] = [
    ToolRailPanelPlacement::Top,
    ToolRailPanelPlacement::Bottom,
    ToolRailPanelPlacement::Left,
    ToolRailPanelPlacement::Attached,
    ToolRailPanelPlacement::Center,
];

impl PreferencesPanel {
    pub(super) fn render_toolbar(
        &mut self,
        theme: ThemeTokens,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let Some(settings) = self.settings.as_ref().map(|draft| draft.value().clone()) else {
            return self.render_settings_loading(theme);
        };
        let locked = self.settings_controls_locked();
        let tool_rail = settings.tool_rail;
        let editable = ToolbarItemId::default_toolbar_order();
        let hidden_count = bucket_items(&tool_rail, &editable, ToolbarBucket::Hidden).len();
        let at_default = is_toolbar_at_default(&tool_rail, &editable);

        let overview_strip = render_zone_overview_strip(&tool_rail, &editable, theme);
        let bucket_sections = ALL_BUCKETS
            .into_iter()
            .map(|bucket| {
                let items = bucket_items(&tool_rail, &editable, bucket);
                self.render_toolbar_bucket(bucket, &items, &tool_rail, locked, theme, cx)
            })
            .collect::<Vec<_>>();

        settings_scroll_page("preferences-toolbar", &self.content_scroll, theme)
            .child(
                settings_block()
                    .gap(theme.metrics.section_gap)
                    .child(self.render_toolbar_header(
                        locked,
                        hidden_count == 0,
                        at_default,
                        theme,
                        cx,
                    ))
                    .child(overview_strip),
            )
            .children(
                bucket_sections
                    .into_iter()
                    .map(|bucket| settings_block().child(bucket)),
            )
            .child(settings_block().child(self.render_save_notice(theme)))
    }

    fn render_toolbar_header(
        &self,
        locked: bool,
        all_visible: bool,
        at_default: bool,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        settings_page_header(
            crate::locale::text("Toolbar"),
            Some(crate::locale::text(
                "Manage icon placement, order, visibility, and tool panel direction across the top bar, left sidebar footer (left/right), and right rail. You can also drag icons directly on the workbench toolbars.",
            )),
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(theme.metrics.gap / 2.)
                    .child(
                        Button::new("preferences-toolbar-show-all")
                            .compact()
                            .custom(settings_ghost_variant(theme, cx))
                            .icon(IconName::Eye)
                            .label(crate::locale::text("Show all"))
                            .disabled(locked || all_visible)
                            .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                panel.show_all_toolbar_items(cx);
                            })),
                    )
                    .child(
                        Button::new("preferences-toolbar-reset")
                            .compact()
                            .custom(settings_ghost_variant(theme, cx))
                            .icon(IconName::RotateCcw)
                            .label(crate::locale::text("Restore defaults"))
                            .disabled(locked || at_default)
                            .on_click(cx.listener(|panel, _: &ClickEvent, _, cx| {
                                panel.restore_default_toolbar(cx);
                            })),
                    )
                    .into_any_element(),
            ),
            theme,
        )
        .id("preferences-toolbar-header")
        .into_any_element()
    }

    fn render_toolbar_bucket(
        &self,
        bucket: ToolbarBucket,
        items: &[ToolbarItemId],
        tool_rail: &ToolRailSettings,
        locked: bool,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let count_badge = div()
            .px(theme.metrics.gap)
            .py_0p5()
            .rounded(theme.radius_sm)
            .bg(theme.muted_surface())
            .text_size(theme.text_xs)
            .text_color(theme.muted)
            .child(items.len().to_string())
            .into_any_element();

        let mut group = settings_group(theme)
            .id(format!("preferences-toolbar-bucket-{}", bucket.id()))
            .overflow_hidden()
            .can_drop(move |dragged, _, _| {
                !locked
                    && dragged
                        .downcast_ref::<ToolbarItemId>()
                        .is_some_and(|item| item_allows_bucket(*item, bucket))
            })
            .on_drop(cx.listener(move |panel, dragged: &ToolbarItemId, _, cx| {
                panel.drop_toolbar_item_at_end(*dragged, bucket, cx);
            }))
            .drag_over::<ToolbarItemId>(move |style, dragged, _, _| {
                if !locked && item_allows_bucket(*dragged, bucket) {
                    style.border_color(theme.accent)
                } else {
                    style
                }
            });

        if items.is_empty() {
            group = group.child(
                div()
                    .id(format!("preferences-toolbar-empty-{}", bucket.id()))
                    .w_full()
                    .min_h(theme.metrics.toolbar_height + theme.metrics.gap)
                    .px(theme.metrics.panel_padding)
                    .py(theme.metrics.gap)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .child(bucket.empty_hint()),
            );
        } else {
            let rows = items
                .iter()
                .copied()
                .enumerate()
                .map(|(index, item)| {
                    self.render_toolbar_row(
                        item,
                        bucket,
                        index,
                        items.len(),
                        tool_rail,
                        locked,
                        theme,
                        cx,
                    )
                })
                .collect::<Vec<_>>();
            group = group.children(rows);
        }

        div()
            .w_full()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap(theme.metrics.gap)
            .child(settings_section_heading(
                bucket.title(),
                Some(count_badge),
                theme,
            ))
            .child(group)
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_toolbar_row(
        &self,
        item: ToolbarItemId,
        bucket: ToolbarBucket,
        index: usize,
        bucket_len: usize,
        tool_rail: &ToolRailSettings,
        locked: bool,
        theme: ThemeTokens,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let presentation = toolbar_item_presentation(item);
        let label = presentation.label();
        let description = presentation.description();
        let icon = presentation.icon();
        let hidden = tool_rail.is_hidden(item);
        let current_zone = tool_rail.effective_zone(item);
        let item_key = item.as_str().to_owned();
        let drag_label = label.clone();
        let drag_tooltip = crate::locale::text(format!("Drag to reorder or move {label}"));
        let description_tooltip = description.clone();
        let can_move_up = index > 0;
        let can_move_down = index + 1 < bucket_len;
        let panel_entity = cx.entity();

        let drag_handle = div()
            .id(format!("preferences-toolbar-drag-{item_key}"))
            .w(theme.metrics.control_height)
            .h(theme.metrics.control_height)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.control_radius)
            .text_color(theme.muted)
            .when(!locked, |handle| handle.cursor(CursorStyle::OpenHand))
            .tooltip(move |window, cx| Tooltip::new(drag_tooltip.clone()).build(window, cx))
            .child(
                Icon::new(IconName::GripVertical)
                    .size(theme.metrics.icon_size)
                    .text_color(theme.muted),
            )
            .when(!locked, move |handle| {
                handle.on_drag(item, move |_, _, _, app| {
                    app.new(|_| ToolbarDragPreview {
                        label: drag_label.clone(),
                        theme,
                    })
                })
            });

        let icon_slot = div()
            .id(format!("preferences-toolbar-icon-{item_key}"))
            .w(theme.metrics.control_height)
            .h(theme.metrics.control_height)
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme.radius_sm)
            .bg(theme.subtle_background())
            .child(
                Icon::new(icon)
                    .text_color(if hidden {
                        theme.muted
                    } else {
                        theme.foreground
                    })
                .size(theme.metrics.icon_size),
            );

        let text_slot = div()
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .truncate()
                    .text_size(theme.text_sm)
                    .font_weight(theme.settings_medium_font_weight())
                    .text_color(if hidden {
                        theme.muted
                    } else {
                        theme.foreground
                    })
                    .child(label.clone()),
            )
            .child(
                div()
                    .id(format!("preferences-toolbar-desc-{item_key}"))
                    .truncate()
                    .text_size(theme.text_xs)
                    .text_color(theme.muted)
                    .tooltip(move |window, cx| {
                        Tooltip::new(description_tooltip.clone()).build(window, cx)
                    })
                    .child(description),
            );

        let zone_menu_entity = panel_entity.clone();
        let current_zone_label = zone_short_label(current_zone);
        let zone_selector = Button::new(format!("preferences-toolbar-zone-{item_key}"))
            .compact()
            .outline()
            .disabled(locked)
            .w(rems(ZONE_CONTROL_WIDTH_REMS))
            .h(theme.metrics.control_height)
            .flex_shrink_0()
            .rounded(theme.control_radius)
            .bg(theme.field_surface())
            .border_color(theme.strong_border())
            .text_color(theme.foreground)
            .when(locked, |button| button.opacity(0.5))
            .dropdown_caret(true)
            .accessibility_label(crate::locale::text(format!(
                "{label} icon zone: {current_zone_label}"
            )))
            .tooltip(current_zone_label.clone())
            .child(
                div()
                    .min_w(px(0.))
                    .flex_1()
                    .truncate()
                    .text_left()
                    .text_size(theme.text_xs)
                    .child(current_zone_label),
            )
            .dropdown_menu(move |menu, _, _| {
                let mut menu = crate::ui_popup::dropdown_menu(menu);
                for candidate_zone in ALL_ZONES {
                    let allowed = item.allows_zone(candidate_zone);
                    let menu_label = if allowed {
                        zone_short_label(candidate_zone)
                    } else {
                        let base = zone_short_label(candidate_zone);
                        crate::locale::text(format!(
                            "{base} (unavailable when sidebar is collapsed)"
                        ))
                    };
                    let mut entry = PopupMenuItem::new(menu_label)
                        .checked(allowed && candidate_zone == current_zone)
                        .disabled(!allowed);
                    if allowed {
                        let entity = zone_menu_entity.clone();
                        entry = entry.on_click(move |_, _, app| {
                            entity.update(app, |panel, cx| {
                                panel.set_toolbar_item_zone(item, candidate_zone, cx);
                            });
                        });
                    }
                    menu = menu.item(entry);
                }
                menu
            });

        let placement_slot: AnyElement = match item {
            ToolbarItemId::Tool(tool) => {
                let current_placement = tool_rail.effective_panel_placement(tool);
                let current_placement_label = placement_label(current_placement);
                let placement_entity = panel_entity.clone();
                Button::new(format!("preferences-toolbar-placement-{item_key}"))
                    .compact()
                    .outline()
                    .disabled(locked)
                    .w(rems(PLACEMENT_CONTROL_WIDTH_REMS))
                    .h(theme.metrics.control_height)
                    .flex_shrink_0()
                    .rounded(theme.control_radius)
                    .bg(theme.field_surface())
                    .border_color(theme.strong_border())
                    .text_color(theme.foreground)
                    .when(locked, |button| button.opacity(0.5))
                    .dropdown_caret(true)
                    .accessibility_label(crate::locale::text(format!(
                        "{label} panel direction: {current_placement_label}"
                    )))
                    .tooltip(current_placement_label.clone())
                    .child(
                        div()
                            .min_w(px(0.))
                            .flex_1()
                            .truncate()
                            .text_left()
                            .text_size(theme.text_xs)
                            .child(current_placement_label),
                    )
                    .dropdown_menu(move |menu, _, _| {
                        let mut menu = crate::ui_popup::dropdown_menu(menu);
                        for candidate in ALL_PLACEMENTS {
                            let entity = placement_entity.clone();
                            menu = menu.item(
                                PopupMenuItem::new(placement_label(candidate))
                                    .checked(candidate == current_placement)
                                    .on_click(move |_, _, app| {
                                        entity.update(app, |panel, cx| {
                                            panel.set_toolbar_tool_placement(tool, candidate, cx);
                                        });
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element()
            }
            ToolbarItemId::Action(_) => div()
                .w(rems(PLACEMENT_CONTROL_WIDTH_REMS))
                .h(theme.metrics.control_height)
                .flex_shrink_0()
                .into_any_element(),
        };

        let move_up_button = Button::new(format!("preferences-toolbar-up-{item_key}"))
            .compact()
            .custom(settings_ghost_variant(theme, cx))
            .w(theme.metrics.control_height)
            .h(theme.metrics.control_height)
            .flex_shrink_0()
            .icon(IconName::ArrowUp)
            .disabled(locked || !can_move_up)
            .accessibility_label(crate::locale::text(format!("Move up {label}")))
            .tooltip(crate::locale::text("Move up"))
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                panel.move_toolbar_item_in_bucket(item, bucket, -1, cx);
            }));

        let move_down_button = Button::new(format!("preferences-toolbar-down-{item_key}"))
            .compact()
            .custom(settings_ghost_variant(theme, cx))
            .w(theme.metrics.control_height)
            .h(theme.metrics.control_height)
            .flex_shrink_0()
            .icon(IconName::ArrowDown)
            .disabled(locked || !can_move_down)
            .accessibility_label(crate::locale::text(format!("Move down {label}")))
            .tooltip(crate::locale::text("Move down"))
            .on_click(cx.listener(move |panel, _: &ClickEvent, _, cx| {
                panel.move_toolbar_item_in_bucket(item, bucket, 1, cx);
            }));

        let visibility_switch = div()
            .id(format!("preferences-toolbar-visibility-slot-{item_key}"))
            .flex_shrink_0()
            .flex()
            .items_center()
            .child(
                Switch::new(format!("preferences-toolbar-visible-{item_key}"))
                    .checked(!hidden)
                    .disabled(locked)
                    .accessibility_label(format!(
                        "{} {label}",
                        crate::locale::text(if hidden { "Show" } else { "Hide" })
                    ))
                    .on_change(cx.listener(move |panel, visible: &bool, _, cx| {
                        panel.set_toolbar_item_visible(item, *visible, cx);
                    })),
            );

        let inner_radius = settings_group_inner_radius(theme);
        let is_first = index == 0;
        let is_last = index + 1 == bucket_len;

        let leading_group = div()
            .flex_1()
            .min_w(rems(10.))
            .flex()
            .items_center()
            .gap(theme.metrics.gap)
            .child(drag_handle)
            .child(icon_slot)
            .child(text_slot);

        let controls_cluster = div()
            .flex_shrink_0()
            .max_w_full()
            .ml_auto()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme.metrics.gap)
            .child(zone_selector)
            .child(placement_slot)
            .child(move_up_button)
            .child(move_down_button)
            .child(visibility_switch);

        div()
            .id(format!("preferences-toolbar-row-{item_key}"))
            .w_full()
            .min_w(px(0.))
            .min_h(theme.metrics.toolbar_height + theme.metrics.gap)
            .when(index > 0, |row| row.border_t_1().border_color(theme.border))
            .when(is_first, |row| row.rounded_t(inner_radius))
            .when(is_last, |row| row.rounded_b(inner_radius))
            .px(theme.metrics.panel_padding)
            .py(theme.metrics.gap)
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(theme.metrics.gap)
            .when(hidden, |row| row.bg(theme.subtle_background()))
            .can_drop(move |dragged, _, _| {
                !locked
                    && dragged
                        .downcast_ref::<ToolbarItemId>()
                        .is_some_and(|source| item_allows_bucket(*source, bucket))
            })
            .on_drop(cx.listener(move |panel, dragged: &ToolbarItemId, _, cx| {
                panel.drop_toolbar_item_onto(*dragged, item, bucket, cx);
            }))
            .drag_over::<ToolbarItemId>(move |style, dragged, _, _| {
                if !locked && *dragged != item && item_allows_bucket(*dragged, bucket) {
                    style.bg(theme.accent.opacity(0.14))
                } else {
                    style
                }
            })
            .child(leading_group)
            .child(controls_cluster)
            .into_any_element()
    }

    fn move_toolbar_item_in_bucket(
        &mut self,
        item: ToolbarItemId,
        bucket: ToolbarBucket,
        direction: isize,
        cx: &mut Context<Self>,
    ) {
        let editable = ToolbarItemId::default_toolbar_order();
        self.apply_toolbar_mutation(
            move |tool_rail| {
                apply_move_item_in_bucket(tool_rail, &editable, item, bucket, direction)
            },
            cx,
        );
    }

    fn drop_toolbar_item_onto(
        &mut self,
        source: ToolbarItemId,
        target: ToolbarItemId,
        target_bucket: ToolbarBucket,
        cx: &mut Context<Self>,
    ) {
        let editable = ToolbarItemId::default_toolbar_order();
        self.apply_toolbar_mutation(
            move |tool_rail| {
                apply_drop_item_onto(tool_rail, &editable, source, target, target_bucket)
            },
            cx,
        );
    }

    fn drop_toolbar_item_at_end(
        &mut self,
        source: ToolbarItemId,
        target_bucket: ToolbarBucket,
        cx: &mut Context<Self>,
    ) {
        let editable = ToolbarItemId::default_toolbar_order();
        self.apply_toolbar_mutation(
            move |tool_rail| apply_drop_item_at_end(tool_rail, &editable, source, target_bucket),
            cx,
        );
    }

    fn set_toolbar_item_zone(
        &mut self,
        item: ToolbarItemId,
        zone: ToolbarZone,
        cx: &mut Context<Self>,
    ) {
        let editable = ToolbarItemId::default_toolbar_order();
        self.apply_toolbar_mutation(
            move |tool_rail| apply_set_item_zone(tool_rail, &editable, item, zone),
            cx,
        );
    }

    fn set_toolbar_item_visible(
        &mut self,
        item: ToolbarItemId,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        let editable = ToolbarItemId::default_toolbar_order();
        self.apply_toolbar_mutation(
            move |tool_rail| apply_set_item_visible(tool_rail, &editable, item, visible),
            cx,
        );
    }

    fn set_toolbar_tool_placement(
        &mut self,
        tool: ToolRailToolId,
        placement: ToolRailPanelPlacement,
        cx: &mut Context<Self>,
    ) {
        let editable = ToolbarItemId::default_toolbar_order();
        self.apply_toolbar_mutation(
            move |tool_rail| apply_set_tool_placement(tool_rail, &editable, tool, placement),
            cx,
        );
    }

    fn show_all_toolbar_items(&mut self, cx: &mut Context<Self>) {
        let editable = ToolbarItemId::default_toolbar_order();
        self.apply_toolbar_mutation(
            move |tool_rail| apply_show_all_editable(tool_rail, &editable),
            cx,
        );
    }

    fn restore_default_toolbar(&mut self, cx: &mut Context<Self>) {
        let editable = ToolbarItemId::default_toolbar_order();
        self.apply_toolbar_mutation(
            move |tool_rail| apply_restore_default_editable(tool_rail, &editable),
            cx,
        );
    }

    fn apply_toolbar_mutation(
        &mut self,
        mutate: impl FnOnce(&mut ToolRailSettings) -> bool,
        cx: &mut Context<Self>,
    ) {
        let _ = self.edit_toolbar_settings(mutate, cx);
    }
}

fn render_zone_overview_strip(
    tool_rail: &ToolRailSettings,
    editable: &[ToolbarItemId],
    theme: ThemeTokens,
) -> AnyElement {
    let cells = ALL_BUCKETS
        .into_iter()
        .map(|bucket| {
            let count = bucket_items(tool_rail, editable, bucket).len();
            div()
                .flex()
                .items_center()
                .gap(theme.metrics.gap / 2.)
                .text_size(theme.text_xs)
                .child(div().text_color(theme.muted).child(bucket.short_label()))
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .child(count.to_string()),
                )
        })
        .collect::<Vec<_>>();

    settings_group(theme)
        .id("preferences-toolbar-overview")
        .px(theme.metrics.panel_padding)
        .py(theme.metrics.gap)
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(theme.metrics.section_gap)
        .gap_y(theme.metrics.gap / 2.)
        .children(cells)
        .into_any_element()
}

impl ToolbarBucket {
    const fn id(self) -> &'static str {
        match self {
            Self::Zone(ToolbarZone::TopLeft) => "top-left",
            Self::Zone(ToolbarZone::TopRight) => "top-right",
            Self::Zone(ToolbarZone::LeftBottom) => "left-bottom",
            Self::Zone(ToolbarZone::LeftBottomRight) => "left-bottom-right",
            Self::Zone(ToolbarZone::RightMain) => "right-main",
            Self::Zone(ToolbarZone::RightBottom) => "right-bottom",
            Self::Hidden => "hidden",
        }
    }

    fn title(self) -> SharedString {
        match self {
            Self::Zone(ToolbarZone::TopLeft) => crate::locale::text("Top bar · Left"),
            Self::Zone(ToolbarZone::TopRight) => crate::locale::text("Top bar · Right"),
            Self::Zone(ToolbarZone::LeftBottom) => {
                crate::locale::text("Left sidebar · Bottom left")
            }
            Self::Zone(ToolbarZone::LeftBottomRight) => {
                crate::locale::text("Left sidebar · Bottom right")
            }
            Self::Zone(ToolbarZone::RightMain) => crate::locale::text("Right rail · Main"),
            Self::Zone(ToolbarZone::RightBottom) => crate::locale::text("Right rail · Bottom"),
            Self::Hidden => crate::locale::text("Hidden"),
        }
    }

    fn short_label(self) -> SharedString {
        match self {
            Self::Zone(zone) => zone_short_label(zone),
            Self::Hidden => crate::locale::text("Hidden"),
        }
    }

    fn empty_hint(self) -> SharedString {
        match self {
            Self::Hidden => {
                crate::locale::text("No hidden items. Drag here or switch an item off to hide it.")
            }
            Self::Zone(_) => {
                crate::locale::text("No items in this zone. Drag an item here to place it.")
            }
        }
    }
}

fn zone_short_label(zone: ToolbarZone) -> SharedString {
    match zone {
        ToolbarZone::TopLeft => crate::locale::text("Top left"),
        ToolbarZone::TopRight => crate::locale::text("Top right"),
        ToolbarZone::LeftBottom => crate::locale::text("Bottom left"),
        ToolbarZone::LeftBottomRight => crate::locale::text("Bottom right"),
        ToolbarZone::RightMain => crate::locale::text("Right main"),
        ToolbarZone::RightBottom => crate::locale::text("Right bottom"),
    }
}

fn placement_label(placement: ToolRailPanelPlacement) -> SharedString {
    match placement {
        ToolRailPanelPlacement::Top => crate::locale::text("Top"),
        ToolRailPanelPlacement::Bottom => crate::locale::text("Bottom"),
        ToolRailPanelPlacement::Left => crate::locale::text("Left"),
        ToolRailPanelPlacement::Attached => crate::locale::text("Right"),
        ToolRailPanelPlacement::Center => crate::locale::text("Floating"),
    }
}

fn toolbar_item_presentation(
    item: ToolbarItemId,
) -> ToolPresentation {
    match item {
        ToolbarItemId::Action(action) => {
            crate::root::toolbar_chrome::builtin_action_presentation(action)
        }
        ToolbarItemId::Tool(tool) => builtin_presentation(tool)
            .unwrap_or_else(|| {
                ToolPresentation::new(
                    tool.as_str().to_owned(),
                    "",
                    IconName::Puzzle,
                )
            }),
    }
}

fn ordered_editable_items(
    settings: &ToolRailSettings,
    editable: &[ToolbarItemId],
) -> Vec<ToolbarItemId> {
    let mut ordered = Vec::with_capacity(editable.len());
    for &item in &settings.order {
        if editable.contains(&item) && !ordered.contains(&item) {
            ordered.push(item);
        }
    }
    for &item in editable {
        if !ordered.contains(&item) {
            ordered.push(item);
        }
    }
    ordered
}

fn effective_bucket(settings: &ToolRailSettings, item: ToolbarItemId) -> ToolbarBucket {
    if settings.is_hidden(item) {
        ToolbarBucket::Hidden
    } else {
        ToolbarBucket::Zone(settings.effective_zone(item))
    }
}

fn bucket_items(
    settings: &ToolRailSettings,
    editable: &[ToolbarItemId],
    bucket: ToolbarBucket,
) -> Vec<ToolbarItemId> {
    ordered_editable_items(settings, editable)
        .into_iter()
        .filter(|&item| effective_bucket(settings, item) == bucket)
        .collect()
}

fn item_allows_bucket(item: ToolbarItemId, bucket: ToolbarBucket) -> bool {
    match bucket {
        ToolbarBucket::Zone(zone) => item.allows_zone(zone),
        ToolbarBucket::Hidden => true,
    }
}

fn is_toolbar_at_default(settings: &ToolRailSettings, editable: &[ToolbarItemId]) -> bool {
    if ordered_editable_items(settings, editable) != editable {
        return false;
    }
    for &item in editable {
        if settings.is_hidden(item) || settings.effective_zone(item) != item.default_zone() {
            return false;
        }
        if let ToolbarItemId::Tool(tool) = item
            && settings.effective_panel_placement(tool) != ToolRailPanelPlacement::default()
        {
            return false;
        }
    }
    true
}

fn ensure_editable_in_order(settings: &mut ToolRailSettings, editable: &[ToolbarItemId]) {
    for &item in editable {
        if !settings.order.contains(&item) {
            settings.order.push(item);
        }
    }
}

fn apply_move_item_in_bucket(
    settings: &mut ToolRailSettings,
    editable: &[ToolbarItemId],
    item: ToolbarItemId,
    bucket: ToolbarBucket,
    direction: isize,
) -> bool {
    if !matches!(direction, -1 | 1) || !editable.contains(&item) {
        return false;
    }
    ensure_editable_in_order(settings, editable);
    let indices = settings
        .order
        .iter()
        .enumerate()
        .filter_map(|(index, &candidate)| {
            (editable.contains(&candidate) && effective_bucket(settings, candidate) == bucket)
                .then_some(index)
        })
        .collect::<Vec<_>>();
    let Some(position) = indices
        .iter()
        .position(|&order_index| settings.order[order_index] == item)
    else {
        return false;
    };
    let target_position = position as isize + direction;
    let Some(target_order_index) = usize::try_from(target_position)
        .ok()
        .and_then(|pos| indices.get(pos).copied())
    else {
        return false;
    };
    settings.order.swap(indices[position], target_order_index);
    true
}

fn apply_drop_item_onto(
    settings: &mut ToolRailSettings,
    editable: &[ToolbarItemId],
    source: ToolbarItemId,
    target: ToolbarItemId,
    target_bucket: ToolbarBucket,
) -> bool {
    if source == target
        || !editable.contains(&source)
        || !editable.contains(&target)
        || !item_allows_bucket(source, target_bucket)
    {
        return false;
    }
    let before = settings.clone();
    ensure_editable_in_order(settings, editable);
    match target_bucket {
        ToolbarBucket::Zone(zone) => {
            let _ = settings.reorder_drop_onto(source, target, zone);
        }
        ToolbarBucket::Hidden => {
            let same_bucket = effective_bucket(settings, source) == ToolbarBucket::Hidden;
            let source_was_before_target = match (
                settings
                    .order
                    .iter()
                    .position(|&candidate| candidate == source),
                settings
                    .order
                    .iter()
                    .position(|&candidate| candidate == target),
            ) {
                (Some(source_idx), Some(target_idx)) => source_idx < target_idx,
                _ => false,
            };
            apply_bucket_membership(settings, source, ToolbarBucket::Hidden);
            settings.order.retain(|&candidate| candidate != source);
            if let Some(target_index) = settings
                .order
                .iter()
                .position(|&candidate| candidate == target)
            {
                let insert_index = if same_bucket && source_was_before_target {
                    target_index + 1
                } else {
                    target_index
                };
                settings.order.insert(insert_index, source);
            } else {
                settings.order.push(source);
            }
        }
    }
    *settings != before
}

fn apply_drop_item_at_end(
    settings: &mut ToolRailSettings,
    editable: &[ToolbarItemId],
    source: ToolbarItemId,
    target_bucket: ToolbarBucket,
) -> bool {
    if !editable.contains(&source) || !item_allows_bucket(source, target_bucket) {
        return false;
    }
    if effective_bucket(settings, source) == target_bucket
        && bucket_items(settings, editable, target_bucket).last() == Some(&source)
    {
        return false;
    }
    let before = settings.clone();
    ensure_editable_in_order(settings, editable);
    apply_bucket_membership(settings, source, target_bucket);
    settings.order.retain(|&candidate| candidate != source);
    let insert_index = settings
        .order
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, &candidate)| {
            (editable.contains(&candidate)
                && effective_bucket(settings, candidate) == target_bucket)
                .then_some(index + 1)
        })
        .unwrap_or(settings.order.len());
    settings.order.insert(insert_index, source);
    *settings != before
}

fn apply_bucket_membership(
    settings: &mut ToolRailSettings,
    item: ToolbarItemId,
    bucket: ToolbarBucket,
) {
    match bucket {
        ToolbarBucket::Hidden => {
            if !settings.hidden.contains(&item) {
                settings.hidden.push(item);
            }
        }
        ToolbarBucket::Zone(zone) => {
            settings.hidden.retain(|&candidate| candidate != item);
            settings.zones.insert(item, zone);
        }
    }
}

fn apply_set_item_zone(
    settings: &mut ToolRailSettings,
    editable: &[ToolbarItemId],
    item: ToolbarItemId,
    zone: ToolbarZone,
) -> bool {
    if !editable.contains(&item) || !item.allows_zone(zone) {
        return false;
    }
    if settings.effective_zone(item) == zone && settings.zones.get(&item) == Some(&zone) {
        return false;
    }
    settings.zones.insert(item, zone);
    true
}

fn apply_set_item_visible(
    settings: &mut ToolRailSettings,
    editable: &[ToolbarItemId],
    item: ToolbarItemId,
    visible: bool,
) -> bool {
    if !editable.contains(&item) {
        return false;
    }
    if visible {
        let before = settings.hidden.len();
        settings.hidden.retain(|&candidate| candidate != item);
        settings.hidden.len() != before
    } else if !settings.hidden.contains(&item) {
        settings.hidden.push(item);
        true
    } else {
        false
    }
}

fn apply_set_tool_placement(
    settings: &mut ToolRailSettings,
    editable: &[ToolbarItemId],
    tool: ToolRailToolId,
    placement: ToolRailPanelPlacement,
) -> bool {
    if !editable.contains(&ToolbarItemId::Tool(tool)) {
        return false;
    }
    if settings.effective_panel_placement(tool) == placement
        && settings.panel_placements.get(&tool) == Some(&placement)
    {
        return false;
    }
    settings.panel_placements.insert(tool, placement);
    true
}

fn apply_show_all_editable(settings: &mut ToolRailSettings, editable: &[ToolbarItemId]) -> bool {
    let before = settings.hidden.len();
    settings.hidden.retain(|item| !editable.contains(item));
    settings.hidden.len() != before
}

fn apply_restore_default_editable(
    settings: &mut ToolRailSettings,
    editable: &[ToolbarItemId],
) -> bool {
    if is_toolbar_at_default(settings, editable) {
        return false;
    }
    settings.order = merge_editable_order(&settings.order, editable, editable);
    settings.hidden.retain(|item| !editable.contains(item));
    settings.bottom.clear();
    for &item in editable {
        settings.zones.insert(item, item.default_zone());
        if let ToolbarItemId::Tool(tool) = item {
            settings
                .panel_placements
                .insert(tool, ToolRailPanelPlacement::default());
        }
    }
    true
}

fn merge_editable_order(
    existing: &[ToolbarItemId],
    ordered_editable: &[ToolbarItemId],
    editable: &[ToolbarItemId],
) -> Vec<ToolbarItemId> {
    let mut replacement = ordered_editable.iter().copied();
    let mut result = Vec::with_capacity(existing.len().max(ordered_editable.len()));
    for &item in existing {
        if editable.contains(&item) {
            if let Some(next) = replacement.next() {
                result.push(next);
            }
        } else {
            result.push(item);
        }
    }
    result.extend(replacement);
    result
}

struct ToolbarDragPreview {
    label: SharedString,
    theme: ThemeTokens,
}

impl Render for ToolbarDragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .min_w(rems(DRAG_PREVIEW_MIN_WIDTH_REMS))
            .px(self.theme.metrics.panel_padding)
            .py(self.theme.metrics.gap)
            .rounded(self.theme.control_radius)
            .border_1()
            .border_color(self.theme.border)
            .bg(self.theme.floating_surface)
            .text_color(self.theme.foreground)
            .text_size(self.theme.text_sm)
            .child(self.label.clone())
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/preferences_toolbar.rs"]
mod tests;
